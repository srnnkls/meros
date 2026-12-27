use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use crate::comment::{Comment, Slot, Within};
use crate::error::PlanError;
use crate::format::{self, Document, Edit, Format, Notes, Step};
use crate::ledger::{Ledger, Loss, Lost, by_parts, copied, names};
use crate::locate::{
    Located, empty, identified, in_list, insert, locate, positions, value_at, within,
};
use crate::path::{Path, Segment};
use crate::record::{Entry, Record, Scheme};
use crate::unit::{Current, Declared, Policy, Unit, UnitKey, beside, derive};
use crate::value::{Value, canonical_hash, canonical_json};
use crate::{FileState, Snapshot, TargetSnapshot};

type Predicate = dyn Fn(&std::path::Path, &UnitKey, ValueCause) -> bool + Send + Sync;

/// Whether planning overrides value conflicts.
#[derive(Clone, Default)]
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
    /// Value conflicts the predicate accepts, given the target's `Target::file`, the unit key
    /// and the cause, are written; the rest stay conflicts.
    Select(Arc<Predicate>),
}

impl fmt::Debug for Force {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Off => f.write_str("Off"),
            Self::On => f.write_str("On"),
            Self::Within(files) => f.debug_tuple("Within").field(files).finish(),
            Self::Select(_) => f.debug_tuple("Select").finish_non_exhaustive(),
        }
    }
}

/// A conflict cause that force overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueCause {
    /// The unit holds a value that is not mine and differs from the declared one.
    ForeignEdit,
    /// Another writer deleted a recorded value.
    ForeignDeletion,
    /// An owned compound value to remove holds a comment, or one to replace holds a comment no
    /// line around it can take.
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
    /// The conflicting unit, or the recorded value it would bring back.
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
    /// The unit is written where nothing was, or in the place of another value of the tool's.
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

    /// The record an apply of the plan returns for the target.
    #[must_use]
    pub fn record(&self) -> &Record {
        &self.record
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
    let recorded = by_parts(recorded, &units, target.format);
    let forcing = Forcing::of(force, &target.file);
    let mut planner = Planner::new(document, bytes, target.format, forcing, &recorded, &units);
    planner.plan();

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

/// What the document holds at a declared unit once the tool's own values are out of the way.
enum Place<'a> {
    Free,
    Mine(&'a Value),
    Foreign(&'a Value),
    /// Writing the unit would undo what someone did to these recorded values.
    Lost(Vec<Undone<'a>>),
    Blocked(Cause),
}

/// A recorded value someone deleted or edited.
#[derive(Clone, Copy)]
struct Undone<'a> {
    key: &'a UnitKey,
    entry: Entry,
    cause: ValueCause,
}

/// A lost value with what writing it again would touch.
struct Gone<'a> {
    undone: Undone<'a>,
    /// Where the document holds the edited value.
    edited: Option<Vec<Step>>,
    /// Where the declaration has the value.
    wanted: Vec<Vec<Step>>,
}

/// What to write at a unit, with the outcomes to report and the entries to record.
struct Decision<'a> {
    outcomes: Vec<Decided<'a>>,
    write: Option<Value>,
}

struct Decided<'a> {
    key: &'a UnitKey,
    outcome: Outcome,
    entry: Option<Entry>,
}

/// Fails when `force` selects a file no target in `snapshot` names.
fn known_force_targets(snapshot: &Snapshot, force: &Force) -> Result<(), PlanError> {
    let Force::Within(files) = force else {
        return Ok(());
    };
    let unknown = files.keys().find(|file| {
        snapshot
            .targets
            .iter()
            .all(|read| read.target.file != **file)
    });
    match unknown {
        Some(file) => Err(PlanError::UnknownForceTarget { file: file.clone() }),
        None => Ok(()),
    }
}

/// The value conflicts one target's plan forces.
#[derive(Clone, Copy)]
enum Forcing<'a> {
    None,
    All,
    /// Those of units under one of these prefixes.
    Within(&'a [Path]),
    /// Those the predicate accepts for this file.
    Select(&'a std::path::Path, &'a Predicate),
}

impl<'a> Forcing<'a> {
    fn of(force: &'a Force, file: &'a std::path::Path) -> Self {
        match force {
            Force::Off => Self::None,
            Force::On => Self::All,
            Force::Within(files) => files
                .get(file)
                .map_or(Self::None, |prefixes| Self::Within(prefixes)),
            Force::Select(select) => Self::Select(file, select.as_ref()),
        }
    }

    fn forces(self, key: &UnitKey, cause: ValueCause) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::Within(prefixes) => prefixes.iter().any(|prefix| key.starts_with(prefix)),
            Self::Select(file, select) => select(file, key, cause),
        }
    }
}

