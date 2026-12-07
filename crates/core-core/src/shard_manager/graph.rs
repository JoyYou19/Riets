//! The relationship graph: explicit edges (`link`, `unlink`), its journal snapshots, and
//! keeping embedded edges in step with document writes.

use std::collections::HashSet;
use std::sync::Arc;

use core_graph::{GraphError, GraphRecord, GraphStore};
use core_protocol::command_response_definitions::{LinkEdge, UnlinkEdge};
use core_protocol::errors::{CorelamoError, DocFailure, FailReason};
use core_timing::timed;
use parking_lot::RwLock;

use crate::graph_edges::{GraphWriteReport, write_explicit_edges};
use crate::graph_journal::GraphJournal;
use crate::graph_relationships;
use crate::shard_manager_helpers::WriteReport;
use crate::shared_state::SharedShardState;

use super::ShardManager;
/// Explicit edges from the journal (snapshot + WAL), then the embedded edges of every shard's
/// stored documents. Blocking.
fn rebuild_graph_from(
    graph: &RwLock<GraphStore>,
    journal: &GraphJournal,
    shared_states: &[Arc<SharedShardState>],
) -> Result<(), CorelamoError> {
    let mut graph = graph.write();
    *graph = journal.load()?;

    let _skipped_documents: usize = shared_states
        .iter()
        .map(|shared| graph_relationships::load_shard(&mut graph, shared))
        .sum();
    drop(graph);
    Ok(())
}
impl ShardManager {
    //graph methods
    /// Creates explicit edges, or replaces their properties. Missing documents become
    /// placeholders. Each entry succeeds or fails on its own.
    #[timed(shard_manager_doc_modifying)]
    pub async fn link(&self, edges: Vec<LinkEdge>) -> Result<GraphWriteReport, CorelamoError> {
        let records = edges
            .into_iter()
            .map(|edge| {
                let props = edge
                    .props
                    .map(|props| simd_json::to_vec(&props))
                    .transpose()
                    .map_err(|error| {
                        CorelamoError::InvalidData(format!("graph/link: props: {error}"))
                    })?
                    .map(Vec::into_boxed_slice);
                Ok(GraphRecord::Link {
                    from: edge.from,
                    to: edge.to,
                    relation: edge.relation,
                    edge_key: edge.key,
                    props,
                })
            })
            .collect::<Result<Vec<_>, CorelamoError>>()?;
        self.write_graph_records(records).await
    }

    /// Removes explicit edges. An edge that isn't there is a `not_found` failure. Embedded
    /// edges are never removed here: change the document's `relationships` instead.
    #[timed(shard_manager_doc_modifying)]
    pub async fn unlink(&self, edges: Vec<UnlinkEdge>) -> Result<GraphWriteReport, CorelamoError> {
        let records = edges
            .into_iter()
            .map(|edge| GraphRecord::Unlink {
                from: edge.from,
                to: edge.to,
                relation: edge.relation,
                edge_key: edge.key,
            })
            .collect();
        self.write_graph_records(records).await
    }

    async fn write_graph_records(
        &self,
        records: Vec<GraphRecord>,
    ) -> Result<GraphWriteReport, CorelamoError> {
        let graph = Arc::clone(&self.graph);
        let journal = Arc::clone(&self.graph_journal);
        let report =
            tokio::task::spawn_blocking(move || write_explicit_edges(&graph, &journal, records))
                .await
                .map_err(|error| {
                    CorelamoError::Internal(format!("graph write panicked: {error}"))
                })?;
        if self.graph_journal.wants_snapshot() {
            self.start_graph_snapshot();
        }
        Ok(report)
    }

    // --- journal ---

    /// Writes a graph snapshot if anything changed since the last one.
    pub(super) async fn snapshot_graph(&self) -> Result<bool, CorelamoError> {
        let graph = Arc::clone(&self.graph);
        let journal = Arc::clone(&self.graph_journal);
        tokio::task::spawn_blocking(move || journal.take_snapshot(&graph))
            .await
            .map_err(|error| CorelamoError::Internal(format!("graph snapshot panicked: {error}")))?
            .map_err(CorelamoError::from)
    }

    /// Starts a snapshot in the background. A failure only means more WAL to replay on the
    /// next start, so it isn't reported to the request that triggered it.
    fn start_graph_snapshot(&self) {
        let graph = Arc::clone(&self.graph);
        let journal = Arc::clone(&self.graph_journal);
        drop(tokio::task::spawn_blocking(move || {
            journal.take_snapshot(&graph)
        }));
    }

    /// Rebuilds the graph and runs it off the async threads. Called by `start`.
    pub(super) async fn rebuild_graph(&self) -> Result<(), CorelamoError> {
        let shared_states = self.shared_states();
        let graph = Arc::clone(&self.graph);
        let journal = Arc::clone(&self.graph_journal);
        tokio::task::spawn_blocking(move || rebuild_graph_from(&graph, &journal, &shared_states))
            .await
            .map_err(|error| CorelamoError::Internal(format!("graph rebuild panicked: {error}")))?
    }

    /// Rebuilds the graph on this thread. For `load`, when the shard workers started the shards
    /// themselves and `start` is never called.
    pub(super) fn rebuild_graph_now(&self) -> Result<(), CorelamoError> {
        rebuild_graph_from(&self.graph, &self.graph_journal, &self.shared_states())
    }

    fn shared_states(&self) -> Vec<Arc<SharedShardState>> {
        self.shards
            .iter()
            .map(|shard| Arc::clone(shard.shared()))
            .collect()
    }

    // --- embedded edges ---

    /// Updates the graph for every document the shards accepted. A graph error is reported as
    /// that document's failure, so the response says its relationships were not applied.
    pub(super) fn update_graph_after_write<Report: WriteReport>(
        &self,
        report: &mut Report,
        ids: &[String],
        mut update: impl FnMut(&mut GraphStore, usize, &str) -> Result<(), GraphError>,
    ) {
        let accepted = Self::accepted_positions(report, ids);
        let mut graph_failures = Vec::new();
        {
            let mut graph = self.graph.write();
            for position in accepted {
                let Some(id) = ids.get(position) else {
                    continue;
                };
                if let Err(error) = update(&mut graph, position, id) {
                    graph_failures.push(DocFailure::with_id(
                        position,
                        id.clone(),
                        FailReason::Internal(format!(
                            "stored, but its relationships were not applied: {error}"
                        )),
                    ));
                }
            }
        }
        report.failures_mut().extend(graph_failures);
    }

    fn accepted_positions<Report: WriteReport>(report: &mut Report, ids: &[String]) -> Vec<usize> {
        let mut failed_positions = HashSet::new();
        let mut failed_ids = HashSet::new();
        for failure in report.failures_mut().iter() {
            failed_positions.extend(failure.index);
            failed_ids.extend(failure.id.clone());
        }
        ids.iter()
            .enumerate()
            .filter(|(position, id)| {
                !failed_positions.contains(position) && !failed_ids.contains(*id)
            })
            .map(|(position, _)| position)
            .collect()
    }
}
