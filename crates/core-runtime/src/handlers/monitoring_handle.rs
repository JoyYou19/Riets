//! Status, metrics, logs, timings and disk usage.

use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use core_auth::{Permission, Principal};
use core_protocol::command_response_definitions::{Command, GetLogsRequest, TimingsRequest};
use core_protocol::errors::CorelamoError;
use core_timing::timed;
use simd_json::json;

use super::check_permission;
use crate::AppState;
use crate::database_helpers::compute_disk_usage;
use crate::database_manager::SlotState;
use crate::http_response::{HttpError, HttpOk, millis_precise};
use crate::middleware::RequestContext;

pub(crate) async fn stats_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Status) {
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

    // atomics only: this never queues behind an fsync or a reindex commit
    let statistics = handle.stats();
    let indexing = &statistics.indexing;
    let reindexing = &statistics.reindexing;
    let metrics = &statistics.metrics;
    let backup = &statistics.backup;
    let background = &statistics.background;
    HttpOk::with_data(
        format!("stats for '{db_name}'"),
        json!({
            "background_compaction_enabled": statistics.background_compaction_enabled,
            "shard_count": statistics.shard_count,
            "metrics": {
                "average_search_ms": metrics.average_search_time().map(millis_precise),
                "search_p50_ms": metrics.search_percentile(500).map(millis_precise),
                "search_p95_ms": metrics.search_percentile(950).map(millis_precise),
                "search_p99_ms": metrics.search_percentile(990).map(millis_precise),
                "indexing_requests": metrics.indexing_requests,
                "indexing_errors": metrics.indexing_errors,
                "average_indexing_ms": metrics.average_indexing_time().map(millis_precise),
                "indexing_p50_ms": metrics.indexing_percentile(500).map(millis_precise),
                "indexing_p95_ms": metrics.indexing_percentile(950).map(millis_precise),
                "indexing_p99_ms": metrics.indexing_percentile(990).map(millis_precise),
                "reindex_requests": metrics.reindex_requests,
                "reindex_errors": metrics.reindex_errors,
            },
            "indexed": {
                "documents": statistics.document_count,
                "deleted": indexing.total_documents_deleted,
                "segments": statistics.segment_count,
            },
            "reindexing": {
                "status": reindexing.status,
                "progress": reindexing.progress,
                "documents_indexed": reindexing.documents_indexed,
                "eta_seconds": reindexing.eta_seconds,
            },
                "background": {
                "shards_compacting": background.shards_compacting,
                "shards_embedding": background.shards_embedding,
                "compactions_completed": indexing.compactions_completed,
                "compaction_failures": background.compaction_failures,
                "last_compaction_ms": background.last_compaction_ms,
                "embedding": {
                    "status": background.embedding.status.as_str(),
                    "progress": background.embedding.progress,
                    "vectors_total": background.embedding.vectors_total,
                    "vectors_done": background.embedding.vectors_done,
                    "docs_per_second": background.embedding.docs_per_second,
                    "eta_seconds": background.embedding.eta_seconds,
                    "error": background.embedding.error,
                },
            },
            "backup": {
            "status": backup.status,
            "progress_percent": backup.progress_percent,
            "mb_done": backup.mb_done,
            "mb_total": backup.mb_total,
            "eta_seconds": backup.eta_seconds,
            "restoring": statistics.restoring,
            }
        }),
        &ctx,
    )
    .into_response()
}

/// `GET /api/metrics`: every live database's counters in the Prometheus text format.
#[allow(unused_must_use)]
pub(crate) async fn prometheus_metrics_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Status) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let slots = state.databases.list();
    let text = tokio::task::spawn_blocking(move || {
        use std::fmt::Write as _;
        let mut out = String::new();
        for (name, kind) in [
            ("corelamo_documents", "gauge"),
            ("corelamo_segments", "gauge"),
            ("corelamo_search_requests_total", "counter"),
            ("corelamo_search_errors_total", "counter"),
            ("corelamo_indexing_requests_total", "counter"),
            ("corelamo_indexing_errors_total", "counter"),
            ("corelamo_search_seconds", "histogram"),
            ("corelamo_indexing_seconds", "histogram"),
        ] {
            writeln!(out, "# TYPE {name} {kind}");
        }
        for slot in slots {
            if slot.state() != SlotState::Live {
                continue;
            }
            let Ok(manager) = slot.manager() else {
                continue;
            };
            let metrics_stats = manager.stats();
            let m = &metrics_stats.metrics;
            let db = slot.0.replace('\\', "\\\\").replace('"', "\\\"");
            writeln!(
                out,
                "corelamo_documents{{db=\"{db}\"}} {}",
                metrics_stats.document_count
            );
            writeln!(
                out,
                "corelamo_segments{{db=\"{db}\"}} {}",
                metrics_stats.segment_count
            );
            writeln!(
                out,
                "corelamo_search_requests_total{{db=\"{db}\"}} {}",
                m.search_requests
            );
            writeln!(
                out,
                "corelamo_search_errors_total{{db=\"{db}\"}} {}",
                m.search_errors
            );
            writeln!(
                out,
                "corelamo_indexing_requests_total{{db=\"{db}\"}} {}",
                m.indexing_requests
            );
            writeln!(
                out,
                "corelamo_indexing_errors_total{{db=\"{db}\"}} {}",
                m.indexing_errors
            );
            write_histogram(
                &mut out,
                "corelamo_search_seconds",
                &db,
                &m.search_latency,
                m.search_total_time,
            );
            write_histogram(
                &mut out,
                "corelamo_indexing_seconds",
                &db,
                &m.indexing_latency,
                m.indexing_total_time,
            );
        }
        out
    })
    .await;

    match text {
        Ok(text) => HttpOk::raw(StatusCode::OK, "text/plain; version=0.0.4", text, &ctx),
        Err(e) => HttpError::from_corelamo(
            &CorelamoError::Internal(format!("metrics task panicked: {e}")),
            &ctx,
        )
        .into_response(),
    }
}