/// One declared unit's inputs to the decision table.
struct Decide<'a> {
    key: &'a UnitKey,
    declared: &'a Declared,
    place: Place<'a>,
    entry: Option<Entry>,
    /// Whether writing the unit loses a comment the tool does not own.
    commented: bool,
    force: Forcing<'a>,
    format: Format,
}

impl<'a> Decide<'a> {
    fn decide(&self) -> Decision<'a> {
        let hash = canonical_hash(&self.declared.value, self.format).ok();
        match (&self.declared.policy, self.entry, hash) {
            (Policy::CreateOnly, Some(entry), _) => self.unchanged(Some(entry)),
            (Policy::CreateOnly, None, hash) => self.create_only(hash),
            (Policy::Enforce, _, Some(desired)) => self.enforce(desired),
            (Policy::Enforce, _, None) => self.conflict(Cause::Unhashable),
        }
    }

    fn create_only(&self, desired: Option<[u8; 32]>) -> Decision<'a> {
        let seeded = |hash| Entry::Seeded { hash };
        match (&self.place, desired) {
            (Place::Free, Some(hash)) => self.create(seeded(hash)),
            (Place::Free, None) => self.conflict(Cause::Unhashable),
            (Place::Mine(held), _) => {
                self.unchanged(canonical_hash(held, self.format).ok().map(seeded))
            }
            (Place::Lost(undone), _) => {
                self.unchanged(undone.first().map(|undone| seeded(*undone.entry.hash())))
            }
            (Place::Foreign(_) | Place::Blocked(Cause::Duplicate), _) => self.unchanged(None),
            (Place::Blocked(cause), _) => self.conflict(*cause),
        }
    }

    fn enforce(&self, desired: [u8; 32]) -> Decision<'a> {
        let owned = Entry::Owned { hash: desired };
        let (held, mine) = match &self.place {
            Place::Free => return self.create(owned),
            Place::Lost(undone) => return self.undo(undone, owned),
            Place::Blocked(cause) => return self.conflict(*cause),
            Place::Mine(held) => (held, true),
            Place::Foreign(held) => (held, false),
        };
        match canonical_hash(held, self.format) {
            Err(_) => self.conflict(Cause::Unhashable),
            Ok(hash) if hash == desired => self.unchanged(mine.then_some(owned)),
            Ok(_) if !mine => self.value_conflict(ValueCause::ForeignEdit, owned),
            Ok(_) if self.commented => self.value_conflict(ValueCause::InnerComment, owned),
            Ok(_) => self.written(Outcome::Replaced, owned),
        }
    }

    fn create(&self, entry: Entry) -> Decision<'a> {
        if self.commented {
            self.value_conflict(ValueCause::InnerComment, entry)
        } else {
            self.written(Outcome::Created, entry)
        }
    }

    fn unchanged(&self, entry: Option<Entry>) -> Decision<'a> {
        self.decided(Outcome::Unchanged, entry, None)
    }

    fn written(&self, outcome: Outcome, entry: Entry) -> Decision<'a> {
        self.decided(outcome, Some(entry), Some(self.declared.value.clone()))
    }

    fn conflict(&self, cause: Cause) -> Decision<'a> {
        self.decided(conflict(self.key, cause), self.entry, None)
    }

    fn value_conflict(&self, cause: ValueCause, written: Entry) -> Decision<'a> {
        if self.force.forces(self.key, cause) {
            self.written(Outcome::Forced(cause), written)
        } else {
            self.conflict(Cause::Value(cause))
        }
    }

    /// Conflicts under the key of each value the unit would bring back, unless force has it.
    fn undo(&self, undone: &[Undone<'a>], written: Entry) -> Decision<'a> {
        let outcomes: Vec<Decided<'a>> = undone
            .iter()
            .filter(|undone| !self.force.forces(undone.key, undone.cause))
            .map(|undone| Decided {
                key: undone.key,
                outcome: conflict(undone.key, Cause::Value(undone.cause)),
                entry: Some(undone.entry),
            })
            .collect();
        match undone.first() {
            Some(first) if outcomes.is_empty() => {
                self.written(Outcome::Forced(first.cause), written)
            }
            _ => Decision {
                outcomes,
                write: None,
            },
        }
    }

    fn decided(
        &self,
        outcome: Outcome,
        entry: Option<Entry>,
        write: Option<Value>,
    ) -> Decision<'a> {
        Decision {
            outcomes: vec![Decided {
                key: self.key,
                outcome,
                entry,
            }],
            write,
        }
    }
}

fn conflict(key: &UnitKey, cause: Cause) -> Outcome {
    Outcome::Conflict(Conflict {
        unit: key.clone(),
        cause,
    })
}

/// A declared comment of the unit at `key`, reached by `segments`; `fresh` when the tool did not
/// own it before, with the index of the comment edit that puts it in, if any.
struct Candidate {
    segments: Vec<Segment>,
    key: UnitKey,
    comment: Comment,
    fresh: bool,
    edit: Option<usize>,
}

