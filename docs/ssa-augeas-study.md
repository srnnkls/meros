# Study: what meros takes from Kubernetes field ownership and Augeas

Decided 2026-12-15.

## Summary

Kubernetes server-side apply and Augeas each solve half of what meros does. Server-side apply tracks who owns which field of a shared object. Augeas edits configuration files in their native format through bidirectional lenses. Neither offers a mechanism that cuts meros's rules or closes a gap that targeted fixes leave open.

meros already sits where server-side apply would sit without a server. It keeps per-unit value hashes where server-side apply relies on seeing every write, so it detects edits made outside any tool. It has an explicit create-only policy where server-side apply treats omission as deletion. And it hashes integers exactly where server-side apply coerces them through floating point. From Augeas only its skip of byte-identical writes transfers.

What the study does change is how meros handles comments. Declared comments, added in v0.4.0, break Decision 1 of `docs/study.md`, and the format adapters drop comments silently in seven places. The decisions below bring comments under the same rule as values, make every adapter move a removed unit's comments as YAML already does, keep the source text of untouched YAML scalars, and add two small API pieces.

## Question

Do Kubernetes server-side apply, its `structured-merge-diff` library, Augeas, or the bidirectional lens theory behind Augeas contain mechanisms meros v0.5.1 should borrow, and which should it reject?

## Prior art

Server-side apply records, per manager, the set of field paths it applied, in `managedFields` inside the object. Paths carry no values, so ownership changes only when a write passes through the API server. Its schema markers (`atomic`, `set`, `map` with key fields, granular maps) are the model meros's identities follow. Its record of paths without values drifts from live values when the server strips a field: `omitempty` empties cause permanent conflicts (kubernetes/kubernetes#128924), a stripped value is materialized again from its ownership entry (argoproj/argo-cd#28861), `ExtractInto` crashes on `Secret.stringData` (kubernetes/kubernetes#141153), and an empty container cannot be told from a formerly atomic one (structured-merge-diff#191).

