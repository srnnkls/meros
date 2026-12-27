use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::format::{Document, Format, Step};
use crate::locate::{Located, identified, in_list, insert, locate, value_at, within};
use crate::path::Segment;
use crate::record::{Entry, Record};
use crate::unit::{Policy, Unit, UnitKey};
use crate::value::{Value, canonical_hash};

/// A record read against the document it describes.
pub(crate) struct Ledger<'a> {
    /// The recorded values the document holds as the tool wrote them.
    standing: BTreeMap<&'a UnitKey, Standing>,
    /// The elements the document holds of which the tool wrote the identity field, whatever
    /// else is in them.
    elements: BTreeMap<&'a UnitKey, Standing>,
    /// The recorded values someone else edited or deleted.
    lost: BTreeMap<&'a UnitKey, Lost>,
    /// The containers the tool created, a keyed element with its identity field.
    created: BTreeMap<Vec<Step>, Option<&'a str>>,
    /// Where nothing is left without the `Owned` values that stand.
    taken: BTreeSet<Vec<Step>>,
}

pub(crate) struct Standing {
    pub(crate) at: Vec<Step>,
    pub(crate) entry: Entry,
}

pub(crate) struct Lost {
    pub(crate) entry: Entry,
    pub(crate) loss: Loss,
}

pub(crate) enum Loss {
    /// The key leads nowhere.
    Deleted,
    /// The key leads here, to another value or to one with a member written twice.
    Edited(Vec<Step>),
    /// Several values share the key.
    Copied,
}

impl<'a> Ledger<'a> {
    /// Reads `record`, each entry under the policy `declared` gives its key by now.
    pub(crate) fn read(
        record: &'a Record,
        declared: &BTreeMap<&UnitKey, &Policy>,
        document: &Document,
        format: Format,
    ) -> Self {
        let mut standing = BTreeMap::new();
        let mut elements = BTreeMap::new();
        let mut lost = BTreeMap::new();
        for (key, entry) in &record.entries {
            let entry = declared
                .get(key)
                .map_or(*entry, |policy| entry.under(policy));
            let field = element_field(key, &entry, format);
            let change = match locate(&document.value, key.segments(), format) {
                Located::Present(at, _) if field.is_some() && !copied(document, &at) => {
                    elements.insert(key, Standing { at, entry });
                    continue;
                }
                Located::Present(at, value) if stands(document, &at, value, &entry, format) => {
                    standing.insert(key, Standing { at, entry });
                    continue;
                }
                Located::Present(at, _) if copied(document, &at) => Loss::Copied,
                Located::Present(at, _) => Loss::Edited(at),
                Located::Duplicated => Loss::Copied,
                Located::Missing { .. } => Loss::Deleted,
            };
            lost.insert(
                key,
                Lost {
                    entry,
                    loss: change,
                },
            );
        }
        let mut created: BTreeMap<_, _> = record
            .containers
            .iter()
            .filter_map(|container| {
                let segments = container.segments();
                let Located::Present(at, value) = locate(&document.value, segments, format) else {
                    return None;
                };
                let whole = !copied(document, &at) && holds_parts(record, segments, value);
                whole.then_some((at, segments.last().and_then(Segment::field)))
            })
            .collect();
        created.extend(
            elements
                .iter()
                .filter(|(_, element)| matches!(element.entry, Entry::Owned { .. }))
                .map(|(key, element)| {
                    let field = element_field(key, &element.entry, format);
                    (element.at.clone(), field)
                }),
        );
        let taken = taken(&standing, &created, &document.value);
        Self {
            standing,
            elements,
            lost,
            created,
            taken,
        }
    }

    /// The entry recorded for `key`, whatever became of its value.
    pub(crate) fn entry(&self, key: &UnitKey) -> Option<Entry> {
        let held = self.standing.get(key).or_else(|| self.elements.get(key));
        let held = held.map(|standing| standing.entry);
        held.or_else(|| self.lost.get(key).map(|lost| lost.entry))
    }

