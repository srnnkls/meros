# meros

*μέρος • a part, share*

> From μείρομαι (meíromai, "to receive as one's portion")
>
> Pronunciation: /ˈme.ros/

## About

meros is a Rust library that lets a tool own declared values inside structured files that the user and other programs also write: `~/.claude/settings.json`, `.codex/config.toml`, `pyproject.toml`, a CI workflow. The tool declares the values it wants; meros compares them with the file's current content and a record of what the tool last wrote, edits the file in place, and returns the new record. It never silently changes a value it does not own.

meros handles TOML, JSON with comments (JSONC) and YAML. It runs on Unix only.

## Concepts

- *Unit* — one position in a document the tool may own: a key's whole value, one element of a list, or one member of a map. Its address is its path, plus `[field=literal]` for a keyed list element or `[=<typed canonical JSON>]` for a set element.
- *Path* — taxis's grammar: TOML bare and quoted keys joined by `.`, and `[field=literal]` selectors with a TOML string, integer or boolean literal. There are no indexes. `[]`, meaning any element or member, appears only in schema paths and force prefixes.
- *Schema* — the identity of each container path in one file. A path without an entry is one atomic unit.
- *Declaration* — the desired value and policy per path for one file, expanded into units through the schema.
- *Record* — what the tool last wrote in one file: a hash scheme and, per unit key, an `Owned` or `Seeded` entry holding the SHA-256 of the written value, plus the containers the tool created around its entries, keyed list elements included. It is a plain serde value that the caller stores; a `meros-1` record with a key that is not a canonical path, optionally ending in one `[=<JSON>]` in RFC 8785 form, fails to deserialize.
- *Mine* — a unit is mine iff the record has an entry for it and the unit's current value hashes to that entry.
- *Released* — the record entry is dropped and the file keeps the value.

## The ownership rule

A unit is mine only while its value is exactly what the tool last wrote. Values compare by a versioned canonical hash of the parsed value, not by text: SHA-256 over RFC 8785 JSON of a typed projection. JSON `1.0` and `1` are equal; TOML and YAML integers and floats differ, and so do TOML datetimes of different kinds. A value that has no projection (NaN, infinities, integers beyond ±2^53) makes that one unit unhashable.

An absent recorded unit is not mine, so a value another writer deleted is never silently re-added. An unrecorded unit is not mine, even when it equals the declared value, so a value the user set is never adopted and never removed on release. When several elements or members share one identity, none of them is mine, and meros never removes one copy of several. A set element the list holds several times is there already: a declaration of it writes nothing.

Comments follow the same rule. A declared comment the file already holds is the tool's only if the record has it or the tool wrote it into a slot that was empty, and the tool writes no comment into a slot holding one it does not own. Only an `Owned` unit that is mine, or one the plan creates, removes or forces, has its comments planned; a `CreateOnly` unit keeps its comment records while it stays declared and drops them when released, leaving the comments in the file.

Ownership does not depend on the schema. A record entry finds its value by its own key, so what the tool wrote stays the tool's when its path gets another identity, and three rules decide every plan:

1. meros takes out what the tool wrote and finds unchanged, entry by entry, with the containers it created once nothing is left in them. A seeded value is the user's.
2. It writes the declaration into what is left, as into a file it never touched. What is left stays, and conflicts where it is in the way.
3. A recorded value that someone edited or deleted conflicts where the declaration would write it again or write into it, and is released otherwise.

A list of strings can thus become a list of tables, a map or a number, and turn back. The user's elements stay in a list that remains a list, and keep one from becoming anything else. The rules describe the result; a value that stays declared is edited in place.

## Identity

The schema gives each container path one of four identities:

| Identity       | Units                                                              | Declared as      |
| -------------- | ------------------------------------------------------------------ | ---------------- |
| `Atomic`       | the whole value at the path (the default)                          | any value        |
| `Set`          | each scalar element of a list, by value                            | a list           |
| `Keyed(field)` | each map element of a list, addressed `path[field=literal]`        | a list of maps   |
| `Members`      | each member of a map, addressed `path.name`                        | a map, or `path.name` directly |

