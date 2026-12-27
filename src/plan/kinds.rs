//! What the tool wrote changes its identity between two plans.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Value as Json, json};

use super::{Cause, Force, Outcome, ValueCause, Verification, plan};
use crate::unit::{Current, Declaration, Declared, Policy, UnitKey, units};
use crate::{
    Comment, Format, Identity, Path, Record, Schema, Slot, Snapshot, Target, Value, Within, adopt,
    read_bytes,
};

const FILE: &str = "file";

const FORMATS: [Format; 3] = [Format::Toml, Format::Json, Format::Yaml];

/// The ways to declare `p.x`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Scalar,
    List,
    Tables,
    Map,
    Set,
    Keyed,
    Refined,
    Named,
    Members,
    Nested,
}

const KINDS: [Kind; 10] = [
    Kind::Scalar,
    Kind::List,
    Kind::Tables,
    Kind::Map,
    Kind::Set,
    Kind::Keyed,
    Kind::Refined,
    Kind::Named,
    Kind::Members,
    Kind::Nested,
];

/// Which of two versions of a package declares `p.x`; the later one keeps `a`, drops `b` and
/// adds `c`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Version {
    Earlier,
    Later,
}

impl Kind {
    fn schema(self) -> Schema {
        let id = || Identity::Keyed("id".to_owned());
        match self {
            Self::Scalar | Self::List | Self::Tables | Self::Map => schema(&[]),
            Self::Set => schema(&[("p.x", Identity::Set)]),
            Self::Keyed => schema(&[("p.x", id())]),
            Self::Refined | Self::Named => schema(&[("p.x", id()), ("p.x[].args", Identity::Set)]),
            Self::Members => schema(&[("p.x", Identity::Members)]),
            Self::Nested => schema(&[("p.x", Identity::Members), ("p.x.a", Identity::Members)]),
        }
    }

    fn value(self, version: Version) -> Json {
        match (self, version) {
            (Self::Scalar, Version::Earlier) => json!(false),
            (Self::Scalar, Version::Later) => json!(true),
            (Self::List | Self::Set, Version::Earlier) => json!(["a", "b"]),
            (Self::List | Self::Set, Version::Later) => json!(["a", "c"]),
            (Self::Tables | Self::Keyed | Self::Refined, Version::Earlier) => json!([
                { "id": "a", "n": 1, "args": ["u", "v"] },
                { "id": "b", "n": 2, "args": ["u"] },
            ]),
            (Self::Tables | Self::Keyed | Self::Refined, Version::Later) => json!([
                { "id": "a", "n": 1, "args": ["u", "w"] },
                { "id": "c", "n": 3, "args": ["u"] },
            ]),
            (Self::Named, Version::Earlier) => json!([{ "id": "a" }, { "id": "b" }]),
            (Self::Named, Version::Later) => json!([{ "id": "a" }, { "id": "c" }]),
            (Self::Map | Self::Members | Self::Nested, Version::Earlier) => {
                json!({ "a": { "k": 1, "l": 2 }, "b": 2 })
            }
            (Self::Map | Self::Members | Self::Nested, Version::Later) => {
                json!({ "a": { "k": 1, "m": 3 }, "c": 3 })
            }
        }
    }

    fn declared(self, version: Version) -> (Schema, Declaration) {
        let value = self.value(version);
        (self.schema(), enforce(&[("p.x", value)]))
    }
}

fn path(text: &str) -> Path {
    Path::parse(text).unwrap()
}

fn key(text: &str) -> UnitKey {
    UnitKey::try_from(text.to_owned()).unwrap()
}

fn value(json: &Json) -> Value {
    match json {
        Json::Null => Value::Null,
        Json::Bool(boolean) => Value::Boolean(*boolean),
        Json::Number(number) => Value::Integer(number.as_i64().unwrap()),
        Json::String(text) => Value::String(text.clone()),
        Json::Array(elements) => Value::List(elements.iter().map(value).collect()),
        Json::Object(members) => Value::Map(
            members
                .iter()
                .map(|(name, member)| (name.clone(), value(member)))
                .collect(),
        ),
    }
}

fn schema(entries: &[(&str, Identity)]) -> Schema {
    entries
        .iter()
        .map(|(at, identity)| (path(at), identity.clone()))
        .collect()
}

fn declare(entries: &[(&str, Json)], policy: &Policy) -> Declaration {
    entries
        .iter()
        .map(|(at, json)| (path(at), value(json), policy.clone()))
        .collect()
}

fn enforce(entries: &[(&str, Json)]) -> Declaration {
    declare(entries, &Policy::Enforce)
}

fn seed(entries: &[(&str, Json)]) -> Declaration {
    declare(entries, &Policy::CreateOnly)
}

fn keyed(field: &str) -> Identity {
    Identity::Keyed(field.to_owned())
}

/// A file's text and the record of what the tool last wrote in it.
struct Project {
    format: Format,
    bytes: Option<Vec<u8>>,
    record: Record,
}

type Outcomes = BTreeMap<String, Outcome>;

impl Project {
    fn new(format: Format, text: Option<&str>) -> Self {
        Self {
            format,
            bytes: text.map(|text| text.as_bytes().to_vec()),
            record: Record::default(),
        }
    }

