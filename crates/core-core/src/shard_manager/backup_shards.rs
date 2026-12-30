//! Full and incremental backups, their scheduler, deleting them, and restoring one.

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use ahash::{HashMap, HashMapExt};
use core_backup::backup::{BackupManifest, BackupType, compress_file, is_valid_backup_id};
use core_backup::progress::BackupProgress;
use core_graph::GraphStore;
use core_index::document::IndexPolicy;
use core_index::document::all_fields::AllFields;
use core_protocol::errors::CorelamoError;
use core_query::dictionary::DATABASE_FILE_NAME;
use core_timing::timed;
use slog::{error, info};

use crate::DatabaseOptions;
use crate::graph_journal::GraphJournal;

use super::ShardManager;

impl ShardManager {
    // --- backup ---

    #[timed(backup)]
    pub fn try_start_backup(&self) -> Result<(), CorelamoError> {
        if !self.db_stats.begin_backup() {
            return Err(CorelamoError::Busy("backup already in progress".into()));
        }
        Ok(())
    }
    async fn discard_failed_backup(
        &self,
        backup_id: &str,
        backup_root: &std::path::Path,
        user: &str,
    ) {
        for shard in &self.shards {
            drop(
                shard
                    .delete_backup(backup_id.to_owned(), user.to_owned())
                    .await,
            );
        }
        drop(fs::remove_dir_all(backup_root));
    }

    pub fn finish_backup(&self, ok: bool) {
        self.db_stats.finish_backup(ok);
    }
    #[must_use]
    pub fn backup_running(&self) -> bool {
        self.db_stats.backup_progress().is_running()
    }

    #[timed(backup)]
    pub async fn backup_full(&self, user: String) -> Result<Vec<BackupManifest>, CorelamoError> {
        let backup_id = format!(
            "full_{}",
            chrono::Utc::now().format("%Y-%m-%d_%H-%M-%S-%3f")
        );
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
        let backed_up = self
            .on_every_shard(|shard_index, shard| {
                let shard_backup_path = backup_root.join(format!("shard-{shard_index}"));
                let (backup_id, user) = (backup_id.clone(), user.clone());
                async move { shard.backup_full(shard_backup_path, backup_id, user).await }
            })
            .await;
        if backed_up.is_err() {
            self.discard_failed_backup(&backup_id, &backup_root, &user)
                .await;
        }
        backed_up
    }

