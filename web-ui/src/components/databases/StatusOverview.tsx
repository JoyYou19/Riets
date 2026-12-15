import type { ReactNode } from "react";
import type { DatabaseStatusResponse } from "../../types/database";
import { formatEta, formatMs, formatNumber, fractionToPercent } from "../../utils/format";
import Badge from "../ui/Badge";
import ProgressBar from "../ui/ProgressBar";
import StatCard from "../ui/StatCard";
import { useAbortReindex } from "../../hooks/useDatabases";

type Status = DatabaseStatusResponse["data"];

export default function StatusOverview({ status, name }: { status: Status, name: string }) {
  const { metrics: m, indexed, reindexing, backup, background } = status;

  return (
    <div className="space-y-4">
      <div className="grid grid-cols-2 gap-3 lg:grid-cols-5">
        <StatCard label="Documents" value={formatNumber(indexed.documents)} />
        <StatCard label="Deleted" value={formatNumber(indexed.deleted)} />
        <StatCard label="Segments" value={formatNumber(indexed.segments)} />
        <StatCard label="Compaction" value={status.background_compaction_enabled ? "On" : "Off"} />
        <StatCard label="Shard count" value={formatNumber(status.shard_count)} />
      </div>

      <div className="grid gap-3 md:grid-cols-4">
        <MetricGroup title="Search" avgMs={m.average_search_ms} p50Ms={m.search_p50_ms} p95Ms={m.search_p95_ms} p99Ms={m.search_p99_ms}/>
        <MetricGroup
          title="Indexing"
          requests={m.indexing_requests}
          errors={m.indexing_errors}
          avgMs={m.average_indexing_ms}
          p50Ms={m.indexing_p50_ms} p95Ms={m.indexing_p95_ms} p99Ms={m.indexing_p99_ms}
        />
        <MetricGroup title="Reindex" requests={m.reindex_requests} errors={m.reindex_errors} />
        <div className="rounded-lg border border-gray-200 bg-white px-4 py-3">
          <p className="text-sm font-semibold text-gray-900">Background</p>
          <dl className="mt-2 space-y-1 text-sm">
            <Row label="Shards compacting" value={formatNumber(background.shards_compacting)} />
            <Row label="Shards embedding" value={formatNumber(background.shards_embedding)} />
            <Row label="Compactions completed" value={formatNumber(background.compactions_completed)} />
            <Row label="Compaction failures" value={formatNumber(background.compaction_failures)} />
            <Row label="Last compaction time" value={formatMs(background.last_compaction_ms)} />
          </dl>
        </div>
      </div>

      <div className="grid gap-3 md:grid-cols-3">
        <JobCard
          db_name={name}
          title="Reindexing"
          status={reindexing.status}
          percent={fractionToPercent(reindexing.progress)}
          detail={`${formatNumber(reindexing.documents_indexed)} documents indexed`}
          etaSeconds={reindexing.eta_seconds}
        />
        <JobCard
          title={backup.restoring ? "Restore" : "Backup"}
          status={backup.status}
          percent={Math.round(backup.progress_percent)}
          detail={`${backup.mb_done.toFixed(1)} / ${backup.mb_total.toFixed(1)} MB`}
          etaSeconds={backup.eta_seconds}
        />
        <JobCard
          title="Embedding"
          status={background.embedding.status}
          percent={Math.round(background.embedding.progress)}
          detail={`${background.embedding.vectors_done} / ${background.embedding.vectors_total} vectors, (${background.embedding.docs_per_second ?? 0} docs/sec)` + (background.embedding.error ? `Error: ${background.embedding.error}` : "")}
          etaSeconds={0}//background.embedding.eta_seconds
        />
      </div>
    </div>
  );
}