    fn read(&self, (schema, declaration): (Schema, Declaration)) -> Snapshot {
        let target = Target {
            file: PathBuf::from(FILE),
            format: self.format,
            schema,
            declaration,
            record: self.record.clone(),
        };
        read_bytes(vec![(target, self.bytes.clone())]).unwrap()
    }

    /// Takes a declaration's document and record over unless it conflicts.
    fn try_apply(&mut self, declared: (Schema, Declaration), force: &Force) -> (bool, Outcomes) {
        let mut plan = plan(&self.read(declared), force).unwrap();
        let applied = plan.conflicts().count() == 0;
        let target = plan.targets.remove(0);
        assert_eq!(target.verification, Verification::Verified);
        if applied {
            self.record = target.record;
            self.bytes = target.write.or_else(|| self.bytes.take());
        }
        let outcomes = target
            .outcomes
            .into_iter()
            .map(|(unit, outcome)| (unit.as_str().to_owned(), outcome))
            .collect();
        (applied, outcomes)
    }

    fn apply(&mut self, declared: (Schema, Declaration)) -> Outcomes {
        let (applied, outcomes) = self.try_apply(declared, &Force::Off);
        assert!(applied, "{outcomes:?}");
        outcomes
    }

    /// The conflicts that stop a declaration, by unit.
    fn conflicts(&mut self, declared: (Schema, Declaration)) -> BTreeMap<String, Cause> {
        let (applied, outcomes) = self.try_apply(declared, &Force::Off);
        assert!(!applied, "{outcomes:?}");
        outcomes
            .into_iter()
            .filter_map(|(unit, outcome)| match outcome {
                Outcome::Conflict(conflict) => {
                    assert_eq!(conflict.unit.as_str(), unit);
                    Some((unit, conflict.cause))
                }
                _ => None,
            })
            .collect()
    }

    fn text(&self) -> &str {
        std::str::from_utf8(self.bytes.as_deref().unwrap()).unwrap()
    }

    fn write(&mut self, text: &str) {
        self.bytes = Some(text.as_bytes().to_vec());
    }

    fn replace(&mut self, from: &str, to: &str) {
        let text = self.text().replacen(from, to, 1);
        assert_ne!(text, self.text());
        self.write(&text);
    }

    /// The value at `at`, its lists sorted: no identity gives their order a meaning.
    fn held(&self, at: &str) -> Option<Value> {
        let bytes = self.bytes.as_deref()?;
        let held = units(self.format, bytes, &schema(&[(at, Identity::Atomic)])).unwrap();
        held.into_iter().find_map(|unit| match unit.current {
            Current::Present(value) => Some(sorted(value)),
            _ => None,
        })
    }

    /// Another program writes `value` at `at`.
    fn rewrite_at(&mut self, at: &str, value: Json) {
        let mut other = Self {
            format: self.format,
            bytes: self.bytes.take(),
            record: Record::default(),
        };
        let declared = (Schema::default(), enforce(&[(at, value)]));
        assert!(other.try_apply(declared, &Force::On).0);
        self.bytes = other.bytes;
    }

    fn entries(&self) -> Vec<&str> {
        self.record.entries.keys().map(UnitKey::as_str).collect()
    }
}

fn sorted(value: Value) -> Value {
    match value {
        Value::List(elements) => {
            let mut elements: Vec<Value> = elements.into_iter().map(sorted).collect();
            elements.sort_by_key(|element| format!("{element:?}"));
            Value::List(elements)
        }
        Value::Map(members) => Value::Map(
            members
                .into_iter()
                .map(|(name, member)| (name, sorted(member)))
                .collect(),
        ),
        scalar => scalar,
    }
}

/// A file whose table `p` holds the project's own `keep`.
fn ground(format: Format) -> &'static str {
    match format {
        Format::Toml => "[p]\nkeep = 1\n",
        Format::Json => "{\n  \"p\": {\n    \"keep\": 1\n  }\n}\n",
        Format::Yaml => "p:\n  keep: 1\n",
    }
}

fn outcomes<const N: usize>(entries: [(&str, Outcome); N]) -> Outcomes {
    entries
        .into_iter()
        .map(|(unit, outcome)| (unit.to_owned(), outcome))
        .collect()
}

fn causes<const N: usize>(entries: [(&str, Cause); N]) -> BTreeMap<String, Cause> {
    entries
        .into_iter()
        .map(|(unit, cause)| (unit.to_owned(), cause))
        .collect()
}

const EDITED: Cause = Cause::Value(ValueCause::ForeignEdit);
const DELETED: Cause = Cause::Value(ValueCause::ForeignDeletion);
const COMMENTED: Cause = Cause::Value(ValueCause::InnerComment);

/// Every change of identity in every format, in a file with a table around the value and in none.
fn changes() -> impl Iterator<Item = (Format, Option<&'static str>, Kind, Kind)> {
    FORMATS.into_iter().flat_map(|format| {
        [Some(ground(format)), None]
            .into_iter()
            .flat_map(move |text| {
                KINDS
                    .into_iter()
                    .flat_map(move |from| KINDS.into_iter().map(move |to| (format, text, from, to)))
            })
    })
}

