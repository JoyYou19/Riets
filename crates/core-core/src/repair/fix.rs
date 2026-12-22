use std::fs;
use std::path::{Path, PathBuf};

use crate::DatabaseOptions;
use crate::repair::check::{Problem, check_database, shard_directories};
use core_index::document::IndexPolicy;
use core_index::document::all_fields::AllFields;

pub struct RepairAction(pub String);

/// Fixes the database's own files so that it can load again. Never touches `shards/*/documents`
/// or the WAL. Each replaced file is kept next to it as `<name>.broken-<unix seconds>`.
pub fn repair_database_files(database_root: &Path) -> Result<Vec<RepairAction>, String> {
    let mut actions = Vec::new();
    repair_policy(database_root, &mut actions)?;
    repair_config(database_root, &mut actions)?;
    repair_all_fields(database_root, &mut actions)?;
    Ok(actions)
}

fn repair_policy(database_root: &Path, actions: &mut Vec<RepairAction>) -> Result<(), String> {
    let policy_file = database_root.join(IndexPolicy::POLICY_FILE_NAME);
    if IndexPolicy::read_and_validate(&policy_file).is_ok() {
        return Ok(());
    }
    let backup_copy = database_root.join(IndexPolicy::BACKUP_FILE_NAME);
    if IndexPolicy::read_and_validate(&backup_copy).is_err() {
        return Err(
            "policy.json and policy.json.bak are both broken; set the policy by hand".to_owned(),
        );
    }
    keep_broken_copy(&policy_file, actions)?;
    fs::copy(&backup_copy, &policy_file).map_err(|e| format!("restoring policy.json: {e}"))?;
    actions.push(RepairAction(
        "restored policy.json from policy.json.full".to_owned(),
    ));
    Ok(())
}

fn repair_config(database_root: &Path, actions: &mut Vec<RepairAction>) -> Result<(), String> {
    if DatabaseOptions::load_from_file(database_root).is_ok() {
        return Ok(());
    }
    let config_file = database_root.join(DatabaseOptions::CONFIG_FILE_NAME);
    keep_broken_copy(&config_file, actions)?;
    DatabaseOptions::default()
        .save_to_file(database_root)
        .map_err(|e| format!("writing default config.toml: {e}"))?;
    actions.push(RepairAction(
        "replaced config.toml with defaults".to_owned(),
    ));
    Ok(())
}
fn repair_all_fields(database_root: &Path, actions: &mut Vec<RepairAction>) -> Result<(), String> {
    if AllFields::load(database_root).is_ok() {
        return Ok(());
    }
    keep_broken_copy(&database_root.join(AllFields::FILE_NAME), actions)?;
    AllFields::new()
        .save(database_root)
        .map_err(|e| format!("writing an empty all_fields.json: {e}"))?;
    actions.push(RepairAction(
        "replaced all_fields.json with an empty list; it fills again as documents are inserted"
            .to_owned(),
    ));
    Ok(())
}

/// Renames a file to `<name>.broken-<unix seconds>`. A missing file is fine.
fn keep_broken_copy(file: &Path, actions: &mut Vec<RepairAction>) -> Result<(), String> {
    if !file.exists() {
        return Ok(());
    }
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let mut kept_name = file.as_os_str().to_owned();
    kept_name.push(format!(".broken-{seconds}"));
    let kept_path = PathBuf::from(kept_name);
    fs::rename(file, &kept_path).map_err(|e| format!("keeping {}: {e}", file.display()))?;
    actions.push(RepairAction(format!(
        "kept the broken file as {}",
        kept_path.display()
    )));
    Ok(())
}
/// Moves the index of every shard that must be rebuilt to `index.broken-<unix seconds>`,
/// so the shard starts with an empty index. Documents are not touched.
/// Returns how many shards will be rebuilt.
pub fn move_broken_indexes_aside(
    database_root: &Path,
    actions: &mut Vec<RepairAction>,
) -> Result<usize, String> {
    let shards_to_rebuild: Vec<PathBuf> = if xpath_registry_broken(database_root) {
        actions.push(RepairAction(
            "xpath registry broken: rebuilding every shard".to_owned(),
        ));
        shard_directories(database_root)
    } else {
        let mut shards: Vec<PathBuf> = check_database(database_root)
            .into_iter()
            .filter_map(|problem| match problem {
                Problem::Index { shard, .. } => Some(shard),
                _ => None,
            })
            .collect();
        shards.sort();
        shards.dedup();
        shards
    };

    if xpath_registry_broken(database_root) {
        keep_broken_copy(
            &database_root.join(IndexPolicy::REGISTRY_FILE_NAME),
            actions,
        )?;
    }
    for shard_root in &shards_to_rebuild {
        keep_broken_copy(&shard_root.join("index"), actions)?;
    }
    Ok(shards_to_rebuild.len())
}

fn xpath_registry_broken(database_root: &Path) -> bool {
    let registry_file = database_root.join(IndexPolicy::REGISTRY_FILE_NAME);
    match fs::read_to_string(&registry_file) {
        Ok(contents) => serde_json::from_str::<serde_json::Value>(&contents).is_err(),
        // missing is only broken when segments exist that were stamped with it (B16)
        Err(_) => shard_directories(database_root)
            .iter()
            .any(|shard_root| shard_root.join("index").join("manifest").exists()),
    }
}
