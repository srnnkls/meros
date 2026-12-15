use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::comment::{Comment, Slot, Within};
use crate::error::PlanError;
use crate::format::{self, Document, Edit, Format, Notes, Step};
use crate::path::{Literal, Path, Segment};
use crate::record::{Entry, Record, Scheme};
use crate::schema::{Identity, Schema};
use crate::unit::{Current, Declared, Policy, Unit, UnitKey, derive, element_key, identify};
use crate::value::{Value, canonical_hash, canonical_json};
use crate::{FileState, Snapshot, TargetSnapshot};

/// Whether planning overrides value conflicts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Force {
    /// Value conflicts stay conflicts.
    #[default]
    Off,
    /// Value conflicts are written and reported as `Outcome::Forced`.
    On,
    /// Value conflicts of units under one of the prefixes listed for their target's file,
    /// compared as `PathBuf`s with `Target::file`, are written; the rest stay conflicts.
    Within(BTreeMap<PathBuf, Vec<Path>>),
}

/// A conflict cause that force overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueCause {
    /// The unit holds a value that is not mine and differs from the declared one.
    ForeignEdit,
    /// Another writer deleted a recorded value.
    ForeignDeletion,
    /// An owned compound value to replace or remove holds a comment; a YAML value only to
    /// remove, since a YAML replace keeps the comments inside.
    InnerComment,
}

/// Why a unit cannot be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// A value conflict, which force overrides.
    Value(ValueCause),
    /// Several elements or members share the unit's identity.
    Duplicate,
    /// A parent holds a non-table value.
    ScalarParent,
    /// The container is not the kind the unit's identity needs.
    WrongContainerKind,
    /// The current value has no canonical projection.
    Unhashable,
}

/// A unit that cannot be written, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// The conflicting unit.
    pub unit: UnitKey,
    /// Why it conflicts.
    pub cause: Cause,
}

/// What a plan does to one unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The unit's value stays as it is; its record entry is kept only while
    /// the unit is mine or seeded.
    Unchanged,
    /// The unit is written where nothing was.
    Created,
    /// The unit's owned value is replaced.
    Replaced,
    /// The unit's owned value is removed.
    Removed,
    /// The record entry is dropped; the file keeps the value.
    Released,
    /// A value conflict written under force.
    Forced(ValueCause),
    /// The unit is not written.
    Conflict(Conflict),
}

/// A non-blocking report on a target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// The record's scheme is missing or unknown, so it counts as no record.
    RecordSchemeUnknown,
}

/// The whole apply, built without I/O even when conflicts exist.
#[derive(Debug)]
pub struct Plan {
    pub(crate) targets: Vec<TargetPlan>,
}

/// One target's part of a plan.
#[derive(Debug)]
pub struct TargetPlan {
    pub(crate) read: TargetSnapshot,
    pub(crate) outcomes: BTreeMap<UnitKey, Outcome>,
    pub(crate) notices: Vec<Notice>,
    pub(crate) write: Option<Vec<u8>>,
    pub(crate) verification: Verification,
    pub(crate) record: Record,
}

/// Whether the re-parsed new document differs from the old one only in planned units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verification {
    Verified,
    Failed,
}

impl Plan {
    /// Every target's outcomes and notices, in snapshot order.
    pub fn targets(&self) -> impl Iterator<Item = &TargetPlan> {
        self.targets.iter()
    }

    /// New contents of every target the apply writes.
    pub fn documents(&self) -> impl Iterator<Item = (&std::path::Path, &[u8])> {
        self.targets.iter().filter_map(|target| {
            target
                .write
                .as_deref()
                .map(|bytes| (target.read.target.file.as_path(), bytes))
        })
    }

    /// Every unforced conflict across all targets.
    pub fn conflicts(&self) -> impl Iterator<Item = &Conflict> {
        self.targets
            .iter()
            .flat_map(|target| target.outcomes.values())
            .filter_map(|outcome| match outcome {
                Outcome::Conflict(conflict) => Some(conflict),
                _ => None,
            })
    }
}

impl TargetPlan {
    /// The target's file as declared.
    #[must_use]
    pub fn file(&self) -> &std::path::Path {
        &self.read.target.file
    }

    /// Every unit's outcome, conflicts included.
    #[must_use]
    pub fn outcomes(&self) -> &BTreeMap<UnitKey, Outcome> {
        &self.outcomes
    }

    /// Whether the re-parsed new document differs from the old one only in planned units;
    /// `apply` refuses a plan with a target that fails it.
    #[must_use]
    pub fn verified(&self) -> bool {
        self.verification == Verification::Verified
    }

    /// The target's non-blocking reports.
    #[must_use]
    pub fn notices(&self) -> &[Notice] {
        &self.notices
    }
}

/// Decides every unit's outcome and builds each target's new document and record.
///
/// # Errors
///
/// Fails when `force` selects a file no target names, or an adapter cannot produce a
/// target's new document.
pub fn plan(snapshot: &Snapshot, force: &Force) -> Result<Plan, PlanError> {
    known_force_targets(snapshot, force)?;
    let targets = snapshot
        .targets
        .iter()
        .map(|read| plan_target(read, force))
        .collect::<Result<_, _>>()?;
    Ok(Plan { targets })
}

fn plan_target(read: &TargetSnapshot, force: &Force) -> Result<TargetPlan, PlanError> {
    let target = &read.target;
    let absent = Document {
        value: Value::Map(BTreeMap::new()),
        commented: BTreeSet::new(),
        annotated: BTreeSet::new(),
        duplicated: BTreeSet::new(),
        notes: BTreeMap::new(),
    };
    let (bytes, document) = match &read.file {
        FileState::Present {
            bytes, document, ..
        } => (bytes.as_slice(), document),
        FileState::Absent => (&[][..], &absent),
    };
    let no_record = Record::default();
    let (recorded, notices) = match target.record.scheme {
        Scheme::Meros1 => (&target.record, Vec::new()),
        Scheme::Unknown => (&no_record, vec![Notice::RecordSchemeUnknown]),
    };

    let units = derive(&target.schema, &target.declaration, document, target.format);
    let current: Vec<(&Unit, Option<Vec<Hop>>)> =
        units.iter().map(|unit| (unit, hops(&unit.key))).collect();
    let mut planner = Planner::new(document, target.format, force, recorded);
    for (unit, hops) in &current {
        let entry = recorded.entries.get(&unit.key).copied();
        planner.unit(unit, hops.as_deref(), entry);
    }
    for (key, entry) in &recorded.entries {
        if current.iter().all(|(unit, _)| unit.key != *key) {
            planner.recorded(key, *entry, &target.schema, &current);
        }
    }

    let mut edits = planner.edits();
    if planner.candidates.iter().any(|candidate| candidate.fresh) {
        let values: Vec<Edit> = edits
            .iter()
            .filter(|edit| {
                matches!(
                    edit,
                    Edit::Replace { .. } | Edit::Create { .. } | Edit::Remove { .. }
                )
            })
            .cloned()
            .collect();
        if let Some(valued) = format::edit(target.format, bytes, &values)
            .ok()
            .and_then(|valued| format::parse(target.format, &valued).ok())
            && planner.leave_held(&valued)
        {
            edits = planner.edits();
        }
    }
    let (write, verification) = if edits.is_empty() {
        planner.own_comments(document);
        (None, Verification::Verified)
    } else {
        let written =
            format::edit(target.format, bytes, &edits).map_err(|source| PlanError::Edit {
                file: target.file.clone(),
                source,
            })?;
        let parsed = format::parse(target.format, &written).ok();
        if let Some(parsed) = &parsed {
            planner.own_comments(parsed);
        }
        let verified = !planner.unresolved
            && parsed.is_some_and(|parsed| {
                expected(&document.value, &edits)
                    .is_some_and(|expected| same(&expected, &parsed.value, target.format))
            });
        let verification = if verified {
            Verification::Verified
        } else {
            Verification::Failed
        };
        let unchanged = verified && written == bytes;
        ((!unchanged).then_some(written), verification)
    };
    let containers = planner.containers();
    Ok(TargetPlan {
        read: read.clone(),
        outcomes: planner.outcomes,
        notices,
        write,
        verification,
        record: Record {
            scheme: Scheme::Meros1,
            containers,
            entries: planner.entries,
            comments: planner.comments,
        },
    })
}

