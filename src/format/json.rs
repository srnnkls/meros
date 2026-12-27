use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;

use jsonc_parser::ParseOptions;
use jsonc_parser::cst::{CstContainerNode, CstInputValue, CstLeafNode, CstNode, CstRootNode};
use serde_json::{Number, Value as Json};

use super::{Document, Edit, Notes, Step, body, places};
use crate::comment::Slot;
use crate::error::FormatError;
use crate::value::Value;

pub(crate) fn parse(bytes: &[u8]) -> Result<Document, FormatError> {
    let mut reader = Reader::default();
    let value = match document(utf8(bytes)?)?.value() {
        Some(node) => reader.node(&node)?.0,
        None => Value::Map(BTreeMap::new()),
    };
    Ok(Document {
        value,
        commented: reader.commented,
        annotated: reader.annotated,
        duplicated: reader.duplicated,
        notes: reader
            .notes
            .into_iter()
            .filter(|(_, notes)| *notes != Notes::default())
            .collect(),
    })
}

pub(crate) fn edit<'a>(
    bytes: &[u8],
    edits: impl IntoIterator<Item = &'a Edit>,
) -> Result<Vec<u8>, FormatError> {
    let mut text = utf8(bytes)?.to_owned();
    for edit in edits {
        text = apply(&document(&text)?, edit).ok_or(FormatError::UnfitEdit)?;
    }
    Ok(text.into_bytes())
}

pub(crate) fn encodable(value: &Value) -> bool {
    encode(value).is_some()
}

fn utf8(bytes: &[u8]) -> Result<&str, FormatError> {
    std::str::from_utf8(bytes).map_err(syntax)
}

/// JSON with JSONC's comments and trailing commas, and none of the parser's other extensions.
fn document(text: &str) -> Result<CstRootNode, FormatError> {
    let options = ParseOptions {
        allow_comments: true,
        allow_loose_object_property_names: false,
        allow_trailing_commas: true,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
    };
    CstRootNode::parse(text, &options).map_err(syntax)
}

fn syntax(error: impl Display) -> FormatError {
    FormatError::Syntax {
        message: error.to_string(),
    }
}

#[derive(Default)]
struct Reader {
    at: Vec<Step>,
    commented: BTreeSet<Vec<Step>>,
    annotated: BTreeSet<Vec<Step>>,
    duplicated: BTreeSet<Vec<Step>>,
    notes: BTreeMap<Vec<Step>, Notes>,
}

impl Reader {
    fn node(&mut self, node: &CstNode) -> Result<(Value, bool), FormatError> {
        let value = match node {
            CstNode::Container(CstContainerNode::Object(object)) => {
                self.note(&node.children(), |child| {
                    let property = child.as_object_prop()?;
                    let loose = property
                        .children()
                        .iter()
                        .filter(|part| part.is_comment())
                        .flat_map(lines)
                        .collect();
                    let name = property.name()?.decoded_value().ok()?;
                    Some((Step::Key(name), loose))
                });
                let mut inside = commented(&node.children());
                let mut members = BTreeMap::new();
                for property in object.properties() {
                    let own_line = commented(&property.children())
                        || commented_after(&property.clone().into());
                    inside |= own_line;
                    let key = property
                        .name()
                        .ok_or_else(|| syntax("a property without a name"))?
                        .decoded_value()
                        .map_err(syntax)?;
                    let value = property
                        .value()
                        .ok_or_else(|| syntax("a property without a value"))?;
                    let repeated = members.contains_key(&key);
                    let (member, commented) = self.within(Step::Key(key.clone()), |reader| {
                        if repeated {
                            reader.duplicated.insert(reader.at.clone());
                        }
                        if own_line {
                            reader.annotated.insert(reader.at.clone());
                        }
                        reader.node(&value)
                    })?;
                    inside |= commented;
                    members.entry(key).or_insert(member);
                }
                return Ok(self.mark(Value::Map(members), inside));
            }
            CstNode::Container(CstContainerNode::Array(array)) => {
                let mut index = 0;
                self.note(&node.children(), |child| {
                    if child.is_trivia() || child.is_token() {
                        return None;
                    }
                    index += 1;
                    Some((Step::Index(index - 1), Vec::new()))
                });
                let mut inside = commented(&node.children());
                let mut elements = Vec::new();
                for (index, element) in array.elements().iter().enumerate() {
                    let (element, commented) =
                        self.within(Step::Index(index), |reader| reader.node(element))?;
                    inside |= commented;
                    elements.push(element);
                }
                return Ok(self.mark(Value::List(elements), inside));
            }
            CstNode::Leaf(CstLeafNode::StringLit(text)) => {
                Value::String(text.decoded_value().map_err(syntax)?)
            }
            CstNode::Leaf(CstLeafNode::NumberLit(number)) => number_value(&number.to_string())?,
            CstNode::Leaf(CstLeafNode::BooleanLit(boolean)) => Value::Boolean(boolean.value()),
            CstNode::Leaf(CstLeafNode::NullKeyword(_)) => Value::Null,
            _ => return Err(syntax(format_args!("unexpected `{node}`"))),
        };
        Ok((value, false))
    }

