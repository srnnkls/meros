# A frontmatter format

Status: Proposed 2026-12-14.

## Summary

gens writes values into TOML, JSON and YAML files and writes any other file whole. A Markdown file the project writes cannot take one value from a package: owning it whole takes the body from the project, and leaving it to hand edits leaves the value unchecked. The first case is scrut: every document names its fixture shell in frontmatter, `shell: tests/scrut/fixture`, which must follow loqui's `scrut.dir` and `scrut.file`.

The design adds a fourth format to meros: a frontmatter block is a YAML file at a byte range of a Markdown file. gens edits the block with meros' YAML engine and copies everything after it back byte for byte. A file whose block readers could disagree on is refused. A package selects the documents it writes into by filtering a literal glob with a package value the project can narrow.

## Question

How should gens manage the YAML frontmatter of a Markdown file as values, leaving the body to the project: where the format lives, how a file gets it, what happens to a file without a block, and which edge cases need rules?

Goals: G1 composition, one source per unit; G2 units traceable in `trace` and hover; G3 no templating; G4 the body kept byte for byte, block keys and comments kept; G5 errors caught at sync and by `--check`; G6 targets gens manages; G7 rules an author must know; G8 manual steps after an update (`docs/study.md`).

## Prior art

- yq's front-matter mode is the only editor that splices: it edits the YAML and appends the rest of the file unchanged (`printer.SetAppendix(reader)`). It does no detection, so a file without a block has its first lines read as YAML; that failed until yq PR #2998.
- Obsidian's `processFrontMatter`, gray-matter and python-frontmatter rebuild the block from parsed data. Obsidian: "We do this by converting YAML into a JS object, which means it lose all of its YAML specific formatting and comments." python-frontmatter's `dumps` "re-serializes the whole file ... which normalizes the body" (CRLF to LF, final newline dropped).
- Readers disagree on the block. micromark has the only grammar: three dashes, optional trailing spaces or tabs, and "It must have a closing fence." Jekyll, Pandoc, gray-matter and skills-ref require the opener on line 1. scrut matches `line == "---"` exactly, skips blank lines (`trim().is_empty()`) before it, and reads every block before the content, the last winning. yq, Hugo and gray-matter close on any line starting with `---`.
- Incidents: a BOM hid an existing block and a tool "prepends a new one and demotes the original into the body" (weav #87); gray-matter wrote no block for empty data and the body's leading rule was then read as one (agentos #265); prettier emptied a block and Jekyll dropped the page (prettier #4390); mdformat turned `SKILL.md` frontmatter into "a thematic break and a heading"; Hugo 0.152.0's YAML 1.2 parser made `yes/no/on/off` strings "across configuration files and page front matter".
- No tool co-owns frontmatter per key. The closest are whole-file writers racing: Templater against `processFrontMatter`, where a value set is "almost immediately ... reversed again".

## Where gens stands

- Formats come from the extension (`src/unit.rs:37`); `.md` has none, and a record output to it fails: "gens writes values into TOML, JSON and YAML; any other file is written whole, as text" (`tests/scrut/sync.md:894`).
- meros reads YAML with saphyr's event API, edits a tree and renders the document: scalars and comments survive, layout is re-rendered in block style (`meros/src/format/yaml.rs:31-42`, `:573-669`). Parse and edit take a byte slice; plan re-parses written bytes and compares values (`plan.rs:224-233`). meros hashes units, never whole files (`value.rs:107`). It already quotes YAML 1.1 lookalikes it writes (`yaml.rs:539-548`).
- `Format` is exhaustive (`format/mod.rs:13`); gens matches it in `locate.rs:41-45`.
- `gens.glob` patterns must be literal: gens scans the sources for static field accesses before evaluating (`src/files.rs:161-190`), and study decision 9 rejected staged evaluation.
- Lineage walks record literals only (`src/registry.rs:546-606`): an `outputs` computed by `std.record.map` gets one binding per file, and trace cannot name the package value behind it.

## Design

### The block

A frontmatter block is a YAML file at a byte range; gens never writes outside it. Line-1 readers and scrut agree on a block only when it opens on line 1 and nothing block-like follows, so gens edits that block and refuses every file where they could disagree. Blank means Rust's `str::trim` is empty, Unicode whitespace included, as scrut counts it.

| File | gens |
|---|---|
| line 1 exactly `---` (optional `\r`), closed by a later exact `---` | edits the block |
| no line before the first content trims to a dash run or `+++` | inserts `---\n…---\n` at byte 0; the body is unchanged |
| another line before the first content trims to a dash run or `+++`: an opener after blank lines, `--- `, `----`, `+++` | refuses |
| the first non-blank line after the closer is exactly `---` (a second block) | refuses |
| the opener is unclosed, or the block is not one YAML mapping | refuses |
| a BOM before the opener | refuses |
| `---` later in the body | body |
| absent | creates it with the block only |
| the last managed key removed | the block stays, `---\n---\n`; a file gens created that holds only that block goes, as an emptied file gens created goes today |

A refusal names the file and the line, like other refusals, and leaves the file alone. Inside the block, keys and comments are kept and the layout is meros' YAML rendering, the guarantee a `.yaml` file has today. The body's bytes, line endings included, are never touched.

### Which files

`.md` and `.markdown` take the format. A record output to one lands in its frontmatter: the one rule an author learns.

### Selecting documents

A package filters a literal glob by a package value, and the project narrows it with a list:

```nickel
scrut.documents | default =
  gens.glob."**/*.md"
  |> std.record.filter (fun path _ =>
    std.string.length path > std.string.length scrut.dir + 1
    && std.string.substring 0 (std.string.length scrut.dir + 1) path == "%{scrut.dir}/")
  |> std.record.fields,
outputs = scrut.documents
  |> std.array.map (fun path => { "%{path}" = { shell = "%{scrut.dir}/%{scrut.file}" } })
  |> std.record.merge_all,
```

`scrut.documents = ["tests/scrut/sync.md"]` in `gens.ncl` takes one document. `scrut.dir` is a relative path without a trailing slash and not `.`; a contract refuses the rest, which would select nothing.

### In gens and meros

- meros: `Format::Frontmatter`, the split, the splice and the block rules around `yaml::parse` and `yaml::edit`; a breaking release.
- gens: the extension mapping, locate and LSP offsets shifted by the block's start (`keys_at` takes the slice it is given), `remove_empty` learning the empty block, the `.md` error text, tests.

## Gains

- A document runs in its fixture however scrut is launched from the project root: through the task, `scrut test tests/scrut/x.md`, an editor.
- A missing or stale `shell:`, after a document is added or `scrut.dir` changes, is drift `sync` fixes and `--check` reports (G5, G8).
- Every key is a unit: `trace`, hover, conflict lines and `--keep`/`--replace`/`--adopt` work on frontmatter as on YAML (G2, G4).
- Other Markdown headers become targets: skill files, docs (G6).

## Costs

- A breaking meros release, then gens.
- Five refusal cases an author can meet (G7).
- `**/*.md` reads every Markdown file into evaluation: 168 in this repository, 82 of them under `.worktrees/`, to write 4.
- Trace names the output, not `scrut.dir`, for a computed `outputs` (open question 1).
- scrut resolves `shell` against the launch directory; a run from elsewhere fails, with or without this design.

## Positioning

The splice is yq's. Per-key ownership of frontmatter, with lineage and conflict reporting among several writers, appears in no tool found. The block rule is the intersection of the readers' rules, not any one reader's.

## Decisions

| # | Decision | Goals | Recommendation | Rejected |
|---|---|---|---|---|
| F1 | Manage frontmatter as a meros format, a YAML file at a byte range spliced back | G2, G4, G5, G6 | adopt | `scrut test --shell` from the package's mise task: cheapest, but a document run outside the task has no fixture, and the user turned it down ("no, do it via frontmatter Template?"); each document as whole text, which takes the body |
| F2 | The block rule: edit a line-1 block, refuse every file readers could read differently | G4, G5 | adopt | scrut's rule (blank lines skipped, last block wins), which manages blocks line-1 readers never see; the consensus rule allowing trailing whitespace, which scrut rejects |
| F3 | `.md` and `.markdown` take the format | G6, G7 | adopt | content sniffing, which makes a file's format change with its first line |
| F4 | Documents chosen by a package value filtering a literal glob, narrowed by a list | G1, G7 | adopt | globs built from package values, which need staged evaluation (decision 9) |
| F5 | Blocks are never deleted; a file gens created holding only an empty block goes | G4 | adopt | removing a block gens inserted once empty, which needs a new record of the insertion and contradicts readers that need the block |
| F6 | The tropos scrut skill's frontmatter rule stays until gens ships F1, then says the package writes `shell` | G8 | adopt | dropping it now |

## Open questions

1. Lineage through a computed `outputs`: a core layout with literal outputs, or bindings that see through `std.record.map`.
2. Line endings inside the block of a CRLF file: the file's, or LF.
3. `.scrut` and `.mdx`.
4. skills-ref splits on any `---` substring, so a `SKILL.md` value holding `---` breaks loading: quote, refuse, or leave it to the author.

## Sources

- yq front-matter mode and PR #2998; Obsidian forum #65851, #80301; python-frontmatter, hugo-frontmatter-mcp #33, markdown-vault-mcp #2550; gray-matter, AskDB #746, agentos #265; weav #87; prettier #4390; coffee-chan #197; Hugo 0.152.0 via the Docsy upgrade guide; micromark-extension-frontmatter; Jekyll, Pandoc, Zola docs; Agent Skills reference parser (skills-ref); facebookincubator/scrut `src/parsers/markdown.rs`, scrut #62.
- meros v0.5.1: `src/format/yaml.rs`, `src/format/mod.rs`, `src/plan.rs`, `src/value.rs`, `src/apply.rs`.
- gens: `src/unit.rs`, `src/files.rs`, `src/registry.rs`, `src/locate.rs`, `src/lsp.rs`, `src/sync.rs`, `tests/scrut/sync.md`.
