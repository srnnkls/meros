use std::path::Path;

use crate::error::AdoptError;
use crate::plan::{blocking, superseded};
use crate::record::{Entry, Record, Scheme};
use crate::unit::{Current, Policy, UnitKey, derive};
use crate::value::{Value, canonical_hash};
use crate::{FileState, Snapshot};

/// Records the current values `accept` takes in `file`'s target, over its existing record,
/// without writing: `Enforce` as `Owned`, `CreateOnly` as `Seeded`.
///
/// `accept` sees every present unit the target's schema addresses, and every unit a scalar
/// stands where its container belongs, with that scalar, which it records in the unit's
/// place; units it refuses keep their existing entries, as do entries without a current unit.
/// An accepted unit's comments ending a line where its declaration ends that line with one,
/// and the declared comments it holds above a value, are recorded as the tool's.
///
/// # Errors
///
/// Fails when no target in the snapshot names `file`, or an accepted value has no
/// canonical projection.
pub fn adopt(
    snapshot: &Snapshot,
    file: &Path,
    mut accept: impl FnMut(&UnitKey, &Value) -> Option<Policy>,
) -> Result<Record, AdoptError> {
    let read = snapshot
        .targets
        .iter()
        .find(|read| read.target.file == file)
        .ok_or_else(|| AdoptError::UnknownTarget {
            file: file.to_owned(),
        })?;
    let target = &read.target;
    let mut record = match target.record.scheme {
        Scheme::Meros1 => target.record.clone(),
        Scheme::Unknown => Record::default(),
    };
    if let FileState::Present { document, .. } = &read.file {
        for unit in derive(&target.schema, &target.declaration, document, target.format) {
            let (key, value) = match &unit.current {
                Current::Present(value) => (unit.key.clone(), value),
                Current::UnderScalar | Current::InWrongContainer => {
                    match blocking(document, target.format, &unit.key) {
                        Some(blocked) => blocked,
                        None => continue,
                    }
                }
                Current::Absent | Current::Duplicated => continue,
            };
            let Some(policy) = accept(&unit.key, value) else {
                continue;
            };
            let hash =
                canonical_hash(value, target.format).map_err(|_| AdoptError::Unprojectable {
                    file: target.file.clone(),
                    unit: key.clone(),
                })?;
            let entry = match policy {
                Policy::Enforce => Entry::Owned { hash },
                Policy::CreateOnly => Entry::Seeded { hash },
            };
            let taken = superseded(document, target.format, &unit);
            if !taken.is_empty() {
                let owned = record.comments.entry(unit.key.clone()).or_default();
                owned.extend(taken);
                owned.sort();
                owned.dedup();
            }
            record
                .entries
                .retain(|other, _| unit.identity || !other.segments().starts_with(key.segments()));
            record.entries.insert(key, entry);
        }
    }
    Ok(record)
}
