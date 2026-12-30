//! Creating, deleting, renaming, listing, starting, stopping and clearing databases.

use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use core_auth::{Permission, Principal};
use core_core::DatabaseOptions;
use core_core::shard_manager::ShardManager;
use core_index::types::MAX_SHARDS;
use core_protocol::command_response_definitions::{CreateDatabaseRequest, RenameDatabaseRequest};
use core_protocol::errors::CorelamoError;
use core_timing::timed;
use simd_json::json;
use slog::{error, info, o, warn};

use super::{check_permission, require_body};
use crate::AppState;
use crate::database_helpers::{normalize_db_name, trash_dir_for, validate_db_name};
use crate::database_manager::{DbSlot, SlotState};
use crate::http_response::{HttpError, HttpOk};
use crate::middleware::RequestContext;

pub(crate) async fn list_databases_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::ListDatabases) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let slots = state.databases.list();

    let entries = tokio::task::spawn_blocking(move || {
        slots
            .into_iter()
            .filter_map(|slot| match slot.state() {
                SlotState::Live => {
                    let manager = slot.manager().ok()?;
                    Some(json!({
                        "name": slot.0.clone(),
                        "state": "live",
                        "running": manager.all_running(),
                    }))
                }
                SlotState::NeedsRepair => Some(json!({
                    "name": slot.0.clone(),
                    "state": "needs_repair",
                    "running": false,
                    "load_error": slot.load_error().unwrap_or_default(),
                })),
                SlotState::Creating | SlotState::Deleting | SlotState::Renaming => None,
            })
            .collect::<Vec<_>>()
    })
    .await;

    let entries = match entries {
        Ok(e) => e,
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::Internal(format!("list task panicked: {e}")),
                &ctx,
            )
            .into_response();
        }
    };

    HttpOk::with_data(
        format!("{} database(s)", entries.len()),
        json!({ "databases": entries }),
        &ctx,
    )
    .into_response()
}

#[timed(database_lifecycle)]
pub(crate) async fn create_database_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::CreateDatabase) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    // the name is a registry key and a directory name, so it is folded once, here
    let db_name = normalize_db_name(&db_name);
    if let Err(e) = validate_db_name(&db_name) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let shard_count = (if body.trim().is_empty() {
        None
    } else {
        let mut buf = body.trim().as_bytes().to_vec();
        match simd_json::from_slice::<CreateDatabaseRequest>(&mut buf) {
            Ok(req) => req.shard_count,
            Err(e) => {
                return HttpError::from_corelamo(
                    &CorelamoError::InvalidData(format!("invalid create-database request: {e}")),
                    &ctx,
                )
                .into_response();
            }
        }
    })
    //TODO: calculate in a smart way
    .unwrap_or(4);
    //studip max shard_count
    if shard_count > MAX_SHARDS {
        return HttpError::from_corelamo(
            &CorelamoError::InvalidData(format!(
                "shard_count {shard_count} exceeds the maximum of {MAX_SHARDS}"
            )),
            &ctx,
        )
        .into_response();
    }

    if shard_count < 1 {
        return HttpError::from_corelamo(
            &CorelamoError::InvalidData("database must have atleast one shard".to_owned()),
            &ctx,
        )
        .into_response();
    }

    //reserve name + already exists...
    let slot = match state.databases.reserve(&db_name) {
        Ok(slot) => slot,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };
    let db_path = slot.1.clone();

    //build it on disk
    let created = tokio::task::spawn_blocking(move || {
        ShardManager::create(
            db_path,
            DatabaseOptions::default(),
            shard_count,
            crate::corelamo_settings::synonym_registry(),
            crate::corelamo_settings::model_registry(),
        )
    })
    .await;

    //smart publish + cleanup oon errors
    match created {
        Ok(Ok(manager)) => {
            let manager = Arc::new(manager);
            manager.start_backup_scheduler();
            slot.set_live(manager);
            HttpOk::with_status(
                StatusCode::CREATED,
                format!("database '{db_name}' created"),
                &ctx,
            )
            .into_response()
        }
        Ok(Err(e)) => {
            discard_failed_create(&state, &slot, &db_name);
            HttpError::from_corelamo(&e, &ctx).into_response()
        }
        Err(e) => {
            discard_failed_create(&state, &slot, &db_name);
            HttpError::from_corelamo(
                &CorelamoError::Internal(format!("create task panicked: {e}")),
                &ctx,
            )
            .into_response()
        }
    }
}

