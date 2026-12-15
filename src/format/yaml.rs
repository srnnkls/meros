use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{Display, Write};
use std::ops::Range;

use saphyr_parser::{Event, Parser, ScalarStyle, Span, StrInput, Tag};

use super::{Document, Edit, Notes, Step, body};
use crate::comment::Slot;
use crate::error::{FormatError, YamlFeature};
use crate::value::Value;

/// The document as a value with the compound values holding a comment inside them and the
/// values whose first line ends in a comment; duplicate keys make it unsupported, so it
/// marks none.
pub(crate) fn parse(bytes: &[u8]) -> Result<Document, FormatError> {
    let root = read(bytes)?;
    let mut commented = BTreeSet::new();
    let mut annotated = BTreeSet::new();
    mark(&root, &mut Vec::new(), &mut commented, &mut annotated);
    let mut notes = BTreeMap::new();
    note(&root, &mut Vec::new(), &mut notes);
    Ok(Document {
        value: root.node.into_value(),
        commented,
        annotated,
        duplicated: BTreeSet::new(),
        notes,
    })
}

pub(crate) fn edit<'a>(
    bytes: &[u8],
    edits: impl IntoIterator<Item = &'a Edit>,
) -> Result<Vec<u8>, FormatError> {
    let mut root = read(bytes)?;
    for edit in edits {
        apply(&mut root, edit).ok_or(FormatError::UnfitEdit)?;
    }
    let mut text = String::new();
    document(&mut text, &root);
    Ok(text.into_bytes())
}

pub(crate) fn encodable(value: &Value) -> bool {
    encode(value).is_some()
}

/// A YAML node in document order, each scalar with the YAML text it is written as: a read
/// scalar's source text where that stays on one line or is a block scalar's, else its rendering.
enum Node {
    Map(Vec<(Key, Entry)>),
    List(Vec<Entry>),
    Scalar { value: Value, text: String },
}

impl Node {
    fn into_value(self) -> Value {
        match self {
            Self::Map(members) => Value::Map(
                members
                    .into_iter()
                    .map(|(key, member)| (key.text, member.node.into_value()))
                    .collect(),
            ),
            Self::List(elements) => Value::List(
                elements
                    .into_iter()
                    .map(|element| element.node.into_value())
                    .collect(),
            ),
            Self::Scalar { value, .. } => value,
        }
    }

    fn children(&self) -> Vec<(Step, &Entry)> {
        match self {
            Self::Map(members) => members
                .iter()
                .map(|(key, member)| (Step::Key(key.text.clone()), member))
                .collect(),
            Self::List(elements) => elements
                .iter()
                .enumerate()
                .map(|(index, element)| (Step::Index(index), element))
                .collect(),
            Self::Scalar { .. } => Vec::new(),
        }
    }

    fn is_block(&self) -> bool {
        match self {
            Self::Map(members) => !members.is_empty(),
            Self::List(elements) => !elements.is_empty(),
            Self::Scalar { .. } => false,
        }
    }
}

/// A mapping key: a plain key is written back as read, any other quoted where needed.
struct Key {
    text: String,
    plain: bool,
}

impl Key {
    fn new(text: String) -> Self {
        Self { text, plain: false }
    }
}

/// The document root, a map member or a list element, with the comments that go with it.
struct Entry {
    node: Node,
    comments: Comments,
}

impl Entry {
    fn new(node: Node) -> Self {
        Self {
            node,
            comments: Comments::default(),
        }
    }
}

/// Comment lines above an entry, comments ending its first line, and comment lines below it.
#[derive(Default)]
struct Comments {
    above: Vec<String>,
    trailing: Vec<String>,
    below: Vec<String>,
}

impl Comments {
    fn is_empty(&self) -> bool {
        self.above.is_empty() && self.trailing.is_empty() && self.below.is_empty()
    }

    fn into_lines(self) -> Vec<String> {
        [self.above, self.trailing, self.below].concat()
    }
}

/// The single document of `bytes` with its comments; an empty stream is an empty map.
fn read(bytes: &[u8]) -> Result<Entry, FormatError> {
    let text = std::str::from_utf8(bytes).map_err(syntax)?;
    let mut reader = Reader {
        text,
        offsets: text
            .char_indices()
            .map(|(offset, _)| offset)
            .chain([text.len()])
            .collect(),
        events: Parser::new_from_str(text),
        scalars: Vec::new(),
        starts: Vec::new(),
    };
    let mut root = Entry::new(reader.stream()?);
    assign(&mut root, &mut reader.attach().into_iter());
    Ok(root)
}

/// Hands out `comments` to `entry` and the entries inside it in document order.
fn assign(entry: &mut Entry, comments: &mut impl Iterator<Item = Comments>) {
    entry.comments = comments.next().unwrap_or_default();
    match &mut entry.node {
        Node::Map(members) => {
            for (_, member) in members {
                assign(member, comments);
            }
        }
        Node::List(elements) => {
            for element in elements {
                assign(element, comments);
            }
        }
        Node::Scalar { .. } => {}
    }
}

/// Whether `entry` holds a comment, marking each compound value at or below `at` that
/// holds one inside it, and each value whose first line ends in one as annotated.
fn mark(
    entry: &Entry,
    at: &mut Vec<Step>,
    commented: &mut BTreeSet<Vec<Step>>,
    annotated: &mut BTreeSet<Vec<Step>>,
) -> bool {
    let mut inside = false;
    for (step, child) in entry.node.children() {
        at.push(step);
        inside |= mark(child, at, commented, annotated);
        at.pop();
    }
    if inside {
        commented.insert(at.clone());
    }
    if !entry.comments.trailing.is_empty() {
        annotated.insert(at.clone());
    }
    inside || !entry.comments.is_empty()
}

/// Notes the comments of `entry` and of every entry inside it by position; comment lines
/// below an entry count as loose in its parent.
fn note(entry: &Entry, at: &mut Vec<Step>, notes: &mut BTreeMap<Vec<Step>, Notes>) {
    let mut loose = 0;
    for (step, child) in entry.node.children() {
        loose += child.comments.below.len();
        at.push(step);
        note(child, at, notes);
        at.pop();
    }
    let mut trailing = entry
        .comments
        .trailing
        .iter()
        .map(|comment| body(comment, "#"));
    let found = Notes {
        above: entry
            .comments
            .above
            .iter()
            .map(|comment| body(comment, "#").to_owned())
            .collect(),
        trailing: trailing.next().map(str::to_owned),
        loose: loose + trailing.count(),
    };
    if found != Notes::default() {
        notes.insert(at.clone(), found);
    }
}

