# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.8.1](https://github.com/srnnkls/meros/compare/v0.8.0...v0.8.1) - 2026-12-27

### Features

- Edit YAML in place and write every format by the same rules ([#28](https://github.com/srnnkls/meros/pull/28))


## [0.8.0](https://github.com/srnnkls/meros/compare/v0.7.0...v0.8.0) - 2026-12-27

### Features

- [**breaking**] Make a refined element's identity field a unit of its own

### Bug Fixes

- Count a set element the list holds several times as there


## [0.7.0](https://github.com/srnnkls/meros/compare/v0.6.0...v0.7.0) - 2026-12-23

### Features

- Tell the record a plan leaves
- [**breaking**] Let a value the tool wrote change its identity

### Bug Fixes

- Keep a JSON list or object on one line when its members change

### Documentation

- Decide what happens to a value whose path changes its identity


## [0.6.0](https://github.com/srnnkls/meros/compare/v0.5.2...v0.6.0) - 2026-12-15

### Features

- [**breaking**] Force the value conflicts a caller's predicate selects
- Force a target's value conflicts under the path prefixes listed for its file
- [**breaking**] Read a unit key's segments and reject a non-canonical one
- Read a path's segments and test it against a prefix
- [**breaking**] Model path segments and force selected by path prefix

### Documentation

- Describe the unit key check as the form it tests
- Document unit key segments, prefix tests and Force::Within


## [0.5.2](https://github.com/srnnkls/meros/compare/v0.5.1...v0.5.2) - 2026-12-15

### Bug Fixes

- Keep a comment between the last JSONC member and the bracket
- Judge a held comment after the removals too
- Leave a user's comment the value edits carry into a declared slot
- Keep a comment between a removed JSONC member and its comma
- Read YAML in linear time
- Judge a held comment where the value edits leave it
- Move the comment ending a removed TOML table's header
- Plan the comments of a seeded value that Enforce rewrites
- Put no comments inside a TOML inline table
- Keep the source text of untouched YAML scalars
- Skip identical writes and place comments on the first run
- Keep the comments on a removed JSONC member's line
- Move the comments of removed and replaced TOML values
- Keep a user's comment that a declared comment matches theirs

### Documentation

- Describe comment ownership and moved comments
- Decide what meros takes from Kubernetes field ownership and Augeas


## [0.5.1](https://github.com/srnnkls/meros/compare/v0.5.0...v0.5.1) - 2026-12-06

### Bug Fixes

- Let adopting take over a scalar where a declared table belongs


## [0.5.0](https://github.com/srnnkls/meros/compare/v0.4.0...v0.5.0) - 2026-12-06

### Features

- Report whether a target plan verified
- Plan documents held in memory

### Bug Fixes

- Let adopting a value take over the comments its declaration replaces


## [0.4.0](https://github.com/srnnkls/meros/compare/v0.3.4...v0.4.0) - 2026-12-05

### Features

- [**breaking**] Write the comments a declaration carries beside its values ([#16](https://github.com/srnnkls/meros/pull/16))


## [0.3.4](https://github.com/srnnkls/meros/compare/v0.3.3...v0.3.4) - 2026-12-05

### Features

- Keep the comments inside a YAML value when replacing it ([#14](https://github.com/srnnkls/meros/pull/14))


## [0.3.3](https://github.com/srnnkls/meros/compare/v0.3.2...v0.3.3) - 2026-12-05

### Bug Fixes

- Let a value the tool wrote change between list and scalar ([#12](https://github.com/srnnkls/meros/pull/12))


## [0.3.2](https://github.com/srnnkls/meros/compare/v0.3.1...v0.3.2) - 2026-12-05

### Bug Fixes

- Keep new list elements in declared order after the held ones ([#10](https://github.com/srnnkls/meros/pull/10))


## [0.3.1](https://github.com/srnnkls/meros/compare/v0.3.0...v0.3.1) - 2026-12-05

### Bug Fixes

- Show a table emptied by a forced replace ([#8](https://github.com/srnnkls/meros/pull/8))
- Write no header for a parent table created for a nested one ([#7](https://github.com/srnnkls/meros/pull/7))


## [0.3.0](https://github.com/srnnkls/meros/compare/v0.2.0...v0.3.0) - 2026-12-04

### Features

- [**breaking**] Refine one named member of a Members container

### Bug Fixes

- Remove tables emptied by retracted units ([#6](https://github.com/srnnkls/meros/pull/6))


## [0.2.0](https://github.com/srnnkls/meros/compare/v0.1.0...v0.2.0) - 2026-11-28

### Features

- Adopt existing values into a record
- [**breaking**] Keep comments in YAML targets


## [0.1.0](https://github.com/srnnkls/meros/releases/tag/v0.1.0) - 2026-11-26

### Features

- Read targets and apply plans safely
- Plan ownership outcomes
- Handle YAML targets
- Edit JSON and JSONC targets in place
- Edit TOML targets in place
- Derive units from documents and validate declarations
- Parse taxis paths and hash values under meros-1
- Model the meros domain as types

### Refactor

- Align the crate with the Rust guide

### Documentation

- Add the MIT license
- Document meros in the README
- *(study)* YAML timestamps hash as strings
- *(study)* Note the inline re-implementations of key ownership
- Decide the ownership model for values in shared files

### Testing

- Cover AC-1 to AC-32 with scenarios

### Miscellaneous Tasks

- Run the loqui gate on Linux and macOS
- Release meros from git tags, not crates.io
- Release meros with the loqui rust-release blueprint
- Adopt the loqui Rust blueprint lint gate
- *(phora)* Add apm and agent-bot-machine as reference resources

