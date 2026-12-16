//! Policy, config and dictionary changes, and reindexing.

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use core_index::analyzer::text_analyzer::AnalyzerSet;
use core_index::document::IndexPolicy;
use core_index::lsm::index_worker::Phase;
use core_protocol::errors::CorelamoError;
use core_query::dictionary::DictionaryDocument;
use core_timing::timed;
use crossbeam_channel::bounded;

use crate::DatabaseOptions;
use crate::shard_worker::ShardCmd;

use super::ShardManager;

impl ShardManager {
    // --- policy and config ---

    #[timed(database_lifecycle)]
    pub async fn set_policy_all(
        &self,
        mut policy: IndexPolicy,
        user: String,
    ) -> Result<Option<String>, CorelamoError> {
        let previous = self.policy.read().clone();
        policy.validate()?;
        if self.db_stats.reindex_running() {
            return Err(CorelamoError::Busy(
                "a reindex is running; change the policy when it has finished".into(),
            ));
        }
        policy.resolve(&self.root)?;

        let applied = self
            .on_every_shard(|_, shard| {
                let (policy, user) = (policy.clone(), user.clone());
                async move { shard.set_policy(policy, user).await }
            })
            .await;
        let failure = match applied {
            Ok(_) => policy.save(&self.root).err().map(CorelamoError::from),
            Err(error) => Some(error),
        };
        if let Some(e) = failure {
            for handle in &self.shards {
                drop(handle.set_policy((*previous).clone(), user.clone()).await);
            }
            return Err(e);
        }

        let changed = previous.analyzers != policy.analyzers || previous.fields != policy.fields;

        *self.analyzer_set.write() = AnalyzerSet::from_policy(&policy.analyzers);
        *self.policy.write() = Arc::new(policy);

        self.update_all_fields_from_policy()?;

        Ok(changed
            .then(|| "policy changed; reindex required to apply to existing documents".to_owned()))
    }

    #[timed(database_lifecycle)]
    pub async fn set_options_all(
        &self,
        options: DatabaseOptions,
        user: String,
    ) -> Result<(), CorelamoError> {
        let previous = self.options.read().clone();
        if self.db_stats.reindex_running() {
            return Err(CorelamoError::Busy(
                "a reindex is running; change the config when it has finished".into(),
            ));
        }
        options
            .search
            .validate()
            .map_err(CorelamoError::InvalidData)?;

        let applied = self
            .on_every_shard(|_, shard| {
                let (options, user) = (options.clone(), user.clone());
                async move { shard.set_config(options, user).await }
            })
            .await;
        let failure = match applied {
            Ok(_) => options
                .save_to_file(&self.root)
                .err()
                .map(CorelamoError::from),
            Err(error) => Some(error),
        };

        if let Some(e) = failure {
            for handle in &self.shards {
                drop(handle.set_config(previous.clone(), user.clone()).await);
            }
            return Err(e);
        }

        *self.options.write() = options;
        Ok(())
    }

    // --- dictionary ---

    /// This database's dictionary.toml as it is in use, comments included.
    pub fn dictionary_text(&self) -> String {
        self.synonyms.config_text()
    }

    /// Replaces the dictionary with an already parsed document. Compiling and saving take a few
    /// hundred ms, so they run off the async threads; on any error the dictionary in use stays.
    pub async fn set_dictionary(&self, document: DictionaryDocument) -> Result<(), CorelamoError> {
        let synonyms = Arc::clone(&self.synonyms);
        tokio::task::spawn_blocking(move || synonyms.replace_document(document))
            .await
            .map_err(|e| CorelamoError::Internal(format!("dictionary update failed: {e}")))?
            .map_err(CorelamoError::from)
    }

    /// Re-reads dictionary.toml after it was edited by hand.
    pub async fn reload_dictionary(&self) -> Result<(), CorelamoError> {
        let synonyms = Arc::clone(&self.synonyms);
        tokio::task::spawn_blocking(move || synonyms.reload())
            .await
            .map_err(|e| CorelamoError::Internal(format!("dictionary reload failed: {e}")))?
            .map_err(CorelamoError::from)
    }

    // --- reindex ---

    #[timed(reindex)]
    pub fn reindex(&self) -> Result<(), CorelamoError> {
        if !self.db_stats.begin_reindex(self.shards.len()) {
            return Err(CorelamoError::Busy("reindex already in progress".into()));
        }

        let mut submitted = 0usize;
        let mut first_err = None;

        for h in &self.shards {
            //nodod reindex  pool
            let (rtx, rrx) = bounded(1);
            let sent = h.send_raw(ShardCmd::PrepareReindex {
                progress: Arc::clone(h.progress()),
                stats: Arc::clone(&self.db_stats),
                resp: rtx,
            });
            let result = match sent {
                Err((e, _)) => Err(e),
                Ok(()) => rrx
                    .recv()
                    .unwrap_or_else(|_| Err(CorelamoError::Internal("shard stopped".into()))),
            };
            match result {
                Ok(()) => {
                    submitted += 1;
                }
                Err(e) => {
                    first_err = Some(e);
                    break;
                }
            }
        }

        if let Some(e) = first_err {
            for _ in submitted..self.shards.len() {
                self.db_stats.finish_shard_reindex(false, Duration::ZERO);
            }
            return Err(e);
        }
        Ok(())
    }

    #[timed(reindex)]
    pub fn abort_reindex(&self) {
        for h in &self.shards {
            h.progress().cancel();
        }
        // staging dirs live under each shard root, not the db root
        for h in &self.shards {
            drop(fs::remove_dir_all(h.shard_root().join("index.new")));
        }
        self.db_stats.reindex_progress().set_phase(Phase::Cancelled);
    }
}
