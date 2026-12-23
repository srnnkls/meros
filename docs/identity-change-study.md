# Study: a path that changes its identity

Decided 2026-12-23.

## Summary

A package that declares a list of strings today may declare a list of tables, a map or a number at the same path tomorrow. meros v0.6.0 looks at a record only through the current schema, so an entry written under another identity means nothing to it: old elements stay beside the new ones, a map cannot take a list's place, and a deletion the user made is undone.

A record entry names its value by a key that needs no schema to be found. Reading the record against the document, before and apart from the declaration, answers every change of identity with three rules and no table of pairs: take out what the tool wrote and finds unchanged, write the declaration into what is left, and never undo what someone else did to a recorded value. Of 60 changes between eight ways to declare one path, all 60 now end as a fresh apply would in TOML, JSONC and YAML, against 23 before.

## Question

When a declaration gives a path another identity than the last apply did, what should happen to the values written under the old one, what must be known to decide it, and does the decision belong in meros's plan, in a step before it, or in the caller?

## Prior art

Kubernetes `structured-merge-diff` rewrites each manager's recorded paths when a schema changes (`typed/reconcile_schema.go`). It handles granular to atomic, by widening the ownership of every manager that held a part to the whole. Atomic to granular is listed as supported and left alone, since a path without values cannot tell "whether an empty field was previously atomic or not" (`merge/schema_change_test.go`). A list that becomes a map fails to type before the reconciler runs.

Terraform and Pulumi keep a version with each resource's state and run upgrade functions the provider writes. That works where a mapping exists; a list of strings holds no answer to which table it should become.

Package managers meet the same question with files and directories. pacman lets a file take a directory's place only when every file in the directory belongs to the packages being replaced (`dir_belongsto_pkgs`), and dpkg checks the same before it turns a directory into a symlink. NixOS and home-manager remove what the previous generation wrote, then write the new one. dpkg's `rm_conffile` and home-manager's cleanup compare a hash first and keep a file someone edited. None of them decides by the kind of the old thing; they ask whether it is accounted for.

Separation logic gives the reason one test is enough. Whether an owned region covers a place does not depend on how the region is divided, so a whole and its parts need no conversion between them.

None of the systems studied applies this to values inside a structured file while keeping the comments and formatting of what stays.

## Where meros stood

v0.6.0 decides from "units come from the current schema only", with exceptions added where that failed: a scalar the tool wrote may become a container, a container it holds alone may become an atomic value, an entry outside the derived units is still decided when it is atomic by now. gens rewrote records before planning when a value written whole was then declared in parts.

Between eight ways to declare one path, 60 ordered pairs change what a unit is. For a value only the tool ever touched, v0.6.0 ends 23 of them as a fresh apply would. 14 leave old elements in the file, 23 conflict, and in TOML two of the 14 stop the plan of every target instead. When the user deleted an element first, 13 of the 60 write it again without a word.

## Design

A plan reads the record against the document first. An entry *stands* when its key leads to exactly one value, nothing on the way or inside is written twice, and the value has the entry's hash. Otherwise the value was deleted, edited or copied. Then three rules decide:

1. meros takes out what the tool wrote and finds unchanged, entry by entry, with the containers it created once nothing is left in them. A seeded value is the user's.
2. It writes the declaration into what is left, as into a file it never touched. What is left stays, and conflicts where it is in the way.
3. A recorded value that someone edited or deleted conflicts where the declaration would write it again or write into it, and is released otherwise.

This describes the result. The edits are the smallest that reach it: a value declared under its own key is replaced in place, a list that stays a list is edited element by element, and a container is built anew only where one of another kind stood.

Each declared unit finds one of five places:

| Place | When | `Enforce` | `CreateOnly` |
|---|---|---|---|
| Free | nothing is there, or only what is taken out | created | created |
| Mine | the value there is taken out | unchanged or replaced | unchanged, seeded |
| Foreign | another value is there | unchanged when equal, else a foreign edit | unchanged |
| Lost | writing would undo what someone did to a recorded value | that deletion or edit | unchanged, seeded |
| Blocked | something that stays is in the way, or two values share the identity | the structural conflict | the structural conflict, two values: unchanged |

Blocked is decided before Lost, since force can settle only the second. An `Owned` entry under the unit's own key that stands decides alone, which is what makes adopting a value a way out of every value conflict.

Whether a declaration writes a lost value again is answered by looking its key up in the declaration written into an empty document. That covers the value itself, a list that contains it, its parts, and the same element identified by another field.

A conflict over a lost value names the key of its record entry. With an unchanged identity that is the unit's own key. With a changed one it may lie around the unit or inside it, and several entries may hold back one unit. The message then says what happened, `x[="b"]` was deleted, rather than that `x` was edited, and the key it names is the one to force, adopt or drop from the record.

An entry that leaves the record while the file keeps its value is always reported released.

Two facts complete the record without a new field. A container has the kind the recorded keys below it step into, so an emptied list the tool created makes room for a map while one the user created does not. A keyed element the tool creates is named among the containers, so it goes with the tool's last value in it, and an element the user started stays.

