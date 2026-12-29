//! Search, spelling suggestions and word statistics.

use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use core_auth::{Permission, Principal};
use core_protocol::command_response_definitions::{
    Command, DidYouMeanRequest, InfoWordsRequest, SearchCommand, SearchResponse,
};
use core_protocol::document_out::DocumentOut;
use core_protocol::errors::CorelamoError;
use core_storage::document_projections::id_path_to_strip;
use core_timing::timed;
use indexmap::IndexMap;
use simd_json::{OwnedValue, json};

use super::{check_permission, require_body};
use crate::AppState;
use crate::http_response::{HttpError, HttpOk};
use crate::middleware::RequestContext;
type Docs = Vec<(String, f32, DocumentOut, IndexMap<String, Vec<String>>)>;
// //TODO: total_hits: xxx kkadu
#[timed(search)]
pub(crate) async fn search_handler(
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

    let body = if body.trim() == "{}" {
        body
    } else {
        match require_body(body) {
            Ok(b) => b,
            Err(e) => {
                return HttpError::from_corelamo(&e, &ctx).into_response();
            }
        }
    };

    let command: SearchCommand = match SearchCommand::parse(&body, ctx.format) {
        Ok(cmd) => cmd,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let query = command.query.clone();
    let start = std::time::Instant::now();
    let manager = Arc::clone(&handle);
    let hits = match manager.search(&command).await {
        Ok(hits) => hits,
        Err(e) => {
            let client_error = matches!(
                e,
                CorelamoError::InvalidData(_)
                    | CorelamoError::PathNotIndexed(_)
                    | CorelamoError::UnsupportedFormat(_)
                    | CorelamoError::NotFound(_)
            );
            handle.record_search(!client_error, start.elapsed());
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    handle.record_search(false, start.elapsed());
    let hit_count = hits.0.len();
    let total_hits = hits.1;

    let policy = handle.policy();
    let strip_id = id_path_to_strip(
        policy.id_field().map(|f| f.name.as_str()),
        command.return_fields.as_ref(),
    )
    .map(String::from);

    let docs: Docs = hits
        .0
        .into_iter()
        .map(|hit| (hit.external_id, hit.score, hit.doc, hit.highlights))
        .collect();
    let hit_ids: Vec<String> = docs.iter().map(|(id, _, _, _)| id.clone()).collect();

    let mut resp = SearchResponse::new(docs, strip_id, total_hits);
    if let Some(expand_spec) = command
        .graph
        .as_ref()
        .and_then(|search_graph| search_graph.expand.as_ref())
    {
        match handle.expand_hits(hit_ids, expand_spec).await {
            Ok((expanded, graph_nodes)) => {
                resp =
                    resp.with_expanded(expanded, expand_spec.with_documents.then_some(graph_nodes));
            }
            Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
        }
    }

    HttpOk::with_response(format!("{hit_count} result(s) for '{query:?}'"), resp, &ctx)
        .into_response()
}

#[timed(search)]
pub(crate) async fn did_you_mean_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::DidYouMean) {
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

    let body = match require_body(body) {
        Ok(b) => b,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let mut buf = body.as_bytes().to_vec();
    let req: DidYouMeanRequest = match simd_json::from_slice(&mut buf) {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::InvalidData(format!("invalid did-you-mean request: {e}")),
                &ctx,
            )
            .into_response();
        }
    };

    let report = match handle.did_you_mean(&req).await {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let found: usize = report.words.iter().map(|w| w.suggestions.len()).sum();

    let suggestions: Vec<OwnedValue> = report
        .words
        .iter()
        .map(|w| {
            json!({
                "word": w.word,
                "suggestions": w.suggestions,
            })
        })
        .collect();

    HttpOk::with_data(
        format!("{found} suggestion(s) for '{}'", report.original),
        json!({
            "original": report.original,
            "corrected": report.corrected,
            "suggestions": suggestions,
        }),
        &ctx,
    )
    .into_response()
}

#[timed(search)]
pub(crate) async fn info_words_handler(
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

    let body = match require_body(body) {
        Ok(b) => b,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };
    let mut buf = body.as_bytes().to_vec();
    let req: InfoWordsRequest = match simd_json::from_slice(&mut buf) {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::InvalidData(format!("invalid info-words request: {e}")),
                &ctx,
            )
            .into_response();
        }
    };

    let info_stats = match handle.info_words(req.words).await {
        Ok(info_stats) => info_stats,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    // info_words_handler
    let results: Vec<OwnedValue> = info_stats
        .iter()
        .map(|s| {
            json!({
                "word": s.word,
                "occurrences": s.occurrences,
                "documents": s.documents,
            })
        })
        .collect();
    HttpOk::with_data(
        format!("info for {} word(s)", results.len()),
        json!({ "words": results }),
        &ctx,
    )
    .into_response()
}
