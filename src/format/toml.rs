use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;

use toml_edit::{
    Array, ArrayOfTables, Decor, DocumentMut, InlineTable, Item, Key, RawString, Table, TableLike,
};

use super::{Document, Edit, Notes, Step, body, places};
use crate::comment::Slot;
use crate::error::FormatError;
use crate::value::{Datetime, Value};

type Toml = toml_edit::Value;

pub(crate) fn parse(bytes: &[u8]) -> Result<Document, FormatError> {
    let mut reader = Reader::default();
    let document = document(bytes)?;
    let (value, _) = reader.item(document.as_item());
    reader.loose(&[], document.trailing().as_str().unwrap_or_default());
    Ok(Document {
        value,
        commented: reader.commented,
        annotated: reader.annotated,
        // TOML rejects duplicate keys while parsing.
        duplicated: BTreeSet::new(),
        notes: reader.notes,
    })
}

pub(crate) fn edit<'a>(
    bytes: &[u8],
    edits: impl IntoIterator<Item = &'a Edit>,
) -> Result<Vec<u8>, FormatError> {
    let mut document = document(bytes)?;
    for edit in edits {
        apply(&mut document, edit).ok_or(FormatError::UnfitEdit)?;
    }
    Ok(document.to_string().into_bytes())
}

pub(crate) fn encodable(value: &Value) -> bool {
    encode(value).is_some()
}

fn document(bytes: &[u8]) -> Result<DocumentMut, FormatError> {
    std::str::from_utf8(bytes)
        .map_err(syntax)?
        .parse()
        .map_err(syntax)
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
    notes: BTreeMap<Vec<Step>, Notes>,
}

impl Reader {
    /// Notes the comment lines of `prefix` above the value at `at`, and the comment of `tail`
    /// ending its line.
    fn note(&mut self, at: &[Step], prefix: &str, tail: &str) {
        let above: Vec<String> = above(prefix).map(str::to_owned).collect();
        let trailing = trailing(tail).map(str::to_owned);
        if !above.is_empty() || trailing.is_some() {
            let notes = self.notes.entry(at.to_vec()).or_default();
            notes.above = above;
            notes.trailing = trailing;
        }
    }

    fn loose(&mut self, at: &[Step], text: &str) {
        let lines: Vec<String> = text
            .lines()
            .filter_map(trailing)
            .map(str::to_owned)
            .collect();
        if !lines.is_empty() {
            let notes = self.notes.entry(at.to_vec()).or_default();
            notes.loose.extend(lines);
        }
    }

    fn item(&mut self, item: &Item) -> (Value, bool) {
        match item {
            Item::Value(value) => self.value(value),
            Item::Table(table) => {
                let (members, inside) = self.entries(table);
                self.mark(members, inside)
            }
            Item::ArrayOfTables(tables) => {
                let mut inside = false;
                let mut elements = Vec::new();
                for (index, table) in tables.iter().enumerate() {
                    let (element, commented) = self.within(Step::Index(index), |reader| {
                        let at = reader.at.clone();
                        reader.note(
                            &at,
                            text(table.decor().prefix()),
                            text(table.decor().suffix()),
                        );
                        let (members, inside) = reader.entries(table);
                        reader.mark(members, inside)
                    });
                    inside |= commented || index > 0 && commented_decor(table.decor());
                    elements.push(element);
                }
                self.mark(Value::List(elements), inside)
            }
            Item::None => unreachable!("table iteration skips removed items"),
        }
    }

