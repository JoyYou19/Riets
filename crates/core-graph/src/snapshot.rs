//! Snapshot of the explicit edges: one file that, with the graph WAL segments after it, gives
//! back every edge created with `link`. Embedded edges are not in it; they are rebuilt from
//! the documents.
//!
//! Layout (little endian):
//!
//! | Bytes | Field |
//! | -- | -- |
//! | 8 | magic `CLGRAPH1` |
//! | 4 | format version |
//! | 8 | covered WAL segment: every WAL segment up to this number is in the snapshot |
//! | 8 | edge count |
//! | … | per edge: `u32` length, then a `Link` record exactly as the WAL writes it |
//! | 4 | CRC-32 of everything before it |
//!
//! The file is written to a temporary path, fsynced, then renamed over the old one, so a
//! crash leaves either the old snapshot or the new one, never half of one.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use crate::record::encode_link_into;
use crate::{GraphError, GraphRecord, GraphStore};

const SNAPSHOT_MAGIC: &[u8; 8] = b"CLGRAPH1";
/// Bump when the layout changes, and keep reading the older versions.
const SNAPSHOT_FORMAT_VERSION: u32 = 1;

const MAGIC_LENGTH: usize = 8;
const VERSION_OFFSET: usize = MAGIC_LENGTH;
const COVERED_SEGMENT_OFFSET: usize = VERSION_OFFSET + 4;
const EDGE_COUNT_OFFSET: usize = COVERED_SEGMENT_OFFSET + 8;
const HEADER_LENGTH: usize = EDGE_COUNT_OFFSET + 8;
const RECORD_LENGTH_SIZE: usize = 4;
const CHECKSUM_LENGTH: usize = 4;

/// A graph read back from a snapshot file.
#[derive(Debug)]
pub struct LoadedSnapshot {
    /// Holds the snapshot's explicit edges only.
    pub graph: GraphStore,
    /// Replay the graph WAL from the segment after this one.
    pub covered_wal_segment: u64,
}

/// The snapshot of `graph`'s explicit edges as file bytes.
///
/// Call it while holding the graph's read lock, right after rotating the graph WAL, and pass
/// the number of the segment that was closed: no write can land between the rotate and the
/// encode, so the snapshot holds exactly the records up to that segment. Encoding is in
/// memory only; write the bytes with `write_snapshot_file` after releasing the lock.
pub fn encode_snapshot(graph: &GraphStore, covered_wal_segment: u64) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEADER_LENGTH + CHECKSUM_LENGTH);
    bytes.extend_from_slice(SNAPSHOT_MAGIC);
    bytes.extend_from_slice(&SNAPSHOT_FORMAT_VERSION.to_le_bytes());
    bytes.extend_from_slice(&covered_wal_segment.to_le_bytes());
    bytes.extend_from_slice(&0_u64.to_le_bytes()); // edge count, filled in after the edges

    let mut edge_count: u64 = 0;
    for edge in graph.explicit_edges() {
        let length_position = bytes.len();
        bytes.extend_from_slice(&0_u32.to_le_bytes()); // record length, filled in below
        encode_link_into(
            &mut bytes,
            edge.from,
            edge.to,
            edge.relation,
            edge.edge_key,
            edge.props,
        );
        // one edge can't reach 4 GiB: the WAL refused any record over 1 GiB when it was linked
        let record_length = bytes
            .len()
            .saturating_sub(length_position + RECORD_LENGTH_SIZE);
        let record_length = u32::try_from(record_length).unwrap_or(u32::MAX);
        if let Some(length_slot) =
            bytes.get_mut(length_position..length_position + RECORD_LENGTH_SIZE)
        {
            length_slot.copy_from_slice(&record_length.to_le_bytes());
        }
        edge_count += 1;
    }
    if let Some(count_slot) = bytes.get_mut(EDGE_COUNT_OFFSET..HEADER_LENGTH) {
        count_slot.copy_from_slice(&edge_count.to_le_bytes());
    }
    let checksum = crc32fast::hash(&bytes);
    bytes.extend_from_slice(&checksum.to_le_bytes());
    bytes
}

