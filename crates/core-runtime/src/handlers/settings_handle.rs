//! Policy, config, dictionary, reindexing and embedding models.

use std::collections::HashMap;

use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use core_auth::{Permission, Principal};
use core_core::DatabaseOptions;
use core_protocol::errors::CorelamoError;
use core_query::dictionary::DictionaryDocument;
use core_timing::timed;
use serde::Serialize;
use slog::{error, info};

use super::{check_permission, require_body};
use crate::http_response::{HttpError, HttpOk};
use crate::middleware::RequestContext;
use crate::{AppState, doc_parser};

pub(crate) async fn get_policy_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::GetPolicy) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };
    let policy = handle.policy();

    match doc_parser::serialize_policy(&policy) {
        Ok(output) => HttpOk::raw(StatusCode::OK, "application/json", output, &ctx),
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}

pub(crate) async fn set_policy_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::SetPolicy) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let body = match require_body(body) {
        Ok(b) => b,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let policy = match doc_parser::parse_policy(&body) {
        Ok(p) => p,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let (handle, _gate) = match state.db_write(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    match handle.set_policy_all(policy, principal.id.0.clone()).await {
        Ok(Some(warning)) => {
            HttpOk::new(format!("policy updated for '{db_name}' — {warning}"), &ctx).into_response()
        }
        Ok(None) => HttpOk::new(format!("policy updated for '{db_name}'"), &ctx).into_response(),
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}

pub(crate) async fn get_config_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::GetConfig) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let options = handle.options();

    match toml::to_string_pretty(&options) {
        Ok(output) => HttpOk::raw(StatusCode::OK, "application/toml", output, &ctx),
        Err(e) => HttpError::from_corelamo(&CorelamoError::from(e), &ctx).into_response(),
    }
}

pub(crate) async fn set_config_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::SetConfig) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let body = match require_body(body) {
        Ok(b) => b,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    //parse first - TOML parsing needs no database
    let options: DatabaseOptions = match toml::from_str(&body) {
        Ok(o) => o,
        Err(e) => {
            return HttpError::from_corelamo(&CorelamoError::from(e), &ctx).into_response();
        }
    };

    let (handle, _gate) = match state.db_write(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    match handle
        .set_options_all(options, principal.id.0.clone())
        .await
    {
        Ok(()) => HttpOk::new(format!("config updated for '{db_name}'"), &ctx).into_response(),
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}

pub(crate) async fn get_dictionary_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::GetConfig) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    HttpOk::raw(
        StatusCode::OK,
        "application/toml",
        handle.dictionary_text(),
        &ctx,
    )
}

pub(crate) async fn set_dictionary_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::SetConfig) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    //parse first: a TOML error needs no database
    let document = match DictionaryDocument::parse(&db_name, &body) {
        Ok(d) => d,
        Err(e) => {
            return HttpError::from_corelamo(&CorelamoError::from(e), &ctx).into_response();
        }
    };

    let (handle, _gate) = match state.db_write(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    match handle.set_dictionary(document).await {
        Ok(()) => HttpOk::new(format!("dictionary updated for '{db_name}'"), &ctx).into_response(),
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}

pub(crate) async fn reset_dictionary_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::SetConfig) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let (handle, _gate) = match state.db_write(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    match handle.reload_dictionary().await {
        Ok(()) => HttpOk::new(format!("dictionary reloaded for '{db_name}'"), &ctx).into_response(),
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}

#[timed(reindex)]
pub(crate) async fn reindex_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Reindex) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_write(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    if !handle.all_running() {
        return HttpError::from_corelamo(
            &CorelamoError::DatabaseNotRunning(format!("database {db_name} is not running")),
            &ctx,
        )
        .into_response();
    }

    let name_for_db = db_name.clone();
    let value = ctx.clone();
    let log = slog_scope::logger();

    let result = match tokio::task::spawn_blocking(move || handle.reindex()).await {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::Internal(format!("reindex task panicked: {e}")),
                &value,
            )
            .into_response();
        }
    };

    match result {
        Ok(()) => {
            info!(log, "reindex prep finished, background reindexing started"; "db" => %name_for_db);
            HttpOk::new("reindex started, poll /status for progress", &value).into_response()
        }
        Err(e) => {
            error!(log, "reindex failed to start"; "db" => %name_for_db, "error" => %e);
            HttpError::from_corelamo(&e, &value).into_response()
        }
    }
}

#[timed(reindex)]
pub(crate) async fn abort_reindex_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Reindex) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_write(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let message = if handle.abort_reindex() {
        format!("reindex is stopping for '{db_name}'")
    } else {
        format!("no reindex is running for '{db_name}'")
    };
    HttpOk::new(message, &ctx).into_response()
}

#[derive(Serialize)]
struct EmbeddingModelInfo {
    id: &'static str,
    dims: usize,
    /// The server's configured model (`embedding-model`); used by every database.
    default: bool,
    /// Already in memory; the first request to an unloaded model loads it.
    loaded: bool,
}

#[derive(Serialize)]
struct ListModelsResponse {
    models: Vec<EmbeddingModelInfo>,
}

pub(crate) async fn list_models_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::ListModels) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let registry = crate::corelamo_settings::model_registry();
    let default_id = registry.default_model().id;
    let loaded = registry.loaded_model_ids();

    let models = core_embed::MODELS
        .iter()
        .map(|spec| EmbeddingModelInfo {
            id: spec.id,
            dims: spec.dims,
            default: spec.id == default_id,
            loaded: loaded.contains(&spec.id),
        })
        .collect();

    HttpOk::with_data(
        "Embedding models".to_owned(),
        ListModelsResponse { models },
        &ctx,
    )
    .into_response()
}
pub(crate) async fn get_server_settings_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::GetServerSettings) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    match crate::corelamo_settings::server_settings() {
        Ok(settings) => HttpOk::with_data("Server settings", settings, &ctx).into_response(),
        Err(e) => {
            HttpError::from_corelamo(&CorelamoError::Internal(e.to_string()), &ctx).into_response()
        }
    }
}

pub(crate) async fn set_server_settings_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::SetServerSettings) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let body = match require_body(body) {
        Ok(b) => b,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let changes: HashMap<String, String> = match serde_json::from_str(&body) {
        Ok(changes) => changes,
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::InvalidData(format!("invalid settings: {e}")),
                &ctx,
            )
            .into_response();
        }
    };

    let changed_keys = changes.keys().cloned().collect::<Vec<_>>().join(", ");
    let result = tokio::task::spawn_blocking(move || {
        crate::corelamo_settings::change_server_settings(changes)
    })
    .await
    .unwrap_or_else(|e| {
        Err(CorelamoError::Internal(format!(
            "saving the settings failed: {e}"
        )))
    });
    match result {
        Ok(()) => {
            let log = slog_scope::logger();
            info!(log, "server settings saved";
                "keys" => %changed_keys, "user" => %principal.id.0);
            HttpOk::new("settings saved, restart Corelamo to use them", &ctx).into_response()
        }
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}