    /// Whether the document holds the value recorded for `key` as the tool wrote it.
    pub(crate) fn stands(&self, key: &UnitKey) -> bool {
        let element = self.elements.get(key);
        self.standing.contains_key(key) || element.is_some_and(|element| self.takes(&element.at))
    }

    /// Whether what the tool wrote at `key` is still there, others' fields beside it or not.
    pub(crate) fn holds(&self, key: &UnitKey) -> bool {
        self.standing.contains_key(key) || self.elements.contains_key(key)
    }

    pub(crate) fn lost(&self) -> impl Iterator<Item = (&'a UnitKey, &Lost)> {
        self.lost.iter().map(|(key, lost)| (*key, lost))
    }

    /// The `Owned` values that stand.
    pub(crate) fn owned(&self) -> impl Iterator<Item = (&'a UnitKey, &Standing)> {
        self.standing
            .iter()
            .filter(|(_, standing)| matches!(standing.entry, Entry::Owned { .. }))
            .map(|(key, standing)| (*key, standing))
    }

    /// The elements whose identity field is the tool's.
    pub(crate) fn elements(&self) -> impl Iterator<Item = (&'a UnitKey, &Standing)> {
        self.elements
            .iter()
            .filter(|(_, element)| matches!(element.entry, Entry::Owned { .. }))
            .map(|(key, element)| (*key, element))
    }

    /// The entries of values that are the project's by now: seeds, and those lost.
    pub(crate) fn released(&self) -> impl Iterator<Item = &'a UnitKey> {
        let seeds = self
            .standing
            .iter()
            .chain(&self.elements)
            .filter(|(_, standing)| matches!(standing.entry, Entry::Seeded { .. }))
            .map(|(key, _)| *key);
        seeds.chain(self.lost.keys().copied())
    }

    /// Whether everything at `at` is the tool's and stands as written.
    pub(crate) fn takes(&self, at: &[Step]) -> bool {
        (1..=at.len()).any(|depth| self.taken.contains(&at[..depth]))
    }

    /// Whether the tool created the container at `at`.
    pub(crate) fn made(&self, at: &[Step]) -> bool {
        self.created.contains_key(at) || self.takes(at)
    }

    /// Whether the tool wrote the identity field of the element at `at`, which `key` leads to: it
    /// recorded the element or a value around it, or created it around other entries.
    pub(crate) fn identified(&self, key: &UnitKey, at: &[Step]) -> bool {
        let standing = self.standing.keys().chain(self.elements.keys());
        let mut entries = standing.chain(self.lost.keys());
        self.owned()
            .any(|(_, standing)| at.starts_with(&standing.at))
            || self.created(at) && entries.any(|entry| entry.segments().starts_with(key.segments()))
    }

    /// Whether the record names the container at `at` as created.
    pub(crate) fn created(&self, at: &[Step]) -> bool {
        self.created.contains_key(at)
    }

    /// The identity field of the element the tool created at `at`.
    pub(crate) fn identity(&self, at: &[Step]) -> Option<&'a str> {
        self.created.get(at).copied().flatten()
    }

    /// The outermost positions at which everything is the tool's.
    pub(crate) fn outermost(&self) -> impl Iterator<Item = &Vec<Step>> {
        self.taken
            .iter()
            .filter(|at| !self.takes(&at[..at.len().saturating_sub(1)]))
    }
}

/// `record` with each element recorded whole, as it is declared now, recorded by the parts it is
/// split into: the tool wrote each.
pub(crate) fn by_parts(record: &Record, units: &[Unit], format: Format) -> Record {
    let mut split = record.clone();
    for element in units.iter().filter(|unit| unit.identity) {
        let Some(entry) = record.entries.get(&element.key) else {
            continue;
        };
        let at = element.key.segments();
        let parts = units.iter().filter_map(|unit| {
            let inside = unit.key.segments().strip_prefix(at)?;
            Some((&unit.key, inside, &unit.declared.as_ref()?.value))
        });
        let mut whole = Value::Map(BTreeMap::new());
        let mut entries = Vec::new();
        for (key, inside, value) in parts {
            insert(&mut whole, inside, value.clone());
            entries.extend(Entry::owned(value, format).map(|entry| (key, entry)));
        }
        if canonical_hash(&whole, format).ok().as_ref() != Some(entry.hash()) {
            continue;
        }
        split.entries.remove(&element.key);
        for (key, entry) in entries {
            split.entries.entry(key.clone()).or_insert(entry);
        }
    }
    split
}

