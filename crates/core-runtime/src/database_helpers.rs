use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
};

use core_core::shard_manager::ShardManager;
use core_protocol::errors::CorelamoError;
use core_timing::timed;
use simd_json::{OwnedValue, StaticNode, json, owned::Object};
use slog::{error, info};

pub(crate) struct LoadedDatabases {
    pub(crate) live: HashMap<String, ShardManager>,
    pub(crate) needs_repair: Vec<(String, PathBuf, String)>, // name, directory, load error
    pub(crate) not_loaded: Vec<(PathBuf, String)>,
}

#[timed(database_lifecycle)]
pub(crate) fn load_saved_shard_managers(databases_dir: &Path) -> io::Result<LoadedDatabases> {
    let mut loaded = LoadedDatabases {
        live: HashMap::new(),
        needs_repair: Vec::new(),
        not_loaded: Vec::new(),
    };
    let log = slog_scope::logger();

    if !databases_dir.exists() {
        std::fs::create_dir_all(databases_dir)?;
        return Ok(loaded);
    }

    for entry in std::fs::read_dir(databases_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let normalized_name = normalize_db_name(&name);
        if name != normalized_name || validate_db_name(&normalized_name).is_err() {
            loaded.not_loaded.push((
                path,
                format!(
                    "folder name '{name}' is not a valid database name; \
             rename the folder to '{normalized_name}' (lowercase, a-z 0-9 - _) and restart"
                ),
            ));
            continue;
        }

        let registry = crate::corelamo_settings::synonym_registry();
        match ShardManager::load(
            path.clone(),
            true,
            registry,
            crate::corelamo_settings::model_registry(),
        ) {
            Ok(manager) => {
                loaded.live.insert(name, manager);
            }
            Err(e) => {
                error!(log, "database failed to load"; "name" => %name, "error" => %e);
                loaded.needs_repair.push((name, path, e.to_string()));
            }
        }
    }

    Ok(loaded)
}

pub(crate) fn validate_db_name(name: &str) -> Result<(), CorelamoError> {
    if name.is_empty() {
        return Err(CorelamoError::InvalidData(
            "database name cannot be empty".to_owned(),
        ));
    }
    if name.len() > 30 {
        return Err(CorelamoError::InvalidData(format!(
            "database name '{name}' exceeds 30 characters"
        )));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(CorelamoError::InvalidData(format!(
            "database name '{name}' contains invalid characters"
        )));
    }
    Ok(())
}

pub(crate) const TRASH_PREFIX: &str = ".deleting-";
pub(crate) fn normalize_db_name(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

pub(crate) fn colliding_dir(databases_dir: &Path, name: &str) -> Option<String> {
    let entries = std::fs::read_dir(databases_dir).ok()?;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(other) = file_name.to_str() else {
            continue;
        };
        if other.eq_ignore_ascii_case(name) {
            return Some(other.to_owned());
        }
    }
    None
}

pub(crate) fn trash_dir_for(databases_dir: &Path, db_name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    databases_dir.join(format!(
        "{TRASH_PREFIX}{db_name}-{}-{nanos}",
        std::process::id()
    ))
}

pub(crate) fn sweep_trash(databases_dir: &Path) {
    let log = slog_scope::logger();
    let Ok(entries) = std::fs::read_dir(databases_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !name.starts_with(TRASH_PREFIX) {
            continue;
        }
        match std::fs::remove_dir_all(entry.path()) {
            Ok(()) => info!(log, "removed leftover delete directory"; "dir" => %name),
            Err(e) => error!(log, "failed to remove leftover delete directory";
                "dir" => %name, "error" => %e),
        }
    }
}

//bellow are functions for determining what takes up how much disk space for a database
fn file_size_opt(path: &Path) -> Result<Option<u64>, CorelamoError> {
    if !path.exists() {
        return Ok(None);
    }
    let meta = std::fs::metadata(path)
        .map_err(|e| CorelamoError::Internal(format!("failed to stat {}: {e}", path.display())))?;
    Ok(Some(meta.len()))
}

fn dir_total_size(path: &Path) -> Result<u64, CorelamoError> {
    let mut total = 0u64;
    let entries = std::fs::read_dir(path).map_err(|e| {
        CorelamoError::Internal(format!("failed to read dir {}: {e}", path.display()))
    })?;
    for entry in entries {
        let entry = entry.map_err(|e| {
            CorelamoError::Internal(format!("failed to read entry in {}: {e}", path.display()))
        })?;
        let meta = entry.metadata().map_err(|e| {
            CorelamoError::Internal(format!("failed to stat {}: {e}", entry.path().display()))
        })?;
        if meta.is_dir() {
            total += dir_total_size(&entry.path())?;
        } else {
            total += meta.len();
        }
    }
    Ok(total)
}