    /// Notes the comments among a container's `children`, whose members `member` names with
    /// the comments inside them: a line comment ending a member's line trails it,
    /// line comments on lines of their own go above the next member, and any other comment
    /// is loose in the container.
    fn note(
        &mut self,
        children: &[CstNode],
        mut member: impl FnMut(&CstNode) -> Option<(Step, Vec<String>)>,
    ) {
        let mut above = Vec::new();
        let mut line: Option<Vec<Step>> = None;
        let mut clean = true;
        let mut loose = Vec::new();
        for child in children {
            if let Some((step, inside)) = member(child) {
                let at = [self.at.as_slice(), &[step]].concat();
                let notes = self.notes.entry(at.clone()).or_default();
                notes.above.append(&mut above);
                notes.loose.extend(inside);
                line = Some(at);
                clean = false;
            } else if child.is_newline() {
                line = None;
                clean = true;
            } else if child.is_comment() {
                let text = child.to_string();
                let trailed = line
                    .as_ref()
                    .and_then(|at| self.notes.get_mut(at))
                    .filter(|notes| notes.trailing.is_none());
                match (text.starts_with("//"), trailed) {
                    (true, Some(notes)) => notes.trailing = Some(body(&text, "//").to_owned()),
                    (true, None) if clean => above.push(body(&text, "//").to_owned()),
                    _ => loose.extend(lines(child)),
                }
                clean = false;
            } else if !child.is_whitespace() {
                clean = false;
            }
        }
        loose.append(&mut above);
        if !loose.is_empty() {
            let notes = self.notes.entry(self.at.clone()).or_default();
            notes.loose.extend(loose);
        }
    }

    fn within<T>(&mut self, step: Step, read: impl FnOnce(&mut Self) -> T) -> T {
        self.at.push(step);
        let read = read(self);
        self.at.pop();
        read
    }

    fn mark(&mut self, value: Value, inside: bool) -> (Value, bool) {
        if inside {
            self.commented.insert(self.at.clone());
        }
        (value, inside)
    }
}