/// One step of a unit key: a map key, a keyed element, or a set element by its canonical JSON.
#[derive(Debug, Clone, PartialEq)]
enum Hop {
    Key(String),
    Select { field: String, literal: Literal },
    Element(String),
}

impl Hop {
    fn in_list(&self) -> bool {
        !matches!(self, Self::Key(_))
    }

    fn matches(&self, element: &Value, format: Format) -> bool {
        match self {
            Self::Select { field, literal } => identify(element, field).as_ref() == Some(literal),
            Self::Element(json) => element_key(element, format).as_ref() == Some(json),
            Self::Key(_) => false,
        }
    }
}

/// Parses a unit key: a path, optionally ending in a set element `[=<canonical JSON>]`.
fn hops(key: &UnitKey) -> Option<Vec<Hop>> {
    let text = key.as_str();
    let (path, element) = text
        .strip_suffix(']')
        .and_then(|inner| {
            inner.rmatch_indices("[=").find_map(|(at, _)| {
                let path = Path::parse(&text[..at]).ok()?;
                Some((path, Some(Hop::Element(inner[at + 2..].to_owned()))))
            })
        })
        .or_else(|| Some((Path::parse(text).ok()?, None)))?;
    path.segments
        .into_iter()
        .map(|segment| match segment {
            Segment::Key(key) => Some(Hop::Key(key)),
            Segment::Select { field, literal } => Some(Hop::Select { field, literal }),
            Segment::Any | Segment::Element(_) => None,
        })
        .chain(element.map(Some))
        .collect()
}

/// Where a unit's hops lead in a document.
enum Located<'a> {
    Present(Vec<Step>, &'a Value),
    /// The first `found` hops lead to `steps`; `length` is the list the next hop selects in.
    Missing {
        steps: Vec<Step>,
        found: usize,
        length: usize,
    },
    Duplicated,
}

fn locate<'a>(root: &'a Value, hops: &[Hop], format: Format) -> Located<'a> {
    let mut node = root;
    let mut steps = Vec::new();
    for (found, hop) in hops.iter().enumerate() {
        let next = match (hop, node) {
            (Hop::Key(key), Value::Map(members)) => members
                .get(key)
                .map(|member| (Step::Key(key.clone()), member)),
            (Hop::Select { .. } | Hop::Element(_), Value::List(elements)) => {
                let mut matching = elements
                    .iter()
                    .enumerate()
                    .filter(|(_, element)| hop.matches(element, format));
                match (matching.next(), matching.next()) {
                    (Some(_), Some(_)) => return Located::Duplicated,
                    (first, _) => first.map(|(index, element)| (Step::Index(index), element)),
                }
            }
            _ => None,
        };
        let Some((step, value)) = next else {
            let length = match node {
                Value::List(elements) => elements.len(),
                _ => 0,
            };
            return Located::Missing {
                steps,
                found,
                length,
            };
        };
        steps.push(step);
        node = value;
    }
    Located::Present(steps, node)
}

/// Whether a record entry outside the derived units is an atomic unit of the current schema:
/// neither a container, nor inside one other than through a refined element or member.
fn atomic(hops: &[Hop], schema: &Schema) -> bool {
    let mut form: Vec<Segment> = Vec::new();
    for hop in hops {
        let identity = schema
            .entries
            .iter()
            .find(|(path, _)| path.segments == form)
            .map(|(_, identity)| identity);
        match (hop, identity) {
            (Hop::Key(key), Some(Identity::Members))
                if !schema.names_member(
                    &[form.as_slice(), &[Segment::Key(key.clone())]].concat(),
                    &Identity::Members,
                ) =>
            {
                form.push(Segment::Any);
            }
            (Hop::Select { field, .. }, Some(Identity::Keyed(keyed))) if field == keyed => {
                form.push(Segment::Any);
            }
            (Hop::Key(key), _) => form.push(Segment::Key(key.clone())),
            _ => return false,
        }
    }
    form.last() != Some(&Segment::Any)
        && !schema.entries.iter().any(|(path, _)| {
            path.segments.starts_with(&form)
                || (form.starts_with(&path.segments)
                    && form.get(path.segments.len()) != Some(&Segment::Any))
        })
}

/// A write a decision asks for.
enum Write {
    Replace(Value),
    Create(Value),
    Remove,
}

#[derive(Default)]
struct Decision {
    outcome: Option<Outcome>,
    entry: Option<Entry>,
    write: Option<Write>,
}

/// Fails when `force` selects a file no target in `snapshot` names.
#[expect(unused_variables, reason = "implemented by PF-006")]
fn known_force_targets(snapshot: &Snapshot, force: &Force) -> Result<(), PlanError> {
    match force {
        Force::Off | Force::On => Ok(()),
        #[expect(clippy::todo, reason = "implemented by PF-006")]
        Force::Within(_) => todo!(),
    }
}

/// One unit's inputs to the decision table.
struct Decide<'a> {
    unit: &'a Unit,
    entry: Option<Entry>,
    commented: bool,
    /// Whether the value in the unit's place is one the tool wrote when the unit had another
    /// shape: a container of its recorded units, or a scalar it recorded above the unit.
    reshaped: bool,
    force: &'a Force,
    format: Format,
}

