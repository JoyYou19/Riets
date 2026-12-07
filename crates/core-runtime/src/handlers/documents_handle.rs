//! Writing and reading documents.

use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use core_auth::{Permission, Principal};
use core_protocol::command_response_definitions::{
    AnalyzeRequest, Command, DocumentIds, LookupCommand, PartialReplaceCommand, RetrieveResponse,
};
use core_protocol::errors::CorelamoError;
use core_timing::timed;
use simd_json::owned::Object;
use simd_json::{OwnedValue, json};

use super::{check_permission, require_body};
use crate::http_response::{BatchOutcome, HttpError, HttpOk};
use crate::middleware::RequestContext;
use crate::{AppState, doc_parser};

#[timed(inserting)]
pub(crate) async fn insert_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Insert) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let body = match require_body(body) {
        Ok(b) => b,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let (handle, _gate) = match state.db_read(&db_name).await {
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

    let policy = handle.policy();

    let format = ctx.format;
    let parsed =
        tokio::task::spawn_blocking(move || doc_parser::parse_documents(body, format, &policy))
            .await;

    let parsed_batch = match parsed {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::Internal(format!("parse task panicked: {e}")),
                &ctx,
            )
            .into_response();
        }
    };

    let doc_indices = parsed_batch.indices;
    let parse_failures = parsed_batch.failures;

    let report = match handle
        .insert(parsed_batch.docs, principal.id.0.clone())
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };
    let mut outcome = BatchOutcome::new("inserted", StatusCode::CONFLICT);
    outcome.succeed_many(report.inserted);
    outcome.fail_many(parse_failures);

    // storage indexes into the parsed vec; map back to the client's input array
    for mut failure in report.failures {
        failure.index = failure.index.and_then(|i| doc_indices.get(i).copied());
        outcome.fail_doc(failure);
    }

    let title = format!(
        "inserted {} into '{db_name}', {} failed",
        outcome.succeeded_count(),
        outcome.failed_count()
    );
    outcome
        .into_ok(StatusCode::OK, title, &db_name, &ctx)
        .into_response()
}

#[timed(modifying_documents)]
pub(crate) async fn upsert_document_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Upsert) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let body = match require_body(body) {
        Ok(b) => b.clone(),
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let (handle, _gate) = match state.db_read(&db_name).await {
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

    let policy = handle.policy();
    let format = ctx.format;
    let parsed =
        tokio::task::spawn_blocking(move || doc_parser::parse_documents(body, format, &policy))
            .await;

    let outcome = match parsed {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::Internal(format!("parse task panicked: {e}")),
                &ctx,
            )
            .into_response();
        }
    };

    let doc_indices = outcome.indices;
    let parse_failures = outcome.failures;

    let manager = Arc::clone(&handle);
    let report = match manager.upsert(outcome.docs, principal.id.0.clone()).await {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::Internal(format!("upsert task panicked: {e}")),
                &ctx,
            )
            .into_response();
        }
    };

    let mut outcome = BatchOutcome::new("upserted", StatusCode::CONFLICT);
    outcome.succeed_many(report.inserted);
    outcome.fail_many(parse_failures);

    for mut failure in report.failures {
        failure.index = failure.index.and_then(|i| doc_indices.get(i).copied());
        outcome.fail_doc(failure);
    }

    let title = format!(
        "upserted {} document(s) into '{db_name}', {} failed",
        outcome.succeeded_count(),
        outcome.failed_count()
    );
    outcome
        .into_ok(StatusCode::OK, title, &db_name, &ctx)
        .into_response()
}

#[timed(modifying_documents)]
pub(crate) async fn replace_document_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Replace) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let body = match require_body(body) {
        Ok(b) => b.clone(),
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let (handle, _gate) = match state.db_read(&db_name).await {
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

    let policy = handle.policy();
    let format = ctx.format;
    let parsed =
        tokio::task::spawn_blocking(move || doc_parser::parse_documents(body, format, &policy))
            .await;

    let parsed_batch = match parsed {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::Internal(format!("parse task panicked: {e}")),
                &ctx,
            )
            .into_response();
        }
    };

    let doc_indices = parsed_batch.indices;
    let parse_failures = parsed_batch.failures;

    let manager = Arc::clone(&handle);
    let report = match manager
        .replace(parsed_batch.docs, principal.id.0.clone())
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::Internal(format!("replace task panicked: {e}")),
                &ctx,
            )
            .into_response();
        }
    };

    let mut outcome = BatchOutcome::new("replaced", StatusCode::NOT_FOUND);
    outcome.succeed_many(report.replaced);
    outcome.fail_many(parse_failures);

    for mut failure in report.failures {
        failure.index = failure.index.and_then(|i| doc_indices.get(i).copied());
        outcome.fail_doc(failure);
    }

    let title = format!(
        "replaced {} in '{db_name}', {} failed",
        outcome.succeeded_count(),
        outcome.failed_count()
    );
    outcome
        .into_ok(StatusCode::OK, title, &db_name, &ctx)
        .into_response()
}