    fn value(&mut self, value: &Toml) -> (Value, bool) {
        match value {
            Toml::String(text) => (Value::String(text.value().clone()), false),
            Toml::Integer(integer) => (Value::Integer(*integer.value()), false),
            Toml::Float(float) => (Value::Float(*float.value()), false),
            Toml::Boolean(boolean) => (Value::Boolean(*boolean.value()), false),
            Toml::Datetime(datetime) => {
                #[expect(
                    clippy::expect_used,
                    reason = "toml_edit parses only datetimes of TOML's four kinds"
                )]
                let datetime =
                    Datetime::parse(&datetime.value().to_string()).expect("a TOML datetime");
                (Value::Datetime(datetime), false)
            }
            Toml::Array(array) => {
                let mut inside = commented_raw(array.trailing());
                if array.is_empty() {
                    self.loose(&self.at.clone(), text(Some(array.trailing())));
                }
                let mut elements = Vec::new();
                for (index, element) in array.iter().enumerate() {
                    let prefix = text(element.decor().prefix());
                    let (opening, prefix) = prefix.split_once('\n').unwrap_or((prefix, ""));
                    let at = [self.at.as_slice(), &[Step::Index(index)]].concat();
                    let (tail, rest) = tail(array, index)
                        .and_then(|tail| tail.split_once('\n'))
                        .unwrap_or_default();
                    self.note(&at, prefix, tail);
                    let own = text(element.decor().suffix()).contains('\n');
                    if own || index + 1 == array.len() {
                        self.loose(&self.at.clone(), rest);
                    }
                    if index == 0 {
                        self.loose(&self.at.clone(), opening);
                    }
                    let (element_value, commented) =
                        self.within(Step::Index(index), |reader| reader.value(element));
                    inside |= commented || commented_decor(element.decor());
                    elements.push(element_value);
                }
                self.mark(Value::List(elements), inside)
            }
            Toml::InlineTable(table) => {
                let (members, inside) = self.entries(table);
                self.loose(&self.at.clone(), text(Some(table.trailing())));
                self.mark(members, inside || commented_raw(table.trailing()))
            }
        }
    }

    fn entries(&mut self, table: &dyn TableLike) -> (Value, bool) {
        let mut inside = false;
        let mut members = BTreeMap::new();
        for (key, item) in table.iter() {
            inside |= table.key(key).is_some_and(|key| {
                commented_decor(key.leaf_decor()) || commented_decor(key.dotted_decor())
            });
            inside |= match item {
                Item::Value(value) => commented_decor(value.decor()),
                Item::Table(table) => commented_decor(table.decor()),
                Item::ArrayOfTables(tables) => tables
                    .get(0)
                    .is_some_and(|table| commented_decor(table.decor())),
                Item::None => false,
            };
            let own_line = match item {
                Item::Value(value) => value.decor().suffix(),
                Item::Table(table) => table.decor().suffix(),
                Item::ArrayOfTables(_) | Item::None => None,
            };
            let at = [self.at.as_slice(), &[Step::Key(key.to_owned())]].concat();
            let leaf = table.key(key).map(Key::leaf_decor);
            match item {
                Item::Value(value) => {
                    self.note(
                        &at,
                        text(leaf.and_then(Decor::prefix)),
                        text(value.decor().suffix()),
                    );
                    self.loose(&at, text(value.decor().prefix()));
                }
                Item::Table(table) => {
                    self.note(
                        &at,
                        text(table.decor().prefix()),
                        text(table.decor().suffix()),
                    );
                }
                Item::ArrayOfTables(_) | Item::None => {}
            }
            if let Some(key) = table.key(key) {
                self.loose(&at, text(key.dotted_decor().prefix()));
                self.loose(&at, text(key.dotted_decor().suffix()));
            }
            let (member, commented) = self.within(Step::Key(key.to_owned()), |reader| {
                if own_line.is_some_and(commented_raw) {
                    reader.annotated.insert(reader.at.clone());
                }
                reader.item(item)
            });
            inside |= commented;
            members.insert(key.to_owned(), member);
        }
        (Value::Map(members), inside)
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

fn commented_decor(decor: &Decor) -> bool {
    [decor.prefix(), decor.suffix()]
        .into_iter()
        .flatten()
        .any(commented_raw)
}

fn commented_raw(raw: &RawString) -> bool {
    raw.as_str().is_some_and(|text| text.contains('#'))
}

fn apply(document: &mut DocumentMut, edit: &Edit) -> Option<()> {
    match edit {
        Edit::Replace { at, value } => replace(document.as_item_mut(), at, value),
        Edit::Create { at, value } => create(document.as_item_mut(), at, value),
        Edit::Remove { at } => remove(document, at),
        Edit::Uncomment { at, slot, text } => {
            rewrite(document, at, *slot, |held| match slot {
                Slot::Above => take_above(held, text),
                Slot::Trailing => take_trailing(held, text),
            })?;
            Some(())
        }
        Edit::Comment { at, slot, text } => {
            comment(document, at, *slot, text)?;
            Some(())
        }
        Edit::Carry { at, slot, text } => {
            places(at, *slot).any(|(at, slot)| comment(document, at, slot, text) == Some(true));
            Some(())
        }
    }
}

fn comment(document: &mut DocumentMut, at: &[Step], slot: Slot, text: &str) -> Option<bool> {
    rewrite(document, at, slot, |held| match slot {
        Slot::Above => put_above(held, text),
        Slot::Trailing => put_trailing(held, text),
    })
}

/// Rewrites the text holding the comments in `slot` beside the value at `at` by `change`: a
/// key's or table header's prefix and its value's or header's suffix, and in a multi-line
/// array an element's lines above it and the rest of its line after its comma.
/// An inline table's members, which stay on one line, take none, and neither does a table
/// without a header of its own. Whether the position takes one.
fn rewrite(
    document: &mut DocumentMut,
    at: &[Step],
    slot: Slot,
    change: impl FnOnce(&str) -> String,
) -> Option<bool> {
    let (last, parents) = at.split_last()?;
    match (locate(document.as_item_mut(), parents)?, last) {
        (Item::ArrayOfTables(tables), Step::Index(index)) => {
            rewrite_decor(tables.get_mut(*index)?.decor_mut(), slot, change);
        }
        (Item::Value(Toml::Array(array)), Step::Index(index)) => {
            return Some(rewrite_element(array, *index, slot, change));
        }
        (Item::Value(Toml::InlineTable(_)), Step::Key(_)) => return Some(false),
        (parent, Step::Key(key)) => {
            let table = parent.as_table_like_mut()?;
            match (slot, table.get(key)?.is_value()) {
                (Slot::Above, true) => {
                    let mut key = table.key_mut(key)?;
                    let decor = key.leaf_decor_mut();
                    let prefix = change(text(decor.prefix()));
                    decor.set_prefix(prefix);
                }
                (Slot::Trailing, true) => {
                    let decor = table.get_mut(key)?.as_value_mut()?.decor_mut();
                    let suffix = change(text(decor.suffix()));
                    decor.set_suffix(suffix);
                }
                (_, false) => match table.get_mut(key)?.as_table_mut() {
                    Some(table) if !table.is_implicit() && !table.is_dotted() => {
                        rewrite_decor(table.decor_mut(), slot, change);
                    }
                    Some(_) | None => return Some(false),
                },
            }
        }
        _ => return None,
    }
    Some(true)
}

fn rewrite_decor(decor: &mut Decor, slot: Slot, change: impl FnOnce(&str) -> String) {
    match slot {
        Slot::Above => {
            let prefix = change(text(decor.prefix()));
            decor.set_prefix(prefix);
        }
        Slot::Trailing => {
            let suffix = change(text(decor.suffix()));
            decor.set_suffix(suffix);
        }
    }
}

/// Rewrites an element's comments where the array spans lines: the lines above it open its
/// prefix after a line break, and the rest of its line opens the next element's prefix or the
/// array's trailing text.
fn rewrite_element(
    array: &mut Array,
    index: usize,
    slot: Slot,
    change: impl FnOnce(&str) -> String,
) -> bool {
    let held = match slot {
        Slot::Above => array
            .get(index)
            .map(|element| text(element.decor().prefix())),
        Slot::Trailing => tail(array, index),
    };
    let Some((line, rest)) = held.and_then(|held| held.split_once('\n')) else {
        return false;
    };
    let changed = match slot {
        Slot::Above => format!("{line}\n{}", change(rest)),
        Slot::Trailing => format!("{}\n{rest}", change(line)),
    };
    let own = array
        .get(index)
        .is_some_and(|element| text(element.decor().suffix()).contains('\n'));
    match (slot, own, array.get_mut(index + 1)) {
        (Slot::Above, ..) => {
            if let Some(element) = array.get_mut(index) {
                element.decor_mut().set_prefix(changed);
            }
        }
        (Slot::Trailing, true, _) => {
            if let Some(element) = array.get_mut(index) {
                element.decor_mut().set_suffix(changed);
            }
        }
        (Slot::Trailing, false, Some(next)) => next.decor_mut().set_prefix(changed),
        (Slot::Trailing, false, None) => array.set_trailing(changed),
    }
    true
}

/// The text holding the rest of an element's line in a multi-line array: its own suffix when
/// no comma follows it, else what follows its comma, the next element's prefix or the array's
/// trailing text.
fn tail(array: &Array, index: usize) -> Option<&str> {
    let element = array.get(index)?;
    let own = text(element.decor().suffix());
    Some(if own.contains('\n') {
        own
    } else {
        array.get(index + 1).map_or_else(
            || array.trailing().as_str().unwrap_or_default(),
            |next| text(next.decor().prefix()),
        )
    })
}

/// The comment lines of a prefix, each line holding a comment alone.
fn above(prefix: &str) -> impl Iterator<Item = &str> {
    prefix.lines().filter_map(|line| {
        let line = line.trim();
        line.starts_with('#').then(|| body(line, "#"))
    })
}

/// The comment the text after a value on its line holds.
fn trailing(tail: &str) -> Option<&str> {
    tail.find('#')
        .map(|start| body(tail[start..].trim_end(), "#"))
}

fn comment_line(text: &str) -> String {
    if text.is_empty() {
        "#".to_owned()
    } else {
        format!("# {text}")
    }
}

/// `prefix` with the comment line `text` last above its value, at the value's indentation.
fn put_above(prefix: &str, text: &str) -> String {
    let (lines, indentation) = prefix
        .rfind('\n')
        .map_or(("", prefix), |end| prefix.split_at(end + 1));
    format!("{lines}{indentation}{}\n{indentation}", comment_line(text))
}

/// `prefix` without its first comment line `text`.
fn take_above(prefix: &str, text: &str) -> String {
    let mut taken = false;
    prefix
        .split_inclusive('\n')
        .filter(|line| {
            let it = !taken && line.trim().starts_with('#') && body(line.trim(), "#") == text;
            taken |= it;
            !it
        })
        .collect()
}

/// `tail` ending in the comment `text`, unless it holds a comment.
fn put_trailing(tail: &str, text: &str) -> String {
    if tail.contains('#') {
        tail.to_owned()
    } else {
        format!("{} {}", tail.trim_end(), comment_line(text))
    }
}

/// `tail` without its comment when that is `text`.
fn take_trailing(tail: &str, text: &str) -> String {
    match tail.find('#') {
        Some(start) if body(tail[start..].trim_end(), "#") == text => {
            tail[..start].trim_end().to_owned()
        }
        _ => tail.to_owned(),
    }
}

fn replace(document: &mut Item, at: &[Step], value: &Value) -> Option<()> {
    if let Some((Step::Index(_), list)) = at.split_last()
        && !matches!(value, Value::Map(_))
    {
        locate(document, at)?.as_table_mut().map(Table::clear);
        inline(document, list)?;
    }
    match (locate(document, at)?, value) {
        (Item::Table(table), Value::Map(members)) => {
            table.clear();
            fill(table, members)?;
            if table.is_empty() {
                table.set_implicit(false);
                table.set_dotted(false);
            }
        }
        (Item::Value(old), _) => {
            let decor = old.decor().clone();
            *old = encode(value)?;
            *old.decor_mut() = decor;
        }
        (Item::Table(table), _) => {
            table.clear();
            return represent(document, at, header(value)?);
        }
        (Item::ArrayOfTables(tables), _) => {
            tables.iter_mut().for_each(Table::clear);
            return represent(document, at, header(value)?);
        }
        (Item::None, _) => return None,
    }
    Some(())
}

/// Puts `replaced` in the place of the table or array of tables at `at`, under its comments.
fn represent(document: &mut Item, at: &[Step], mut replaced: Item) -> Option<()> {
    let item = locate(document, at)?;
    let (leading, ending) = match &*item {
        Item::Table(table) => {
            let mut leading = comments(table.decor());
            entry_comments(table, &mut leading);
            (
                leading,
                trailing(text(table.decor().suffix())).map(str::to_owned),
            )
        }
        Item::ArrayOfTables(old) => {
            let mut leading = String::new();
            for (index, table) in old.iter().enumerate() {
                if index == 0 {
                    leading.push_str(&comments(table.decor()));
                } else {
                    comment_lines(text(table.decor().prefix()), &mut leading);
                }
                comment_lines(text(table.decor().suffix()), &mut leading);
                entry_comments(table, &mut leading);
            }
            (leading, None)
        }
        Item::Value(_) | Item::None => return None,
    };
    // The value changes representation, so its key takes the default spacing.
    let Some((Step::Key(key), parents)) = at.split_last() else {
        return None;
    };
    let line = match &mut replaced {
        Item::Table(table) => {
            prepend(table.decor_mut(), &leading);
            String::new()
        }
        Item::Value(value) => {
            if let Some(ending) = ending {
                value
                    .decor_mut()
                    .set_suffix(format!(" {}", comment_line(&ending)));
            }
            leading
        }
        _ => leading,
    };
    *item = replaced;
    let mut key = locate(document, parents)?
        .as_table_like_mut()?
        .key_mut(key)?;
    let decor = key.leaf_decor_mut();
    decor.clear();
    prepend(decor, &line);
    Some(())
}

/// Turns an array of tables at `at` into an array of inline tables, which takes any value.
fn inline(document: &mut Item, at: &[Step]) -> Option<()> {
    match locate(document, at) {
        Some(item @ Item::ArrayOfTables(_)) => {
            let (held, _) = Reader::default().item(item);
            represent(document, at, header(&held)?)
        }
        _ => Some(()),
    }
}

fn create(document: &mut Item, at: &[Step], value: &Value) -> Option<()> {
    let (last, parents) = at.split_last()?;
    if matches!(last, Step::Index(_)) && !matches!(value, Value::Map(_)) {
        inline(document, parents)?;
    }
    let mut parent = document;
    for (depth, step) in parents.iter().enumerate() {
        parent = container(parent, step, vacant(&at[depth + 1..], value))?;
    }
    match (parent, last) {
        (Item::Table(table), Step::Key(key)) => append(table, key, header(value)?),
        (Item::ArrayOfTables(tables), Step::Index(index)) => {
            let Value::Map(members) = value else {
                return None;
            };
            let mut table = Table::new();
            fill(&mut table, members)?;
            table.set_position(tables.get(*index).and_then(Table::position));
            tables.insert((*index).min(tables.len()), table);
        }
        (Item::Value(Toml::InlineTable(table)), Step::Key(key)) => {
            append_inline(table, key, encode(value)?);
        }
        (Item::Value(Toml::Array(array)), Step::Index(index)) => {
            insert(array, *index, encode(value)?);
        }
        _ => return None,
    }
    Some(())
}

/// The container a create makes for a missing parent.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Vacant {
    Table,
    Tables,
    Array,
}

