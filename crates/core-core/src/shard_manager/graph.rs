//! The relationship graph: explicit edges (`link`, `unlink`), its journal snapshots, and
//! keeping embedded edges in step with document writes.

use std::collections::HashSet;
use std::sync::Arc;

use core_graph::{GraphError, GraphRecord, GraphStore};
use core_protocol::command_reponse_definitions::{LinkEdge, UnlinkEdge};
use core_protocol::errors::{CorelamoError, DocFailure, FailReason};
use core_timing::timed;

use crate::graph_relationships;
use crate::graph_edges::{GraphWriteReport, write_explicit_edges};
use crate::shard_manager_helpers::WriteReport;

use super::ShardManager;

impl ShardManager {
    // --- explicit edges ---

    //graph methods
    /// Creates explicit edges, or replaces their properties. Missing documents become
    /// placeholders. Each entry succeeds or fails on its own.
    #[timed(shard_manager_doc_modifying)]
    pub async fn link(&self, edges: Vec<LinkEdge>) -> Result<GraphWriteReport, CorelamoError> {
        let records = edges
            .into_iter()
            .map(|edge| GraphRecord::Link {
                from: edge.from,
                to: edge.to,
                relation: edge.relation,
                edge_key: edge.key,
                props: edge.props.map(|props| props.to_string().into_bytes().into_boxed_slice()),
            })
            .collect();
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

    async fn write_graph_records(&self, records: Vec<GraphRecord>) -> Result<GraphWriteReport, CorelamoError> {
       let graph = Arc::clone(&self.graph);
       let journal = Arc::clone(&self.graph_journal);
       let report = tokio::task::spawn_blocking(move || write_explicit_edges(&graph, &journal, records))
           .await
           .map_err(|error| CorelamoError::Internal(format!("graph write panicked: {error}")))?;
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
        drop(tokio::task::spawn_blocking(move || journal.take_snapshot(&graph)));
    }

    /// Rebuilds the graph: explicit edges from the journal (snapshot + WAL), then the embedded
    /// edges from every shard's stored documents.
    pub(super) async fn rebuild_graph(&self) -> Result<(), CorelamoError> {
        let shared_states: Vec<_> = self
            .shards
            .iter()
            .map(|shard| Arc::clone(shard.shared()))
            .collect();
        let graph = Arc::clone(&self.graph);
        let journal = Arc::clone(&self.graph_journal);
        tokio::task::spawn_blocking(move || -> Result<(), CorelamoError> {
            let mut graph = graph.write();
            *graph = journal.load()?;
            let _skipped_documents: usize = shared_states
                .iter()
                .map(|shared| graph_relationships::load_shard(&mut graph, shared))
                .sum();
            Ok(())
        })
        .await
        .map_err(|error| CorelamoError::Internal(format!("graph rebuild panicked: {error}")))?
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