fn lines(comment: &CstNode) -> Vec<String> {
    let text = comment.to_string();
    let Some(block) = text.strip_prefix("/*") else {
        return vec![body(&text, "//").to_owned()];
    };
    block
        .trim_end_matches("*/")
        .lines()
        .map(|line| line.trim().trim_start_matches('*').trim())
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn commented(children: &[CstNode]) -> bool {
    children.iter().any(CstNode::is_comment)
}

/// Whether a comment follows `node` on its line, after its comma.
fn commented_after(node: &CstNode) -> bool {
    node.next_siblings()
        .take_while(|part| !part.is_newline() && (part.is_trivia() || part.is_token()))
        .any(|part| part.is_comment())
}

/// A JSON number: an integer when written without fraction or exponent, else a float.
fn number_value(text: &str) -> Result<Value, FormatError> {
    if text.contains(['.', 'e', 'E']) {
        return text.parse().map(Value::Float).map_err(syntax);
    }
    Ok(text
        .parse()
        .map_or_else(|_| Value::BigInteger(text.to_owned()), Value::Integer))
}

/// The text of `root` after `edit`.
fn apply(root: &CstRootNode, edit: &Edit) -> Option<String> {
    match edit {
        Edit::Replace { at, value } => {
            let value = encode(value)?;
            if let Some(text) = replace_on_line(root, at, &value) {
                return Some(text);
            }
            replace(root, at, value)?;
        }
        Edit::Create { at, value } => return create(root, at, encode(value)?),
        Edit::Remove { at } => return remove(root, at),
        Edit::Uncomment { at, slot, text } => return uncomment(root, at, *slot, text),
        Edit::Comment { at, slot, text } => {
            let member = member(root, at)?;
            return Some(comment(root, &member, *slot, text).unwrap_or_else(|| root.to_string()));
        }
        Edit::Carry { at, slot, text } => {
            let carried = places(at, *slot)
                .find_map(|(at, slot)| comment(root, &member(root, at)?, slot, text));
            return Some(carried.unwrap_or_else(|| root.to_string()));
        }
    }
    Some(root.to_string())
}

/// The property or element at `at`, with its key.
fn member(root: &CstRootNode, at: &[Step]) -> Option<CstNode> {
    let (last, parents) = at.split_last()?;
    let parent = locate(root, parents)?;
    match last {
        Step::Key(key) => Some(parent.as_object()?.get(key)?.into()),
        Step::Index(_) => child(&parent, last),
    }
}

/// The text of `root` without the line comment `text` in `slot` beside the member at `at`.
fn uncomment(root: &CstRootNode, at: &[Step], slot: Slot, text: &str) -> Option<String> {
    let member = member(root, at)?;
    let is_it = |part: &CstNode| part.is_comment() && body(&part.to_string(), "//") == text;
    let found = match slot {
        Slot::Trailing => member
            .next_siblings()
            .take_while(|part| !part.is_newline())
            .find(is_it),
        Slot::Above => member
            .previous_siblings()
            .take_while(CstNode::is_trivia)
            .find(is_it),
    };
    let mut written = root.to_string();
    let Some(comment) = found else {
        return Some(written);
    };
    let start = offset(&comment);
    let end = start + comment.to_string().len();
    let range = match slot {
        Slot::Trailing => written[..start].trim_end_matches([' ', '\t']).len()..end,
        Slot::Above => {
            let line = written[..start]
                .rfind('\n')
                .map_or(0, |newline| newline + 1);
            line..end + usize::from(written[end..].starts_with('\n'))
        }
    };
    written.replace_range(range, "");
    Some(written)
}

/// The text of `root` with the line comment `text` in `slot` beside `member`; `None` when the
/// member does not start its line or something follows it there.
fn comment(root: &CstRootNode, member: &CstNode, slot: Slot, text: &str) -> Option<String> {
    let mut written = root.to_string();
    let start = offset(member);
    let line = written[..start]
        .rfind('\n')
        .map_or(0, |newline| newline + 1);
    let comment = if text.is_empty() {
        "//".to_owned()
    } else {
        format!("// {text}")
    };
    match slot {
        Slot::Trailing => {
            let end = member.trailing_comma().map_or_else(
                || start + member.to_string().len(),
                |comma| offset(&comma.into()) + 1,
            );
            let rest = written[end..].split('\n').next().unwrap_or_default();
            if !rest.trim().is_empty() {
                return None;
            }
            written.insert_str(end, &format!(" {comment}"));
        }
        Slot::Above => {
            let indent = written[line..start].to_owned();
            if !indent.trim().is_empty() {
                return None;
            }
            written.insert_str(line, &format!("{indent}{comment}\n"));
        }
    }
    Some(written)
}

/// The text of `root` with `value` on the line of the object or list around it; `None` where
/// that one spans several lines.
fn replace_on_line(root: &CstRootNode, at: &[Step], value: &CstInputValue) -> Option<String> {
    let around = locate(root, at.split_last()?.1)?;
    if around.to_string().contains('\n') {
        return None;
    }
    let held = locate(root, at)?;
    let start = offset(&held);
    let mut text = root.to_string();
    text.replace_range(start..start + held.to_string().len(), &inline(value));
    Some(text)
}

fn replace(root: &CstRootNode, at: &[Step], value: CstInputValue) -> Option<()> {
    if at.is_empty() {
        root.set_value(value);
        return Some(());
    }
    match locate(root, at)? {
        CstNode::Container(CstContainerNode::Object(node)) => node.replace_with(value),
        CstNode::Container(CstContainerNode::Array(node)) => node.replace_with(value),
        CstNode::Leaf(CstLeafNode::StringLit(node)) => node.replace_with(value),
        CstNode::Leaf(CstLeafNode::NumberLit(node)) => node.replace_with(value),
        CstNode::Leaf(CstLeafNode::BooleanLit(node)) => node.replace_with(value),
        CstNode::Leaf(CstLeafNode::NullKeyword(node)) => node.replace_with(value),
        _ => None,
    }
    .map(drop)
}

/// Puts `value` in its place in its parent, creating missing parents around it.
fn create(root: &CstRootNode, at: &[Step], value: CstInputValue) -> Option<String> {
    let Some(mut parent) = root.value() else {
        root.set_value(nest(at, value));
        return Some(root.to_string());
    };
    let (last, parents) = at.split_last()?;
    for (depth, step) in parents.iter().enumerate() {
        match child(&parent, step) {
            Some(next) => parent = next,
            None => return insert(root, &parent, step, nest(&at[depth + 1..], value)),
        }
    }
    if matches!(last, Step::Key(_)) && child(&parent, last).is_some() {
        return None;
    }
    insert(root, &parent, last, value)
}

/// `value` inside the containers that the steps `below` it lead through.
fn nest(below: &[Step], value: CstInputValue) -> CstInputValue {
    below.iter().rev().fold(value, |inner, step| match step {
        Step::Key(key) => CstInputValue::Object(vec![(key.clone(), inner)]),
        Step::Index(_) => CstInputValue::Array(vec![inner]),
    })
}

fn insert(
    root: &CstRootNode,
    parent: &CstNode,
    step: &Step,
    value: CstInputValue,
) -> Option<String> {
    if let Some(text) = insert_on_line(root, parent, step, &value) {
        return Some(text);
    }
    match step {
        Step::Key(key) => drop(parent.as_object()?.append(key, value)),
        Step::Index(index) => drop(parent.as_array()?.insert(*index, value)),
    }
    Some(root.to_string())
}

/// The text of `root` with a member or element put in on the line of `parent`, in the spacing
/// of its last ones; `None` when `parent` is empty or spans several lines, which `CstObject`
/// and `CstArray` handle.
fn insert_on_line(
    root: &CstRootNode,
    parent: &CstNode,
    step: &Step,
    value: &CstInputValue,
) -> Option<String> {
    let (members, lines): (Vec<CstNode>, bool) = match step {
        Step::Key(_) => {
            let object = parent.as_object()?;
            let lines = object.children().iter().any(CstNode::is_newline);
            let members = object.properties().into_iter().map(CstNode::from);
            (members.collect(), lines)
        }
        Step::Index(_) => {
            let lines = parent.to_string().contains('\n');
            (parent.as_array()?.elements(), lines)
        }
    };
    if lines {
        return None;
    }
    let (last, earlier) = members.split_last()?;
    let name = match step {
        Step::Key(key) => {
            let colon: String = last
                .children()
                .iter()
                .skip(1)
                .take_while(|part| part.is_trivia() || part.is_token())
                .map(ToString::to_string)
                .collect();
            format!("{}{colon}", Json::from(key.as_str()))
        }
        Step::Index(_) => String::new(),
    };
    let space = earlier
        .last()
        .and_then(|previous| previous.trailing_comma()?.next_sibling()?.as_whitespace())
        .map_or_else(|| " ".to_owned(), |space| space.value());
    let member = format!("{name}{}", inline(value));
    let next = match step {
        Step::Key(_) => None,
        Step::Index(index) => members.get(*index),
    };
    let (position, inserted) = if let Some(next) = next {
        (offset(next), format!("{member},{space}"))
    } else if let Some(comma) = last.trailing_comma() {
        (offset(&comma.into()) + 1, format!("{space}{member},"))
    } else {
        (
            offset(last) + last.to_string().len(),
            format!(",{space}{member}"),
        )
    };
    let mut text = root.to_string();
    text.insert_str(position, &inserted);
    Some(text)
}

/// `value` as JSON on one line.
fn inline(value: &CstInputValue) -> String {
    match value {
        CstInputValue::Null => "null".to_owned(),
        CstInputValue::Bool(boolean) => boolean.to_string(),
        CstInputValue::Number(number) => number.clone(),
        CstInputValue::String(text) => Json::from(text.as_str()).to_string(),
        CstInputValue::Array(elements) => format!(
            "[{}]",
            elements.iter().map(inline).collect::<Vec<_>>().join(", ")
        ),
        CstInputValue::Object(members) if members.is_empty() => "{}".to_owned(),
        CstInputValue::Object(members) => format!(
            "{{ {} }}",
            members
                .iter()
                .map(|(key, member)| format!("{}: {}", Json::from(key.as_str()), inline(member)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The byte position of `node` in the text of its root.
fn offset(node: &CstNode) -> usize {
    let before = |node: &CstNode| -> usize {
        node.previous_siblings()
            .map(|sibling| sibling.to_string().len())
            .sum()
    };
    before(node)
        + node
            .ancestors()
            .map(|ancestor| before(&CstNode::Container(ancestor)))
            .sum::<usize>()
}

fn remove(root: &CstRootNode, at: &[Step]) -> Option<String> {
    let node = member(root, at)?;
    if let Some(text) = remove_keeping_comments(root, &node).or_else(|| remove_on_line(root, &node))
    {
        return Some(text);
    }
    node.remove();
    Some(root.to_string())
}

/// The text of `root` without `node`, its comma and the space up to the next member on its line,
/// of which `CstNode::remove` would leave the space; `None` when none follows there.
fn remove_on_line(root: &CstRootNode, node: &CstNode) -> Option<String> {
    let comma = CstNode::from(node.trailing_comma()?);
    let next = comma.next_siblings().find(|part| !part.is_whitespace())?;
    if next.is_trivia() || next.is_token() {
        return None;
    }
    let mut text = root.to_string();
    text.replace_range(offset(node)..offset(&next), "");
    Some(text)
}

/// The text of `root` without `node` and its comma when a comment shares its line, which
/// `CstNode::remove` would delete: a comment before it stays, and so does one ending the line,
/// where a last member gives up the previous member's comma instead of its own.
fn remove_keeping_comments(root: &CstRootNode, node: &CstNode) -> Option<String> {
    if let Some(text) = remove_before_inner_comment(root, node) {
        return Some(text);
    }
    let before: Vec<CstNode> = node
        .previous_siblings()
        .take_while(|part| part.is_trivia() && !part.is_newline())
        .collect();
    let comma = node.trailing_comma();
    let after: Vec<CstNode> = comma
        .clone()
        .map_or_else(|| node.clone(), CstNode::from)
        .next_siblings()
        .take_while(|part| !part.is_newline())
        .collect();
    let line_ends = after.iter().all(CstNode::is_trivia);
    let commented_before = before.iter().any(CstNode::is_comment);
    let commented_after = line_ends && after.iter().any(CstNode::is_comment);
    if !(commented_before || commented_after) {
        return None;
    }
    let spaces = |parts: &[CstNode]| -> usize {
        parts
            .iter()
            .take_while(|part| part.is_whitespace())
            .map(|part| part.to_string().len())
            .sum()
    };
    let end = comma.as_ref().map_or_else(
        || offset(node) + node.to_string().len(),
        |comma| offset(&comma.clone().into()) + 1,
    ) + spaces(&after);
    let start = offset(node)
        - if commented_before && line_ends {
            spaces(&before)
        } else {
            0
        };
    let mut text = root.to_string();
    text.replace_range(start..end, "");
    if comma.is_none()
        && let Some(previous) = node.previous_siblings().find(|part| !part.is_trivia())
        && previous.is_comma()
    {
        text.remove(offset(&previous));
    }
    Some(text)
}

/// The text of `root` without `node` and its comma, or a last member's previous comma, when a
/// comment sits between the member and that comma or its closing bracket: the comment stays.
fn remove_before_inner_comment(root: &CstRootNode, node: &CstNode) -> Option<String> {
    let comma = node.trailing_comma();
    let comment = node
        .next_siblings()
        .take_while(|part| match comma {
            Some(_) => !part.is_comma(),
            None => part.is_trivia() && !part.is_newline(),
        })
        .find(CstNode::is_comment)?;
    let previous = node
        .previous_siblings()
        .find(|part| !part.is_trivia())
        .filter(|part| comma.is_none() && part.is_comma());
    let mut text = root.to_string();
    if let Some(comma) = comma {
        text.remove(offset(&comma.into()));
    }
    text.replace_range(offset(node)..offset(&comment), "");
    if let Some(previous) = previous {
        text.remove(offset(&previous));
    }
    Some(text)
}

fn locate(root: &CstRootNode, at: &[Step]) -> Option<CstNode> {
    at.iter()
        .try_fold(root.value()?, |node, step| child(&node, step))
}

fn child(node: &CstNode, step: &Step) -> Option<CstNode> {
    match step {
        Step::Key(key) => node.as_object()?.get(key)?.value(),
        Step::Index(index) => node.as_array()?.elements().get(*index).cloned(),
    }
}

fn encode(value: &Value) -> Option<CstInputValue> {
    Some(match value {
        Value::Map(members) => CstInputValue::Object(
            members
                .iter()
                .map(|(key, member)| Some((key.clone(), encode(member)?)))
                .collect::<Option<_>>()?,
        ),
        Value::List(elements) => {
            CstInputValue::Array(elements.iter().map(encode).collect::<Option<_>>()?)
        }
        Value::String(text) => CstInputValue::String(text.clone()),
        Value::Integer(integer) => CstInputValue::Number(integer.to_string()),
        Value::BigInteger(text) => CstInputValue::Number(text.clone()),
        Value::Float(float) => CstInputValue::Number(Number::from_f64(*float)?.to_string()),
        Value::Boolean(boolean) => CstInputValue::Bool(*boolean),
        Value::Null => CstInputValue::Null,
        Value::Datetime(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::{edit, encodable, parse};
    use crate::comment::Slot;
    use crate::error::FormatError;
    use crate::format::{self, Edit, Format, Notes, Step};
    use crate::value::{Datetime, Value};

    fn at(keys: &[&str]) -> Vec<Step> {
        keys.iter()
            .map(|key| Step::Key((*key).to_owned()))
            .collect()
    }

    fn element(keys: &[&str], index: usize) -> Vec<Step> {
        let mut steps = at(keys);
        steps.push(Step::Index(index));
        steps
    }

    fn text(text: &str) -> Value {
        Value::String(text.to_owned())
    }

    fn map<const N: usize>(members: [(&str, Value); N]) -> Value {
        Value::Map(
            members
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect::<BTreeMap<_, _>>(),
        )
    }

    fn edited(source: &str, edits: &[Edit]) -> String {
        String::from_utf8(format::edit(Format::Json, source.as_bytes(), edits).unwrap()).unwrap()
    }

    #[test]
    fn parse_reads_jsonc_values_comments_inside_values_and_duplicate_keys() {
        let empty = parse(b"").unwrap();
        assert_eq!(empty.value, map([]));
        assert!(empty.commented.is_empty());
        assert!(empty.duplicated.is_empty());

        let document = parse(
            br#"// leading
{
  "title": "q\"\u00e9", // trailing
  "numbers": [1, -3, 1.5, 9223372036854775807, 9223372036854775808],
  "args": [
    "a", // pinned
    "b",
  ],
  "server": {
    /* about on */
    "on": true,
  },
  "plain": { "off": false, "none": null },
}
"#,
        )
        .unwrap();
        assert_eq!(
            document.value,
            map([
                ("title", text("q\"\u{e9}")),
                (
                    "numbers",
                    Value::List(vec![
                        Value::Integer(1),
                        Value::Integer(-3),
                        Value::Float(1.5),
                        Value::Integer(i64::MAX),
                        Value::BigInteger("9223372036854775808".to_owned()),
                    ]),
                ),
                ("args", Value::List(vec![text("a"), text("b")])),
                ("server", map([("on", Value::Boolean(true))])),
                (
                    "plain",
                    map([("off", Value::Boolean(false)), ("none", Value::Null)]),
                ),
            ]),
        );
        assert!(document.commented.contains(&at(&["args"])));
        assert!(document.commented.contains(&at(&["server"])));
        for quiet in [at(&["title"]), at(&["numbers"]), at(&["plain"])] {
            assert!(
                !document.commented.contains(&quiet),
                "{quiet:?} holds no comment inside",
            );
        }
        assert!(document.duplicated.is_empty());

        let repeated = parse(br#"{"a": 1, "a": 2, "o": {"k": 1, "k": 1, "u": 0}}"#).unwrap();
        assert_eq!(
            repeated.duplicated,
            BTreeSet::from([at(&["a"]), at(&["o", "k"])]),
        );

        assert!(matches!(
            parse(br#"{"a": }"#),
            Err(FormatError::Syntax { .. })
        ));

        let datetime = Value::Datetime(Datetime::parse("1979-05-27").unwrap());
        assert!(encodable(&map([
            ("none", Value::Null),
            ("list", Value::List(vec![Value::Null, text("x")])),
        ])));
        assert!(!encodable(&datetime));
        assert!(!encodable(&map([(
            "deep",
            Value::List(vec![map([("when", datetime)])]),
        )])));
    }

    #[test]
    fn parse_notes_the_comments_beside_each_value() {
        let document = format::parse(
            Format::Json,
            b"{\n  // the editor\n  \"editor\": {\n    \"tab\": 2, // two\n    \"wrap\": true /* why */\n  },\n  \"list\": [\n    \"a\", // pin\n    // b next\n    \"b\"\n    // stray\n  ]\n}\n",
        )
        .unwrap();
        let notes = |above: &[&str], trailing: Option<&str>, loose: &[&str]| Notes {
            above: above.iter().map(|line| (*line).to_owned()).collect(),
            trailing: trailing.map(str::to_owned),
            loose: loose.iter().map(|line| (*line).to_owned()).collect(),
        };
        assert_eq!(
            document.notes,
            BTreeMap::from([
                (at(&["editor"]), notes(&["the editor"], None, &["why"])),
                (at(&["editor", "tab"]), notes(&[], Some("two"), &[])),
                (at(&["list"]), notes(&[], None, &["stray"])),
                (element(&["list"], 0), notes(&[], Some("pin"), &[])),
                (element(&["list"], 1), notes(&["b next"], None, &[])),
            ])
        );
    }

    #[test]
    fn edit_takes_out_and_puts_in_comments_beside_values() {
        let comment = |at: Vec<Step>, slot, text: &str| Edit::Comment {
            at,
            slot,
            text: text.to_owned(),
        };
        let uncomment = |at: Vec<Step>, slot, text: &str| Edit::Uncomment {
            at,
            slot,
            text: text.to_owned(),
        };
        let source = "{\n  // mine\n  \"a\": 1, // v1\n  \"b\": [\n    \"x\"\n  ]\n}\n";
        assert_eq!(
            edited(
                source,
                &[
                    uncomment(at(&["a"]), Slot::Trailing, "v1"),
                    uncomment(at(&["a"]), Slot::Above, "mine"),
                    comment(at(&["a"]), Slot::Trailing, "v2"),
                    comment(element(&["b"], 0), Slot::Trailing, "pin"),
                    comment(at(&["b"]), Slot::Above, "the list"),
                ],
            ),
            "{\n  \"a\": 1, // v2\n  // the list\n  \"b\": [\n    \"x\" // pin\n  ]\n}\n",
        );
        let inline = "{ \"a\": 1, \"b\": 2 }\n";
        assert_eq!(
            edited(
                inline,
                &[
                    comment(at(&["a"]), Slot::Trailing, "no room"),
                    comment(at(&["b"]), Slot::Above, "no line"),
                ],
            ),
            inline,
        );
    }

    #[test]
    fn edit_replaces_and_removes_units_in_place_keeping_order_comments_and_trailing_commas() {
        let source = r#"{
  // about owner
  "owner": "me", // mine
  // about gone
  "gone": 1,
  "list": [
    "a", // first
    "b",
    "c",
  ],
  "keep": { "only": "x" },
  // about next
  "next": true,
}
"#;
        let output = edited(
            source,
            &[
                Edit::Replace {
                    at: at(&["owner"]),
                    value: text("you"),
                },
                Edit::Remove { at: at(&["gone"]) },
                Edit::Remove {
                    at: element(&["list"], 1),
                },
                Edit::Replace {
                    at: element(&["list"], 2),
                    value: text("C"),
                },
                Edit::Remove { at: at(&["next"]) },
            ],
        );
        assert_eq!(
            output,
            r#"{
  // about owner
  "owner": "you", // mine
  // about gone
  "list": [
    "a", // first
    "C",
  ],
  "keep": { "only": "x" },
  // about next
}
"#,
        );

        assert_eq!(
            edited(
                "{\"a\": 1, // keep\n \"b\": 2}",
                &[Edit::Remove { at: at(&["a"]) }],
            ),
            "{// keep\n \"b\": 2}",
        );

        let emptied = edited(
            r#"{"keep": {"only": "x"}, "other": 1}"#,
            &[Edit::Remove {
                at: at(&["keep", "only"]),
            }],
        );
        assert_eq!(
            parse(emptied.as_bytes()).unwrap().value,
            map([("keep", map([])), ("other", Value::Integer(1))]),
        );
    }

    const NESTED: &str = r#"{
    "a": {
        "x": 1
    },
    "list": [1, 2]
}
"#;

    #[test]
    fn edit_creates_units_at_the_end_of_their_parent_in_sibling_style() {
        assert_eq!(
            edited(
                NESTED,
                &[
                    Edit::Create {
                        at: at(&["a", "z"]),
                        value: Value::Integer(3),
                    },
                    Edit::Create {
                        at: element(&["list"], 2),
                        value: Value::Integer(3),
                    },
                    Edit::Create {
                        at: at(&["b", "c"]),
                        value: Value::Boolean(true),
                    },
                ],
            ),
            r#"{
    "a": {
        "x": 1,
        "z": 3
    },
    "list": [1, 2, 3],
    "b": {
        "c": true
    }
}
"#,
        );

        assert_eq!(
            edited(
                r#"{
  "tail": [
    "p", // pinned
  ],
  // last
  "end": 1,
}
"#,
                &[
                    Edit::Create {
                        at: element(&["tail"], 1),
                        value: text("q"),
                    },
                    Edit::Create {
                        at: at(&["new"]),
                        value: text("v"),
                    },
                ],
            ),
            r#"{
  "tail": [
    "p", // pinned
    "q",
  ],
  // last
  "end": 1,
  "new": "v",
}
"#,
        );

        assert_eq!(
            edited(
                r#"{"keep": { "only": "x" }, "z": 1}"#,
                &[Edit::Create {
                    at: at(&["keep", "w"]),
                    value: Value::Integer(1),
                }],
            ),
            r#"{"keep": { "only": "x", "w": 1 }, "z": 1}"#,
        );
        assert_eq!(
            edited(
                r#"{"a": 1}"#,
                &[Edit::Create {
                    at: at(&["b"]),
                    value: Value::Integer(1),
                }],
            ),
            r#"{"a": 1, "b": 1}"#,
        );
    }

    #[test]
    fn edits_of_a_list_or_object_on_one_line_leave_it_on_one_line() {
        let list = |index| element(&["x"], index);
        let table = map([("id", text("a")), ("n", Value::Integer(1))]);
        let append = |index, value: &Value| Edit::Create {
            at: list(index),
            value: value.clone(),
        };
        let remove = |at| Edit::Remove { at };
        for (source, edits, output) in [
            (
                r#"{"x": ["a", "b", "c"]}"#,
                vec![remove(list(0))],
                r#"{"x": ["b", "c"]}"#,
            ),
            (
                r#"{"x": [ "a", "b", "c" ]}"#,
                vec![remove(list(0)), remove(list(1))],
                r#"{"x": [ "c" ]}"#,
            ),
            (
                r#"{"x": ["a", "b", "c"]}"#,
                vec![remove(list(1)), remove(list(2))],
                r#"{"x": ["a"]}"#,
            ),
            (
                r#"{"x": 1, "y": 2}"#,
                vec![remove(at(&["x"]))],
                r#"{"y": 2}"#,
            ),
            (
                r#"{"x": 1, "y": 2}"#,
                vec![Edit::Replace {
                    at: at(&["x"]),
                    value: Value::List(vec![table.clone()]),
                }],
                r#"{"x": [{ "id": "a", "n": 1 }], "y": 2}"#,
            ),
            (
                r#"{"x": ["a", "b"]}"#,
                vec![append(2, &table)],
                r#"{"x": ["a", "b", { "id": "a", "n": 1 }]}"#,
            ),
            (
                r#"{"x": ["a","b",]}"#,
                vec![append(2, &table)],
                r#"{"x": ["a","b", { "id": "a", "n": 1 },]}"#,
            ),
            (
                r#"{"x": ["a", "b"]}"#,
                vec![append(2, &table), remove(list(0)), remove(list(1))],
                r#"{"x": [{ "id": "a", "n": 1 }]}"#,
            ),
        ] {
            assert_eq!(edited(source, &edits), output, "{source}");
        }
        let table_over_lines = "{\"x\": [{\n  \"id\": \"b\"\n}]}";
        let appended = edited(table_over_lines, &[append(1, &table)]);
        assert!(appended.contains("\"n\": 1\n"), "{appended}");
    }

    #[test]
    fn edit_appends_list_creates_at_the_original_length_only() {
        assert_eq!(
            edited(
                NESTED,
                &[
                    Edit::Create {
                        at: element(&["list"], 2),
                        value: Value::Integer(3),
                    },
                    Edit::Create {
                        at: element(&["list"], 2),
                        value: Value::Integer(4),
                    },
                ],
            ),
            NESTED.replace("[1, 2]", "[1, 2, 3, 4]"),
        );
        for (source, unfit) in [
            ("[1]", vec![Step::Index(0)]),
            (NESTED, element(&["list"], 5)),
            (NESTED, element(&["missing"], 1)),
        ] {
            assert_eq!(
                format::edit(
                    Format::Json,
                    source.as_bytes(),
                    &[Edit::Create {
                        at: unfit,
                        value: Value::Integer(2),
                    }],
                ),
                Err(FormatError::UnfitEdit),
            );
        }
    }

    #[test]
    fn edit_writes_floats_that_parse_back_as_the_same_floats() {
        for float in [1e16, 1e300, 1.0, 0.5] {
            let written = edited(
                "{}",
                &[Edit::Create {
                    at: at(&["f"]),
                    value: Value::Float(float),
                }],
            );
            assert_eq!(
                parse(written.as_bytes()).unwrap().value,
                map([("f", Value::Float(float))]),
            );
        }
        assert!(!encodable(&Value::Float(f64::NAN)));
    }

    #[test]
    fn edit_writes_a_new_file_in_default_style() {
        assert_eq!(
            edited(
                "",
                &[
                    Edit::Create {
                        at: at(&["top"]),
                        value: Value::Integer(1),
                    },
                    Edit::Create {
                        at: at(&["tool", "owner"]),
                        value: text("you"),
                    },
                ],
            ),
            r#"{
  "top": 1,
  "tool": {
    "owner": "you"
  }
}
"#,
        );
        let args = edited(
            "",
            &[Edit::Create {
                at: element(&["args"], 0),
                value: text("--fix"),
            }],
        );
        assert!(args.ends_with("}\n") && !args.ends_with("\n\n"), "{args:?}");
        assert_eq!(
            parse(args.as_bytes()).unwrap().value,
            map([("args", Value::List(vec![text("--fix")]))]),
        );
    }

    #[test]
    fn edit_refuses_unfit_edits() {
        for unfit in [
            Edit::Create {
                at: at(&["a", "x", "deep"]),
                value: Value::Integer(1),
            },
            Edit::Replace {
                at: element(&["list"], 5),
                value: Value::Integer(1),
            },
            Edit::Remove {
                at: at(&["a", "missing"]),
            },
        ] {
            assert_eq!(
                edit(NESTED.as_bytes(), &[unfit]),
                Err(FormatError::UnfitEdit),
            );
        }
    }

    #[test]
    fn edit_removes_a_member_keeping_the_comments_on_its_line() {
        let remove = |source: &str, keys: &[&str]| edited(source, &[Edit::Remove { at: at(keys) }]);
        assert_eq!(
            remove("{\n  \"a\": 1, // note\n  \"b\": 2\n}\n", &["a"]),
            "{\n  // note\n  \"b\": 2\n}\n",
        );
        assert_eq!(
            remove("{\n  \"b\": 2,\n  \"a\": 1 // note\n}\n", &["a"]),
            "{\n  \"b\": 2\n  // note\n}\n",
        );
        assert_eq!(
            remove("{\n  \"a\": 1 // note\n}\n", &["a"]),
            "{\n  // note\n}\n",
        );
        assert_eq!(
            remove("{\n  /* blk */ \"a\": 1,\n  \"b\": 2\n}\n", &["a"]),
            "{\n  /* blk */\n  \"b\": 2\n}\n",
        );
        assert_eq!(
            remove("{\n  \"b\": 2,\n  /* blk */ \"a\": 1\n}\n", &["a"]),
            "{\n  \"b\": 2\n  /* blk */\n}\n",
        );
        assert_eq!(
            remove("{ /* blk */ \"a\": 1, \"b\": 2 }\n", &["a"]),
            "{ /* blk */ \"b\": 2 }\n",
        );
    }
}