impl Vacant {
    fn item(self) -> Item {
        match self {
            Self::Table => {
                let mut table = Table::new();
                table.set_implicit(true);
                Item::Table(table)
            }
            Self::Tables => Item::ArrayOfTables(ArrayOfTables::new()),
            Self::Array => Item::Value(Toml::Array(Array::new())),
        }
    }

    fn value(self) -> Toml {
        match self {
            Self::Table => Toml::InlineTable(InlineTable::new()),
            Self::Tables | Self::Array => Toml::Array(Array::new()),
        }
    }
}

/// The container for a missing parent of the steps `below` it, leading to `value`.
fn vacant(below: &[Step], value: &Value) -> Vacant {
    match below {
        [Step::Key(_), ..] => Vacant::Table,
        [Step::Index(_), Step::Key(_), ..] => Vacant::Tables,
        [Step::Index(_)] if matches!(value, Value::Map(_)) => Vacant::Tables,
        _ => Vacant::Array,
    }
}

fn container<'a>(item: &'a mut Item, step: &Step, vacant: Vacant) -> Option<&'a mut Item> {
    let missing = match step {
        Step::Key(key) => item.get(key.as_str()).is_none(),
        Step::Index(index) => item.get(*index).is_none(),
    };
    if missing {
        match (&mut *item, step) {
            (Item::Table(table), Step::Key(key)) => append(table, key, vacant.item()),
            (Item::Value(Toml::InlineTable(table)), Step::Key(key)) => {
                append_inline(table, key, vacant.value());
            }
            (Item::ArrayOfTables(tables), Step::Index(_)) if vacant == Vacant::Table => {
                tables.push(Table::new());
            }
            (Item::Value(Toml::Array(array)), Step::Index(index)) => {
                insert(array, *index, vacant.value());
            }
            _ => return None,
        }
    }
    child(item, step)
}