fn syntax(error: impl Display) -> FormatError {
    FormatError::Syntax {
        message: error.to_string(),
    }
}

struct Reader<'input> {
    text: &'input str,
    /// The byte offset of each character position, and the text's length last.
    offsets: Vec<usize>,
    events: Parser<'input, StrInput<'input>>,
    /// Character ranges of scalar content, where a `#` starts no comment.
    scalars: Vec<Range<usize>>,
    /// The character position where each entry starts, in document order, so ascending.
    starts: Vec<usize>,
}

impl<'input> Reader<'input> {
    fn next(&mut self) -> Result<(Event<'input>, Span), FormatError> {
        self.events
            .next_event()
            .ok_or_else(|| syntax("unexpected end of the stream"))?
            .map_err(syntax)
    }

    fn stream(&mut self) -> Result<Node, FormatError> {
        self.next()?;
        let root = match self.next()?.0 {
            Event::StreamEnd => {
                self.starts.push(0);
                return Ok(Node::Map(Vec::new()));
            }
            Event::DocumentStart(_) => {
                let (event, span) = self.next()?;
                self.starts.push(span.start.index());
                self.node(event, span)?
            }
            event => return Err(syntax(format_args!("unexpected {event:?}"))),
        };
        self.next()?;
        match self.next()?.0 {
            Event::StreamEnd => Ok(root),
            _ => Err(FormatError::UnsupportedYaml(YamlFeature::MultipleDocuments)),
        }
    }

    fn node(&mut self, event: Event<'input>, span: Span) -> Result<Node, FormatError> {
        match event {
            Event::Scalar(text, style, anchor, tag) => {
                bare(anchor, tag.as_deref())?;
                let end = self.cover(span, style);
                let source = &self.text[self.offsets[span.start.index()]..self.offsets[end]];
                let kept = match style {
                    ScalarStyle::Literal | ScalarStyle::Folded => block_text(source, &text),
                    _ => (!source.contains('\n')).then(|| source.to_owned()),
                };
                let value = match style {
                    ScalarStyle::Plain => resolve(&text),
                    _ => Value::String(text.into_owned()),
                };
                match kept {
                    Some(text) => Ok(Node::Scalar { value, text }),
                    None => encode(&value)
                        .ok_or_else(|| syntax(format_args!("unwritable scalar {value:?}"))),
                }
            }
            Event::SequenceStart(anchor, tag) => {
                bare(anchor, tag.as_deref())?;
                let mut elements = Vec::new();
                loop {
                    match self.next()? {
                        (Event::SequenceEnd, _) => return Ok(Node::List(elements)),
                        (event, span) => {
                            self.starts.push(span.start.index());
                            elements.push(Entry::new(self.node(event, span)?));
                        }
                    }
                }
            }
            Event::MappingStart(anchor, tag) => {
                bare(anchor, tag.as_deref())?;
                let mut members = Vec::new();
                let mut texts = BTreeSet::new();
                let mut values = BTreeSet::new();
                loop {
                    let key = match self.next()? {
                        (Event::MappingEnd, _) => return Ok(Node::Map(members)),
                        (Event::Scalar(key, style, anchor, tag), span) => {
                            bare(anchor, tag.as_deref())?;
                            self.starts.push(span.start.index());
                            self.cover(span, style);
                            Key {
                                text: key.into_owned(),
                                plain: style == ScalarStyle::Plain,
                            }
                        }
                        (Event::Alias(_), _) => {
                            return Err(FormatError::UnsupportedYaml(YamlFeature::Alias));
                        }
                        _ => return Err(syntax("a mapping key that is no scalar")),
                    };
                    let value = if key.plain {
                        resolve(&key.text)
                    } else {
                        Value::String(key.text.clone())
                    };
                    let value = render(&value)
                        .ok_or_else(|| syntax(format_args!("unwritable key {value:?}")))?;
                    if !texts.insert(key.text.clone()) || !values.insert(value) {
                        return Err(FormatError::UnsupportedYaml(YamlFeature::DuplicateKey));
                    }
                    let (event, span) = self.next()?;
                    members.push((key, Entry::new(self.node(event, span)?)));
                }
            }
            Event::Alias(_) => Err(FormatError::UnsupportedYaml(YamlFeature::Alias)),
            event => Err(syntax(format_args!("unexpected {event:?}"))),
        }
    }

    /// Whether the character position `index` is inside a scalar's content; scalars are
    /// recorded in document order.
    fn in_scalar(&self, index: usize) -> bool {
        let after = self.scalars.partition_point(|scalar| scalar.start <= index);
        after
            .checked_sub(1)
            .is_some_and(|last| self.scalars[last].contains(&index))
    }

    /// The text from the character position `start` on.
    fn from(&self, start: usize) -> &'input str {
        &self.text[self.offsets[start]..]
    }

    /// Records a scalar's content, where a block scalar's header line and the rest of a quoted
    /// scalar's last line may end in a comment; the position where the scalar ends.
    fn cover(&mut self, span: Span, style: ScalarStyle) -> usize {
        let mut start = span.start.index();
        let mut end = span.end.index();
        match style {
            ScalarStyle::Literal | ScalarStyle::Folded => {
                start += self
                    .from(start)
                    .chars()
                    .position(|char| char == '\n')
                    .unwrap_or_default();
            }
            ScalarStyle::SingleQuoted | ScalarStyle::DoubleQuoted => {
                let quote = if style == ScalarStyle::SingleQuoted {
                    '\''
                } else {
                    '"'
                };
                let mut chars = (start + 1..).zip(self.from(start + 1).chars()).peekable();
                while let Some((index, char)) = chars.next() {
                    if quote == '"' && char == '\\' {
                        chars.next();
                    } else if char == quote {
                        if quote == '\'' && chars.next_if(|(_, next)| *next == '\'').is_some() {
                            continue;
                        }
                        end = index + 1;
                        break;
                    }
                }
            }
            ScalarStyle::Plain => {}
        }
        self.scalars.push(start..end);
        end
    }

    /// Each entry's comments: a comment alone on its line goes above the next entry, any
    /// other trails the entry before it; comments after the last entry go below the root.
    fn attach(&self) -> Vec<Comments> {
        let mut comments: Vec<Comments> = self.starts.iter().map(|_| Comments::default()).collect();
        for (position, alone, text) in self.comments() {
            let next = self.starts.partition_point(|start| *start < position);
            let trailed = next.checked_sub(1).filter(|_| !alone);
            let above = match (next < self.starts.len()).then_some(next) {
                Some(0) if self.starts.get(1) == self.starts.first() => Some(1),
                above => above,
            };
            match (trailed, above) {
                (Some(entry), _) => comments[entry].trailing.push(text),
                (None, Some(entry)) => comments[entry].above.push(text),
                (None, None) => comments[0].below.push(text),
            }
        }
        comments
    }

    /// Each comment's position, whether it stands alone on its line, and its text: a `#`
    /// outside every scalar starts one, as anchors, aliases and tags are refused.
    fn comments(&self) -> Vec<(usize, bool, String)> {
        let mut comments = Vec::new();
        let mut alone = true;
        let mut chars = self.text.chars().enumerate();
        while let Some((index, char)) = chars.next() {
            match char {
                '\n' => alone = true,
                '#' if !self.in_scalar(index) => {
                    let text: String = chars
                        .by_ref()
                        .map(|(_, char)| char)
                        .take_while(|char| *char != '\n')
                        .collect();
                    comments.push((index, alone, format!("#{}", text.trim_end())));
                    alone = true;
                }
                char if !char.is_whitespace() => alone = false,
                _ => {}
            }
        }
        comments
    }
}