#[test]
fn a_value_of_any_kind_becomes_any_other_as_if_it_had_been_that_from_the_start() {
    let mut failed = Vec::new();
    for (format, text, from, to) in changes() {
        let mut project = Project::new(format, text);
        project.apply(from.declared(Version::Earlier));
        let (applied, outcomes) = project.try_apply(to.declared(Version::Later), &Force::Off);

        let mut fresh = Project::new(format, text);
        fresh.apply(to.declared(Version::Later));
        if !applied || project.held("p") != fresh.held("p") || project.record != fresh.record {
            failed.push((format, text.is_some(), from, to, outcomes));
        }
    }
    assert!(failed.is_empty(), "{}: {failed:#?}", failed.len());
}

#[test]
fn a_value_changed_there_and_back_is_as_it_was_and_then_stays() {
    let mut failed = Vec::new();
    for (format, text, from, to) in changes() {
        let mut project = Project::new(format, text);
        project.apply(from.declared(Version::Earlier));
        let (held, record) = (project.held("p"), project.record.clone());
        let there = project.try_apply(to.declared(Version::Later), &Force::Off);
        let back = project.try_apply(from.declared(Version::Earlier), &Force::Off);
        let returned = project.held("p") == held && project.record == record;
        let bytes = project.bytes.clone();
        let again = project.try_apply(from.declared(Version::Earlier), &Force::Off);
        let stays = project.bytes == bytes
            && again
                .1
                .values()
                .all(|outcome| *outcome == Outcome::Unchanged);
        if !(there.0 && back.0 && returned && stays) {
            failed.push((format, text.is_some(), from, to));
        }
    }
    assert!(failed.is_empty(), "{}: {failed:#?}", failed.len());
}

#[test]
fn a_retired_value_goes_whatever_the_schema_says_by_then() {
    for (format, text, from, to) in changes() {
        let mut project = Project::new(format, text);
        let before = project.held("p");
        project.apply(from.declared(Version::Earlier));
        let outcomes = project.apply((to.schema(), Declaration::default()));
        assert!(
            outcomes
                .values()
                .all(|outcome| *outcome == Outcome::Removed),
            "{from:?} {to:?} {outcomes:?}"
        );
        assert_eq!(project.held("p"), before, "{format:?} {from:?} {to:?}");
        assert_eq!(project.record, Record::default());
    }
}

/// What someone else does to `p.x` after the tool wrote it.
#[derive(Debug, Clone, Copy)]
enum Change {
    Edits(&'static str),
    Adds,
    Deletes(&'static str),
}

/// The value at `name` in a map, a list of maps or a list of strings.
fn part<'a>(value: &'a Json, name: &str) -> Option<&'a Json> {
    match value {
        Json::Object(members) => members.get(name),
        Json::Array(elements) => elements
            .iter()
            .find(|element| *element == name || element["id"] == name),
        _ => None,
    }
}

/// `value` with its part `name` as `change` leaves it.
fn changed(value: &Json, change: Change) -> Json {
    let mut value = value.clone();
    match (change, &mut value) {
        (Change::Edits(name), Json::Object(members)) => {
            members.insert(name.to_owned(), json!(9));
        }
        (Change::Edits(name), Json::Array(elements)) => {
            for element in elements {
                if element == name {
                    *element = json!("z");
                } else if element["id"] == name {
                    element["n"] = json!(9);
                }
            }
        }
        (Change::Adds, Json::Object(members)) => {
            members.insert("f".to_owned(), json!(7));
        }
        (Change::Adds, Json::Array(elements)) => {
            let own = if elements[0].is_object() {
                json!({ "id": "f", "n": 7 })
            } else {
                json!("f")
            };
            elements.push(own);
        }
        (Change::Deletes(name), Json::Object(members)) => {
            members.remove(name);
        }
        (Change::Deletes(name), Json::Array(elements)) => {
            elements.retain(|element| element != name && element["id"] != name);
        }
        _ => {}
    }
    value
}

fn json(value: &Value) -> Json {
    match value {
        Value::Boolean(boolean) => json!(boolean),
        Value::Integer(integer) => json!(integer),
        Value::String(text) => json!(text),
        Value::List(elements) => elements.iter().map(json).collect(),
        Value::Map(members) => members
            .iter()
            .map(|(name, member)| (name.clone(), json(member)))
            .collect(),
        other => panic!("{other:?}"),
    }
}

/// Whether two values are both lists, both maps or both scalars of one type.
fn alike(one: &Json, other: &Json) -> bool {
    std::mem::discriminant(one) == std::mem::discriminant(other)
}

/// Whether `held` has a part of the same kind as `written` at `name`.
fn brings_back(name: &str, written: &Json, held: &Json) -> bool {
    match (part(written, name), part(held, name)) {
        (Some(deleted), Some(back)) => alike(written, held) && alike(deleted, back),
        _ => false,
    }
}

