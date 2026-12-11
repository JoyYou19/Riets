//! The relationship graph: `graph/link`, `graph/unlink` and the graph reads.

use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use core_auth::{Permission, Principal};
use core_protocol::command_response_definitions::{
    Command, GraphEdgesCommand, GraphShortestPathCommand, GraphTraverseCommand, GraphVerifyCommand,
    LinkCommand, UnlinkCommand,
};
use core_protocol::errors::CorelamoError;
use core_timing::timed;

use super::{check_permission, require_body};
use crate::AppState;
use crate::http_response::{BatchOutcome, HttpError, HttpOk};
use crate::middleware::RequestContext;

//GRAPH METHODS
#[timed(modifying_documents)]
pub(crate) async fn link_handler(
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
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let command = match LinkCommand::parse(&body, ctx.format) {
        Ok(command) => command,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    if !handle.all_running() {
        return HttpError::from_corelamo(
            &CorelamoError::DatabaseNotRunning(format!("database {db_name} is not running")),
            &ctx,
        )
        .into_response();
    }
    let report = match handle.link(command.edges).await {
        Ok(report) => report,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let mut outcome = BatchOutcome::new("linked", StatusCode::BAD_REQUEST);
    outcome.succeed_many(report.applied);
    outcome.fail_many(report.failures);
    let title = format!(
        "linked {} edge(s) in '{db_name}', {} failed",
        outcome.succeeded_count(),
        outcome.failed_count()
    );
    outcome
        .into_ok(StatusCode::OK, title, &db_name, &ctx)
        .into_response()
}

#[timed(modifying_documents)]
pub(crate) async fn unlink_handler(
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
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let command = match UnlinkCommand::parse(&body, ctx.format) {
        Ok(command) => command,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    if !handle.all_running() {
        return HttpError::from_corelamo(
            &CorelamoError::DatabaseNotRunning(format!("database {db_name} is not running")),
            &ctx,
        )
        .into_response();
    }
    let report = match handle.unlink(command.edges).await {
        Ok(report) => report,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let mut outcome = BatchOutcome::new("unlinked", StatusCode::NOT_FOUND);
    outcome.succeed_many(report.applied);
    outcome.fail_many(report.failures);
    let title = format!(
        "unlinked {} edge(s) in '{db_name}', {} failed",
        outcome.succeeded_count(),
        outcome.failed_count()
    );
    outcome
        .into_ok(StatusCode::OK, title, &db_name, &ctx)
        .into_response()
}

#[timed(retrieve_opps)]
pub(crate) async fn graph_edges_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Lookup) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let body = match require_body(body) {
        Ok(b) => b.clone(),
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let command = match GraphEdgesCommand::parse(&body, ctx.format) {
        Ok(command) => command,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    if !handle.all_running() {
        return HttpError::from_corelamo(
            &CorelamoError::DatabaseNotRunning(format!("database {db_name} is not running")),
            &ctx,
        )
        .into_response();
    }
    match handle.graph_edges(&command).await {
        Ok(response) => {
            HttpOk::with_response(format!("{} edge(s)", response.edges.len()), response, &ctx)
                .into_response()
        }
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}
#[timed(retrieve_opps)]
pub(crate) async fn graph_traverse_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Lookup) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let body = match require_body(body) {
        Ok(b) => b.clone(),
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let command = match GraphTraverseCommand::parse(&body, ctx.format) {
        Ok(command) => command,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    if !handle.all_running() {
        return HttpError::from_corelamo(
            &CorelamoError::DatabaseNotRunning(format!("database {db_name} is not running")),
            &ctx,
        )
        .into_response();
    }
    match handle.graph_traverse(&command).await {
        Ok(response) => HttpOk::with_response(
            format!("reached {} document(s)", response.reached.len()),
            response,
            &ctx,
        )
        .into_response(),
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}
#[timed(retrieve_opps)]
pub(crate) async fn graph_shortest_path_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Lookup) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let body = match require_body(body) {
        Ok(b) => b.clone(),
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let command = match GraphShortestPathCommand::parse(&body, ctx.format) {
        Ok(command) => command,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    if !handle.all_running() {
        return HttpError::from_corelamo(
            &CorelamoError::DatabaseNotRunning(format!("database {db_name} is not running")),
            &ctx,
        )
        .into_response();
    }
    match handle.graph_shortest_path(&command).await {
        Ok(response) => {
            let title = response.path.as_ref().map_or_else(
                || "no path found".to_owned(),
                |path| format!("path of {} edge(s)", path.len().saturating_sub(1)),
            );
            HttpOk::with_response(title, response, &ctx).into_response()
        }
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}
pub(crate) async fn graph_verify_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    let command = if body.trim().is_empty() {
        GraphVerifyCommand::default()
    } else {
        match GraphVerifyCommand::parse(&body, ctx.format) {
            Ok(command) => command,
            Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
        }
    };
    // checking only reads; repairing rewrites the graph
    let permission = if command.repair {
        Permission::Upsert
    } else {
        Permission::Lookup
    };
    if let Err(e) = check_permission(&state, &principal, &permission) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    if !handle.all_running() {
        return HttpError::from_corelamo(
            &CorelamoError::DatabaseNotRunning(format!("database {db_name} is not running")),
            &ctx,
        )
        .into_response();
    }
    match handle.graph_verify(command.repair).await {
        Ok(response) => {
            let difference_count = response.embedded.missing_from_graph
                + response.embedded.extra_in_graph
                + response.explicit.missing_from_graph
                + response.explicit.extra_in_graph;
            let title = match (difference_count, response.repaired) {
                (0, _) => "graph is consistent".to_owned(),
                (count, true) => format!("{count} difference(s) found, graph rebuilt"),
                (count, false) => format!("{count} difference(s) found"),
            };
            HttpOk::with_response(title, response, &ctx).into_response()
        }
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}