/// A recorded comment, at the position the value of its unit gives it.
struct Note<'a> {
    unit: &'a UnitKey,
    at: Vec<Step>,
    comment: &'a Comment,
}

/// A list element created with every unit planned inside it.
struct NewElement {
    at: Vec<Step>,
    element: Option<Segment>,
    value: Value,
}

/// The positions the declaration keeps in the document as read.
#[derive(Default)]
struct Kept {
    values: BTreeSet<Vec<Step>>,
    /// The project's values that equal the declared ones.
    theirs: BTreeSet<Vec<Step>>,
    /// The identity fields of the elements around units.
    identities: BTreeSet<Vec<Step>>,
    /// The containers units are created in.
    containers: BTreeSet<Vec<Step>>,
    /// The elements kept for their identity field, whatever else is in them.
    elements: BTreeSet<Vec<Step>>,
}

impl Kept {
    fn covers(&self, at: &[Step]) -> bool {
        self.identities.contains(at) || within_any(&self.values, at)
    }

    /// Whether something kept is at `at` or inside it.
    fn reaches(&self, at: &[Step]) -> bool {
        [&self.values, &self.containers, &self.elements]
            .into_iter()
            .any(|kept| {
                kept.range(at.to_vec()..)
                    .next()
                    .is_some_and(|next| next.starts_with(at))
            })
    }
}

struct Planner<'a> {
    document: &'a Document,
    bytes: &'a [u8],
    format: Format,
    force: Forcing<'a>,
    units: &'a [Unit],
    ledger: Ledger<'a>,
    /// The declaration written into an empty document.
    wanted: Value,
    gone: Vec<Gone<'a>>,
    recorded_comments: &'a BTreeMap<UnitKey, Vec<Comment>>,
    notes: Vec<Note<'a>>,
    outcomes: BTreeMap<UnitKey, Outcome>,
    entries: BTreeMap<UnitKey, Entry>,
    /// The comments the tool owns after this plan, by unit: those someone took out while
    /// they stay declared, and those the written document holds as declared.
    comments: BTreeMap<UnitKey, Vec<Comment>>,
    /// The declared comments that the plan owns where the written document holds them.
    candidates: Vec<Candidate>,
    comment_edits: Vec<Edit>,
    kept: Kept,
    replaces: Vec<(Vec<Step>, Value)>,
    /// The containers built where a value of the tool's of another kind stands.
    rebuilt: BTreeMap<Vec<Step>, Value>,
    creates: Vec<NewElement>,
    removals: Vec<Vec<Step>>,
    created: BTreeSet<UnitKey>,
    unresolved: bool,
}

impl<'a> Planner<'a> {
    fn new(
        document: &'a Document,
        bytes: &'a [u8],
        format: Format,
        force: Forcing<'a>,
        recorded: &'a Record,
        units: &'a [Unit],
    ) -> Self {
        let mut policies = BTreeMap::new();
        let mut wanted = Value::Map(BTreeMap::new());
        for unit in units {
            if let Some(declared) = &unit.declared {
                policies.insert(&unit.key, &declared.policy);
                insert(&mut wanted, unit.key.segments(), declared.value.clone());
            }
        }
        let ledger = Ledger::read(recorded, &policies, document, format);
        let gone = ledger
            .lost()
            .filter_map(|(key, lost)| gone(key, lost, &wanted, format))
            .collect();
        Self {
            document,
            bytes,
            format,
            force,
            units,
            ledger,
            wanted,
            gone,
            recorded_comments: &recorded.comments,
            notes: notes(&recorded.comments, document, format),
            outcomes: BTreeMap::new(),
            entries: BTreeMap::new(),
            comments: BTreeMap::new(),
            candidates: Vec::new(),
            comment_edits: Vec::new(),
            kept: Kept::default(),
            replaces: Vec::new(),
            rebuilt: BTreeMap::new(),
            creates: Vec::new(),
            removals: Vec::new(),
            created: BTreeSet::new(),
            unresolved: false,
        }
    }

    /// Writes the declaration into the document without what the tool wrote before.
    fn plan(&mut self) {
        let mut declared = BTreeSet::new();
        for unit in self.units {
            if let Some(value) = &unit.declared {
                self.write_in(unit, value);
                declared.insert(&unit.key);
            }
        }
        self.take_out();
        let theirs = self
            .ledger
            .owned()
            .filter(|(_, standing)| within_any(&self.kept.theirs, &standing.at));
        let left = self.ledger.elements().filter(|(_, element)| {
            within_any(&self.kept.theirs, &element.at)
                || !within_any(&self.kept.values, &element.at)
        });
        let released: Vec<&UnitKey> = self
            .ledger
            .released()
            .chain(theirs.chain(left).map(|(key, _)| key))
            .filter(|key| !declared.contains(key))
            .collect();
        for key in released {
            self.outcomes
                .entry(key.clone())
                .or_insert(Outcome::Released);
        }
    }

