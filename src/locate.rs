use std::collections::BTreeMap;

use crate::format::{Format, Step};
use crate::path::{Literal, Segment};
use crate::unit::{element_key, identify};
use crate::value::Value;

/// Whether `segment` selects an element of a list.
pub(crate) fn in_list(segment: &Segment) -> bool {
    !matches!(segment, Segment::Key(_))
}

/// Whether `segment` selects `element` of a list.
fn selects(segment: &Segment, element: &Value, format: Format) -> bool {
    match segment {
        Segment::Select { field, literal } => identify(element, field).as_ref() == Some(literal),
        Segment::Element(json) => element_key(element, format).as_ref() == Some(json),
        Segment::Key(_) | Segment::Any => false,
    }
}

/// Where a unit's segments lead in a document.
pub(crate) enum Located<'a> {
    Present(Vec<Step>, &'a Value),
    /// The first `found` segments lead to `steps`; `length` is the list the next segment
    /// selects in.
    Missing {
        steps: Vec<Step>,
        found: usize,
        length: usize,
    },
    Duplicated,
}

impl Located<'_> {
    pub(crate) fn at(&self) -> Option<&[Step]> {
        match self {
            Self::Present(at, _) => Some(at),
            Self::Missing { .. } | Self::Duplicated => None,
        }
    }
}

pub(crate) fn locate<'a>(root: &'a Value, segments: &[Segment], format: Format) -> Located<'a> {
    let mut node = root;
    let mut steps = Vec::new();
    for (found, segment) in segments.iter().enumerate() {
        let next = match (segment, node) {
            (Segment::Key(key), Value::Map(members)) => members
                .get(key)
                .map(|member| (Step::Key(key.clone()), member)),
            (Segment::Select { .. } | Segment::Element(_), Value::List(elements)) => {
                let mut matching = elements
                    .iter()
                    .enumerate()
                    .filter(|(_, element)| selects(segment, element, format));
                match (matching.next(), matching.next()) {
                    (Some(_), Some(_)) => return Located::Duplicated,
                    (first, _) => first.map(|(index, element)| (Step::Index(index), element)),
                }
            }
            _ => None,
        };
        let Some((step, value)) = next else {
            let length = match node {
                Value::List(elements) => elements.len(),
                _ => 0,
            };
            return Located::Missing {
                steps,
                found,
                length,
            };
        };
        steps.push(step);
        node = value;
    }
    Located::Present(steps, node)
}

/// Every position `segments` lead to, one for each of several values sharing the key.
pub(crate) fn positions(root: &Value, segments: &[Segment], format: Format) -> Vec<Vec<Step>> {
    let mut found = vec![(Vec::new(), root)];
    for segment in segments {
        found = found
            .into_iter()
            .flat_map(|(at, node)| {
                let parts: Vec<(Step, &Value)> = match (segment, node) {
                    (Segment::Key(key), Value::Map(members)) => members
                        .get(key)
                        .map(|member| (Step::Key(key.clone()), member))
                        .into_iter()
                        .collect(),
                    (_, Value::List(elements)) => elements
                        .iter()
                        .enumerate()
                        .filter(|(_, element)| selects(segment, element, format))
                        .map(|(index, element)| (Step::Index(index), element))
                        .collect(),
                    _ => Vec::new(),
                };
                parts
                    .into_iter()
                    .map(move |(step, part)| ([at.as_slice(), &[step]].concat(), part))
            })
            .collect();
    }
    found.into_iter().map(|(at, _)| at).collect()
}

pub(crate) fn value_at<'a>(mut value: &'a Value, steps: &[Step]) -> Option<&'a Value> {
    for step in steps {
        value = match (step, value) {
            (Step::Key(key), Value::Map(members)) => members.get(key)?,
            (Step::Index(index), Value::List(elements)) => elements.get(*index)?,
            _ => return None,
        };
    }
    Some(value)
}

/// The position of every member or element of the value at `at`.
pub(crate) fn within(at: &[Step], value: &Value) -> Vec<Vec<Step>> {
    let steps: Vec<Step> = match value {
        Value::Map(members) => members.keys().cloned().map(Step::Key).collect(),
        Value::List(elements) => (0..elements.len()).map(Step::Index).collect(),
        _ => Vec::new(),
    };
    steps
        .into_iter()
        .map(|step| at.iter().cloned().chain([step]).collect())
        .collect()
}

/// The empty container `segments` go on in.
pub(crate) fn empty(segments: &[Segment]) -> Value {
    if segments.first().is_some_and(in_list) {
        Value::List(Vec::new())
    } else {
        Value::Map(BTreeMap::new())
    }
}

/// Builds `value` into a new element along `segments`, adding the containers they need.
pub(crate) fn insert(node: &mut Value, segments: &[Segment], value: Value) {
    let Some((segment, rest)) = segments.split_first() else {
        *node = value;
        return;
    };
    match (segment, node) {
        (Segment::Key(key), Value::Map(members)) => {
            let member = members.entry(key.clone()).or_insert_with(|| empty(rest));
            insert(member, rest, value);
        }
        (Segment::Select { field, literal }, Value::List(elements)) => {
            let index = elements
                .iter()
                .position(|element| identify(element, field).as_ref() == Some(literal))
                .unwrap_or_else(|| {
                    elements.push(identified(field, literal));
                    elements.len() - 1
                });
            insert(&mut elements[index], rest, value);
        }
        (Segment::Element(_), Value::List(elements)) => elements.push(value),
        _ => {}
    }
}

/// A keyed element holding its identity field alone.
pub(crate) fn identified(field: &str, literal: &Literal) -> Value {
    let literal = match literal {
        Literal::String(text) => Value::String(text.clone()),
        Literal::Integer(integer) => Value::Integer(*integer),
        Literal::Boolean(boolean) => Value::Boolean(*boolean),
    };
    Value::Map(BTreeMap::from([(field.to_owned(), literal)]))
}
