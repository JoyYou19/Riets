//! `ShardManager`: one database, spread over its shards. This file holds the struct, its
//! accessors and the routing of ids to shards; each child module adds one area of methods.

mod aggregate;
mod analyze;
mod backup_shards;
mod documents;
mod graph;
mod graph_reads;
mod lifecycle;
mod search;
mod settings;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread::JoinHandle;

use ahash::{HashMap, HashMapExt};
use core_embed::{Embedder, ModelRegistry};
use core_graph::GraphStore;
use core_index::analyzer::text_analyzer::AnalyzerSet;
use core_index::document::IndexPolicy;
use core_index::document::all_fields::AllFields;
use core_protocol::errors::CorelamoError;
use core_query::dictionary::SynonymManager;
use parking_lot::{Mutex, RwLock};

use crate::graph_journal::GraphJournal;
use crate::metrics::DbStats;
use crate::shard_db::DatabaseStats;
use crate::shard_manager_helpers::{WriteReport, mark_all_failed, set_request_positions};
use crate::shard_worker::ShardHandle;
use crate::{DatabaseOptions, shard_for};

pub struct ShardManager {
    shards: Vec<ShardHandle>,
    root: PathBuf,
    policy: RwLock<Arc<IndexPolicy>>,
    options: RwLock<DatabaseOptions>,
    analyzer_set: RwLock<AnalyzerSet>,
    db_stats: Arc<DbStats>,
    backup_dir: PathBuf,
    all_fields: RwLock<AllFields>,
    // the database's synonym dictionary, dictionary.toml in its directory
    synonyms: Arc<SynonymManager>,
    models: Arc<ModelRegistry>,
    // taken and joined in shutdown(); a Mutex because shutdown() only gets &self
    joins: Mutex<Vec<JoinHandle<()>>>, //JoinHandle atgriez kad thread uztaisits
    // main, delete and rename all reach shutdown(), so it has to be safe twice
    shutdown_done: AtomicBool,

    /// Relationships between documents, built from their `relationships` arrays.
    graph: Arc<RwLock<GraphStore>>,
    graph_journal: Arc<GraphJournal>,
}

impl ShardManager {
    // --- accessors ---

    const DEFAULT_QUEUE_DEPTH: usize = 256;

    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    pub const fn shard_count(&self) -> usize {
        self.shards.len()
    }

    pub fn policy(&self) -> Arc<IndexPolicy> {
        Arc::clone(&self.policy.read())
    }

    pub fn options(&self) -> DatabaseOptions {
        self.options.read().clone()
    }

    pub fn all_fields(&self) -> AllFields {
        self.all_fields.read().clone()
    }

    /// The configured embedding model, loaded on first use and shared by all databases.
    pub fn embedder(&self) -> Result<Arc<Embedder>, CorelamoError> {
        self.models
            .default_embedder()
            .map_err(|e| CorelamoError::Internal(format!("embedding model: {e}")))
    }

    pub fn stats(&self) -> DatabaseStats {
        let mut stats = self.db_stats.snapshot();
        stats.restoring = self.shards.iter().any(ShardHandle::is_restoring);
        stats
    }

    // --- routing ids to shards ---

    fn shard_index_for(&self, external_id: &str) -> usize {
        let shard_count = u16::try_from(self.shards.len())
            .expect("a database is created with a u16 shard count (ShardManager::create)");
        usize::from(shard_for(external_id, shard_count))
    }

    fn group_by_shard<'a>(&self, ids: &'a [String]) -> HashMap<usize, Vec<&'a String>> {
        let mut by_shard: HashMap<usize, Vec<&'a String>> = HashMap::new();
        for id in ids {
            by_shard
                .entry(self.shard_index_for(id))
                .or_default()
                .push(id);
        }
        by_shard
    }

    async fn fan_out_all_shards<Item, Report, CallShard, ShardFuture>(
        &self,
        items: Vec<Item>,
        id_of: fn(&Item) -> &str,
        call_shard: CallShard,
    ) -> Result<Report, CorelamoError>
    where
        Item: Send + 'static,
        Report: WriteReport,
        CallShard: Fn(ShardHandle, Vec<Item>) -> ShardFuture,
        ShardFuture: Future<Output = Result<Report, CorelamoError>> + Send + 'static,
    {
        let mut items_per_shard: HashMap<usize, Vec<Item>> = HashMap::new();
        let mut ids_per_shard: HashMap<usize, Vec<(usize, String)>> = HashMap::new();
        for (position, item) in items.into_iter().enumerate() {
            let id = id_of(&item);
            let shard = self.shard_index_for(id);
            ids_per_shard
                .entry(shard)
                .or_default()
                .push((position, id.to_owned()));
            items_per_shard.entry(shard).or_default().push(item);
        }
        let mut running = Vec::with_capacity(items_per_shard.len());
        for (shard, shard_items) in items_per_shard {
            let handle = self.shards[shard].clone();
            running.push((shard, tokio::spawn(call_shard(handle, shard_items))));
        }
        let mut merged = Report::empty();
        let mut any_shard_succeeded = false;
        let mut last_error = None;
        for (shard, task) in running {
            let ids = ids_per_shard.remove(&shard).unwrap_or_default();
            let result = match task.await {
                Ok(result) => result,
                Err(panic) => Err(CorelamoError::Internal(format!(
                    "Shard task panicked {panic}"
                ))),
            };

            match result {
                Ok(mut shard_report) => {
                    any_shard_succeeded = true;
                    set_request_positions(shard_report.failures_mut(), &ids);
                    merged.merge(shard_report);
                }
                Err(error) => {
                    mark_all_failed(merged.failures_mut(), ids, &error);
                    last_error = Some(error);
                }
            }
        }
        if !any_shard_succeeded && let Some(error) = last_error {
            return Err(error);
        }
        Ok(merged)
    }
    /// Runs `call_shard` on every shard at the same time and waits for all of them. Returns the
    /// outputs in shard order, or the error of the first shard that failed.
    async fn on_every_shard<Output, CallShard, ShardFuture>(
        &self,
        call_shard: CallShard,
    ) -> Result<Vec<Output>, CorelamoError>
    where
        Output: Send + 'static,
        CallShard: Fn(usize, ShardHandle) -> ShardFuture,
        ShardFuture: Future<Output = Result<Output, CorelamoError>> + Send + 'static,
    {
        let mut running = Vec::with_capacity(self.shards.len());
        for (shard_index, shard) in self.shards.iter().enumerate() {
            running.push(tokio::spawn(call_shard(shard_index, shard.clone())));
        }
        let mut outputs = Vec::with_capacity(running.len());
        let mut first_error = None;
        for task in running {
            let result = match task.await {
                Ok(result) => result,
                Err(panic) => Err(CorelamoError::Internal(format!(
                    "shard task panicked: {panic}"
                ))),
            };
            match result {
                Ok(output) => outputs.push(output),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(outputs),
        }
    }
}
