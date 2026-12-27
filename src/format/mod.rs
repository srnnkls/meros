mod json;
mod merge;
mod toml;
mod yaml;

#[cfg(test)]
mod property;

use std::collections::{BTreeMap, BTreeSet};

use crate::comment::Slot;
use crate::error::FormatError;
use crate::value::Value;

/// A target file's format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// TOML.
    Toml,
    /// JSON and JSONC.
    Json,
    /// YAML 1.2, core schema.
    Yaml,
}

/// A parsed target document, the compound values holding a comment inside them, the values
/// whose own line holds a comment, and the map keys appearing more than once, which `value`
/// holds only once.
#[derive(Debug, Clone)]
pub(crate) struct Document {
    pub(crate) value: Value,
    pub(crate) commented: BTreeSet<Vec<Step>>,
    pub(crate) annotated: BTreeSet<Vec<Step>>,
    pub(crate) duplicated: BTreeSet<Vec<Step>>,
    pub(crate) notes: BTreeMap<Vec<Step>, Notes>,
}

impl Document {
    fn remarks<'a>(&'a self, at: &'a [Step]) -> impl Iterator<Item = Remark<'a>> {
        self.notes
            .range(at.to_vec()..)
            .take_while(move |(position, _)| position.starts_with(at))
            .flat_map(move |(position, notes)| {
                let within = &position[at.len()..];
                let remark = move |place| {
                    move |text: &'a String| Remark {
                        within,
                        place,
                        text,
                    }
                };
                let above = notes.above.iter().map(remark(Place::Beside(Slot::Above)));
                let trailing = notes.trailing.iter();
                above
                    .chain(trailing.map(remark(Place::Beside(Slot::Trailing))))
                    .chain(notes.loose.iter().map(remark(Place::Loose)))
            })
    }
}

#[derive(Clone, Copy)]
enum Place {
    Beside(Slot),
    Loose,
}

#[derive(Clone, Copy)]
struct Remark<'a> {
    within: &'a [Step],
    place: Place,
    text: &'a str,
}

impl Remark<'_> {
    fn is_inside(&self) -> bool {
        match self.place {
            Place::Beside(_) => !self.within.is_empty(),
            Place::Loose => true,
        }
    }

    fn taken(&self, at: &[Step]) -> Option<Write> {
        match self.place {
            Place::Beside(slot) => Some(Write::Uncomment(Note {
                at: [at, self.within].concat(),
                slot,
                text: self.text.to_owned(),
            })),
            Place::Loose => None,
        }
    }

    fn put(&self, at: &[Step]) -> Write {
        Write::Carry(Note {
            at: [at, self.within].concat(),
            slot: match self.place {
                Place::Beside(slot) => slot,
                Place::Loose => Slot::Above,
            },
            text: self.text.to_owned(),
        })
    }
}

/// The comments of one value: the texts of the comment lines above it and of the comment
/// ending its first line, without their markers, and the lines of the comments inside it that
/// sit beside none of its members or elements.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Notes {
    pub(crate) above: Vec<String>,
    pub(crate) trailing: Option<String>,
    pub(crate) loose: Vec<String>,
}

/// A comment's text: the body after its marker and one space.
pub(crate) fn body<'a>(comment: &'a str, marker: &str) -> &'a str {
    let body = comment.strip_prefix(marker).unwrap_or(comment);
    body.strip_prefix(' ').unwrap_or(body)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Step {
    Key(String),
    Index(usize),
}

/// A value and where it goes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Placed {
    pub(crate) at: Vec<Step>,
    pub(crate) value: Value,
}

/// One comment beside the value at `at`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Note {
    pub(crate) at: Vec<Step>,
    pub(crate) slot: Slot,
    pub(crate) text: String,
}

/// What a plan changes in a document. Every `at` names a position in the document as read,
/// except in `comments`, where it names the position after the replaces and creates. A created
/// list element sits at the list's original length, so creates into one list append in their
/// order. A comment goes in only where its slot is free and the line can take it.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Changes {
    pub(crate) uncomments: Vec<Note>,
    pub(crate) replaces: Vec<Placed>,
    pub(crate) creates: Vec<Placed>,
    pub(crate) comments: Vec<Note>,
    pub(crate) removals: BTreeSet<Vec<Step>>,
}

#[cfg(test)]
impl Changes {
    fn uncomment(mut self, at: Vec<Step>, slot: Slot, text: &str) -> Self {
        let text = text.to_owned();
        self.uncomments.push(Note { at, slot, text });
        self
    }

    fn replace(mut self, at: Vec<Step>, value: Value) -> Self {
        self.replaces.push(Placed { at, value });
        self
    }

    fn create(mut self, at: Vec<Step>, value: Value) -> Self {
        self.creates.push(Placed { at, value });
        self
    }

    fn comment(mut self, at: Vec<Step>, slot: Slot, text: &str) -> Self {
        let text = text.to_owned();
        self.comments.push(Note { at, slot, text });
        self
    }

