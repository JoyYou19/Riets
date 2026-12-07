//! Graph WAL records: one change to the explicit edges per record.
//!
//! Records name documents by their external id and relationship types by name, never by
//! in-memory keys, so replaying them into a fresh store gives the same graph. Applying a
//! record twice changes nothing, so a replay that repeats records is harmless.
//!
//! Encoding (little endian): `[format version u8][record kind u8][fields]`. Text is a `u32`
//! byte length then UTF-8 bytes; an optional value is a `u8` presence flag (0 or 1) then the
//! value. The WAL frame around a record already carries its length and CRC.

use crate::{GraphError, GraphStore};

/// Version written as the first byte of every record. Bump it when the layout changes, and
/// keep decoding the older versions.
const RECORD_FORMAT_VERSION: u8 = 1;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordKind {
    Link = 1,
    Unlink = 2,
    Clear = 3,
    Batch = 4,
}

impl TryFrom<u8> for RecordKind {
    type Error = GraphError;

    fn try_from(kind_byte: u8) -> Result<Self, Self::Error> {
        match kind_byte {
            1 => Ok(Self::Link),
            2 => Ok(Self::Unlink),
            3 => Ok(Self::Clear),
            4 => Ok(Self::Batch),
            unknown_kind => Err(damaged(format!("unknown record kind {unknown_kind}"))),
        }
    }
}
/// One change to the graph's explicit edges, as written to the graph WAL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphRecord {
    /// Create an explicit edge, or replace its properties if it exists.
    Link {
        from: String,
        to: String,
        relation: String,
        edge_key: Option<String>,
        props: Option<Box<[u8]>>,
    },
    /// Remove an explicit edge. Removing one that isn't there is not an error.
    Unlink {
        from: String,
        to: String,
        relation: String,
        edge_key: Option<String>,
    },
    /// Remove everything: written by `clear_all` before the graph files are reset.
    Clear,
    Batch(Vec<Self>),
}

