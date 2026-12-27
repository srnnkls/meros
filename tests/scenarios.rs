//! Scenario tests: the acceptance criteria against real TOML, JSONC and YAML files.
#![cfg(test)]

use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;

use meros::{
    AppliedTarget, ApplyError, Cause, Comment, Conflict, Datetime, Declaration, Declared, Entry,
    Force, Format, FormatError, Identity, Outcome, Path, Plan, PlanError, Policy, ReadError,
    Record, Schema, Slot, Target, UnitKey, Value, ValueCause, Within, YamlFeature,
};
use serde_json::json;
use sha2::{Digest, Sha256};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("meros-scenarios-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn path(text: &str) -> Path {
    Path::parse(text).unwrap()
}

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

fn list<const N: usize>(values: [Value; N]) -> Value {
    Value::List(values.into())
}

fn map<const N: usize>(members: [(&str, Value); N]) -> Value {
    Value::Map(
        members
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect(),
    )
}

fn schema<const N: usize>(entries: [(&str, Identity); N]) -> Schema {
    entries
        .into_iter()
        .map(|(at, identity)| (path(at), identity))
        .collect()
}

fn declare<const N: usize>(entries: [(&str, Value, Policy); N]) -> Declaration {
    entries
        .into_iter()
        .map(|(at, value, policy)| (path(at), value, policy))
        .collect()
}

fn enforce<const N: usize>(entries: [(&str, Value); N]) -> Declaration {
    entries
        .into_iter()
        .map(|(at, value)| (path(at), value, Policy::Enforce))
        .collect()
}

fn key(text: &str) -> UnitKey {
    serde_json::from_value(json!(text)).unwrap()
}

/// Hex SHA-256 of a unit's canonical JSON text, written out by hand per TR-1.
fn hash(canonical: &str) -> String {
    Sha256::digest(canonical.as_bytes())
        .iter()
        .fold(String::new(), |mut text, byte| {
            write!(text, "{byte:02x}").unwrap();
            text
        })
}

fn record(entries: &serde_json::Value) -> Record {
    serde_json::from_value(json!({ "scheme": "meros-1", "entries": entries })).unwrap()
}

fn serialized(record: &Record) -> serde_json::Value {
    serde_json::to_value(record).unwrap()
}

fn target(
    file: &std::path::Path,
    format: Format,
    schema: Schema,
    declaration: Declaration,
    record: Record,
) -> Target {
    Target {
        file: file.to_path_buf(),
        format,
        schema,
        declaration,
        record,
    }
}

fn toml(file: &std::path::Path, declaration: Declaration, record: Record) -> Target {
    target(file, Format::Toml, Schema::default(), declaration, record)
}

fn yaml(file: &std::path::Path, declaration: Declaration, record: Record) -> Target {
    target(file, Format::Yaml, Schema::default(), declaration, record)
}

fn planned(targets: Vec<Target>, force: &Force) -> Plan {
    meros::plan(&meros::read(targets).unwrap(), force).unwrap()
}

fn outcomes(plan: &Plan) -> BTreeMap<UnitKey, Outcome> {
    plan.targets().next().unwrap().outcomes().clone()
}

#[track_caller]
fn applied(target: Target) -> AppliedTarget {
    meros::apply(planned(vec![target], &Force::Off))
        .unwrap()
        .targets
        .remove(0)
}

fn bytes(file: &std::path::Path) -> Vec<u8> {
    fs::read(file).unwrap()
}

#[test]
fn ac1_equal_user_value_stays_unrecorded_and_survives_undeclaring() {
    let file = scratch("ac1").join("a.toml");
    fs::write(&file, "name = \"x\"\n").unwrap();

    let plan = planned(
        vec![toml(
            &file,
            enforce([("name", text("x"))]),
            Record::default(),
        )],
        &Force::Off,
    );
    assert_eq!(plan.documents().count(), 0, "nothing is written");
    let first = meros::apply(plan).unwrap().targets.remove(0);
    assert_eq!(first.outcomes.get(&key("name")), Some(&Outcome::Unchanged));
    assert!(!first.record.entries.contains_key(&key("name")));

    let second = applied(toml(&file, Declaration::default(), first.record));
    assert_ne!(second.outcomes.get(&key("name")), Some(&Outcome::Removed));
    assert_eq!(bytes(&file), b"name = \"x\"\n");
}

#[test]
fn ac2_owned_value_deleted_by_user_conflicts_and_writes_nothing() {
    let file = scratch("ac2").join("a.toml");
    fs::write(&file, "other = 1\n").unwrap();
    let owned = record(&json!({ "name": { "owned": hash("\"x\"") } }));

    let plan = planned(
        vec![toml(&file, enforce([("name", text("x"))]), owned)],
        &Force::Off,
    );
    assert_eq!(
        plan.conflicts().cloned().collect::<Vec<_>>(),
        [Conflict {
            unit: key("name"),
            cause: Cause::Value(ValueCause::ForeignDeletion),
        }]
    );
    assert!(matches!(
        meros::apply(plan),
        Err(ApplyError::Conflicted { count: 1 })
    ));
    assert_eq!(bytes(&file), b"other = 1\n");
}

#[test]
fn ac3_undeclared_owned_value_edited_by_user_is_released_untouched() {
    let file = scratch("ac3").join("a.toml");
    fs::write(&file, "name = \"y\"\n").unwrap();
    let owned = record(&json!({ "name": { "owned": hash("\"x\"") } }));

    let plan = planned(
        vec![toml(&file, Declaration::default(), owned)],
        &Force::Off,
    );
    assert_eq!(plan.documents().count(), 0);
    let result = meros::apply(plan).unwrap().targets.remove(0);
    assert_eq!(result.outcomes.get(&key("name")), Some(&Outcome::Released));
    assert!(!result.record.entries.contains_key(&key("name")));
    assert_eq!(bytes(&file), b"name = \"y\"\n");
}

#[test]
fn ac4_set_element_edited_by_user_conflicts_instead_of_being_re_added() {
    let file = scratch("ac4").join("a.toml");
    let tools = || schema([("tools", Identity::Set)]);
    let declaration = || enforce([("tools", list([text("a"), text("b")]))]);
    let created = applied(target(
        &file,
        Format::Toml,
        tools(),
        declaration(),
        Record::default(),
    ));
    let edited = String::from_utf8(bytes(&file))
        .unwrap()
        .replace("\"b\"", "\"c\"");
    fs::write(&file, &edited).unwrap();

    let plan = planned(
        vec![target(
            &file,
            Format::Toml,
            tools(),
            declaration(),
            created.record,
        )],
        &Force::Off,
    );
    assert_eq!(
        plan.conflicts().cloned().collect::<Vec<_>>(),
        [Conflict {
            unit: key("tools[=\"b\"]"),
            cause: Cause::Value(ValueCause::ForeignDeletion),
        }]
    );
    assert!(meros::apply(plan).is_err());
    assert_eq!(bytes(&file), edited.as_bytes());
}

#[test]
fn ac5_duplicated_set_element_with_one_recorded_keeps_both_when_undeclared() {
    let file = scratch("ac5").join("a.toml");
    let tools = || schema([("tools", Identity::Set)]);
    let created = applied(target(
        &file,
        Format::Toml,
        tools(),
        enforce([("tools", list([text("a")]))]),
        Record::default(),
    ));
    assert!(created.record.entries.contains_key(&key("tools[=\"a\"]")));
    fs::write(&file, "tools = [\"a\", \"a\"]\n").unwrap();

    let plan = planned(
        vec![target(
            &file,
            Format::Toml,
            tools(),
            Declaration::default(),
            created.record,
        )],
        &Force::Off,
    );
    assert_eq!(plan.documents().count(), 0, "neither copy is removed");
    assert_ne!(
        outcomes(&plan).get(&key("tools[=\"a\"]")),
        Some(&Outcome::Removed)
    );
    let _ = meros::apply(plan);
    assert_eq!(bytes(&file), b"tools = [\"a\", \"a\"]\n");
}

#[test]
fn ac6_json_number_rewritten_from_float_to_integer_stays_mine() {
    let file = scratch("ac6").join("a.json");
    fs::write(&file, "{}\n").unwrap();
    let json = |record| {
        target(
            &file,
            Format::Json,
            Schema::default(),
            enforce([("n", Value::Float(1.0))]),
            record,
        )
    };
    let created = applied(json(Record::default()));
    let entry = json!({ "owned": hash("1") });
    assert_eq!(serialized(&created.record)["entries"]["n"], entry);
    fs::write(&file, "{ \"n\": 1 }\n").unwrap();

    let plan = planned(vec![json(created.record)], &Force::Off);
    assert_eq!(plan.documents().count(), 0);
    let result = meros::apply(plan).unwrap().targets.remove(0);
    assert_eq!(result.outcomes.get(&key("n")), Some(&Outcome::Unchanged));
    assert_eq!(serialized(&result.record)["entries"]["n"], entry);
    assert_eq!(bytes(&file), b"{ \"n\": 1 }\n");
}

#[test]
fn ac7_toml_replace_and_remove_keep_every_comment_outside_the_changed_values() {
    let file = scratch("ac7").join("a.toml");
    fs::write(
        &file,
        "# header\n[tool]\n# above a\na = \"one\" # trailing a\n# above b\nb = \"two\"\n# above c\nc = \"keep\"\n# footer\n",
    )
    .unwrap();
    let owned = record(&json!({
        "tool.a": { "owned": hash("\"one\"") },
        "tool.b": { "owned": hash("\"two\"") },
    }));

    let result = applied(toml(&file, enforce([("tool.a", text("uno"))]), owned));
    assert_eq!(
        result.outcomes.get(&key("tool.a")),
        Some(&Outcome::Replaced)
    );
    assert_eq!(result.outcomes.get(&key("tool.b")), Some(&Outcome::Removed));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "# header\n[tool]\n# above a\na = \"uno\" # trailing a\n# above b\n# above c\nc = \"keep\"\n# footer\n"
    );
}

