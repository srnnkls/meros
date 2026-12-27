mod json;
mod merge;
mod toml;
mod yaml;

#[cfg(test)]
mod property;

use std::borrow::Cow;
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

    fn taken(&self, at: &[Step]) -> Option<Edit> {
        match self.place {
            Place::Beside(slot) => Some(Edit::Uncomment {
                at: [at, self.within].concat(),
                slot,
                text: self.text.to_owned(),
            }),
            Place::Loose => None,
        }
    }

    fn put(&self, at: &[Step]) -> Edit {
        Edit::Carry {
            at: [at, self.within].concat(),
            slot: match self.place {
                Place::Beside(slot) => slot,
                Place::Loose => Slot::Above,
            },
            text: self.text.to_owned(),
        }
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

/// One change to a document; every `at` names a position in the document as read, except
/// a comment's, which names the position after the replaces and creates. A created list
/// element sits at the list's original length, so creates into one list append in edit
/// order. A comment goes in only where its slot is free and the line can take it.
///
/// A format's own `edit` takes them one by one: there every `at` is a position in the document
/// as it stands, and a create inserts at its place in a list.
#[derive(Debug, Clone)]
pub(crate) enum Edit {
    Replace {
        at: Vec<Step>,
        value: Value,
    },
    Create {
        at: Vec<Step>,
        value: Value,
    },
    Remove {
        at: Vec<Step>,
    },
    Uncomment {
        at: Vec<Step>,
        slot: Slot,
        text: String,
    },
    Comment {
        at: Vec<Step>,
        slot: Slot,
        text: String,
    },
    /// Puts back a comment the document held: in its slot, else above the value at `at` or the
    /// nearest one around it whose line can take it.
    Carry {
        at: Vec<Step>,
        slot: Slot,
        text: String,
    },
}

impl Edit {
    fn at(&self) -> &[Step] {
        match self {
            Self::Replace { at, .. }
            | Self::Create { at, .. }
            | Self::Remove { at }
            | Self::Uncomment { at, .. }
            | Self::Comment { at, .. }
            | Self::Carry { at, .. } => at,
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

/// Applies `edits` in their `ordered` order.
pub(crate) fn edit(format: Format, bytes: &[u8], edits: &[Edit]) -> Result<Vec<u8>, FormatError> {
    let read = parse(format, bytes)?.value;
    let creates_fit = edits.iter().all(|edit| match edit {
        Edit::Create { at, .. } => appends(&read, at),
        _ => true,
    });
    if !creates_fit {
        return Err(FormatError::UnfitEdit);
    }
    let ordered = ordered(edits);
    let taken = ordered.partition_point(|edit| matches!(edit, Edit::Uncomment { .. }));
    let (uncomments, changes) = ordered.split_at(taken);
    let bytes = if uncomments.is_empty() {
        Cow::Borrowed(bytes)
    } else {
        let uncomments: Vec<Edit> = uncomments.iter().copied().cloned().collect();
        Cow::Owned(write(format, bytes, &uncomments)?)
    };
    write(format, &bytes, &single(&parse(format, &bytes)?, changes)?)
}

fn single(read: &Document, changes: &[&Edit]) -> Result<Vec<Edit>, FormatError> {
    let mut appended: BTreeMap<&[Step], usize> = BTreeMap::new();
    let mut single = Vec::new();
    for change in changes {
        match change {
            Edit::Replace { at, value } => {
                single.extend(merge::replace(read, at, value).ok_or(FormatError::UnfitEdit)?);
            }
            Edit::Create { at, value } => {
                let before = appended.entry(at).or_default();
                let mut at = at.clone();
                if let Some(Step::Index(index)) = at.last_mut() {
                    *index += *before;
                }
                *before += 1;
                single.push(Edit::Create {
                    at,
                    value: value.clone(),
                });
            }
            Edit::Remove { .. }
            | Edit::Uncomment { .. }
            | Edit::Comment { .. }
            | Edit::Carry { .. } => {
                single.push((*change).clone());
            }
        }
    }
    Ok(single)
}

fn write(format: Format, bytes: &[u8], edits: &[Edit]) -> Result<Vec<u8>, FormatError> {
    match format {
        Format::Toml => toml::edit(bytes, edits),
        Format::Json => json::edit(bytes, edits),
        Format::Yaml => yaml::edit(bytes, edits),
    }
}

pub(crate) fn loses_comment(format: Format, bytes: &[u8], at: &[Step], value: &Value) -> bool {
    let count = |bytes: &[u8]| Some(parse(format, bytes).ok()?.remarks(&[]).count());
    let replace = Edit::Replace {
        at: at.to_vec(),
        value: value.clone(),
    };
    let written = edit(format, bytes, &[replace]).ok();
    written.and_then(|written| count(&written)) < count(bytes)
}

/// `edits` in the order that keeps every `at` as its edit names it: comments taken out,
/// changes in the given order, comments put in, then removals from the highest position down.
pub(crate) fn ordered(edits: &[Edit]) -> Vec<&Edit> {
    let mut removals: Vec<(&Vec<Step>, &Edit)> = edits
        .iter()
        .filter_map(|edit| match edit {
            Edit::Remove { at } => Some((at, edit)),
            _ => None,
        })
        .collect();
    removals.sort_unstable_by(|(a, _), (b, _)| b.cmp(a));
    let of = |kind: fn(&Edit) -> bool| edits.iter().filter(move |edit| kind(edit));
    of(|edit| matches!(edit, Edit::Uncomment { .. }))
        .chain(of(|edit| {
            matches!(edit, Edit::Replace { .. } | Edit::Create { .. })
        }))
        .chain(of(|edit| matches!(edit, Edit::Comment { .. })))
        .chain(removals.into_iter().map(|(_, edit)| edit))
        .collect()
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