    fn place(&self, unit: &'a Unit, declared: &'a Declared, located: &Located<'a>) -> Place<'a> {
        let (at, held) = match located {
            Located::Duplicated if self.repeated(&unit.key) => {
                return Place::Foreign(&declared.value);
            }
            _ if matches!(unit.current, Current::Duplicated) => {
                return Place::Blocked(Cause::Duplicate);
            }
            Located::Present(at, _) if unit.identity => {
                return if self.ledger.identified(&unit.key, at) {
                    Place::Mine(&declared.value)
                } else {
                    Place::Foreign(&declared.value)
                };
            }
            Located::Duplicated => return Place::Blocked(Cause::Duplicate),
            Located::Present(at, held) => (at, Some(*held)),
            Located::Missing { steps, .. } => (steps, None),
        };
        let taken = self.ledger.takes(at);
        match (held, &unit.current) {
            (Some(held), _) if self.ledger.stands(&unit.key) => Place::Mine(held),
            (Some(held), _) if !taken => Place::Foreign(held),
            (None, Current::UnderScalar) if !taken => Place::Blocked(Cause::ScalarParent),
            (None, Current::InWrongContainer) if !taken => {
                Place::Blocked(Cause::WrongContainerKind)
            }
            _ => match (self.undone(&unit.key, at), held) {
                (undone, _) if !undone.is_empty() => Place::Lost(undone),
                (_, Some(held)) => Place::Mine(held),
                (_, None) => Place::Free,
            },
        }
    }

    /// Whether one list holds the set element at `key` several times, equal every time.
    fn repeated(&self, key: &UnitKey) -> bool {
        let Some((Segment::Element(_), list)) = key.segments().split_last() else {
            return false;
        };
        let list = locate(&self.document.value, list, self.format);
        list.at().is_some_and(|at| !copied(self.document, at))
    }

    /// The lost values that writing the unit at `key` at or below `at` brings back: those the
    /// declaration has at, in or around what it writes, and an edited one the unit goes in.
    fn undone(&self, key: &UnitKey, at: &[Step]) -> Vec<Undone<'a>> {
        if self.gone.is_empty() {
            return Vec::new();
        }
        let written = wanted_at(&self.wanted, key.segments(), at.len(), self.format);
        self.gone
            .iter()
            .filter(|gone| {
                let around = gone.edited.as_ref();
                around.is_some_and(|edited| at.starts_with(edited))
                    || written.iter().any(|written| touches(written, &gone.wanted))
            })
            .map(|gone| gone.undone)
            .collect()
    }

    fn write_in(&mut self, unit: &'a Unit, declared: &'a Declared) {
        let segments = unit.key.segments();
        let document = self.document;
        let located = locate(&document.value, segments, self.format);
        let misfit = matches!(
            unit.current,
            Current::UnderScalar | Current::InWrongContainer
        );
        let commented = match &located {
            Located::Present(..) if unit.identity => false,
            Located::Present(at, _) => self.loses_comment(at, &declared.value),
            Located::Missing { steps, found, .. } if misfit => {
                self.loses_comment(steps, &empty(&segments[*found..]))
            }
            Located::Missing { .. } | Located::Duplicated => false,
        };
        let decision = Decide {
            key: &unit.key,
            declared,
            place: self.place(unit, declared, &located),
            entry: self.ledger.entry(&unit.key),
            commented,
            force: self.force,
            format: self.format,
        }
        .decide();

        let writing = decision.write.is_some();
        let (mut conflicted, mut recorded, mut owned) = (false, false, writing);
        for decided in decision.outcomes {
            conflicted |= matches!(decided.outcome, Outcome::Conflict(_));
            recorded |= decided.entry.is_some();
            owned |= matches!(decided.entry, Some(Entry::Owned { .. }));
            self.report(decided.key, decided.outcome);
            if let Some(entry) = decided.entry {
                self.entries.insert(decided.key.clone(), entry);
            }
        }
        let commenting = owned && !conflicted;
        self.keep(unit, &located, writing || conflicted);
        if let (Located::Present(at, _), false, false) = (&located, recorded, conflicted)
            && !unit.identity
        {
            self.kept.theirs.insert(at.clone());
        }
        let read = located.at().map(<[Step]>::to_vec);
        let comments = self.owned_comments(unit, read.as_deref());
        let placed = match decision.write {
            None => read.clone(),
            Some(value) => self.write(value, located, segments, misfit),
        };
        if commenting {
            let (read, placed) = (read.as_deref(), placed.as_deref());
            self.comment(&unit.key, declared, &comments, read, placed, writing);
        } else if recorded && !comments.is_empty() {
            self.comments.insert(unit.key.clone(), comments);
        }
    }

