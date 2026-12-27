//! Public API surface of meros.

use std::collections::BTreeMap;
use std::path::PathBuf;

use meros::{
    Applied, ApplyError, Conflict, Declaration, Force, Format, Identity, Literal, Notice, Outcome,
    Path, PathError, Plan, PlanError, Policy, ReadError, Record, Schema, Segment, Snapshot, Target,
    Unit, UnitKey, Value,
};

type Document<'plan> = (&'plan std::path::Path, &'plan [u8]);

#[test]
fn domain_enums_have_exactly_the_contract_variants() {
    fn identity_name(identity: &Identity) -> &'static str {
        match identity {
            Identity::Atomic => "atomic",
            Identity::Set => "set",
            Identity::Keyed(_) => "keyed",
            Identity::Members => "members",
        }
    }

    fn policy_name(policy: &Policy) -> &'static str {
        match policy {
            Policy::Enforce => "enforce",
            Policy::CreateOnly => "create-only",
        }
    }

    fn outcome_name(outcome: &Outcome) -> &'static str {
        match outcome {
            Outcome::Unchanged => "unchanged",
            Outcome::Created => "created",
            Outcome::Replaced => "replaced",
            Outcome::Removed => "removed",
            Outcome::Released => "released",
            Outcome::Forced(_) => "forced",
            Outcome::Conflict(_) => "conflict",
        }
    }

    fn notice_name(notice: &Notice) -> &'static str {
        match notice {
            Notice::RecordSchemeUnknown => "record-scheme-unknown",
        }
    }

    let _: fn(&Identity) -> &'static str = identity_name;
    let _: fn(&Policy) -> &'static str = policy_name;
    let _: fn(&Outcome) -> &'static str = outcome_name;
    let _: fn(&Notice) -> &'static str = notice_name;
}

#[test]
fn boundary_functions_have_the_contract_signatures() {
    fn target_fields(target: &Target) {
        let Target {
            file,
            format,
            schema,
            declaration,
            record: _,
        } = target;
        let _: &std::path::Path = file.as_ref();
        let _: &Format = format;
        let _: &Schema = schema;
        let _: &Declaration = declaration;
    }

    fn plan_documents(plan: &Plan) -> Vec<Document<'_>> {
        plan.documents().collect()
    }

    fn plan_conflicts(plan: &Plan) -> Vec<&Conflict> {
        plan.conflicts().collect()
    }

    fn boundary_error<E: std::error::Error>() {}

    let _: fn(&Target) = target_fields;
    let _: fn(&Plan) -> Vec<Document<'_>> = plan_documents;
    let _: fn(&Plan) -> Vec<&Conflict> = plan_conflicts;

    let _: fn(&str) -> Result<Path, PathError> = Path::parse;
    let _: fn(Vec<Target>) -> Result<Snapshot, ReadError> = meros::read;
    let _: fn(&Snapshot, &Force) -> Result<Plan, PlanError> = meros::plan;
    let _: fn(Plan) -> Result<Applied, ApplyError> = meros::apply;

    boundary_error::<PathError>();
    boundary_error::<ReadError>();
    boundary_error::<PlanError>();
    boundary_error::<ApplyError>();

    let _: Option<(&UnitKey, &Unit, &Value, &Record)> = None;
}

fn key(text: &str) -> Result<UnitKey, serde_json::Error> {
    serde_json::from_value(serde_json::Value::String(text.to_owned()))
}