A schema entry under `path[]` refines the elements of a keyed list or the members of a map. A refined element's own unit is its identity field alone; the refined paths and every other declared field are units beside it. With `repos` as `Keyed(id)` and `repos[].args` as `Set`, `repos[id="ruff"]` is the element with its `id`, each of its arguments is a unit, and `repos[id="ruff"].rev` is another. The entry `repos[]` as `Members` refines the elements without naming a field. A field someone adds to the element is theirs and conflicts with nothing. An element whose `id` the tool wrote or adopted goes once its last unit is removed and only `id` remains; one that holds anything else stays, and its unit is released. An element can be declared by its `id` alone. An element recorded whole, before the schema refined it, splits into its units where it is still declared the same, and each that holds what the tool wrote stays the tool's.

An entry for one named member of a `Members` container, `path.name`, refines that member alone; its siblings stay atomic units. With `workspace` and `workspace.package` both `Members`, `workspace.resolver` is one unit and each key of `workspace.package` is another, so a tool can own `workspace.package.edition` beside the user's `workspace.package.license`. A container refines its members either through `[]` or by name, not both.

Content the schema cannot address stays untouched and is never a unit: a keyed element missing its field or holding a non-literal one, a non-map element in a keyed list, a compound or unprojectable element in a set. A schema entry nested inside an atomic unit, or a declaration with overlapping paths, is an error.

## Policies and outcomes

Each declared path carries a policy, and a unit's record entry, when it has one, follows it:

- `Enforce` keeps the declared value while the unit is mine. Its entry is `Owned`.
- `CreateOnly` creates the unit once, when it is absent and unrecorded, and never changes, conflicts on or removes it afterwards. Its entry is `Seeded` and keeps the hash it was recorded with while the unit stays declared, whatever the unit's current value. Switching an `Enforce` unit to `CreateOnly` relabels its entry `Seeded` with the hash kept.

A value the user set stays unrecorded under either policy: one equal to an `Enforce` unit's declared value, and one already present where a `CreateOnly` unit would be created.

Planning gives every unit one outcome:

| Outcome           | When                                                                                                                  |
| ----------------- | --------------------------------------------------------------------------------------------------------------------- |
| `Unchanged`       | an `Enforce` unit already holds the declared value, recorded only while mine; a `CreateOnly` unit is recorded or present |
| `Created`         | a declared unit is absent and unrecorded, or another value of the tool's makes room for it                            |
| `Replaced`        | an `Enforce` unit is mine and differs from the declared value                                                         |
| `Removed`         | a value with an `Owned` entry is still mine and no longer declared under its key                                      |
| `Released`        | a record entry goes and the file stays: its value is not declared and was edited, deleted or seeded, or is part of a value of the user's that equals the declared one |
| `Conflict(cause)` | the unit cannot be written                                                                                            |
| `Forced(cause)`   | a value conflict written under force                                                                                  |

A conflict over a recorded value someone edited or deleted is reported under the key of its record entry. When the identity changed, that key can lie around the declared unit or inside it; a unit held back this way has no outcome of its own.

Conflict causes split in two. Value conflicts are a foreign edit (the unit holds a value that is not mine and differs from the declared one), a foreign deletion (another writer deleted a recorded value the declaration has again), and an inner comment (an owned compound value to replace or remove holds a comment; in YAML only to remove, and in TOML to remove or to replace with a value of another kind). Structural conflicts are keyed elements or members that share one identity, a parent holding a non-table value where a table is needed, a container of the wrong kind, and an unhashable current value.

`Force::On` is a planning input that turns value conflicts into writes reported as `Forced(cause)`. Structural conflicts stay conflicts under force.

`Force::Within` forces selectively. It maps target files to path prefixes, and a value conflict is forced only when its target's file is listed and its unit key starts with one of that file's prefixes. Files compare with `Target::file` by `PathBuf` equality, as `adopt` compares them; a listed file no target names fails `plan` with `PlanError::UnknownForceTarget`. A unit key reads as its segments through `UnitKey::segments`: map keys, keyed elements and, last, a set element's canonical JSON. `UnitKey::starts_with` and `Path::starts_with` compare segment by segment, and a `[]` after the first segment matches any one segment, so `mcpServers[].env` holds for `mcpServers.search.env` while `plugin` does not hold for `plugins[="lint"]`.

`Force::Select` takes a predicate for what prefixes cannot express, such as exclusions, patterns or one cause only. `plan` calls it for each value conflict with the target's `Target::file`, the unit key and the cause, and forces exactly the conflicts it returns `true` for. Structural conflicts never reach it.

