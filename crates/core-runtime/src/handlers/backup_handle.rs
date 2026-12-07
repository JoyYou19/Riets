//! Backups: full, incremental, list, delete and restore.

use axum::Extension;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use core_auth::{Permission, Principal};
use core_backup::backup::{BackupType, is_valid_backup_id};
use core_protocol::errors::CorelamoError;
use core_timing::timed;
use simd_json::json;
use slog::{error, o};

use super::check_permission;
use crate::AppState;
use crate::http_response::{HttpError, HttpOk};
use crate::middleware::RequestContext;

#[timed(backup)]
pub(crate) async fn backup_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::BackupFull) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    if let Err(e) = handle.try_start_backup() {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    tokio::spawn(async move {
        let _gate = gate;
        let result = handle.backup_full(principal.id.0.clone()).await;
        handle.finish_backup(result.is_ok());
    });

    HttpOk::new(format!("backup started for '{db_name}'"), &ctx).into_response()
}

#[timed(backup)]
pub(crate) async fn backup_incremental_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    let log = slog_scope::logger().new(o!("component" => "handlers"));
    if let Err(e) = check_permission(&state, &principal, &Permission::BackupIncremental) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let backups = match handle.list_backups() {
        Ok(b) => b,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    if !backups.iter().any(|b| b.backup_type == BackupType::Full) {
        return HttpError::from_corelamo(
            &CorelamoError::InvalidData("no full backup exists to base an increment on".into()),
            &ctx,
        )
        .into_response();
    }

    if let Err(e) = handle.try_start_backup() {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let value = db_name.clone();
    tokio::spawn(async move {
        // same as the full backup: the guard has to outlive this request
        let _gate = gate;
        let result = handle.backup_incremental(principal.id.0.clone()).await;
        handle.finish_backup(result.is_ok());
        if let Err(e) = &result {
            error!(log, "incremental backup failed"; "database" => &value, "error" => %e);
        }
    });
    HttpOk::new(format!("incremental backup started for '{db_name}'"), &ctx).into_response()
}

#[timed(backup)]
pub(crate) async fn list_backups_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::ListBackups) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let backups = match handle.list_backups() {
        Ok(b) => b,
        Err(e) => {
            return HttpError::from_corelamo(&CorelamoError::Internal(e.to_string()), &ctx)
                .into_response();
        }
    };

    HttpOk::with_data(
        format!("{} backup(s) for '{db_name}'", backups.len()),
        json!({ "backups": backups }),
        &ctx,
    )
    .into_response()
}

#[timed(backup)]
pub(crate) async fn backup_delete_handler(
    State(state): State<AppState>,
    Path((db_name, backup_id)): Path<(String, String)>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::DeleteBackup) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    if !handle.has_backup(&backup_id) {
        return HttpError::from_corelamo(
            &CorelamoError::NotFound(format!("Backup with id '{backup_id}' does not exist")),
            &ctx,
        )
        .into_response();
    }

    if let Err(e) = handle
        .delete_backup(backup_id.clone(), principal.id.0.clone())
        .await
    {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    HttpOk::new(
        format!("backup '{backup_id}' deleted for '{db_name}'"),
        &ctx,
    )
    .into_response()
}

#[timed(restore)]
pub(crate) async fn backup_restore_handler(
    State(state): State<AppState>,
    Path((db_name, backup_id)): Path<(String, String)>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    let id_for_log = backup_id.clone();
    let name_for_log = db_name.clone();

    if let Err(e) = check_permission(&state, &principal, &Permission::Restore) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_write(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };
    if !is_valid_backup_id(&backup_id) {
        return HttpError::from_corelamo(
            &CorelamoError::InvalidData(format!("invalid backup id '{backup_id}'")),
            &ctx,
        )
        .into_response();
    }

    if !handle.has_backup(&backup_id) {
        return HttpError::from_corelamo(
            &CorelamoError::NotFound(format!("Backup with id '{id_for_log}' does not exist")),
            &ctx,
        )
        .into_response();
    }

    if let Err(e) = handle.try_start_restore() {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let result = handle
        .restore_backup(&backup_id, principal.id.0.clone())
        .await;
    handle.finish_restore(result.is_ok());

    match result {
        Ok(()) => {
            HttpOk::new(format!("restore completed for '{name_for_log}'"), &ctx).into_response()
        }
        Err(e) => HttpError::from_corelamo(
            &CorelamoError::FailedToEx(format!("restore failed for '{name_for_log}': {e}")),
            &ctx,
        )
        .into_response(),
    }
}