impl GraphRecord {
    /// The record as WAL payload bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.encoded_length_estimate());
        match self {
            Self::Link {
                from,
                to,
                relation,
                edge_key,
                props,
            } => {
                encode_link_into(
                    &mut bytes,
                    from,
                    to,
                    relation,
                    edge_key.as_deref(),
                    props.as_deref(),
                );
            }
            Self::Unlink {
                from,
                to,
                relation,
                edge_key,
            } => {
                bytes.push(RECORD_FORMAT_VERSION);
                bytes.push(RecordKind::Link as u8);
                write_text(&mut bytes, from);
                write_text(&mut bytes, to);
                write_text(&mut bytes, relation);
                write_optional_text(&mut bytes, edge_key.as_deref());
            }
            Self::Clear => {
                bytes.push(RECORD_FORMAT_VERSION);
                bytes.push(RecordKind::Link as u8);
            }
            Self::Batch(records) => {
                bytes.push(RECORD_FORMAT_VERSION);
                bytes.push(RecordKind::Batch as u8);
                write_length(&mut bytes, records.len());
                for record in records {
                    let record_bytes = record.encode();
                    write_length(&mut bytes, record_bytes.len());
                    bytes.extend_from_slice(&record_bytes);
                }
            }
        }
        bytes
    }

    /// Reads a record written by `encode`. Every length is checked against the bytes that
    /// are left, so damaged input gives an error, never a panic or a huge allocation.
    pub fn decode(bytes: &[u8]) -> Result<Self, GraphError> {
        let mut reader = RecordReader { bytes, position: 0 };
        let version = reader.read_u8()?;
        if version != RECORD_FORMAT_VERSION {
            return Err(damaged(format!("unknown record format version {version}")));
        }
        let record = match RecordKind::try_from(reader.read_u8()?)? {
            RecordKind::Link => Self::Link {
                from: reader.read_text()?,
                to: reader.read_text()?,
                relation: reader.read_text()?,
                edge_key: reader.read_optional_text()?,
                props: reader.read_optional_bytes()?,
            },
            RecordKind::Unlink => Self::Unlink {
                from: reader.read_text()?,
                to: reader.read_text()?,
                relation: reader.read_text()?,
                edge_key: reader.read_optional_text()?,
            },
            RecordKind::Clear => Self::Clear,
            RecordKind::Batch => {
                let record_count = reader.read_length()?;
                // every entry takes at least its 4-byte length: a damaged count can't allocate much
                let mut records = Vec::with_capacity(record_count.min(bytes.len() / 4));
                for entry_number in 0..record_count {
                    let entry = Self::decode(reader.read_bytes()?)?;
                    if !matches!(entry, Self::Link { .. } | Self::Unlink { .. }) {
                        return Err(damaged(format!(
                            "batch entry {entry_number} is not a link or unlink"
                        )));
                    }
                    records.push(entry);
                }
                Self::Batch(records)
            }
        };
        let unread_bytes = bytes.len().saturating_sub(reader.position);
        if unread_bytes != 0 {
            return Err(damaged(format!(
                "{unread_bytes} bytes left after the record"
            )));
        }
        Ok(record)
    }

    /// Applies the record to `graph`. Safe to apply again: linking an existing edge only sets
    /// its properties, and unlinking a missing edge does nothing.
    pub fn apply(&self, graph: &mut GraphStore) -> Result<(), GraphError> {
        match self {
            Self::Link {
                from,
                to,
                relation,
                edge_key,
                props,
            } => graph
                .link(from, to, relation, edge_key.as_deref(), props.clone())
                .map(|_edge| ()),
            Self::Unlink {
                from,
                to,
                relation,
                edge_key,
            } => {
                // false = already gone, which is what a repeated unlink should find
                let _removed = graph.unlink(from, to, relation, edge_key.as_deref());
                Ok(())
            }
            Self::Clear => {
                *graph = GraphStore::new();
                Ok(())
            }
            Self::Batch(records) => {
                let mut first_error = None;
                for record in records {
                    if let Err(error) = record.apply(graph) {
                        first_error.get_or_insert(error);
                    }
                }
                first_error.map_or(Ok(()), Err)
            }
        }
    }

    pub fn encoded_length_estimate(&self) -> usize {
        let text_length = |text: &str| 4 + text.len();
        match self {
            Self::Link {
                from,
                to,
                relation,
                edge_key,
                props,
            } => {
                2 + text_length(from)
                    + text_length(to)
                    + text_length(relation)
                    + 1
                    + edge_key.as_deref().map_or(0, text_length)
                    + 1
                    + props
                        .as_deref()
                        .map_or(0, |prop_bytes| 4 + prop_bytes.len())
            }
            Self::Unlink {
                from,
                to,
                relation,
                edge_key,
            } => {
                2 + text_length(from)
                    + text_length(to)
                    + text_length(relation)
                    + 1
                    + edge_key.as_deref().map_or(0, text_length)
            }
            Self::Clear => 2,
            Self::Batch(records) => {
                2 + 4
                    + records
                        .iter()
                        .map(|record| 4 + record.encoded_length_estimate())
                        .sum::<usize>()
            }
        }
    }
    #[must_use]
    pub fn change_count(&self) -> u64 {
        match self {
            Self::Batch(records) => u64::try_from(records.len()).unwrap_or(u64::MAX),
            Self::Link { .. } | Self::Unlink { .. } | Self::Clear => 1,
        }
    }
}

/// Appends a `Link` record built from borrowed values, exactly as `GraphRecord::encode` would
/// write it. The snapshot uses this to write every explicit edge without copying it first.
#[allow(
    clippy::redundant_pub_crate,
    reason = "`pub` here trips rustc's unreachable_pub instead"
)]
pub(crate) fn encode_link_into(
    bytes: &mut Vec<u8>,
    from: &str,
    to: &str,
    relation: &str,
    edge_key: Option<&str>,
    props: Option<&[u8]>,
) {
    bytes.push(RECORD_FORMAT_VERSION);
    bytes.push(RecordKind::Link as u8);
    write_text(bytes, from);
    write_text(bytes, to);
    write_text(bytes, relation);
    write_optional_text(bytes, edge_key);
    write_optional_bytes(bytes, props);
}

const fn damaged(reason: String) -> GraphError {
    GraphError::DamagedRecord(reason)
}

