//! HTTP handlers, one file per area. This file holds the helpers every handler uses
//! and re-exports the handlers, so `main.rs` keeps naming them `handlers::…`.

mod aggregate_handler;
mod auth_handle;
mod backup_handle;
mod databases_handle;
mod documents_handle;
mod graph_handle;
mod monitoring_handle;
mod search_handle;
mod settings_handle;

use core_auth::{Permission, Principal};
use core_protocol::errors::CorelamoError;

use crate::AppState;

pub(crate) use aggregate_handler::aggregate_handler;
pub(crate) use auth_handle::{
    create_user_handler, delete_user_handler, list_users_handler, login_handler, logout_handler,
    update_user_password_handler, update_user_roles_handler,
};
pub(crate) use backup_handle::{
    backup_delete_handler, backup_handler, backup_incremental_handler, backup_restore_handler,
    list_backups_handler,
};
pub(crate) use databases_handle::{
    check_database_handler, clear_database_handler, create_database_handler,
    delete_database_handler, list_databases_handler, rename_database_handler,
    repair_database_handler, restart_database_handler, start_database_handler,
    stop_database_handler,
};
pub(crate) use documents_handle::{
    analyze_handler, delete_document_handler, get_all_fields_handler, insert_handler,
    lookup_handler, partial_replace_handler, replace_document_handler, retrieve_handler,
    upsert_document_handler,
};
pub(crate) use graph_handle::{
    graph_edges_handler, graph_shortest_path_handler, graph_traverse_handler, graph_verify_handler,
    link_handler, unlink_handler,
};
pub(crate) use monitoring_handle::{
    clear_logs_handler, disk_usage_handler, get_logs_handler, prometheus_metrics_handler,
    stats_handler, timings_handler,
};
pub(crate) use search_handle::{did_you_mean_handler, info_words_handler, search_handler};
pub(crate) use settings_handle::{
    abort_reindex_handler, get_config_handler, get_dictionary_handler, get_policy_handler,
    get_server_settings_handler, list_models_handler, reindex_handler, reset_dictionary_handler,
    set_config_handler, set_dictionary_handler, set_policy_handler, set_server_settings_handler,
};
/// Deeper JSON than this is refused: the document code is recursive and would overflow.
const MAX_NESTING: usize = 100;

fn is_nested_too_deep(body: &str) -> bool {
    let (mut depth, mut in_string, mut escaped) = (0_usize, false, false);
    for byte in body.bytes() {
        if in_string {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > MAX_NESTING {
                    return true;
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    false
}
fn require_body(body: String) -> Result<String, CorelamoError> {
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return Err(CorelamoError::InvalidData(
            "request body is empty".to_owned(),
        ));
    }
    if is_nested_too_deep(&body) {
        return Err(CorelamoError::InvalidData(format!(
            "request body is nested more than {MAX_NESTING} levels deep"
        )));
    }
    Ok(body)
}

fn check_permission(
    state: &AppState,
    principal: &Principal,
    permission: &Permission,
) -> Result<(), CorelamoError> {
    let auth = state
        .auth
        .read()
        .map_err(|_unavailable| CorelamoError::Internal("auth service unavailable".into()))?;
    auth.check(principal, permission)
}

fn auth_unavailable<T>(_: std::sync::PoisonError<T>) -> CorelamoError {
    CorelamoError::Internal("auth service unavailable".into())
}
