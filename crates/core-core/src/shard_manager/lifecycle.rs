//! Creating, loading, starting, stopping and clearing the database, and its logs.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use core_embed::ModelRegistry;
use core_graph::GraphStore;
use core_index::analyzer::text_analyzer::AnalyzerSet;
use core_index::document::IndexPolicy;
use core_index::document::all_fields::AllFields;
use core_index::types::ShardId;
use core_protocol::errors::CorelamoError;
use core_query::dictionary::SynonymRegistry;
use core_timing::timed;
use crossbeam_channel::bounded;
use parking_lot::{Mutex, RwLock};
use tokio::task::JoinSet;

use crate::{DatabaseOptions, ShardDb};
use crate::graph_journal::GraphJournal;
use crate::metrics::DbStats;
use crate::shard_worker::{self, ShardCmd, ShardHandle};

use super::ShardManager;

impl ShardManager {
    // --- open ---

    #[timed(database_lifecycle)]
    pub fn create(
        root: PathBuf,
        options: DatabaseOptions,
        shard_count: u16,
        synonym_registry: &SynonymRegistry,
        models: Arc<ModelRegistry>,
    ) -> Result<Self, CorelamoError> {
        if shard_count == 0 {
            return Err(CorelamoError::InvalidData(
                "num_shards must be > 0".to_owned(),
            ));
        }

        let shards_dir = root.join("shards");
        fs::create_dir_all(&shards_dir)?;

        //single policy and config
        let mut policy = IndexPolicy::default_document();
        policy.save(&root)?;
        options.save_to_file(&root)?;
        let backup_dir = root.join("backups");
        let db_stats = DbStats::new(shard_count as usize);
        let mut shards = Vec::new();
        let mut joins = Vec::new();
        let mut boot_rxs = Vec::new();
        let all_fields = AllFields::new();

        all_fields.save(&root)?;
        let synonyms = Arc::new(synonym_registry.open_database(&root)?);

        for shard_id in 0..shard_count {
            let shard_root = shards_dir.join(format!("shard-{shard_id}"));
            let db = ShardDb::create_shard(
                shard_root,
                &root,
                ShardId::from(shard_id),
                shard_count,
                options.clone(),
                policy.clone(),
                db_stats.handle(shard_id as usize),
                Arc::clone(&models),
            )?;
            let (handle, join, boot_rx) =
                shard_worker::spawn(db, Self::DEFAULT_QUEUE_DEPTH, options.bootable)?;
            shards.push(handle);
            joins.push(join);
            boot_rxs.push((shard_id, boot_rx));
        }
        for (i, boot_rx) in boot_rxs {
            boot_rx.recv().map_err(|_rxs| {
                CorelamoError::Internal(format!("shard {i} thread died during start"))
            })??;
        }

        let analyzer_set = AnalyzerSet::from_policy(&policy.analyzers);
        let label_caches = shards.iter().map(|_| Arc::default()).collect();
        let graph_journal = Arc::new(GraphJournal::open(&root, options.sync_mode)?);
        Ok(Self {
            shards,
            root,
            policy: RwLock::new(Arc::new(policy)),
            options: RwLock::new(options),
            joins: Mutex::new(joins),
            shutdown_done: AtomicBool::new(false),
            analyzer_set: RwLock::new(analyzer_set),
            all_fields: RwLock::new(all_fields),
            db_stats,
            backup_dir,
            synonyms,
            models,
            label_caches,
            graph: Arc::new(RwLock::new(GraphStore::new())),
            graph_journal,
        })
    }

    #[timed(database_lifecycle)]
    pub fn load(
        root: PathBuf,
        manual_load: bool,
        synonym_registry: &SynonymRegistry,
        models: Arc<ModelRegistry>,
    ) -> Result<Self, CorelamoError> {
        let shards_dir = root.join("shards");

        if !shards_dir.exists() {
            return Err(CorelamoError::NotFound(format!(
                "shards directory not found at {}",
                shards_dir.display()
            )));
        }

        let mut shard_paths = Vec::new();
        for entry in fs::read_dir(&shards_dir)? {
            let entry = entry?;
            if entry.path().is_dir() {
                shard_paths.push(entry.path());
            }
        }

        shard_paths.sort_by_key(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .and_then(|s| s.strip_prefix("shard-"))
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(u16::MAX)
        });