#[test]
fn ac8_a_value_switched_from_atomic_to_set_stays_the_tools() {
    let file = scratch("ac8").join("a.toml");
    let declaration = || enforce([("tools", list([text("a")]))]);
    let atomic = applied(toml(&file, declaration(), Record::default()));
    assert!(atomic.record.entries.contains_key(&key("tools")));
    let written = bytes(&file);

    let plan = planned(
        vec![target(
            &file,
            Format::Toml,
            schema([("tools", Identity::Set)]),
            declaration(),
            atomic.record,
        )],
        &Force::Off,
    );
    assert_eq!(plan.documents().count(), 0);
    let result = meros::apply(plan).unwrap().targets.remove(0);
    let element = key(r#"tools[="a"]"#);
    assert_eq!(
        result.outcomes,
        BTreeMap::from([(element.clone(), Outcome::Unchanged)])
    );
    assert!(result.record.entries.keys().eq([&element]));
    assert_eq!(bytes(&file), written);
}

#[test]
fn ac9_conflict_in_one_target_leaves_both_targets_byte_identical() {
    let dir = scratch("ac9");
    let (clean, conflicted) = (dir.join("a.toml"), dir.join("b.toml"));
    fs::write(&clean, "x = 1\n").unwrap();
    fs::write(&conflicted, "x = \"theirs\"\n").unwrap();

    let plan = planned(
        vec![
            toml(&clean, enforce([("y", text("v"))]), Record::default()),
            toml(
                &conflicted,
                enforce([("x", text("mine"))]),
                Record::default(),
            ),
        ],
        &Force::Off,
    );
    assert!(matches!(
        meros::apply(plan),
        Err(ApplyError::Conflicted { count: 1 })
    ));
    assert_eq!(bytes(&clean), b"x = 1\n");
    assert_eq!(bytes(&conflicted), b"x = \"theirs\"\n");
}

#[test]
fn ac10_target_changed_between_plan_and_write_is_refused() {
    let file = scratch("ac10").join("a.toml");
    fs::write(&file, "x = 1\n").unwrap();
    let plan = planned(
        vec![toml(&file, enforce([("y", text("v"))]), Record::default())],
        &Force::Off,
    );
    fs::write(&file, "x = 2\n").unwrap();

    let Err(ApplyError::Changed { file: changed, .. }) = meros::apply(plan) else {
        panic!("a target changed since read stops the apply");
    };
    assert_eq!(changed, file);
    assert_eq!(bytes(&file), b"x = 2\n");
}

#[test]
fn ac11_create_only_unit_deleted_after_seeding_stays_absent() {
    let file = scratch("ac11").join("a.toml");
    fs::write(&file, "other = 1\n").unwrap();
    let seed = || declare([("seed", text("s"), Policy::CreateOnly)]);
    let mut record = applied(toml(&file, seed(), Record::default())).record;
    assert!(matches!(
        record.entries.get(&key("seed")),
        Some(Entry::Seeded { .. })
    ));
    fs::write(&file, "other = 1\n").unwrap();

    for _ in 0..3 {
        let plan = planned(vec![toml(&file, seed(), record)], &Force::Off);
        assert_eq!(plan.documents().count(), 0, "the seed is not re-created");
        assert_eq!(plan.conflicts().count(), 0);
        let result = meros::apply(plan).unwrap().targets.remove(0);
        assert!(matches!(
            result.record.entries.get(&key("seed")),
            Some(Entry::Seeded { .. })
        ));
        assert_eq!(bytes(&file), b"other = 1\n");
        record = result.record;
    }
}

#[test]
fn ac12_changed_keyed_element_replaces_only_that_element() {
    let file = scratch("ac12").join("a.toml");
    let black = "[[repos]]\nid = \"black\"\nrev = \"23\"\n";
    fs::write(
        &file,
        format!("[[repos]]\nid = \"ruff\"\nrev = \"v1\"\n\n{black}"),
    )
    .unwrap();
    let owned = record(&json!({
        "repos[id=\"ruff\"]": { "owned": hash("{\"id\":\"ruff\",\"rev\":\"v1\"}") },
    }));

    let result = applied(target(
        &file,
        Format::Toml,
        schema([("repos", Identity::Keyed("id".to_owned()))]),
        enforce([(
            "repos",
            list([map([("id", text("ruff")), ("rev", text("v2"))])]),
        )]),
        owned,
    ));
    let written: Vec<_> = result
        .outcomes
        .iter()
        .filter(|(_, outcome)| **outcome != Outcome::Unchanged)
        .collect();
    assert_eq!(written, [(&key("repos[id=\"ruff\"]"), &Outcome::Replaced)]);
    let after = String::from_utf8(bytes(&file)).unwrap();
    assert!(after.contains("rev = \"v2\""), "{after}");
    assert!(!after.contains("rev = \"v1\""), "{after}");
    assert!(after.ends_with(black), "{after}");
}

#[test]
fn ac13_target_failing_to_parse_fails_read_naming_it() {
    let dir = scratch("ac13");
    let (valid, broken) = (dir.join("a.toml"), dir.join("b.toml"));
    fs::write(&broken, "x = \n").unwrap();

    let error = meros::read(vec![
        toml(&valid, enforce([("y", text("v"))]), Record::default()),
        toml(&broken, enforce([("y", text("v"))]), Record::default()),
    ])
    .unwrap_err();
    let ReadError::Parse { file, .. } = &error else {
        panic!("expected a parse failure, got {error:?}");
    };
    assert_eq!(file, &broken);
    assert!(error.to_string().contains(&broken.display().to_string()));
    assert_eq!(bytes(&broken), b"x = \n");
    assert!(!valid.exists());
}

#[test]
fn ac14_forced_conflict_writes_the_declared_value_naming_the_cause() {
    let file = scratch("ac14").join("a.toml");
    fs::write(&file, "x = \"theirs\"\n").unwrap();

    let plan = planned(
        vec![toml(
            &file,
            enforce([("x", text("mine"))]),
            Record::default(),
        )],
        &Force::On,
    );
    assert_eq!(plan.conflicts().count(), 0);
    let result = meros::apply(plan).unwrap().targets.remove(0);
    assert_eq!(
        result.outcomes.get(&key("x")),
        Some(&Outcome::Forced(ValueCause::ForeignEdit))
    );
    assert_eq!(bytes(&file), b"x = \"mine\"\n");
    assert_eq!(
        serialized(&result.record)["entries"]["x"],
        json!({ "owned": hash("\"mine\"") })
    );
}

#[test]
fn ac15_missing_target_with_nothing_to_create_is_not_created() {
    let file = scratch("ac15").join("new").join("a.toml");

    let result = applied(toml(&file, Declaration::default(), Record::default()));
    assert!(result.record.entries.is_empty());
    assert!(!file.exists());
}

#[test]
fn ac16_undeclared_owned_value_unchanged_since_written_is_removed() {
    let file = scratch("ac16").join("a.toml");
    fs::write(&file, "other = 1\n").unwrap();
    let created = applied(toml(
        &file,
        enforce([("name", text("x"))]),
        Record::default(),
    ));
    assert!(created.record.entries.contains_key(&key("name")));

    let result = applied(toml(&file, Declaration::default(), created.record));
    assert_eq!(result.outcomes.get(&key("name")), Some(&Outcome::Removed));
    assert!(!result.record.entries.contains_key(&key("name")));
    assert_eq!(bytes(&file), b"other = 1\n");
}

#[test]
fn ac17_record_of_created_units_serializes_sorted_and_hashes_the_written_values() {
    let file = scratch("ac17").join("a.toml");
    let declaration = || {
        enforce([
            ("zeta", text("z")),
            ("alpha", Value::Integer(1)),
            ("mid.inner", Value::Boolean(true)),
        ])
    };
    let created = applied(toml(&file, declaration(), Record::default()));
    assert_eq!(
        serialized(&created.record),
        json!({
            "scheme": "meros-1",
            "entries": {
                "alpha": { "owned": hash("1") },
                "mid.inner": { "owned": hash("true") },
                "zeta": { "owned": hash("\"z\"") },
            },
            "containers": ["mid"],
        })
    );
    let stored = serde_json::to_string(&created.record).unwrap();
    let position = |name: &str| stored.find(&format!("\"{name}\":{{")).unwrap();
    assert!(position("alpha") < position("mid.inner"), "{stored}");
    assert!(position("mid.inner") < position("zeta"), "{stored}");

    let reread = applied(toml(&file, declaration(), created.record.clone()));
    assert!(
        reread
            .outcomes
            .values()
            .all(|outcome| *outcome == Outcome::Unchanged),
        "{:?}",
        reread.outcomes
    );
    assert_eq!(reread.record, created.record);
}

#[test]
fn ac18_declared_key_under_a_scalar_parent_conflicts_even_under_force() {
    let file = scratch("ac18").join("a.toml");
    fs::write(&file, "a = \"x\"\n").unwrap();

    let plan = planned(
        vec![toml(
            &file,
            enforce([("a.b", text("v"))]),
            Record::default(),
        )],
        &Force::On,
    );
    assert_eq!(
        plan.conflicts().cloned().collect::<Vec<_>>(),
        [Conflict {
            unit: key("a.b"),
            cause: Cause::ScalarParent,
        }]
    );
    assert!(matches!(
        meros::apply(plan),
        Err(ApplyError::Conflicted { count: 1 })
    ));
    assert_eq!(bytes(&file), b"a = \"x\"\n");
}

#[test]
fn ac19_planning_the_same_inputs_twice_is_byte_identical() {
    let file = scratch("ac19").join("a.toml");
    fs::write(
        &file,
        "tools = [\"c\", \"a\"]\n\n[servers.user]\ncommand = \"u\"\n",
    )
    .unwrap();
    let inputs = || {
        target(
            &file,
            Format::Toml,
            schema([("tools", Identity::Set), ("servers", Identity::Members)]),
            enforce([
                ("tools", list([text("b"), text("d"), text("e")])),
                ("servers.zed", map([("command", text("z"))])),
                ("servers.mine", map([("command", text("m"))])),
                ("plain", text("p")),
            ]),
            record(&json!({ "gone": { "owned": hash("\"g\"") } })),
        )
    };
    let snapshot = meros::read(vec![inputs()]).unwrap();
    let first = meros::plan(&snapshot, &Force::Off).unwrap();
    let second = meros::plan(&snapshot, &Force::Off).unwrap();
    let reread = meros::plan(&meros::read(vec![inputs()]).unwrap(), &Force::Off).unwrap();

    let documents = |plan: &Plan| -> Vec<Vec<u8>> {
        plan.documents().map(|(_, bytes)| bytes.to_vec()).collect()
    };
    assert_eq!(documents(&first), documents(&second));
    assert_eq!(documents(&first), documents(&reread));
    assert_eq!(format!("{first:?}"), format!("{second:?}"));
    assert_eq!(format!("{first:?}"), format!("{reread:?}"));
}

#[test]
fn ac20_declared_member_is_written_beside_an_untouched_user_member() {
    let file = scratch("ac20").join("settings.json");
    let user = "\"user\": { \"command\": \"u\" }";
    fs::write(
        &file,
        format!("{{\n  // user servers\n  \"mcpServers\": {{\n    {user}\n  }}\n}}\n"),
    )
    .unwrap();

    let result = applied(target(
        &file,
        Format::Json,
        schema([("mcpServers", Identity::Members)]),
        enforce([("mcpServers", map([("mine", map([("command", text("m"))]))]))]),
        Record::default(),
    ));
    assert_eq!(
        result.outcomes.get(&key("mcpServers.mine")),
        Some(&Outcome::Created)
    );
    assert!(!result.record.entries.contains_key(&key("mcpServers.user")));
    let after = String::from_utf8(bytes(&file)).unwrap();
    assert!(after.contains("// user servers"), "{after}");
    assert!(after.contains(user), "{after}");
    assert!(after.contains("\"mine\""), "{after}");
    assert!(after.contains("\"command\": \"m\""), "{after}");
}

#[test]
fn ac21_yaml_target_with_comments_is_edited_keeping_every_comment() {
    let file = scratch("ac21").join("a.yaml");
    fs::write(
        &file,
        "# header\ntool:\n  # above a\n  a: one # trailing a\n  # above b\n  b: two\n  # above keep\n  keep: user # trailing keep\n# footer\n",
    )
    .unwrap();
    let owned = record(&json!({
        "tool.a": { "owned": hash("\"one\"") },
        "tool.b": { "owned": hash("\"two\"") },
    }));
    let declaration = || enforce([("tool.a", text("uno")), ("tool.c", text("new"))]);

    let result = applied(yaml(&file, declaration(), owned));
    assert_eq!(
        result.outcomes.get(&key("tool.a")),
        Some(&Outcome::Replaced)
    );
    assert_eq!(result.outcomes.get(&key("tool.b")), Some(&Outcome::Removed));
    assert_eq!(result.outcomes.get(&key("tool.c")), Some(&Outcome::Created));
    let written = String::from_utf8(bytes(&file)).unwrap();
    assert!(written.contains("a: uno"), "{written}");
    assert!(!written.contains("two"), "{written}");
    assert!(written.contains("c: new"), "{written}");
    assert!(written.contains("keep: user # trailing keep"), "{written}");
    let mut previous = 0;
    for comment in [
        "# header",
        "# above a",
        "# trailing a",
        "# above b",
        "# above keep",
        "# trailing keep",
        "# footer",
    ] {
        assert_eq!(
            written.matches(comment).count(),
            1,
            "{comment} in {written}"
        );
        let position = written.find(comment).unwrap();
        assert!(
            previous <= position,
            "{comment} keeps its order in {written}"
        );
        previous = position;
    }

    let reread = applied(yaml(&file, declaration(), result.record.clone()));
    assert!(
        reread
            .outcomes
            .values()
            .all(|outcome| *outcome == Outcome::Unchanged),
        "{:?}",
        reread.outcomes
    );
    assert_eq!(reread.record, result.record);
    assert_eq!(String::from_utf8(bytes(&file)).unwrap(), written);
}

#[test]
fn ac22_second_target_changed_after_reading_stops_the_apply_before_any_write() {
    let dir = scratch("ac22");
    let (first, second) = (dir.join("a.toml"), dir.join("b.toml"));
    fs::write(&first, "x = 1\n").unwrap();
    fs::write(&second, "x = 1\n").unwrap();
    let plan = planned(
        vec![
            toml(&first, enforce([("y", text("v"))]), Record::default()),
            toml(&second, enforce([("y", text("v"))]), Record::default()),
        ],
        &Force::Off,
    );
    fs::write(&second, "x = 2\n").unwrap();

    let Err(ApplyError::Changed { file, .. }) = meros::apply(plan) else {
        panic!("a target changed since read stops the apply");
    };
    assert_eq!(file, second);
    assert_eq!(bytes(&first), b"x = 1\n");
    assert_eq!(bytes(&second), b"x = 2\n");
}

#[test]
fn ac23_retired_target_removes_owned_units_and_releases_edited_ones() {
    let file = scratch("ac23").join("a.toml");
    fs::write(&file, "mine = \"m\"\nedited = \"user\"\n").unwrap();
    let owned = record(&json!({
        "mine": { "owned": hash("\"m\"") },
        "edited": { "owned": hash("\"orig\"") },
    }));

    let result = applied(toml(&file, Declaration::default(), owned));
    assert_eq!(result.outcomes.get(&key("mine")), Some(&Outcome::Removed));
    assert_eq!(
        result.outcomes.get(&key("edited")),
        Some(&Outcome::Released)
    );
    assert!(result.record.entries.is_empty());
    assert_eq!(bytes(&file), b"edited = \"user\"\n");
}

#[test]
fn ac24_symlinked_target_edits_the_resolved_file_keeping_link_and_mode() {
    let dir = scratch("ac24");
    fs::create_dir_all(dir.join("real")).unwrap();
    let (real, link) = (dir.join("real").join("a.toml"), dir.join("a.toml"));
    fs::write(&real, "x = 1\n").unwrap();
    fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
    symlink(&real, &link).unwrap();

    let result = applied(toml(&link, enforce([("y", text("v"))]), Record::default()));
    assert_eq!(result.outcomes.get(&key("y")), Some(&Outcome::Created));
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_link(&link).unwrap(), real);
    assert_eq!(bytes(&real), b"x = 1\ny = \"v\"\n");
    assert_eq!(
        fs::metadata(&real).unwrap().permissions().mode() & 0o777,
        0o640
    );
}

#[test]
fn ac25_declared_unit_holding_a_foreign_value_lists_a_foreign_edit_conflict() {
    let file = scratch("ac25").join("a.toml");
    fs::write(&file, "x = \"theirs\"\n").unwrap();

    let plan = planned(
        vec![toml(
            &file,
            enforce([("x", text("mine"))]),
            Record::default(),
        )],
        &Force::Off,
    );
    let conflict = Conflict {
        unit: key("x"),
        cause: Cause::Value(ValueCause::ForeignEdit),
    };
    assert_eq!(plan.conflicts().collect::<Vec<_>>(), [&conflict]);
    assert_eq!(
        outcomes(&plan).get(&key("x")),
        Some(&Outcome::Conflict(conflict))
    );
    assert!(matches!(
        meros::apply(plan),
        Err(ApplyError::Conflicted { count: 1 })
    ));
    assert_eq!(bytes(&file), b"x = \"theirs\"\n");
}

#[test]
fn ac26_release_only_target_writes_nothing_and_drops_the_entry() {
    let file = scratch("ac26").join("a.toml");
    fs::write(&file, "other = 1\n").unwrap();
    let owned = record(&json!({ "gone": { "owned": hash("\"g\"") } }));

    let plan = planned(
        vec![toml(&file, Declaration::default(), owned)],
        &Force::Off,
    );
    assert_eq!(plan.documents().count(), 0);
    let result = meros::apply(plan).unwrap().targets.remove(0);
    assert_eq!(
        result.outcomes.values().collect::<Vec<_>>(),
        [&Outcome::Released]
    );
    assert!(result.record.entries.is_empty());
    assert_eq!(bytes(&file), b"other = 1\n");
}