/// The identity field of the element `key` leads to, where `entry` records it alone.
fn element_field<'k>(key: &'k UnitKey, entry: &Entry, format: Format) -> Option<&'k str> {
    let Some(Segment::Select { field, literal }) = key.segments().last() else {
        return None;
    };
    let alone = canonical_hash(&identified(field, literal), format).ok();
    (alone.as_ref() == Some(entry.hash())).then_some(field.as_str())
}

fn stands(document: &Document, at: &[Step], value: &Value, entry: &Entry, format: Format) -> bool {
    let inside = document.duplicated.range(at.to_vec()..).next();
    canonical_hash(value, format).ok().as_ref() == Some(entry.hash())
        && !copied(document, at)
        && !inside.is_some_and(|copy| copy.starts_with(at))
}

/// Whether a key on the way to `at` is written twice.
pub(crate) fn copied(document: &Document, at: &[Step]) -> bool {
    (1..=at.len()).any(|depth| document.duplicated.contains(&at[..depth]))
}

/// Whether `value` is a container of the kind the record's entries inside `container` need.
fn holds_parts(record: &Record, container: &[Segment], value: &Value) -> bool {
    let mut parts = record
        .entries
        .keys()
        .map(UnitKey::segments)
        .filter(|entry| entry.starts_with(container))
        .filter_map(|entry| entry.get(container.len()));
    match value {
        Value::Map(_) => !parts.any(in_list),
        Value::List(_) => parts.all(in_list),
        _ => false,
    }
}

/// The positions of the `Owned` values that stand, and of each created container in which
/// everything else is taken.
fn taken(
    standing: &BTreeMap<&UnitKey, Standing>,
    created: &BTreeMap<Vec<Step>, Option<&str>>,
    document: &Value,
) -> BTreeSet<Vec<Step>> {
    let mut taken: BTreeSet<Vec<Step>> = standing
        .values()
        .filter(|standing| matches!(standing.entry, Entry::Owned { .. }))
        .map(|standing| standing.at.clone())
        .collect();
    let mut containers: Vec<_> = created.iter().collect();
    containers.sort_by_key(|(at, _)| Reverse(at.len()));
    for (at, field) in containers {
        let emptied = value_at(document, at).is_some_and(|value| {
            within(at, value)
                .iter()
                .all(|part| taken.contains(part) || names(part, *field))
        });
        if emptied {
            taken.insert(at.clone());
        }
    }
    taken
}

