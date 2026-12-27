use std::collections::{BTreeMap, BTreeSet};

use super::{Document, Edit, Remark, Step};
use crate::comment::Slot;
use crate::locate::value_at;
use crate::value::Value;

/// Each edit's `at` is a position in the document as the edits before it leave it.
pub(super) fn replace(read: &Document, at: &[Step], value: &Value) -> Option<Vec<Edit>> {
    let mut edits = Vec::new();
    merge(read, at, value_at(&read.value, at)?, value, &mut edits);
    Some(edits)
}

fn merge(read: &Document, at: &[Step], held: &Value, value: &Value, edits: &mut Vec<Edit>) {
    match (held, value) {
        _ if held == value => {}
        (Value::Map(held), Value::Map(members))
            if (at.is_empty() || !members.is_empty()) && !repeats_a_key(read, at) =>
        {
            merge_members(read, at, held, members, edits);
        }
        (Value::List(held), Value::List(elements))
            if !elements.is_empty() && !repeats_a_key(read, at) =>
        {
            merge_elements(read, at, held, elements, edits);
        }
        _ => put(read, at, value.clone(), edits),
    }
}

fn repeats_a_key(read: &Document, at: &[Step]) -> bool {
    let next = read.duplicated.range(at.to_vec()..).next();
    next.is_some_and(|key| key.starts_with(at))
}

fn merge_members(
    read: &Document,
    at: &[Step],
    held: &BTreeMap<String, Value>,
    members: &BTreeMap<String, Value>,
    edits: &mut Vec<Edit>,
) {
    for (key, member) in members {
        let at = below(at, Step::Key(key.clone()));
        match held.get(key) {
            Some(held) => merge(read, &at, held, member, edits),
            None => edits.push(Edit::Create {
                at,
                value: member.clone(),
            }),
        }
    }
    for key in held.keys().filter(|key| !members.contains_key(*key)) {
        take(read, below(at, Step::Key(key.clone())), edits);
    }
}

fn merge_elements(
    read: &Document,
    at: &[Step],
    held: &[Value],
    elements: &[Value],
    edits: &mut Vec<Edit>,
) {
    let Matches { kept, moved } = Matches::between(held, elements);
    for (element, from) in elements.iter().zip(&kept) {
        if let Some(from) = *from {
            merge(
                read,
                &below(at, Step::Index(from)),
                &held[from],
                element,
                edits,
            );
        }
    }
    let staying: BTreeSet<usize> = kept.iter().copied().flatten().collect();
    for from in (0..held.len()).rev().filter(|from| !staying.contains(from)) {
        let at = below(at, Step::Index(from));
        if moved.contains(&Some(from)) {
            edits.extend(read.remarks(&at).filter_map(|remark| remark.taken(&at)));
            edits.push(Edit::Remove { at });
        } else {
            take(read, at, edits);
        }
    }
    for (index, element) in elements.iter().enumerate() {
        if kept[index].is_some() {
            continue;
        }
        let place = below(at, Step::Index(index));
        edits.push(Edit::Create {
            at: place.clone(),
            value: element.clone(),
        });
        if let Some(from) = moved[index] {
            let from = below(at, Step::Index(from));
            edits.extend(read.remarks(&from).map(|remark| remark.put(&place)));
        }
    }
}

fn put(read: &Document, at: &[Step], value: Value, edits: &mut Vec<Edit>) {
    let inside: Vec<Remark<'_>> = read.remarks(at).filter(Remark::is_inside).collect();
    edits.extend(inside.iter().filter_map(|remark| remark.taken(at)));
    edits.push(Edit::Replace {
        at: at.to_vec(),
        value,
    });
    edits.extend(inside.iter().map(|remark| Edit::Carry {
        at: at.to_vec(),
        slot: Slot::Above,
        text: remark.text.to_owned(),
    }));
}

fn take(read: &Document, at: Vec<Step>, edits: &mut Vec<Edit>) {
    if read.remarks(&at).any(|remark| remark.is_inside()) {
        put(read, &at, Value::Map(BTreeMap::new()), edits);
    }
    edits.push(Edit::Remove { at });
}

fn below(at: &[Step], step: Step) -> Vec<Step> {
    [at, &[step]].concat()
}

struct Matches {
    kept: Vec<Option<usize>>,
    moved: Vec<Option<usize>>,
}

impl Matches {
    fn between(held: &[Value], elements: &[Value]) -> Self {
        let mut free = vec![true; held.len()];
        let equal: Vec<Option<usize>> = elements
            .iter()
            .map(|element| {
                let from = (0..held.len()).find(|from| free[*from] && held[*from] == *element)?;
                free[from] = false;
                Some(from)
            })
            .collect();
        let in_order = longest_rising(&equal);
        let mut kept = vec![None; elements.len()];
        let mut moved = vec![None; elements.len()];
        for (index, from) in equal.into_iter().enumerate() {
            if in_order.contains(&index) {
                kept[index] = from;
            } else {
                moved[index] = from;
            }
        }
        let mut next = 0;
        let ends: Vec<usize> = kept.iter().copied().flatten().chain([held.len()]).collect();
        let mut ends = ends.into_iter().peekable();
        for index in 0..elements.len() {
            if let Some(from) = kept[index] {
                next = from + 1;
                ends.next();
            } else if moved[index].is_none()
                && let Some(end) = ends.peek()
                && let Some(from) = (next..*end).find(|from| free[*from])
            {
                kept[index] = Some(from);
                next = from + 1;
            }
        }
        Self { kept, moved }
    }
}

fn longest_rising(numbers: &[Option<usize>]) -> BTreeSet<usize> {
    let mut ends: Vec<usize> = Vec::new();
    let mut before = vec![None; numbers.len()];
    for (index, number) in numbers.iter().enumerate() {
        if number.is_none() {
            continue;
        }
        let length = ends.partition_point(|end| numbers[*end] < *number);
        before[index] = length.checked_sub(1).map(|last| ends[last]);
        match ends.get_mut(length) {
            Some(end) => *end = index,
            None => ends.push(index),
        }
    }
    std::iter::successors(ends.last().copied(), |index| before[*index]).collect()
}