#[test]
fn ac27_a_created_keyed_element_left_with_only_its_identity_is_removed() {
    let file = scratch("ac27").join("a.toml");
    let black = "[[repos]]\nid = \"black\"\n";
    fs::write(
        &file,
        format!("[[repos]]\nid = \"ruff\"\nargs = [\"--fix\"]\n\n{black}"),
    )
    .unwrap();
    let owned = Record {
        containers: [key("repos[id=\"ruff\"]"), key("repos[id=\"ruff\"].args")].into(),
        ..record(&json!({
            "repos[id=\"ruff\"].args[=\"--fix\"]": { "owned": hash("\"--fix\"") },
        }))
    };

    let result = applied(target(
        &file,
        Format::Toml,
        schema([
            ("repos", Identity::Keyed("id".to_owned())),
            ("repos[].args", Identity::Set),
        ]),
        Declaration::default(),
        owned,
    ));
    assert_eq!(
        result
            .outcomes
            .get(&key("repos[id=\"ruff\"].args[=\"--fix\"]")),
        Some(&Outcome::Removed)
    );
    let after = String::from_utf8(bytes(&file)).unwrap();
    assert!(!after.contains("ruff"), "{after}");
    assert!(!after.contains("args"), "{after}");
    assert!(after.ends_with(black), "{after}");
}

#[test]
fn ac28_toml_datetime_kinds_and_integer_versus_float_hash_apart() {
    let file = scratch("ac28").join("a.toml");
    let datetime = |text: &str| Value::Datetime(Datetime::parse(text).unwrap());

    let result = applied(target(
        &file,
        Format::Toml,
        schema([("ports", Identity::Set)]),
        enforce([
            ("date", datetime("1979-05-27")),
            ("local", datetime("1979-05-27T07:32:00")),
            ("offset", datetime("1979-05-27T07:32:00Z")),
            ("ports", list([Value::Integer(1), Value::Float(1.0)])),
        ]),
        Record::default(),
    ));
    let entries = &serialized(&result.record)["entries"];
    assert_eq!(
        entries["local"],
        json!({ "owned": hash("{\"$datetime\":\"local-datetime:1979-05-27T07:32:00\"}") })
    );
    assert_eq!(
        entries["offset"],
        json!({ "owned": hash("{\"$datetime\":\"offset:1979-05-27T07:32:00Z\"}") })
    );
    assert_eq!(
        entries["date"],
        json!({ "owned": hash("{\"$datetime\":\"local-date:1979-05-27\"}") })
    );
    assert_ne!(entries["local"], entries["offset"]);
    assert_ne!(entries["date"], entries["offset"]);
    let ports: Vec<_> = result
        .record
        .entries
        .keys()
        .filter(|unit| unit.as_str().starts_with("ports"))
        .map(UnitKey::as_str)
        .collect();
    assert_eq!(ports, ["ports[=1]", "ports[={\"$float\":\"1\"}]"]);
}

#[test]
fn ac29_seeded_unit_at_its_seed_value_is_released_when_undeclared() {
    let file = scratch("ac29").join("a.toml");
    fs::write(&file, "other = 1\n").unwrap();
    let seeded = applied(toml(
        &file,
        declare([("seed", text("s"), Policy::CreateOnly)]),
        Record::default(),
    ));
    let written = bytes(&file);
    assert!(
        String::from_utf8(written.clone())
            .unwrap()
            .contains("seed = \"s\"")
    );

    let result = applied(toml(&file, Declaration::default(), seeded.record));
    assert_eq!(result.outcomes.get(&key("seed")), Some(&Outcome::Released));
    assert!(!result.record.entries.contains_key(&key("seed")));
    assert_eq!(bytes(&file), written);
}

#[test]
fn ac30_refined_keyed_element_writes_rev_as_its_own_unit_that_conflicts_when_edited() {
    let file = scratch("ac30").join("a.toml");
    let repos = || {
        schema([
            ("repos", Identity::Keyed("id".to_owned())),
            ("repos[].args", Identity::Set),
        ])
    };
    let declaration = || {
        enforce([(
            "repos",
            list([map([
                ("id", text("ruff")),
                ("rev", text("v1")),
                ("args", list([text("--fix")])),
            ])]),
        )])
    };
    let rev = key("repos[id=\"ruff\"].rev");
    let created = applied(target(
        &file,
        Format::Toml,
        repos(),
        declaration(),
        Record::default(),
    ));
    assert_eq!(created.outcomes.get(&rev), Some(&Outcome::Created));
    assert_eq!(
        serialized(&created.record)["entries"][rev.as_str()],
        json!({ "owned": hash("\"v1\"") })
    );
    let edited = String::from_utf8(bytes(&file))
        .unwrap()
        .replace("\"v1\"", "\"v9\"");
    fs::write(&file, &edited).unwrap();

    let plan = planned(
        vec![target(
            &file,
            Format::Toml,
            repos(),
            declaration(),
            created.record,
        )],
        &Force::Off,
    );
    assert_eq!(
        plan.conflicts().cloned().collect::<Vec<_>>(),
        [Conflict {
            unit: rev,
            cause: Cause::Value(ValueCause::ForeignEdit),
        }]
    );
    assert!(meros::apply(plan).is_err());
    assert_eq!(bytes(&file), edited.as_bytes());
}

#[test]
fn ac31_target_created_by_another_writer_after_read_stops_the_apply() {
    let file = scratch("ac31").join("a.toml");
    let plan = planned(
        vec![toml(&file, enforce([("y", text("v"))]), Record::default())],
        &Force::Off,
    );
    fs::write(&file, "").unwrap();

    let Err(ApplyError::Changed { file: changed, .. }) = meros::apply(plan) else {
        panic!("a target created since read stops the apply");
    };
    assert_eq!(changed, file);
    assert_eq!(bytes(&file), b"");
}

#[test]
fn ac32_enforce_unit_switched_to_create_only_is_relabelled_seeded_then_released() {
    let file = scratch("ac32").join("a.toml");
    fs::write(&file, "other = 1\n").unwrap();
    let owned = applied(toml(
        &file,
        enforce([("name", text("v"))]),
        Record::default(),
    ));
    let hash = hash("\"v\"");
    assert_eq!(
        serialized(&owned.record)["entries"]["name"],
        json!({ "owned": hash })
    );
    let written = bytes(&file);

    let seeded = applied(toml(
        &file,
        declare([("name", text("v"), Policy::CreateOnly)]),
        owned.record,
    ));
    assert_eq!(
        serialized(&seeded.record)["entries"]["name"],
        json!({ "seeded": hash })
    );
    assert_eq!(bytes(&file), written);

    let released = applied(toml(&file, Declaration::default(), seeded.record));
    assert_eq!(
        released.outcomes.get(&key("name")),
        Some(&Outcome::Released)
    );
    assert!(!released.record.entries.contains_key(&key("name")));
    assert_eq!(bytes(&file), written);
}

#[test]
fn ac33_owned_yaml_compound_value_holding_a_comment_conflicts_on_removal_instead_of_losing_it() {
    let file = scratch("ac33").join("a.yaml");
    let created = applied(yaml(
        &file,
        enforce([("args", list([text("a"), text("b")]))]),
        Record::default(),
    ));
    assert_eq!(created.outcomes.get(&key("args")), Some(&Outcome::Created));
    let commented = "# above\nargs:\n  - a # pinned\n  - b\n";
    fs::write(&file, commented).unwrap();

    let plan = planned(
        vec![yaml(&file, Declaration::default(), created.record.clone())],
        &Force::Off,
    );
    assert_eq!(
        plan.conflicts().cloned().collect::<Vec<_>>(),
        [Conflict {
            unit: key("args"),
            cause: Cause::Value(ValueCause::InnerComment),
        }]
    );
    assert!(matches!(
        meros::apply(plan),
        Err(ApplyError::Conflicted { count: 1 })
    ));
    assert_eq!(bytes(&file), commented.as_bytes());

    applied(yaml(
        &file,
        enforce([("args", list([text("c")]))]),
        created.record,
    ));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "# above\nargs:\n  - c # pinned\n"
    );
}

#[test]
fn ac34_commented_yaml_target_with_an_unsupported_feature_fails_read_naming_the_file() {
    let dir = scratch("ac34");
    for (name, source, refused) in [
        (
            "anchor",
            "# note\na: &x 1 # here\n",
            &[YamlFeature::Anchor][..],
        ),
        (
            "alias",
            "# note\na: &x 1\nb: *x # here\n",
            &[YamlFeature::Anchor, YamlFeature::Alias][..],
        ),
        (
            "tag",
            "# note\na: !!str 1 # here\n",
            &[YamlFeature::Tag][..],
        ),
        (
            "duplicate",
            "# note\na: 1 # first\na: 2 # second\n",
            &[YamlFeature::DuplicateKey][..],
        ),
        (
            "documents",
            "# one\na: 1\n---\n# two\nb: 2\n",
            &[YamlFeature::MultipleDocuments][..],
        ),
    ] {
        let file = dir.join(format!("{name}.yaml"));
        fs::write(&file, source).unwrap();

        let error = meros::read(vec![yaml(
            &file,
            enforce([("other", text("v"))]),
            Record::default(),
        )])
        .unwrap_err();
        let ReadError::Parse {
            file: named,
            source: FormatError::UnsupportedYaml(feature),
        } = &error
        else {
            panic!("{name}: expected an unsupported-YAML read failure, got {error:?}");
        };
        assert_eq!(named, &file);
        assert!(refused.contains(feature), "{name}: refused as {feature:?}");
        assert!(error.to_string().contains(&file.display().to_string()));
        assert_eq!(bytes(&file), source.as_bytes());
    }
}

fn members(file: &std::path::Path, declaration: Declaration, record: Record) -> Target {
    target(
        file,
        Format::Toml,
        schema([("env", Identity::Members)]),
        declaration,
        record,
    )
}

#[test]
fn adopt_records_accepted_present_units_over_the_existing_record_without_writing() {
    let file = scratch("adopt").join("a.toml");
    let source = "[env]\nA = \"x\"\nB = \"y\"\nD = \"z\"\n";
    fs::write(&file, source).unwrap();
    let existing = record(&json!({ "env.gone": { "owned": hash("\"g\"") } }));
    let absent = || enforce([("env.C", text("w"))]);

    let adopt = |existing: Record| {
        let snapshot = meros::read(vec![members(&file, absent(), existing)]).unwrap();
        let mut visited = Vec::new();
        let adopted = meros::adopt(&snapshot, &file, |unit, value| {
            visited.push((unit.as_str().to_owned(), value.clone()));
            match unit.as_str() {
                "env.A" => Some(Policy::Enforce),
                "env.B" => Some(Policy::CreateOnly),
                _ => None,
            }
        })
        .unwrap();
        visited.sort_by(|(a, _), (b, _)| a.cmp(b));
        (adopted, visited)
    };

    let (adopted, visited) = adopt(existing);
    assert_eq!(
        visited,
        [
            ("env.A".to_owned(), text("x")),
            ("env.B".to_owned(), text("y")),
            ("env.D".to_owned(), text("z")),
        ]
    );
    let expected = json!({
        "scheme": "meros-1",
        "entries": {
            "env.A": { "owned": hash("\"x\"") },
            "env.B": { "seeded": hash("\"y\"") },
            "env.gone": { "owned": hash("\"g\"") },
        },
    });
    assert_eq!(serialized(&adopted), expected);
    assert_eq!(bytes(&file), source.as_bytes());

    let (readopted, _) = adopt(adopted);
    assert_eq!(
        serialized(&readopted),
        expected,
        "adopting twice records the same entries"
    );
    assert_eq!(bytes(&file), source.as_bytes());
}

#[test]
fn adopted_unit_is_mine_for_a_later_plan_until_the_user_edits_it() {
    let file = scratch("adopt-plan").join("a.toml");
    fs::write(&file, "[env]\nA = \"x\"\n").unwrap();
    let declared = || enforce([("env.A", text("x"))]);
    let snapshot = meros::read(vec![members(&file, declared(), Record::default())]).unwrap();
    let adopted = meros::adopt(&snapshot, &file, |_, _| Some(Policy::Enforce)).unwrap();

    let untouched = applied(members(&file, declared(), adopted.clone()));
    assert_eq!(
        untouched.outcomes.get(&key("env.A")),
        Some(&Outcome::Unchanged)
    );
    assert_eq!(
        serialized(&untouched.record),
        json!({ "scheme": "meros-1", "entries": { "env.A": { "owned": hash("\"x\"") } } })
    );

    fs::write(&file, "[env]\nA = \"u\"\n").unwrap();
    let plan = planned(vec![members(&file, declared(), adopted)], &Force::Off);
    assert_eq!(
        plan.conflicts()
            .map(|conflict| conflict.unit.clone())
            .collect::<Vec<_>>(),
        [key("env.A")]
    );
    assert!(matches!(
        meros::apply(plan),
        Err(ApplyError::Conflicted { count: 1 })
    ));
    assert_eq!(bytes(&file), b"[env]\nA = \"u\"\n");
}

#[test]
fn adopting_a_scalar_where_a_table_is_declared_lets_the_table_replace_it() {
    let file = scratch("adopt-scalar").join("mise.toml");
    fs::write(&file, "[tools]\nrust = \"1.100.1\"\n").unwrap();
    let declared = |record: Record| {
        target(
            &file,
            Format::Toml,
            schema([("tools.rust.components", Identity::Set)]),
            enforce([
                ("tools.rust.version", text("1.100.1")),
                (
                    "tools.rust.components",
                    list([text("clippy"), text("rustfmt")]),
                ),
            ]),
            record,
        )
    };

    let refused = planned(vec![declared(Record::default())], &Force::Off);
    assert_eq!(
        refused.conflicts().count(),
        3,
        "a scalar it did not write blocks the table"
    );

    let snapshot = meros::read(vec![declared(Record::default())]).unwrap();
    let mut seen = Vec::new();
    let adopted = meros::adopt(&snapshot, &file, |unit, value| {
        seen.push((unit.as_str().to_owned(), value.clone()));
        Some(Policy::Enforce)
    })
    .unwrap();
    assert!(
        seen.iter().all(|(_, value)| *value == text("1.100.1")),
        "each blocked unit sees the scalar: {seen:?}"
    );
    assert_eq!(
        serialized(&adopted),
        json!({ "scheme": "meros-1", "entries": { "tools.rust": { "owned": hash("\"1.100.1\"") } } })
    );

    applied(declared(adopted));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "[tools]\nrust = { components = [\"clippy\", \"rustfmt\"], version = \"1.100.1\" }\n"
    );
}

#[test]
fn adopt_fails_on_an_unprojectable_value_and_writes_nothing() {
    let file = scratch("adopt-unprojectable").join("a.toml");
    let source = "[env]\nN = nan\n";
    fs::write(&file, source).unwrap();
    let snapshot = meros::read(vec![members(
        &file,
        Declaration::default(),
        Record::default(),
    )])
    .unwrap();

    let adopted: Result<Record, meros::AdoptError> =
        meros::adopt(&snapshot, &file, |_, _| Some(Policy::Enforce));
    assert!(adopted.is_err(), "{adopted:?}");
    assert_eq!(bytes(&file), source.as_bytes());
}