impl Decide<'_> {
    fn hash(&self, value: &Value) -> Option<[u8; 32]> {
        canonical_hash(value, self.format).ok()
    }

    fn mine(&self) -> bool {
        match (&self.entry, &self.unit.current) {
            (Some(entry), Current::Present(value)) => {
                self.hash(value).as_ref() == Some(entry.hash())
            }
            (None, Current::Present(_)) => self.reshaped,
            _ => false,
        }
    }

    fn decide(&self) -> Decision {
        match &self.unit.declared {
            None => self.undeclared(),
            Some(Declared {
                value,
                policy: Policy::CreateOnly,
                ..
            }) => self.create_only(value),
            Some(Declared {
                value,
                policy: Policy::Enforce,
                ..
            }) => self.enforce(value),
        }
    }

    fn undeclared(&self) -> Decision {
        match self.entry {
            None => Decision::default(),
            Some(Entry::Owned { .. }) if self.mine() => {
                if self.commented {
                    self.value_conflict(ValueCause::InnerComment, Write::Remove, None)
                } else {
                    decision(Outcome::Removed, None, Some(Write::Remove))
                }
            }
            Some(_) => decision(Outcome::Released, None, None),
        }
    }

    fn create_only(&self, value: &Value) -> Decision {
        if let Some(entry) = self.entry {
            let seeded = Entry::Seeded {
                hash: *entry.hash(),
            };
            return decision(Outcome::Unchanged, Some(seeded), None);
        }
        match &self.unit.current {
            Current::Absent => match self.hash(value) {
                Some(hash) => decision(
                    Outcome::Created,
                    Some(Entry::Seeded { hash }),
                    Some(Write::Create(value.clone())),
                ),
                None => self.conflict(Cause::Unhashable),
            },
            Current::UnderScalar => self.conflict(Cause::ScalarParent),
            Current::InWrongContainer => self.conflict(Cause::WrongContainerKind),
            Current::Present(_) | Current::Duplicated => decision(Outcome::Unchanged, None, None),
        }
    }

    fn enforce(&self, value: &Value) -> Decision {
        let Some(desired) = self.hash(value) else {
            return self.conflict(Cause::Unhashable);
        };
        let owned = Some(Entry::Owned { hash: desired });
        match &self.unit.current {
            Current::Duplicated => self.conflict(Cause::Duplicate),
            Current::UnderScalar | Current::InWrongContainer if self.reshaped => {
                decision(Outcome::Created, owned, Some(Write::Create(value.clone())))
            }
            Current::UnderScalar => self.conflict(Cause::ScalarParent),
            Current::InWrongContainer => self.conflict(Cause::WrongContainerKind),
            Current::Present(current) => match self.hash(current) {
                None => self.conflict(Cause::Unhashable),
                Some(hash) if hash == desired => {
                    let entry = self.mine().then_some(Entry::Owned { hash });
                    decision(Outcome::Unchanged, entry, None)
                }
                Some(_) => {
                    let replace = Write::Replace(value.clone());
                    let commented =
                        self.commented && !self.format.keeps_inner_comments(current, value);
                    match (self.mine(), commented) {
                        (true, false) => decision(Outcome::Replaced, owned, Some(replace)),
                        (true, true) => {
                            self.value_conflict(ValueCause::InnerComment, replace, owned)
                        }
                        (false, _) => self.value_conflict(ValueCause::ForeignEdit, replace, owned),
                    }
                }
            },
            Current::Absent => {
                let create = Write::Create(value.clone());
                if self.entry.is_some() {
                    self.value_conflict(ValueCause::ForeignDeletion, create, owned)
                } else {
                    decision(Outcome::Created, owned, Some(create))
                }
            }
        }
    }

    /// A conflict keeps the unit's entry under the kind its current policy gives it.
    fn conflict(&self, cause: Cause) -> Decision {
        let entry = self.entry.map(|entry| match self.unit.declared {
            Some(Declared {
                policy: Policy::CreateOnly,
                ..
            }) => Entry::Seeded {
                hash: *entry.hash(),
            },
            _ => Entry::Owned {
                hash: *entry.hash(),
            },
        });
        let conflict = Conflict {
            unit: self.unit.key.clone(),
            cause,
        };
        decision(Outcome::Conflict(conflict), entry, None)
    }

    fn value_conflict(&self, cause: ValueCause, write: Write, written: Option<Entry>) -> Decision {
        match self.force {
            Force::On => decision(Outcome::Forced(cause), written, Some(write)),
            Force::Off => self.conflict(Cause::Value(cause)),
            #[expect(clippy::todo, reason = "implemented by PF-006")]
            Force::Within(_) => todo!(),
        }
    }
}

fn decision(outcome: Outcome, entry: Option<Entry>, write: Option<Write>) -> Decision {
    Decision {
        outcome: Some(outcome),
        entry,
        write,
    }
}

/// A declared comment of the unit at `key`, reached by `hops`; `fresh` when the tool did not
/// own it before, with the index of the comment edit that puts it in, if any.
struct Candidate {
    hops: Vec<Hop>,
    key: UnitKey,
    comment: Comment,
    fresh: bool,
    edit: Option<usize>,
}

/// A list element created with every unit planned inside it.
struct NewElement {
    at: Vec<Step>,
    element: Option<Hop>,
    value: Value,
}

struct Planner<'a> {
    document: &'a Document,
    format: Format,
    force: &'a Force,
    recorded: &'a BTreeMap<UnitKey, Entry>,
    outcomes: BTreeMap<UnitKey, Outcome>,
    entries: BTreeMap<UnitKey, Entry>,
    /// The comments the tool owned before this plan, by unit.
    recorded_comments: &'a BTreeMap<UnitKey, Vec<Comment>>,
    /// The comments the tool owns after this plan, by unit: those someone took out while
    /// they stay declared, and those the written document holds as declared.
    comments: BTreeMap<UnitKey, Vec<Comment>>,
    /// The declared comments that the plan owns where the written document holds them.
    candidates: Vec<Candidate>,
    comment_edits: Vec<Edit>,
    replaces: Vec<(Vec<Step>, Value)>,
    creates: Vec<NewElement>,
    removals: Vec<(Vec<Hop>, Vec<Step>)>,
    /// The containers the tool created: those recorded, and those this plan creates.
    created: BTreeSet<UnitKey>,
    unresolved: bool,
}

impl<'a> Planner<'a> {
    fn new(document: &'a Document, format: Format, force: &'a Force, recorded: &'a Record) -> Self {
        Self {
            document,
            format,
            force,
            recorded: &recorded.entries,
            outcomes: BTreeMap::new(),
            entries: BTreeMap::new(),
            recorded_comments: &recorded.comments,
            comments: BTreeMap::new(),
            candidates: Vec::new(),
            comment_edits: Vec::new(),
            replaces: Vec::new(),
            creates: Vec::new(),
            removals: Vec::new(),
            created: recorded.containers.clone(),
            unresolved: false,
        }
    }

    fn unit(&mut self, unit: &Unit, hops: Option<&[Hop]>, entry: Option<Entry>) {
        let located = hops.map(|hops| locate(&self.document.value, hops, self.format));
        let read = match &located {
            Some(Located::Present(steps, _)) => Some(steps.clone()),
            _ => None,
        };
        let recorded = self.recorded_comments;
        let owned = recorded.get(&unit.key).map_or(&[][..], Vec::as_slice);
        let commented = read.as_ref().is_some_and(|steps| {
            self.document.commented.contains(steps) && self.foreign_comment(steps, owned)
        });
        let reshaped = entry.is_none()
            && match (&located, hops) {
                (Some(Located::Present(at, value)), Some(hops)) => {
                    self.recorded_within(&unit.key, hops, at, value)
                }
                (Some(Located::Missing { steps, found, .. }), Some(hops))
                    if matches!(
                        unit.current,
                        Current::UnderScalar | Current::InWrongContainer
                    ) =>
                {
                    self.recorded_scalar(&hops[..*found], steps)
                }
                _ => false,
            };
        let decide = Decide {
            unit,
            entry,
            commented,
            reshaped,
            force: self.force,
            format: self.format,
        };
        let decision = decide.decide();
        let mine = decide.mine() && matches!(decision.entry, Some(Entry::Owned { .. }));
        let conflicted = matches!(decision.outcome, Some(Outcome::Conflict(_)));
        let commenting = mine
            || matches!(
                decision.outcome,
                Some(Outcome::Created | Outcome::Removed | Outcome::Forced(_))
            );
        let kept = decision.entry.is_some() && !commenting;
        if let Some(outcome) = decision.outcome {
            self.outcomes.insert(unit.key.clone(), outcome);
        }
        if let Some(entry) = decision.entry {
            self.entries.insert(unit.key.clone(), entry);
        }
        let rewritten = matches!(decision.write, Some(Write::Replace(_) | Write::Remove));
        let placed = match decision.write {
            None => read.clone(),
            Some(write) => self.write(write, located, hops, reshaped),
        };
        if (conflicted || kept) && !owned.is_empty() {
            self.comments.insert(unit.key.clone(), owned.to_vec());
        } else if commenting && !conflicted {
            self.comment(
                unit,
                hops,
                owned,
                read.as_deref(),
                placed.as_deref(),
                rewritten,
            );
        }
    }

