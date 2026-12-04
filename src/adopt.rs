use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::error::AdoptError;
use crate::record::{Entry, Record, Scheme};
use crate::unit::{Current, Policy, UnitKey, derive};
use crate::value::{Value, canonical_hash};
use crate::{FileState, Snapshot};

/// Records the current values `accept` takes in `file`'s target, over its existing record,
/// without writing: `Enforce` as `Owned`, `CreateOnly` as `Seeded`.
///
/// `accept` sees every present unit the target's schema addresses; units it refuses keep
/// their existing entries, as do entries without a current unit.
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
    let (mut entries, containers) = match target.record.scheme {
        Scheme::Meros1 => (
            target.record.entries.clone(),
            target.record.containers.clone(),
        ),
        Scheme::Unknown => (BTreeMap::new(), BTreeSet::new()),
    };
    if let FileState::Present { document, .. } = &read.file {
        for unit in derive(&target.schema, &target.declaration, document, target.format) {
            let Current::Present(value) = &unit.current else {
                continue;
            };
            let Some(policy) = accept(&unit.key, value) else {
                continue;
            };
            let hash =
                canonical_hash(value, target.format).map_err(|_| AdoptError::Unprojectable {
                    file: target.file.clone(),
                    unit: unit.key.clone(),
                })?;
            let entry = match policy {
                Policy::Enforce => Entry::Owned { hash },
                Policy::CreateOnly => Entry::Seeded { hash },
            };
            entries.insert(unit.key, entry);
        }
    }
    Ok(Record {
        scheme: Scheme::Meros1,
        entries,
        containers,
    })
}