/// Lengths are written as u32. A single value over 4 GiB can't occur: the WAL rejects
/// records over 1 GiB before anything is written.
fn write_length(bytes: &mut Vec<u8>, length: usize) {
    let length = u32::try_from(length).unwrap_or(u32::MAX);
    bytes.extend_from_slice(&length.to_le_bytes());
}

fn write_text(bytes: &mut Vec<u8>, text: &str) {
    write_length(bytes, text.len());
    bytes.extend_from_slice(text.as_bytes());
}

fn write_optional_text(bytes: &mut Vec<u8>, text: Option<&str>) {
    match text {
        Some(text) => {
            bytes.push(1);
            write_text(bytes, text);
        }
        None => bytes.push(0),
    }
}

fn write_optional_bytes(bytes: &mut Vec<u8>, value: Option<&[u8]>) {
    match value {
        Some(value) => {
            bytes.push(1);
            write_length(bytes, value.len());
            bytes.extend_from_slice(value);
        }
        None => bytes.push(0),
    }
}

/// Reads fields front to back, checking every length against what is left.
struct RecordReader<'bytes> {
    bytes: &'bytes [u8],
    position: usize,
}

impl<'bytes> RecordReader<'bytes> {
    fn take(&mut self, count: usize) -> Result<&'bytes [u8], GraphError> {
        let end = self
            .position
            .checked_add(count)
            .ok_or_else(|| damaged("length overflow".to_owned()))?;
        let taken = self.bytes.get(self.position..end).ok_or_else(|| {
            damaged(format!(
                "needs {count} bytes at {}, record has {}",
                self.position,
                self.bytes.len()
            ))
        })?;
        self.position = end;
        Ok(taken)
    }

    fn read_u8(&mut self) -> Result<u8, GraphError> {
        self.take(1)?
            .first()
            .copied()
            .ok_or_else(|| damaged("missing byte".to_owned()))
    }

    fn read_length(&mut self) -> Result<usize, GraphError> {
        let length_bytes: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_wrong_size| damaged("bad length field".to_owned()))?;
        usize::try_from(u32::from_le_bytes(length_bytes))
            .map_err(|_too_large| damaged("length too large for this platform".to_owned()))
    }

    fn read_bytes(&mut self) -> Result<&'bytes [u8], GraphError> {
        let length = self.read_length()?;
        self.take(length)
    }

    fn read_text(&mut self) -> Result<String, GraphError> {
        let text_bytes = self.read_bytes()?;
        std::str::from_utf8(text_bytes)
            .map(str::to_owned)
            .map_err(|utf8_error| damaged(format!("text is not UTF-8: {utf8_error}")))
    }

    fn read_presence(&mut self) -> Result<bool, GraphError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(damaged(format!(
                "presence flag is {other}, expected 0 or 1"
            ))),
        }
    }

    fn read_optional_text(&mut self) -> Result<Option<String>, GraphError> {
        if self.read_presence()? {
            self.read_text().map(Some)
        } else {
            Ok(None)
        }
    }

    fn read_optional_bytes(&mut self) -> Result<Option<Box<[u8]>>, GraphError> {
        if self.read_presence()? {
            self.read_bytes().map(|value| Some(Box::from(value)))
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link_record(edge_key: Option<&str>, props: Option<&[u8]>) -> GraphRecord {
        GraphRecord::Link {
            from: "p1".to_owned(),
            to: "p2".to_owned(),
            relation: "KNOWS".to_owned(),
            edge_key: edge_key.map(str::to_owned),
            props: props.map(Box::from),
        }
    }

    #[test]
    fn every_kind_survives_encode_and_decode() {
        let records = [
            link_record(None, None),
            link_record(Some("since-2019"), Some(br#"{"since":2019}"#)),
            GraphRecord::Unlink {
                from: "p1".to_owned(),
                to: "p2".to_owned(),
                relation: "KNOWS".to_owned(),
                edge_key: Some("since-2019".to_owned()),
            },
            GraphRecord::Clear,
        ];
        for record in records {
            assert_eq!(GraphRecord::decode(&record.encode()), Ok(record.clone()));
        }
    }

    #[test]
    fn non_ascii_ids_and_empty_props_round_trip() {
        let record = GraphRecord::Link {
            from: "dokuments-ā".to_owned(),
            to: "文書".to_owned(),
            relation: "ATSAUCAS_UZ".to_owned(),
            edge_key: Some(String::new()),
            props: Some(Box::from(&b""[..])),
        };
        assert_eq!(GraphRecord::decode(&record.encode()), Ok(record));
    }

    #[test]
    fn estimate_matches_the_encoded_size() {
        let record = link_record(Some("role-1"), Some(b"lead"));
        assert_eq!(record.encode().len(), record.encoded_length_estimate());
    }

    #[test]
    fn every_truncation_is_an_error_not_a_panic() {
        let encoded = link_record(Some("role-1"), Some(b"lead")).encode();
        for length in 0..encoded.len() {
            let truncated = encoded.get(..length).unwrap_or_default();
            assert!(
                GraphRecord::decode(truncated).is_err(),
                "decoded {length} bytes"
            );
        }
    }

    // #[test]
    // fn huge_length_field_does_not_allocate() {
    //     // version, Link, then a text length of u32::MAX with nothing after it
    //     let mut bytes = vec![RECORD_FORMAT_VERSION, KIND_LINK];
    //     bytes.extend_from_slice(&u32::MAX.to_le_bytes());
    //     assert!(matches!(GraphRecord::decode(&bytes), Err(GraphError::DamagedRecord(_))));
    // }

    #[test]
    fn unknown_version_kind_flag_and_trailing_bytes_are_rejected() {
        let mut wrong_version = GraphRecord::Clear.encode();
        if let Some(version) = wrong_version.first_mut() {
            *version = 99;
        }
        assert!(GraphRecord::decode(&wrong_version).is_err());
        assert!(GraphRecord::decode(&[RECORD_FORMAT_VERSION, 42]).is_err());

        let mut bad_flag = GraphRecord::Unlink {
            from: "a".to_owned(),
            to: "b".to_owned(),
            relation: "R".to_owned(),
            edge_key: None,
        }
        .encode();
        if let Some(flag) = bad_flag.last_mut() {
            *flag = 7;
        }
        assert!(GraphRecord::decode(&bad_flag).is_err());

        let mut trailing = GraphRecord::Clear.encode();
        trailing.push(0);
        assert!(GraphRecord::decode(&trailing).is_err());
    }

    #[test]
    fn applying_twice_gives_the_same_graph() {
        let mut graph = GraphStore::new();
        let link = link_record(None, Some(b"first"));
        assert!(link.apply(&mut graph).is_ok());
        assert!(link.apply(&mut graph).is_ok());
        assert_eq!(graph.edge_count(), 1);

        let unlink = GraphRecord::Unlink {
            from: "p1".to_owned(),
            to: "p2".to_owned(),
            relation: "KNOWS".to_owned(),
            edge_key: None,
        };
        assert!(unlink.apply(&mut graph).is_ok());
        assert!(
            unlink.apply(&mut graph).is_ok(),
            "unlinking a missing edge is fine on replay"
        );
        assert_eq!(graph.edge_count(), 0);
    }

    #[test]
    fn unlink_leaves_embedded_edges_alone() {
        let mut graph = GraphStore::new();
        let embedded = crate::EmbeddedEdge {
            target: "p2",
            relation: "KNOWS",
            edge_key: None,
            props: None,
        };
        assert!(graph.set_embedded("p1", vec![embedded]).is_ok());
        let unlink = GraphRecord::Unlink {
            from: "p1".to_owned(),
            to: "p2".to_owned(),
            relation: "KNOWS".to_owned(),
            edge_key: None,
        };
        assert!(unlink.apply(&mut graph).is_ok());
        assert_eq!(graph.edge_count(), 1);
    }

    #[test]
    fn clear_empties_the_graph() {
        let mut graph = GraphStore::new();
        assert!(link_record(None, None).apply(&mut graph).is_ok());
        assert!(GraphRecord::Clear.apply(&mut graph).is_ok());
        assert_eq!((graph.node_count(), graph.edge_count()), (0, 0));
    }

    #[test]
    fn self_link_in_a_record_is_reported() {
        let record = GraphRecord::Link {
            from: "p1".to_owned(),
            to: "p1".to_owned(),
            relation: "KNOWS".to_owned(),
            edge_key: None,
            props: None,
        };
        assert!(record.apply(&mut GraphStore::new()).is_err());
    }
}