fn dir_total_size_opt(path: &Path) -> Result<Option<u64>, CorelamoError> {
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(dir_total_size(path)?))
}

fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;

    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.2} KB", b / KB)
    } else if b < GB {
        format!("{:.2} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

fn format_size_opt(bytes: Option<u64>) -> OwnedValue {
    match bytes {
        Some(b) => json!(format_size(b)),
        None => OwnedValue::Static(StaticNode::Null),
    }
}

pub(crate) fn compute_disk_usage(
    db_root: &Path,
    db_name: &str,
) -> Result<OwnedValue, CorelamoError> {
    if !db_root.exists() {
        return Err(CorelamoError::NotFound(format!(
            "database '{db_name}' not found on disk"
        )));
    }

    // --- root-level config/toml files ---
    let config_files = [
        ("config.toml", "config_toml"),
        ("policy.json", "policy_json"),
        ("xpath_registry.json", "xpath_registry_json"),
        ("all_fields.json", "all_fields_json"),
    ];
    let mut config_total: u64 = 0;
    let mut config_json = Object::new();
    for (filename, key) in config_files {
        let size = file_size_opt(&db_root.join(filename))?;
        if let Some(s) = size {
            config_total += s;
        }
        config_json.insert(key.to_owned(), format_size_opt(size));
    }
    config_json.insert("total".to_owned(), json!(format_size(config_total)));

    // --- backups: single total, not split by shard ---
    let backups_bytes = dir_total_size_opt(&db_root.join("backups"))?.unwrap_or(0);

    // --- discover shards on disk ---
    let shards_dir = db_root.join("shards");
    let mut shard_names: Vec<String> = Vec::new();
    if shards_dir.exists() {
        for entry in std::fs::read_dir(&shards_dir)
            .map_err(|e| CorelamoError::Internal(format!("failed to read shards dir: {e}")))?
        {
            let entry = entry
                .map_err(|e| CorelamoError::Internal(format!("failed to read shard entry: {e}")))?;
            if entry.path().is_dir()
                && let Some(name) = entry.file_name().to_str()
            {
                shard_names.push(name.to_owned());
            }
        }
    }
    shard_names.sort_by_key(|name| {
        name.strip_prefix("shard-")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(u32::MAX)
    });

    let mut documents_total: u64 = 0;
    let mut wal_total: u64 = 0;
    let mut logs_total: u64 = 0;
    let mut index_total: u64 = 0;

    let mut documents_per_shard = Object::new();
    let mut wal_per_shard = Object::new();
    let mut logs_per_shard = Object::new();
    let mut index_per_shard = Object::new();

    for shard_name in &shard_names {
        let shard_root = shards_dir.join(shard_name);

        let doc_size = dir_total_size_opt(&shard_root.join("documents"))?.unwrap_or(0);
        documents_total += doc_size;
        documents_per_shard.insert(shard_name.clone(), json!(format_size(doc_size)));

        let wal_shard_total = dir_total_size_opt(&shard_root.join("wal"))?.unwrap_or(0);
        wal_total += wal_shard_total;
        wal_per_shard.insert(shard_name.clone(), json!(format_size(wal_shard_total)));
        let logs_size = dir_total_size_opt(&shard_root.join("logs"))?.unwrap_or(0);
        logs_total += logs_size;
        logs_per_shard.insert(shard_name.clone(), json!(format_size(logs_size)));

        let index_size = dir_total_size_opt(&shard_root.join("index"))?;
        let index_new_size = dir_total_size_opt(&shard_root.join("index.new"))?;
        let index_old_size = dir_total_size_opt(&shard_root.join("index.old"))?;
        let shard_index_bytes =
            index_size.unwrap_or(0) + index_new_size.unwrap_or(0) + index_old_size.unwrap_or(0);
        index_total += shard_index_bytes;

        index_per_shard.insert(
            shard_name.clone(),
            json!({
                "index": format_size_opt(index_size),
                "index_new": format_size_opt(index_new_size),
                "index_old": format_size_opt(index_old_size),
                "total": format_size(shard_index_bytes),
            }),
        );
    }

    documents_per_shard.insert("total".to_owned(), json!(format_size(documents_total)));
    wal_per_shard.insert("total".to_owned(), json!(format_size(wal_total)));
    logs_per_shard.insert("total".to_owned(), json!(format_size(logs_total)));
    index_per_shard.insert("total".to_owned(), json!(format_size(index_total)));

    let grand_total_bytes =
        config_total + backups_bytes + documents_total + wal_total + logs_total + index_total;

    Ok(json!({
        "database": db_name,
        "config": config_json,
        "backups": format_size(backups_bytes),
        "documents": documents_per_shard,
        "wal": wal_per_shard,
        "logs": logs_per_shard,
        "index": index_per_shard,
        "total": format_size(grand_total_bytes),
    }))
}
