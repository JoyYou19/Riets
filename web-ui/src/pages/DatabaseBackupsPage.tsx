import { useMemo, useState } from "react";
import { useParams } from "react-router";
import Badge from "../components/ui/Badge";
import Button from "../components/ui/Button";
import ConfirmDialog from "../components/ui/ConfirmDialog";
import EmptyState from "../components/ui/EmptyState";
import ErrorMessage from "../components/ui/ErrorMessage";
import Loading from "../components/ui/Loading";
import ProgressBar from "../components/ui/ProgressBar";
import Spinner from "../components/ui/Spinner";
import { useBackups, useDeleteBackup, useRestoreBackup, useStartBackup } from "../hooks/useBackups";
import type { Backup } from "../types/backup";
import { formatEta, formatNumber } from "../utils/format";

type Confirm = { type: "restore" | "delete"; backup: Backup } | null;

/** created_at is unix time. Seconds or milliseconds: both are handled. */
const toDate = (t: number) => new Date(t < 1e12 ? t * 1000 : t);

function formatAgo(d: Date) {
  const s = Math.round((Date.now() - d.getTime()) / 1000);
  if (s < 60) return "just now";
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min ago`;
  const h = Math.round(m / 60);
  if (h < 48) return `${h} h ago`;
  return `${Math.round(h / 24)} days ago`;
}

/** All backups that depend on `id`, directly or through other incrementals. */
function dependentsOf(id: string, all: Backup[]): Backup[] {
  const out: Backup[] = [];
  const queue = [id];
  while (queue.length) {
    const parent = queue.shift()!;
    for (const b of all) {
      if (b.parent_backup_id === parent && !out.includes(b)) {
        out.push(b);
        queue.push(b.backup_id);
      }
    }
  }
  return out;
}

export default function DatabaseBackupsPage() {
  const { name = "" } = useParams();
  const start = useStartBackup(name);
  const restore = useRestoreBackup(name);
  const del = useDeleteBackup(name);
  // poll /status during a restore too, so its progress shows
  const { backups = [], isLoading, error, backupRunning, backupProgress } = useBackups(name, {
    pollStatus: restore.isPending,
  });
  const [confirm, setConfirm] = useState<Confirm>(null);

  const hasFull = backups.some((b) => b.backup_type === "Full");
  const busy = backupRunning || restore.isPending;
  const toDelete = useMemo(
    () => (confirm?.type === "delete" ? dependentsOf(confirm.backup.backup_id, backups) : []),
    [confirm, backups],
  );

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="max-w-prose text-sm text-gray-600">
          A full backup copies the whole database. An incremental backup only stores changes since the backup it builds
          on, and needs a full backup to exist.
        </p>
        <div className="flex gap-2">
          <Button
            onClick={() => start.mutate("incremental")}
            disabled={busy || !hasFull}
            loading={start.isPending && start.variables === "incremental"}
            title={hasFull ? undefined : "Make a full backup first"}
          >
            Incremental backup
          </Button>
          <Button
            variant="primary"
            onClick={() => start.mutate("full")}
            disabled={busy}
            loading={start.isPending && start.variables === "full"}
          >
            Full backup
          </Button>
        </div>
      </div>

      <ErrorMessage error={start.error} prefix="Couldn't start the backup" />

      {backupRunning && backupProgress && (
        <div className="space-y-2 rounded-lg border border-blue-200 bg-blue-50/50 p-4">
          <div className="flex items-center justify-between text-sm">
            <span className="flex items-center gap-2 font-medium text-gray-900">
              <Spinner size="sm" /> {backupProgress.restoring ? "Restoring" : "Backing up"}
            </span>
            <span className="tabular-nums text-gray-600">
              {Math.round(backupProgress.progress_percent)}% · ETA {formatEta(backupProgress.eta_seconds)}
            </span>
          </div>
          <ProgressBar percent={backupProgress.progress_percent} />
          <p className="text-xs text-gray-500 tabular-nums">
            {backupProgress.mb_done.toFixed(1)} of {backupProgress.mb_total.toFixed(1)} MB
          </p>
        </div>
      )}

      {restore.isPending && restore.variables && (
        <div role="status" className="flex items-center gap-2 rounded-lg border border-amber-200 bg-amber-50 p-3 text-sm text-amber-900">
          <Spinner size="sm" />
          Restoring <span className="font-mono">{restore.variables}</span>. This can take a while; the restore keeps
          running on the server even if you leave this page.
        </div>
      )}
      <ErrorMessage error={restore.error} prefix="Restore failed" />
      {restore.isSuccess && <p className="text-sm text-green-700">Restored {restore.variables}.</p>}

      {isLoading ? (
        <Loading label="Loading backups…" />
      ) : error ? (
        <ErrorMessage error={error} prefix="Couldn't load backups" />
      ) : backups.length === 0 ? (
        <EmptyState title="No backups yet">Make a full backup to be able to restore this database later.</EmptyState>
      ) : (
        <div className="overflow-x-auto rounded-lg border border-gray-200 bg-white">
          <table className="w-full text-sm">
            <thead className="bg-gray-50 text-left text-xs uppercase tracking-wide text-gray-500">
              <tr>
                <th className="px-4 py-2 font-medium">Type</th>
                <th className="px-4 py-2 font-medium">Created</th>
                <th className="px-4 py-2 font-medium">Backup</th>
                <th className="px-4 py-2 text-right font-medium">Documents</th>
                <th className="px-4 py-2 text-right font-medium">Records</th>
                <th className="px-4 py-2">
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody className="divide-y divide-gray-100">
              {backups.map((b) => {
                const created = toDate(b.created_at);
                return (
                  <tr key={b.backup_id} className="hover:bg-gray-50">
                    <td className="px-4 py-2.5">
                      <Badge tone={b.backup_type === "Full" ? "blue" : "gray"}>{b.backup_type}</Badge>
                    </td>
                    <td className="whitespace-nowrap px-4 py-2.5">
                      <span title={created.toLocaleString()}>
                        {created.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" })}
                        <span className="ml-2 text-xs text-gray-400">{formatAgo(created)}</span>
                      </span>
                    </td>
                    <td className="px-4 py-2.5">
                      <div className="whitespace-nowrap font-mono text-xs text-gray-700">{b.backup_id}</div>
                      {b.parent_backup_id && (
                        <div className="whitespace-nowrap font-mono text-[11px] text-gray-400" title="This backup only stores changes since:">
                          ↳ builds on {b.parent_backup_id}
                        </div>
                      )}
                    </td>
                    <td className="px-4 py-2.5 text-right tabular-nums text-gray-700">{formatNumber(b.document_count)}</td>
                    <td className="px-4 py-2.5 text-right tabular-nums text-gray-500">{formatNumber(b.record_count)}</td>
                    <td className="px-4 py-2.5">
                      <div className="flex justify-end gap-1">
                        <Button
                          size="sm"
                          disabled={busy}
                          onClick={() => {
                            restore.reset();
                            setConfirm({ type: "restore", backup: b });
                          }}
                        >
                          Restore
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          className="text-red-600"
                          disabled={busy}
                          onClick={() => {
                            del.reset();
                            setConfirm({ type: "delete", backup: b });
                          }}
                        >
                          Delete
                        </Button>
                      </div>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}

      {confirm?.type === "restore" && (
        <ConfirmDialog
          title="Restore backup"
          message={
            <>
              Replace the current data in <span className="font-mono">{name}</span> with{" "}
              <span className="font-mono">{confirm.backup.backup_id}</span> ({formatNumber(confirm.backup.document_count)}{" "}
              documents)? Changes made after this backup will be lost.
            </>
          }
          confirmLabel="Restore"
          requireText={name}
          onClose={() => setConfirm(null)}
          onConfirm={() => {
            // close right away: the restore runs for a long time and the page shows its progress
            restore.mutate(confirm.backup.backup_id);
            setConfirm(null);
          }}
        />
      )}

      {confirm?.type === "delete" && (
        <ConfirmDialog
          title="Delete backup"
          message={
            <>
              Delete <span className="font-mono">{confirm.backup.backup_id}</span>? It can't be restored afterwards.
              {toDelete.length > 0 && (
                <span className="mt-2 block text-amber-800">
                  {toDelete.length} incremental backup{toDelete.length === 1 ? "" : "s"} build
                  {toDelete.length === 1 ? "s" : ""} on it and may stop working:{" "}
                  <span className="font-mono text-xs">{toDelete.map((b) => b.backup_id).join(", ")}</span>
                </span>
              )}
            </>
          }
          confirmLabel="Delete backup"
          loading={del.isPending}
          error={del.error}
          onClose={() => setConfirm(null)}
          onConfirm={() => del.mutate(confirm.backup.backup_id, { onSuccess: () => setConfirm(null) })}
        />
      )}
    </div>
  );
}