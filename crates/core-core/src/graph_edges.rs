//! Explicit edges: `link` and `unlink` requests, written to the graph journal and applied to
//! the in-memory graph. Embedded edges (a document's `relationships`) are handled in
//! `graph_relationships` instead.

use std::io;

use ahash::{HashMap, HashMapExt};
use core_graph::{EdgeOrigin, GraphRecord, GraphStore};
use core_protocol::errors::{DocFailure, FailReason};
use parking_lot::RwLock;

use crate::graph_journal::GraphJournal;

/// Most entries in one batch record. A batch is also one hold of the graph's write lock.
const RECORDS_PER_BATCH: usize = 1_000;
/// A batch is closed early at this size, far below the WAL's 1 GiB limit per record.
const MAXIMUM_BATCH_BYTES: usize = 16 * 1024 * 1024;

/// An explicit edge's identity: from, to, type and key.
type EdgeIdentity = (String, String, String, Option<String>);
/// What a `link` or `unlink` request did. `failures` use the request positions.
#[derive(Debug, Default)]
pub struct GraphWriteReport {
    pub applied: u32,
    pub failures: Vec<DocFailure>,
}

/// Writes `Link` and `Unlink` records: each one is checked, written to the journal, then
/// applied, in request order. One bad entry fails only itself.
///
/// - An invalid entry (empty id or type, a self-link, a `Clear`) is never written.
/// - Unlinking an explicit edge that doesn't exist is a `NotFound` failure and isn't written.
/// - If the journal can't be written (disk full, failed fsync), that entry and every entry
///   after it fail with `Internal`; the ones before it are applied and durable.
///
/// Blocking: run it off async threads.
pub fn write_explicit_edges(
    graph: &RwLock<GraphStore>,
    journal: &GraphJournal,
    records: Vec<GraphRecord>,
) -> GraphWriteReport {
    let mut report = GraphWriteReport::default();
    let mut journal_error: Option<io::Error> = None;
    let mut numbered_records = records.into_iter().enumerate().peekable();

    while numbered_records.peek().is_some() {
        let mut graph = graph.write();
        // what earlier entries of this batch do to an edge (true = linked, false = unlinked):
        // the graph only changes once the whole batch is written
        let mut pending_changes: HashMap<EdgeIdentity, bool> = HashMap::new();
        let mut batch_positions: Vec<usize> = Vec::new();
        let mut batch_records: Vec<GraphRecord> = Vec::new();
        let mut batch_bytes: usize = 0;

        while batch_records.len() < RECORDS_PER_BATCH && batch_bytes < MAXIMUM_BATCH_BYTES {
            let Some((position, record)) = numbered_records.next() else {
                break;
            };
            if let Some(error) = &journal_error {
                let reason = FailReason::Internal(format!("graph journal write failed: {error}"));
                report
                    .failures
                    .push(DocFailure::with_id(position, edge_name(&record), reason));
                continue;
            }
            if let Err(reason) = check_record(&graph, &pending_changes, &record) {
                report
                    .failures
                    .push(DocFailure::with_id(position, edge_name(&record), reason));
                continue;
            }
            if let Some(identity) = edge_identity(&record) {
                pending_changes.insert(identity, matches!(record, GraphRecord::Link { .. }));
            }
            batch_bytes = batch_bytes.saturating_add(record.encoded_length_estimate());
            batch_positions.push(position);
            batch_records.push(record);
        }
        if batch_records.is_empty() {
            continue;
        }

        let batch = GraphRecord::Batch(batch_records);
        if let Err(error) = journal.append(&batch) {
            if let GraphRecord::Batch(unwritten_records) = &batch {
                for (position, record) in batch_positions.iter().zip(unwritten_records) {
                    let reason =
                        FailReason::Internal(format!("graph journal write failed: {error}"));
                    report
                        .failures
                        .push(DocFailure::with_id(*position, edge_name(record), reason));
                }
            }
            journal_error = Some(error);
            continue;
        }
        let GraphRecord::Batch(written_records) = batch else {
            continue;
        };
        for (position, record) in batch_positions.into_iter().zip(written_records) {
            match record.apply(&mut graph) {
                Ok(()) => report.applied += 1,
                // written but not applied: the journal skips it the same way when it loads
                Err(error) => report.failures.push(DocFailure::with_id(
                    position,
                    edge_name(&record),
                    FailReason::InvalidEdge(error.to_string()),
                )),
            }
        }
    }
    report
}

/// Everything that can be checked before writing, so a rejected entry never reaches the WAL.
fn check_record(
    graph: &GraphStore,
    pending_changes: &HashMap<EdgeIdentity, bool>,
    record: &GraphRecord,
) -> Result<(), FailReason> {
    let invalid = |message: &str| Err(FailReason::InvalidEdge(message.to_owned()));
    let (from, to, relation, edge_key) = match record {
        GraphRecord::Link {
            from,
            to,
            relation,
            edge_key,
            ..
        }
        | GraphRecord::Unlink {
            from,
            to,
            relation,
            edge_key,
        } => (from, to, relation, edge_key),
        GraphRecord::Clear => return invalid("clear is not an edge"),
        GraphRecord::Batch(_) => return invalid("a batch is not an edge"),
    };
    // … the empty / self-link checks unchanged …
    if matches!(record, GraphRecord::Unlink { .. }) {
        let exists = edge_identity(record)
            .and_then(|identity| pending_changes.get(&identity).copied())
            .unwrap_or_else(|| {
                explicit_edge_exists(graph, from, to, relation, edge_key.as_deref())
            });
        if !exists {
            return Err(FailReason::NotFound);
        }
    }
    Ok(())
}

/// True when `from` has an explicit edge of this type and key to `to`. Embedded edges don't
/// count: `unlink` never removes them.
fn explicit_edge_exists(
    graph: &GraphStore,
    from: &str,
    to: &str,
    relation: &str,
    edge_key: Option<&str>,
) -> bool {
    graph.outgoing(from, Some(relation)).iter().any(|edge| {
        edge.origin == EdgeOrigin::Explicit && edge.other_id == to && edge.edge_key == edge_key
    })
}

/// How an edge is named in a failure: `from -[TYPE]-> to`, with the key if it has one.
fn edge_name(record: &GraphRecord) -> String {
    match record {
        GraphRecord::Link {
            from,
            to,
            relation,
            edge_key,
            ..
        }
        | GraphRecord::Unlink {
            from,
            to,
            relation,
            edge_key,
        } => match edge_key {
            Some(key) => format!("{from} -[{relation} {key}]-> {to}"),
            None => format!("{from} -[{relation}]-> {to}"),
        },
        GraphRecord::Clear | GraphRecord::Batch(_) => "clear".to_owned(),
    }
}
fn edge_identity(record: &GraphRecord) -> Option<EdgeIdentity> {
    match record {
        GraphRecord::Link {
            from,
            to,
            relation,
            edge_key,
            ..
        }
        | GraphRecord::Unlink {
            from,
            to,
            relation,
            edge_key,
        } => Some((from.clone(), to.clone(), relation.clone(), edge_key.clone())),
        GraphRecord::Clear | GraphRecord::Batch(_) => None,
    }
}

