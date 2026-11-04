import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  getAllFields,
  getDatabaseStatus,
  listDatabases,
  runDatabaseAction,
  createDatabase,
  type DatabaseAction,
} from "../api/databases";
import type { DatabaseStatusResponse, ListDatabasesResponse } from "../types/database";
import { keys } from "./queryKeys";

/** data is { name, running }[], sorted by name. */
export const useDatabaseList = () =>
  useQuery({
    queryKey: keys.databaseList,
    queryFn: ({ signal }) => listDatabases(signal),
    select: (res) => [...res.data.databases].sort((a, b) => a.name.localeCompare(b.name)),
  });

// Actions that change what the list shows (existence or the `running` flag).
const LIST_CHANGING: ReadonlySet<DatabaseAction> = new Set([
  "delete-database",
  "start-database",
  "stop-database",
  "restart-database",
]);

// What the list should look like right after an action, before the server confirms.
function applyToList(
  old: ListDatabasesResponse | undefined,
  name: string,
  action: DatabaseAction,
): ListDatabasesResponse | undefined {
  if (!old) return old;
  let dbs = old.data.databases;
  switch (action) {
    case "delete-database":
      // Not removed optimistically: the database's own page would disappear (and the
      // delete dialog with it) before the request finishes. The refetch removes it.
      return old;
    case "start-database":
    case "restart-database":
      dbs = dbs.map((d) => (d.name === name ? { ...d, running: true } : d));
      break;
    case "stop-database":
      dbs = dbs.map((d) => (d.name === name ? { ...d, running: false } : d));
      break;
    default:
      return old;
  }
  return { ...old, data: { ...old.data, databases: dbs } };
}

const hasBackgroundWork = (res?: DatabaseStatusResponse) =>
  !!res && ((res.data.reindexing.status === "preparing" || res.data.reindexing.status === "active") || (res.data.backup.status === "preparing" || res.data.backup.status === "active"));


export function useCreateDatabase(){
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ name, shard_count }: { name: string; shard_count: number }) =>
      createDatabase(name, {shard_count}),
    
    onMutate: async ({ name }) => {
      await qc.cancelQueries({ queryKey: keys.databaseList }); // don't let an old fetch overwrite us
      const previous = qc.getQueryData<ListDatabasesResponse>(keys.databaseList);
      qc.setQueryData<ListDatabasesResponse>(keys.databaseList, (old) =>{
        if (!old) return old;
        let dbs = old.data.databases;
        if (!dbs.some((d) => d.name === name)) dbs = [...dbs, { name, running: false }];
      });
      return { previous };
    },

    onError: (_err, _vars, context) => {
      if (context?.previous) qc.setQueryData(keys.databaseList, context.previous);
    },
    onSettled: (_res, _err) => {
      qc.invalidateQueries({ queryKey: keys.databaseList });
    },
    onSuccess: (_res, { name }) => {
      qc.invalidateQueries({ queryKey: keys.database(name) });
    },
  });
}

  /**
 * data is the status object (metrics, indexed, reindexing, backup).
 * Polls every 2 s while a reindex or backup is running so progress bars move, then stops.
 */
export const useDatabaseStatus = (name: string) =>
  useQuery({
    queryKey: keys.databaseStatus(name),
    queryFn: ({ signal }) => getDatabaseStatus(name, signal),
    select: (res) => res.data,
    enabled: !!name,
    refetchInterval: (query) => (hasBackgroundWork(query.state.data) ? 2000 : false),
  });

/** data is the fields → index-policy map. */
export const useAllFields = (name: string) =>
  useQuery({
    queryKey: keys.allFields(name),
    queryFn: ({ signal }) => getAllFields(name, signal),
    select: (res) => res.data.fields,
    enabled: !!name,
  });

/**
 * One mutation for create/delete/start/stop/restart/clear/reindex:
 *   const action = useDatabaseAction();
 *   action.mutate({ name: "books", action: "restart-database" });
 *
 * The database list updates instantly (optimistic), rolls back if the request
 * fails, and is refetched afterwards either way.
 */
export function useDatabaseAction() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ name, action }: { name: string; action: DatabaseAction }) =>
      runDatabaseAction(name, action),

    onMutate: async ({ name, action }) => {
      if (!LIST_CHANGING.has(action)) return;
      await qc.cancelQueries({ queryKey: keys.databaseList }); // don't let an old fetch overwrite us
      const previous = qc.getQueryData<ListDatabasesResponse>(keys.databaseList);
      qc.setQueryData<ListDatabasesResponse>(keys.databaseList, (old) =>
        applyToList(old, name, action),
      );
      return { previous };
    },

    onError: (_err, _vars, context) => {
      if (context?.previous) qc.setQueryData(keys.databaseList, context.previous);
    },

    onSettled: (_res, _err, { action }) => {
      if (LIST_CHANGING.has(action)) qc.invalidateQueries({ queryKey: keys.databaseList });
    },

    onSuccess: (_res, { name, action }) => {
      if (action === "delete-database") {
        // Nothing to refetch — just forget everything cached for it.
        qc.removeQueries({ queryKey: keys.database(name) });
      } else {
        qc.invalidateQueries({ queryKey: keys.database(name) });
      }
    },
  });
}