    /// Reports `outcome` for `key`, unless it conflicts already.
    fn report(&mut self, key: &UnitKey, outcome: Outcome) {
        if !matches!(self.outcomes.get(key), Some(Outcome::Conflict(_))) {
            self.outcomes.insert(key.clone(), outcome);
        }
    }

    /// Keeps the value of a unit, or the container it is `created` in.
    fn keep(&mut self, unit: &Unit, located: &Located<'_>, created: bool) {
        let at = match located {
            Located::Present(at, _) if unit.identity => {
                self.kept.elements.insert(at.clone());
                at
            }
            Located::Present(at, _) => {
                self.kept.values.insert(at.clone());
                at
            }
            Located::Missing { steps, .. } if created => {
                self.kept.containers.insert(steps.clone());
                steps
            }
            Located::Missing { .. } | Located::Duplicated => return,
        };
        let identities = identities(unit.key.segments(), at);
        self.kept.identities.extend(identities);
    }

    /// Plans a unit's value write; the unit's position once replaces and creates are done.
    fn write(
        &mut self,
        value: Value,
        located: Located<'_>,
        segments: &[Segment],
        misfit: bool,
    ) -> Option<Vec<Step>> {
        match located {
            Located::Present(at, _) => {
                self.replaces.push((at.clone(), value));
                Some(at)
            }
            Located::Missing { steps, found, .. } if misfit => {
                self.create_containers(segments, found);
                let rest = &segments[found..];
                let container = self
                    .rebuilt
                    .entry(steps.clone())
                    .or_insert_with(|| empty(rest));
                insert(container, rest, value);
                placed_in(&steps, container, rest, self.format)
            }
            Located::Missing {
                steps,
                found,
                length,
            } => {
                self.create_containers(segments, found + 1);
                self.create(steps, &segments[found..], length, value)
            }
            Located::Duplicated => {
                self.unresolved = true;
                None
            }
        }
    }

    /// Names the containers around `segments` as created, from `depth` segments down.
    fn create_containers(&mut self, segments: &[Segment], depth: usize) {
        let around = (depth..segments.len()).filter_map(|depth| address(&segments[..depth]));
        self.created.extend(around);
    }

    /// Plans the removal of what the tool wrote and the declaration does not keep.
    fn take_out(&mut self) {
        let removals: Vec<Vec<Step>> = self
            .ledger
            .outermost()
            .flat_map(|at| self.leftovers(at))
            .collect();
        for at in &removals {
            self.take(at, self.comments_inside(at));
        }
        let rebuilt: Vec<Vec<Step>> = self.rebuilt.keys().cloned().collect();
        for at in &rebuilt {
            self.take(at, false);
        }
        self.removals = removals;
        let owned = self.ledger.owned().chain(self.ledger.elements());
        let owned: BTreeSet<&UnitKey> = owned.map(|(key, _)| key).collect();
        let orphaned = self.notes.iter().filter(|note| {
            owned.contains(note.unit)
                && !within_any(&self.kept.values, &note.at)
                && !self.kept.elements.contains(&note.at)
                && !self.kept.identities.contains(&note.at)
                && holds(&self.document.notes, &note.at, note.comment)
        });
        self.comment_edits
            .extend(orphaned.map(|note| Edit::Uncomment {
                at: note.at.clone(),
                slot: note.comment.slot,
                text: note.comment.text.clone(),
            }));
    }

    /// The outermost positions in the tool's value at `at` that nothing keeps.
    fn leftovers(&self, at: &[Step]) -> Vec<Vec<Step>> {
        if self.kept.covers(at) || self.rebuilt.contains_key(at) {
            return Vec::new();
        }
        let kept = self.kept.reaches(at);
        let commented = self.ledger.created(at) && self.keeps_comment(at);
        if !kept && !commented {
            let stands =
                self.ledger.owned().any(|(_, standing)| {
                    standing.at.starts_with(at) || at.starts_with(&standing.at)
                }) || self
                    .ledger
                    .elements()
                    .any(|(_, element)| element.at.starts_with(at));
            return stands.then(|| at.to_vec()).into_iter().collect();
        }
        let identity = self.ledger.identity(at).filter(|_| !kept);
        value_at(&self.document.value, at)
            .map(|value| within(at, value))
            .unwrap_or_default()
            .iter()
            .filter(|part| !names(part, identity))
            .flat_map(|part| self.leftovers(part))
            .collect()
    }

    /// Reports the tool's values at `at` as removed, or in conflict over a comment inside.
    fn take(&mut self, at: &[Step], commented: bool) {
        let cause = ValueCause::InnerComment;
        for (key, recorded, entry) in self.holders(at) {
            let outcome = match (commented, self.force.forces(&key, cause)) {
                (false, _) => Outcome::Removed,
                (true, true) => Outcome::Forced(cause),
                (true, false) => {
                    self.entries.insert(recorded.clone(), entry);
                    conflict(&key, Cause::Value(cause))
                }
            };
            self.report(&key, outcome);
        }
    }

