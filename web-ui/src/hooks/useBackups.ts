import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { backup, backupIncremental, deleteBackup, listBackups, restoreBackup } from "../api/backups_logs";
import { isRunning } from "../utils/status";
import { useDatabaseStatus } from "./useDatabases";
import { keys } from "./queryKeys";


interface UseBackupsOptions {
  pollStatus?: boolean;
}


export function useBackups(db: string, { pollStatus = false }: UseBackupsOptions = {}) {
  const qc = useQueryClient();

  const status = useDatabaseStatus(db,pollStatus);
  const backupRunning = !!status.data && isRunning(status.data.backup.status);

  useEffect(() => {
    if (!backupRunning) qc.invalidateQueries({ queryKey: keys.databaseBackups(db) });
  }, [backupRunning, db, qc]);

  const query = useQuery({
    queryKey: keys.databaseBackups(db),
    queryFn: ({ signal }) => listBackups(db, signal),
    select: (res) => [...res.data.backups].sort((a, b) => b.created_at - a.created_at),
    enabled: !!db,
    refetchInterval: backupRunning ? 1000 : false,
  });

  return {
    backups: query.data,
    isLoading: query.isPending,
    error: query.error,
    refetch: query.refetch,
    backupRunning,
    backupProgress: status.data?.backup,
  };
}

export type BackupKind = "full" | "incremental";

export function useStartBackup(db: string) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (kind: BackupKind) => (kind === "full" ? backup(db) : backupIncremental(db)),
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: keys.databaseStatus(db) });
    },
  });
}

export function useRestoreBackup(db: string) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (backupId: string) => restoreBackup(db, backupId),
    onSettled: () => {
      qc.invalidateQueries({ queryKey: keys.database(db) });
    },
  });
}

export function useDeleteBackup(db: string) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (backupId: string) => deleteBackup(db, backupId),
    onSuccess: () => qc.invalidateQueries({ queryKey: keys.databaseBackups(db) }),
  });
}