/// Reads snapshot bytes back into a graph. The checksum is checked before anything else, so
/// a damaged file is rejected as a whole instead of giving back part of the edges.
pub fn decode_snapshot(bytes: &[u8]) -> Result<LoadedSnapshot, GraphError> {
    if bytes.len() < HEADER_LENGTH + CHECKSUM_LENGTH {
        return Err(damaged(format!(
            "{} bytes is shorter than the header",
            bytes.len()
        )));
    }
    let content_length = bytes.len() - CHECKSUM_LENGTH;
    let content = bytes.get(..content_length).unwrap_or_default();
    let stored_checksum = u32::from_le_bytes(fixed_bytes(bytes, content_length)?);
    if crc32fast::hash(content) != stored_checksum {
        return Err(damaged("checksum does not match".to_owned()));
    }
    if content.get(..MAGIC_LENGTH) != Some(SNAPSHOT_MAGIC.as_slice()) {
        return Err(damaged("not a graph snapshot (wrong magic)".to_owned()));
    }
    let version = u32::from_le_bytes(fixed_bytes(content, VERSION_OFFSET)?);
    if version != SNAPSHOT_FORMAT_VERSION {
        return Err(damaged(format!(
            "unknown snapshot format version {version}"
        )));
    }
    let covered_wal_segment = u64::from_le_bytes(fixed_bytes(content, COVERED_SEGMENT_OFFSET)?);
    let edge_count = u64::from_le_bytes(fixed_bytes(content, EDGE_COUNT_OFFSET)?);

    let mut graph = GraphStore::new();
    let mut position = HEADER_LENGTH;
    for edge_number in 0..edge_count {
        let record_length = u32::from_le_bytes(fixed_bytes(content, position)?);
        let record_length = usize::try_from(record_length)
            .map_err(|_too_large| damaged(format!("edge {edge_number}: length too large")))?;
        let record_start = position + RECORD_LENGTH_SIZE;
        let record_end = record_start
            .checked_add(record_length)
            .ok_or_else(|| damaged(format!("edge {edge_number}: length overflow")))?;
        let record_bytes = content
            .get(record_start..record_end)
            .ok_or_else(|| damaged(format!("edge {edge_number} runs past the end of the file")))?;
        let record = GraphRecord::decode(record_bytes)
            .map_err(|error| damaged(format!("edge {edge_number}: {error}")))?;
        if !matches!(record, GraphRecord::Link { .. }) {
            return Err(damaged(format!("edge {edge_number} is not a link record")));
        }
        record
            .apply(&mut graph)
            .map_err(|error| damaged(format!("edge {edge_number}: {error}")))?;
        position = record_end;
    }
    if position != content_length {
        return Err(damaged(format!(
            "{} bytes left after {edge_count} edges",
            content_length.saturating_sub(position)
        )));
    }
    Ok(LoadedSnapshot {
        graph,
        covered_wal_segment,
    })
}

/// Writes snapshot bytes to `path`: a temporary file next to it, fsync, rename over `path`,
/// fsync the folder. A crash at any point leaves the old snapshot or the new one.
pub fn write_snapshot_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let folder = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let temporary_path = path.with_extension("tmp");
    {
        let mut temporary_file = File::create(&temporary_path)?;
        temporary_file.write_all(bytes)?;
        temporary_file.sync_all()?;
    }
    fs::rename(&temporary_path, path)?;
    File::open(folder)?.sync_all()
}

/// Reads the snapshot at `path`. `Ok(None)`: there is no snapshot yet. A damaged snapshot is
/// an `InvalidData` error: starting without it would silently lose explicit edges.
pub fn read_snapshot_file(path: &Path) -> io::Result<Option<LoadedSnapshot>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    decode_snapshot(&bytes).map(Some).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: {error}", path.display()),
        )
    })
}