    /// Plans a unit's value write; the unit's position once replaces and creates are done.
    fn write(
        &mut self,
        write: Write,
        located: Option<Located<'_>>,
        hops: Option<&[Hop]>,
        reshaped: bool,
    ) -> Option<Vec<Step>> {
        match (write, located, hops) {
            (Write::Replace(value), Some(Located::Present(at, _)), _) => {
                self.replaces.push((at.clone(), value));
                Some(at)
            }
            (Write::Remove, Some(Located::Present(at, _)), Some(hops)) => {
                self.removals.push((hops.to_vec(), at));
                None
            }
            (Write::Create(value), Some(Located::Missing { steps, found, .. }), Some(hops))
                if reshaped =>
            {
                self.reshape(steps, hops, found, value)
            }
            (
                Write::Create(value),
                Some(Located::Missing {
                    steps,
                    found,
                    length,
                }),
                Some(hops),
            ) => {
                let parents = found..hops.len().saturating_sub(1);
                self.created.extend(
                    parents
                        .filter(|&depth| matches!(hops[depth], Hop::Key(_)))
                        .filter_map(|depth| address(&hops[..=depth])),
                );
                self.create(steps, &hops[found..], length, value)
            }
            _ => {
                self.unresolved = true;
                None
            }
        }
    }

    /// Plans the comments of a unit, read at `read` and placed at `placed` once the value is
    /// written: owned comments still held are taken out when the value is rewritten or they
    /// are no longer declared; an owned comment someone took out or changed stays out and
    /// recorded while declared; declared comments go in at `placed` unless held already, and
    /// a held comment the tool does not own stays the user's.
    fn comment(
        &mut self,
        unit: &Unit,
        hops: Option<&[Hop]>,
        owned: &[Comment],
        read: Option<&[Step]>,
        placed: Option<&[Step]>,
        rewritten: bool,
    ) {
        let declared = unit
            .declared
            .as_ref()
            .map(|declared| declared.comments.as_slice())
            .unwrap_or_default();
        let document = self.document;
        let held = |comment: &Comment| {
            read.is_some_and(|at| holds(&document.notes, &steps(at, &comment.within), comment))
        };
        let mut withheld = Vec::new();
        for comment in owned {
            if !held(comment) {
                if declared.contains(comment) {
                    withheld.push(comment.clone());
                }
            } else if rewritten || !declared.contains(comment) {
                self.comment_edits.push(Edit::Uncomment {
                    at: steps(read.unwrap_or_default(), &comment.within),
                    slot: comment.slot,
                    text: comment.text.clone(),
                });
            }
        }
        for comment in declared
            .iter()
            .filter(|comment| !withheld.contains(comment))
        {
            let mine = owned.contains(comment);
            let kept = held(comment) && (!rewritten || !mine);
            let mut edit = None;
            if let (false, Some(at)) = (kept, placed) {
                edit = Some(self.comment_edits.len());
                self.comment_edits.push(Edit::Comment {
                    at: steps(at, &comment.within),
                    slot: comment.slot,
                    text: comment.text.clone(),
                });
            }
            if let Some(hops) = hops
                && (mine || !held(comment))
            {
                self.candidates.push(Candidate {
                    hops: hops.to_vec(),
                    key: unit.key.clone(),
                    comment: comment.clone(),
                    fresh: !mine,
                    edit,
                });
            }
        }
        if !withheld.is_empty() {
            self.comments.insert(unit.key.clone(), withheld);
        }
    }

    /// Whether a comment stays inside the container at `at` or ending its first line once the
    /// comments `taken` are out.
    fn keeps_comment(&self, at: &[Step], taken: &BTreeSet<(&[Step], Slot, &str)>) -> bool {
        let commented =
            self.document.commented.contains(at) || self.document.annotated.contains(at);
        commented
            && self.comment_kept(at, true, |position, slot, text| {
                taken.contains(&(position, slot, text))
            })
    }

    /// Whether a comment the tool does not own, by `owned`, sits inside the value at `at`.
    fn foreign_comment(&self, at: &[Step], owned: &[Comment]) -> bool {
        self.comment_kept(at, false, |position, slot, text| {
            owned.iter().any(|comment| {
                comment.slot == slot
                    && comment.text == text
                    && steps(at, &comment.within) == position
            })
        })
    }

    /// Whether the document holds a comment that `gone` does not take out inside the value at
    /// `at`, or, with `line`, ending its first line.
    fn comment_kept(
        &self,
        at: &[Step],
        line: bool,
        gone: impl Fn(&[Step], Slot, &str) -> bool,
    ) -> bool {
        self.document
            .notes
            .range(at.to_vec()..)
            .take_while(|(position, _)| position.starts_with(at))
            .any(|(position, notes)| {
                let inside = position.len() > at.len();
                notes.loose > 0
                    || (inside
                        && notes
                            .above
                            .iter()
                            .any(|text| !gone(position, Slot::Above, text)))
                    || ((inside || line)
                        && notes
                            .trailing
                            .as_ref()
                            .is_some_and(|text| !gone(position, Slot::Trailing, text)))
            })
    }

    /// Whether `value`, at `at`, is a container the tool created that holds nothing but
    /// units it owns as recorded: what the tool wrote when the unit had another shape.
    fn recorded_within(&self, key: &UnitKey, outer: &[Hop], at: &[Step], value: &Value) -> bool {
        if !self.created.contains(key) {
            return false;
        }
        let owned: Vec<Vec<Step>> = self
            .recorded
            .iter()
            .filter(|(_, entry)| matches!(entry, Entry::Owned { .. }))
            .filter_map(|(inner, entry)| {
                let inner = hops(inner)?;
                if inner.len() <= outer.len() || !inner.starts_with(outer) {
                    return None;
                }
                match locate(&self.document.value, &inner, self.format) {
                    Located::Present(steps, held)
                        if canonical_hash(held, self.format).ok().as_ref()
                            == Some(entry.hash()) =>
                    {
                        steps.strip_prefix(at).map(<[Step]>::to_vec)
                    }
                    _ => None,
                }
            })
            .collect();
        let owned: Vec<&[Step]> = owned.iter().map(Vec::as_slice).collect();
        !owned.is_empty() && !remains(value, &owned)
    }

    /// Whether the scalar at `steps`, where `outer` leads, is one the tool owns as recorded.
    fn recorded_scalar(&self, outer: &[Hop], steps: &[Step]) -> bool {
        let held = value_at(&self.document.value, steps);
        let entry = address(outer).and_then(|key| self.recorded.get(&key));
        match (held, entry) {
            (Some(held), Some(Entry::Owned { hash }))
                if !matches!(held, Value::Map(_) | Value::List(_)) =>
            {
                canonical_hash(held, self.format).ok().as_ref() == Some(hash)
            }
            _ => false,
        }
    }