#[test]
fn named_member_is_owned_member_by_member_beside_the_users_keys() {
    let file = scratch("named-member").join("Cargo.toml");
    fs::write(
        &file,
        "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\nlicense = \"MIT\" # the user's\n",
    )
    .unwrap();
    let cargo = || {
        schema([
            ("workspace", Identity::Members),
            ("workspace.package", Identity::Members),
        ])
    };

    let first = applied(target(
        &file,
        Format::Toml,
        cargo(),
        enforce([
            ("workspace.resolver", text("3")),
            ("workspace.package.edition", text("2024")),
        ]),
        Record::default(),
    ));
    for unit in ["workspace.resolver", "workspace.package.edition"] {
        assert_eq!(
            first.outcomes.get(&key(unit)),
            Some(&Outcome::Created),
            "{unit}"
        );
    }
    let written = String::from_utf8(bytes(&file)).unwrap();
    assert!(
        written.contains("license = \"MIT\" # the user's"),
        "{written}"
    );
    assert!(written.contains("edition = \"2024\""), "{written}");

    let retired = applied(target(
        &file,
        Format::Toml,
        cargo(),
        Declaration::default(),
        first.record,
    ));
    for unit in ["workspace.resolver", "workspace.package.edition"] {
        assert_eq!(
            retired.outcomes.get(&key(unit)),
            Some(&Outcome::Removed),
            "{unit}"
        );
    }
    let kept = String::from_utf8(bytes(&file)).unwrap();
    assert!(kept.contains("members = [\"crates/*\"]"), "{kept}");
    assert!(kept.contains("license = \"MIT\" # the user's"), "{kept}");
    assert!(
        !kept.contains("edition") && !kept.contains("resolver"),
        "{kept}"
    );
}

#[test]
fn ac35_tables_emptied_by_removed_units_are_removed_unless_something_else_remains() {
    let file = scratch("ac35").join("a.toml");
    fs::write(&file, "other = 1\n\n[kept]\nuser = true\n").unwrap();
    let created = applied(toml(
        &file,
        enforce([
            ("lints.clippy.pedantic.level", text("warn")),
            ("kept.inner.value", text("x")),
        ]),
        Record::default(),
    ));
    assert!(
        String::from_utf8(bytes(&file))
            .unwrap()
            .contains("[lints.clippy.pedantic]")
    );

    applied(toml(&file, Declaration::default(), created.record));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "other = 1\n\n[kept]\nuser = true\n"
    );
}

#[test]
fn ac36_emptied_table_holding_a_comment_stays() {
    let file = scratch("ac36").join("a.toml");
    fs::write(&file, "other = 1\n").unwrap();
    let created = applied(toml(
        &file,
        enforce([("lints.clippy.todo", text("deny"))]),
        Record::default(),
    ));
    let written = String::from_utf8(bytes(&file)).unwrap();
    fs::write(&file, written.replace("todo", "# the user's note\ntodo")).unwrap();

    applied(toml(&file, Declaration::default(), created.record));
    let after = String::from_utf8(bytes(&file)).unwrap();
    assert!(after.contains("the user's note"), "{after}");
    assert!(!after.contains("todo"), "{after}");
}

fn retracted(
    name: &str,
    format: Format,
    before: &str,
    at: &str,
    edit: impl FnOnce(String) -> String,
) -> (Record, String) {
    let extension = match format {
        Format::Toml => "toml",
        Format::Json => "json",
        Format::Yaml => "yaml",
    };
    let file = scratch(name).join(format!("a.{extension}"));
    fs::write(&file, before).unwrap();
    let created = applied(target(
        &file,
        format,
        Schema::default(),
        enforce([(at, text("x"))]),
        Record::default(),
    ));
    let written = String::from_utf8(bytes(&file)).unwrap();
    fs::write(&file, edit(written)).unwrap();

    let result = applied(target(
        &file,
        format,
        Schema::default(),
        Declaration::default(),
        created.record.clone(),
    ));
    assert_eq!(result.outcomes.get(&key(at)), Some(&Outcome::Removed));
    assert_eq!(result.record, Record::default());
    (created.record, String::from_utf8(bytes(&file)).unwrap())
}

#[test]
fn ac37_emptied_container_with_a_comment_on_its_own_line_stays_with_it() {
    let (_, header) = retracted(
        "ac37-header",
        Format::Toml,
        "other = 1\n",
        "lints.clippy.todo",
        |written| written.replace("[lints.clippy]", "[lints.clippy] # keep sorted"),
    );
    assert_eq!(header, "other = 1\n\n[lints.clippy] # keep sorted\n");

    let (_, inline) = retracted("ac37-inline", Format::Toml, "", "a.b", |_| {
        "a = { b = \"x\" } # note\n".to_owned()
    });
    assert_eq!(inline, "a = {} # note\n");

    let (_, nested) = retracted("ac37-nested", Format::Toml, "", "a.b.c", |_| {
        "[a]\nb = { c = \"x\" } # note\n".to_owned()
    });
    assert_eq!(nested, "[a]\nb = {} # note\n");

    let (_, jsonc) = retracted("ac37-jsonc", Format::Json, "{\"keep\": 1}", "a.b.c", |_| {
        "{\"keep\": 1, \"a\": {\"b\": {\"c\": \"x\"}} // note\n}".to_owned()
    });
    assert_eq!(jsonc, "{\"keep\": 1, \"a\": {} // note\n}");

    let (_, comma) = retracted("ac37-comma", Format::Json, "{\"keep\": 1}", "a.b", |_| {
        "{\n  \"a\": {\"b\": \"x\"}, // note\n  \"keep\": 1\n}\n".to_owned()
    });
    assert_eq!(comma, "{\n  \"a\": {}, // note\n  \"keep\": 1\n}\n");

    let (_, yaml) = retracted("ac37-yaml", Format::Yaml, "keep: 1\n", "a.b", |_| {
        "keep: 1\na: # note\n  b: x\n".to_owned()
    });
    assert_eq!(yaml, "keep: 1\na: {} # note\n");
}

#[test]
fn ac38_emptied_container_written_before_the_tools_first_write_stays() {
    let (record, header) = retracted(
        "ac38-header",
        Format::Toml,
        "[lints]\n",
        "lints.clippy.todo",
        |written| written,
    );
    assert_eq!(serialized(&record)["containers"], json!(["lints.clippy"]));
    assert_eq!(header, "[lints]\n");

    let cases = [
        ("ac38-inline", Format::Toml, "a = {}\n", "a.b"),
        ("ac38-json", Format::Json, "{\"deps\": {}}", "deps.x"),
        ("ac38-yaml", Format::Yaml, "deps: {}\n", "deps.x"),
    ];
    for (name, format, before, at) in cases {
        let (record, after) = retracted(name, format, before, at, |written| written);
        assert!(record.containers.is_empty(), "{name}: {record:?}");
        assert_eq!(after, before, "{name}");
    }
}

#[test]
fn ac39_emptied_container_the_tool_created_is_removed_with_its_last_owned_value() {
    let cases = [
        ("ac39-toml", Format::Toml, "keep = 1\n"),
        ("ac39-json", Format::Json, "{\"keep\": 1}"),
        ("ac39-yaml", Format::Yaml, "keep: 1\n"),
    ];
    for (name, format, before) in cases {
        let (record, after) = retracted(name, format, before, "deps.x", |written| written);
        assert_eq!(serialized(&record)["containers"], json!(["deps"]), "{name}");
        assert_eq!(after, before, "{name}");
    }
}

#[test]
fn ac40_a_parent_table_created_for_a_nested_one_writes_no_header_of_its_own() {
    let file = scratch("ac40").join("a.toml");
    fs::write(&file, "[package]\nname = \"a\"\n").unwrap();
    applied(toml(
        &file,
        enforce([
            ("profile.dist.inherits", text("release")),
            ("profile.dist.lto", text("thin")),
        ]),
        Record::default(),
    ));
    let written = String::from_utf8(bytes(&file)).unwrap();
    assert!(!written.contains("[profile]\n"), "{written}");
    assert!(written.contains("[profile.dist]\n"), "{written}");
}

#[test]
fn ac41_a_forced_empty_map_over_a_table_without_header_writes_the_header() {
    let file = scratch("ac41").join("a.toml");
    fs::write(&file, "[package]\nname = \"a\"\n").unwrap();
    applied(toml(
        &file,
        enforce([("profile.dist.lto", text("thin"))]),
        Record::default(),
    ));

    let plan = planned(
        vec![toml(
            &file,
            enforce([("profile", map([]))]),
            Record::default(),
        )],
        &Force::On,
    );
    let result = meros::apply(plan).unwrap().targets.remove(0);
    assert_eq!(
        result.outcomes.get(&key("profile")),
        Some(&Outcome::Forced(ValueCause::ForeignEdit))
    );
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "[package]\nname = \"a\"\n\n[profile]\n"
    );
}

#[test]
fn ac42_new_set_elements_keep_their_declared_order_after_the_held_ones() {
    let file = scratch("ac42").join("a.toml");
    let run = || {
        schema([
            ("run", Identity::Set),
            ("deps", Identity::Keyed("name".to_owned())),
        ])
    };
    applied(target(
        &file,
        Format::Toml,
        run(),
        enforce([
            ("run", list([text("zeta"), text("alpha"), text("mid")])),
            (
                "deps",
                list([
                    map([("name", text("serde"))]),
                    map([("name", text("anyhow"))]),
                ]),
            ),
        ]),
        Record::default(),
    ));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "run = [\"zeta\", \"alpha\", \"mid\"]\n\n[[deps]]\nname = \"serde\"\n\n[[deps]]\nname = \"anyhow\"\n"
    );

    fs::write(&file, "run = [\"own\", \"zeta\"]\n").unwrap();
    applied(target(
        &file,
        Format::Toml,
        schema([("run", Identity::Set)]),
        enforce([("run", list([text("zeta"), text("beta"), text("alpha")]))]),
        Record::default(),
    ));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "run = [\"own\", \"zeta\", \"beta\", \"alpha\"]\n"
    );
}

#[test]
fn ac43_a_value_the_tool_wrote_changes_shape_between_list_and_scalar() {
    let file = scratch("ac43").join("a.toml");
    let set = || schema([("run", Identity::Set)]);
    let listed = || enforce([("run", list([text("build"), text("check")]))]);
    let joined = || enforce([("run", text("build && check"))]);

    let first = applied(target(
        &file,
        Format::Toml,
        set(),
        listed(),
        Record::default(),
    ));
    let scalar = applied(target(
        &file,
        Format::Toml,
        Schema::default(),
        joined(),
        first.record,
    ));
    assert_eq!(scalar.outcomes.get(&key("run")), Some(&Outcome::Replaced));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "run = \"build && check\"\n"
    );

    let back = applied(target(&file, Format::Toml, set(), listed(), scalar.record));
    assert_eq!(
        back.outcomes.get(&key("run[=\"build\"]")),
        Some(&Outcome::Created)
    );
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "run = [\"build\", \"check\"]\n"
    );

    applied(target(
        &file,
        Format::Toml,
        set(),
        Declaration::default(),
        back.record,
    ));
    assert_eq!(String::from_utf8(bytes(&file)).unwrap(), "");
}

#[test]
fn ac44_a_shape_change_conflicts_once_someone_else_edited_the_value() {
    let file = scratch("ac44").join("a.toml");
    let set = || schema([("run", Identity::Set)]);
    let listed = || enforce([("run", list([text("build"), text("check")]))]);
    let joined = || enforce([("run", text("build && check"))]);
    let foreign = Outcome::Conflict(Conflict {
        unit: key("run"),
        cause: Cause::Value(ValueCause::ForeignEdit),
    });

    let first = applied(target(
        &file,
        Format::Toml,
        set(),
        listed(),
        Record::default(),
    ));
    fs::write(&file, "run = [\"build\", \"check\", \"own\"]\n").unwrap();
    let plan = planned(
        vec![target(
            &file,
            Format::Toml,
            Schema::default(),
            joined(),
            first.record,
        )],
        &Force::Off,
    );
    assert_eq!(outcomes(&plan).get(&key("run")), Some(&foreign));

    fs::write(&file, "run = \"build && check\"\n").unwrap();
    let scalar = applied(target(
        &file,
        Format::Toml,
        Schema::default(),
        joined(),
        Record::default(),
    ));
    assert!(
        scalar.record.entries.is_empty(),
        "an equal held value stays the project's"
    );
    let plan = planned(
        vec![target(&file, Format::Toml, set(), listed(), scalar.record)],
        &Force::Off,
    );
    assert_eq!(
        outcomes(&plan).get(&key("run[=\"build\"]")),
        Some(&Outcome::Conflict(Conflict {
            unit: key("run[=\"build\"]"),
            cause: Cause::WrongContainerKind,
        }))
    );
}

#[test]
fn ac45_a_yaml_value_the_tool_owns_keeps_the_comments_inside_it_when_replaced() {
    let file = scratch("ac45").join("ci.yml");
    let steps = |sha: &str| {
        enforce([(
            "jobs.gate.steps",
            list([
                map([("uses", text(&format!("actions/checkout@{sha}")))]),
                map([("run", text("mise run check"))]),
            ]),
        )])
    };
    let first = applied(yaml(&file, steps("aaa"), Record::default()));
    let written = String::from_utf8(bytes(&file)).unwrap();
    fs::write(
        &file,
        written.replace("actions/checkout@aaa", "actions/checkout@aaa # v4.2.0"),
    )
    .unwrap();

    let second = applied(yaml(&file, steps("bbb"), first.record));
    assert_eq!(
        second.outcomes.get(&key("jobs.gate.steps")),
        Some(&Outcome::Replaced)
    );
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "jobs:\n  gate:\n    steps:\n      - uses: actions/checkout@bbb # v4.2.0\n      - run: \"mise run check\"\n"
    );
}

fn noted(at: &str, value: Value, comments: &[(&[Within], Slot, &str)]) -> Declaration {
    noted_as(at, value, Policy::Enforce, comments)
}

