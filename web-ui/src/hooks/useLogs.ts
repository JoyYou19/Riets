import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { clearLogs, getLogs } from "../api/backups_logs";
import { keys } from "./queryKeys";
import type { GetLogsRequest } from "../types/backup";

interface UseLogsOptions {
  live?: boolean;
}

export function useLogs(db: string, req?:GetLogsRequest,{ live = false }: UseLogsOptions = {}) {
  const query = useQuery({
    queryKey: keys.databaseLogs(db),
    queryFn: ({ signal }) => getLogs(db, req, signal),
    enabled: !!db,
    refetchInterval: live ? 5000 : false,
    refetchIntervalInBackground: false,
  });

  return {
    logs: query.data ?? "",
    isLoading: query.isPending,
    isRefreshing: query.isFetching,
    error: query.error,
    refetch: query.refetch,
  };
}

export function useClearLogs(db: string) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: () => clearLogs(db),
    onSuccess: () => {
      qc.setQueryData(keys.databaseLogs(db), "");
      qc.invalidateQueries({ queryKey: keys.databaseLogs(db) });
    },
  });
}