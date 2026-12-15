//! Planning documents held in memory: the input a merge gives meros.
#![cfg(test)]

use std::path::PathBuf;

use meros::{
    ApplyError, Current, Declaration, Entry, Force, Format, Identity, Path, Policy, Record, Schema,
    Target, Value,
};

const BASE: &[u8] = b"# deps\n[deps]\nserde = \"1\"\n";
const MINE: &[u8] = b"# deps\n[deps]\nserde = \"1\"\ntoml = \"0.9\"\n";
const THEIRS: &[u8] = b"# deps\n[deps]\nanyhow = \"1\"  # errors\nserde = \"1\"\n";

fn schema() -> Schema {
    Schema::inferred(Format::Toml, &[BASE, MINE, THEIRS])
        .unwrap()
        .expect("every version agrees")
}

fn target(declaration: Declaration, record: Record) -> Target {
    Target {
        file: PathBuf::from("Cargo.toml"),
        format: Format::Toml,
        schema: schema(),
        declaration,
        record,
    }
}

#[test]
fn inference_makes_every_map_members_and_declines_a_disagreement() {
    let units: Vec<String> = meros::units(Format::Toml, THEIRS, &schema())
        .unwrap()
        .into_iter()
        .map(|unit| unit.key.as_str().to_owned())
        .collect();
    assert_eq!(units, ["deps.anyhow", "deps.serde"]);
    assert!(
        Schema::inferred(Format::Toml, &[BASE, b"deps = 1\n"])
            .unwrap()
            .is_none()
    );
    let explicit: Schema = [(Path::parse("deps").unwrap(), Identity::Members)]
        .into_iter()
        .collect();
    assert_eq!(
        meros::units(Format::Toml, BASE, &explicit).unwrap()[0].current,
        Current::Present(Value::String("1".to_owned()))
    );
}

#[test]
fn a_plan_of_bytes_applies_one_sides_unit_to_the_others_file() {
    let declaration: Declaration = [(
        Path::parse("deps.toml").unwrap(),
        Value::String("0.9".to_owned()),
        Policy::Enforce,
    )]
    .into_iter()
    .collect();
    let snapshot = meros::read_bytes(vec![(
        target(declaration, Record::default()),
        Some(THEIRS.to_vec()),
    )])
    .unwrap();
    let plan = meros::plan(&snapshot, &Force::Off).unwrap();
    assert_eq!(plan.conflicts().count(), 0);
    assert!(plan.targets().all(meros::TargetPlan::verified));
    let (_, written) = plan.documents().next().expect("a new document");
    assert_eq!(
        written,
        b"# deps\n[deps]\nanyhow = \"1\"  # errors\nserde = \"1\"\ntoml = \"0.9\"\n"
    );
    assert!(matches!(
        meros::apply(plan),
        Err(ApplyError::InMemory { .. })
    ));
}

#[test]
fn a_recorded_unit_the_other_side_changed_conflicts() {
    let declaration: Declaration = [(
        Path::parse("deps.serde").unwrap(),
        Value::String("2".to_owned()),
        Policy::Enforce,
    )]
    .into_iter()
    .collect();
    let mut record = Record::default();
    record.entries.insert(
        meros::units(Format::Toml, BASE, &schema()).unwrap()[0]
            .key
            .clone(),
        Entry::owned(&Value::String("1".to_owned()), Format::Toml).unwrap(),
    );
    let theirs = b"[deps]\nserde = \"1.1\"\n".to_vec();
    let snapshot = meros::read_bytes(vec![(target(declaration, record), Some(theirs))]).unwrap();
    let plan = meros::plan(&snapshot, &Force::Off).unwrap();
    assert_eq!(plan.conflicts().count(), 1);
}