fn discard_failed_create(state: &AppState, slot: &DbSlot, db_name: &str) {
    match std::fs::remove_dir_all(&slot.1) {
        Ok(()) => {}
        // nothing was written yet, or it is already gone: nothing to clean up
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            let log = slog_scope::logger();
            warn!(log, "failed database could not be cleaned up; delete its directory by hand";
                "db" => db_name, "dir" => %slot.1.display(), "error" => %e);
        }
    }
    state.databases.remove(db_name);
}

#[timed(database_lifecycle)]
pub(crate) async fn delete_database_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::DeleteDatabase) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let log = slog_scope::logger().new(o!("components" => "handlers"));

    let slot = match state.databases.get(&db_name) {
        Ok(slot) => slot,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let _gate = slot.3.write().await;

    let state_before_delete = slot.state();
    if state_before_delete == SlotState::NeedsRepair {
        slot.set_state(SlotState::Deleting);
    } else {
        let manager = match slot.manager() {
            Ok(manager) => manager,
            Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
        };
        slot.set_state(SlotState::Deleting);
        let db = Arc::clone(&manager);
        match tokio::task::spawn_blocking(move || db.shutdown()).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                slot.set_state(SlotState::Live);
                error!(log, "delete: shutdown failed, database kept"; "db" => %db_name, "error" => %e);
                return HttpError::from_corelamo(
                    &CorelamoError::Internal(format!(
                        "failed to shut down '{db_name}' before deleting: {e}; \
                     it is stopped and was not removed"
                    )),
                    &ctx,
                )
                .into_response();
            }
            Err(e) => {
                slot.set_state(SlotState::Live);
                error!(log, "delete: shutdown task panicked"; "db" => %db_name, "error" => %e);
                return HttpError::from_corelamo(
                    &CorelamoError::Internal(format!(
                        "shutdown task panicked for '{db_name}': {e}"
                    )),
                    &ctx,
                )
                .into_response();
            }
        }
    }

    //we first move the "database" to deleting-database and then delete it for crash ssafety and
    //preventing a partially deleted database
    let dir = slot.1.clone();
    let trash = trash_dir_for(state.databases.dir(), &db_name);
    let removed = tokio::task::spawn_blocking(move || -> Result<(), std::io::Error> {
        std::fs::rename(&dir, &trash)?;
        std::fs::remove_dir_all(&trash)
    })
    .await;

    match removed {
        Ok(Ok(())) => {
            state.databases.remove(&db_name);
            info!(log, "database deleted"; "name" => %db_name);
            HttpOk::new(format!("database '{db_name}' deleted"), &ctx).into_response()
        }
        Ok(Err(e)) if slot.1.exists() => {
            // nothing moved, so the files are still ours: hand the database back stopped
            slot.set_state(SlotState::Live);
            error!(log, "database delete failed, database kept"; "name" => %db_name, "error" => %e);
            HttpError::from_corelamo(
                &CorelamoError::Internal(format!(
                    "failed to delete '{db_name}' from disk: {e}; it is stopped and was not removed"
                )),
                &ctx,
            )
            .into_response()
        }
        Ok(Err(e)) => {
            // renamed into .deleting-, only the recursive removal failed
            state.databases.remove(&db_name);
            error!(log, "database delete incomplete"; "name" => %db_name, "error" => %e);
            HttpError::from_corelamo(
                &CorelamoError::Internal(format!(
                    "removed '{db_name}' from memory but failed to delete its files: {e}"
                )),
                &ctx,
            )
            .into_response()
        }
        Err(e) => {
            // the task panicked, so whether the directory moved can only be read off the disk
            if slot.1.exists() {
                slot.set_state(SlotState::Live);
            } else {
                state.databases.remove(&db_name);
            }
            error!(log, "database delete panicked"; "name" => %db_name, "error" => %e);
            HttpError::from_corelamo(
                &CorelamoError::Internal(format!("delete task panicked: {e}")),
                &ctx,
            )
            .into_response()
        }
    }
}

