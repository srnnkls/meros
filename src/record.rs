use std::collections::{BTreeMap, BTreeSet};

use serde::de::{DeserializeOwned, Error};
use serde::{Deserialize, Deserializer, Serialize};

use crate::comment::Comment;
use crate::unit::{Policy, UnitKey};

/// What the tool last wrote in one file; the caller stores it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Record {
    /// The hash scheme the entries use.
    pub scheme: Scheme,
    /// The recorded units, `Owned` or `Seeded`, sorted by key.
    pub entries: BTreeMap<UnitKey, Entry>,
    /// The containers and keyed elements the tool created around its entries, by address; an
    /// emptied container goes only when it is one of these. Omitted when empty.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub containers: BTreeSet<UnitKey>,
    /// The comments the tool wrote, by the unit they sit in, relative to it. Omitted when
    /// empty.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub comments: BTreeMap<UnitKey, Vec<Comment>>,
}

impl<'de> Deserialize<'de> for Record {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Stored {
            #[serde(default = "Scheme::missing")]
            scheme: Scheme,
            entries: Option<serde_json::Value>,
            containers: Option<serde_json::Value>,
            comments: Option<serde_json::Value>,
        }

        fn optional<T: Default + DeserializeOwned, E: Error>(
            value: Option<serde_json::Value>,
        ) -> Result<T, E> {
            value
                .map(serde_json::from_value)
                .transpose()
                .map(Option::unwrap_or_default)
                .map_err(E::custom)
        }

        let Stored {
            scheme,
            entries,
            containers,
            comments,
        } = Stored::deserialize(deserializer)?;
        match scheme {
            Scheme::Meros1 => {
                let entries = entries.ok_or_else(|| D::Error::missing_field("entries"))?;
                Ok(Self {
                    scheme,
                    entries: serde_json::from_value(entries).map_err(D::Error::custom)?,
                    containers: optional(containers)?,
                    comments: optional(comments)?,
                })
            }
            Scheme::Unknown => Ok(Self {
                scheme,
                ..Self::default()
            }),
        }
    }
}

/// The hash scheme of a record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scheme {
    /// `meros-1`: SHA-256 over RFC 8785 JSON of the typed projection.
    #[default]
    #[serde(rename = "meros-1")]
    Meros1,
    /// A missing or unrecognized scheme: the record counts as no record.
    #[serde(other)]
    Unknown,
}

impl Scheme {
    fn missing() -> Self {
        Self::Unknown
    }
}

/// What the tool last wrote at one unit, under the contract the unit is held by now;
/// serialized `{"owned": "<hex>"}` or `{"seeded": "<hex>"}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Entry {
    /// An `Enforce` unit.
    #[serde(with = "hex")]
    Owned {
        /// The canonical hash of the written value.
        hash: [u8; 32],
    },
    /// A `CreateOnly` unit, marking that the tool seeded it.
    #[serde(with = "hex")]
    Seeded {
        /// The canonical hash of the written value.
        hash: [u8; 32],
    },
}

impl Entry {
    /// The `Owned` entry of `value` as `format` holds it; `None` for a value without a
    /// canonical projection.
    #[must_use]
    pub fn owned(value: &crate::Value, format: crate::Format) -> Option<Self> {
        crate::value::canonical_hash(value, format)
            .ok()
            .map(|hash| Self::Owned { hash })
    }

    /// The entry as `policy` holds its unit.
    pub(crate) fn under(self, policy: &Policy) -> Self {
        let hash = *self.hash();
        match policy {
            Policy::Enforce => Self::Owned { hash },
            Policy::CreateOnly => Self::Seeded { hash },
        }
    }

    /// The canonical hash of the written value.
    #[must_use]
    pub fn hash(&self) -> &[u8; 32] {
        match self {
            Self::Owned { hash } | Self::Seeded { hash } => hash,
        }
    }
}

mod hex {
    use std::fmt::Write;

    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        hash: &[u8; 32],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let text = hash
            .iter()
            .fold(String::with_capacity(64), |mut text, byte| {
                let _ = write!(text, "{byte:02x}");
                text
            });
        serializer.serialize_str(&text)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<[u8; 32], D::Error> {
        let text = String::deserialize(deserializer)?;
        let invalid = || D::Error::custom("hash is not 64 hex digits");
        if text.len() != 64 {
            return Err(invalid());
        }
        let digit = |byte: u8| {
            char::from(byte)
                .to_digit(16)
                .and_then(|digit| u8::try_from(digit).ok())
        };
        let mut hash = [0; 32];
        let (pairs, _) = text.as_bytes().as_chunks::<2>();
        for (byte, &[high, low]) in hash.iter_mut().zip(pairs) {
            let (high, low) = digit(high).zip(digit(low)).ok_or_else(invalid)?;
            *byte = high << 4 | low;
        }
        Ok(hash)
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, Record, Scheme};
    use crate::unit::UnitKey;

    const HASH_A: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const HASH_B: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    #[test]
    fn record_serializes_scheme_and_sorted_tagged_entries_and_reads_unknown_schemes() {
        let unsorted = format!(
            r#"{{"scheme":"meros-1","entries":{{"b":{{"seeded":"{HASH_B}"}},"a":{{"owned":"{HASH_A}"}}}}}}"#
        );
        let record: Record = serde_json::from_str(&unsorted).unwrap();
        assert_eq!(record.scheme, Scheme::Meros1);
        let kinds: Vec<(&str, &str, u8)> = record
            .entries
            .iter()
            .map(|(key, entry)| match entry {
                Entry::Owned { hash } => (key.as_str(), "owned", hash[0]),
                Entry::Seeded { hash } => (key.as_str(), "seeded", hash[0]),
            })
            .collect();
        assert_eq!(kinds, [("a", "owned", 0x01), ("b", "seeded", 0xfe)]);

        assert_eq!(
            serde_json::to_string(&record).unwrap(),
            format!(
                r#"{{"scheme":"meros-1","entries":{{"a":{{"owned":"{HASH_A}"}},"b":{{"seeded":"{HASH_B}"}}}}}}"#
            ),
        );

        for unknown in [r#"{"scheme":"meros-9","entries":{}}"#, r#"{"entries":{}}"#] {
            let record: Record = serde_json::from_str(unknown).unwrap();
            assert_eq!(record.scheme, Scheme::Unknown, "{unknown}");
        }

        assert!(record.containers.is_empty());
        let with_containers = format!(
            r#"{{"scheme":"meros-1","entries":{{"a.b":{{"owned":"{HASH_A}"}}}},"containers":["a"]}}"#
        );
        let record: Record = serde_json::from_str(&with_containers).unwrap();
        assert_eq!(
            record
                .containers
                .iter()
                .map(UnitKey::as_str)
                .collect::<Vec<_>>(),
            ["a"]
        );
        assert_eq!(serde_json::to_string(&record).unwrap(), with_containers);

        let long_hash =
            format!(r#"{{"scheme":"meros-2","entries":{{"a":{{"owned":"{HASH_A}{HASH_B}"}}}}}}"#);
        for unknown in [
            r#"{"scheme":"meros-2"}"#,
            r#"{"scheme":"meros-2","entries":{"a":{"seeded":"00"}}}"#,
            r#"{"scheme":"meros-2","entries":{"a":{"digest":"00"}}}"#,
            &long_hash,
        ] {
            let record: Record = serde_json::from_str(unknown).unwrap();
            assert_eq!(record.scheme, Scheme::Unknown, "{unknown}");
            assert!(record.entries.is_empty(), "{unknown}");
        }
    }
}