/// A block scalar's header and its body lines without their indentation, which the writer
/// indents to the scalar's new place; `None` when the header gives the indentation or the
/// body would not read back as `content`.
fn block_text(source: &str, content: &str) -> Option<String> {
    let (header, body) = source.split_once('\n')?;
    let header = header.split('#').next().unwrap_or_default().trim_end();
    if header.contains(|char: char| char.is_ascii_digit()) {
        return None;
    }
    let mut lines: Vec<&str> = body.split('\n').collect();
    lines.pop();
    if !header.contains('+') {
        while lines.last().is_some_and(|line| line.trim().is_empty()) {
            lines.pop();
        }
    }
    let indentation = lines
        .iter()
        .find(|line| !line.trim().is_empty())
        .map_or(0, |line| line.len() - line.trim_start_matches(' ').len());
    let lines: Vec<&str> = lines
        .iter()
        .map(|line| {
            let spaces = line.len() - line.trim_start_matches(' ').len();
            &line[spaces.min(indentation)..]
        })
        .collect();
    let text = format!("{header}\n{}", lines.join("\n"));
    let mut written = String::from("k: ");
    scalar(&mut written, &text, &Comments::default(), 2);
    let mut events = Parser::new_from_str(&written);
    let read = std::iter::from_fn(|| events.next_event())
        .filter_map(Result::ok)
        .filter_map(|(event, _)| match event {
            Event::Scalar(text, ..) => Some(text),
            _ => None,
        })
        .nth(1)?;
    (read == content).then_some(text)
}

/// Refuses a node carrying an anchor or a tag.
fn bare(anchor: usize, tag: Option<&Tag>) -> Result<(), FormatError> {
    if anchor != 0 {
        return Err(FormatError::UnsupportedYaml(YamlFeature::Anchor));
    }
    if tag.is_some() {
        return Err(FormatError::UnsupportedYaml(YamlFeature::Tag));
    }
    Ok(())
}

/// A plain scalar's value under the YAML 1.2 core schema.
fn resolve(text: &str) -> Value {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => Value::Null,
        "true" | "True" | "TRUE" => Value::Boolean(true),
        "false" | "False" | "FALSE" => Value::Boolean(false),
        ".nan" | ".NaN" | ".NAN" => Value::Float(f64::NAN),
        _ => integer(text)
            .or_else(|| float(text).map(Value::Float))
            .unwrap_or_else(|| Value::String(text.to_owned())),
    }
}

fn integer(text: &str) -> Option<Value> {
    let (digits, radix) = if let Some(digits) = text.strip_prefix("0o") {
        (digits, 8)
    } else if let Some(digits) = text.strip_prefix("0x") {
        (digits, 16)
    } else {
        (text.strip_prefix(['-', '+']).unwrap_or(text), 10)
    };
    if digits.is_empty() || !digits.chars().all(|digit| digit.is_digit(radix)) {
        return None;
    }
    let integer = if radix == 10 {
        text.parse()
    } else {
        i64::from_str_radix(digits, radix)
    };
    Some(integer.map_or_else(|_| Value::BigInteger(text.to_owned()), Value::Integer))
}