#[timed(database_lifecycle)]
pub(crate) async fn rename_database_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::RenameDatabase) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let body = match require_body(body) {
        Ok(b) => b,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };
    let mut buf = body.as_bytes().to_vec();
    let req: RenameDatabaseRequest = match simd_json::from_slice(&mut buf) {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::InvalidData(format!("invalid rename-database request: {e}")),
                &ctx,
            )
            .into_response();
        }
    };

    // both names are registry keys and directory names, so both are folded
    let db_name = normalize_db_name(&db_name);
    let new_name = normalize_db_name(&req.name);

    if let Err(e) = validate_db_name(&new_name) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    if new_name == db_name {
        return HttpError::from_corelamo(
            &CorelamoError::InvalidData(
                "new name is the same as the current name (names are case-insensitive)".to_owned(),
            ),
            &ctx,
        )
        .into_response();
    }

    let log = slog_scope::logger().new(o!("component" => "handlers"));

    let slot = match state.databases.get(&db_name) {
        Ok(slot) => slot,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    // one lifecycle operation per database; released on every return path
    let _gate = slot.3.write().await;

    let manager = match slot.manager() {
        Ok(manager) => manager,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    if manager.any_running() {
        return HttpError::from_corelamo(
            &CorelamoError::Conflict(format!(
                "database '{db_name}' must be stopped before renaming; call stop-database first"
            )),
            &ctx,
        )
        .into_response();
    }

    // Claim the new name before anything is shut down: this refuses a name another slot
    // holds and a directory that only exists on disk, and the claimed slot is what makes a
    // concurrent create for the same name fail instead of racing this rename.
    let new_slot = match state.databases.reserve(&new_name) {
        Ok(reserved) => reserved,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    slot.set_state(SlotState::Renaming);

    // flush + close; by &self, so on failure the old slot keeps its manager
    let db = Arc::clone(&manager);
    let shut = tokio::task::spawn_blocking(move || db.shutdown()).await;
    let shut_err = match shut {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(CorelamoError::Internal(format!(
            "failed to shut down '{db_name}' before renaming: {e}"
        ))),
        Err(e) => Some(CorelamoError::Internal(format!(
            "shutdown task panicked: {e}"
        ))),
    };
    if let Some(e) = shut_err {
        state.databases.remove(&new_name);
        slot.set_state(SlotState::Live);
        error!(log, "rename-database failed"; "old_name" => %db_name, "new_name" => %new_name, "error" => %e);
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    // Move the directory, then reopen it. `false` means "do not boot": the database has to
    // still be stopped when it is handed back, and load() honours that.
    let old_path = slot.1.clone();
    let new_path = new_slot.1.clone();
    let (old_task, new_task) = (old_path.clone(), new_path.clone());
    let (old_label, new_label) = (db_name.clone(), new_name.clone());

    let result = tokio::task::spawn_blocking(
        move || -> Result<ShardManager, CorelamoError> {
            std::fs
                ::rename(&old_task, &new_task)
                .map_err(|e| {
                    CorelamoError::Internal(
                        format!("failed to rename '{old_label}' to '{new_label}' on disk: {e}")
                    )
                })?;
            ShardManager::load(
                new_task.clone(),
                false,
                crate::corelamo_settings::synonym_registry(),
                crate::corelamo_settings::model_registry()
            ).map_err(|e| {
                // it moved but does not open: move it back so the old name keeps working
                let rolled_back = std::fs::rename(&new_task, &old_task).is_ok();
                CorelamoError::Internal(
                    if rolled_back {
                        format!(
                            "renamed on disk but failed to reopen '{new_label}': {e}; the rename was rolled back"
                        )
                    } else {
                        format!(
                            "renamed on disk but failed to reopen '{new_label}': {e}, and rolling back \
                     failed; the data is at its new path and will be picked up on the next server restart"
                        )
                    }
                )
            })
        }
    ).await;

    match result {
        Ok(Ok(reopened)) => {
            let reopened = Arc::new(reopened);
            reopened.start_backup_scheduler();
            // the new name is live before the old slot goes away, so the database is never
            // absent from the registry
            new_slot.set_live(Arc::clone(&reopened));
            state.databases.remove(&db_name);
            info!(log, "database renamed"; "old_name" => %db_name, "new_name" => %new_name);
            HttpOk::new(
                format!("database '{db_name}' renamed to '{new_name}'"),
                &ctx,
            )
            .into_response()
        }
        Ok(Err(e)) => {
            state.databases.remove(&new_name);
            if old_path.exists() && !new_path.exists() {
                // the rename (or its rollback) left the directory at the old path, so the
                // slot keeps its stopped manager
                slot.set_state(SlotState::Live);
            } else {
                state.databases.remove(&db_name);
            }
            error!(log, "rename-database failed"; "old_name" => %db_name, "new_name" => %new_name, "error" => %e);
            HttpError::from_corelamo(&e, &ctx).into_response()
        }
        Err(e) => {
            state.databases.remove(&new_name);
            if old_path.exists() && !new_path.exists() {
                slot.set_state(SlotState::Live);
            } else {
                state.databases.remove(&db_name);
            }
            error!(log, "rename-database task panicked"; "old_name" => %db_name, "new_name" => %new_name, "error" => %e);
            HttpError::from_corelamo(
                &CorelamoError::Internal(format!("rename task panicked: {e}")),
                &ctx,
            )
            .into_response()
        }
    }
}

#[timed(database_lifecycle)]
pub(crate) async fn start_database_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::StartDB) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_write(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    match handle.start().await {
        Ok(()) => HttpOk::new(format!("database '{db_name}' started"), &ctx).into_response(),
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}

#[timed(database_lifecycle)]
pub(crate) async fn stop_database_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::StopDB) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_write(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    match handle.stop().await {
        Ok(()) => HttpOk::new(format!("database '{db_name}' stopped"), &ctx).into_response(),
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}

#[timed(database_lifecycle)]
pub(crate) async fn restart_database_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::RestartDB) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_write(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    match handle.restart().await {
        Ok(()) => {
            HttpOk::new(format!("database '{db_name}' succesfully restarted"), &ctx).into_response()
        }
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}

#[timed(database_lifecycle)]
pub(crate) async fn clear_database_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::ClearDB) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_write(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    match handle.clear_all().await {
        Ok(()) => HttpOk::new(
            format!("database: {db_name}, is cleared of data and index"),
            &ctx,
        )
        .into_response(),

        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}
#[timed(database_lifecycle)]
pub(crate) async fn check_database_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::RepairDatabase) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let slot = match state.databases.get(&db_name) {
        Ok(slot) => slot,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let _gate = slot.write().await; // nothing starts or stops while we read the files

    match slot.state() {
        SlotState::NeedsRepair => {}
        SlotState::Live => {
            let running = slot.manager().is_ok_and(|manager| manager.any_running());
            if running {
                return HttpError::from_corelamo(
                    &CorelamoError::Conflict(format!(
                        "database '{db_name}' is running; stop it before checking"
                    )),
                    &ctx,
                )
                .into_response();
            }
        }
        SlotState::Creating | SlotState::Deleting | SlotState::Renaming => {
            return HttpError::from_corelamo(
                &CorelamoError::Conflict(format!("database '{db_name}' is busy")),
                &ctx,
            )
            .into_response();
        }
    }

    let database_root = slot.1.clone();
    let report = tokio::task::spawn_blocking(move || {
        core_core::repair::check::check_database(&database_root)
            .iter()
            .map(|problem| {
                json!({ "problem": problem.describe(), "repairable": problem.repairable() })
            })
            .collect::<Vec<_>>()
    })
    .await;

    match report {
        Ok(problems) if problems.is_empty() => HttpOk::with_data(
            "no problems found".to_owned(),
            json!({ "problems": [] }),
            &ctx,
        )
        .into_response(),
        Ok(problems) => HttpOk::with_data(
            format!("{} problem(s) found", problems.len()),
            json!({ "problems": problems }),
            &ctx,
        )
        .into_response(),
        Err(e) => HttpError::from_corelamo(
            &CorelamoError::Internal(format!("check task panicked: {e}")),
            &ctx,
        )
        .into_response(),
    }
}
#[timed(database_lifecycle)]
pub(crate) async fn repair_database_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::RepairDatabase) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let slot = match state.databases.get(&db_name) {
        Ok(slot) => slot,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let _gate = slot.write().await;

    // a stopped live database still owns its shard threads: shut them down first
    let state_before_repair = slot.state();
    match state_before_repair {
        SlotState::NeedsRepair => {}
        SlotState::Live => {
            let manager = match slot.manager() {
                Ok(manager) => manager,
                Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
            };
            if manager.any_running() {
                return HttpError::from_corelamo(
                    &CorelamoError::Conflict(format!(
                        "database '{db_name}' is running; stop it before repairing"
                    )),
                    &ctx,
                )
                .into_response();
            }
            let shutdown = tokio::task::spawn_blocking(move || manager.shutdown()).await;
            if !matches!(shutdown, Ok(Ok(()))) {
                return HttpError::from_corelamo(
                    &CorelamoError::Internal(format!("could not release '{db_name}' for repair")),
                    &ctx,
                )
                .into_response();
            }
        }
        SlotState::Creating | SlotState::Deleting | SlotState::Renaming => {
            return HttpError::from_corelamo(
                &CorelamoError::Conflict(format!("database '{db_name}' is busy")),
                &ctx,
            )
            .into_response();
        }
    }

    let database_root = slot.1.clone();
    let repaired = tokio::task::spawn_blocking(
        move || -> Result<(ShardManager, Vec<String>, usize), String> {
            let mut actions = core_core::repair::fix::repair_database_files(&database_root)?;
            let shards_rebuilt =
                core_core::repair::fix::move_broken_indexes_aside(&database_root, &mut actions)?;
            let manager = ShardManager::load(
                database_root,
                true,
                crate::corelamo_settings::synonym_registry(),
                crate::corelamo_settings::model_registry(),
            )
            .map_err(|e| format!("database still does not load after repair: {e}"))?;
            let descriptions = actions.into_iter().map(|action| action.0).collect();
            Ok((manager, descriptions, shards_rebuilt))
        },
    )
    .await;

    let (manager, actions, shards_rebuilt) = match repaired {
        Ok(Ok(result)) => result,
        Ok(Err(reason)) => {
            slot.set_needs_repair(reason.clone());
            return HttpError::from_corelamo(&CorelamoError::Conflict(reason), &ctx)
                .into_response();
        }
        Err(e) => {
            slot.set_needs_repair(format!("repair task panicked: {e}"));
            return HttpError::from_corelamo(
                &CorelamoError::Internal(format!("repair task panicked: {e}")),
                &ctx,
            )
            .into_response();
        }
    };

    let manager = Arc::new(manager);
    if shards_rebuilt > 0
        && let Err(e) = manager.reindex()
    {
        slot.set_live(Arc::clone(&manager));
        return HttpError::from_corelamo(
            &CorelamoError::Internal(format!("repaired, but the rebuild did not start: {e}")),
            &ctx,
        )
        .into_response();
    }
    manager.start_backup_scheduler();
    slot.set_live(manager);

    HttpOk::with_data(
        format!("database '{db_name}' repaired; {shards_rebuilt} shard index(es) rebuilding"),
        json!({ "actions": actions, "shards_rebuilding": shards_rebuilt }),
        &ctx,
    )
    .into_response()
}