const fn damaged(reason: String) -> GraphError {
    GraphError::DamagedSnapshot(reason)
}

/// `N` bytes at `offset`, or a damaged-snapshot error if the file is too short.
fn fixed_bytes<const N: usize>(bytes: &[u8], offset: usize) -> Result<[u8; N], GraphError> {
    offset
        .checked_add(N)
        .and_then(|end| bytes.get(offset..end))
        .and_then(|slice| slice.try_into().ok())
        .ok_or_else(|| {
            damaged(format!(
                "needs {N} bytes at {offset}, file has {}",
                bytes.len()
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EmbeddedEdge, ExplicitEdgeView};
    use std::path::PathBuf;

    /// Explicit edges as sortable tuples, so two graphs can be compared.
    type EdgeTuple = (String, String, String, Option<String>, Option<Vec<u8>>);

    fn explicit_edges_of(graph: &GraphStore) -> Vec<EdgeTuple> {
        let mut edges: Vec<EdgeTuple> = graph
            .explicit_edges()
            .map(|edge: ExplicitEdgeView<'_>| {
                (
                    edge.from.to_owned(),
                    edge.to.to_owned(),
                    edge.relation.to_owned(),
                    edge.edge_key.map(str::to_owned),
                    edge.props.map(<[u8]>::to_vec),
                )
            })
            .collect();
        edges.sort();
        edges
    }

    fn sample_graph() -> GraphStore {
        let mut graph = GraphStore::new();
        assert!(
            graph
                .link(
                    "p1",
                    "p2",
                    "KNOWS",
                    None,
                    Some(Box::from(&br#"{"since":2019}"#[..]))
                )
                .is_ok()
        );
        assert!(
            graph
                .link("m1", "a7", "ACTED_IN", Some("role-1"), None)
                .is_ok()
        );
        assert!(
            graph
                .link("m1", "a7", "ACTED_IN", Some("role-2"), None)
                .is_ok()
        );
        assert!(
            graph
                .link("o17", "not-inserted-yet", "SUPPLIED_BY", None, None)
                .is_ok()
        );
        let embedded = EmbeddedEdge {
            target: "a9",
            relation: "ACTED_IN",
            edge_key: None,
            props: None,
        };
        assert!(graph.set_embedded("m1", vec![embedded]).is_ok());
        graph
    }

    /// A fresh folder per test, so tests can run in parallel.
    fn test_folder(test_name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("core-graph-{}-{test_name}", std::process::id()));
        drop(fs::remove_dir_all(&folder));
        assert!(fs::create_dir_all(&folder).is_ok());
        folder
    }

    /// Replaces the checksum after a deliberate change, so the test reaches the later checks.
    fn with_fixed_checksum(mut bytes: Vec<u8>) -> Vec<u8> {
        let content_length = bytes.len() - CHECKSUM_LENGTH;
        let checksum = crc32fast::hash(bytes.get(..content_length).unwrap_or_default());
        if let Some(checksum_slot) = bytes.get_mut(content_length..) {
            checksum_slot.copy_from_slice(&checksum.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn explicit_edges_and_segment_round_trip_and_embedded_are_left_out() {
        let graph = sample_graph();
        let loaded = decode_snapshot(&encode_snapshot(&graph, 41));
        assert!(loaded.is_ok());
        if let Ok(loaded) = loaded {
            assert_eq!(loaded.covered_wal_segment, 41);
            assert_eq!(explicit_edges_of(&loaded.graph), explicit_edges_of(&graph));
            assert_eq!(
                loaded.graph.edge_count(),
                4,
                "the embedded m1 -> a9 edge is not in the snapshot"
            );
        }
    }

    #[test]
    fn empty_graph_round_trips() {
        let bytes = encode_snapshot(&GraphStore::new(), 0);
        assert_eq!(bytes.len(), HEADER_LENGTH + CHECKSUM_LENGTH);
        assert!(decode_snapshot(&bytes).is_ok_and(|loaded| loaded.graph.edge_count() == 0));
    }

    #[test]
    fn any_flipped_bit_is_detected() {
        let bytes = encode_snapshot(&sample_graph(), 7);
        for position in 0..bytes.len() {
            let mut damaged_bytes = bytes.clone();
            if let Some(byte) = damaged_bytes.get_mut(position) {
                *byte ^= 0b0000_0100;
            }
            assert!(
                decode_snapshot(&damaged_bytes).is_err(),
                "flip at byte {position} was not detected"
            );
        }
    }

    #[test]
    fn any_truncation_is_detected() {
        let bytes = encode_snapshot(&sample_graph(), 7);
        for length in 0..bytes.len() {
            assert!(
                decode_snapshot(bytes.get(..length).unwrap_or_default()).is_err(),
                "length {length}"
            );
        }
    }

    #[test]
    fn wrong_magic_version_or_count_is_rejected_even_with_a_valid_checksum() {
        let bytes = encode_snapshot(&sample_graph(), 7);

        let mut wrong_magic = bytes.clone();
        if let Some(first_byte) = wrong_magic.first_mut() {
            *first_byte = b'X';
        }
        assert!(decode_snapshot(&with_fixed_checksum(wrong_magic)).is_err());

        let mut wrong_version = bytes.clone();
        if let Some(version_slot) = wrong_version.get_mut(VERSION_OFFSET..VERSION_OFFSET + 4) {
            version_slot.copy_from_slice(&99_u32.to_le_bytes());
        }
        assert!(decode_snapshot(&with_fixed_checksum(wrong_version)).is_err());

        for wrong_count in [3_u64, 5, u64::MAX] {
            let mut counted = bytes.clone();
            if let Some(count_slot) = counted.get_mut(EDGE_COUNT_OFFSET..HEADER_LENGTH) {
                count_slot.copy_from_slice(&wrong_count.to_le_bytes());
            }
            assert!(
                decode_snapshot(&with_fixed_checksum(counted)).is_err(),
                "count {wrong_count}"
            );
        }
    }

    #[test]
    fn missing_file_is_none() {
        let folder = test_folder("missing");
        assert!(
            read_snapshot_file(&folder.join("snapshot.bin")).is_ok_and(|loaded| loaded.is_none())
        );
        drop(fs::remove_dir_all(&folder));
    }

    #[test]
    fn file_round_trip_overwrites_and_leaves_no_temporary_file() {
        let folder = test_folder("round-trip");
        let path = folder.join("snapshot.bin");

        assert!(write_snapshot_file(&path, &encode_snapshot(&GraphStore::new(), 1)).is_ok());
        let graph = sample_graph();
        assert!(write_snapshot_file(&path, &encode_snapshot(&graph, 2)).is_ok());

        let loaded = read_snapshot_file(&path);
        assert!(matches!(&loaded, Ok(Some(snapshot)) if snapshot.covered_wal_segment == 2));
        if let Ok(Some(snapshot)) = loaded {
            assert_eq!(
                explicit_edges_of(&snapshot.graph),
                explicit_edges_of(&graph)
            );
        }
        assert!(!path.with_extension("tmp").exists());
        drop(fs::remove_dir_all(&folder));
    }

    #[test]
    fn damaged_file_is_an_invalid_data_error() {
        let folder = test_folder("damaged");
        let path = folder.join("snapshot.bin");
        let mut bytes = encode_snapshot(&sample_graph(), 3);
        if let Some(last_byte) = bytes.last_mut() {
            *last_byte ^= 1;
        }
        assert!(fs::write(&path, &bytes).is_ok());
        assert!(
            read_snapshot_file(&path)
                .is_err_and(|error| error.kind() == io::ErrorKind::InvalidData)
        );
        drop(fs::remove_dir_all(&folder));
    }
}