    /// Replaces the scalar the tool owns at `at` with the container the units below it build,
    /// `value` at `hops` past the first `found`.
    fn reshape(
        &mut self,
        at: Vec<Step>,
        hops: &[Hop],
        found: usize,
        value: Value,
    ) -> Option<Vec<Step>> {
        self.created.extend(address(&hops[..found]));
        let rest = &hops[found..];
        let index = self
            .replaces
            .iter()
            .position(|(held, _)| *held == at)
            .unwrap_or_else(|| {
                let empty = if rest.first().is_some_and(Hop::in_list) {
                    Value::List(Vec::new())
                } else {
                    Value::Map(BTreeMap::new())
                };
                self.replaces.push((at, empty));
                self.replaces.len() - 1
            });
        let (at, container) = &mut self.replaces[index];
        insert(container, rest, value);
        placed_in(at, container, rest, self.format)
    }

    /// The created containers some recorded entry still lies in.
    fn containers(&self) -> BTreeSet<UnitKey> {
        let entries: Vec<Vec<Hop>> = self.entries.keys().filter_map(hops).collect();
        self.created
            .iter()
            .filter(|container| {
                hops(container).is_some_and(|container| {
                    entries
                        .iter()
                        .any(|entry| entry.len() > container.len() && entry.starts_with(&container))
                })
            })
            .cloned()
            .collect()
    }

    /// Plans a record entry that no derived unit matches: an atomic unit of the current
    /// schema is decided as undeclared; any other entry is stale and released.
    fn recorded(
        &mut self,
        key: &UnitKey,
        entry: Entry,
        schema: &Schema,
        current: &[(&Unit, Option<Vec<Hop>>)],
    ) {
        let hops = hops(key).filter(|hops| {
            atomic(hops, schema)
                && current.iter().all(|(_, other)| {
                    other
                        .as_ref()
                        .is_none_or(|other| !(other.starts_with(hops) || hops.starts_with(other)))
                })
        });
        let Some(hops) = hops else {
            self.outcomes.insert(key.clone(), Outcome::Released);
            return;
        };
        let current = match locate(&self.document.value, &hops, self.format) {
            Located::Present(steps, _)
                if (1..=steps.len())
                    .any(|depth| self.document.duplicated.contains(&steps[..depth])) =>
            {
                Current::Duplicated
            }
            Located::Present(_, value) => Current::Present(value.clone()),
            Located::Duplicated => Current::Duplicated,
            Located::Missing { .. } => Current::Absent,
        };
        let unit = Unit {
            key: key.clone(),
            current,
            declared: None,
        };
        self.unit(&unit, Some(&hops), Some(entry));
    }

    /// Creates `value` at `rest`, the hops missing below `steps`: missing keys become
    /// parents, and a missing list element is appended once with every unit inside it.
    fn create(
        &mut self,
        steps: Vec<Step>,
        rest: &[Hop],
        length: usize,
        value: Value,
    ) -> Option<Vec<Step>> {
        let Some(split) = rest.iter().position(Hop::in_list) else {
            let at: Vec<Step> = steps
                .into_iter()
                .chain(rest.iter().filter_map(key_step))
                .collect();
            self.creates.push(NewElement {
                at: at.clone(),
                element: None,
                value,
            });
            return Some(at);
        };
        let index = if split == 0 { length } else { 0 };
        let at: Vec<Step> = steps
            .into_iter()
            .chain(rest[..split].iter().filter_map(key_step))
            .chain([Step::Index(index)])
            .collect();
        let element = &rest[split];
        let created = if let Hop::Select { field, literal } = element {
            let created = self
                .creates
                .iter()
                .position(|create| create.at == at && create.element.as_ref() == Some(element))
                .unwrap_or_else(|| {
                    self.creates.push(NewElement {
                        at: at.clone(),
                        element: Some(element.clone()),
                        value: Value::Map(BTreeMap::from([(
                            field.clone(),
                            literal_value(literal),
                        )])),
                    });
                    self.creates.len() - 1
                });
            insert(&mut self.creates[created].value, &rest[split + 1..], value);
            created
        } else {
            self.creates.push(NewElement {
                at: at.clone(),
                element: None,
                value,
            });
            self.creates.len() - 1
        };
        let before = self.creates[..created]
            .iter()
            .filter(|create| create.at == at)
            .count();
        let element: Vec<Step> = at[..at.len() - 1]
            .iter()
            .cloned()
            .chain([Step::Index(index + before)])
            .collect();
        placed_in(
            &element,
            &self.creates[created].value,
            &rest[split + 1..],
            self.format,
        )
    }

    /// Drops each declared comment the tool did not own that `valued`, the document with only
    /// the values edited and removed, already holds where it is declared, with the edit that would put it
    /// in: the comment stays the user's. Whether it dropped any.
    fn leave_held(&mut self, valued: &Document) -> bool {
        let format = self.format;
        let (held, candidates): (Vec<Candidate>, Vec<Candidate>) =
            std::mem::take(&mut self.candidates)
                .into_iter()
                .partition(|candidate| candidate.fresh && placed(valued, format, candidate));
        self.candidates = candidates;
        let mut edits: Vec<usize> = held.iter().filter_map(|candidate| candidate.edit).collect();
        edits.sort_unstable();
        for index in edits.into_iter().rev() {
            self.comment_edits.remove(index);
        }
        !held.is_empty()
    }

    /// Records as owned each declared comment that `written` holds where it was declared.
    fn own_comments(&mut self, written: &Document) {
        for candidate in std::mem::take(&mut self.candidates) {
            if placed(written, self.format, &candidate) {
                let owned = self.comments.entry(candidate.key).or_default();
                if !owned.contains(&candidate.comment) {
                    owned.push(candidate.comment);
                }
            }
        }
        for owned in self.comments.values_mut() {
            owned.sort();
        }
    }

    /// Every planned edit: replaces, creates, comments, then removals, where a refined keyed element
    /// whose units are all removed is removed whole, and so is a container the tool created
    /// that the removals leave empty, unless a comment is inside it or on its own line.
    fn edits(&self) -> Vec<Edit> {
        let mut changes: Vec<Edit> = self
            .replaces
            .iter()
            .map(|(at, value)| Edit::Replace {
                at: at.clone(),
                value: value.clone(),
            })
            .chain(self.creates.iter().map(|create| Edit::Create {
                at: create.at.clone(),
                value: create.value.clone(),
            }))
            .chain(self.comment_edits.iter().cloned())
            .collect();
        let touched = |element: &[Step]| {
            self.replaces
                .iter()
                .map(|(at, _)| at)
                .chain(self.creates.iter().map(|create| &create.at))
                .any(|at| at.starts_with(element))
        };

        let mut parents: Vec<(Vec<Step>, Option<&str>)> = self
            .removals
            .iter()
            .flat_map(|(hops, at)| {
                hops.iter()
                    .enumerate()
                    .take(hops.len().saturating_sub(1))
                    .filter_map(|(depth, hop)| match hop {
                        Hop::Select { field, .. } => {
                            Some((at[..=depth].to_vec(), Some(field.as_str())))
                        }
                        Hop::Key(_) => address(&hops[..=depth])
                            .is_some_and(|container| self.created.contains(&container))
                            .then(|| (at[..=depth].to_vec(), None)),
                        Hop::Element(_) => None,
                    })
            })
            .collect();
        parents.sort_by(|(a, _), (b, _)| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        parents.dedup();
        let mut removed: Vec<Vec<Step>> = self.removals.iter().map(|(_, at)| at.clone()).collect();
        let taken: BTreeSet<(&[Step], Slot, &str)> = self
            .comment_edits
            .iter()
            .filter_map(|edit| match edit {
                Edit::Uncomment { at, slot, text } => Some((at.as_slice(), *slot, text.as_str())),
                _ => None,
            })
            .collect();
        for (parent, identity) in parents {
            let emptied = |value: &Value| match identity {
                Some(field) => bare(value, field, &parent, &removed),
                None => {
                    !self.keeps_comment(&parent, &taken)
                        && !remains(value, &within_prefix(&removed, &parent))
                }
            };
            if !touched(&parent) && value_at(&self.document.value, &parent).is_some_and(emptied) {
                removed.retain(|at| !at.starts_with(&parent));
                removed.push(parent);
            }
        }
        changes.extend(removed.into_iter().map(|at| Edit::Remove { at }));
        changes
    }
}

/// The scalar `document` holds where a container of the unit at `key` belongs, with its
/// address: what adopting the unit takes over, so the plan builds the container in its place.
pub(crate) fn blocking<'a>(
    document: &'a Document,
    format: Format,
    key: &UnitKey,
) -> Option<(UnitKey, &'a Value)> {
    let hops = hops(key)?;
    let Located::Missing { steps, found, .. } = locate(&document.value, &hops, format) else {
        return None;
    };
    let held = value_at(&document.value, &steps)?;
    if matches!(held, Value::Map(_) | Value::List(_)) {
        return None;
    }
    Some((address(&hops[..found])?, held))
}