## Reading, planning, applying

An apply has three steps, and only the first and last touch the filesystem:

1. `read` resolves each target, following symlinks to the real file, reads and parses it, and validates its schema and declaration. A file that fails to parse, two targets naming one real file, or an invalid declaration fails `read` naming the file. A missing file reads as absent; an empty file parses as an empty document.
2. `plan` is a pure function of the snapshot and force. It decides every outcome, conflicts included, produces each new document and re-parses it, and builds each new record. A verified document whose bytes come out as read is not written. A target whose re-parsed document differs outside its planned units fails verification. `Plan::conflicts` and `Plan::documents` serve checks and diffs. `TargetPlan::record` tells what the tool would own.
3. `apply` refuses a plan with an unforced conflict or a failed verification and writes nothing. Otherwise it rechecks every target's bytes against the snapshot before the first rename and again right before each target's own rename, and replaces each file atomically through a temporary file in its directory, keeping its mode. A symlink stays a symlink; the resolved file changes. A missing target is created with its parent directories and only the created units, and only if it is still missing; no file is created when nothing would be written. A target found changed stops the apply there, and the error carries the new records of every target already replaced and of every target whose record changed without a write.

`read_bytes` builds a snapshot from bytes held in memory instead of files, for a caller that merges versions of a document: its plan yields `Plan::documents`, and `apply` refuses it. `units` lists what a schema addresses in a document, `Schema::inferred` gives the schema several versions agree on, every map `Members` and every list `Atomic`, and `Entry::owned` the record entry of a value.

`apply` returns a new record and the outcomes for every target. `Owned` entries are hashed from the written document, or from the read document when nothing was written; `Seeded` entries keep the hash they were recorded with.

## Adopting values

`adopt` takes a snapshot, one of its target files and a callback, and returns that target's record with the values the callback accepts recorded; it writes nothing. The callback sees the key and current value of every present unit the target's schema addresses, and every unit a scalar stands in the way of with that scalar, which it records in the unit's place so that a later plan builds the unit's container there. It answers `Some(Policy::Enforce)` to record the unit `Owned`, `Some(Policy::CreateOnly)` to record it `Seeded`, or `None` to leave it as the record has it. Entries for other units stay, except those inside an accepted value, which its entry covers. An accepted unit's comment ending a line where its declaration ends that line with a comment is recorded as the tool's, so the next plan puts the declared comment in its place, and so is each declared comment the file holds above a value. A comment above a value that differs from the declared text stays the user's, and the declared comment goes above it. Adopting the same values again returns the same record.

A later plan over the adopted record treats an `Owned` unit as mine while the file holds the adopted value: `Unchanged` when it matches the declaration, a foreign edit once the user changes it. `adopt` fails when no target names the file or an accepted value has no canonical projection.

## Formats

TOML and JSONC are edited in place: comments and formatting outside the changed units stay. A created unit is appended at the end of its parent in the style of its siblings, with missing parents created the same way; a removed unit's comments stay: in TOML the lines above it and the comment ending its line move to the next key, else above the next table header, else to the end of the document, and in JSONC they stay where they were, the previous member giving up its comma when the last member goes. A replaced TOML table or list is merged entry by entry: a key or position both values hold keeps its comments and formatting. Lists merge by position, so inserting or removing an element moves comments onto its neighbours. A TOML table replaced by another kind of value carries its header comments onto it, and an array of tables replaced by an empty list or a list of values carries every comment inside it above the new value; one that gets an element that is no table becomes a list of inline tables in the same way. A parent the tool created goes once removals empty it, unless a comment sits inside it or on its own line or the same plan writes into it; any other parent emptied by removal stays.

YAML follows the 1.2 core schema, so timestamps are strings. A YAML target with anchors, aliases, tags, duplicate keys or several documents fails `read`. Other YAML targets are rebuilt with only owned units changed in value. Untouched scalars keep their source text, a block scalar's body re-indented to its new place; indentation and blank lines are normalized, and flow collections are written in block style. Comments are kept: a comment on its own line stays above the key or element after it, and a comment ending a line stays at the end of that key's or element's line. A removed unit's comments move above the next key or element, else below the previous one, else below its parent. A replaced compound value keeps the comments inside it: a key keeps its comments, a list element keeps those of an equal element it replaces, else of the element at its position, and the comments of what the new value drops move like a removed unit's.

