use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::format::{Document, Format, Step};
use crate::locate::{Located, in_list, locate, value_at, within};
use crate::path::Segment;
use crate::record::{Entry, Record};
use crate::unit::{Policy, UnitKey};
use crate::value::{Value, canonical_hash};

/// A record read against the document it describes.
pub(crate) struct Ledger<'a> {
    /// The recorded values the document holds as the tool wrote them.
    standing: BTreeMap<&'a UnitKey, Standing>,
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
        let mut lost = BTreeMap::new();
        for (key, entry) in &record.entries {
            let entry = declared
                .get(key)
                .map_or(*entry, |policy| entry.under(policy));
            let change = match locate(&document.value, key.segments(), format) {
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
        let created: BTreeMap<_, _> = record
            .containers
            .iter()
            .filter_map(|container| {
                let segments = container.segments();
                let Located::Present(at, value) = locate(&document.value, segments, format) else {
                    return None;
                };
                let whole = !copied(document, &at) && holds_parts(record, segments, value);
                let field = match segments.last() {
                    Some(Segment::Select { field, .. }) => Some(field.as_str()),
                    _ => None,
                };
                whole.then_some((at, field))
            })
            .collect();
        let taken = taken(&standing, &created, &document.value);
        Self {
            standing,
            lost,
            created,
            taken,
        }
    }

    /// The entry recorded for `key`, whatever became of its value.
    pub(crate) fn entry(&self, key: &UnitKey) -> Option<Entry> {
        let standing = self.standing.get(key).map(|standing| standing.entry);
        standing.or_else(|| self.lost.get(key).map(|lost| lost.entry))
    }

    pub(crate) fn stands(&self, key: &UnitKey) -> bool {
        self.standing.contains_key(key)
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

    /// The entries of values that are the project's by now: seeds, and those lost.
    pub(crate) fn released(&self) -> impl Iterator<Item = &'a UnitKey> {
        let seeds = self
            .standing
            .iter()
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