/// The comments `document` ends a line with where `unit` declares a comment ending that
/// line, and the declared comments it holds above a value: what adopting the unit takes over,
/// so the declared ones replace them.
pub(crate) fn superseded(document: &Document, format: Format, unit: &Unit) -> Vec<Comment> {
    let (Some(declared), Some(hops)) = (&unit.declared, hops(&unit.key)) else {
        return Vec::new();
    };
    let Located::Present(at, _) = locate(&document.value, &hops, format) else {
        return Vec::new();
    };
    declared
        .comments
        .iter()
        .filter(|comment| {
            comment.slot == Slot::Trailing
                || holds(&document.notes, &steps(&at, &comment.within), comment)
        })
        .filter_map(|comment| {
            if comment.slot == Slot::Above {
                return Some(comment.clone());
            }
            let text = document
                .notes
                .get(&steps(&at, &comment.within))?
                .trailing
                .clone()?;
            Some(Comment {
                within: comment.within.clone(),
                slot: Slot::Trailing,
                text,
            })
        })
        .collect()
}

/// The position `within` leads to from `at`.
fn steps(at: &[Step], within: &[Within]) -> Vec<Step> {
    at.iter()
        .cloned()
        .chain(within.iter().map(Within::step))
        .collect()
}

/// Whether `document` holds the comment of `candidate` where it is declared.
fn placed(document: &Document, format: Format, candidate: &Candidate) -> bool {
    match locate(&document.value, &candidate.hops, format) {
        Located::Present(at, _) => holds(
            &document.notes,
            &steps(&at, &candidate.comment.within),
            &candidate.comment,
        ),
        Located::Missing { .. } | Located::Duplicated => false,
    }
}

/// Whether `notes` hold `comment` beside the value at `at`.
fn holds(notes: &BTreeMap<Vec<Step>, Notes>, at: &[Step], comment: &Comment) -> bool {
    notes.get(at).is_some_and(|notes| match comment.slot {
        Slot::Above => notes.above.contains(&comment.text),
        Slot::Trailing => notes.trailing.as_ref() == Some(&comment.text),
    })
}

/// The address of the container `hops` lead to; `None` inside a set element.
fn address(hops: &[Hop]) -> Option<UnitKey> {
    let segments = hops
        .iter()
        .map(|hop| match hop {
            Hop::Key(key) => Some(Segment::Key(key.clone())),
            Hop::Select { field, literal } => Some(Segment::Select {
                field: field.clone(),
                literal: literal.clone(),
            }),
            Hop::Element(_) => None,
        })
        .collect::<Option<_>>()?;
    Some(UnitKey::of(&Path { segments }))
}

/// The position `hops` lead to inside `value`, a value placed at `at`.
fn placed_in(at: &[Step], value: &Value, hops: &[Hop], format: Format) -> Option<Vec<Step>> {
    match locate(value, hops, format) {
        Located::Present(steps, _) => Some([at, &steps].concat()),
        Located::Missing { .. } | Located::Duplicated => None,
    }
}

fn key_step(hop: &Hop) -> Option<Step> {
    match hop {
        Hop::Key(key) => Some(Step::Key(key.clone())),
        Hop::Select { .. } | Hop::Element(_) => None,
    }
}

/// Builds `value` into a new element along `hops`, adding the containers they need.
fn insert(node: &mut Value, hops: &[Hop], value: Value) {
    let Some((hop, rest)) = hops.split_first() else {
        *node = value;
        return;
    };
    match (hop, node) {
        (Hop::Key(key), Value::Map(members)) => {
            let empty = if rest.first().is_some_and(Hop::in_list) {
                Value::List(Vec::new())
            } else {
                Value::Map(BTreeMap::new())
            };
            insert(members.entry(key.clone()).or_insert(empty), rest, value);
        }
        (Hop::Select { field, literal }, Value::List(elements)) => {
            let index = elements
                .iter()
                .position(|element| identify(element, field).as_ref() == Some(literal))
                .unwrap_or_else(|| {
                    elements.push(Value::Map(BTreeMap::from([(
                        field.clone(),
                        literal_value(literal),
                    )])));
                    elements.len() - 1
                });
            insert(&mut elements[index], rest, value);
        }
        (Hop::Element(_), Value::List(elements)) => elements.push(value),
        _ => {}
    }
}

fn literal_value(literal: &Literal) -> Value {
    match literal {
        Literal::String(text) => Value::String(text.clone()),
        Literal::Integer(integer) => Value::Integer(*integer),
        Literal::Boolean(boolean) => Value::Boolean(*boolean),
    }
}

fn value_at<'a>(mut value: &'a Value, steps: &[Step]) -> Option<&'a Value> {
    for step in steps {
        value = match (step, value) {
            (Step::Key(key), Value::Map(members)) => members.get(key)?,
            (Step::Index(index), Value::List(elements)) => elements.get(*index)?,
            _ => return None,
        };
    }
    Some(value)
}

/// Whether a keyed element at `at` keeps only its identity field once `removed` is gone,
/// counting containers the removals empty as gone.
fn bare(element: &Value, field: &str, at: &[Step], removed: &[Vec<Step>]) -> bool {
    let below = within_prefix(removed, at);
    let Value::Map(members) = element else {
        return false;
    };
    members
        .iter()
        .filter(|(name, _)| name.as_str() != field)
        .all(|(name, member)| !remains(member, &within(&below, &Step::Key(name.clone()))))
}

fn within_prefix<'a>(removed: &'a [Vec<Step>], at: &[Step]) -> Vec<&'a [Step]> {
    removed
        .iter()
        .filter_map(|removed| removed.strip_prefix(at))
        .collect()
}

fn within<'a>(removed: &[&'a [Step]], step: &Step) -> Vec<&'a [Step]> {
    removed
        .iter()
        .filter_map(|removed| match removed.split_first() {
            Some((first, rest)) if first == step => Some(rest),
            _ => None,
        })
        .collect()
}

