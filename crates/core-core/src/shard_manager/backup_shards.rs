//! Full and incremental backups, their scheduler, deleting them, and restoring one.

use std::fs;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ahash::{HashMap, HashMapExt};
use core_backup::backup::{BackupManifest, BackupType, compress_file, is_valid_backup_id};
use core_backup::progress::BackupProgress;
use core_graph::GraphStore;
use core_index::document::IndexPolicy;
use core_index::document::all_fields::AllFields;
use core_protocol::errors::CorelamoError;
use core_query::dictionary::DATABASE_FILE_NAME;
use core_timing::timed;
use tokio::task::JoinSet;

use crate::DatabaseOptions;

use super::ShardManager;

impl ShardManager {
    // --- backup ---

    #[timed(backup)]
    pub fn try_start_backup(&self) -> Result<(), CorelamoError> {
        if !self.db_stats.begin_backup(self.shards.len()) {
            return Err(CorelamoError::Busy("backup already in progress".into()));
        }
        Ok(())
    }

    pub fn finish_backup(&self, ok: bool) {
        self.db_stats.finish_backup(ok);
    }

    #[timed(backup)]
    pub async fn backup_full(&self, user: String) -> Result<Vec<BackupManifest>, CorelamoError> {
        let backup_id = format!("full_{}", chrono::Utc::now().format("%Y-%m-%d_%H-%M-%S"));
        let backup_root = self.backup_dir.join(&backup_id);
        fs::create_dir_all(&backup_root).map_err(|e| CorelamoError::Internal(e.to_string()))?;
        for (src, dst) in &[
            (DatabaseOptions::CONFIG_FILE_NAME, "config.toml.gz"),
            (IndexPolicy::POLICY_FILE_NAME, "policy.toml.gz"),
            (IndexPolicy::REGISTRY_FILE_NAME, "xpath_registry.toml.gz"),
            (AllFields::FILE_NAME, "all_fields.toml.gz"),
            (DATABASE_FILE_NAME, "dictionary.toml.gz"),
        ] {
            let src_path = self.root.join(src);
            if src_path.exists() {
                compress_file(&src_path, &backup_root.join(dst), &BackupProgress::new())
                    .map_err(|e| CorelamoError::Internal(e.to_string()))?;
            }
        }
        if let Err(graph_backup_error) = self.write_graph_backup(&backup_root).await {
            drop(fs::remove_dir_all(&backup_root));
            return Err(graph_backup_error);
        }
        let mut set = JoinSet::new();
        for (i, shard) in self.shards.iter().enumerate() {
            let handle = shard.clone();
            let shard_backup_path = backup_root.join(format!("shard-{i}"));
            let bid = backup_id.clone();

            //ko tik cilveks nedariitu lai uzvareetu rusta kompilatoru
            let user = user.clone();

            set.spawn(async move {
                handle
                    .backup_full(shard_backup_path, bid, user.clone())
                    .await
            });
        }
        let mut manifests = Vec::with_capacity(self.shards.len());
        let mut first_err = None;
        while let Some(res) = set.join_next().await {
            match res {
                Ok(Ok(manifest)) => {
                    self.db_stats.finish_shard_backup(true);
                    manifests.push(manifest);
                }
                Ok(Err(e)) => {
                    self.db_stats.finish_shard_backup(false);
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
                Err(je) => {
                    self.db_stats.finish_shard_backup(false);
                    if first_err.is_none() {
                        first_err = Some(CorelamoError::Internal(format!(
                            "shard backup panicked: {je}"
                        )));
                    }
                }
            }
        }
        if let Some(e) = first_err {
            drop(fs::remove_dir_all(&backup_root));
            return Err(e);
        }
        Ok(manifests)
    }

    #[timed(backup)]
    pub async fn backup_incremental(
        &self,
        user: String,
    ) -> Result<Vec<Option<BackupManifest>>, CorelamoError> {
        let backup_id = format!("incr_{}", chrono::Utc::now().format("%Y-%m-%d_%H-%M-%S"));
        let backup_root = self.backup_dir.join(&backup_id);

        fs::create_dir_all(&backup_root).map_err(|e| CorelamoError::Internal(e.to_string()))?;
        if let Err(graph_backup_error) = self.write_graph_backup(&backup_root).await {
            drop(fs::remove_dir_all(&backup_root));
            return Err(graph_backup_error);
        }
        let mut set = JoinSet::new();
        for (i, shard) in self.shards.iter().enumerate() {
            let handle = shard.clone();
            let shard_backup_path = backup_root.join(format!("shard-{i}"));
            let bid = backup_id.clone();
            let user = user.clone();
            set.spawn(async move {
                handle
                    .backup_incremental(user, shard_backup_path, bid)
                    .await
            });
        }

        let mut manifests = Vec::with_capacity(self.shards.len());
        let mut first_err = None;

        while let Some(res) = set.join_next().await {
            match res {
                Ok(Ok(manifest)) => manifests.push(manifest),
                Ok(Err(e)) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
                Err(je) => {
                    if first_err.is_none() {
                        first_err = Some(CorelamoError::Internal(format!(
                            "shard incremental backup panicked: {je}"
                        )));
                    }
                }
            }
        }

        if let Some(e) = first_err {
            drop(fs::remove_dir_all(&backup_root));
            return Err(e);
        }

        // Nothing to back up (no shard produced a manifest): remove the empty directory.
        if manifests.iter().all(Option::is_none) {
            drop(fs::remove_dir_all(&backup_root));
        }
        Ok(manifests)
    }

    async fn write_graph_backup(&self, backup_root: &std::path::Path) -> Result<(), CorelamoError> {
        let graph = Arc::clone(&self.graph);
        let journal = Arc::clone(&self.graph_journal);
        let backup_root = backup_root.to_path_buf();
        tokio::task::spawn_blocking(move || journal.write_graph_backup(&graph, &backup_root))
            .await
            .map_err(|error| CorelamoError::Internal(format!("graph backup panicked: {error}")))?
            .map(|_explicit_edge_count| ())
            .map_err(|error| CorelamoError::Internal(format!("graph backup: {error}")))
    }

    // --- list and delete ---

    #[timed(backup)]
    pub fn list_backups(&self) -> Result<Vec<BackupManifest>, CorelamoError> {
        let mut merged: HashMap<String, BackupManifest> = HashMap::new();

        for shard in &self.shards {
            for manifest in shard.list_backups()? {
                merged
                    .entry(manifest.backup_id.clone())
                    .and_modify(|m| {
                        m.document_count += manifest.document_count;
                        if manifest.backup_type == BackupType::Incremental {
                            m.record_count += manifest.record_count;
                        }
                    })
                    .or_insert(manifest);
            }
        }

        Ok(merged.into_values().collect())
    }

    //to check before restore if there are any backups
    pub fn has_backup(&self, backup_id: &str) -> bool {
        is_valid_backup_id(backup_id) && self.backup_dir.join(backup_id).is_dir()
    }

    #[timed(backup)]
    pub async fn delete_backup(
        &self,
        backup_id: String,
        user: String,
    ) -> Result<(), CorelamoError> {
        if !is_valid_backup_id(&backup_id) {
            return Err(CorelamoError::InvalidData(format!(
                "invalid backup id '{backup_id}'"
            )));
        }
        // each shard deletes its part and keeps its own chain state right
        for shard in &self.shards {
            shard.delete_backup(backup_id.clone(), user.clone()).await?;
        }
        // the deleted backups' directories are empty now; a directory still holding a part stays
        self.remove_backup_folders_without_shard_parts();
        Ok(())
    }

    #[timed(backup)]
    pub fn delete_backups_old(&self, lifetime: Duration) -> Result<(), CorelamoError> {
        let cutoff = SystemTime::now() - lifetime;
        let entries =
            fs::read_dir(&self.backup_dir).map_err(|e| CorelamoError::Internal(e.to_string()))?;
        for entry in entries.flatten() {
            let meta = entry
                .metadata()
                .map_err(|e| CorelamoError::Internal(e.to_string()))?;
            if meta.is_dir() {
                let modified = meta
                    .modified()
                    .map_err(|e| CorelamoError::Internal(e.to_string()))?;
                if modified < cutoff {
                    fs::remove_dir_all(entry.path())
                        .map_err(|e| CorelamoError::Internal(e.to_string()))?;
                }
            }
        }
        Ok(())
    }

    /// Removes backup folders with no `shard-*` part left. Skipped while a backup runs,
    /// since a new backup's folder has no shard part yet.
    fn remove_backup_folders_without_shard_parts(&self) {
        if self.db_stats.backup_progress().is_running() {
            return;
        }
        let Ok(backup_folders) = fs::read_dir(&self.backup_dir) else {
            return;
        };
        for backup_folder in backup_folders.flatten() {
            let is_backup_folder = backup_folder
                .file_type()
                .is_ok_and(|file_type| file_type.is_dir())
                && backup_folder
                    .file_name()
                    .to_str()
                    .is_some_and(is_valid_backup_id);
            if !is_backup_folder {
                continue;
            }
            let backup_folder_path = backup_folder.path();
            let holds_shard_part = match fs::read_dir(&backup_folder_path) {
                Ok(entries) => entries.flatten().any(|entry| {
                    entry.file_type().is_ok_and(|file_type| file_type.is_dir())
                        && entry
                            .file_name()
                            .to_str()
                            .is_some_and(|name| name.starts_with("shard-"))
                }),
                Err(_unreadable) => true,
            };
            if !holds_shard_part {
                drop(fs::remove_dir_all(&backup_folder_path));
            }
        }
    }

    // --- restore ---

    #[timed(restore)]
    pub fn try_start_restore(&self) -> Result<(), CorelamoError> {
        if self.db_stats.backup_progress().is_running() {
            return Err(CorelamoError::Busy("backup in progress".into()));
        }
        if !self.db_stats.try_begin_restore() {
            return Err(CorelamoError::Busy("restore already in progress".into()));
        }
        Ok(())
    }

    #[timed(restore)]
    pub async fn restore_backup(&self, backup_id: &str, user: String) -> Result<(), CorelamoError> {
        if !is_valid_backup_id(backup_id) {
            return Err(CorelamoError::InvalidData(format!(
                "invalid backup id '{backup_id}'"
            )));
        }
        // incremental backups hold only document bytes: their documents need a reindex
        let needs_reindex = self
            .list_backups()?
            .iter()
            .any(|m| m.backup_id == backup_id && m.backup_type == BackupType::Incremental);

        // 1. every shard unpacks into its staging folder; live data untouched
        let mut failures = Vec::new();
        for shard in &self.shards {
            if let Err(e) = shard.prepare_restore(backup_id, user.clone()).await {
                failures.push(format!("shard {}: {}", shard.id(), e));
            }
        }
        if let Err(graph_error) = self.prepare_graph_restore(backup_id).await {
            failures.push(format!("graph: {graph_error}"));
        }
        if failures.is_empty()
            && let Err(graph_error) = self.graph_journal.mark_restore_committed()
        {
            failures.push(format!("graph: {graph_error}"));
        }
        if !failures.is_empty() {
            // 2. any failure: every shard drops its staging and runs on its old data again
            for shard in &self.shards {
                drop(shard.abort_restore().await);
            }
            drop(self.graph_journal.abort_restore());
            self.start().await?;
            return Err(CorelamoError::Internal(format!(
                "restore failed in {} of {} parts (the shards and the graph), nothing was changed: {}",
                failures.len(),
                self.shards.len() + 1,
                failures.join("; ")
            )));
        }

        // 3. all prepared: swap in on every shard
        let mut failures = Vec::new();
        for shard in &self.shards {
            if let Err(e) = shard.commit_restore(backup_id).await {
                failures.push(format!("shard {}: {}", shard.id(), e));
            }
        }
        if !failures.is_empty() {
            // the copies are complete and fsynced: the shards' startup check finishes their
            // swap, and GraphJournal::open finishes the graph's (its commit marker is written)
            return Err(CorelamoError::Internal(format!(
                "restore commit failed on {} of {} shards; restart to finish it: {}",
                failures.len(),
                self.shards.len(),
                failures.join("; ")
            )));
        }
        if !failures.is_empty() {
            // the copies are complete and fsynced; the startup check finishes the swap
            return Err(CorelamoError::Internal(format!(
                "restore commit failed on {} of {} shards; restart to finish it: {}",
                failures.len(),
                self.shards.len(),
                failures.join("; ")
            )));
        }
        // 4. the graph: the backup's explicit edges become its snapshot
        if let Err(graph_error) = self.finish_graph_restore().await {
            return Err(CorelamoError::Internal(format!(
                "restore commit failed on the graph; restart to finish it: {graph_error}"
            )));
        }
        self.remove_backup_folders_without_shard_parts();
        

        self.start().await?;
        if needs_reindex {
            self.reindex()?;
        }

        Ok(())
    }

    async fn prepare_graph_restore(&self, backup_id: &str) -> Result<(), CorelamoError> {
        let journal = Arc::clone(&self.graph_journal);
        let backup_root = self.backup_dir.join(backup_id);
        tokio::task::spawn_blocking(move || journal.prepare_restore(&backup_root))
            .await
            .map_err(|error| CorelamoError::Internal(format!("graph restore panicked: {error}")))?
            .map(|_explicit_edge_count| ())
            .map_err(CorelamoError::from)
    }

    async fn finish_graph_restore(&self) -> Result<(), CorelamoError> {
        let graph = Arc::clone(&self.graph);
        let journal = Arc::clone(&self.graph_journal);
        tokio::task::spawn_blocking(move || -> Result<(), CorelamoError> {
            let mut graph = graph.write();
            journal.finish_restore()?;
            *graph = GraphStore::new();
            drop(graph);
            Ok(())
        })
        .await
        .map_err(|error| CorelamoError::Internal(format!("graph restore panicked: {error}")))?
    }

    pub fn finish_restore(&self, ok: bool) {
        self.clear_label_caches();
        self.db_stats.finish_restore(ok);
    }

    // --- scheduler ---

    #[timed(backup)]
    pub fn start_backup_scheduler(self: &Arc<Self>) {
        let (inc_period, full_period) = {
            let o = self.options.read();
            (o.incremental_backup_interval, o.full_backup_interval)
        };
        if inc_period.is_zero() && full_period.is_zero() {
            return;
        }

        // interval() panics on zero -> treat zero as "never fires"
        let never = Duration::from_secs(u64::from(u32::MAX));
        let mut inc = tokio::time::interval(if inc_period.is_zero() {
            never
        } else {
            inc_period
        });
        let mut full = tokio::time::interval(if full_period.is_zero() {
            never
        } else {
            full_period
        });

        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            inc.tick().await; // first tick is immediate
            full.tick().await;

            loop {
                let is_full = tokio::select! {
                    _ = inc.tick() => false,
                    _ = full.tick() => true,
                };
                let Some(this) = weak.upgrade() else {
                    return;
                };
                if this.try_start_backup().is_err() {
                    continue;
                }
                let ok = if is_full {
                    this.backup_full("System".to_owned()).await.is_ok()
                } else {
                    match this.backup_incremental("System".to_owned()).await {
                        Ok(_) => true,
                        // no base backup, or store compaction ran since: take a full one instead
                        Err(_) => this.backup_full("System".to_owned()).await.is_ok(),
                    }
                };
                this.finish_backup(ok);
                let lifetime = this.options.read().backup_lifetime;
                drop(this.delete_backups_old(lifetime));
            }
        });
    }
}