fn locate<'a>(mut item: &'a mut Item, at: &[Step]) -> Option<&'a mut Item> {
    for step in at {
        item = child(item, step)?;
    }
    Some(item)
}

fn child<'a>(item: &'a mut Item, step: &Step) -> Option<&'a mut Item> {
    match step {
        Step::Key(key) => item.as_table_like_mut()?.get_mut(key),
        Step::Index(index) => item.get_mut(*index),
    }
}

fn append(table: &mut Table, key: &str, item: Item) {
    let indentation = table
        .iter()
        .filter(|(_, sibling)| sibling.is_value())
        .last()
        .and_then(|(sibling, _)| table.key(sibling)?.leaf_decor().prefix()?.as_str())
        .map(|prefix| prefix.rsplit('\n').next().unwrap_or_default().to_owned());
    let indented = item.is_value();
    table.insert(key, item);
    if let (true, Some(indentation), Some(mut key)) = (indented, indentation, table.key_mut(key)) {
        key.leaf_decor_mut().set_prefix(indentation);
    }
}

fn append_inline(table: &mut InlineTable, key: &str, mut value: Toml) {
    let mut formatted = Key::new(key);
    let alone = table.len() == 1;
    if let Some(last) = table.iter().last().map(|(last, _)| last.to_owned())
        && let Some((last_key, Item::Value(last_value))) = table.get_key_value_mut(&last)
    {
        formatted = formatted.with_leaf_decor(last_key.leaf_decor().clone());
        if alone {
            formatted.leaf_decor_mut().set_prefix(" ");
        }
        *value.decor_mut() = last_value.decor().clone();
        last_value.decor_mut().set_suffix("");
    }
    table.insert_formatted(&formatted, value);
}

fn gap(array: &Array, index: usize) -> &str {
    let next = array.get(index).map(|next| next.decor().prefix());
    text(next.unwrap_or_else(|| Some(array.trailing())))
}

fn set_gap(array: &mut Array, index: usize, gap: String) {
    match array.get_mut(index) {
        Some(next) => next.decor_mut().set_prefix(gap),
        None => array.set_trailing(gap),
    }
}

/// `toml_edit` keeps the text after a last element without a comma as that element's.
fn free_last(array: &mut Array) {
    let Some(last) = array.iter_mut().last() else {
        return;
    };
    let suffix = text(last.decor().suffix()).to_owned();
    last.decor_mut().set_suffix("");
    let trailing = format!("{suffix}{}", text(Some(array.trailing())));
    array.set_trailing(trailing);
}