    fn remove(mut self, at: Vec<Step>) -> Self {
        self.removals.insert(at);
        self
    }
}

/// One entry to write, at a position in the text as the writes before it leave it.
#[derive(Debug)]
enum Write {
    Set(Placed),
    Insert(Placed),
    Remove(Vec<Step>),
    Uncomment(Note),
    Comment(Note),
    /// Puts back a comment the document held: in its slot, else above the value at `at` or the
    /// nearest one around it whose line can take it.
    Carry(Note),
}

impl Write {
    fn at(&self) -> &[Step] {
        match self {
            Self::Set(placed) | Self::Insert(placed) => &placed.at,
            Self::Remove(at) => at,
            Self::Uncomment(note) | Self::Comment(note) | Self::Carry(note) => &note.at,
        }
    }
}

/// Where a carried comment can go, the first place first.
fn places(at: &[Step], slot: Slot) -> impl Iterator<Item = (&[Step], Slot)> {
    let around = (1..=at.len())
        .rev()
        .map(|depth| (&at[..depth], Slot::Above));
    std::iter::once((at, slot)).chain(around)
}

pub(crate) fn parse(format: Format, bytes: &[u8]) -> Result<Document, FormatError> {
    match format {
        Format::Toml => toml::parse(bytes),
        Format::Json => json::parse(bytes),
        Format::Yaml => yaml::parse(bytes),
    }
}

pub(crate) fn edit(
    format: Format,
    bytes: &[u8],
    changes: &Changes,
) -> Result<Vec<u8>, FormatError> {
    let read = parse(format, bytes)?;
    let mut creates = changes.creates.iter();
    if !creates.all(|create| appends(&read.value, &create.at)) {
        return Err(FormatError::UnfitEdit);
    }
    if changes.uncomments.is_empty() {
        return write(format, bytes, &writes(&read, changes)?);
    }
    let uncomments = changes.uncomments.iter().cloned();
    let uncomments: Vec<Write> = uncomments.map(Write::Uncomment).collect();
    let bytes = write(format, bytes, &uncomments)?;
    write(format, &bytes, &writes(&parse(format, &bytes)?, changes)?)
}

/// The writes that bring `changes` into `read`, which no longer holds the comments they take
/// out. Removals come last, from the highest position down, so none moves another's position.
fn writes(read: &Document, changes: &Changes) -> Result<Vec<Write>, FormatError> {
    let mut writes = Vec::new();
    for Placed { at, value } in &changes.replaces {
        writes.extend(merge::replace(read, at, value).ok_or(FormatError::UnfitEdit)?);
    }
    let mut appended: BTreeMap<&[Step], usize> = BTreeMap::new();
    for Placed { at, value } in &changes.creates {
        let before = appended.entry(at).or_default();
        let mut at = at.clone();
        if let Some(Step::Index(index)) = at.last_mut() {
            *index += *before;
        }
        *before += 1;
        let value = value.clone();
        writes.push(Write::Insert(Placed { at, value }));
    }
    writes.extend(changes.comments.iter().cloned().map(Write::Comment));
    writes.extend(changes.removals.iter().rev().cloned().map(Write::Remove));
    Ok(writes)
}

fn write(format: Format, bytes: &[u8], writes: &[Write]) -> Result<Vec<u8>, FormatError> {
    match format {
        Format::Toml => toml::write(bytes, writes),
        Format::Json => json::write(bytes, writes),
        Format::Yaml => yaml::write(bytes, writes),
    }
}

pub(crate) fn loses_comment(format: Format, bytes: &[u8], at: &[Step], value: &Value) -> bool {
    let count = |bytes: &[u8]| Some(parse(format, bytes).ok()?.remarks(&[]).count());
    let replace = Placed {
        at: at.to_vec(),
        value: value.clone(),
    };
    let changes = Changes {
        replaces: vec![replace],
        ..Changes::default()
    };
    let written = edit(format, bytes, &changes).ok();
    written.and_then(|written| count(&written)) < count(bytes)
}

/// Whether a create at `at` lands at the end of every list `read` lacks it in: list steps
/// the document holds lead through it, the first one it lacks sits at the list's length.
fn appends(read: &Value, at: &[Step]) -> bool {
    let mut node = Some(read);
    for (depth, step) in at.iter().enumerate() {
        node = match step {
            Step::Key(key) => match node {
                Some(Value::Map(members)) => members.get(key),
                _ => None,
            },
            Step::Index(index) => {
                let elements = match node {
                    Some(Value::List(elements)) => elements.as_slice(),
                    _ => &[],
                };
                let last = depth + 1 == at.len();
                if *index > elements.len() || (last && *index < elements.len()) {
                    return false;
                }
                elements.get(*index)
            }
        };
    }
    true
}

/// Whether a document of `format` can hold `value`.
pub(crate) fn encodable(format: Format, value: &Value) -> bool {
    match format {
        Format::Toml => toml::encodable(value),
        Format::Json => json::encodable(value),
        Format::Yaml => yaml::encodable(value),
    }
}
