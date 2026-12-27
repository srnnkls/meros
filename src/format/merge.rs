use std::collections::{BTreeMap, BTreeSet};

use super::{Document, Note, Placed, Remark, Step, Write};
use crate::comment::Slot;
use crate::locate::value_at;
use crate::value::Value;

pub(super) fn replace(read: &Document, at: &[Step], value: &Value) -> Option<Vec<Write>> {
    let mut writes = Vec::new();
    merge(read, at, value_at(&read.value, at)?, value, &mut writes);
    Some(writes)
}

fn merge(read: &Document, at: &[Step], held: &Value, value: &Value, writes: &mut Vec<Write>) {
    match (held, value) {
        _ if held == value => {}
        (Value::Map(held), Value::Map(members))
            if (at.is_empty() || !members.is_empty()) && !repeats_a_key(read, at) =>
        {
            merge_members(read, at, held, members, writes);
        }
        (Value::List(held), Value::List(elements))
            if !elements.is_empty() && !repeats_a_key(read, at) =>
        {
            merge_elements(read, at, held, elements, writes);
        }
        _ => put(read, at, value.clone(), writes),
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
    writes: &mut Vec<Write>,
) {
    for (key, member) in members {
        let at = below(at, Step::Key(key.clone()));
        match held.get(key) {
            Some(held) => merge(read, &at, held, member, writes),
            None => writes.push(Write::Insert(Placed {
                at,
                value: member.clone(),
            })),
        }
    }
    for key in held.keys().filter(|key| !members.contains_key(*key)) {
        take(read, below(at, Step::Key(key.clone())), writes);
    }
}

fn merge_elements(
    read: &Document,
    at: &[Step],
    held: &[Value],
    elements: &[Value],
    writes: &mut Vec<Write>,
) {
    let Matches { kept, moved } = Matches::between(held, elements);
    for (element, from) in elements.iter().zip(&kept) {
        if let Some(from) = *from {
            merge(
                read,
                &below(at, Step::Index(from)),
                &held[from],
                element,
                writes,
            );
        }
    }
    let staying: BTreeSet<usize> = kept.iter().copied().flatten().collect();
    for from in (0..held.len()).rev().filter(|from| !staying.contains(from)) {
        let at = below(at, Step::Index(from));
        if moved.contains(&Some(from)) {
            writes.extend(read.remarks(&at).filter_map(|remark| remark.taken(&at)));
            writes.push(Write::Remove(at));
        } else {
            take(read, at, writes);
        }
    }
    for (index, element) in elements.iter().enumerate() {
        if kept[index].is_some() {
            continue;
        }
        let place = below(at, Step::Index(index));
        writes.push(Write::Insert(Placed {
            at: place.clone(),
            value: element.clone(),
        }));
        if let Some(from) = moved[index] {
            let from = below(at, Step::Index(from));
            writes.extend(read.remarks(&from).map(|remark| remark.put(&place)));
        }
    }
}

fn put(read: &Document, at: &[Step], value: Value, writes: &mut Vec<Write>) {
    let inside: Vec<Remark<'_>> = read.remarks(at).filter(Remark::is_inside).collect();
    writes.extend(inside.iter().filter_map(|remark| remark.taken(at)));
    writes.push(Write::Set(Placed {
        at: at.to_vec(),
        value,
    }));
    writes.extend(inside.iter().map(|remark| {
        Write::Carry(Note {
            at: at.to_vec(),
            slot: Slot::Above,
            text: remark.text.to_owned(),
        })
    }));
}

fn take(read: &Document, at: Vec<Step>, writes: &mut Vec<Write>) {
    if read.remarks(&at).any(|remark| remark.is_inside()) {
        put(read, &at, Value::Map(BTreeMap::new()), writes);
    }
    writes.push(Write::Remove(at));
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