fn insert(array: &mut Array, index: usize, mut value: Toml) {
    free_last(array);
    let index = index.min(array.len());
    let held = gap(array, index).to_owned();
    let indentation = array
        .get(index)
        .or_else(|| array.iter().last())
        .and_then(|sibling| text(sibling.decor().prefix()).rsplit_once('\n'))
        .map(|(_, indentation)| indentation.to_owned());
    let prefix = match (held.split_once('\n'), indentation) {
        (Some((opening, below)), Some(indentation)) => {
            set_gap(array, index, format!("\n{below}"));
            format!("{opening}\n{indentation}")
        }
        _ if index == array.len() => if index == 0 { "" } else { " " }.to_owned(),
        _ if index == 0 => {
            set_gap(array, index, " ".to_owned());
            held
        }
        _ => held,
    };
    value.decor_mut().set_prefix(prefix);
    array.insert_formatted(index, value);
}

fn header(value: &Value) -> Option<Item> {
    Some(match value {
        Value::Map(members) => {
            let mut table = Table::new();
            fill(&mut table, members)?;
            Item::Table(table)
        }
        _ => Item::Value(encode(value)?),
    })
}

fn fill(table: &mut Table, members: &BTreeMap<String, Value>) -> Option<()> {
    for (key, member) in members {
        table.insert(key, header(member)?);
    }
    Some(())
}

fn encode(value: &Value) -> Option<Toml> {
    Some(match value {
        Value::Map(members) => Toml::InlineTable(
            members
                .iter()
                .map(|(key, member)| Some((key, encode(member)?)))
                .collect::<Option<_>>()?,
        ),
        Value::List(elements) => Toml::Array(elements.iter().map(encode).collect::<Option<_>>()?),
        Value::String(text) => Toml::from(text.as_str()),
        Value::Integer(integer) => Toml::from(*integer),
        Value::Float(float) => Toml::from(*float),
        Value::Boolean(boolean) => Toml::from(*boolean),
        Value::Datetime(datetime) => {
            Toml::from(datetime.as_str().parse::<toml_edit::Datetime>().ok()?)
        }
        Value::BigInteger(_) | Value::Null => return None,
    })
}

/// Comments of a removed unit, above it and ending its line, that no next key in its table
/// takes, placed above the first header after `after`.
#[derive(Default)]
struct Carried {
    comments: String,
    after: Option<isize>,
}

fn remove(document: &mut DocumentMut, at: &[Step]) -> Option<()> {
    let (last, parents) = at.split_last()?;
    let carried = match (locate(document.as_item_mut(), parents)?, last) {
        (Item::Table(table), Step::Key(key)) => remove_entry(table, key)?,
        (Item::Value(Toml::InlineTable(table)), Step::Key(key)) => {
            remove_inline(table, key)?;
            Carried::default()
        }
        (Item::Value(Toml::Array(array)), Step::Index(index)) => {
            remove_element(array, *index)?;
            Carried::default()
        }
        (Item::ArrayOfTables(tables), Step::Index(index)) => {
            let carried = remove_table(tables, *index)?;
            if tables.is_empty() {
                keep_empty(document, parents)?;
            }
            carried
        }
        _ => return None,
    };
    if !carried.comments.is_empty() {
        place(document, &carried);
    }
    Some(())
}

fn remove_entry(table: &mut Table, key: &str) -> Option<Carried> {
    let next = next_line(table, key);
    let (removed_key, removed) = table.remove_entry(key)?;
    if table.is_empty() {
        table.set_implicit(false);
        table.set_dotted(false);
    }
    Some(match removed {
        Item::Table(removed) => Carried {
            comments: header_comments(removed.decor()),
            after: removed.position(),
        },
        Item::ArrayOfTables(removed) => Carried {
            comments: removed
                .get(0)
                .map(|first| header_comments(first.decor()))
                .unwrap_or_default(),
            after: removed.get(0).and_then(Table::position),
        },
        Item::Value(_) | Item::None => {
            let mut comments = comments(removed_key.leaf_decor());
            if let Item::Value(value) = &removed {
                comment_lines(text(value.decor().suffix()), &mut comments);
            }
            if let Some(next) = next {
                prepend_line(table, &next, &comments)?;
                return Some(Carried::default());
            }
            Carried {
                comments,
                after: table.position(),
            }
        }
    })
}

/// The keys, through dotted tables, of the first key-value line after `key` in `table`.
fn next_line(table: &Table, key: &str) -> Option<Vec<String>> {
    let (next, mut item) = table
        .iter()
        .skip_while(|(sibling, _)| *sibling != key)
        .skip(1)
        .find(|(_, sibling)| {
            sibling.is_value() || sibling.as_table().is_some_and(Table::is_dotted)
        })?;
    let mut keys = vec![next.to_owned()];
    while let Item::Table(dotted) = item {
        let (first, inner) = dotted.iter().next()?;
        keys.push(first.to_owned());
        item = inner;
    }
    Some(keys)
}

fn prepend_line(mut table: &mut Table, keys: &[String], comments: &str) -> Option<()> {
    let (last, dotted) = keys.split_last()?;
    for key in dotted {
        table = table.get_mut(key)?.as_table_mut()?;
    }
    prepend(table.key_mut(last)?.leaf_decor_mut(), comments);
    Some(())
}

fn remove_inline(table: &mut InlineTable, key: &str) -> Option<()> {
    let keys: Vec<String> = table
        .iter()
        .map(|(sibling, _)| sibling.to_owned())
        .collect();
    let index = keys.iter().position(|sibling| sibling == key)?;
    let (removed_key, removed) = table.remove_entry(key)?;
    let comments = comments(removed_key.leaf_decor());
    if let Some(next) = keys.get(index + 1) {
        prepend(table.key_mut(next)?.leaf_decor_mut(), &comments);
    } else {
        if let Some(previous) = index
            .checked_sub(1)
            .and_then(|previous| table.get_mut(&keys[previous]))
        {
            let suffix = text(removed.decor().suffix()).to_owned();
            previous.decor_mut().set_suffix(suffix);
        }
        let trailing = format!("{comments}{}", text(Some(table.trailing())));
        table.set_trailing(trailing);
    }
    Some(())
}