For `Enforce` units and a plan without conflicts, the outcome can be stated without the steps: every declared unit holds its value, everything rule 1 leaves is still there, and there is nothing else.

## Gains

One format, 60 changes of identity, the same in TOML, JSONC and YAML unless noted:

| | v0.6.0 | now |
|---|---|---|
| Ends as a fresh apply would | 23 | 60 |
| Conflicts though only the tool wrote | 23 | 0 |
| Leaves old elements in the file | 14 | 0 |
| Stops the plan of every target (TOML) | 2 | 0 |
| Changed there and back, the first value and record return | 7 | 60 |
| An element deleted by the user comes back unannounced | 13 | 0 |

Where the identity stays, 2,457 histories with and without changes by the user end in the same files and outcomes as on v0.6.0. Only refined keyed lists differ: their records now name the elements the tool created, and a part added to an element the user deleted is held back with the rest of it.

Six decision paths go: three in meros, and in gens the step that rewrote records before planning with its two helpers. Four come: reading the record against the document, the declaration as a document, a unit's place, and building a container anew.

## Costs

- More changes conflict when the user has edited what the package then reshapes. An element the user added to a list keeps it from becoming a map, and an edited value conflicts where parts of it are declared.
- Records of refined keyed lists from v0.6.0 do not name the elements the tool created. Such an element stays behind once with its identity field alone.
- A container the user started and the tool filled keeps its kind. Emptied by the user, a created one takes any.
- A copy the user made of an element, equal to what the tool wrote, still cannot be told from the tool's.
- An array of tables that gets an element that is no table becomes a list of inline tables. The user's comments inside go above it.

## Positioning

The parts are borrowed: "accounted for" from pacman and dpkg, the hash check from dpkg and home-manager, removal before writing from NixOS. What meros adds is doing this for values inside a file other programs also write, in one plan, without losing what the record says was deleted.

## Decisions

1. Take out, then write in, within one plan (G1, G2, G3, G5). Rejected: refusing a changed identity, which leaves every project to repair by hand what a package changed; migrating the record, which has nothing to map a list of strings to; two applies, which forget deletions and can stop half done.
2. The record is read without the schema (G2, G3). It decides rule 1 of `docs/study.md` anew and answers decision 10 of `docs/ssa-augeas-study.md`: nothing is inferred, since every key says how it was written. Rejected: storing the old schema, which the keys already imply.
3. A lost value conflicts only where the declaration has it again (G1, G2). Rejected: a conflict over every deletion, which stops changes that would bring nothing back.
4. A value that was written whole, then edited, conflicts when parts of it are declared that it does not hold, seeded or not (G1). Rejected: creating the part, since one hash cannot tell a part the user deleted from one the package adds.
5. A conflict over a lost value names its record entry (G1). Rejected: naming the unit held back, which has no entry to force, adopt or drop.
6. A created keyed element is recorded as a created container (G1). Rejected: removing any element left with its identity field alone, which removes one the user started.
7. Force does not reach a container of another kind that holds the user's values (G1). Rejected: overwriting it under force, which no single conflict would name.
8. The user's elements stay in a list whose new identity cannot address them (G1, G3), as they do under an unchanged one. Rejected: a conflict.

## Open questions

1. Whether adopting every value in a container adopts the container. Without it, 32 of the 60 changes still conflict for adopted values.
2. A way to let a list become a map in spite of the user's elements in it, short of an edit by hand.
3. A hash per part of a value written whole, which would settle decision 4 at the price of more state.
4. Elements the tool wrote with one identity twice, and an element of the tool's that takes the identity of one of the user's when the key field changes. Both settle on the next run.

## Sources

- `kubernetes-sigs/structured-merge-diff` `typed/reconcile_schema.go`, `typed/reconcile_schema_test.go`, `merge/update.go`, `merge/schema_change_test.go`; `kubernetes/kubernetes` `managedfields/internal`; `kubernetes/community` `api_changes.md`
- `hashicorp/terraform` `internal/terraform/upgrade_resource_state.go`, `internal/refactoring`; `hashicorp/terraform-plugin-framework` `internal/fwserver/server_upgraderesourcestate.go`; `opentofu/opentofu`; `pulumi/pulumi` `pkg/resource/deploy/step_generator.go`; `pulumi/docs` `aliases.md`, `deletebeforereplace.md`, `statemigrations.md`
- `pacman/pacman` `lib/libalpm/conflict.c`, `add.c`, `remove.c`; `guillemj/dpkg` `dpkg-maintscript-helper`, `src/main/unpack.c`; Fedora packaging guidelines, "Directory Replacement"
- `nix-community/home-manager` `modules/files.nix`, `modules/files/check-link-targets.sh`, `modules/lib/generators.nix`; `NixOS/nixpkgs` `setup-etc.pl`; `twpayne/chezmoi` `internal/chezmoi`; `jdx/mise` `docs/dotfiles`; Ansible `file.py`; Puppet `file.rb`; Salt `file.py`
- meros v0.6.0 `src/plan.rs`, `src/unit.rs`, `src/record.rs`; gens v0.4.2 `src/target.rs`, `src/sync.rs`, `src/unit.rs`