A declared value can carry comments: `Declared::comments` places each on the line above a position inside the value or at the end of its line, and meros writes them as `#` line comments in TOML and YAML and `//` line comments in JSONC; in TOML and JSONC an element's comments go in only where its list spans lines, and none go inside a TOML inline table. The record keeps the comments the tool wrote, apart from the value hashes. A comment the tool wrote is taken out when its value is rewritten or the comment is no longer declared, and put back where the new value holds it; one the file already holds as declared stays the user's unless the record has it, and is not written again; one someone took out or changed stays theirs; a trailing comment goes in only where the line has none, and in JSONC only where the line ends after the value. Comments the tool wrote never count as a comment inside a value it replaces or removes. Two comments with the same text beside one position cannot be told apart.

A declaration fails `read` when its format cannot hold a value: null in TOML, a datetime in JSON or YAML.

## The caller's duties

meros never stores records, takes locks or finds configuration. The caller:

- stores the record each apply returns, per target, and passes it back on the next run; a record with a missing or unknown scheme counts as no record and is reported as a `RecordSchemeUnknown` notice;
- serializes runs against the same files, for example with a lock: meros detects a file that changed since it was read, but takes no lock.

Retiring a file is an apply with an empty declaration, under any schema: values with an `Owned` entry that are still mine are removed, the rest are released. Ejecting a unit is dropping its entry from the record.

## Example

A tool adds its MCP server to a JSONC settings file the user also edits, and seeds a theme once:

```rust
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

use meros::{
    Declaration, Force, Format, Identity, Outcome, Path, Policy, Record, Schema, Target, Value,
};

/// Plans and applies the tool's declaration, returning every outcome and the new record.
fn sync(
    file: PathBuf,
    record: Record,
) -> Result<(Vec<Outcome>, Record), Box<dyn std::error::Error>> {
    let schema: Schema = [(Path::parse("mcpServers")?, Identity::Members)]
        .into_iter()
        .collect();
    let server =
        Value::Map([("command".to_owned(), Value::String("search-mcp".to_owned()))].into());
    let declaration: Declaration = [
        (Path::parse("mcpServers.search")?, server, Policy::Enforce),
        (
            Path::parse("theme")?,
            Value::String("dark".to_owned()),
            Policy::CreateOnly,
        ),
    ]
    .into_iter()
    .collect();
    let target = Target {
        file,
        format: Format::Json,
        schema,
        declaration,
        record,
    };

    let plan = meros::plan(&meros::read(vec![target])?, &Force::Off)?;
    if let Some(conflict) = plan.conflicts().next() {
        return Err(format!("{} conflicts: {:?}", conflict.unit.as_str(), conflict.cause).into());
    }
    let applied = meros::apply(plan)?.targets.remove(0);
    Ok((applied.outcomes.into_values().collect(), applied.record))
}

/// Creates a directory no other run has created.
fn fresh_dir() -> std::io::Result<PathBuf> {
    let mut attempt = 0_u32;
    loop {
        let name = format!("meros-readme-{}-{attempt}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => attempt += 1,
            Err(error) => return Err(error),
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = fresh_dir()?;
    let file = dir.join("settings.json");
    let settings = r#"{
  // the user's own server
  "mcpServers": {
    "notes": { "command": "notes-mcp" }
  }
}
"#;
    fs::write(&file, settings)?;

    let (outcomes, record) = sync(file.clone(), Record::default())?;
    assert_eq!(outcomes, [Outcome::Created, Outcome::Created]);
    let written = fs::read_to_string(&file)?;
    assert!(written.contains("// the user's own server") && written.contains("notes-mcp"));
    assert!(written.contains("search-mcp") && written.contains("dark"));

    // The caller stores the record and passes it back on the next run.
    let stored = serde_json::to_string(&record)?;
    let (outcomes, _) = sync(file, serde_json::from_str(&stored)?)?;
    assert_eq!(outcomes, [Outcome::Unchanged, Outcome::Unchanged]);

    fs::remove_dir_all(&dir)?;
    Ok(())
}
```

If the user then edits the server's command, the next plan reports a `ForeignEdit` conflict instead of overwriting it; if the user deletes the theme, it stays deleted.