fn remove_element(array: &mut Array, index: usize) -> Option<()> {
    if index >= array.len() {
        return None;
    }
    free_last(array);
    let removed = array.remove(index);
    let before = text(removed.decor().prefix());
    let after = format!("{}{}", text(removed.decor().suffix()), gap(array, index));
    let merged = match (before.split_once('\n'), after.split_once('\n')) {
        (Some((opening, above)), Some((ending, below))) => {
            let indentation = above.rsplit('\n').next().unwrap_or_default();
            let mut lines: String = above
                .split_inclusive('\n')
                .filter(|line| line.contains('#'))
                .collect();
            if ending.contains('#') {
                lines.extend([indentation, ending.trim(), "\n"]);
            }
            format!("{opening}\n{lines}{below}")
        }
        (Some(_), None) if index < array.len() => before.to_owned(),
        (Some(_), None) if before.contains('#') => {
            let end = before.rfind('\n').map_or(0, |end| end + 1);
            format!("{}{after}", &before[..end])
        }
        (None, None) if index == 0 && !array.is_empty() => before.to_owned(),
        (Some(_) | None, _) => after,
    };
    set_gap(array, index, merged);
    Some(())
}

fn remove_table(tables: &mut ArrayOfTables, index: usize) -> Option<Carried> {
    if index >= tables.len() {
        return None;
    }
    let removed = tables.remove(index);
    Some(Carried {
        comments: header_comments(removed.decor()),
        after: removed.position(),
    })
}

/// An emptied array of tables prints nothing, so it stays as an empty array.
fn keep_empty(document: &mut DocumentMut, at: &[Step]) -> Option<()> {
    let (Step::Key(key), parents) = at.split_last()? else {
        return None;
    };
    let parent = locate(document.as_item_mut(), parents)?.as_table_like_mut()?;
    parent.insert(key, Item::Value(Toml::Array(Array::new())));
    parent.key_mut(key)?.leaf_decor_mut().clear();
    Some(())
}

fn place(document: &mut DocumentMut, carried: &Carried) {
    let mut positions = Vec::new();
    visit(document.as_item_mut(), &mut |table| {
        if !table.is_dotted() && !table.is_implicit() {
            positions.extend(table.position());
        }
    });
    let mut placed = false;
    if let Some(next) = positions
        .into_iter()
        .filter(|position| Some(*position) > carried.after)
        .min()
    {
        visit(document.as_item_mut(), &mut |table| {
            if table.position() == Some(next) {
                prepend(table.decor_mut(), &carried.comments);
                placed = true;
            }
        });
    }
    if !placed {
        let trailing = format!("{}{}", carried.comments, text(Some(document.trailing())));
        document.set_trailing(trailing);
    }
}

fn visit(item: &mut Item, each: &mut impl FnMut(&mut Table)) {
    match item {
        Item::Table(table) => {
            each(table);
            for (_, child) in table.iter_mut() {
                visit(child, each);
            }
        }
        Item::ArrayOfTables(tables) => {
            for table in tables.iter_mut() {
                each(table);
                for (_, child) in table.iter_mut() {
                    visit(child, each);
                }
            }
        }
        Item::Value(_) | Item::None => {}
    }
}

fn comments(decor: &Decor) -> String {
    let prefix = text(decor.prefix());
    match prefix.rfind('\n') {
        Some(end) if prefix.contains('#') => prefix[..=end].to_owned(),
        _ => String::new(),
    }
}

/// The comment lines above a table header and the comment ending its line.
fn header_comments(decor: &Decor) -> String {
    let mut lines = comments(decor);
    comment_lines(text(decor.suffix()), &mut lines);
    lines
}

/// Appends each comment in `raw`, text holding only whitespace, commas and comments, to
/// `lines` as a line of its own.
fn comment_lines(raw: &str, lines: &mut String) {
    for line in raw.lines() {
        if let Some(start) = line.find('#') {
            lines.push_str(line[start..].trim_end());
            lines.push('\n');
        }
    }
}

/// Appends every comment inside the entries of `table`, in order, to `lines`.
fn entry_comments(table: &dyn TableLike, lines: &mut String) {
    for (key, item) in table.iter() {
        if let Some(key) = table.key(key) {
            comment_lines(text(key.leaf_decor().prefix()), lines);
            comment_lines(text(key.dotted_decor().prefix()), lines);
            comment_lines(text(key.dotted_decor().suffix()), lines);
        }
        match item {
            Item::Value(value) => value_comments(value, lines),
            Item::Table(table) => {
                comment_lines(text(table.decor().prefix()), lines);
                comment_lines(text(table.decor().suffix()), lines);
                entry_comments(table, lines);
            }
            Item::ArrayOfTables(tables) => {
                for table in tables {
                    comment_lines(text(table.decor().prefix()), lines);
                    comment_lines(text(table.decor().suffix()), lines);
                    entry_comments(table, lines);
                }
            }
            Item::None => {}
        }
    }
}

/// Appends every comment beside and inside `value`, in order, to `lines`.
fn value_comments(value: &Toml, lines: &mut String) {
    comment_lines(text(value.decor().prefix()), lines);
    match value {
        Toml::Array(array) => {
            for element in array {
                value_comments(element, lines);
            }
            comment_lines(text(Some(array.trailing())), lines);
        }
        Toml::InlineTable(table) => {
            entry_comments(table, lines);
            comment_lines(text(Some(table.trailing())), lines);
        }
        _ => {}
    }
    comment_lines(text(value.decor().suffix()), lines);
}

fn prepend(decor: &mut Decor, comments: &str) {
    if !comments.is_empty() {
        let prefix = format!("{comments}{}", text(decor.prefix()));
        decor.set_prefix(prefix);
    }
}