fn noted_as(
    at: &str,
    value: Value,
    policy: Policy,
    comments: &[(&[Within], Slot, &str)],
) -> Declaration {
    [(
        path(at),
        Declared {
            value,
            policy,
            comments: comments
                .iter()
                .map(|(within, slot, text)| Comment {
                    within: within.to_vec(),
                    slot: *slot,
                    text: (*text).to_owned(),
                })
                .collect(),
        },
    )]
    .into_iter()
    .collect()
}

#[test]
fn ac46_the_tool_owns_the_comments_it_writes_beside_its_values() {
    let file = scratch("ac46").join("ci.yml");
    let uses = [Within::Index(0), Within::Key("uses".to_owned())];
    let steps = |sha: &str, version: &str| {
        yaml(
            &file,
            noted(
                "jobs.gate.steps",
                list([map([("uses", text(&format!("actions/checkout@{sha}")))])]),
                &[
                    (&uses, Slot::Trailing, version),
                    (&[Within::Index(0)], Slot::Above, "check out"),
                ],
            ),
            Record::default(),
        )
    };
    let with = |mut target: Target, record: &Record| {
        target.record = record.clone();
        target
    };
    let read = || String::from_utf8(bytes(&file)).unwrap();

    let first = applied(steps("aaa", "v1"));
    assert_eq!(
        read(),
        "jobs:\n  gate:\n    steps:\n      # check out\n      - uses: actions/checkout@aaa # v1\n"
    );
    assert_eq!(first.record.comments[&key("jobs.gate.steps")].len(), 2);
    let stored = serde_json::to_value(&first.record).unwrap();
    assert_eq!(
        stored["comments"]["jobs.gate.steps"][0],
        json!({ "within": [0], "slot": "above", "text": "check out" })
    );
    assert_eq!(
        serde_json::from_value::<Record>(stored).unwrap(),
        first.record
    );

    let again = planned(vec![with(steps("aaa", "v1"), &first.record)], &Force::Off);
    assert_eq!(again.documents().count(), 0, "held comments write nothing");

    let bumped = applied(with(steps("bbb", "v2"), &first.record));
    assert_eq!(
        read(),
        "jobs:\n  gate:\n    steps:\n      # check out\n      - uses: actions/checkout@bbb # v2\n"
    );

    let relabeled = applied(with(steps("bbb", "v2.0.1"), &bumped.record));
    assert_eq!(
        read(),
        "jobs:\n  gate:\n    steps:\n      # check out\n      - uses: actions/checkout@bbb # v2.0.1\n",
        "a comment-only change writes"
    );

    applied(target(
        &file,
        Format::Yaml,
        Schema::default(),
        Declaration::default(),
        relabeled.record,
    ));
    assert_eq!(
        read(),
        "{}\n",
        "a retraction leaves none of the tool's comments"
    );
}

#[test]
fn ac47_a_comment_someone_took_out_or_wrote_stays_theirs() {
    let file = scratch("ac47").join("ci.yml");
    let declared = |record: Record| {
        yaml(
            &file,
            noted(
                "steps",
                list([text("build"), text("test")]),
                &[(&[Within::Index(1)], Slot::Trailing, "slow")],
            ),
            record,
        )
    };
    let read = || String::from_utf8(bytes(&file)).unwrap();
    let first = applied(declared(Record::default()));
    assert_eq!(read(), "steps:\n  - build\n  - test # slow\n");

    fs::write(&file, "steps:\n  - build\n  - test\n").unwrap();
    let second = applied(declared(first.record));
    assert_eq!(
        read(),
        "steps:\n  - build\n  - test\n",
        "taken out stays out"
    );
    let third = applied(declared(second.record));
    assert_eq!(read(), "steps:\n  - build\n  - test\n");

    fs::write(&file, "steps:\n  - build # mine\n  - test # theirs\n").unwrap();
    let fourth = applied(declared(Record::default()));
    assert_eq!(read(), "steps:\n  - build # mine\n  - test # theirs\n");
    assert!(fourth.record.comments.is_empty(), "{:?}", fourth.record);
    drop(third);

    fs::write(&file, "steps:\n  - build\n  - test # slow\n").unwrap();
    let plan = planned(vec![declared(Record::default())], &Force::Off);
    assert_eq!(
        plan.documents().count(),
        0,
        "a held comment is not written again"
    );
    let applied = meros::apply(plan).unwrap().targets.remove(0);
    assert!(
        applied.record.comments.is_empty(),
        "a held comment stays theirs: {:?}",
        applied.record
    );
}

#[test]
fn ac50_an_adopted_value_takes_the_declared_comment_ending_its_line() {
    let file = scratch("ac50").join("ci.yml");
    fs::write(
        &file,
        "steps:\n  - uses: mise@111 # v5.3.0\n  - uses: checkout@aaa # v4\n  - run: build # mine\n",
    )
    .unwrap();
    let declared = |record: Record| {
        yaml(
            &file,
            noted(
                "steps",
                list([
                    map([("uses", text("mise@222"))]),
                    map([("uses", text("checkout@aaa"))]),
                    map([("run", text("build"))]),
                ]),
                &[
                    (
                        &[Within::Index(0), Within::Key("uses".to_owned())],
                        Slot::Trailing,
                        "v5.4.0",
                    ),
                    (
                        &[Within::Index(1), Within::Key("uses".to_owned())],
                        Slot::Trailing,
                        "v4",
                    ),
                ],
            ),
            record,
        )
    };
    let snapshot = meros::read(vec![declared(Record::default())]).unwrap();
    let adopted = meros::adopt(&snapshot, &file, |_, _| Some(Policy::Enforce)).unwrap();

    let synced = applied(declared(adopted));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "steps:\n  - uses: mise@222 # v5.4.0\n  - uses: checkout@aaa # v4\n  - run: build # mine\n"
    );
    assert_eq!(synced.record.comments[&key("steps")].len(), 2);
}

#[test]
fn ac48_jsonc_values_get_line_comments_where_their_line_takes_one() {
    let file = scratch("ac48").join("settings.json");
    fs::write(&file, "{\n  \"keep\": true\n}\n").unwrap();
    let first = applied(target(
        &file,
        Format::Json,
        Schema::default(),
        noted(
            "editor",
            map([("tab", Value::Integer(2))]),
            &[
                (&[Within::Key("tab".to_owned())], Slot::Trailing, "two"),
                (&[Within::Key("tab".to_owned())], Slot::Above, "indent"),
            ],
        ),
        Record::default(),
    ));
    let written = String::from_utf8(bytes(&file)).unwrap();
    assert!(written.contains("// indent\n"), "{written}");
    assert!(written.contains("\"tab\": 2 // two"), "{written}");
    assert_eq!(
        first.record.comments.get(&key("editor")).map(Vec::len),
        Some(2),
        "{written}\n{:?}",
        first.record
    );
}

#[test]
fn ac49_toml_values_get_their_comments_and_keep_the_project_s() {
    let file = scratch("ac49").join("Cargo.toml");
    fs::write(&file, "[package]\nname = \"a\"\n").unwrap();
    let lints = |level: &str, why: &str, record: Record| {
        toml(
            &file,
            noted(
                "lints.rust",
                map([("unsafe_code", text(level))]),
                &[
                    (
                        &[Within::Key("unsafe_code".to_owned())],
                        Slot::Trailing,
                        why,
                    ),
                    (
                        &[Within::Key("unsafe_code".to_owned())],
                        Slot::Above,
                        "safety",
                    ),
                ],
            ),
            record,
        )
    };
    let read = || String::from_utf8(bytes(&file)).unwrap();

    let first = applied(lints("forbid", "see SECURITY.md", Record::default()));
    assert_eq!(
        read(),
        "[package]\nname = \"a\"\n\n[lints.rust]\n# safety\nunsafe_code = \"forbid\" # see SECURITY.md\n"
    );

    fs::write(&file, read().replace("# safety\n", "# safety\n# ours\n")).unwrap();
    let second = applied(lints("deny", "audited", first.record));
    assert_eq!(
        read(),
        "[package]\nname = \"a\"\n\n[lints.rust]\n# ours\n# safety\nunsafe_code = \"deny\" # audited\n"
    );

    let retract = || toml(&file, Declaration::default(), second.record.clone());
    assert_eq!(
        planned(vec![retract()], &Force::Off)
            .conflicts()
            .cloned()
            .collect::<Vec<_>>(),
        [Conflict {
            unit: key("lints.rust"),
            cause: Cause::Value(ValueCause::InnerComment),
        }],
        "the project's comment holds the table"
    );
    fs::write(&file, read().replace("# ours\n", "")).unwrap();
    applied(retract());
    assert_eq!(
        read(),
        "[package]\nname = \"a\"\n",
        "the tool's comments go with it"
    );
}

#[test]
fn ac51_a_user_comment_a_declaration_later_matches_stays_theirs() {
    let dir = scratch("ac51");
    for (slot, user, bumped, dropped) in [
        (
            Slot::Trailing,
            "steps:\n  - aaa # pinned\n",
            "steps:\n  - bbb # pinned\n",
            "steps:\n  - ccc # pinned\n",
        ),
        (
            Slot::Above,
            "steps:\n  # pinned\n  - aaa\n",
            "steps:\n  # pinned\n  - bbb\n",
            "steps:\n  # pinned\n  - ccc\n",
        ),
    ] {
        let file = dir.join(format!("{slot:?}.yml"));
        let declared = |sha: &str, slot: Option<Slot>, record: Record| {
            let comments: Vec<(&[Within], Slot, &str)> = slot
                .map(|slot| (&[Within::Index(0)][..], slot, "pinned"))
                .into_iter()
                .collect();
            yaml(&file, noted("steps", list([text(sha)]), &comments), record)
        };
        let read = || String::from_utf8(bytes(&file)).unwrap();
        let first = applied(declared("aaa", None, Record::default()));
        fs::write(&file, user).unwrap();
        let second = applied(declared("bbb", Some(slot), first.record));
        assert_eq!(
            read(),
            bumped,
            "the held comment is neither taken nor written again"
        );
        assert!(second.record.comments.is_empty(), "{:?}", second.record);
        let third = applied(declared("ccc", None, second.record));
        assert_eq!(read(), dropped, "a dropped declaration leaves it");
        assert!(third.record.comments.is_empty(), "{:?}", third.record);
    }
}

fn checkout(
    file: &std::path::Path,
    sha: &str,
    above: &str,
    version: &str,
    record: Record,
) -> Target {
    let uses = [Within::Index(0), Within::Key("uses".to_owned())];
    yaml(
        file,
        noted(
            "steps",
            list([map([("uses", text(&format!("checkout@{sha}")))])]),
            &[
                (&uses, Slot::Trailing, version),
                (&[Within::Index(0)], Slot::Above, above),
            ],
        ),
        record,
    )
}

#[test]
fn ac52_adopting_takes_over_the_declared_comments_above_a_value() {
    let file = scratch("ac52").join("ci.yml");
    fs::write(
        &file,
        "steps:\n  # check out\n  - uses: checkout@aaa # v1\n",
    )
    .unwrap();
    let read = || String::from_utf8(bytes(&file)).unwrap();
    let snapshot = meros::read(vec![checkout(
        &file,
        "aaa",
        "check out",
        "v1",
        Record::default(),
    )])
    .unwrap();
    let adopted = meros::adopt(&snapshot, &file, |_, _| Some(Policy::Enforce)).unwrap();
    assert_eq!(adopted.comments[&key("steps")].len(), 2, "{adopted:?}");

    let changed = applied(checkout(&file, "bbb", "checkout", "v2", adopted));
    assert_eq!(
        read(),
        "steps:\n  # checkout\n  - uses: checkout@bbb # v2\n"
    );
    let plan = planned(
        vec![checkout(&file, "bbb", "checkout", "v2", changed.record)],
        &Force::Off,
    );
    assert_eq!(plan.documents().count(), 0, "it converges");
}

#[test]
fn ac53_adopting_leaves_a_comment_above_that_differs_from_the_declared_one() {
    let file = scratch("ac53").join("ci.yml");
    fs::write(
        &file,
        "steps:\n  # check out\n  - uses: checkout@aaa # v1\n",
    )
    .unwrap();
    let snapshot = meros::read(vec![checkout(
        &file,
        "bbb",
        "checkout",
        "v2",
        Record::default(),
    )])
    .unwrap();
    let adopted = meros::adopt(&snapshot, &file, |_, _| Some(Policy::Enforce)).unwrap();
    let changed = applied(checkout(&file, "bbb", "checkout", "v2", adopted));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "steps:\n  # check out\n  # checkout\n  - uses: checkout@bbb # v2\n",
        "the user's comment stays theirs and the declared one goes above it"
    );
    let plan = planned(
        vec![checkout(&file, "bbb", "checkout", "v2", changed.record)],
        &Force::Off,
    );
    assert_eq!(plan.documents().count(), 0);
}

#[test]
fn ac54_a_create_only_unit_keeps_its_comment_records_until_released() {
    let file = scratch("ac54").join("c.toml");
    let seed = |comment: &str, record: Record| {
        toml(
            &file,
            noted_as(
                "a",
                text("x"),
                Policy::CreateOnly,
                &[(&[], Slot::Trailing, comment)],
            ),
            record,
        )
    };
    let read = || String::from_utf8(bytes(&file)).unwrap();
    let seeded_comment = vec![Comment {
        within: Vec::new(),
        slot: Slot::Trailing,
        text: "seed".to_owned(),
    }];

    fs::write(&file, "a = \"user\"\n").unwrap();
    let foreign = applied(seed("seed", Record::default()));
    assert_eq!(read(), "a = \"user\"\n", "a foreign value gets no comment");
    assert!(foreign.record.comments.is_empty());

    fs::write(&file, "").unwrap();
    let seeded = applied(seed("seed", Record::default()));
    assert_eq!(read(), "a = \"x\" # seed\n");
    assert_eq!(seeded.record.comments[&key("a")], seeded_comment);

    let relabeled = applied(seed("seed2", seeded.record));
    assert_eq!(
        read(),
        "a = \"x\" # seed\n",
        "a seeded comment is not relabeled"
    );
    assert_eq!(relabeled.record.comments[&key("a")], seeded_comment);

    fs::write(&file, read().replace("\"x\"", "\"mine\"")).unwrap();
    let edited = applied(seed("seed2", relabeled.record));
    assert_eq!(edited.record.comments[&key("a")], seeded_comment);

    let released = applied(toml(&file, Declaration::default(), edited.record));
    assert_eq!(
        read(),
        "a = \"mine\" # seed\n",
        "a release leaves the comment"
    );
    assert!(released.record.comments.is_empty());
    assert!(released.record.entries.is_empty());
}