#[timed(modifying_documents)]
pub(crate) async fn partial_replace_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Replace) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let body = match require_body(body) {
        Ok(b) => b.clone(),
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let command = match PartialReplaceCommand::parse(&body, ctx.format) {
        Ok(cmd) => cmd,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let (handle, _gate) = match state.db_read(&db_name).await {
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

    let items: Vec<(String, OwnedValue)> = command
        .items
        .into_iter()
        .map(|item| (item.id, item.patch))
        .collect();

    if items.is_empty() {
        return HttpError::from_corelamo(
            &CorelamoError::InvalidData("no documents to partially replace".into()),
            &ctx,
        )
        .into_response();
    }

    let report = match handle.partial_replace(items, principal.id.0.clone()).await {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let mut outcome = BatchOutcome::new("partially replaced", StatusCode::NOT_FOUND);
    outcome.succeed_many(report.replaced);
    outcome.fail_many(report.failures);

    let title = format!(
        "partially replaced {} document(s) in '{db_name}', {} failed",
        outcome.succeeded_count(),
        outcome.failed_count()
    );
    outcome
        .into_ok(StatusCode::OK, title, &db_name, &ctx)
        .into_response()
}

#[timed(modifying_documents)]
pub(crate) async fn delete_document_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Delete) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let body = match require_body(body) {
        Ok(b) => b.clone(),
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let command = match DocumentIds::parse(&body, ctx.format) {
        Ok(cmd) => cmd,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let (handle, _gate) = match state.db_read(&db_name).await {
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

    let manager = Arc::clone(&handle);
    let ids = command.ids;

    let report = match manager.delete(ids, principal.id.0.clone()).await {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::Internal(format!("delete task panicked: {e}")),
                &ctx,
            )
            .into_response();
        }
    };

    let mut outcome = BatchOutcome::new("deleted", StatusCode::NOT_FOUND);
    outcome.succeed_many(report.deleted);
    outcome.fail_many(report.failures);

    let title = format!(
        "deleted {} document(s) from '{db_name}', {} not found",
        outcome.succeeded_count(),
        outcome.failed_count()
    );

    outcome
        .into_ok(StatusCode::OK, title, &db_name, &ctx)
        .into_response()
}

#[timed(retrieve_opps)]
pub(crate) async fn retrieve_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Retrieve) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let body = match require_body(body) {
        Ok(b) => b.clone(),
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let command = match DocumentIds::parse(&body, ctx.format) {
        Ok(cmd) => cmd,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let (handle, _gate) = match state.db_read(&db_name).await {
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

    let manager = Arc::clone(&handle);
    let ids = command.ids;
    let results = match manager.retrieve(ids).await {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let mut docs = Vec::new();
    let mut not_found_ids: Vec<String> = Vec::new();

    for (id, doc) in results {
        match doc {
            Some(d) => docs.push(d),
            None => not_found_ids.push(id),
        }
    }

    let (documents, skipped_ids) = doc_parser::convert_from_storage(&docs, ctx.format);

    let title = if skipped_ids.is_empty() {
        format!("retrieved {} document(s)", documents.len())
    } else {
        format!(
            "retrieved {} document(s); {} skipped due to format mismatch",
            documents.len(),
            skipped_ids.len()
        )
    };

    let resp = RetrieveResponse::new(documents, not_found_ids, skipped_ids);

    HttpOk::with_response(title, resp, &ctx).into_response()
}

#[timed(retrieve_opps)]
pub(crate) async fn lookup_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Lookup) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_read(&db_name).await {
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

    let command = match LookupCommand::parse(&body, ctx.format) {
        Ok(cmd) => cmd,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let result = handle.lookup(&command).await;

    let resp = match result {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let hit_count = resp.docs.len();
    HttpOk::with_response(format!("looked up {hit_count} document(s)"), resp, &ctx).into_response()
}

#[timed(retrieve_opps)]
pub(crate) async fn analyze_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::AnalyzeDoc) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let body = match require_body(body) {
        Ok(b) => b,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };
    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };
    let req: AnalyzeRequest = match serde_json::from_str(&body) {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(&CorelamoError::InvalidData(e.to_string()), &ctx)
                .into_response();
        }
    };
    let full = req.options.full;

    // serde_json envelope -> simd_json value so we reuse insert's validate_leaf
    let docs_str = match serde_json::to_string(&req.docs) {
        Ok(s) => s,
        Err(e) => {
            return HttpError::from_corelamo(&CorelamoError::Internal(e.to_string()), &ctx)
                .into_response();
        }
    };
    let mut buf = docs_str.into_bytes();
    let docs: OwnedValue = match simd_json::to_owned_value(&mut buf) {
        Ok(v) => v,
        Err(e) => {
            return HttpError::from_corelamo(&CorelamoError::from(e), &ctx).into_response();
        }
    };

    let mut results: Vec<serde_json::Value> = Vec::new();
    match docs {
        OwnedValue::Array(items) => {
            for item in items.iter() {
                match handle.analyze_document(item, full) {
                    Ok(a) => results.push(a),
                    Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
                }
            }
        }
        single => match handle.analyze_document(&single, full) {
            Ok(a) => results.push(a),
            Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
        },
    }

    let rescount = results.len();
    let data = if results.len() == 1
        && let Some(one) = results.pop()
    {
        one
    } else {
        serde_json::Value::Array(results)
    };

    HttpOk::with_data(format!("analyzed {rescount} document(s)"), data, &ctx).into_response()
}

pub(crate) async fn get_all_fields_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::AllFields) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let all_fields = handle.all_fields();

    let mut fields_json = Object::new();
    for (xpath, kind) in all_fields.get_fields() {
        fields_json.insert(xpath.clone(), simd_json::json!(kind.label()));
    }
    let fields_json = OwnedValue::Object(fields_json.into());

    HttpOk::with_data(
        format!("{} field(s) for '{db_name}'", all_fields.len()),
        json!({ "fields": fields_json }),
        &ctx,
    )
    .into_response()
}