#[test]
fn a_unit_key_reads_as_its_segments() {
    let key = key(r#"repos[id="ruff"].args[="--fix]x"]"#).unwrap();
    assert_eq!(
        key.segments(),
        [
            Segment::Key("repos".to_owned()),
            Segment::Select {
                field: "id".to_owned(),
                literal: Literal::String("ruff".to_owned()),
            },
            Segment::Key("args".to_owned()),
            Segment::Element(r#""--fix]x""#.to_owned()),
        ]
    );
}

#[test]
fn a_unit_key_holds_against_a_path_prefix() {
    let prefix = |text: &str| Path::parse(text).unwrap();
    let plugin = key(r#"plugins[="lint"]"#).unwrap();
    let env = key("mcpServers.a.env").unwrap();
    assert!(plugin.starts_with(&prefix("plugins")));
    assert!(plugin.starts_with(&prefix("plugins[]")));
    assert!(env.starts_with(&prefix("mcpServers[]")));
    assert!(env.starts_with(&prefix("mcpServers[].env")));
    assert!(!plugin.starts_with(&prefix("plugin")));
    assert!(prefix("repos[].args").starts_with(&prefix("repos[]")));
}

#[test]
fn a_record_with_a_non_canonical_key_is_rejected() {
    let load = |text: &str| {
        serde_json::from_value::<Record>(serde_json::json!({
            "scheme": "meros-1",
            "entries": { text: { "owned": "00".repeat(32) } },
        }))
    };
    assert!(load(r#"a.b[={"x":1}]"#).is_ok());
    for text in [
        "a..b",
        "a[]",
        r#"a."b""#,
        r#"a[={ "x":1}]"#,
        "plugins[=1.0]",
    ] {
        assert!(load(text).is_err(), "{text} loads");
    }
}

const RECORD_V0_5_2: &str = r#"{
  "scheme": "meros-1",
  "entries": {
    "repos[id=\"mypy\"].rev": {
      "owned": "161078e42e8fef3ba4b9c984035baa2e431a50b31a18ac95614cc6820394af13"
    },
    "repos[id=\"ruff\"].args[=\"--fix]x\"]": {
      "owned": "3b84c5e3726d6761a052d25a5c851a3da0d2d90840a92772ccdbdbedb032269d"
    },
    "repos[id=\"ruff\"].args[=\"--quiet\"]": {
      "owned": "16ea8cbed39220c933bbc56931a9fd92d079acbe67b8abe067303323f2b42f45"
    }
  },
  "containers": [
    "repos[id=\"ruff\"].args"
  ]
}"#;

const WRITTEN_V0_5_2: &[u8] = b"[[repos]]\nid = \"ruff\"\nrev = \"v1\"\nargs = [\"--fix]x\", \"--quiet\"]\n\n[[repos]]\nid = \"mypy\"\nrev = \"v1\"\n";

#[test]
fn a_v0_5_2_record_round_trips_and_plans_as_it_did() {
    let record: Record = serde_json::from_str(RECORD_V0_5_2).unwrap();
    assert_eq!(
        serde_json::to_string_pretty(&record).unwrap(),
        RECORD_V0_5_2
    );

    let repo = |id: &str, rev: &str, args: &[&str]| {
        let mut members = BTreeMap::from([
            ("id".to_owned(), Value::String(id.to_owned())),
            ("rev".to_owned(), Value::String(rev.to_owned())),
        ]);
        if !args.is_empty() {
            let args = args.iter().map(|arg| Value::String((*arg).to_owned()));
            members.insert("args".to_owned(), Value::List(args.collect()));
        }
        Value::Map(members)
    };
    let declaration: Declaration = [(
        Path::parse("repos").unwrap(),
        Value::List(vec![
            repo("ruff", "v1", &["--fix]x"]),
            repo("mypy", "v2", &[]),
        ]),
        Policy::Enforce,
    )]
    .into_iter()
    .collect();
    let schema: Schema = [
        (
            Path::parse("repos").unwrap(),
            Identity::Keyed("id".to_owned()),
        ),
        (Path::parse("repos[].args").unwrap(), Identity::Set),
    ]
    .into_iter()
    .collect();
    let target = Target {
        file: PathBuf::from("pre-commit.toml"),
        format: Format::Toml,
        schema,
        declaration,
        record,
    };
    let snapshot = meros::read_bytes(vec![(target, Some(WRITTEN_V0_5_2.to_vec()))]).unwrap();
    let plan = meros::plan(&snapshot, &Force::Off).unwrap();
    let outcomes: Vec<(&str, &Outcome)> = plan
        .targets()
        .flat_map(meros::TargetPlan::outcomes)
        .map(|(key, outcome)| (key.as_str(), outcome))
        .collect();
    assert_eq!(
        outcomes,
        [
            (r#"repos[id="mypy"]"#, &Outcome::Unchanged),
            (r#"repos[id="mypy"].rev"#, &Outcome::Replaced),
            (r#"repos[id="ruff"]"#, &Outcome::Unchanged),
            (r#"repos[id="ruff"].args[="--fix]x"]"#, &Outcome::Unchanged),
            (r#"repos[id="ruff"].args[="--quiet"]"#, &Outcome::Removed),
            (r#"repos[id="ruff"].rev"#, &Outcome::Unchanged),
        ]
    );
    let kept: Vec<&str> = plan
        .targets()
        .flat_map(|target| target.record().entries.keys())
        .map(UnitKey::as_str)
        .collect();
    assert_eq!(
        kept,
        [
            r#"repos[id="mypy"].rev"#,
            r#"repos[id="ruff"].args[="--fix]x"]"#,
        ]
    );
}

#[test]
fn a_force_predicate_is_shareable_and_debugs_opaque() {
    fn shareable<T: Clone + Send + Sync>(_: &T) {}

    let force = Force::Select(std::sync::Arc::new(|_, _, _| true));
    shareable(&force);
    assert_eq!(format!("{force:?}"), "Select(..)");
    assert_eq!(format!("{:?}", Force::On), "On");
}