function MetricGroup({
  title,
  requests,
  errors,
  avgMs,
  p50Ms,
  p95Ms,
  p99Ms
}: {
  title: string;
  requests?: number | null | undefined;
  errors?: number | null | undefined;
  avgMs?: number | null;
  p50Ms?: number | null;
  p95Ms?: number | null;
  p99Ms?: number | null;

}) {
  const errorRate =
    requests != null && requests > 0 && errors != null ? (errors / requests) * 100 : null;
  return (
    <div className="rounded-lg border border-gray-200 bg-white px-4 py-3">
      <p className="text-sm font-semibold text-gray-900">{title}</p>
      <dl className="mt-2 space-y-1 text-sm">
        { title != "Search" && (
            <>
              <Row label="Requests" value={formatNumber(requests)} />
              <Row
                label="Errors"
                value={
                  <span className={errors&&errors > 0 ? "text-red-600" : undefined}>
                    {formatNumber(errors)}
                    {errors != null &&
                      errors > 0 &&
                      errorRate != null &&
                      ` (${errorRate < 0.1 ? "<0.1" : errorRate.toFixed(1)}%)`}
                  </span>
                }
              />
            </>
          )
        }
        <Row label="Avg time" value={formatMs(avgMs)} />
        { title != "Reindex" && (
            <>
              <Row label="p50ms" value={formatMs(p50Ms)} />
              <Row label="p95ms" value={formatMs(p95Ms)} />
              <Row label="p99ms" value={formatMs(p99Ms)} />
            </>
          )
        }

      </dl>
    </div>
  );
}

function Row({ label, value }: { label: string; value: ReactNode }) {
  return (
    <div className="flex justify-between gap-4">
      <dt className="text-gray-500">{label}</dt>
      <dd className="tabular-nums text-gray-900">{value}</dd>
    </div>
  );
}

function JobCard({
  db_name,
  title,
  status,
  percent,
  detail,
  etaSeconds,
}: {
  db_name?:string;
  title: string;
  status: string;
  percent: number;
  detail: string;
  etaSeconds: number|null;
}) {
  const abortReindex = db_name ? useAbortReindex(db_name): undefined;
  return (
    <div className="rounded-lg border border-gray-200 bg-white px-4 py-3">
      <div className="flex items-center justify-between">
        <div className="flex gap-2 items-center">
          <p className="text-sm font-semibold text-gray-900">{title}</p>
          {(abortReindex && (status === "active" || status === "preparing" || status === "waiting" || status === "failing")) && (
            <span className="cursor-pointer text-red-700 inline-flex text-xs font-medium" onClick={() => abortReindex.mutate()}>
              abort
            </span>
          )}
        </div>
        <Badge tone={statusToTone(status)}>{status}</Badge>
      </div>
      {status=== "active" ? (
        <div className="mt-3 space-y-1.5">
          <ProgressBar percent={percent} />
          <div className="flex justify-between text-xs text-gray-500">
            <span>{detail}</span>
            <span className="tabular-nums">
              {percent}% · ETA {formatEta(etaSeconds)}
            </span>
          </div>
        </div>
      ) : (
        <p className="mt-2 text-xs text-gray-500">{detail}</p>
      )}
    </div>
  );
}

function statusToTone(status: string) {
  switch (status) {
    case "active":
    case "preparing":
    case "waiting":
    case "embedding":
      return "blue";
    case "idle":
    case "disabled":
      return "gray";
    case "complete":
      return "green";
    case "failing":
    case "failed":
      return "red";
    default:
      return "gray";
  }
}

// background_compaction_enabled: boolean,
// shard_count: number,
// metrics: {
//     search_requests: number,
//     search_errors: number,
//     average_search_ms: number | null,
//     indexing_requests: number,
//     indexing_errors: number,
//     average_indexing_ms: number | null,
//     reindex_requests:number,
//     reindex_errors:number,
// },
// indexed: {
//     documents: number,
//     deleted: number,
//     segments: number,
// },
// reindexing: {
//     status: string,
//     progress: number,
//     documents_indexed: number,
//     eta_seconds: number,
// },
// background:{
//     shards_compacting: number,
//     shards_embedding: number,
//     compactions_completed: number,
//     compaction_failures: number,
//     last_compaction_ms: number | null,
//     embedding:{
//         status: string,
//         progress: number,
//         vectors_total: number,
//         vectors_done: number,
//         docs_per_second: number|null,
//         eta_seconds: number|null,
//         error: string|null,
//     }
// }
// backup: {
//     status: string
//     progress_percent: number,
//     mb_done: number,
//     mb_total: number,
//     eta_seconds: number,
//     restoring: boolean,
// },