        // Routing returns a position in `shards`, while document ids carry the shard id, so
        // the shard at position i must be shard-i. Checked before any shard is started.
        let shard_count_u16 = u16::try_from(shard_paths.len()).map_err(|_exceed| {
            CorelamoError::InvalidData(format!(
                "{} shard directories exceed the supported maximum of {}",
                shard_paths.len(),
                u16::MAX
            ))
        })?;
        for (position, path) in shard_paths.iter().enumerate() {
            let parsed = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|s| s.strip_prefix("shard-"))
                .and_then(|s| s.parse::<u16>().ok());
            if parsed.map(usize::from) != Some(position) {
                return Err(CorelamoError::InvalidData(format!(
                    "shard directory {} is at position {position}; shard directories must be shard-0 to shard-{}",
                    path.display(),
                    shard_paths.len() - 1
                )));
            }
        }

        let policy_path = root.join(IndexPolicy::POLICY_FILE_NAME);

        if !policy_path.exists() {
            return Err(CorelamoError::NotFound(format!(
                "policy not found at {}",
                policy_path.display()
            )));
        }

        let policy = IndexPolicy::load(&root)?;

        let options = match DatabaseOptions::load_from_file(&root) {
            Ok(o) => o,
            Err(e) => {
                return Err(CorelamoError::from(e));
            }
        };

        let backup_dir = root.join("backups");
        let shard_count = shard_paths.len();
        let db_stats = DbStats::new(shard_count);
        let mut shards = Vec::new();
        let mut joins = Vec::new();
        let mut boot_rxs = Vec::new();
        let all_fields = AllFields::load(&root)?;
        let synonyms = Arc::new(synonym_registry.open_database(&root)?);
        let shards_started_by_workers = options.bootable && manual_load;
        //TODO: sitaa jobnutaa hujna nenotiek paraleeli, tapec start_database it leens
        for (i, shard_path) in shard_paths.iter().enumerate() {
            let db = ShardDb::load(
                shard_path,
                &root,
                shard_count_u16,
                &policy,
                &options,
                db_stats.handle(i),
                Arc::clone(&models),
            )?;
            let (handle, join, boot_rx) = shard_worker::spawn(
                db,
                Self::DEFAULT_QUEUE_DEPTH,
                options.bootable && manual_load,
            )?;
            shards.push(handle);
            joins.push(join);
            boot_rxs.push((i, boot_rx));
        }
        for (i, boot_rx) in boot_rxs {
            boot_rx.recv().map_err(|_died| {
                CorelamoError::Internal(format!("shard {i} thread died during start"))
            })??;
        }
        let analyzer_set = AnalyzerSet::from_policy(&policy.analyzers);
        let label_caches = shards.iter().map(|_| Arc::default()).collect();
        let graph_journal = Arc::new(GraphJournal::open(&root, options.sync_mode)?);
          let manager = Self {
            shards,
            joins: Mutex::new(joins),
            shutdown_done: AtomicBool::new(false),
            root,
            policy: RwLock::new(Arc::new(policy)),
            options: RwLock::new(options),
            analyzer_set: RwLock::new(analyzer_set),
            all_fields: RwLock::new(all_fields),
            db_stats,
            backup_dir,
            synonyms,
            models,

            label_caches,
            graph: Arc::new(RwLock::new(GraphStore::new())),
            graph_journal,
        };
        if shards_started_by_workers {
            manager.rebuild_graph_now()?;
        }
        Ok(manager)
    
    }

    // --- run ---

    #[timed(database_lifecycle)]
    pub async fn start(&self) -> Result<(), CorelamoError> {
        let policy = IndexPolicy::load(&self.root)?;
        let options = DatabaseOptions::load_from_file(&self.root)?;

        self.clear_label_caches();
        *self.policy.write() = Arc::new(policy.clone());
        *self.options.write() = options.clone();

        let mut set = JoinSet::new();
        for h in &self.shards {
            let handle = h.clone();
            let (policy, options) = (policy.clone(), options.clone());
            set.spawn(async move { handle.start(policy, options).await });
        }
        let mut first_err = None;
        while let Some(res) = set.join_next().await {
            match res {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    first_err.get_or_insert(e);
                }
                Err(je) => {
                    first_err.get_or_insert_with(|| {
                        CorelamoError::Internal(format!("shard task panicked: {je}"))
                    });
                }
            }
        }
        if let Some(error) = first_err {
            return Err(error);
        }
        self.rebuild_graph().await
    }

    #[timed(database_lifecycle)]
    pub async fn stop(&self) -> Result<(), CorelamoError> {
        let mut set = JoinSet::new();
        for h in &self.shards {
            let handle = h.clone();
            set.spawn(async move { handle.stop().await });
        }
        // fewer WAL records to replay on the next start; the WAL is complete either way
        let snapshot_result = self.snapshot_graph().await;
        let mut first_err = None;
        while let Some(res) = set.join_next().await {
            match res {
                Ok(Err(e)) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
                Err(je) => {
                    if first_err.is_none() {
                        first_err = Some(CorelamoError::Internal(format!(
                            "shard task panicked: {je}"
                        )));
                    }
                }
                Ok(Ok(())) => {}
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => snapshot_result.map(|_written| ()),
        }
    }

    #[timed(database_lifecycle)]
    pub async fn restart(&self) -> Result<(), CorelamoError> {
        self.stop().await?;
        self.start().await
    }

    #[timed(database_lifecycle)]
    //karoc shard_manager vajadzeja ownership lai visi shutdowojas, tagad ir smuki ar extra
    //shutdown.done
    pub fn shutdown(&self) -> Result<(), CorelamoError> {
        if self
            .shutdown_done
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return Ok(());
        }

        for h in &self.shards {
            h.progress().cancel();
        }

        let pending: Vec<_> = self
            .shards
            .iter()
            .map(|h| {
                let (rtx, rrx) = bounded(1);
                drop(h.send_raw(ShardCmd::Shutdown { resp: rtx }));
                rrx
            })
            .collect();

        let mut first_err = None;
        for rx in pending {
            match rx.recv() {
                Ok(Err(e)) if first_err.is_none() => {
                    first_err = Some(e);
                }
                _ => {}
            }
        }

        let joins = std::mem::take(&mut *self.joins.lock());
        for j in joins {
            drop(j.join());
        }

        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    pub fn all_running(&self) -> bool {
        self.shards.iter().all(ShardHandle::is_running)
    }

    pub fn any_running(&self) -> bool {
        self.shards.iter().any(ShardHandle::is_running)
    }

    // --- clear ---

    #[timed(database_lifecycle)]
    pub async fn clear_all(&self) -> Result<(), CorelamoError> {
        let mut set = JoinSet::new();
        let all_fields = AllFields::new();
        all_fields.save(&self.root)?;
        *self.all_fields.write() = all_fields;

        self.clear_label_caches();
        {
            let mut graph = self.graph.write();
            self.graph_journal.clear()?;
            *graph = GraphStore::new();
        }
        for h in &self.shards {
            let handle = h.clone();
            set.spawn(async move { handle.clear().await });
        }

        let mut first_err = None;
        while let Some(res) = set.join_next().await {
            match res {
                Ok(Err(e)) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
                Err(je) => {
                    if first_err.is_none() {
                        first_err = Some(CorelamoError::Internal(format!(
                            "shard task panicked: {je}"
                        )));
                    }
                }
                Ok(Ok(())) => {}
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    // --- logs ---

    pub fn get_logs(
        &self,
        date: Option<&String>,
        max_lines: usize,
    ) -> Result<String, CorelamoError> {
        const TIMESTAMP_LEN: usize = 29;
        let mut lines: Vec<String> = Vec::new();
        for h in &self.shards {
            lines.extend(h.get_logs_direct(date.map(String::as_str), max_lines)?);
        }

        // every line starts with a fixed-width timestamp (`2026-11-11 16:58:03.123+02:00`), so
        // comparing that prefix orders lines by time without allocating; the sort is stable,
        // so lines with the same millisecond keep their order

        lines.sort_by(|a, b| {
            let a_ts = a.get(..TIMESTAMP_LEN).unwrap_or(a);
            let b_ts = b.get(..TIMESTAMP_LEN).unwrap_or(b);
            a_ts.cmp(b_ts)
        });

        let skip = lines.len().saturating_sub(max_lines);
        let mut out = lines[skip..].join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        Ok(out)
    }

    pub fn clear_logs(&self) -> Result<(), CorelamoError> {
        for h in &self.shards {
            h.clear_logs_direct()?;
        }
        core_logs::logger::remove_logs(&self.root.join("logs"))?;
        Ok(())
    }
}