#[test]
fn ac55_forcing_a_foreign_value_keeps_the_comment_it_holds() {
    let file = scratch("ac55").join("c.toml");
    let declared = |comments: &[(&[Within], Slot, &str)], record: Record| {
        toml(&file, noted("a", text("x"), comments), record)
    };
    fs::write(&file, "a = \"user\" # why\n").unwrap();
    let plan = planned(
        vec![declared(&[(&[], Slot::Trailing, "why")], Record::default())],
        &Force::On,
    );
    assert_eq!(
        outcomes(&plan),
        BTreeMap::from([(key("a"), Outcome::Forced(ValueCause::ForeignEdit))])
    );
    let forced = meros::apply(plan).unwrap().targets.remove(0);
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "a = \"x\" # why\n"
    );
    assert!(forced.record.comments.is_empty(), "{:?}", forced.record);

    applied(declared(&[], forced.record));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "a = \"x\" # why\n",
        "the user's comment outlives its declaration"
    );
}

#[test]
fn ac56_a_unit_the_user_set_to_the_declared_value_drops_the_comment_records() {
    let file = scratch("ac56").join("c.toml");
    let declared = |value: &str, comment: &str, record: Record| {
        toml(
            &file,
            noted("a", text(value), &[(&[], Slot::Trailing, comment)]),
            record,
        )
    };
    let first = applied(declared("x", "tool", Record::default()));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "a = \"x\" # tool\n"
    );
    fs::write(&file, "a = \"y\" # tool\n").unwrap();
    let second = applied(declared("y", "tool2", first.record));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "a = \"y\" # tool\n"
    );
    assert!(second.record.entries.is_empty());
    assert!(second.record.comments.is_empty());
}

#[test]
fn ac57_removing_an_owned_toml_value_moves_the_comment_ending_its_line() {
    let file = scratch("ac57").join("c.toml");
    let first = applied(toml(&file, enforce([("a", text("x"))]), Record::default()));
    fs::write(&file, "a = \"x\" # keep me, says the user\nb = 1\n").unwrap();
    let plan = planned(
        vec![toml(&file, Declaration::default(), first.record)],
        &Force::Off,
    );
    assert_eq!(
        outcomes(&plan),
        BTreeMap::from([(key("a"), Outcome::Removed)])
    );
    meros::apply(plan).unwrap();
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "# keep me, says the user\nb = 1\n"
    );
}

#[test]
fn ac58_replacing_an_array_of_tables_by_an_empty_list_moves_its_comments() {
    let file = scratch("ac58").join("c.toml");
    fs::write(
        &file,
        "x = 1\n\n[[servers]] # ours\nname = \"a\"\n\n[[servers]]\nname = \"b\" # pinned\n",
    )
    .unwrap();
    let declared =
        |servers: Value, record: Record| toml(&file, enforce([("servers", servers)]), record);
    let held = list([map([("name", text("a"))]), map([("name", text("b"))])]);
    let snapshot = meros::read(vec![declared(held, Record::default())]).unwrap();
    let adopted = meros::adopt(&snapshot, &file, |_, _| Some(Policy::Enforce)).unwrap();
    let plan = planned(vec![declared(list([]), adopted)], &Force::Off);
    assert_eq!(outcomes(&plan)[&key("servers")], Outcome::Replaced);
    meros::apply(plan).unwrap();
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "x = 1\n# ours\n# pinned\nservers = []\n"
    );
}

#[test]
fn ac59_removing_the_last_jsonc_member_keeps_the_comment_on_its_line() {
    let file = scratch("ac59").join("settings.json");
    let declared = |declaration: Declaration, record: Record| {
        target(&file, Format::Json, Schema::default(), declaration, record)
    };
    fs::write(&file, "{\n  \"keep\": true\n}\n").unwrap();
    let first = applied(declared(
        enforce([("tab", Value::Integer(2))]),
        Record::default(),
    ));
    let written = String::from_utf8(bytes(&file)).unwrap();
    fs::write(&file, written.replace("\"tab\": 2", "\"tab\": 2 // mine")).unwrap();
    applied(declared(Declaration::default(), first.record));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "{\n  \"keep\": true\n  // mine\n}\n"
    );
}

#[test]
fn ac60_a_comment_that_cannot_be_placed_writes_nothing_on_the_next_run() {
    let file = scratch("ac60").join("c.toml");
    let declared = |record: Record| {
        toml(
            &file,
            noted(
                "run",
                list([text("a"), text("b")]),
                &[(&[Within::Index(1)], Slot::Trailing, "slow")],
            ),
            record,
        )
    };
    let first = applied(declared(Record::default()));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "run = [\"a\", \"b\"]\n"
    );
    let again = planned(vec![declared(first.record)], &Force::Off);
    assert_eq!(again.documents().count(), 0);
}

#[test]
fn ac61_comments_land_on_the_first_run_of_a_shape_change_or_a_nested_create() {
    let dir = scratch("ac61");
    let file = dir.join("ci.yml");
    let declared = |schema: Schema, value: Value, record: Record| {
        target(
            &file,
            Format::Yaml,
            schema,
            noted(
                "run",
                value,
                &[(&[Within::Index(1)], Slot::Trailing, "slow")],
            ),
            record,
        )
    };
    let set = || schema([("run", Identity::Set)]);
    let first = applied(target(
        &file,
        Format::Yaml,
        Schema::default(),
        enforce([("run", text("build && check"))]),
        Record::default(),
    ));
    let listed = || list([text("build"), text("check")]);
    let reshaped = applied(declared(set(), listed(), first.record));
    assert_eq!(
        reshaped.outcomes.get(&key("run[=\"check\"]")),
        Some(&Outcome::Created)
    );
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "run:\n  - build\n  - check # slow\n"
    );
    let again = planned(
        vec![declared(set(), listed(), reshaped.record)],
        &Force::Off,
    );
    assert_eq!(again.documents().count(), 0);

    let file = dir.join("hooks.yml");
    let repos = |record: Record| {
        target(
            &file,
            Format::Yaml,
            schema([
                ("repos", Identity::Keyed("id".to_owned())),
                ("repos[].args", Identity::Set),
            ]),
            noted(
                "repos",
                list([map([("id", text("ruff")), ("args", list([text("--fix")]))])]),
                &[(
                    &[
                        Within::Index(0),
                        Within::Key("args".to_owned()),
                        Within::Index(0),
                    ],
                    Slot::Trailing,
                    "autofix",
                )],
            ),
            record,
        )
    };
    let created = applied(repos(Record::default()));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "repos:\n  - args:\n      - \"--fix\" # autofix\n    id: ruff\n"
    );
    let again = planned(vec![repos(created.record)], &Force::Off);
    assert_eq!(again.documents().count(), 0);
}

#[test]
fn ac62_an_owned_change_in_a_workflow_keeps_the_text_of_untouched_scalars() {
    let file = scratch("ac62").join("ci.yml");
    let workflow = "on: push\njobs:\n  test:\n    runs-on: 'ubuntu-latest'\n    steps:\n    - uses: actions/checkout@aaa # v4\n    - run: |\n        cargo test\n        cargo clippy\n";
    fs::write(&file, workflow).unwrap();
    let declared = |sha: &str, record: Record| {
        yaml(
            &file,
            enforce([(
                "jobs.test.steps",
                list([
                    map([("uses", text(&format!("actions/checkout@{sha}")))]),
                    map([("run", text("cargo test\ncargo clippy\n"))]),
                ]),
            )]),
            record,
        )
    };
    let snapshot = meros::read(vec![declared("aaa", Record::default())]).unwrap();
    let adopted = meros::adopt(&snapshot, &file, |_, _| Some(Policy::Enforce)).unwrap();
    applied(declared("bbb", adopted));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "on: push\njobs:\n  test:\n    runs-on: 'ubuntu-latest'\n    steps:\n      - uses: actions/checkout@bbb # v4\n      - run: |\n          cargo test\n          cargo clippy\n"
    );
}

#[test]
fn ac63_a_toml_value_reshaped_into_an_inline_table_takes_no_comments() {
    for (name, within, slot) in [
        ("ac63-trailing", "a", Slot::Trailing),
        ("ac63-above", "b", Slot::Above),
    ] {
        let file = scratch(name).join("c.toml");
        let first = applied(toml(
            &file,
            enforce([("tool", text("x"))]),
            Record::default(),
        ));
        let declared = |record: Record| {
            target(
                &file,
                Format::Toml,
                schema([("tool", Identity::Members)]),
                noted(
                    "tool",
                    map([("a", Value::Integer(1)), ("b", Value::Integer(2))]),
                    &[(&[Within::Key(within.to_owned())], slot, "why")],
                ),
                record,
            )
        };
        let reshaped = applied(declared(first.record));
        let written = String::from_utf8(bytes(&file)).unwrap();
        assert_eq!(written, "tool = { a = 1, b = 2 }\n", "{slot:?}");
        let again = planned(vec![declared(reshaped.record)], &Force::Off);
        assert_eq!(again.documents().count(), 0, "{slot:?}");
    }
}

#[test]
fn ac64_a_seeded_value_switched_to_enforce_has_its_comments_planned() {
    let file = scratch("ac64").join("c.toml");
    let declared = |value: &str, policy: Policy, comment: &str, record: Record| {
        toml(
            &file,
            noted_as("a", text(value), policy, &[(&[], Slot::Trailing, comment)]),
            record,
        )
    };
    let seeded = applied(declared("x", Policy::CreateOnly, "seed", Record::default()));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "a = \"x\" # seed\n"
    );
    let enforced = applied(declared("y", Policy::Enforce, "v2", seeded.record));
    assert_eq!(String::from_utf8(bytes(&file)).unwrap(), "a = \"y\" # v2\n");
    let again = planned(
        vec![declared("y", Policy::Enforce, "v2", enforced.record)],
        &Force::Off,
    );
    assert_eq!(again.documents().count(), 0);

    let file = scratch("ac64").join("ci.yml");
    let steps = |value: Value, policy: Policy, comments: &[(&[Within], Slot, &str)], record| {
        yaml(&file, noted_as("steps", value, policy, comments), record)
    };
    let seeded = applied(steps(
        list([text("a"), text("b")]),
        Policy::CreateOnly,
        &[(&[Within::Index(1)], Slot::Trailing, "slow")],
        Record::default(),
    ));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "steps:\n  - a\n  - b # slow\n"
    );
    let enforced = applied(steps(
        list([text("a")]),
        Policy::Enforce,
        &[],
        seeded.record,
    ));
    assert_eq!(String::from_utf8(bytes(&file)).unwrap(), "steps:\n  - a\n");
    assert!(enforced.record.comments.is_empty(), "{:?}", enforced.record);
}

#[test]
fn ac65_removing_a_toml_table_moves_the_comment_ending_its_header() {
    let file = scratch("ac65").join("c.toml");
    let tables = |declaration: Declaration, record: Record| {
        target(
            &file,
            Format::Toml,
            schema([("repos", Identity::Keyed("id".to_owned()))]),
            declaration,
            record,
        )
    };
    let declared = || {
        enforce([
            ("t", map([("k", Value::Integer(1))])),
            ("repos", list([map([("id", text("a"))])])),
        ])
    };
    let first = applied(tables(declared(), Record::default()));
    let written = String::from_utf8(bytes(&file)).unwrap();
    assert_eq!(written, "[t]\nk = 1\n\n[[repos]]\nid = \"a\"\n");
    fs::write(
        &file,
        format!(
            "x = 0\n{}",
            written
                .replace("[t]", "[t] # keep t")
                .replace("[[repos]]", "[[repos]] # keep repos")
        ),
    )
    .unwrap();
    let removed = applied(tables(Declaration::default(), first.record));
    assert_eq!(
        removed.outcomes.values().collect::<Vec<_>>(),
        [&Outcome::Removed, &Outcome::Removed]
    );
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "x = 0\n# keep t\n\n# keep repos\n"
    );
}

#[test]
fn ac66_a_user_comment_that_moves_with_its_element_stays_theirs() {
    let file = scratch("ac66").join("ci.yml");
    let declared = |value: Value, comments: &[(&[Within], Slot, &str)], record: Record| {
        yaml(&file, noted("steps", value, comments), record)
    };
    let first = applied(declared(
        list([text("a"), text("b")]),
        &[],
        Record::default(),
    ));
    fs::write(&file, "steps:\n  # pinned\n  - a\n  - b\n").unwrap();
    let pinned: &[(&[Within], Slot, &str)] = &[(&[Within::Index(1)], Slot::Above, "pinned")];
    let inserted = applied(declared(
        list([text("x"), text("a"), text("b")]),
        pinned,
        first.record,
    ));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "steps:\n  - x\n  # pinned\n  - a\n  - b\n"
    );
    assert!(inserted.record.comments.is_empty(), "{:?}", inserted.record);
}

#[test]
fn ac67_a_large_yaml_file_reads_in_linear_time() {
    let file = scratch("ac67").join("big.yml");
    let mut text = String::from("items:\n");
    for index in 0..25_000 {
        let _ = writeln!(
            text,
            "  - name: 'größe {index}' # ünïcode\n    run: |\n      step {index}"
        );
    }
    fs::write(&file, &text).unwrap();
    let started = std::time::Instant::now();
    meros::read(vec![yaml(&file, Declaration::default(), Record::default())]).unwrap();
    let elapsed = started.elapsed();
    println!("{} bytes in {elapsed:?}", text.len());
    assert!(elapsed < std::time::Duration::from_secs(5), "{elapsed:?}");
}

#[test]
fn ac68_removing_a_jsonc_member_keeps_a_comment_before_its_comma() {
    let file = scratch("ac68").join("settings.json");
    let declared = |declaration: Declaration, record: Record| {
        target(&file, Format::Json, Schema::default(), declaration, record)
    };
    fs::write(&file, "{\"b\": 2}\n").unwrap();
    let first = applied(declared(
        enforce([("a", Value::Integer(1))]),
        Record::default(),
    ));
    fs::write(&file, "{\"a\": 1 /* why */, \"b\": 2}\n").unwrap();
    applied(declared(Declaration::default(), first.record));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "{/* why */ \"b\": 2}\n"
    );
}