/// One histogram in the Prometheus text format: cumulative `le` buckets, `+Inf`, sum, count.
#[allow(unused_must_use)]
fn write_histogram(
    out: &mut String,
    name: &str,
    db: &str,
    counts: &[u64],
    sum: std::time::Duration,
) {
    use std::fmt::Write as _;
    let mut cumulative = 0u64;
    for (i, &count) in counts.iter().enumerate() {
        cumulative += count;
        let le = core_core::metrics::bucket_upper_bound(i).as_secs_f64();
        writeln!(out, "{name}_bucket{{db=\"{db}\",le=\"{le}\"}} {cumulative}");
    }
    writeln!(out, "{name}_bucket{{db=\"{db}\",le=\"+Inf\"}} {cumulative}");
    writeln!(out, "{name}_sum{{db=\"{db}\"}} {}", sum.as_secs_f64());
    writeln!(out, "{name}_count{{db=\"{db}\"}} {cumulative}");
}

//needs to become configurable
const DEFAULT_LOG_LINES: usize = 10_000;

const MAX_LOG_LINES: usize = 200_000;

pub(crate) async fn get_logs_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::GetLogs) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let (date, max_lines) = if body.trim().is_empty() {
        (None, DEFAULT_LOG_LINES)
    } else {
        let mut buf = body.trim().as_bytes().to_vec();
        match simd_json::from_slice::<GetLogsRequest>(&mut buf) {
            Ok(req) => (
                req.date,
                req.max_lines
                    .unwrap_or(DEFAULT_LOG_LINES)
                    .clamp(1, MAX_LOG_LINES),
            ),
            Err(e) => {
                return HttpError::from_corelamo(
                    &CorelamoError::InvalidData(format!("invalid get-logs request: {e}")),
                    &ctx,
                )
                .into_response();
            }
        }
    };

    // file reads go to the blocking pool, not an async runtime thread
    let manager = Arc::clone(&handle);
    match tokio::task::spawn_blocking(move || manager.get_logs(date.as_ref(), max_lines)).await {
        Ok(Ok(text)) => HttpOk::raw(StatusCode::OK, "text/plain", text, &ctx),
        Ok(Err(e)) => HttpError::from_corelamo(&e, &ctx).into_response(),
        Err(e) => HttpError::from_corelamo(
            &CorelamoError::Internal(format!("get-logs task panicked: {e}")),
            &ctx,
        )
        .into_response(),
    }
}

pub(crate) async fn clear_logs_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::ClearLogs) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (handle, _gate) = match state.db_read(&db_name).await {
        Ok(x) => x,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    let manager = Arc::clone(&handle);
    match tokio::task::spawn_blocking(move || manager.clear_logs()).await {
        Ok(Ok(())) => HttpOk::new(format!("Deleted logs for {db_name}"), &ctx).into_response(),
        Ok(Err(e)) => HttpError::from_corelamo(&e, &ctx).into_response(),
        Err(e) => HttpError::from_corelamo(
            &CorelamoError::Internal(format!("clear-logs task panicked: {e}")),
            &ctx,
        )
        .into_response(),
    }
}

pub(crate) async fn timings_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Status) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let (categories, file) = if body.trim().is_empty() {
        (None, None)
    } else {
        match TimingsRequest::parse(body.trim(), ctx.format) {
            Ok(req) => (req.categories, req.file),
            Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
        }
    };

    let categories = categories.unwrap_or_default();
    let report = core_timing::report_filtered(&categories, file.as_deref());

    HttpOk::raw(StatusCode::OK, "text/plain", report, &ctx)
}

#[timed(disk_usage)]
pub(crate) async fn disk_usage_handler(
    State(state): State<AppState>,
    Path(db_name): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, &Permission::Status) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let slot = match state.databases.get(&db_name) {
        Ok(slot) => slot,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };

    // a delete or rename moves this directory out from under the walk
    let _gate = slot.read().await;

    // the slot knows the real directory, which keeps whatever case it was created with
    let db_root = slot.1.clone();
    let name_for_task = slot.0.clone();

    let result =
        tokio::task::spawn_blocking(move || compute_disk_usage(&db_root, &name_for_task)).await;

    let usage = match result {
        Ok(Ok(u)) => u,
        Ok(Err(e)) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::Internal(format!("disk usage task panicked: {e}")),
                &ctx,
            )
            .into_response();
        }
    };

    HttpOk::with_data(format!("disk usage for '{db_name}'"), usage, &ctx).into_response()
}