    /// The keys that name the tool's values at `at`, each with the entry that records it: its
    /// own, or that of the value around it.
    fn holders(&self, at: &[Step]) -> Vec<(UnitKey, &'a UnitKey, Entry)> {
        let inside: Vec<_> = self
            .ledger
            .owned()
            .chain(self.ledger.elements())
            .filter(|(_, standing)| standing.at.starts_with(at))
            .map(|(key, standing)| (key.clone(), key, standing.entry))
            .collect();
        let around = self
            .ledger
            .owned()
            .find(|(_, standing)| at.starts_with(&standing.at));
        let Some((whole, standing)) = around.filter(|_| inside.is_empty()) else {
            return inside;
        };
        let parts: Vec<_> = self
            .units
            .iter()
            .filter(|unit| unit.declared.is_none())
            .filter(|unit| {
                let located = locate(&self.document.value, unit.key.segments(), self.format);
                located.at().is_some_and(|part| part.starts_with(at))
            })
            .map(|unit| (unit.key.clone(), whole, standing.entry))
            .collect();
        if parts.is_empty() {
            let split = self.kept.elements.contains(&standing.at);
            let field = split.then(|| inside_of(whole, &at[standing.at.len()..]));
            let key = field.unwrap_or_else(|| whole.clone());
            vec![(key, whole, standing.entry)]
        } else {
            parts
        }
    }

    /// The comments the tool wrote in a unit, whichever unit they were recorded for; for an
    /// element's identity alone, those beside the element and its identity field.
    fn owned_comments(&self, unit: &Unit, read: Option<&[Step]>) -> Vec<Comment> {
        let key = &unit.key;
        let mut owned = self.recorded_comments.get(key).cloned().unwrap_or_default();
        if unit.identity {
            let field = key.segments().last().and_then(Segment::field);
            owned.retain(|comment| field.is_some_and(|field| beside(comment, field)));
            return owned;
        }
        let others = self
            .notes
            .iter()
            .filter(|note| note.unit != key && self.ledger.holds(note.unit));
        for note in others {
            let Some(within) = read.and_then(|at| note.at.strip_prefix(at)) else {
                continue;
            };
            let comment = Comment {
                within: within.iter().map(Within::of).collect(),
                slot: note.comment.slot,
                text: note.comment.text.clone(),
            };
            if !owned.contains(&comment) {
                owned.push(comment);
            }
        }
        owned
    }