#[test]
fn ac69_a_user_comment_a_value_edit_carries_into_a_declared_slot_stays_theirs() {
    let file = scratch("ac69").join("ci.yml");
    let declared = |comments: &[(&[Within], Slot, &str)], record: Record| {
        yaml(
            &file,
            noted("steps", list([text("x"), text("a"), text("b")]), comments),
            record,
        )
    };
    let first = applied(yaml(
        &file,
        noted("steps", list([text("a"), text("b")]), &[]),
        Record::default(),
    ));
    fs::write(&file, "steps:\n  #pinned\n  - a\n  - b\n").unwrap();
    let inserted = applied(declared(
        &[(&[Within::Index(1)], Slot::Above, "pinned")],
        first.record,
    ));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "steps:\n  - x\n  #pinned\n  - a\n  - b\n"
    );
    assert!(inserted.record.comments.is_empty(), "{:?}", inserted.record);
    let changed = applied(declared(
        &[(&[Within::Index(1)], Slot::Above, "other")],
        inserted.record,
    ));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "steps:\n  - x\n  #pinned\n  # other\n  - a\n  - b\n"
    );
    assert_eq!(changed.record.comments[&key("steps")].len(), 1);

    let file = scratch("ac69").join("c.toml");
    let table = |value: Value, comments: &[(&[Within], Slot, &str)], record: Record| {
        toml(&file, noted("t", value, comments), record)
    };
    let first = applied(table(
        map([("a", Value::Integer(1)), ("b", Value::Integer(2))]),
        &[],
        Record::default(),
    ));
    fs::write(&file, "[t]\n# X\na = 1\nb = 2\n").unwrap();
    let b = [Within::Key("b".to_owned())];
    let on_b = |text| [(&b[..], Slot::Above, text)];
    let merged = applied(table(
        map([("b", Value::Integer(2))]),
        &on_b("X"),
        first.record,
    ));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "[t]\n# X\nb = 2\n"
    );
    assert!(merged.record.comments.is_empty(), "{:?}", merged.record);
    applied(table(
        map([("b", Value::Integer(2))]),
        &on_b("Y"),
        merged.record,
    ));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "[t]\n# X\n# Y\nb = 2\n"
    );
}

#[test]
fn ac70_a_user_comment_a_removal_moves_into_a_declared_slot_stays_theirs() {
    for (format, name, user, expected) in [
        (Format::Yaml, "c.yml", "# X\na: 1\nb: 2\n", "# X\nb: 2\n"),
        (
            Format::Toml,
            "c.toml",
            "# X\na = 1\nb = 2\n",
            "# X\nb = 2\n",
        ),
        (
            Format::Json,
            "c.json",
            "{\n  // X\n  \"a\": 1,\n  \"b\": 2\n}\n",
            "{\n  // X\n  \"b\": 2\n}\n",
        ),
    ] {
        let file = scratch("ac70").join(name);
        let declared = |declaration: Declaration, record: Record| {
            target(&file, format, Schema::default(), declaration, record)
        };
        let first = applied(declared(
            enforce([("a", Value::Integer(1)), ("b", Value::Integer(2))]),
            Record::default(),
        ));
        fs::write(&file, user).unwrap();
        let x = || noted("b", Value::Integer(2), &[(&[], Slot::Above, "X")]);
        let second = applied(declared(x(), first.record));
        assert_eq!(
            String::from_utf8(bytes(&file)).unwrap(),
            expected,
            "{format:?}"
        );
        assert!(
            second.record.comments.is_empty(),
            "{format:?}: {:?}",
            second.record
        );
        let again = planned(vec![declared(x(), second.record)], &Force::Off);
        assert_eq!(again.documents().count(), 0, "{format:?}");
    }
}

#[test]
fn ac71_removing_the_last_jsonc_member_keeps_a_comment_before_the_bracket() {
    let file = scratch("ac71").join("settings.json");
    let declared = |declaration: Declaration, record: Record| {
        target(&file, Format::Json, Schema::default(), declaration, record)
    };
    fs::write(&file, "{\"b\": 2}\n").unwrap();
    let first = applied(declared(
        enforce([("a", Value::Integer(1))]),
        Record::default(),
    ));
    fs::write(&file, "{\"b\": 2, \"a\": 1 /* why */}\n").unwrap();
    applied(declared(Declaration::default(), first.record));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "{\"b\": 2 /* why */}\n"
    );
}

fn within<const N: usize>(files: [(&std::path::Path, &[&str]); N]) -> Force {
    Force::Within(
        files
            .into_iter()
            .map(|(file, prefixes)| {
                (
                    file.to_path_buf(),
                    prefixes.iter().map(|at| path(at)).collect(),
                )
            })
            .collect(),
    )
}

fn value_conflict(at: &str) -> Outcome {
    Outcome::Conflict(Conflict {
        unit: key(at),
        cause: Cause::Value(ValueCause::ForeignEdit),
    })
}

#[test]
fn ac72_force_within_a_prefix_leaves_a_conflict_outside_it_blocking_apply() {
    let file = scratch("ac72").join("a.toml");
    let before = "[tool]\na = \"theirs\"\n\n[other]\nb = \"theirs\"\n";
    fs::write(&file, before).unwrap();

    let plan = planned(
        vec![toml(
            &file,
            enforce([("tool.a", text("mine")), ("other.b", text("mine"))]),
            Record::default(),
        )],
        &within([(&file, &["tool"])]),
    );
    assert_eq!(
        outcomes(&plan),
        BTreeMap::from([
            (key("other.b"), value_conflict("other.b")),
            (key("tool.a"), Outcome::Forced(ValueCause::ForeignEdit)),
        ])
    );
    assert!(matches!(
        meros::apply(plan),
        Err(ApplyError::Conflicted { count: 1 })
    ));
    assert_eq!(String::from_utf8(bytes(&file)).unwrap(), before);
}

#[test]
fn ac73_force_within_one_file_leaves_the_same_path_in_another_file_conflicted() {
    let dir = scratch("ac73");
    let (first, second) = (dir.join("a.toml"), dir.join("b.toml"));
    let targets = [&first, &second].map(|file| {
        fs::write(file, "x = \"theirs\"\n").unwrap();
        toml(file, enforce([("x", text("mine"))]), Record::default())
    });

    let plan = planned(targets.into(), &within([(&first, &["x"])]));
    let outcomes: Vec<Option<&Outcome>> = plan
        .targets()
        .map(|target| target.outcomes().get(&key("x")))
        .collect();
    assert_eq!(
        outcomes,
        [
            Some(&Outcome::Forced(ValueCause::ForeignEdit)),
            Some(&value_conflict("x")),
        ]
    );
}

#[test]
fn ac74_force_within_a_prefix_leaves_a_duplicate_inside_it_conflicted() {
    let file = scratch("ac74").join("a.toml");
    fs::write(&file, "tools = [{ id = \"a\" }, { id = \"a\" }]\n").unwrap();

    let plan = planned(
        vec![target(
            &file,
            Format::Toml,
            schema([("tools", Identity::Keyed("id".to_owned()))]),
            enforce([("tools", list([map([("id", text("a"))])]))]),
            Record::default(),
        )],
        &within([(&file, &["tools"])]),
    );
    assert_eq!(
        outcomes(&plan).get(&key("tools[id=\"a\"]")),
        Some(&Outcome::Conflict(Conflict {
            unit: key("tools[id=\"a\"]"),
            cause: Cause::Duplicate,
        }))
    );
}

#[test]
fn ac75_force_within_a_file_no_target_names_fails_the_plan() {
    let file = scratch("ac75").join("a.toml");
    let snapshot =
        meros::read(vec![toml(&file, Declaration::default(), Record::default())]).unwrap();

    let error = meros::plan(
        &snapshot,
        &within([(std::path::Path::new("missing.toml"), &[])]),
    )
    .unwrap_err();
    assert!(
        matches!(&error, PlanError::UnknownForceTarget { file } if file == &PathBuf::from("missing.toml")),
        "{error:?}"
    );
}

#[test]
fn ac76_force_within_plans_a_forced_units_comment_as_force_on_does() {
    let file = scratch("ac76").join("a.toml");
    fs::write(&file, "a = \"user\"\n").unwrap();
    let declaration = || noted("a", text("x"), &[(&[], Slot::Trailing, "seed")]);
    let written = |force: &Force| {
        let plan = planned(vec![toml(&file, declaration(), Record::default())], force);
        let documents: Vec<Vec<u8>> = plan.documents().map(|(_, bytes)| bytes.to_vec()).collect();
        (outcomes(&plan), documents)
    };

    let forced = written(&within([(&file, &["a"])]));
    assert_eq!(forced, written(&Force::On));
    assert_eq!(forced.1, [b"a = \"x\" # seed\n".to_vec()]);
}

fn select(
    predicate: impl Fn(&std::path::Path, &UnitKey, ValueCause) -> bool + Send + Sync + 'static,
) -> Force {
    Force::Select(std::sync::Arc::new(predicate))
}

#[test]
fn ac77_force_select_forces_the_value_conflicts_its_predicate_accepts() {
    let file = scratch("ac77").join("a.toml");
    fs::write(
        &file,
        "[tool]\na = \"theirs\"\nb = \"theirs\"\nz = \"theirs\"\n",
    )
    .unwrap();
    let declaration = enforce([
        ("tool.a", text("mine")),
        ("tool.b", text("mine")),
        ("tool.c", text("mine")),
        ("tool.z", text("mine")),
    ]);
    let deleted = record(&json!({ "tool.c": { "owned": hash("\"mine\"") } }));
    let tool = path("tool");
    let except = path("tool.z");
    let force = select(move |_, key, cause| {
        cause == ValueCause::ForeignEdit && key.starts_with(&tool) && !key.starts_with(&except)
    });

    let plan = planned(vec![toml(&file, declaration, deleted)], &force);
    assert_eq!(
        outcomes(&plan),
        BTreeMap::from([
            (key("tool.a"), Outcome::Forced(ValueCause::ForeignEdit)),
            (key("tool.b"), Outcome::Forced(ValueCause::ForeignEdit)),
            (
                key("tool.c"),
                Outcome::Conflict(Conflict {
                    unit: key("tool.c"),
                    cause: Cause::Value(ValueCause::ForeignDeletion),
                })
            ),
            (key("tool.z"), value_conflict("tool.z")),
        ])
    );
}

#[test]
fn ac78_force_select_never_sees_a_structural_conflict() {
    let file = scratch("ac78").join("a.toml");
    fs::write(&file, "tools = []\nports = [{ port = 1 }, { port = 1 }]\n").unwrap();
    let schema = || {
        schema([
            ("tools", Identity::Set),
            ("ports", Identity::Keyed("port".to_owned())),
        ])
    };
    let declaration = enforce([
        ("tools", list([text("a")])),
        ("ports", list([map([("port", Value::Integer(1))])])),
    ]);
    let deleted = record(&json!({ "tools[=\"a\"]": { "owned": hash("\"a\"") } }));
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&calls);
    let force = select(move |file, key, cause| {
        seen.lock()
            .unwrap()
            .push((file.to_path_buf(), key.clone(), cause));
        true
    });

    let plan = planned(
        vec![target(&file, Format::Toml, schema(), declaration, deleted)],
        &force,
    );
    let outcomes = outcomes(&plan);
    assert_eq!(
        outcomes.get(&key("tools[=\"a\"]")),
        Some(&Outcome::Forced(ValueCause::ForeignDeletion))
    );
    assert_eq!(
        outcomes.get(&key("ports[port=1]")),
        Some(&Outcome::Conflict(Conflict {
            unit: key("ports[port=1]"),
            cause: Cause::Duplicate,
        }))
    );
    assert_eq!(
        *calls.lock().unwrap(),
        [(
            file.clone(),
            key("tools[=\"a\"]"),
            ValueCause::ForeignDeletion
        )]
    );
}

/// The schema of a list of bans keyed by `crate`, each table owned field by field.
fn bans() -> Schema {
    schema([
        ("deny", Identity::Keyed("crate".to_owned())),
        ("deny[]", Identity::Members),
    ])
}

/// Declares the bans in `file`, each table as inline TOML.
fn denying(file: &std::path::Path, tables: &str, record: Record) -> Target {
    let format = match file.extension().and_then(|extension| extension.to_str()) {
        Some("json") => Format::Json,
        Some("yml") => Format::Yaml,
        _ => Format::Toml,
    };
    let tables: serde_json::Value = serde_json::from_str(tables).unwrap();
    target(
        file,
        format,
        bans(),
        enforce([("deny", from_json(&tables))]),
        record,
    )
}

fn from_json(json: &serde_json::Value) -> Value {
    match json {
        serde_json::Value::String(value) => text(value),
        serde_json::Value::Array(values) => Value::List(values.iter().map(from_json).collect()),
        serde_json::Value::Object(members) => Value::Map(
            members
                .iter()
                .map(|(name, value)| (name.clone(), from_json(value)))
                .collect(),
        ),
        other => panic!("no value for {other}"),
    }
}

fn named_outcomes(outcomes: &BTreeMap<UnitKey, Outcome>) -> Vec<(&str, &Outcome)> {
    outcomes
        .iter()
        .map(|(key, outcome)| (key.as_str(), outcome))
        .collect()
}

