mod json;
mod toml;
mod yaml;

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

impl Format {
    /// Whether replacing the compound value `held` with `value` keeps the comments inside it:
    /// YAML merges any two values, TOML two tables or two lists.
    pub(crate) fn keeps_inner_comments(self, held: &Value, value: &Value) -> bool {
        match self {
            Self::Yaml => true,
            Self::Toml => matches!(
                (held, value),
                (Value::Map(_), Value::Map(_)) | (Value::List(_), Value::List(_))
            ),
            Self::Json => false,
        }
    }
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
    /// The comments beside each value, by its position; formats without comment edits
    /// leave it empty.
    pub(crate) notes: BTreeMap<Vec<Step>, Notes>,
}

/// The comments of one value: the texts of the comment lines above it and of the comment
/// ending its first line, without their markers, and the count of comments inside it that
/// sit beside none of its members or elements.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Notes {
    pub(crate) above: Vec<String>,
    pub(crate) trailing: Option<String>,
    pub(crate) loose: usize,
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
    match format {
        Format::Toml => toml::edit(bytes, ordered),
        Format::Json => json::edit(bytes, ordered),
        Format::Yaml => yaml::edit(bytes, ordered),
    }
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