    /// Plans the comments of a unit, read at `read` and placed at `placed` once the value is
    /// written: owned comments still held are taken out when the value is rewritten or they
    /// are no longer declared; an owned comment someone took out or changed stays out and
    /// recorded while declared; declared comments go in at `placed` unless held already, and
    /// a held comment the tool does not own stays the user's.
    fn comment(
        &mut self,
        key: &UnitKey,
        declared: &Declared,
        owned: &[Comment],
        read: Option<&[Step]>,
        placed: Option<&[Step]>,
        rewritten: bool,
    ) {
        let declared = declared.comments.as_slice();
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
            if mine || !held(comment) {
                self.candidates.push(Candidate {
                    segments: key.segments().to_vec(),
                    key: key.clone(),
                    comment: comment.clone(),
                    fresh: !mine,
                    edit,
                });
            }
        }
        if !withheld.is_empty() {
            self.comments.insert(key.clone(), withheld);
        }
    }

    /// Whether writing `value` at `at` loses a comment the tool does not own.
    fn loses_comment(&self, at: &[Step], value: &Value) -> bool {
        self.comments_inside(at) && format::loses_comment(self.format, self.bytes, at, value)
    }

    /// Whether a comment the tool does not own sits inside the value at `at`.
    fn comments_inside(&self, at: &[Step]) -> bool {
        self.document.commented.contains(at) && self.foreign_comment(at, false)
    }

    /// Whether a comment the tool does not own sits inside the container at `at` or ends its
    /// first line.
    fn keeps_comment(&self, at: &[Step]) -> bool {
        let commented =
            self.document.commented.contains(at) || self.document.annotated.contains(at);
        commented && self.foreign_comment(at, true)
    }

    /// Whether the document holds a comment the tool does not own inside the value at `at`,
    /// or, with `line`, ending its first line.
    fn foreign_comment(&self, at: &[Step], line: bool) -> bool {
        let foreign = |position: &[Step], slot: Slot, text: &str| {
            !self.notes.iter().any(|note| {
                note.at == position && note.comment.slot == slot && note.comment.text == text
            })
        };
        self.document
            .notes
            .range(at.to_vec()..)
            .take_while(|(position, _)| position.starts_with(at))
            .any(|(position, notes)| {
                let inside = position.len() > at.len();
                let above = notes.above.iter();
                !notes.loose.is_empty()
                    || (inside
                        && above
                            .into_iter()
                            .any(|text| foreign(position, Slot::Above, text)))
                    || ((inside || line)
                        && notes
                            .trailing
                            .as_ref()
                            .is_some_and(|text| foreign(position, Slot::Trailing, text)))
            })
    }

    /// The containers around the plan's entries that the tool created, before or now.
    fn containers(&self) -> BTreeSet<UnitKey> {
        let around: BTreeSet<UnitKey> = self
            .entries
            .keys()
            .map(UnitKey::segments)
            .flat_map(|key| (1..key.len()).filter_map(|depth| address(&key[..depth])))
            .collect();
        around
            .into_iter()
            .filter(|container| {
                let located = locate(&self.document.value, container.segments(), self.format);
                self.created.contains(container)
                    || located.at().is_some_and(|at| {
                        self.ledger.made(at)
                            && !self.removals.iter().any(|removed| at.starts_with(removed))
                    })
            })
            .collect()
    }

    /// Creates `value` at `rest`, the segments missing below `steps`: missing keys become
    /// parents, and a missing list element is appended once with every unit inside it.
    fn create(
        &mut self,
        steps: Vec<Step>,
        rest: &[Segment],
        length: usize,
        value: Value,
    ) -> Option<Vec<Step>> {
        let Some(split) = rest.iter().position(in_list) else {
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
        let created = if let Segment::Select { field, literal } = element {
            let created = self
                .creates
                .iter()
                .position(|create| create.at == at && create.element.as_ref() == Some(element))
                .unwrap_or_else(|| {
                    self.creates.push(NewElement {
                        at: at.clone(),
                        element: Some(element.clone()),
                        value: identified(field, literal),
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

    fn edits(&self) -> Vec<Edit> {
        let replaces = self.replaces.iter().map(|(at, value)| (at, value));
        let creates = self.creates.iter().map(|create| Edit::Create {
            at: create.at.clone(),
            value: create.value.clone(),
        });
        let removals = self.removals.iter().cloned();
        replaces
            .chain(&self.rebuilt)
            .map(|(at, value)| Edit::Replace {
                at: at.clone(),
                value: value.clone(),
            })
            .chain(creates)
            .chain(self.comment_edits.iter().cloned())
            .chain(removals.map(|at| Edit::Remove { at }))
            .collect()
    }
}

/// Whether `at` is at or inside one of `positions`.
fn within_any(positions: &BTreeSet<Vec<Step>>, at: &[Step]) -> bool {
    (1..=at.len()).any(|depth| positions.contains(&at[..depth]))
}

/// Whether `at` is one of `positions`, inside one or around one.
fn touches(at: &[Step], positions: &[Vec<Step>]) -> bool {
    positions
        .iter()
        .any(|position| at.starts_with(position) || position.starts_with(at))
}

/// The value `key` records, with where `wanted` has it again; `None` for one of several
/// values that share the key.
fn gone<'a>(key: &'a UnitKey, lost: &Lost, wanted: &Value, format: Format) -> Option<Gone<'a>> {
    let (cause, edited) = match &lost.loss {
        Loss::Deleted => (ValueCause::ForeignDeletion, None),
        Loss::Edited(at) => (ValueCause::ForeignEdit, Some(at.clone())),
        Loss::Copied => return None,
    };
    Some(Gone {
        undone: Undone {
            key,
            entry: lost.entry,
            cause,
        },
        edited,
        wanted: wanted_at(wanted, key.segments(), 0, format),
    })
}

/// Where `segments` lead in `wanted`, the declaration written into an empty document, with the
/// identity fields that lead there from `depth` steps down.
fn wanted_at(wanted: &Value, segments: &[Segment], depth: usize, format: Format) -> Vec<Vec<Step>> {
    let mut at = positions(wanted, segments, format);
    let fields: Vec<Vec<Step>> = at
        .iter()
        .flat_map(|at| identities(segments, at))
        .filter(|field| field.len() > depth + 1)
        .collect();
    at.extend(fields);
    at
}

/// The identity fields of the elements `segments` select on the way to `at`.
fn identities(segments: &[Segment], at: &[Step]) -> Vec<Vec<Step>> {
    segments
        .iter()
        .zip(1..=at.len())
        .filter_map(|(segment, depth)| match segment {
            Segment::Select { field, .. } => {
                Some([&at[..depth], &[Step::Key(field.clone())]].concat())
            }
            Segment::Key(_) | Segment::Element(_) | Segment::Any => None,
        })
        .collect()
}

/// The recorded comments whose units lead somewhere in `document`.
fn notes<'a>(
    comments: &'a BTreeMap<UnitKey, Vec<Comment>>,
    document: &Document,
    format: Format,
) -> Vec<Note<'a>> {
    let mut notes = Vec::new();
    for (unit, comments) in comments {
        if let Located::Present(at, _) = locate(&document.value, unit.segments(), format) {
            notes.extend(comments.iter().map(|comment| Note {
                unit,
                at: steps(&at, &comment.within),
                comment,
            }));
        }
    }
    notes
}

/// The scalar `document` holds where a container of the unit at `key` belongs, with its
/// address: what adopting the unit takes over, so the plan builds the container in its place.
pub(crate) fn blocking<'a>(
    document: &'a Document,
    format: Format,
    key: &UnitKey,
) -> Option<(UnitKey, &'a Value)> {
    let segments = key.segments();
    let Located::Missing { steps, found, .. } = locate(&document.value, segments, format) else {
        return None;
    };
    let held = value_at(&document.value, &steps)?;
    if matches!(held, Value::Map(_) | Value::List(_)) {
        return None;
    }
    Some((address(&segments[..found])?, held))
}

/// The comments `document` ends a line with where `unit` declares a comment ending that
/// line, and the declared comments it holds above a value: what adopting the unit takes over,
/// so the declared ones replace them.
pub(crate) fn superseded(document: &Document, format: Format, unit: &Unit) -> Vec<Comment> {
    let Some(declared) = &unit.declared else {
        return Vec::new();
    };
    let Located::Present(at, _) = locate(&document.value, unit.key.segments(), format) else {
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
    match locate(&document.value, &candidate.segments, format) {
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

/// The address of what the map keys among `steps` lead to from the element at `element`.
fn inside_of(element: &UnitKey, steps: &[Step]) -> UnitKey {
    let keys = steps.iter().map_while(|step| match step {
        Step::Key(key) => Some(Segment::Key(key.clone())),
        Step::Index(_) => None,
    });
    UnitKey::of(&Path {
        segments: element.segments().iter().cloned().chain(keys).collect(),
    })
}

/// The address of the container `segments` lead to; `None` inside a set element.
fn address(segments: &[Segment]) -> Option<UnitKey> {
    let inside = segments
        .iter()
        .any(|segment| matches!(segment, Segment::Element(_)));
    (!inside).then(|| {
        UnitKey::of(&Path {
            segments: segments.to_vec(),
        })
    })
}

/// The position `segments` lead to inside `value`, a value placed at `at`.
fn placed_in(
    at: &[Step],
    value: &Value,
    segments: &[Segment],
    format: Format,
) -> Option<Vec<Step>> {
    match locate(value, segments, format) {
        Located::Present(steps, _) => Some([at, &steps].concat()),
        Located::Missing { .. } | Located::Duplicated => None,
    }
}

fn key_step(segment: &Segment) -> Option<Step> {
    match segment {
        Segment::Key(key) => Some(Step::Key(key.clone())),
        Segment::Select { .. } | Segment::Element(_) | Segment::Any => None,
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
            Edit::Uncomment { .. } | Edit::Comment { .. } | Edit::Carry { .. } => {}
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
mod kinds;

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
tool = {}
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
            Record {
                containers: [key(r#"repos[id="ruff"]"#), key(r#"repos[id="ruff"].args"#)].into(),
                ..record([
                    ("mine", owned(&text("old"))),
                    ("owned_gone", owned(&text("kept"))),
                    ("edited_gone", owned(&text("orig"))),
                    ("seed", seeded(&text("s"))),
                    ("relabel", owned(&text("w"))),
                    ("seeded_gone", seeded(&text("s"))),
                    ("list", owned(&Value::List(vec![text("a")]))),
                    ("tool.x", owned(&Value::Integer(1))),
                    (r#"repos[id="ruff"].args[="--fix"]"#, owned(&text("--fix"))),
                ])
            },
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
                ("list".to_owned(), Outcome::Removed),
                ("tool.x".to_owned(), Outcome::Removed),
                (
                    r#"repos[id="ruff"].args[="--fix"]"#.to_owned(),
                    Outcome::Removed
                ),
                (r#"repos[id="mypy"]"#.to_owned(), Outcome::Created),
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
                    r#"repos[id="mypy"]"#.to_owned(),
                    owned(&toml_value(r#"{ id = "mypy" }"#))
                ),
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
    fn plan_keeps_a_value_written_whole_when_its_parts_are_declared() {
        let snapshot = snapshot(
            &[],
            vec![("a.b", Value::Integer(2), Policy::Enforce)],
            record([("a", owned(&toml_value("{ b = 1 }")))]),
            "a = { b = 1 }\n",
        );

        let planned = plan(&snapshot, &Force::Off).unwrap();

        assert_eq!(
            outcomes(&planned),
            BTreeMap::from([("a.b".to_owned(), Outcome::Replaced)]),
        );
        assert_eq!(
            entries(&planned),
            BTreeMap::from([("a.b".to_owned(), owned(&Value::Integer(2)))]),
        );
        assert_eq!(written(&planned), toml("a = { b = 2 }\n"));
    }
}