fn remains(value: &Value, removed: &[&[Step]]) -> bool {
    if removed.is_empty() {
        return true;
    }
    if removed.iter().any(|removed| removed.is_empty()) {
        return false;
    }
    match value {
        Value::Map(members) => members
            .iter()
            .any(|(name, member)| remains(member, &within(removed, &Step::Key(name.clone())))),
        Value::List(elements) => elements
            .iter()
            .enumerate()
            .any(|(index, element)| remains(element, &within(removed, &Step::Index(index)))),
        _ => true,
    }
}

/// The document `edits` should produce, applied in `format::edit`'s order.
fn expected(read: &Value, edits: &[Edit]) -> Option<Value> {
    let mut document = read.clone();
    for edit in format::ordered(edits) {
        match edit {
            Edit::Replace { at, value } => {
                let (last, parent) = at.split_last()?;
                *child(slot(&mut document, parent)?, last)? = value.clone();
            }
            Edit::Create { at, value } => {
                let (last, parent) = at.split_last()?;
                match (last, slot_creating(&mut document, parent, last)?) {
                    (Step::Key(key), Value::Map(members)) => {
                        members.insert(key.clone(), value.clone());
                    }
                    (Step::Index(_), Value::List(elements)) => elements.push(value.clone()),
                    _ => return None,
                }
            }
            Edit::Remove { at } => {
                let (last, parent) = at.split_last()?;
                match (last, slot(&mut document, parent)?) {
                    (Step::Key(key), Value::Map(members)) => {
                        members.remove(key)?;
                    }
                    (Step::Index(index), Value::List(elements)) if *index < elements.len() => {
                        elements.remove(*index);
                    }
                    _ => return None,
                }
            }
            Edit::Uncomment { .. } | Edit::Comment { .. } => {}
        }
    }
    Some(document)
}

fn child<'a>(value: &'a mut Value, step: &Step) -> Option<&'a mut Value> {
    match (step, value) {
        (Step::Key(key), Value::Map(members)) => members.get_mut(key),
        (Step::Index(index), Value::List(elements)) => elements.get_mut(*index),
        _ => None,
    }
}

fn slot<'a>(mut value: &'a mut Value, steps: &[Step]) -> Option<&'a mut Value> {
    for step in steps {
        value = child(value, step)?;
    }
    Some(value)
}

/// Like `slot`, adding the maps and lists missing along `steps`.
fn slot_creating<'a>(
    mut value: &'a mut Value,
    steps: &[Step],
    last: &Step,
) -> Option<&'a mut Value> {
    for (depth, step) in steps.iter().enumerate() {
        let next = steps.get(depth + 1).unwrap_or(last);
        let empty = match next {
            Step::Key(_) => Value::Map(BTreeMap::new()),
            Step::Index(_) => Value::List(Vec::new()),
        };
        value = match (step, value) {
            (Step::Key(key), Value::Map(members)) => members.entry(key.clone()).or_insert(empty),
            (Step::Index(index), Value::List(elements)) => elements.get_mut(*index)?,
            _ => return None,
        };
    }
    Some(value)
}

