use std::fmt;

use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize};

use crate::format::Step;

/// A comment the tool writes beside a value: at a position inside the declared value, on the
/// line above it or ending its line.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Comment {
    /// The position inside the declared value, by member name and list index; empty for the
    /// value itself.
    pub within: Vec<Within>,
    /// Where the comment goes.
    pub slot: Slot,
    /// The comment's text, without the format's comment marker.
    pub text: String,
}

/// One step into a declared value; stored as the member's name or the element's index.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(untagged)]
pub enum Within {
    /// A map member by name.
    Key(String),
    /// A list element by index.
    Index(usize),
}

impl<'de> Deserialize<'de> for Within {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Step;

        impl Visitor<'_> for Step {
            type Value = Within;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a member name or an element index")
            }

            fn visit_str<E: de::Error>(self, name: &str) -> Result<Within, E> {
                Ok(Within::Key(name.to_owned()))
            }

            fn visit_u64<E: de::Error>(self, index: u64) -> Result<Within, E> {
                usize::try_from(index).map(Within::Index).map_err(E::custom)
            }

            // Readers of Nickel data, as gens's, hand every number over as a float.
            fn visit_f64<E: de::Error>(self, index: f64) -> Result<Within, E> {
                index
                    .to_string()
                    .parse()
                    .map(Within::Index)
                    .map_err(|_| E::custom(format!("no element index: {index}")))
            }
        }

        deserializer.deserialize_any(Step)
    }
}

/// Where a comment goes relative to its value; stored as its name, `above` or `trailing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(into = "&str", try_from = "String")]
pub enum Slot {
    /// On its own line above the value.
    Above,
    /// At the end of the value's first line.
    Trailing,
}

impl From<Slot> for &'static str {
    fn from(slot: Slot) -> Self {
        match slot {
            Slot::Above => "above",
            Slot::Trailing => "trailing",
        }
    }
}

impl TryFrom<String> for Slot {
    type Error = String;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        match name.as_str() {
            "above" => Ok(Self::Above),
            "trailing" => Ok(Self::Trailing),
            _ => Err(format!(
                "no comment slot `{name}`; one of `above`, `trailing`"
            )),
        }
    }
}

impl Within {
    pub(crate) fn step(&self) -> Step {
        match self {
            Self::Key(key) => Step::Key(key.clone()),
            Self::Index(index) => Step::Index(*index),
        }
    }

    pub(crate) fn of(step: &Step) -> Self {
        match step {
            Step::Key(key) => Self::Key(key.clone()),
            Step::Index(index) => Self::Index(*index),
        }
    }
}

/// The comments inside the part of a value that `step` leads to, relative to that part.
pub(crate) fn below(comments: &[Comment], step: &Within) -> Vec<Comment> {
    comments
        .iter()
        .filter_map(|comment| {
            let (first, rest) = comment.within.split_first()?;
            (first == step).then(|| Comment {
                within: rest.to_vec(),
                slot: comment.slot,
                text: comment.text.clone(),
            })
        })
        .collect()
}
