use core_index::lsm::config::IndexRuntimeConfig;

use core_index::write_atomically;
use core_query::planner::TierKind;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{fs, io};

use crate::embed::EmbeddingConfig;
const fn default_doc_cache_mb() -> u64 {
    512
}

const fn default_max_relationships_per_document() -> usize {
    10_000
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatabaseOptions {
    pub runtime: IndexRuntimeConfig,
    pub enable_background_compaction: bool,
    pub compaction_interval: Duration,
    pub dead_file_treshold: f64,
    pub bootable: bool,
    pub incremental_backup_interval: Duration,
    pub full_backup_interval: Duration,
    pub backup_lifetime: Duration,
    #[serde(default)]
    pub sync_mode: core_storage::wal::SyncMode,
    #[serde(default)]
    pub embed: EmbeddingConfig,
    #[serde(default)]
    pub(crate) search: SearchOptions,
    #[serde(default)]
    pub skip_unreplayable_wal_records: bool,
    //how many mb of docs do wee keep in the cache
    #[serde(default = "default_doc_cache_mb")]
    pub doc_cache_mb: u64,
    #[serde(default = "default_max_relationships_per_document")]
    pub max_relationships_per_document: usize,
}
impl DatabaseOptions {
    pub const CONFIG_FILE_NAME: &'static str = "config.toml";

    fn config_path(root: &Path) -> PathBuf {
        root.join(Self::CONFIG_FILE_NAME)
    }

    pub fn save_to_file(&self, root: impl AsRef<Path>) -> io::Result<()> {
        let toml_string = toml::to_string_pretty(self).map_err(io::Error::other)?;
        write_atomically(&Self::config_path(root.as_ref()), toml_string.as_bytes())
    }
    pub fn load_from_file(root: impl AsRef<Path>) -> io::Result<Self> {
        let path = Self::config_path(root.as_ref());

        let contents = fs::read_to_string(&path).map_err(|e| {
            io::Error::new(e.kind(), format!("database config {}: {e}", path.display()))
        })?;

        let options: Self = toml::from_str(&contents).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("database config is invalid: {}", e.message()),
            )
        })?;
        options.validate().map_err(|reason| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("database config is invalid: {reason}"),
            )
        })?;
        Ok(options)
    }

    #[must_use]
    pub fn doc_cache_budget_bytes(&self, shard_count: u16) -> u64 {
        let shards = u64::from(shard_count.max(1));
        self.doc_cache_mb.max(1).saturating_mul(1024 * 1024) / shards
    }
    pub fn validate(&self) -> Result<(), String> {
        let mut invalid_values: Vec<String> = Vec::new();

        if self.runtime.flush_threshold < 1024 * 1024 {
            invalid_values.push(format!(
                "runtime.flush_threshold is {} bytes; it must be at least 1 MB",
                self.runtime.flush_threshold
            ));
        }
        if self.runtime.indexing_batch_size == 0 {
            invalid_values.push("runtime.indexing_batch_size must be above 0".to_owned());
        }
        for (name, interval) in [
            ("compaction_interval", self.compaction_interval),
            (
                "incremental_backup_interval",
                self.incremental_backup_interval,
            ),
            ("full_backup_interval", self.full_backup_interval),
            ("backup_lifetime", self.backup_lifetime),
        ] {
            if interval.is_zero() {
                invalid_values.push(format!("{name} must be above 0"));
            }
        }
        if !(self.dead_file_treshold > 0.0 && self.dead_file_treshold <= 1.0) {
            invalid_values.push(format!(
                "dead_file_treshold is {}; it must be above 0 and at most 1",
                self.dead_file_treshold
            ));
        }

        if invalid_values.is_empty() {
            Ok(())
        } else {
            Err(invalid_values.join("; "))
        }
    }
}

impl Default for DatabaseOptions {
    fn default() -> Self {
        Self {
            runtime: IndexRuntimeConfig::default(),
            enable_background_compaction: true,
            compaction_interval: Duration::from_secs(30),
            dead_file_treshold: 0.5,
            incremental_backup_interval: Duration::from_secs(3600),
            full_backup_interval: Duration::from_hours(24),
            backup_lifetime: Duration::from_hours(24 * 7),
            bootable: true,
            sync_mode: core_storage::wal::SyncMode::Manual,
            embed: EmbeddingConfig::default(),
            search: SearchOptions::default(),
            skip_unreplayable_wal_records: false,
            doc_cache_mb: default_doc_cache_mb(),
            max_relationships_per_document: default_max_relationships_per_document(),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct SearchOptions {
    /// Rank of each cascade tier, 1 first. A tier left out is off. Empty: the default order.
    pub cascade: std::collections::BTreeMap<TierKind, u8>,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            cascade: TierKind::DEFAULT_ORDER
                .iter()
                .enumerate()
                .map(|(index, kind)| {
                    let rank = u8::try_from(index.saturating_add(1)).unwrap_or(u8::MAX);
                    (*kind, rank)
                })
                .collect(),
        }
    }
}

impl SearchOptions {
    pub(crate) fn validate(&self) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        for (kind, rank) in &self.cascade {
            if !seen.insert(*rank) {
                return Err(format!(
                    "search.cascade: rank {rank} is given twice (at {kind:?})"
                ));
            }
        }
        Ok(())
    }

    // The tiers to run, in the configured order. A tier left out of the config is off; equal
    /// ranks fall back to the default order so the result never depends on map order.
    pub(crate) fn cascade_order(&self) -> Vec<TierKind> {
        if self.cascade.is_empty() {
            return TierKind::DEFAULT_ORDER.to_vec();
        }
        let mut ordered: Vec<(u8, usize, TierKind)> = self
            .cascade
            .iter()
            .map(|(&kind, &rank)| {
                let fallback = TierKind::DEFAULT_ORDER
                    .iter()
                    .position(|candidate| *candidate == kind)
                    .unwrap_or(usize::MAX);
                (rank, fallback, kind)
            })
            .collect();
        ordered.sort_by_key(|&(rank, fallback, _)| (rank, fallback));
        ordered.into_iter().map(|(_, _, kind)| kind).collect()
    }
}
