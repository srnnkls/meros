use crate::error::SchemaError;
use crate::path::{Path, Segment};

/// How a container path's children are identified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    /// The whole value is one unit.
    Atomic,
    /// Each scalar element of a list is a unit.
    Set,
    /// Each map element of a list is a unit, identified by the named field.
    Keyed(String),
    /// Each member of a map is a unit.
    Members,
}

impl Identity {
    /// Whether a `[]` schema entry may refine the container's elements or members.
    pub(crate) fn refinable(&self) -> bool {
        matches!(self, Self::Keyed(_) | Self::Members)
    }
}

/// Identity per container path for one file; paths without an entry are `Atomic`.
#[derive(Debug, Clone, Default)]
pub struct Schema {
    pub(crate) entries: Vec<(Path, Identity)>,
}

impl Schema {
    /// Fails on an entry ending in `[]` other than `Members`, the one identity it takes;
    /// on an entry nested inside an atomic unit: below another entry other than through a `[]`
    /// refining its keyed elements or members or a named member with an entry of its own, or
    /// below a `[]` with no such entry; and on a `Members` container refining its members both
    /// through `[]` and by name.
    pub(crate) fn validate(&self) -> Result<(), SchemaError> {
        for (path, identity) in &self.entries {
            let segments = &path.segments;
            let nested = |atomic: &[Segment]| SchemaError::NestedInAtomic {
                path: path.clone(),
                atomic: Path {
                    segments: atomic.to_vec(),
                },
            };
            if segments.last() == Some(&Segment::Any) && *identity != Identity::Members {
                return Err(SchemaError::RefinedElement { path: path.clone() });
            }
            for (container, identity) in &self.entries {
                let depth = container.segments.len();
                if depth < segments.len()
                    && segments.starts_with(&container.segments)
                    && !(identity.refinable() && segments[depth] == Segment::Any)
                    && !self.names_member(&segments[..=depth], identity)
                {
                    return Err(nested(&container.segments));
                }
            }
            if let Some((Segment::Key(_), parent)) = segments.split_last()
                && self.names_member(segments, &self.identity(parent))
                && self.entries.iter().any(|(other, _)| {
                    other.segments.starts_with(parent)
                        && other.segments.get(parent.len()) == Some(&Segment::Any)
                })
            {
                return Err(SchemaError::MixedRefinement {
                    path: Path {
                        segments: parent.to_vec(),
                    },
                });
            }
            for (depth, _) in segments
                .iter()
                .enumerate()
                .filter(|(_, segment)| **segment == Segment::Any)
            {
                if !self.entries.iter().any(|(container, identity)| {
                    container.segments == segments[..depth] && identity.refinable()
                }) {
                    return Err(nested(&segments[..depth]));
                }
            }
        }
        Ok(())
    }

    /// The identity of the entry at `path`; a path without an entry is `Atomic`.
    pub(crate) fn identity(&self, path: &[Segment]) -> Identity {
        self.entries
            .iter()
            .find(|(entry, _)| entry.segments == path)
            .map_or(Identity::Atomic, |(_, identity)| identity.clone())
    }

    /// Whether each field of the elements or members at `path`, ending in `[]`, is a unit.
    pub(crate) fn refines_all(&self, path: &[Segment]) -> bool {
        path.last() == Some(&Segment::Any) && self.identity(path) == Identity::Members
    }

    /// Whether `member` names one member of a `Members` container, `container` being that
    /// container's identity, and has an entry of its own that refines it alone.
    pub(crate) fn names_member(&self, member: &[Segment], container: &Identity) -> bool {
        *container == Identity::Members
            && matches!(member.last(), Some(Segment::Key(_)))
            && self.entries.iter().any(|(path, _)| path.segments == member)
    }
}