#[test]
fn ac79_a_refined_element_declared_by_its_key_alone_is_created_and_goes_again() {
    let dir = scratch("ac79");
    for name in ["a.toml", "a.json", "a.yml"] {
        let file = dir.join(name);
        let created = applied(denying(&file, r#"[{"crate": "atty"}]"#, Record::default()));
        assert_eq!(
            named_outcomes(&created.outcomes),
            [(r#"deny[crate="atty"]"#, &Outcome::Created)],
            "{name}"
        );
        assert!(String::from_utf8(bytes(&file)).unwrap().contains("atty"));

        let again = applied(denying(&file, r#"[{"crate": "atty"}]"#, created.record));
        assert_eq!(
            named_outcomes(&again.outcomes),
            [(r#"deny[crate="atty"]"#, &Outcome::Unchanged)],
            "{name}"
        );

        let dropped = applied(denying(&file, "[]", again.record));
        assert_eq!(
            named_outcomes(&dropped.outcomes),
            [(r#"deny[crate="atty"]"#, &Outcome::Removed)],
            "{name}"
        );
        assert!(!String::from_utf8(bytes(&file)).unwrap().contains("atty"));
        assert!(dropped.record.entries.is_empty(), "{name}");
    }
}

#[test]
fn ac80_a_field_someone_adds_to_a_refined_element_stays_theirs() {
    let file = scratch("ac80").join("a.toml");
    let created = applied(denying(
        &file,
        r#"[{"crate": "atty"}, {"crate": "redb", "reason": "one writer"}]"#,
        Record::default(),
    ));
    let edited = String::from_utf8(bytes(&file))
        .unwrap()
        .replace("crate = \"atty\"\n", "crate = \"atty\"\nversion = \"1\"\n")
        .replace(
            "reason = \"one writer\"\n",
            "reason = \"one writer\"\nversion = \"2\"\n",
        );
    fs::write(&file, edited).unwrap();

    let grown = applied(denying(
        &file,
        r#"[{"crate": "atty", "reason": "old"}, {"crate": "redb", "reason": "one writer", "wrappers": ["store"]}]"#,
        created.record,
    ));
    assert_eq!(
        named_outcomes(&grown.outcomes),
        [
            (r#"deny[crate="atty"]"#, &Outcome::Unchanged),
            (r#"deny[crate="atty"].reason"#, &Outcome::Created),
            (r#"deny[crate="redb"]"#, &Outcome::Unchanged),
            (r#"deny[crate="redb"].reason"#, &Outcome::Unchanged),
            (r#"deny[crate="redb"].wrappers"#, &Outcome::Created),
        ]
    );

    let dropped = applied(denying(&file, "[]", grown.record));
    assert_eq!(
        named_outcomes(&dropped.outcomes),
        [
            (r#"deny[crate="atty"]"#, &Outcome::Released),
            (r#"deny[crate="atty"].reason"#, &Outcome::Removed),
            (r#"deny[crate="redb"]"#, &Outcome::Released),
            (r#"deny[crate="redb"].reason"#, &Outcome::Removed),
            (r#"deny[crate="redb"].wrappers"#, &Outcome::Removed),
        ]
    );
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "[[deny]]\ncrate = \"atty\"\nversion = \"1\"\n\n[[deny]]\ncrate = \"redb\"\nversion = \"2\"\n"
    );
    assert!(dropped.record.entries.is_empty());
}

#[test]
fn ac81_an_adopted_refined_element_goes_whole_and_one_left_unadopted_stays() {
    let dir = scratch("ac81");
    let table = r#"[{"crate": "redb", "reason": "one writer"}]"#;
    for (name, adopts, left) in [
        ("whole.toml", true, "deny = []\n"),
        ("fields.toml", false, "[[deny]]\ncrate = \"redb\"\n"),
    ] {
        let file = dir.join(name);
        fs::write(
            &file,
            "[[deny]]\ncrate = \"redb\"\nreason = \"one writer\"\n",
        )
        .unwrap();
        let snapshot = meros::read(vec![denying(&file, table, Record::default())]).unwrap();
        let adopted = meros::adopt(&snapshot, &file, |key, _| {
            (adopts || key.as_str().ends_with("reason")).then_some(Policy::Enforce)
        })
        .unwrap();
        let kept = applied(denying(&file, table, adopted));
        assert!(
            kept.outcomes
                .values()
                .all(|outcome| *outcome == Outcome::Unchanged)
        );

        applied(denying(&file, "[]", kept.record));
        assert_eq!(String::from_utf8(bytes(&file)).unwrap(), left, "{name}");
    }
}

/// The record of the bans in `file` as a schema owning each table whole leaves it.
fn recorded_whole(file: &std::path::Path, tables: &str) -> Record {
    let mut target = denying(file, tables, Record::default());
    target.schema = schema([("deny", Identity::Keyed("crate".to_owned()))]);
    applied(target).record
}

#[test]
fn ac82_a_table_recorded_whole_splits_into_its_fields() {
    let dir = scratch("ac82");
    let whole = |file: &std::path::Path| {
        recorded_whole(
            file,
            r#"[{"crate": "redb", "reason": "one writer", "use": "x"}]"#,
        )
    };

    let file = dir.join("kept.toml");
    let split = applied(denying(
        &file,
        r#"[{"crate": "redb", "reason": "one writer"}]"#,
        whole(&file),
    ));
    assert_eq!(
        named_outcomes(&split.outcomes),
        [
            (r#"deny[crate="redb"]"#, &Outcome::Unchanged),
            (r#"deny[crate="redb"].reason"#, &Outcome::Unchanged),
            (r#"deny[crate="redb"].use"#, &Outcome::Removed),
        ]
    );
    let entries: Vec<&str> = split.record.entries.keys().map(UnitKey::as_str).collect();
    assert_eq!(
        entries,
        [r#"deny[crate="redb"]"#, r#"deny[crate="redb"].reason"#]
    );

    let file = dir.join("dropped.toml");
    let dropped = applied(denying(&file, "[]", whole(&file)));
    assert_eq!(
        named_outcomes(&dropped.outcomes),
        [(r#"deny[crate="redb"]"#, &Outcome::Removed)]
    );
    assert_eq!(bytes(&file), b"");
}

#[test]
fn ac83_the_comments_beside_a_refined_element_stay_with_it() {
    let file = scratch("ac83").join("a.toml");
    let declared = |reason: &str, record: Record| {
        let mut target = denying(&file, "[]", record);
        target.declaration = noted(
            "deny",
            list([map([("crate", text("redb")), ("reason", text(reason))])]),
            &[
                (&[Within::Index(0)], Slot::Above, "the store"),
                (
                    &[Within::Index(0), Within::Key("crate".to_owned())],
                    Slot::Trailing,
                    "pinned",
                ),
                (
                    &[Within::Index(0), Within::Key("reason".to_owned())],
                    Slot::Above,
                    "see STORE.md",
                ),
            ],
        );
        target
    };
    let written = |reason: &str| {
        format!(
            "# the store\n[[deny]]\ncrate = \"redb\" # pinned\n# see STORE.md\nreason = \"{reason}\"\n"
        )
    };
    let created = applied(declared("one writer", Record::default()));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        written("one writer")
    );
    let again = planned(
        vec![declared("one writer", created.record.clone())],
        &Force::Off,
    );
    assert_eq!(again.documents().count(), 0);

    let changed = applied(declared("locked", created.record));
    assert_eq!(String::from_utf8(bytes(&file)).unwrap(), written("locked"));
    applied(denying(&file, "[]", changed.record));
    assert_eq!(bytes(&file), b"");
}

#[test]
fn ac84_a_deleted_refined_element_conflicts_and_a_copied_one_does_too() {
    let file = scratch("ac84").join("a.toml");
    let table = r#"[{"crate": "atty"}]"#;
    let created = applied(denying(&file, table, Record::default()));
    let atty = key(r#"deny[crate="atty"]"#);

    let written = bytes(&file);
    fs::write(&file, "").unwrap();
    let plan = planned(
        vec![denying(&file, table, created.record.clone())],
        &Force::Off,
    );
    assert_eq!(
        plan.conflicts().cloned().collect::<Vec<_>>(),
        [Conflict {
            unit: atty.clone(),
            cause: Cause::Value(ValueCause::ForeignDeletion),
        }]
    );

    fs::write(
        &file,
        [written.as_slice(), b"\n", written.as_slice()].concat(),
    )
    .unwrap();
    let plan = planned(vec![denying(&file, table, created.record)], &Force::On);
    assert_eq!(
        plan.conflicts().cloned().collect::<Vec<_>>(),
        [Conflict {
            unit: atty,
            cause: Cause::Duplicate,
        }]
    );
}

#[test]
fn ac85_an_unrefined_element_is_owned_whole_though_only_its_key_is_declared() {
    let file = scratch("ac85").join("a.toml");
    let declared = |record: Record| {
        let mut target = denying(&file, r#"[{"crate": "atty"}]"#, record);
        target.schema = schema([("deny", Identity::Keyed("crate".to_owned()))]);
        target
    };
    let created = applied(declared(Record::default()));
    fs::write(&file, "[[deny]]\ncrate = \"atty\"\nversion = \"1\"\n").unwrap();

    let plan = planned(vec![declared(created.record)], &Force::Off);
    assert_eq!(
        plan.conflicts().cloned().collect::<Vec<_>>(),
        [Conflict {
            unit: key(r#"deny[crate="atty"]"#),
            cause: Cause::Value(ValueCause::ForeignEdit),
        }]
    );
}

#[test]
fn ac86_a_set_element_the_file_holds_several_times_is_there_already() {
    let file = scratch("ac86").join("a.toml");
    let declared = |tools: Value, record: Record| {
        target(
            &file,
            Format::Toml,
            schema([("tools", Identity::Set)]),
            enforce([("tools", tools)]),
            record,
        )
    };
    let created = applied(declared(list([text("a")]), Record::default()));
    fs::write(&file, "tools = [\"a\", \"a\"]\n").unwrap();

    let grown = applied(declared(list([text("a"), text("b")]), created.record));
    assert_eq!(
        named_outcomes(&grown.outcomes),
        [
            (r#"tools[="a"]"#, &Outcome::Unchanged),
            (r#"tools[="b"]"#, &Outcome::Created),
        ]
    );
    let entries: Vec<&str> = grown.record.entries.keys().map(UnitKey::as_str).collect();
    assert_eq!(entries, [r#"tools[="b"]"#]);

    applied(declared(list([]), grown.record));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "tools = [\"a\", \"a\"]\n"
    );
}

#[test]
fn ac87_a_set_element_in_a_list_written_twice_still_conflicts() {
    let file = scratch("ac87").join("a.json");
    fs::write(&file, r#"{"tools": ["a", "a"], "tools": ["a", "a"]}"#).unwrap();
    let plan = planned(
        vec![target(
            &file,
            Format::Json,
            schema([("tools", Identity::Set)]),
            enforce([("tools", list([text("a")]))]),
            Record::default(),
        )],
        &Force::Off,
    );
    assert_eq!(
        plan.conflicts()
            .map(|conflict| conflict.cause)
            .collect::<Vec<_>>(),
        [Cause::Duplicate]
    );
}

#[test]
fn ac88_every_field_of_a_refined_element_is_addressed() {
    let units = |format, text: &str, schema: &Schema| -> Vec<String> {
        let units = meros::units(format, text.as_bytes(), schema).unwrap();
        units
            .into_iter()
            .map(|unit| unit.key.as_str().to_owned())
            .collect()
    };
    assert_eq!(
        units(
            Format::Toml,
            "[[deny]]\ncrate = \"redb\"\nreason = \"r\"\nwrappers = [\"a\"]\n",
            &bans(),
        ),
        [
            r#"deny[crate="redb"]"#,
            r#"deny[crate="redb"].reason"#,
            r#"deny[crate="redb"].wrappers"#,
        ]
    );
    let servers = schema([
        ("servers", Identity::Members),
        ("servers[]", Identity::Members),
        ("servers[].args", Identity::Set),
    ]);
    assert_eq!(
        units(
            Format::Json,
            r#"{"servers": {"search": {"args": ["-v"], "command": "s"}}}"#,
            &servers,
        ),
        ["servers.search.command", r#"servers.search.args[="-v"]"#,]
    );
}

#[test]
fn ac89_a_table_recorded_whole_and_edited_since_keeps_the_fields_still_as_written() {
    let dir = scratch("ac89");
    let table = r#"[{"crate": "redb", "reason": "one writer", "use": "x"}]"#;

    let file = dir.join("grown.toml");
    let record = recorded_whole(&file, table);
    let written = String::from_utf8(bytes(&file)).unwrap();
    fs::write(&file, format!("{written}version = \"1\"\n")).unwrap();
    let grown = applied(denying(&file, table, record));
    assert!(
        grown
            .outcomes
            .values()
            .all(|outcome| *outcome == Outcome::Unchanged)
    );
    let entries: Vec<&str> = grown.record.entries.keys().map(UnitKey::as_str).collect();
    assert_eq!(
        entries,
        [
            r#"deny[crate="redb"]"#,
            r#"deny[crate="redb"].reason"#,
            r#"deny[crate="redb"].use"#,
        ]
    );
    applied(denying(&file, "[]", grown.record));
    assert_eq!(
        String::from_utf8(bytes(&file)).unwrap(),
        "[[deny]]\ncrate = \"redb\"\nversion = \"1\"\n"
    );

    let file = dir.join("edited.toml");
    let record = recorded_whole(&file, table);
    let edited = String::from_utf8(bytes(&file)).unwrap();
    let edited = edited
        .replace("one writer", "mine")
        .replace("use = \"x\"\n", "");
    fs::write(&file, edited).unwrap();
    let plan = planned(vec![denying(&file, table, record)], &Force::Off);
    assert_eq!(
        plan.conflicts().cloned().collect::<Vec<_>>(),
        [
            Conflict {
                unit: key(r#"deny[crate="redb"].reason"#),
                cause: Cause::Value(ValueCause::ForeignEdit),
            },
            Conflict {
                unit: key(r#"deny[crate="redb"].use"#),
                cause: Cause::Value(ValueCause::ForeignDeletion),
            },
        ]
    );
}

#[test]
fn ac90_an_element_with_no_entry_left_is_the_users() {
    let dir = scratch("ac90");
    for (name, table) in [
        (
            "fields.toml",
            r#"[{"crate": "redb", "reason": "one writer"}]"#,
        ),
        ("alone.toml", r#"[{"crate": "redb"}]"#),
    ] {
        let file = dir.join(name);
        let mut record = applied(denying(&file, table, Record::default())).record;
        record.entries.clear();
        let again = applied(denying(&file, table, record));
        assert!(
            again
                .outcomes
                .values()
                .all(|outcome| *outcome == Outcome::Unchanged),
            "{name}"
        );
        assert_eq!(again.record.entries, BTreeMap::new(), "{name}");
    }
}

#[test]
fn ac91_an_element_created_around_its_fields_is_the_tools() {
    let file = scratch("ac91").join("a.toml");
    let table = r#"[{"crate": "redb", "reason": "one writer"}]"#;
    let written = applied(denying(&file, table, Record::default())).record;
    let mut fields = written.clone();
    fields.entries.remove(&key(r#"deny[crate="redb"]"#));
    assert_eq!(applied(denying(&file, table, fields)).record, written);
}