/// Whether `part` is the identity field `field` of the element around it.
pub(crate) fn names(part: &[Step], field: Option<&str>) -> bool {
    match (part.last(), field) {
        (Some(Step::Key(key)), Some(field)) => key == field,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{Ledger, Loss};
    use crate::format::{self, Format, Step};
    use crate::record::{Entry, Record};
    use crate::unit::UnitKey;
    use crate::value::Value;

    fn key(text: &str) -> UnitKey {
        UnitKey::try_from(text.to_owned()).unwrap()
    }

    fn value(json: &str) -> Value {
        format::parse(Format::Json, json.as_bytes()).unwrap().value
    }

    fn record(owned: &[(&str, &str)], containers: &[&str]) -> Record {
        Record {
            entries: owned
                .iter()
                .map(|(unit, json)| (key(unit), Entry::owned(&value(json), Format::Json).unwrap()))
                .collect(),
            containers: containers.iter().map(|text| key(text)).collect(),
            ..Record::default()
        }
    }

    fn position(steps: &[Step]) -> String {
        steps
            .iter()
            .map(|step| match step {
                Step::Key(key) => key.clone(),
                Step::Index(index) => index.to_string(),
            })
            .collect::<Vec<_>>()
            .join("/")
    }

    /// What `record` says about `document`: where its values stand, and what became of others.
    fn read(record: &Record, document: &str) -> (Vec<String>, Vec<String>) {
        let document = format::parse(Format::Json, document.as_bytes()).unwrap();
        let ledger = Ledger::read(record, &BTreeMap::new(), &document, Format::Json);
        let lost = ledger
            .lost()
            .map(|(unit, lost)| {
                let loss = match &lost.loss {
                    Loss::Deleted => "deleted".to_owned(),
                    Loss::Edited(at) => format!("edited at {}", position(at)),
                    Loss::Copied => "copied".to_owned(),
                };
                format!("{}: {loss}", unit.as_str())
            })
            .collect();
        (ledger.taken.iter().map(|at| position(at)).collect(), lost)
    }

    #[test]
    fn a_recorded_value_stands_or_was_edited_deleted_or_copied() {
        let whole = record(&[("x", r#"{"k":1}"#)], &[]);
        for (document, taken, lost) in [
            (r#"{"x": {"k": 1}}"#, vec!["x"], vec![]),
            (r#"{"x": {"k": 2}}"#, vec![], vec!["x: edited at x"]),
            (r#"{"x": {"k": 1, "k": 1}}"#, vec![], vec!["x: edited at x"]),
            (
                r#"{"x": {"k": 1}, "x": {"k": 1}}"#,
                vec![],
                vec!["x: copied"],
            ),
            (r#"{"y": {"k": 1}}"#, vec![], vec!["x: deleted"]),
        ] {
            let taken: Vec<String> = taken.into_iter().map(str::to_owned).collect();
            let lost: Vec<String> = lost.into_iter().map(str::to_owned).collect();
            assert_eq!(read(&whole, document), (taken, lost), "{document}");
        }
        let element = record(&[(r#"x[="a"]"#, r#""a""#)], &[]);
        let copies = read(&element, r#"{"x": ["a", "a"]}"#);
        assert_eq!(copies.1, [r#"x[="a"]: copied"#]);
    }

    #[test]
    fn a_created_container_is_taken_once_nothing_else_is_in_it() {
        let parts = |containers: &[&str]| record(&[("p.x.a", "1"), ("p.x.b", "2")], containers);
        for (containers, document, taken) in [
            (
                &["p", "p.x"][..],
                r#"{"p": {"x": {"a": 1, "b": 2}}}"#,
                vec!["p", "p/x", "p/x/a", "p/x/b"],
            ),
            (
                &["p.x"],
                r#"{"p": {"x": {"a": 1, "b": 2}}}"#,
                vec!["p/x", "p/x/a", "p/x/b"],
            ),
            (
                &["p", "p.x"],
                r#"{"p": {"x": {"a": 1, "z": 2}}}"#,
                vec!["p/x/a"],
            ),
            (&["p.x"], r#"{"p": {"x": {}}}"#, vec!["p/x"]),
            (&["p.x"], r#"{"p": {"x": []}}"#, vec![]),
        ] {
            assert_eq!(read(&parts(containers), document).0, taken, "{document}");
        }
    }

    #[test]
    fn a_created_element_is_taken_with_its_identity_field() {
        let element = record(&[(r#"x[id="a"].n"#, "1")], &["x", r#"x[id="a"]"#]);
        for (document, taken) in [
            (r#"{"x": [{"id": "a", "n": 1}]}"#, vec!["x", "x/0", "x/0/n"]),
            (r#"{"x": [{"id": "a", "n": 1, "z": 2}]}"#, vec!["x/0/n"]),
            (
                r#"{"x": [{"id": "b"}, {"id": "a", "n": 1}]}"#,
                vec!["x/1", "x/1/n"],
            ),
        ] {
            assert_eq!(read(&element, document).0, taken, "{document}");
        }
        let theirs = record(&[(r#"x[id="a"].n"#, "1")], &["x"]);
        let taken = read(&theirs, r#"{"x": [{"id": "a", "n": 1}]}"#).0;
        assert_eq!(taken, ["x/0/n"]);
    }
}