impl Schema {
    /// The schema every one of `documents` agrees on: each map `Members`, each list
    /// `Atomic`. `None` when a path holds a map in one document and another value in
    /// another.
    ///
    /// # Errors
    ///
    /// Fails when a document cannot be parsed as `format`.
    pub fn inferred(
        format: crate::Format,
        documents: &[&[u8]],
    ) -> Result<Option<Self>, crate::FormatError> {
        let mut kinds: std::collections::BTreeMap<Vec<String>, bool> =
            std::collections::BTreeMap::new();
        for bytes in documents {
            let document = crate::format::parse(format, bytes)?;
            let mut agree = true;
            visit(&document.value, &mut Vec::new(), &mut |path, map| {
                if !path.is_empty() && *kinds.entry(path.to_vec()).or_insert(map) != map {
                    agree = false;
                }
            });
            if !agree {
                return Ok(None);
            }
        }
        Ok(Some(
            kinds
                .into_iter()
                .filter(|(_, map)| *map)
                .map(|(keys, _)| {
                    (
                        Path {
                            segments: keys.into_iter().map(Segment::Key).collect(),
                        },
                        Identity::Members,
                    )
                })
                .collect(),
        ))
    }
}

/// Calls `found` with every path in `value` and whether a map stands there.
fn visit(value: &crate::Value, path: &mut Vec<String>, found: &mut impl FnMut(&[String], bool)) {
    let crate::Value::Map(members) = value else {
        found(path, false);
        return;
    };
    found(path, true);
    for (key, member) in members {
        path.push(key.clone());
        visit(member, path, found);
        path.pop();
    }
}

impl FromIterator<(Path, Identity)> for Schema {
    fn from_iter<I: IntoIterator<Item = (Path, Identity)>>(entries: I) -> Self {
        Self {
            entries: entries.into_iter().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Identity, Schema};
    use crate::error::SchemaError;
    use crate::path::Path;

    fn schema(entries: &[(&str, Identity)]) -> Schema {
        entries
            .iter()
            .map(|(text, identity)| (Path::parse(text).unwrap(), identity.clone()))
            .collect()
    }

    #[test]
    fn validate_rejects_entries_nested_in_atomic_units() {
        assert_eq!(
            schema(&[
                ("lint.select", Identity::Set),
                ("repos", Identity::Keyed("id".to_owned())),
                ("repos[].args", Identity::Set),
                ("hooks", Identity::Keyed("name".to_owned())),
                ("hooks[]", Identity::Members),
                ("hooks[].args", Identity::Set),
                ("mcpServers", Identity::Members),
                ("mcpServers[].env", Identity::Members),
                ("workspace", Identity::Members),
                ("workspace.package", Identity::Members),
                ("workspace.package.keywords", Identity::Set),
            ])
            .validate(),
            Ok(()),
        );

        for (entries, nested, atomic) in [
            (
                vec![("tool", Identity::Atomic), ("tool.x.y", Identity::Set)],
                "tool.x.y",
                "tool",
            ),
            (
                vec![
                    ("repos", Identity::Keyed("id".to_owned())),
                    ("repos[].args", Identity::Atomic),
                    ("repos[].args.x", Identity::Members),
                ],
                "repos[].args.x",
                "repos[].args",
            ),
            (
                vec![("a", Identity::Members), ("a.b.c", Identity::Set)],
                "a.b.c",
                "a",
            ),
            (vec![("x[].y", Identity::Set)], "x[].y", "x"),
            (
                vec![("x", Identity::Set), ("x[].y", Identity::Set)],
                "x[].y",
                "x",
            ),
            (
                vec![("repos[].args", Identity::Set)],
                "repos[].args",
                "repos",
            ),
        ] {
            assert_eq!(
                schema(&entries).validate(),
                Err(SchemaError::NestedInAtomic {
                    path: Path::parse(nested).unwrap(),
                    atomic: Path::parse(atomic).unwrap(),
                }),
            );
        }

        assert_eq!(
            schema(&[
                ("a", Identity::Members),
                ("a.b", Identity::Members),
                ("a[].c", Identity::Set),
            ])
            .validate(),
            Err(SchemaError::MixedRefinement {
                path: Path::parse("a").unwrap(),
            }),
        );

        assert_eq!(
            schema(&[("x", Identity::Members), ("x[]", Identity::Set)]).validate(),
            Err(SchemaError::RefinedElement {
                path: Path::parse("x[]").unwrap(),
            }),
        );
    }
}