fn float(text: &str) -> Option<f64> {
    let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
    if matches!(unsigned, ".inf" | ".Inf" | ".INF") {
        return Some(if text.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
    }
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    let (mantissa, exponent) = unsigned
        .split_once(['e', 'E'])
        .map_or((unsigned, None), |(mantissa, exponent)| {
            (mantissa, Some(exponent))
        });
    let mantissa = match mantissa.split_once('.') {
        Some((whole, fraction)) => {
            digits(whole) && digits(fraction) && !(whole.is_empty() && fraction.is_empty())
        }
        None => !mantissa.is_empty() && digits(mantissa),
    };
    let exponent = exponent.is_none_or(|exponent| {
        let exponent = exponent.strip_prefix(['-', '+']).unwrap_or(exponent);
        !exponent.is_empty() && digits(exponent)
    });
    if mantissa && exponent {
        text.parse().ok()
    } else {
        None
    }
}

fn encode(value: &Value) -> Option<Node> {
    Some(match value {
        Value::Map(members) => Node::Map(
            members
                .iter()
                .map(|(key, member)| Some((Key::new(key.clone()), Entry::new(encode(member)?))))
                .collect::<Option<_>>()?,
        ),
        Value::List(elements) => Node::List(
            elements
                .iter()
                .map(|element| encode(element).map(Entry::new))
                .collect::<Option<_>>()?,
        ),
        scalar => Node::Scalar {
            text: render(scalar)?,
            value: scalar.clone(),
        },
    })
}

/// A scalar `value` as YAML text that reads back as that value.
fn render(value: &Value) -> Option<String> {
    Some(match value {
        Value::String(text) => string(text),
        Value::Integer(integer) => integer.to_string(),
        Value::BigInteger(text) => text.clone(),
        Value::Float(float) if float.is_nan() => ".nan".to_owned(),
        Value::Float(float) if float.is_infinite() => if float.is_sign_negative() {
            "-.inf"
        } else {
            ".inf"
        }
        .to_owned(),
        Value::Float(float) => format!("{float:?}"),
        Value::Boolean(boolean) => boolean.to_string(),
        Value::Null => "null".to_owned(),
        Value::Map(_) | Value::List(_) | Value::Datetime(_) => return None,
    })
}

/// `text` plain when every YAML 1.1 or 1.2 reader takes it as that string, else double-quoted.
fn string(text: &str) -> String {
    let plain = text.starts_with(|char: char| char.is_ascii_alphabetic())
        && text.chars().all(|char| {
            char.is_ascii_alphanumeric() || matches!(char, '_' | '-' | '.' | '/' | '@')
        })
        && matches!(resolve(text), Value::String(_))
        && !matches!(
            text.to_ascii_lowercase().as_str(),
            "y" | "n" | "yes" | "no" | "on" | "off"
        );
    if plain {
        return text.to_owned();
    }
    let mut quoted = String::from('"');
    for char in text.chars() {
        match char {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\t' => quoted.push_str("\\t"),
            '\r' => quoted.push_str("\\r"),
            _ if char.is_control() || matches!(char, '\u{feff}' | '\u{fffe}' | '\u{ffff}') => {
                let _ = write!(quoted, "\\U{:08X}", u32::from(char));
            }
            _ => quoted.push(char),
        }
    }
    quoted.push('"');
    quoted
}

/// Writes the document with its comments, each line ending in a newline.
fn document(out: &mut String, root: &Entry) {
    lines(out, &root.comments.above, 0);
    if root.node.is_block() {
        lines(out, &root.comments.trailing, 0);
        block(out, &root.node, 0);
    } else {
        scalar(out, inline(&root.node), &root.comments, 2);
    }
    lines(out, &root.comments.below, 0);
}

fn lines(out: &mut String, comments: &[String], indent: usize) {
    for comment in comments {
        out.push_str(&" ".repeat(indent));
        out.push_str(comment);
        out.push('\n');
    }
}

/// Writes a scalar's text and the comments ending its line; a block scalar's body follows on
/// the next lines at `indent`.
fn scalar(out: &mut String, text: &str, comments: &Comments, indent: usize) {
    let (header, body) = text
        .split_once('\n')
        .map_or((text, None), |(header, body)| (header, Some(body)));
    out.push_str(header);
    trail(out, comments);
    out.push('\n');
    for line in body.into_iter().flat_map(|body| body.split('\n')) {
        if !line.is_empty() {
            out.push_str(&" ".repeat(indent));
            out.push_str(line);
        }
        out.push('\n');
    }
}

fn trail(out: &mut String, comments: &Comments) {
    for comment in &comments.trailing {
        out.push(' ');
        out.push_str(comment);
    }
}

/// Writes `node` in block style at `indent`, each line ending in a newline.
fn block(out: &mut String, node: &Node, indent: usize) {
    let pad = " ".repeat(indent);
    match node {
        Node::Map(members) if node.is_block() => {
            for (key, member) in members {
                lines(out, &member.comments.above, indent);
                out.push_str(&pad);
                if key.plain {
                    out.push_str(&key.text);
                } else {
                    out.push_str(&string(&key.text));
                }
                out.push(':');
                if member.node.is_block() {
                    trail(out, &member.comments);
                    out.push('\n');
                    block(out, &member.node, indent + 2);
                } else {
                    out.push(' ');
                    scalar(out, inline(&member.node), &member.comments, indent + 2);
                }
                lines(out, &member.comments.below, indent);
            }
        }
        Node::List(elements) if node.is_block() => {
            for element in elements {
                lines(out, &element.comments.above, indent);
                out.push_str(&pad);
                out.push('-');
                if element.node.is_block() {
                    let mut nested = String::new();
                    block(&mut nested, &element.node, indent + 2);
                    let first = &nested[indent + 2..];
                    if element.comments.trailing.is_empty() && !first.starts_with('#') {
                        out.push(' ');
                        out.push_str(first);
                    } else {
                        trail(out, &element.comments);
                        out.push('\n');
                        out.push_str(&nested);
                    }
                } else {
                    out.push(' ');
                    scalar(out, inline(&element.node), &element.comments, indent + 2);
                }
                lines(out, &element.comments.below, indent);
            }
        }
        _ => {
            out.push_str(&pad);
            out.push_str(inline(node));
            out.push('\n');
        }
    }
}

/// A scalar's text, or an empty container in flow style.
fn inline(node: &Node) -> &str {
    match node {
        Node::Map(_) => "{}",
        Node::List(_) => "[]",
        Node::Scalar { text, .. } => text,
    }
}

fn apply(root: &mut Entry, edit: &Edit) -> Option<()> {
    match edit {
        Edit::Replace { at, value } => replace(locate(root, at)?, encode(value)?),
        Edit::Create { at, value } => create(root, at, encode(value)?)?,
        Edit::Remove { at } => remove(root, at)?,
        Edit::Uncomment { at, slot, text } => {
            let comments = &mut locate(root, at)?.comments;
            let lines = match slot {
                Slot::Above => &mut comments.above,
                Slot::Trailing => &mut comments.trailing,
            };
            if let Some(index) = lines.iter().position(|line| body(line, "#") == text) {
                lines.remove(index);
            }
        }
        Edit::Comment { at, slot, text } => {
            let comments = &mut locate(root, at)?.comments;
            let line = if text.is_empty() {
                "#".to_owned()
            } else {
                format!("# {text}")
            };
            match slot {
                Slot::Above if !comments.above.contains(&line) => comments.above.push(line),
                Slot::Trailing if comments.trailing.is_empty() => comments.trailing.push(line),
                Slot::Above | Slot::Trailing => {}
            }
        }
    }
    Some(())
}

/// Puts `node` in `entry`'s place keeping the comments inside the old node: a map member
/// keeps its comments by key, a list element by an equal element or else by its position,
/// and the comments of what is gone move to a neighbour.
fn replace(entry: &mut Entry, node: Node) {
    let old = std::mem::replace(&mut entry.node, Node::List(Vec::new()));
    let below = &mut entry.comments.below;
    entry.node = match (old, node) {
        (Node::Map(old), Node::Map(new)) => Node::Map(members(old, new, below)),
        (Node::List(old), Node::List(new)) => Node::List(elements(old, new, below)),
        (old @ Node::Scalar { .. }, new) if same(&old, &new) => old,
        (old, new) => {
            below.extend(inner(old));
            new
        }
    };
}

fn members(
    old: Vec<(Key, Entry)>,
    new: Vec<(Key, Entry)>,
    below: &mut Vec<String>,
) -> Vec<(Key, Entry)> {
    let mut new: Vec<Option<(Key, Entry)>> = new.into_iter().map(Some).collect();
    let mut merged = Vec::new();
    let mut gone = BTreeMap::new();
    for (key, mut member) in old {
        let fresh = new
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(|(name, _)| name.text == key.text))
            .and_then(Option::take);
        match fresh {
            Some((_, fresh)) => {
                replace(&mut member, fresh.node);
                merged.push((key, member));
            }
            None => gone
                .entry(merged.len())
                .or_insert_with(Vec::new)
                .extend(comment_lines(member)),
        }
    }
    merged.extend(new.into_iter().flatten());
    rehome(
        merged.iter_mut().map(|(_, member)| member).collect(),
        gone,
        below,
    );
    merged
}