/// Whether what `change` did to `written` is still so in `held`.
fn survives(change: Change, written: &Json, held: &Json) -> bool {
    let nine = |value: &Json| *value == 9;
    match (change, held) {
        (Change::Edits(name), Json::Array(elements)) => {
            let edited = |element: &Json| element["id"] == name && nine(&element["n"]);
            elements.iter().any(edited)
                || part(held, "z").is_some() && !brings_back(name, written, held)
        }
        (Change::Edits(name), _) => part(held, name).is_some_and(nine),
        (Change::Adds, _) => part(held, "f").is_some(),
        (Change::Deletes(name), _) => !brings_back(name, written, held),
    }
}

#[test]
fn what_someone_else_changed_survives_or_conflicts() {
    let mut lost = Vec::new();
    for (format, text, from, to) in changes().filter(|(_, _, from, _)| *from != Kind::Scalar) {
        for change in [
            Change::Edits("a"),
            Change::Edits("b"),
            Change::Adds,
            Change::Deletes("a"),
            Change::Deletes("b"),
        ] {
            let mut project = Project::new(format, text);
            project.apply(from.declared(Version::Earlier));
            let written = from.value(Version::Earlier);
            project.rewrite_at("p.x", changed(&written, change));
            let (applied, outcomes) = project.try_apply(to.declared(Version::Later), &Force::Off);
            let held = project.held("p.x").map_or(Json::Null, |held| json(&held));
            if applied && !survives(change, &written, &held) {
                lost.push((format, text.is_some(), from, to, change, outcomes, held));
            }
        }
    }
    assert!(lost.is_empty(), "{}: {lost:#?}", lost.len());
}