    #[timed(backup)]
    pub async fn backup_incremental(
        &self,
        user: String,
    ) -> Result<Vec<Option<BackupManifest>>, CorelamoError> {
        let backup_id = format!(
            "incr_{}",
            chrono::Utc::now().format("%Y-%m-%d_%H-%M-%S-%3f")
        );
        let backup_root = self.backup_dir.join(&backup_id);

        fs::create_dir_all(&backup_root).map_err(|e| CorelamoError::Internal(e.to_string()))?;
        if let Err(graph_backup_error) = self.write_graph_backup(&backup_root).await {
            drop(fs::remove_dir_all(&backup_root));
            return Err(graph_backup_error);
        }
        let backed_up = self
            .on_every_shard(|shard_index, shard| {
                let shard_backup_path = backup_root.join(format!("shard-{shard_index}"));
                let (backup_id, user) = (backup_id.clone(), user.clone());
                async move {
                    shard
                        .backup_incremental(user, shard_backup_path, backup_id)
                        .await
                }
            })
            .await;
        match &backed_up {
            Ok(manifests) if manifests.iter().all(Option::is_none) => {
                drop(fs::remove_dir_all(&backup_root));
            }
            Ok(_) => {}
            Err(_) => {
                self.discard_failed_backup(&backup_id, &backup_root, &user)
                    .await;
            }
        }
        backed_up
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
    pub async fn delete_backups_old(&self, lifetime: Duration) -> Result<(), CorelamoError> {
        let lifetime_ms = u64::try_from(lifetime.as_millis()).unwrap_or(u64::MAX);
        let cutoff_ms = chrono::Utc::now()
            .timestamp_millis()
            .cast_unsigned()
            .saturating_sub(lifetime_ms);

        for chain_start in expired_chains(&self.list_backups()?, cutoff_ms) {
            // also deletes every incremental built on it
            self.delete_backup(chain_start, "System".to_owned()).await?;
        }
        Ok(())
    }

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
        if GraphJournal::restore_is_comitted(&self.root) {
            return Err(CorelamoError::Busy(
                "a restore was interrupted; restart the server to finish it".into(),
            ));
        }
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
                let backup_result = if is_full {
                    this.backup_full("System".to_owned()).await.map(drop)
                } else {
                    match this.backup_incremental("System".to_owned()).await {
                        Ok(_) => Ok(()),
                        // no base backup, or store compaction ran since: take a full one instead
                        Err(incremental_error) => {
                            info!(slog_scope::logger(), "incremental backup not possible, taking a full one";
                                "database" => %this.root.display(), "reason" => %incremental_error);
                            this.backup_full("System".to_owned()).await.map(drop)
                        }
                    }
                };

                match &backup_result {
                    Ok(()) => {
                        let lifetime = this.options.read().backup_lifetime;
                        if let Err(cleanup_error) = this.delete_backups_old(lifetime).await {
                            error!(slog_scope::logger(), "deleting old backups failed";
                                    "database" => %this.root.display(), "error" => %cleanup_error);
                        }
                    }
                    Err(backup_error) => {
                        error!(slog_scope::logger(), "scheduled backup failed, old backups are kept";
                                "database" => %this.root.display(), "error" => %backup_error);
                    }
                }
                this.finish_backup(backup_result.is_ok());
            }
        });
    }
}
/// The first backup of every chain whose newest backup was made before `cutoff_ms`.
fn expired_chains(backups: &[BackupManifest], cutoff_ms: u64) -> Vec<String> {
    let backups_by_id: HashMap<&str, &BackupManifest> = backups
        .iter()
        .map(|backup| (backup.backup_id.as_str(), backup))
        .collect();

    let mut newest_in_chain: HashMap<&str, u64> = HashMap::new();
    for backup in backups {
        // walk up to the first backup of the chain; the step limit stops a broken manifest looping
        let mut chain_start = backup;
        for _ in 0..backups.len() {
            let parent = chain_start
                .parent_backup_id
                .as_deref()
                .and_then(|parent_id| backups_by_id.get(parent_id));
            let Some(parent) = parent else {
                break;
            };
            chain_start = parent;
        }
        let newest = newest_in_chain
            .entry(chain_start.backup_id.as_str())
            .or_insert(0);
        *newest = (*newest).max(backup.created_at);
    }
    let newest_chain_start = newest_in_chain
        .iter()
        .max_by_key(|&(_, &newest)| newest)
        .map(|(&chain_start, _)| chain_start);

    newest_in_chain
        .into_iter()
        .filter(|&(chain_start, newest)| {
            newest < cutoff_ms && Some(chain_start) != newest_chain_start
        })
        .map(|(chain_start, _)| chain_start.to_owned())
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;

    fn full_backup(backup_id: &str, created_at: u64) -> BackupManifest {
        BackupManifest {
            backup_id: backup_id.to_owned(),
            created_at,
            backup_type: BackupType::Full,
            start_offset: 0,
            document_count: 0,
            record_count: 0,
            parent_backup_id: None,
            last_backup_segment: 0,
            last_backup_offset: 0,
        }
    }

    #[test]
    fn the_newest_chain_is_kept_when_all_are_expired() {
        let backups = [full_backup("older", 100), full_backup("newer", 200)];
        assert_eq!(expired_chains(&backups, 1_000), vec!["older".to_owned()]);
    }

    #[test]
    fn a_single_expired_backup_is_kept() {
        assert!(expired_chains(&[full_backup("only", 100)], 1_000).is_empty());
    }
}