fn elements(old: Vec<Entry>, new: Vec<Entry>, below: &mut Vec<String>) -> Vec<Entry> {
    let mut old: Vec<Option<Entry>> = old.into_iter().map(Some).collect();
    let mut matched: Vec<Option<Entry>> = new
        .iter()
        .map(|fresh| {
            old.iter_mut()
                .find(|slot| {
                    slot.as_ref()
                        .is_some_and(|held| same(&held.node, &fresh.node))
                })
                .and_then(Option::take)
        })
        .collect();
    for (index, slot) in matched.iter_mut().enumerate() {
        if slot.is_none() {
            *slot = old.get_mut(index).and_then(Option::take);
        }
    }
    let mut merged: Vec<Entry> = new
        .into_iter()
        .zip(matched)
        .map(|(fresh, held)| match held {
            Some(mut held) => {
                replace(&mut held, fresh.node);
                held
            }
            None => fresh,
        })
        .collect();
    let mut gone = BTreeMap::new();
    for (index, held) in old.into_iter().enumerate() {
        if let Some(held) = held {
            gone.entry(index.min(merged.len()))
                .or_insert_with(Vec::new)
                .extend(comment_lines(held));
        }
    }
    rehome(merged.iter_mut().collect(), gone, below);
    merged
}

/// Moves the comment lines gone at each position above the entry now there, else below the
/// last entry, else below the container.
fn rehome(
    mut entries: Vec<&mut Entry>,
    gone: BTreeMap<usize, Vec<String>>,
    below: &mut Vec<String>,
) {
    for (position, moved) in gone {
        if let Some(next) = entries.get_mut(position) {
            next.comments.above.splice(0..0, moved);
        } else if let Some(last) = entries.last_mut() {
            last.comments.below.extend(moved);
        } else {
            below.extend(moved);
        }
    }
}

/// Every comment line of `entry` in document order.
fn comment_lines(entry: Entry) -> Vec<String> {
    let Comments {
        above,
        trailing,
        below,
    } = entry.comments;
    [above, trailing, inner(entry.node), below].concat()
}

fn inner(node: Node) -> Vec<String> {
    match node {
        Node::Map(members) => members
            .into_iter()
            .flat_map(|(_, member)| comment_lines(member))
            .collect(),
        Node::List(elements) => elements.into_iter().flat_map(comment_lines).collect(),
        Node::Scalar { .. } => Vec::new(),
    }
}

/// Whether two nodes hold the same value.
fn same(a: &Node, b: &Node) -> bool {
    match (a, b) {
        (Node::Map(a), Node::Map(b)) => {
            a.len() == b.len()
                && a.iter().all(|(key, member)| {
                    b.iter().any(|(other, held)| {
                        other.text == key.text && same(&member.node, &held.node)
                    })
                })
        }
        (Node::List(a), Node::List(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(&a.node, &b.node))
        }
        (Node::Scalar { value: a, .. }, Node::Scalar { value: b, .. }) => a == b,
        _ => false,
    }
}

/// Appends `value` at the end of its parent, creating missing parents around it.
fn create(root: &mut Entry, at: &[Step], value: Node) -> Option<()> {
    let (last, parents) = at.split_last()?;
    let mut parent = &mut root.node;
    for (depth, step) in parents.iter().enumerate() {
        if child(parent, step).is_none() {
            return append(parent, step, nest(&at[depth + 1..], value));
        }
        parent = &mut child(parent, step)?.node;
    }
    if matches!(last, Step::Key(_)) && child(parent, last).is_some() {
        return None;
    }
    append(parent, last, value)
}

/// `value` inside the containers that the steps `below` it lead through.
fn nest(below: &[Step], value: Node) -> Node {
    below.iter().rev().fold(value, |inner, step| match step {
        Step::Key(key) => Node::Map(vec![(Key::new(key.clone()), Entry::new(inner))]),
        Step::Index(_) => Node::List(vec![Entry::new(inner)]),
    })
}

fn append(parent: &mut Node, step: &Step, value: Node) -> Option<()> {
    match (parent, step) {
        (Node::Map(members), Step::Key(key)) => {
            members.push((Key::new(key.clone()), Entry::new(value)));
        }
        (Node::List(elements), Step::Index(_)) => elements.push(Entry::new(value)),
        _ => return None,
    }
    Some(())
}

/// Removes the entry at `at`, moving its comments above the next sibling, else below the
/// previous sibling, else below the parent.
fn remove(root: &mut Entry, at: &[Step]) -> Option<()> {
    let (last, parents) = at.split_last()?;
    let Entry { node, comments } = locate(root, parents)?;
    let (removed, position, mut siblings): (Entry, usize, Vec<&mut Entry>) = match (node, last) {
        (Node::Map(members), Step::Key(key)) => {
            let position = members.iter().position(|(name, _)| name.text == *key)?;
            let removed = members.remove(position).1;
            let siblings = members.iter_mut().map(|(_, member)| member).collect();
            (removed, position, siblings)
        }
        (Node::List(elements), Step::Index(index)) if *index < elements.len() => {
            let removed = elements.remove(*index);
            (removed, *index, elements.iter_mut().collect())
        }
        _ => return None,
    };
    let moved = removed.comments.into_lines();
    if let Some(next) = siblings.get_mut(position) {
        next.comments.above.splice(0..0, moved);
    } else if let Some(previous) = siblings.last_mut() {
        previous.comments.below.extend(moved);
    } else {
        comments.below.splice(0..0, moved);
    }
    Some(())
}