fn text(raw: Option<&RawString>) -> &str {
    raw.and_then(RawString::as_str).unwrap_or_default()
}
#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{edit, parse};
    use crate::comment::Slot;
    use crate::error::FormatError;
    use crate::format::{self, Edit, Format, Notes, Step};
    use crate::value::{Datetime, Value};

    fn at(keys: &[&str]) -> Vec<Step> {
        keys.iter()
            .map(|key| Step::Key((*key).to_owned()))
            .collect()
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

    fn datetime(text: &str) -> Value {
        Value::Datetime(Datetime::parse(text).unwrap())
    }

    fn edited(source: &str, edits: &[Edit]) -> String {
        String::from_utf8(format::edit(Format::Toml, source.as_bytes(), edits).unwrap()).unwrap()
    }

    #[test]
    fn parse_notes_the_comments_beside_each_value() {
        let document = format::parse(
            Format::Toml,
            b"# the name\nname = \"x\" # shown\nrun = [\n  # first\n  \"a\", # pin\n  \"b\" # last\n]\n\n# lints\n[lints] # all\nrust = 1\n",
        )
        .unwrap();
        let notes = |above: &[&str], trailing: Option<&str>| Notes {
            above: above.iter().map(|line| (*line).to_owned()).collect(),
            trailing: trailing.map(str::to_owned),
            loose: Vec::new(),
        };
        let element = |index| [at(&["run"]), vec![Step::Index(index)]].concat();
        assert_eq!(
            document.notes,
            BTreeMap::from([
                (at(&["name"]), notes(&["the name"], Some("shown"))),
                (element(0), notes(&["first"], Some("pin"))),
                (element(1), notes(&[], Some("last"))),
                (at(&["lints"]), notes(&["lints"], Some("all"))),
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
        let element = |index| [at(&["run"]), vec![Step::Index(index)]].concat();
        assert_eq!(
            edited(
                "# mine\nname = \"x\" # v1\nrun = [\n  \"a\",\n  \"b\",\n]\n\n[lints]\nrust = 1\n",
                &[
                    uncomment(at(&["name"]), Slot::Trailing, "v1"),
                    comment(at(&["name"]), Slot::Trailing, "v2"),
                    comment(at(&["name"]), Slot::Above, "the name"),
                    comment(element(0), Slot::Trailing, "pin"),
                    comment(element(1), Slot::Above, "second"),
                    comment(element(1), Slot::Trailing, "last"),
                    comment(at(&["lints"]), Slot::Trailing, "all"),
                ],
            ),
            "# mine\n# the name\nname = \"x\" # v2\nrun = [\n  \"a\", # pin\n  # second\n  \"b\", # last\n]\n\n[lints] # all\nrust = 1\n",
        );
        let inline = "run = [\"a\", \"b\"]\n";
        assert_eq!(
            edited(inline, &[comment(element(0), Slot::Trailing, "no room")]),
            inline,
        );
    }

    #[test]
    fn edit_replacing_a_table_or_list_keeps_the_comments_inside_it() {
        let table = edited(
            "[lints.rust]\n# never\nunsafe_code = \"forbid\" # see SECURITY.md\n# legacy\nold = \"warn\"\nkeep = 1\n",
            &[Edit::Replace {
                at: at(&["lints", "rust"]),
                value: map([
                    ("unsafe_code", text("deny")),
                    ("keep", Value::Integer(1)),
                    ("new", text("warn")),
                ]),
            }],
        );
        assert_eq!(
            table,
            "[lints.rust]\n# never\nunsafe_code = \"deny\" # see SECURITY.md\n# legacy\nkeep = 1\nnew = \"warn\"\n"
        );
        let list = edited(
            "run = [\n  \"a\", # pin\n  \"b\",\n]\n",
            &[Edit::Replace {
                at: at(&["run"]),
                value: Value::List(vec![text("c"), text("b"), text("d")]),
            }],
        );
        assert_eq!(list, "run = [\n  \"c\", # pin\n  \"b\",\n  \"d\",\n]\n");
    }

    #[test]
    fn parse_reads_values_datetimes_and_comments_inside_values() {
        let empty = parse(b"").unwrap();
        assert_eq!(empty.value, map([]));
        assert!(empty.commented.is_empty());
        assert!(empty.duplicated.is_empty());

        let document = parse(
            br#"# leading
title = "meros" # trailing

[tool]
args = [
  "a", # pinned
  "b",
]
plain = [1, 2.0]
inline = { on = true }
when = 1979-05-27T07:32:00Z
local = 1979-05-27T07:32:00
date = 1979-05-27
time = 07:32:00

[tool.quiet]
n = 1
"#,
        )
        .unwrap();
        assert_eq!(
            document.value,
            map([
                ("title", text("meros")),
                (
                    "tool",
                    map([
                        ("args", Value::List(vec![text("a"), text("b")])),
                        (
                            "plain",
                            Value::List(vec![Value::Integer(1), Value::Float(2.0)]),
                        ),
                        ("inline", map([("on", Value::Boolean(true))])),
                        ("when", datetime("1979-05-27T07:32:00Z")),
                        ("local", datetime("1979-05-27T07:32:00")),
                        ("date", datetime("1979-05-27")),
                        ("time", datetime("07:32:00")),
                        ("quiet", map([("n", Value::Integer(1))])),
                    ]),
                ),
            ]),
        );
        assert!(document.commented.contains(&at(&["tool", "args"])));
        for quiet in [
            at(&["title"]),
            at(&["tool", "plain"]),
            at(&["tool", "inline"]),
            at(&["tool", "quiet"]),
        ] {
            assert!(
                !document.commented.contains(&quiet),
                "{quiet:?} holds no comment inside",
            );
        }
        assert!(document.duplicated.is_empty());

        assert!(matches!(parse(b"a = "), Err(FormatError::Syntax { .. })));
    }

    #[test]
    fn edit_replaces_and_removes_units_keeping_every_comment_outside_them() {
        let source = r#"# top
[tool]
# about owner
owner = "me" # mine
# about gone
gone = 1
# about next
next = true

[keep]
# about only
only = "x"
"#;
        assert_eq!(
            edited(
                source,
                &[
                    Edit::Replace {
                        at: at(&["tool", "owner"]),
                        value: text("you"),
                    },
                    Edit::Remove {
                        at: at(&["tool", "gone"]),
                    },
                    Edit::Remove {
                        at: at(&["keep", "only"]),
                    },
                ],
            ),
            r#"# top
[tool]
# about owner
owner = "you" # mine
# about gone
# about next
next = true

[keep]
# about only
"#,
        );
    }

    #[test]
    fn edit_creates_units_in_sibling_style_and_new_files_in_default_style() {
        let source = r"[a]
  x = 1
  inline = { p = 1 }

[b]
y = 2
";
        assert_eq!(
            edited(
                source,
                &[
                    Edit::Create {
                        at: at(&["a", "z"]),
                        value: Value::Integer(3),
                    },
                    Edit::Create {
                        at: at(&["a", "inline", "q"]),
                        value: Value::Integer(2),
                    },
                    Edit::Create {
                        at: at(&["c", "w"]),
                        value: text("v"),
                    },
                ],
            ),
            r#"[a]
  x = 1
  inline = { p = 1, q = 2 }
  z = 3

[b]
y = 2

[c]
w = "v"
"#,
        );

        let created = edit(
            b"",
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
        )
        .unwrap();
        assert_eq!(
            parse(&created).unwrap().value,
            map([
                ("top", Value::Integer(1)),
                ("tool", map([("owner", text("you"))])),
            ]),
        );
    }

    #[test]
    fn edit_creates_list_elements_under_missing_parents() {
        let args = vec![
            Step::Key("tool".to_owned()),
            Step::Key("args".to_owned()),
            Step::Index(0),
        ];
        let repos = vec![Step::Key("repos".to_owned()), Step::Index(0)];
        assert_eq!(
            edited(
                "",
                &[
                    Edit::Create {
                        at: args,
                        value: text("a"),
                    },
                    Edit::Create {
                        at: repos,
                        value: map([("id", text("ruff"))]),
                    },
                ],
            ),
            r#"[tool]
args = ["a"]

[[repos]]
id = "ruff"
"#,
        );

        let nested = vec![
            Step::Key("repos".to_owned()),
            Step::Index(0),
            Step::Key("args".to_owned()),
            Step::Index(0),
        ];
        assert_eq!(
            parse(
                edited(
                    "",
                    &[Edit::Create {
                        at: nested,
                        value: text("--fix")
                    }]
                )
                .as_bytes()
            )
            .unwrap()
            .value,
            map([(
                "repos",
                Value::List(vec![map([("args", Value::List(vec![text("--fix")]))])]),
            )]),
        );
    }

    #[test]
    fn edit_refuses_list_creates_off_the_original_length() {
        let list = |index| vec![Step::Key("list".to_owned()), Step::Index(index)];
        let missing = vec![Step::Key("missing".to_owned()), Step::Index(1)];
        for unfit in [list(0), list(5), missing] {
            assert_eq!(
                format::edit(
                    Format::Toml,
                    b"list = [1]\n",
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
    fn edit_replaces_an_array_of_tables_keeping_its_leading_comment() {
        let source = r#"[tool]
x = 1

# servers we own
[[tool.items]]
name = "a"
"#;
        assert_eq!(
            edited(
                source,
                &[Edit::Replace {
                    at: at(&["tool", "items"]),
                    value: Value::List(vec![map([("id", text("ruff"))])]),
                }],
            ),
            r#"[tool]
x = 1

# servers we own
[[tool.items]]
id = "ruff"
"#,
        );
        assert_eq!(
            edited(
                source,
                &[Edit::Replace {
                    at: at(&["tool", "items"]),
                    value: Value::List(vec![text("a")]),
                }],
            ),
            r#"[tool]
x = 1

# servers we own
items = ["a"]
"#,
        );
    }

    #[test]
    fn edit_moves_a_removed_comment_before_a_dotted_key() {
        assert_eq!(
            edited(
                "[tool]\n# about gone\ngone = 1\nsub.x = 2\n\n[other]\ny = 2\n",
                &[Edit::Remove {
                    at: at(&["tool", "gone"]),
                }],
            ),
            "[tool]\n# about gone\nsub.x = 2\n\n[other]\ny = 2\n",
        );
    }

    #[test]
    fn edit_moves_the_comment_ending_a_removed_line() {
        let remove = |keys: &[&str]| Edit::Remove { at: at(keys) };
        assert_eq!(
            edited("a = 1 # note\nb = 2\n", &[remove(&["a"])]),
            "# note\nb = 2\n",
        );
        assert_eq!(
            edited(
                "[s]\nb = 2\na = 1 # note\n\n[t]\nk = 1\n",
                &[remove(&["s", "a"])]
            ),
            "[s]\nb = 2\n# note\n\n[t]\nk = 1\n",
        );
        assert_eq!(
            edited("x = 0\n[s]\na = 1 # note\n", &[remove(&["s", "a"])]),
            "x = 0\n[s]\n# note\n",
        );
        assert_eq!(
            edited(
                "[t]\na = 1 # note\nb = 2\n",
                &[Edit::Replace {
                    at: at(&["t"]),
                    value: map([("b", Value::Integer(3))]),
                }],
            ),
            "[t]\n# note\nb = 3\n",
        );
    }

    #[test]
    fn edit_carries_the_comments_of_a_table_replaced_by_a_value() {
        let replace = |keys: &[&str], value| Edit::Replace {
            at: at(keys),
            value,
        };
        assert_eq!(
            edited(
                "x = 0\n# about t\n[t] # hdr\nk = 1\n",
                &[replace(&["t"], Value::Integer(5))]
            ),
            "x = 0\n# about t\nt = 5 # hdr\n",
        );
        assert_eq!(
            edited(
                "# head\n[[x]]\n# k\nk = 1 # t\n\n# second\n[[x]]\nk = 2\n",
                &[replace(&["x"], Value::List(Vec::new()))]
            ),
            "# head\n# k\n# t\n# second\nx = []\n",
        );
        assert_eq!(
            edited(
                "[[x]]\n# k\nk = 1 # t\n",
                &[replace(&["x"], Value::List(vec![Value::Integer(1)]))]
            ),
            "# k\n# t\nx = [1]\n",
        );
    }
}