#[test]
fn a_list_whose_items_get_a_key_holds_the_keyed_items_only() {
    let mut project = Project::new(Format::Json, Some("{\n  \"keep\": 1\n}\n"));
    project.apply((schema(&[]), enforce(&[("repos", json!(["ruff", "ty"]))])));
    let declared = (
        schema(&[("repos", keyed("id"))]),
        enforce(&[("repos", json!([{ "id": "ruff", "rev": 1 }]))]),
    );
    assert_eq!(
        project.apply(declared),
        outcomes([
            ("repos", Outcome::Removed),
            (r#"repos[id="ruff"]"#, Outcome::Created),
        ])
    );
    assert_eq!(
        project.held("repos"),
        Some(value(&json!([{ "id": "ruff", "rev": 1 }])))
    );
    assert_eq!(project.entries(), [r#"repos[id="ruff"]"#]);
}

#[test]
fn toml_tables_become_a_list_of_strings_in_place() {
    let mut project = Project::new(Format::Toml, Some("title = \"t\"\n\n[other]\ny = 1\n"));
    project.apply((
        schema(&[("repos", keyed("id"))]),
        enforce(&[("repos", json!([{ "id": "ruff" }, { "id": "ty" }]))]),
    ));
    assert!(project.text().contains("[[repos]]"));
    project.replace("[[repos]]", "# which tools run\n[[repos]]");
    let declared = (
        schema(&[("repos", Identity::Set)]),
        enforce(&[("repos", json!(["ruff"]))]),
    );
    assert_eq!(
        project.apply(declared),
        outcomes([
            (r#"repos[="ruff"]"#, Outcome::Created),
            (r#"repos[id="ruff"]"#, Outcome::Removed),
            (r#"repos[id="ty"]"#, Outcome::Removed),
        ])
    );
    assert_eq!(
        project.text(),
        "title = \"t\"\n\n# which tools run\nrepos = [\"ruff\"]\n\n[other]\ny = 1\n"
    );
}

#[test]
fn a_list_becomes_a_table_and_a_table_a_list() {
    let mut project = Project::new(Format::Yaml, Some("keep: 1\n"));
    let list = || {
        (
            schema(&[("lint", Identity::Set)]),
            enforce(&[("lint", json!(["E", "F"]))]),
        )
    };
    let table = || {
        (
            schema(&[("lint", Identity::Members)]),
            enforce(&[("lint", json!({ "select": "E", "fix": true }))]),
        )
    };
    project.apply(list());
    let removed = [
        (r#"lint[="E"]"#, Outcome::Removed),
        (r#"lint[="F"]"#, Outcome::Removed),
    ];
    let created = [
        ("lint.fix", Outcome::Created),
        ("lint.select", Outcome::Created),
    ];
    assert_eq!(
        project.apply(table()),
        outcomes(removed)
            .into_iter()
            .chain(outcomes(created))
            .collect()
    );
    assert_eq!(project.text(), "keep: 1\nlint:\n  fix: true\n  select: E\n");
    project.apply(list());
    assert_eq!(project.text(), "keep: 1\nlint:\n  - E\n  - F\n");
}

#[test]
fn a_whole_value_declared_in_parts_reports_each_part_it_loses_by_its_own_key() {
    let mut project = Project::new(Format::Json, Some("{}\n"));
    let whole = json!({ "a": 1, "b": 2, "c": [1, 2] });
    project.apply((schema(&[]), enforce(&[("x", whole)])));
    let declared = (
        schema(&[("x", Identity::Members)]),
        enforce(&[("x", json!({ "a": 1, "c": [3] }))]),
    );
    assert_eq!(
        project.apply(declared),
        outcomes([
            ("x.a", Outcome::Unchanged),
            ("x.b", Outcome::Removed),
            ("x.c", Outcome::Replaced),
        ])
    );
    assert_eq!(project.held("x"), Some(value(&json!({ "a": 1, "c": [3] }))));
    assert_eq!(project.entries(), ["x.a", "x.c"]);
}

#[test]
fn the_projects_items_stay_in_a_list_whose_kind_changes() {
    let mut project = Project::new(Format::Json, Some("{}\n"));
    project.apply((
        schema(&[("x", Identity::Set)]),
        enforce(&[("x", json!(["a", "b"]))]),
    ));
    project.replace("\"b\"", "\"b\", \"mine\"");
    project.apply((
        schema(&[("x", keyed("id"))]),
        enforce(&[("x", json!([{ "id": "a" }]))]),
    ));
    assert_eq!(
        project.held("x"),
        Some(sorted(value(&json!(["mine", { "id": "a" }]))))
    );
}

#[test]
fn the_projects_items_keep_a_list_from_becoming_a_table() {
    let mut project = Project::new(Format::Toml, Some(""));
    project.apply((
        schema(&[("x", Identity::Set)]),
        enforce(&[("x", json!(["a"]))]),
    ));
    project.replace("\"a\"", "\"a\", \"mine\"");
    let table = || {
        (
            schema(&[("x", Identity::Members)]),
            enforce(&[("x", json!({ "k": 1 }))]),
        )
    };
    assert_eq!(
        project.conflicts(table()),
        causes([("x.k", Cause::WrongContainerKind)])
    );
    let (forced, _) = project.try_apply(table(), &Force::On);
    assert!(!forced);
}

#[test]
fn a_deleted_item_conflicts_only_where_it_would_come_back() {
    let begun = || {
        let mut project = Project::new(Format::Json, Some("{}\n"));
        project.apply((
            schema(&[("x", Identity::Set)]),
            enforce(&[("x", json!(["a", "b"]))]),
        ));
        project.rewrite_at("x", json!(["a"]));
        project
    };
    let whole = |items: Json| (schema(&[]), enforce(&[("x", items)]));

    let mut wanted = begun();
    assert_eq!(
        wanted.conflicts(whole(json!(["a", "b"]))),
        causes([(r#"x[="b"]"#, DELETED)])
    );

    let mut dropped = begun();
    assert_eq!(
        dropped.apply(whole(json!(["a", "c"]))),
        outcomes([("x", Outcome::Replaced), (r#"x[="b"]"#, Outcome::Released),])
    );
    assert_eq!(dropped.held("x"), Some(value(&json!(["a", "c"]))));
}

#[test]
fn every_deleted_item_a_list_would_bring_back_conflicts_under_its_own_key() {
    let mut project = Project::new(Format::Json, Some("{}\n"));
    project.apply((
        schema(&[("x", Identity::Set)]),
        enforce(&[("x", json!(["a", "b", "c", "d"]))]),
    ));
    project.rewrite_at("x", json!(["a"]));
    let whole = || (schema(&[]), enforce(&[("x", json!(["b", "a", "b", "c"]))]));
    assert_eq!(
        project.conflicts(whole()),
        causes([(r#"x[="b"]"#, DELETED), (r#"x[="c"]"#, DELETED)])
    );
    let (forced, reported) = project.try_apply(whole(), &Force::On);
    assert!(forced);
    assert_eq!(
        reported,
        outcomes([
            ("x", Outcome::Forced(ValueCause::ForeignDeletion)),
            (r#"x[="b"]"#, Outcome::Released),
            (r#"x[="c"]"#, Outcome::Released),
            (r#"x[="d"]"#, Outcome::Released),
        ])
    );
}

#[test]
fn force_selects_a_lost_value_by_the_key_its_conflict_names() {
    let begun = || {
        let mut project = Project::new(Format::Json, Some("{}\n"));
        project.apply((
            schema(&[("x", Identity::Set)]),
            enforce(&[("x", json!(["a", "b", "c"]))]),
        ));
        project.rewrite_at("x", json!(["a"]));
        project
    };
    let whole = || (schema(&[]), enforce(&[("x", json!(["a", "b", "c"]))]));
    let within = |keys: &[&str]| {
        let prefixes = keys.iter().map(|text| path(text)).collect();
        Force::Within([(PathBuf::from(FILE), prefixes)].into())
    };
    let named = |keys: &'static [&'static str]| {
        Force::Select(std::sync::Arc::new(move |_, unit, _| {
            keys.contains(&unit.as_str())
        }))
    };

    let (applied, reported) = begun().try_apply(whole(), &named(&[r#"x[="b"]"#]));
    assert!(!applied);
    assert_eq!(
        reported,
        outcomes([
            (r#"x[="b"]"#, Outcome::Released),
            (
                r#"x[="c"]"#,
                Outcome::Conflict(super::Conflict {
                    unit: key(r#"x[="c"]"#),
                    cause: DELETED,
                })
            ),
        ])
    );
    assert!(!begun().try_apply(whole(), &named(&["x"])).0);
    let both = named(&[r#"x[="b"]"#, r#"x[="c"]"#]);
    assert!(begun().try_apply(whole(), &both).0);
    assert!(begun().try_apply(whole(), &within(&["x"])).0);
}

#[test]
fn an_identity_field_someone_edited_or_deleted_conflicts_where_it_identifies() {
    let people = json!([{ "id": "a", "name": "x", "n": 1 }]);
    let by = |field: &str| {
        let refined = [("x", keyed(field)), ("x[].tags", Identity::Set)];
        (schema(&refined), enforce(&[("x", people.clone())]))
    };
    for (left, cause) in [
        (json!([{ "id": "z", "name": "x", "n": 1 }]), EDITED),
        (json!([{ "name": "x", "n": 1 }]), DELETED),
    ] {
        let mut project = Project::new(Format::Json, Some("{}\n"));
        project.apply(by("name"));
        project.rewrite_at("x", left);
        assert_eq!(
            project.conflicts(by("id")),
            causes([(r#"x[name="x"].id"#, cause)])
        );
    }
}

#[test]
fn the_tools_items_are_released_to_the_list_of_the_project_that_equals_the_declared_one() {
    let mut project = Project::new(Format::Json, Some("{\n  \"x\": [\"mine\"]\n}\n"));
    project.apply((
        schema(&[("x", Identity::Set)]),
        enforce(&[("x", json!(["a"]))]),
    ));
    let whole = |items: Json| (schema(&[]), enforce(&[("x", items)]));
    assert_eq!(
        project.conflicts(whole(json!(["a"]))),
        causes([("x", EDITED)])
    );
    assert_eq!(
        project.apply(whole(json!(["mine", "a"]))),
        outcomes([("x", Outcome::Unchanged), (r#"x[="a"]"#, Outcome::Released),])
    );
    assert_eq!(project.record, Record::default());
}

#[test]
fn toml_tables_of_the_project_stay_beside_the_strings_the_tools_tables_become() {
    let mut project = Project::new(Format::Toml, Some("[[x]]\nid = \"mine\" # kept\n"));
    project.apply((
        schema(&[("x", keyed("id"))]),
        enforce(&[("x", json!([{ "id": "a" }]))]),
    ));
    project.apply((
        schema(&[("x", Identity::Set)]),
        enforce(&[("x", json!(["a"]))]),
    ));
    assert_eq!(
        project.held("x"),
        Some(sorted(value(&json!([{ "id": "mine" }, "a"]))))
    );
    assert!(project.text().contains("# kept"), "{}", project.text());
}

#[test]
fn an_adopted_whole_value_decides_alone_over_the_parts_recorded_in_it() {
    let mut project = Project::new(Format::Json, Some("{}\n"));
    project.apply((
        schema(&[("x", Identity::Set)]),
        enforce(&[("x", json!(["a", "b"]))]),
    ));
    project.rewrite_at("x", json!(["a", "mine"]));
    let whole = || (schema(&[]), enforce(&[("x", json!(["b", "c"]))]));
    project.conflicts(whole());
    let snapshot = project.read(whole());
    let file = std::path::Path::new(FILE);
    project.record = adopt(&snapshot, file, |_, _| Some(Policy::Enforce)).unwrap();
    assert_eq!(project.entries(), ["x"]);
    assert_eq!(project.apply(whole()), outcomes([("x", Outcome::Replaced)]));
}

#[test]
fn a_whole_value_someone_deleted_conflicts_once_under_its_own_key() {
    let mut project = Project::new(Format::Json, Some("{}\n"));
    project.apply((schema(&[]), enforce(&[("x", json!(["a", "b"]))])));
    project.write("{}\n");
    let set = |items: Json| (schema(&[("x", Identity::Set)]), enforce(&[("x", items)]));
    assert_eq!(
        project.conflicts(set(json!(["a", "b"]))),
        causes([("x", DELETED)])
    );
    let (forced, outcomes_) = project.try_apply(set(json!(["a"])), &Force::On);
    assert!(forced);
    assert_eq!(
        outcomes_,
        outcomes([
            ("x", Outcome::Released),
            (r#"x[="a"]"#, Outcome::Forced(ValueCause::ForeignDeletion)),
        ])
    );
    assert_eq!(project.held("x"), Some(value(&json!(["a"]))));
}

#[test]
fn an_edited_whole_value_conflicts_once_a_part_is_missing_from_it() {
    let begun = || {
        let mut project = Project::new(Format::Json, Some("{}\n"));
        project.apply((schema(&[]), enforce(&[("x", json!(["a", "b"]))])));
        project.rewrite_at("x", json!(["a", "b", "mine"]));
        project
    };
    let set = |items: Json| (schema(&[("x", Identity::Set)]), enforce(&[("x", items)]));

    let mut held = begun();
    assert_eq!(
        held.apply(set(json!(["a", "b"]))),
        outcomes([
            ("x", Outcome::Released),
            (r#"x[="a"]"#, Outcome::Unchanged),
            (r#"x[="b"]"#, Outcome::Unchanged),
        ])
    );
    assert_eq!(held.record, Record::default());

    let mut missing = begun();
    assert_eq!(
        missing.conflicts(set(json!(["a", "c"]))),
        causes([("x", EDITED)])
    );
}

#[test]
fn a_deleted_element_conflicts_under_another_key_field_too() {
    let mut project = Project::new(Format::Yaml, Some("keep: 1\n"));
    let people = json!([{ "id": "a", "name": "x" }, { "id": "b", "name": "y" }]);
    let by = |field, people: Json| (schema(&[("x", keyed(field))]), enforce(&[("x", people)]));
    project.apply(by("id", people.clone()));
    project.rewrite_at("x", json!([{ "id": "b", "name": "y" }]));
    assert_eq!(
        project.conflicts(by("name", people)),
        causes([(r#"x[id="a"]"#, DELETED)])
    );
    assert_eq!(
        project.apply(by("name", json!([{ "id": "b", "name": "y" }]))),
        outcomes([
            (r#"x[id="a"]"#, Outcome::Released),
            (r#"x[name="y"]"#, Outcome::Unchanged),
        ])
    );
    assert_eq!(project.entries(), [r#"x[name="y"]"#]);
}

#[test]
fn a_container_left_empty_takes_any_kind() {
    let mut project = Project::new(Format::Json, Some("{}\n"));
    project.apply((
        schema(&[("x", Identity::Set)]),
        enforce(&[("x", json!(["a"]))]),
    ));
    project.rewrite_at("x", json!([]));
    let declared = (
        schema(&[("x", Identity::Members)]),
        enforce(&[("x", json!({ "k": 1 }))]),
    );
    assert_eq!(
        project.apply(declared),
        outcomes([("x.k", Outcome::Created), (r#"x[="a"]"#, Outcome::Released),])
    );
    assert_eq!(project.held("x"), Some(value(&json!({ "k": 1 }))));
}

#[test]
fn a_container_the_project_made_keeps_its_kind() {
    let mut project = Project::new(Format::Json, Some("{\n  \"x\": []\n}\n"));
    project.apply((
        schema(&[("x", Identity::Set)]),
        enforce(&[("x", json!(["a"]))]),
    ));
    let declared = (
        schema(&[("x", Identity::Members)]),
        enforce(&[("x", json!({ "k": 1 }))]),
    );
    assert_eq!(
        project.conflicts(declared),
        causes([("x.k", Cause::WrongContainerKind)])
    );
}

#[test]
fn an_element_goes_with_the_tools_last_value_in_it_only_if_the_tool_made_it() {
    let refined = || schema(&[("x", keyed("id")), ("x[].args", Identity::Set)]);
    let declared = || enforce(&[("x", json!([{ "id": "ruff", "args": ["--fix"] }]))]);

    let theirs = "[[x]]\nid = \"ruff\"\n";
    let mut project = Project::new(Format::Toml, Some(theirs));
    project.apply((refined(), declared()));
    project.apply((refined(), Declaration::default()));
    assert_eq!(project.text(), theirs);

    let mut project = Project::new(Format::Toml, Some("y = 1\n"));
    project.apply((refined(), declared()));
    assert!(project.record.containers.contains(&key(r#"x[id="ruff"]"#)));
    project.apply((refined(), Declaration::default()));
    assert_eq!(project.text(), "y = 1\n");
}

#[test]
fn a_field_the_project_added_to_an_element_survives_dividing_and_joining_it() {
    let mut project = Project::new(Format::Json, Some("{}\n"));
    let elements = json!([{ "id": "a", "n": 1, "args": ["u"] }]);
    let refined = || {
        (
            schema(&[("x", keyed("id")), ("x[].args", Identity::Set)]),
            enforce(&[("x", elements.clone())]),
        )
    };
    project.apply((
        schema(&[("x", keyed("id"))]),
        enforce(&[("x", elements.clone())]),
    ));
    project.apply(refined());
    let own = json!([{ "id": "a", "n": 1, "args": ["u"], "mine": true }]);
    project.rewrite_at("x", own.clone());
    project.apply(refined());
    assert_eq!(project.held("x"), Some(value(&own)));
    assert_eq!(
        project.conflicts((schema(&[]), enforce(&[("x", elements.clone())]))),
        causes([("x", EDITED)])
    );
}

#[test]
fn a_seed_is_the_projects_under_every_kind() {
    let mut project = Project::new(Format::Json, Some("{}\n"));
    project.apply((schema(&[]), seed(&[("x", json!(["a", "b"]))])));
    let set = || {
        (
            schema(&[("x", Identity::Set)]),
            enforce(&[("x", json!(["a", "c"]))]),
        )
    };
    assert_eq!(
        project.apply(set()),
        outcomes([
            ("x", Outcome::Released),
            (r#"x[="a"]"#, Outcome::Unchanged),
            (r#"x[="c"]"#, Outcome::Created),
        ])
    );
    assert_eq!(project.held("x"), Some(value(&json!(["a", "b", "c"]))));
    assert_eq!(project.entries(), [r#"x[="c"]"#]);
}

#[test]
fn parts_the_tool_wrote_become_the_seed_of_a_whole_and_stay() {
    let mut project = Project::new(Format::Json, Some("{}\n"));
    project.apply((
        schema(&[("x", Identity::Set)]),
        enforce(&[("x", json!(["a", "b"]))]),
    ));
    let seeded = || (schema(&[]), seed(&[("x", json!(["c"]))]));
    assert_eq!(
        project.apply(seeded()),
        outcomes([("x", Outcome::Unchanged)])
    );
    project.write("{}\n");
    assert_eq!(
        project.apply(seeded()),
        outcomes([("x", Outcome::Unchanged)])
    );
    assert_eq!(project.text(), "{}\n");
}

#[test]
fn a_seed_someone_deleted_in_parts_is_not_planted_again_as_a_whole() {
    let mut project = Project::new(Format::Json, Some("{}\n"));
    project.apply((
        schema(&[("x", Identity::Set)]),
        seed(&[("x", json!(["a"]))]),
    ));
    project.write("{}\n");
    let whole = (schema(&[]), seed(&[("x", json!(["a"]))]));
    assert_eq!(
        project.apply(whole),
        outcomes([("x", Outcome::Unchanged), (r#"x[="a"]"#, Outcome::Released),])
    );
    assert_eq!(project.text(), "{}\n");
}

#[test]
fn a_member_written_twice_inside_a_value_is_no_longer_the_tools() {
    let mut project = Project::new(Format::Json, Some("{}\n"));
    project.apply((schema(&[]), enforce(&[("x", json!({ "k": 1 }))])));
    project.write("{\n  \"x\": { \"k\": 2, \"k\": 1 }\n}\n");
    let declared = (schema(&[]), enforce(&[("x", json!({ "k": 3 }))]));
    assert_eq!(project.conflicts(declared), causes([("x", EDITED)]));
}

#[test]
fn a_comment_the_project_wrote_inside_a_value_conflicts_where_it_would_be_lost() {
    let list = || (schema(&[]), enforce(&[("x", json!(["a", "b"]))]));
    let table = || {
        (
            schema(&[("x", Identity::Members)]),
            enforce(&[("x", json!({ "k": 1 }))]),
        )
    };
    let set = || {
        (
            schema(&[("x", Identity::Set)]),
            enforce(&[("x", json!(["a", "c"]))]),
        )
    };
    for (format, commented) in [
        (Format::Toml, "x = [\n  \"a\", # the first\n  \"b\",\n]\n"),
        (
            Format::Json,
            "{\n  \"x\": [\n    \"a\", // the first\n    \"b\"\n  ]\n}\n",
        ),
        (Format::Yaml, "x:\n  - a # the first\n  - b\n"),
    ] {
        for (declared, held) in [(table(), json!({ "k": 1 })), (set(), json!(["a", "c"]))] {
            let mut project = Project::new(format, None);
            project.apply(list());
            project.write(commented);
            project.apply(declared);
            assert!(project.text().contains("the first"), "{}", project.text());
            assert_eq!(project.held("x"), Some(value(&held)));
        }
    }
    let mut project = Project::new(Format::Json, None);
    project.apply(list());
    project.write("{\"x\": [\"a\" /* the first */, \"b\"]}\n");
    assert_eq!(project.conflicts(table()), causes([("x.k", COMMENTED)]));
}

#[test]
fn the_tools_own_comments_go_and_come_with_its_values() {
    let noted = |schema_: Schema, at: &str, json: Json, within: Vec<Within>, text: &str| {
        let declared = Declared {
            value: value(&json),
            policy: Policy::Enforce,
            comments: vec![Comment {
                within,
                slot: Slot::Trailing,
                text: text.to_owned(),
            }],
        };
        let declaration: Declaration = [(path(at), declared)].into_iter().collect();
        (schema_, declaration)
    };
    let first = || vec![Within::Index(0)];
    let mut project = Project::new(Format::Yaml, Some("keep: 1\n"));
    let atomic = || noted(schema(&[]), "x", json!(["a", "b"]), first(), "old");
    project.apply(atomic());
    let whole = project.text().to_owned();
    assert!(whole.contains("a # old"), "{whole}");

    let set = schema(&[("x", Identity::Set)]);
    project.apply(noted(set, "x", json!(["a", "b"]), first(), "new"));
    let text = project.text();
    assert!(text.contains("a # new") && !text.contains("old"), "{text}");
    project.apply(atomic());
    assert_eq!(project.text(), whole);

    let table = schema(&[("x", Identity::Members)]);
    project.apply(noted(table, "x.k", json!(1), Vec::new(), "k"));
    assert_eq!(project.text(), "keep: 1\nx:\n  k: 1 # k\n");
}

#[test]
fn adopting_the_value_in_the_way_lets_a_kind_change_through() {
    let mut project = Project::new(Format::Json, Some("{}\n"));
    project.apply((schema(&[]), enforce(&[("x", json!(["a"]))])));
    project.rewrite_at("x", json!("a"));
    let set = || {
        (
            schema(&[("x", Identity::Set)]),
            enforce(&[("x", json!(["a"]))]),
        )
    };
    assert_eq!(
        project.conflicts(set()),
        causes([(r#"x[="a"]"#, Cause::WrongContainerKind)])
    );
    let snapshot = project.read(set());
    let file = std::path::Path::new(FILE);
    project.record = adopt(&snapshot, file, |_, _| Some(Policy::Enforce)).unwrap();
    project.apply(set());
    assert_eq!(project.held("x"), Some(value(&json!(["a"]))));
}
