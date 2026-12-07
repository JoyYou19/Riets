//! `/aggregate`.

use axum::Extension;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use core_auth::{Permission, Principal};
use core_protocol::command_response_definitions::{AggregateCommand, Command};

use super::{check_permission, require_body};
use crate::AppState;
use crate::http_response::{HttpError, HttpOk};
use crate::middleware::RequestContext;

pub(crate) async fn aggregate_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Search) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let body = match require_body(body) {
        Ok(b) => b.clone(),
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    let command = match AggregateCommand::parse(&body, ctx.format) {
        Ok(c) => c,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    match handle.aggregate(&command).await {
        Ok(resp) => HttpOk::with_response(format!("{} group(s)", resp.groups.len()), resp, &ctx)
            .into_response(),
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}