fn locate<'a>(root: &'a mut Entry, at: &[Step]) -> Option<&'a mut Entry> {
    at.iter()
        .try_fold(root, |entry, step| child(&mut entry.node, step))
}

fn child<'a>(node: &'a mut Node, step: &Step) -> Option<&'a mut Entry> {
    match (node, step) {
        (Node::Map(members), Step::Key(key)) => members
            .iter_mut()
            .find(|(name, _)| name.text == *key)
            .map(|(_, member)| member),
        (Node::List(elements), Step::Index(index)) => elements.get_mut(*index),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::comment::Slot;
    use crate::error::{FormatError, YamlFeature};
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

    fn parsed(source: &str) -> Value {
        format::parse(Format::Yaml, source.as_bytes())
            .unwrap()
            .value
    }

    fn edited(source: &str, edits: &[Edit]) -> String {
        String::from_utf8(format::edit(Format::Yaml, source.as_bytes(), edits).unwrap()).unwrap()
    }

    #[test]
    fn parse_refuses_anchors_aliases_tags_duplicate_keys_and_multiple_documents() {
        for (source, feature) in [
            ("a: &x 1\n", YamlFeature::Anchor),
            ("# note\na: &x 1 # here\n", YamlFeature::Anchor),
            ("a: &x\n  b: 1\n", YamlFeature::Anchor),
            ("a: !!str 1\n", YamlFeature::Tag),
            ("a: !local x\n", YamlFeature::Tag),
            ("a: !!map\n  b: 1\n", YamlFeature::Tag),
            ("# note\na: !!str 1 # here\n", YamlFeature::Tag),
            ("a: 1\na: 2\n", YamlFeature::DuplicateKey),
            ("a: 1 # first\n# between\na: 2\n", YamlFeature::DuplicateKey),
            ("a: 1\n\"a\": 1\n", YamlFeature::DuplicateKey),
            ("o:\n  - {k: 1, k: 2}\n", YamlFeature::DuplicateKey),
            ("a: 1\n---\nb: 2\n", YamlFeature::MultipleDocuments),
            (
                "# one\na: 1\n---\n# two\nb: 2\n",
                YamlFeature::MultipleDocuments,
            ),
            (
                "---\na: 1\n...\n---\na: 1\n",
                YamlFeature::MultipleDocuments,
            ),
        ] {
            assert_eq!(
                format::parse(Format::Yaml, source.as_bytes()).err(),
                Some(FormatError::UnsupportedYaml(feature)),
                "{source:?}",
            );
        }
        let aliased = format::parse(Format::Yaml, b"a: &x 1\nb: *x\n").err();
        assert!(
            matches!(
                aliased,
                Some(FormatError::UnsupportedYaml(
                    YamlFeature::Anchor | YamlFeature::Alias
                ))
            ),
            "{aliased:?}",
        );
        assert!(matches!(
            format::parse(Format::Yaml, b"a: [1\n"),
            Err(FormatError::Syntax { .. })
        ));

        let lookalikes = format::parse(
            Format::Yaml,
            br"---
hashed: 'x # y'
glued: x#y
quoted: 'it''s &a *b !c'
literal: |
  # kept
  line
...
",
        )
        .unwrap();
        assert_eq!(
            lookalikes.value,
            map([
                ("hashed", text("x # y")),
                ("glued", text("x#y")),
                ("quoted", text("it's &a *b !c")),
                ("literal", text("# kept\nline\n")),
            ]),
        );
        assert!(lookalikes.commented.is_empty());
        assert!(lookalikes.duplicated.is_empty());
    }

    #[test]
    fn parse_reads_commented_documents_marking_compound_values_holding_a_comment() {
        let document = format::parse(
            Format::Yaml,
            br"# leading
title: x # trailing
args:
  - a # pinned
  - b
server:
  # about on
  on: true
# above quiet
quiet:
  - 1
  - 2
plain:
  off: false
flow: [1, # inside
  2]
# last
",
        )
        .unwrap();
        assert_eq!(
            document.value,
            map([
                ("title", text("x")),
                ("args", Value::List(vec![text("a"), text("b")])),
                ("server", map([("on", Value::Boolean(true))])),
                (
                    "quiet",
                    Value::List(vec![Value::Integer(1), Value::Integer(2)])
                ),
                ("plain", map([("off", Value::Boolean(false))])),
                (
                    "flow",
                    Value::List(vec![Value::Integer(1), Value::Integer(2)])
                ),
            ]),
        );
        for commented in [at(&["args"]), at(&["server"]), at(&["flow"])] {
            assert!(
                document.commented.contains(&commented),
                "{commented:?} holds a comment inside",
            );
        }
        for quiet in [at(&["title"]), at(&["quiet"]), at(&["plain"])] {
            assert!(
                !document.commented.contains(&quiet),
                "{quiet:?} holds no comment inside",
            );
        }
        assert!(document.duplicated.is_empty());
    }

    #[test]
    fn parse_resolves_core_schema_scalars_keeping_timestamps_as_strings() {
        let empty = format::parse(Format::Yaml, b"").unwrap();
        assert_eq!(empty.value, map([]));
        assert!(empty.commented.is_empty());
        assert!(empty.duplicated.is_empty());

        assert_eq!(
            parsed(
                r#"stamp: 2001-12-14t21:59:43.10-05:00
day: 2002-12-14
int: 42
negative: -17
octal: 0o14
hex: 0x1A
max: 9223372036854775807
big: 9223372036854775808
small: -9223372036854775809
float: 1.5
exponent: 1e3
yes: yes
off: False
on: TRUE
none: null
tilde: ~
blank:
quoted: "42"
single: '1.5'
escaped: "q\"\u00e9"
"q k": hello world
flow: [1, two, {k: v}]
block:
  - - nested
"#
            ),
            map([
                ("stamp", text("2001-12-14t21:59:43.10-05:00")),
                ("day", text("2002-12-14")),
                ("int", Value::Integer(42)),
                ("negative", Value::Integer(-17)),
                ("octal", Value::Integer(12)),
                ("hex", Value::Integer(26)),
                ("max", Value::Integer(i64::MAX)),
                ("big", Value::BigInteger("9223372036854775808".to_owned())),
                (
                    "small",
                    Value::BigInteger("-9223372036854775809".to_owned())
                ),
                ("float", Value::Float(1.5)),
                ("exponent", Value::Float(1000.0)),
                ("yes", text("yes")),
                ("off", Value::Boolean(false)),
                ("on", Value::Boolean(true)),
                ("none", Value::Null),
                ("tilde", Value::Null),
                ("blank", Value::Null),
                ("quoted", text("42")),
                ("single", text("1.5")),
                ("escaped", text("q\"\u{e9}")),
                ("q k", text("hello world")),
                (
                    "flow",
                    Value::List(vec![
                        Value::Integer(1),
                        text("two"),
                        map([("k", text("v"))])
                    ]),
                ),
                (
                    "block",
                    Value::List(vec![Value::List(vec![text("nested")])])
                ),
            ]),
        );

        let Value::Map(special) = parsed("nan: .NaN\ninf: .inf\nfloor: -.Inf\n") else {
            panic!("a mapping parses as a map");
        };
        assert!(matches!(special.get("nan"), Some(Value::Float(nan)) if nan.is_nan()));
        assert_eq!(special.get("inf"), Some(&Value::Float(f64::INFINITY)));
        assert_eq!(special.get("floor"), Some(&Value::Float(f64::NEG_INFINITY)));

        let datetime = Value::Datetime(Datetime::parse("1979-05-27").unwrap());
        assert!(format::encodable(
            Format::Yaml,
            &map([
                ("none", Value::Null),
                ("list", Value::List(vec![Value::Float(1.5), text("x")])),
            ]),
        ));
        assert!(!format::encodable(Format::Yaml, &datetime));
        assert!(!format::encodable(
            Format::Yaml,
            &map([("deep", Value::List(vec![map([("when", datetime)])]))]),
        ));
    }

    const SOURCE: &str = r#"alpha: meros
owner: me
gone: 1
listing:
  - a
  - b
  - c
nested:
  keep: "42"
  stamp: 2001-12-14
  ratio: 1.5
  big: 9223372036854775808
  odd: "null"
  spaced: ' lead'
  multi: "one\ntwo"
hollow:
  only: x
"#;

    #[test]
    fn edit_rebuilds_the_document_changing_only_the_edited_units() {
        let output = edited(
            SOURCE,
            &[
                Edit::Replace {
                    at: at(&["owner"]),
                    value: text("you"),
                },
                Edit::Remove { at: at(&["gone"]) },
                Edit::Remove {
                    at: at(&["hollow", "only"]),
                },
                Edit::Remove {
                    at: element(&["listing"], 1),
                },
                Edit::Replace {
                    at: element(&["listing"], 2),
                    value: text("true"),
                },
                Edit::Create {
                    at: element(&["listing"], 3),
                    value: Value::Float(2.0),
                },
                Edit::Create {
                    at: at(&["nested", "zed"]),
                    value: map([("deep", Value::Null), ("empty", Value::List(vec![]))]),
                },
                Edit::Create {
                    at: at(&["fresh", "inner"]),
                    value: text("# not a comment"),
                },
            ],
        );
        assert_eq!(
            parsed(&output),
            map([
                ("alpha", text("meros")),
                ("owner", text("you")),
                (
                    "listing",
                    Value::List(vec![text("a"), text("true"), Value::Float(2.0)])
                ),
                (
                    "nested",
                    map([
                        ("keep", text("42")),
                        ("stamp", text("2001-12-14")),
                        ("ratio", Value::Float(1.5)),
                        ("big", Value::BigInteger("9223372036854775808".to_owned())),
                        ("odd", text("null")),
                        ("spaced", text(" lead")),
                        ("multi", text("one\ntwo")),
                        (
                            "zed",
                            map([("deep", Value::Null), ("empty", Value::List(vec![]))])
                        ),
                    ]),
                ),
                ("hollow", map([])),
                ("fresh", map([("inner", text("# not a comment"))])),
            ]),
        );
        let position = |key: &str| output.find(key).unwrap();
        for (before, after) in [
            ("alpha", "owner"),
            ("owner", "listing"),
            ("listing", "nested"),
            ("nested", "hollow"),
            ("hollow", "fresh"),
            ("multi", "zed"),
        ] {
            assert!(
                position(before) < position(after),
                "{before} precedes {after} in {output}"
            );
        }

        let created = [Edit::Create {
            at: at(&["a", "b"]),
            value: Value::Integer(1),
        }];
        assert_eq!(
            parsed(&edited("", &created)),
            map([("a", map([("b", Value::Integer(1))]))])
        );
        for unfit in [
            Edit::Replace {
                at: at(&["missing", "x"]),
                value: Value::Integer(1),
            },
            Edit::Create {
                at: at(&["alpha", "x"]),
                value: Value::Integer(1),
            },
        ] {
            assert_eq!(
                format::edit(Format::Yaml, SOURCE.as_bytes(), &[unfit]),
                Err(FormatError::UnfitEdit),
            );
        }
    }

    #[test]
    fn edit_writes_plain_keys_back_plain_and_quotes_new_keys_as_needed() {
        assert_eq!(
            edited(
                "404: x\n0x1A: y\n~: z\ntrue: w\nresponses:\n  404: missing\ngone: 1\n",
                &[
                    Edit::Remove { at: at(&["gone"]) },
                    Edit::Create {
                        at: at(&["responses", "500"]),
                        value: text("failed"),
                    },
                ],
            ),
            "404: x\n0x1A: y\n~: z\ntrue: w\nresponses:\n  404: missing\n  \"500\": failed\n",
        );
    }

    #[test]
    fn edit_keeps_comments_trailing_quoted_scalars() {
        let created = [Edit::Create {
            at: at(&["zz"]),
            value: text("new"),
        }];
        for (source, expected) in [
            ("b: \"q\" # y\n", "b: \"q\" # y\nzz: new\n"),
            ("b: 'q' # y\n", "b: 'q' # y\nzz: new\n"),
            ("l:\n  - \"q\" # y\n", "l:\n  - \"q\" # y\nzz: new\n"),
            (
                "b: \"a # \\\" b\" # y\n",
                "b: \"a # \\\" b\" # y\nzz: new\n",
            ),
            ("b: 'it''s # x' # y\n", "b: 'it''s # x' # y\nzz: new\n"),
        ] {
            assert_eq!(edited(source, &created), expected, "{source:?}");
        }
        let document = format::parse(Format::Yaml, b"l:\n  - \"q\" # y\n").unwrap();
        assert!(document.commented.contains(&at(&["l"])));
    }

    #[test]
    fn edit_replacing_a_compound_value_keeps_the_comments_inside_it() {
        let steps = Value::List(vec![
            map([("uses", text("actions/checkout@bbb"))]),
            map([("run", text("new"))]),
            map([("run", text("extra"))]),
        ]);
        assert_eq!(
            edited(
                "jobs:\n  gate:\n    steps:\n      # check out\n      - uses: actions/checkout@aaa # v4.3.0\n      - run: old # old step\n",
                &[Edit::Replace {
                    at: at(&["jobs", "gate", "steps"]),
                    value: steps,
                }],
            ),
            "jobs:\n  gate:\n    steps:\n      # check out\n      - uses: actions/checkout@bbb # v4.3.0\n      - run: new # old step\n      - run: extra\n",
        );

        assert_eq!(
            edited(
                "server:\n  # the port\n  port: 80\n  # legacy\n  old: true\n",
                &[Edit::Replace {
                    at: at(&["server"]),
                    value: map([("port", Value::Integer(81)), ("host", text("x"))]),
                }],
            ),
            "server:\n  # the port\n  port: 81\n  # legacy\n  host: x\n",
        );

        assert_eq!(
            edited(
                "l:\n  - a # pin a\n  - b # pin b\n",
                &[Edit::Replace {
                    at: at(&["l"]),
                    value: Value::List(vec![text("b"), text("a")]),
                }],
            ),
            "l:\n  - b # pin b\n  - a # pin a\n",
        );

        assert_eq!(
            edited(
                "l:\n  - a # pin a\nz: 1\n",
                &[Edit::Replace {
                    at: at(&["l"]),
                    value: text("flat"),
                }],
            ),
            "l: flat\n# pin a\nz: 1\n",
        );
    }

    #[test]
    fn parse_notes_the_comments_beside_each_value() {
        let document = format::parse(
            Format::Yaml,
            b"steps:\n  # check out\n  - uses: a@1 # v1\n    with:\n      depth: 1\n  - run: x\n  # stray\nl:\n  - b #pin\n",
        )
        .unwrap();
        let notes = |above: &[&str], trailing: Option<&str>, loose| Notes {
            above: above.iter().map(|line| (*line).to_owned()).collect(),
            trailing: trailing.map(str::to_owned),
            loose,
        };
        assert_eq!(
            document.notes,
            BTreeMap::from([
                (element(&["steps"], 0), notes(&["check out"], None, 0)),
                (
                    [element(&["steps"], 0), at(&["uses"])].concat(),
                    notes(&[], Some("v1"), 0)
                ),
                (at(&["l"]), notes(&["stray"], None, 0)),
                (element(&["l"], 0), notes(&[], Some("pin"), 0)),
            ])
        );
        let leading = format::parse(Format::Yaml, b"# the name\nname: x\n").unwrap();
        assert_eq!(
            leading.notes,
            BTreeMap::from([(at(&["name"]), notes(&["the name"], None, 0))]),
            "a comment above the first key is the key's"
        );
    }

    #[test]
    fn edit_takes_out_and_puts_in_comments_beside_values() {
        let uses = [element(&["steps"], 0), at(&["uses"])].concat();
        let comment = |at: &[Step], slot, text: &str| Edit::Comment {
            at: at.to_vec(),
            slot,
            text: text.to_owned(),
        };
        let uncomment = |at: &[Step], slot, text: &str| Edit::Uncomment {
            at: at.to_vec(),
            slot,
            text: text.to_owned(),
        };
        let source = "steps:\n  # mine\n  - uses: a@1 # v1\n";
        assert_eq!(
            edited(
                source,
                &[
                    uncomment(&uses, Slot::Trailing, "v1"),
                    comment(&uses, Slot::Trailing, "v2"),
                    comment(&element(&["steps"], 0), Slot::Above, "check out"),
                ],
            ),
            "steps:\n  # mine\n  # check out\n  - uses: a@1 # v2\n",
        );
        assert_eq!(
            edited(source, &[comment(&uses, Slot::Trailing, "v2")]),
            source,
            "a held trailing comment stays",
        );
        assert_eq!(
            edited(
                source,
                &[uncomment(&element(&["steps"], 0), Slot::Above, "mine")]
            ),
            "steps:\n  - uses: a@1 # v1\n",
        );
    }

    #[test]
    fn parse_refuses_keys_equal_under_the_core_schema() {
        for source in [
            "0x1A: a\n26: b\n",
            "~: a\nnull: b\n",
            "true: a\nTrue: b\n",
            "m: {1e3: a, 1000.0: b}\n",
            "\"404\": a\n404: b\n",
        ] {
            assert_eq!(
                format::parse(Format::Yaml, source.as_bytes()).err(),
                Some(FormatError::UnsupportedYaml(YamlFeature::DuplicateKey)),
                "{source:?}",
            );
        }
    }

    #[test]
    fn edit_keeps_the_source_text_of_untouched_scalars() {
        let created = [Edit::Create {
            at: at(&["zz"]),
            value: text("new"),
        }];
        for (source, expected) in [
            ("on: yes\nn: 1_000\n", "on: yes\nn: 1_000\nzz: new\n"),
            (
                "l: [\"a\", 'b', 0x1F]\n",
                "l:\n  - \"a\"\n  - 'b'\n  - 0x1F\nzz: new\n",
            ),
            ("s: \"one\n  two\"\n", "s: \"one two\"\nzz: new\n"),
            (
                "steps:\n- run: | # build\n    make\n      all\n\n    done\n- run: >-\n    a\n    b\n",
                "steps:\n  - run: | # build\n      make\n        all\n\n      done\n  - run: >-\n      a\n      b\nzz: new\n",
            ),
            ("k: |+\n  x\n\nl: 1\n", "k: |+\n  x\n\nl: 1\nzz: new\n"),
            ("k: |2\n    x\n", "k: \"  x\\n\"\nzz: new\n"),
        ] {
            let written = edited(source, &created);
            assert_eq!(written, expected, "{source:?}");
            let mut held = parsed(source);
            if let Value::Map(members) = &mut held {
                members.insert("zz".to_owned(), text("new"));
            }
            assert_eq!(parsed(&written), held, "{source:?}");
        }
    }

    #[test]
    fn edit_keeps_the_source_text_of_equal_scalars_in_a_replaced_value() {
        assert_eq!(
            edited(
                "m:\n  a: 'x'\n  b: |\n    text\n",
                &[Edit::Replace {
                    at: at(&["m"]),
                    value: map([("a", text("x")), ("b", text("text\n")), ("c", text("new"))]),
                }],
            ),
            "m:\n  a: 'x'\n  b: |\n    text\n  c: new\n",
        );
    }
}