Treating omission as deletion, with no create-only policy, drives a long run of incidents: emptying a container yields `null` (kubernetes/kubernetes#134902, #104694), a fix for that was reverted in Kubernetes 1.36 (structured-merge-diff#331), an explicit `[]` takes four applies to settle (kubernetes/kubernetes#143853), and dropping a controller's last finalizer removes the API server's own finalizers and deletes the object (kubernetes/kubernetes#143637). Comparing numbers through `float64` aliases distinct integers above 2^53 (kubernetes/kubernetes#143942, #143943). Named managers strand fields when a tool hands over to another (kubernetes/kubernetes#131476, argoproj/argo-cd#18251) and make a tool conflict with itself (helm/helm#31516). Force covers a whole request, which pushed Flux to build per-field ignore rules outside server-side apply (fluxcd/pkg#1157) and made Helm's adoption flag unusable without forcing every resource (helm/helm#31510).

Augeas parses a file into a tree, re-parses the original text at save time into a skeleton of deleted text plus a dictionary keyed by node label, and replays that skeleton around the edited tree. This is Boomerang's dictionary lens. Keying skeletons by label shifts formatting across every later sibling with the same label when one is removed (hercules-team/augeas#450, #244). Its typechecker is off by default because it is expensive, its stock lenses cannot model the formats meros edits (the TOML lens caps arrays at two dimensions, #715, #742; the YAML lens covers a two-level subset, #525), its save re-reads the file without checking whether it changed, and it keeps no record across runs. It does expose node spans (`aug_span`) and skips writing a file whose bytes did not change.

Lens theory names what meros's verification already does. Re-parsing the edited bytes and comparing values is a runtime check of PutGet (Foster et al. 2007); short-circuiting an empty edit gives byte-exact GetPut. Quotient lenses (Foster, Pilkiewicz, Pierce 2008) give the contract for any future per-path normalization: one idempotent function shared by hashing, comparison and verification, applied only on comparison so equivalent bytes are never rewritten. Matching lenses (Barbosa et al. 2010) show that any alignment returning the identity on unchanged lists keeps both laws, so alignment is a separate choice from correctness.

Recent in-place editors converge on the same moves. drift-rs (includeamin/drift-rs#14) shares an equality-based list alignment between TOML and YAML and reads every edit back. spaceman (anomalyco/spaceman#585) matches TOML arrays by position or longest common subsequence, checks typed read-back, and skips identical writes. prettier fails when a comment goes unprinted. None keeps an ownership record. dfm (stevencarpenter/dotfiles-manager#61) keeps a ledger for Claude Code settings and adopts equal values, but writes the file back with sorted keys; apm keeps per-file hashes. chezmoi and home-manager own whole files.

## Where meros stands

v0.5.1 edits TOML and JSONC in place and rebuilds YAML. Its record holds unit hashes, the containers it created, and the comments it wrote.

Seven scenarios drop a comment silently:

1. A declared comment that matches one the user already wrote is recorded as the tool's, so changing the declaration later deletes the user's comment.
2. Replacing a TOML array of tables with `[]` or a list of non-tables drops every comment inside it.
3. A TOML table merge that drops a key loses the key's trailing comment.
4. Removing a TOML scalar loses its trailing comment.
5. Replacing a TOML table with a scalar loses the comment on its header.
6. Removing the last member of a JSONC object loses its trailing comment.
7. Removing a JSONC member loses a block comment before it.

TOML array merges match elements by index, so removing the first element shifts each comment onto its neighbour while the plan reports `Replaced`. Comment edits are planned on units the tool does not own. A comment the TOML adapter cannot place on a single-line array leaves an edit that rewrites identical bytes on every run. Declared comments on reshaped values and on creates inside nested lists land a run late. YAML re-renders every scalar, so any owned change to a workflow rewrites each `run: |` block as a quoted string.

## Design

Comments follow Decision 1. A declared comment the file already holds is recorded only if the record already has it, or if its slot was empty before the run and the tool wrote it. The tool writes no comment into a slot holding one it does not own. `adopt` takes over held declared comments above a value as it already does for comments ending its line. Only `Owned` entries count as the tool's; the comment records of a `CreateOnly` unit stay while the unit is declared, as its hash does, and go when it is released, leaving the comment in the file as a released value stays.

Every adapter moves a removed or replaced unit's comments rather than dropping them, as YAML already does: TOML carries a removed key's trailing comment with its leading one, and carries a replaced table's header comment onto the scalar or list that replaces it; JSONC carries the trailing and block comments of a removed member. The array-of-tables case moves its comments the same way.

When the edited bytes equal the read bytes, nothing is written. Reshaped values and creates inside nested lists report where they land, so their declared comments go in on the first run. Untouched YAML scalars keep their source text, block scalar bodies re-indented to their new position.

`Path` and `UnitKey` expose their segments and prefix tests. Force selected by path prefix is planned separately.

## Gains

| Scenario | v0.5.1 | After |
|---|---|---|
| Declared comment matching the user's, then changed | user's comment deleted | user's comment kept |
| Comment of a removed TOML key, scalar or JSONC member | dropped | moved to the next sibling |
| TOML array of tables replaced by `[]` | inner comments dropped | moved |
| TOML table replaced by a scalar | header comment dropped | carried onto the scalar |
| Comment on a unit the tool does not own | may be written or removed | untouched |
| Comment that cannot be placed | identical bytes rewritten every run | nothing written |
| Declared comment on a reshaped value | lands on the second run | lands on the first |
| Owned change in a YAML workflow | every scalar re-rendered | untouched scalars keep their text |
| Declared comment above an adopted value | stays foreign, new one stacks | taken over |

## Costs

- A declared comment that matches one the user wrote stays the user's: the tool never updates it, and `gens sync --check` reports it aligned.
- After `adopt`, a user's comment above a value that differs from the declared text stays theirs, and the declared comment goes above it.
- Two identical comment texts in one container cannot be told apart.
- YAML still normalizes indentation, flow style and blank lines.
- TOML arrays still shift comments when elements are inserted or removed.
- meros shares four costs with server-side apply: values an app rewrites into its own form conflict on every run; an app that wipes owned values needs force; force covers the whole call until selection by path lands; a fresh machine whose values differ needs force or adopt once per value.

## Positioning

meros joins the two halves the field built separately: in-place editors that verify their output but keep no record (drift-rs, spaceman, mise), and ledgers that know what they wrote but rewrite the file (dfm, apm). Server-side apply is the record half on a server; Augeas is the editing half without a record. chezmoi and home-manager own whole files.

## Decisions

1. A declared comment the file already holds is recorded only if the record has it or the tool wrote it into an empty slot; the tool writes no comment into a slot holding one it does not own; `adopt` takes over held comments above a value (G1). Rejected: taking over a held comment whenever its unit is owned, which still deletes the user's comment when the value is rewritten.
2. Only `Owned` entries count as the tool's for comments; a `CreateOnly` unit keeps its comment records while declared and drops them on release (G1, G3). Rejected: counting `Seeded` entries, which relabels a seeded comment the tool no longer manages.
3. Adapters move a removed or replaced unit's comments in every format (G1, G4). Rejected: forceable conflicts for these cases, which keep the comment only by stopping the apply.
4. Declared-comment ownership stays in meros with decisions 1–3 (G1, G5). Rejected: removing it, which would leave version comments on pinned values stale after every bump in gens, its one consumer.
5. Byte-identical writes are skipped, and declared comments on reshaped values and nested creates land on the first run (G2).
6. Untouched YAML scalars keep their source text (G4). Rejected: a lossless YAML CST now, an external young dependency with its own comment bugs, kept as an open question.
7. `Path` and `UnitKey` expose segments and prefix tests (G5). Rejected: spans, an ownership-status query and a recorded flag on `ForeignEdit`; spans need parser changes in all three adapters and cannot serve an editor on text that does not parse, status is computable from `units` and `Entry::owned`, and the flag replaces one lookup with a breaking change.
8. Force selected by path prefix is planned as its own scope (G1, G5). Rejected: force for the whole call only.
9. Open question 3 of `docs/study.md` closes for values: two meros tools on one file conflict in both directions through their hashes (G1). A lock shared by independent tools stays open.
10. meros takes none of: path-only records, named managers, omission as deletion, ignore filters, inferred migration between atomic and granular, numeric coercion through floating point, Augeas's lens language and label-keyed skeletons, its unchecked save, fuzzy matching for identity, or normalization that rewrites equivalent bytes (G1–G4). Rejected: a check that the edit kept every unowned comment, which fails valid removals and blocks even forced applies; a shared longest-common-subsequence alignment, which loses comments on reversed YAML lists that the current matcher keeps.

## Open questions

1. A comment-survival check that never blocks a forced apply, and comment identity strong enough to detect a comment moved onto the wrong element.
2. Comment attachment when TOML or JSONC list elements are inserted, removed or reordered.
3. Compound merge for JSONC.
4. A lossless YAML CST, if one passes meros's YAML scenarios.
5. Enforcing a value an app rewrites into its own form; `CreateOnly` already covers values seeded once.
6. Composite keys, each key field required or defaulted.
7. Closed for values the tool wrote, open for adopted containers (`docs/identity-change-study.md`).
8. Identity by part of a string, the compare-then-rename window, and `-0.0` and datetime spellings in a future hash scheme.
9. A lock shared by independent tools.

## Sources

- Kubernetes: `kubernetes-sigs/structured-merge-diff` `fieldpath/set.go`, `fieldpath/serialize.go`, `schema/elements.go`, `typed/tofieldset.go`, `typed/merge.go`, `typed/compare.go`, `typed/remove.go`, `typed/helpers.go`, `typed/typed.go`, `value/value.go`, `merge/update.go`; KEP-555; `api-conventions.md`; `meta/v1/types.go`
- Kubernetes issues: kubernetes/kubernetes #104694, #106388, #113482, #114613, #122130, #128924, #131476, #134226, #134902, #141153, #143637, #143853, #143942, #143943; structured-merge-diff #115, #130, #191, #204, #234, #235, #263, #273, #331, #336
- Adopters: helm/community HIP-0023, helm/helm #31510, #31516, #33028; fluxcd/flux2 #2386, #5715; fluxcd/pkg #1157, #1276; fluxcd/kustomize-controller #778; argoproj/argo-cd #9678, #11143, #18251, #22151, #28861; kubernetes-sigs/controller-runtime #3183
- Augeas: Lutterkort, "Augeas — a configuration API" (OLS 2008); `hercules-team/augeas` `doc/lenses.tex`, `doc/unambig.tex`, `src/lens.c`, `src/get.c`, `src/put.c`, `src/augeas.h`, `src/transform.c`, `lenses/util.aug`, `lenses/toml.aug`, `lenses/yaml.aug`, `lenses/json.aug`; issues #99, #144, #244, #351, #362, #420, #450, #525, #664, #667, #686, #699, #706, #715, #742, #753, #811, #820, #830, #915
- Lens theory: Foster, Greenwald, Moore, Pierce, Schmitt, "Combinators for Bidirectional Tree Transformations" (TOPLAS 2007); Foster, Pilkiewicz, Pierce, "Quotient Lenses" (ICFP 2008); Bohannon, Foster, Pierce, Pilkiewicz, Schmitt, "Boomerang: Resourceful Lenses for String Data" (POPL 2008); Barbosa, Cretin, Foster, Greenberg, Pierce, "Matching Lenses" (ICFP 2010); Zhu, Yang, Ko, Hu, "Retentive Lenses" (arXiv:2001.02031); Boomerang manual; BiGUL
- Editors: libelektra `augeas`, `toml`, `yamlcpp` plugins and #3297, #3504; `toml_edit` #163, #267, #762, #818, #1083, #1214; `jsonc-parser` #78; `jelmer/yaml-edit` `DESIGN.md`, #160, #221, #222, #249, #278; `zizmorcore/zizmor` `yamlpath`, `yamlpatch`; includeamin/drift-rs #14; anomalyco/spaceman #585; prettier `ensureAllCommentsPrinted` and `--debug-check`; psf/black AST check
- Ledgers: stevencarpenter/dotfiles-manager #61; microsoft/apm
- meros v0.5.1 source and scenarios; gens v0.1.19 `sync.rs`, `explain.rs`, `locate.rs`, `target.rs`, `unit.rs`, `declaration.rs`; taxis scope (`apply --force <target[#path]>`)