/// Whether two documents hold the same values by canonical value.
fn same(a: &Value, b: &Value, format: Format) -> bool {
    match (a, b) {
        (Value::Map(a), Value::Map(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|((ka, va), (kb, vb))| ka == kb && same(va, vb, format))
        }
        (Value::List(a), Value::List(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b, format))
        }
        (Value::Float(a), Value::Float(b)) if a.is_nan() => b.is_nan(),
        _ => match (canonical_json(a, format), canonical_json(b, format)) {
            (Ok(a), Ok(b)) => a == b,
            _ => a == b,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use super::{Cause, Conflict, Force, Notice, Outcome, ValueCause, plan};
    use crate::format::{self, Format};
    use crate::path::Path;
    use crate::record::{Entry, Record, Scheme};
    use crate::schema::{Identity, Schema};
    use crate::unit::{Declaration, Policy, UnitKey};
    use crate::value::{Value, canonical_hash};
    use crate::{FileState, Snapshot, Target, TargetSnapshot};

    fn text(text: &str) -> Value {
        Value::String(text.to_owned())
    }

    fn toml(source: &str) -> Value {
        format::parse(Format::Toml, source.as_bytes())
            .unwrap()
            .value
    }

    fn toml_value(source: &str) -> Value {
        let Value::Map(mut members) = toml(&format!("v = {source}")) else {
            panic!("a TOML document is a map");
        };
        members.remove("v").unwrap()
    }

    fn key(text: &str) -> UnitKey {
        serde_json::from_value(serde_json::Value::String(text.to_owned())).unwrap()
    }

    fn owned(value: &Value) -> Entry {
        Entry::Owned {
            hash: canonical_hash(value, Format::Toml).unwrap(),
        }
    }

    fn seeded(value: &Value) -> Entry {
        Entry::Seeded {
            hash: canonical_hash(value, Format::Toml).unwrap(),
        }
    }

    fn record<const N: usize>(entries: [(&str, Entry); N]) -> Record {
        Record {
            scheme: Scheme::Meros1,
            entries: entries
                .into_iter()
                .map(|(text, entry)| (key(text), entry))
                .collect(),
            ..Record::default()
        }
    }

    fn snapshot(
        schema: &[(&str, Identity)],
        declared: Vec<(&str, Value, Policy)>,
        record: Record,
        source: &str,
    ) -> Snapshot {
        let bytes = source.as_bytes().to_vec();
        let document = format::parse(Format::Toml, &bytes).unwrap();
        let target = Target {
            file: PathBuf::from("target.toml"),
            format: Format::Toml,
            schema: schema
                .iter()
                .map(|(text, identity)| (Path::parse(text).unwrap(), identity.clone()))
                .collect::<Schema>(),
            declaration: declared
                .into_iter()
                .map(|(text, value, policy)| (Path::parse(text).unwrap(), value, policy))
                .collect::<Declaration>(),
            record,
        };
        Snapshot {
            targets: vec![TargetSnapshot {
                target,
                real: PathBuf::from("/work/target.toml"),
                file: FileState::Present {
                    bytes,
                    permissions: PermissionsExt::from_mode(0o644),
                    document,
                },
                in_memory: false,
            }],
        }
    }

    fn outcomes(plan: &super::Plan) -> BTreeMap<String, Outcome> {
        let target = plan.targets().next().unwrap();
        target
            .outcomes()
            .iter()
            .map(|(unit, outcome)| (unit.as_str().to_owned(), outcome.clone()))
            .collect()
    }

    fn entries(plan: &super::Plan) -> BTreeMap<String, Entry> {
        let target = plan.targets().next().unwrap();
        target
            .record
            .entries
            .iter()
            .map(|(unit, entry)| (unit.as_str().to_owned(), *entry))
            .collect()
    }

    fn written(plan: &super::Plan) -> Value {
        let (_, bytes) = plan.documents().next().unwrap();
        format::parse(Format::Toml, bytes).unwrap().value
    }

    fn conflict(unit: &str, cause: Cause) -> Outcome {
        Outcome::Conflict(Conflict {
            unit: key(unit),
            cause,
        })
    }

    const AS_READ: &str = r#"
equal = "same"
mine = "old"
owned_gone = "kept"
edited_gone = "user"
user = "x"
seed = "user"
relabel = "w"
seeded_gone = "s"
list = ["a"]
tool = { x = 1 }

[[repos]]
id = "ruff"
args = ["--fix"]
"#;

    const AS_PLANNED: &str = r#"
equal = "same"
mine = "new"
fresh = "f"
edited_gone = "user"
user = "x"
seed = "user"
seed_new = "n"
relabel = "w"
seeded_gone = "s"
list = ["a"]
tool = { x = 1 }
repos = [{ id = "mypy", args = ["-v"] }]
"#;

    #[test]
    fn plan_decides_declared_undeclared_stale_and_refined_units() {
        let snapshot = snapshot(
            &[
                ("repos", Identity::Keyed("id".to_owned())),
                ("repos[].args", Identity::Set),
                ("list", Identity::Set),
                ("tool", Identity::Atomic),
            ],
            vec![
                ("equal", text("same"), Policy::Enforce),
                ("mine", text("new"), Policy::Enforce),
                ("fresh", text("f"), Policy::Enforce),
                ("seed", text("s"), Policy::CreateOnly),
                ("seed_new", text("n"), Policy::CreateOnly),
                ("relabel", text("z"), Policy::CreateOnly),
                (
                    "repos",
                    toml_value(r#"[{ id = "mypy", args = ["-v"] }]"#),
                    Policy::Enforce,
                ),
            ],
            record([
                ("mine", owned(&text("old"))),
                ("owned_gone", owned(&text("kept"))),
                ("edited_gone", owned(&text("orig"))),
                ("seed", seeded(&text("s"))),
                ("relabel", owned(&text("w"))),
                ("seeded_gone", seeded(&text("s"))),
                ("list", owned(&Value::List(vec![text("a")]))),
                ("tool.x", owned(&Value::Integer(1))),
                (r#"repos[id="ruff"].args[="--fix"]"#, owned(&text("--fix"))),
            ]),
            AS_READ,
        );

        let planned = plan(&snapshot, &Force::Off).unwrap();

        assert_eq!(
            outcomes(&planned),
            BTreeMap::from([
                ("equal".to_owned(), Outcome::Unchanged),
                ("mine".to_owned(), Outcome::Replaced),
                ("fresh".to_owned(), Outcome::Created),
                ("owned_gone".to_owned(), Outcome::Removed),
                ("edited_gone".to_owned(), Outcome::Released),
                ("seed".to_owned(), Outcome::Unchanged),
                ("seed_new".to_owned(), Outcome::Created),
                ("relabel".to_owned(), Outcome::Unchanged),
                ("seeded_gone".to_owned(), Outcome::Released),
                ("list".to_owned(), Outcome::Released),
                ("tool.x".to_owned(), Outcome::Released),
                (
                    r#"repos[id="ruff"].args[="--fix"]"#.to_owned(),
                    Outcome::Removed
                ),
                (
                    r#"repos[id="mypy"].args[="-v"]"#.to_owned(),
                    Outcome::Created
                ),
            ]),
        );
        assert_eq!(
            entries(&planned),
            BTreeMap::from([
                ("mine".to_owned(), owned(&text("new"))),
                ("fresh".to_owned(), owned(&text("f"))),
                ("seed".to_owned(), seeded(&text("s"))),
                ("seed_new".to_owned(), seeded(&text("n"))),
                ("relabel".to_owned(), seeded(&text("w"))),
                (
                    r#"repos[id="mypy"].args[="-v"]"#.to_owned(),
                    owned(&text("-v"))
                ),
            ]),
        );
        assert_eq!(written(&planned), toml(AS_PLANNED),);

        let again = plan(&snapshot, &Force::Off).unwrap();
        assert!(planned.documents().eq(again.documents()));
        assert_eq!(
            serde_json::to_string(&planned.targets[0].record).unwrap(),
            serde_json::to_string(&again.targets[0].record).unwrap(),
        );
    }

    #[test]
    fn plan_lists_conflicts_and_forces_only_value_conflicts() {
        let snapshot = snapshot(
            &[],
            vec![
                ("foreign", text("mine"), Policy::Enforce),
                ("deleted", text("v"), Policy::Enforce),
                ("a.b", text("y"), Policy::Enforce),
            ],
            record([("deleted", owned(&text("v")))]),
            "foreign = \"user\"\na = \"x\"\n",
        );
        let scalar_parent = conflict("a.b", Cause::ScalarParent);

        let unforced = plan(&snapshot, &Force::Off).unwrap();
        assert_eq!(
            outcomes(&unforced),
            BTreeMap::from([
                (
                    "foreign".to_owned(),
                    conflict("foreign", Cause::Value(ValueCause::ForeignEdit)),
                ),
                (
                    "deleted".to_owned(),
                    conflict("deleted", Cause::Value(ValueCause::ForeignDeletion)),
                ),
                ("a.b".to_owned(), scalar_parent.clone()),
            ]),
        );
        let mut listed: Vec<&str> = unforced
            .conflicts()
            .map(|conflict| conflict.unit.as_str())
            .collect();
        listed.sort_unstable();
        assert_eq!(listed, ["a.b", "deleted", "foreign"]);

        let forced = plan(&snapshot, &Force::On).unwrap();
        assert_eq!(
            outcomes(&forced),
            BTreeMap::from([
                (
                    "foreign".to_owned(),
                    Outcome::Forced(ValueCause::ForeignEdit)
                ),
                (
                    "deleted".to_owned(),
                    Outcome::Forced(ValueCause::ForeignDeletion),
                ),
                ("a.b".to_owned(), scalar_parent),
            ]),
        );
        assert_eq!(
            forced
                .conflicts()
                .map(|conflict| (conflict.unit.as_str(), conflict.cause))
                .collect::<Vec<_>>(),
            [("a.b", Cause::ScalarParent)],
        );
        assert_eq!(
            written(&forced),
            toml("foreign = \"mine\"\ndeleted = \"v\"\na = \"x\"\n"),
        );
        assert_eq!(
            entries(&forced),
            BTreeMap::from([
                ("foreign".to_owned(), owned(&text("mine"))),
                ("deleted".to_owned(), owned(&text("v"))),
            ]),
        );
    }

    #[test]
    fn plan_treats_a_record_of_unknown_scheme_as_no_record() {
        let mut unknown = record([("a", owned(&text("x"))), ("b", owned(&text("old")))]);
        unknown.scheme = Scheme::Unknown;
        let snapshot = snapshot(
            &[],
            vec![("b", text("new"), Policy::Enforce)],
            unknown,
            "a = \"x\"\nb = \"old\"\n",
        );

        let planned = plan(&snapshot, &Force::Off).unwrap();

        assert_eq!(
            planned.targets().next().unwrap().notices(),
            [Notice::RecordSchemeUnknown],
        );
        assert_eq!(
            outcomes(&planned),
            BTreeMap::from([(
                "b".to_owned(),
                conflict("b", Cause::Value(ValueCause::ForeignEdit)),
            )]),
        );
        assert!(entries(&planned).is_empty());
        assert_eq!(planned.documents().count(), 0);
    }

    #[test]
    fn plan_releases_a_record_entry_above_a_declared_unit() {
        let snapshot = snapshot(
            &[],
            vec![("a.b", Value::Integer(2), Policy::Enforce)],
            record([("a", owned(&toml_value("{ b = 1 }")))]),
            "a = { b = 1 }\n",
        );

        let planned = plan(&snapshot, &Force::On).unwrap();

        assert_eq!(
            outcomes(&planned),
            BTreeMap::from([
                ("a".to_owned(), Outcome::Released),
                ("a.b".to_owned(), Outcome::Forced(ValueCause::ForeignEdit)),
            ]),
        );
        assert_eq!(
            entries(&planned),
            BTreeMap::from([("a.b".to_owned(), owned(&Value::Integer(2)))]),
        );
        assert_eq!(written(&planned), toml("a = { b = 2 }\n"));
    }
}
