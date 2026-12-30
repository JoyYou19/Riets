import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  getAllFields,
  getDatabaseStatus,
  listDatabases,
  runDatabaseAction,
  createDatabase,
  type DatabaseAction,
  getDatabaseConfig,
  getDatabasePolicy,
  setDatabaseConfig,
  setDatabasePolicy,
  renameDatabase,
  abortDatabaseReindex,
  getDatabaseDict,
  setDatabaseDict,
  reloadDatabaseDict,
  checkDatabase,
  repairDatabase,
  DatabaseDiskUsage
} from "../api/databases";
import type { DatabaseDictionary, DatabaseConfig, DatabaseStatusResponse, ListDatabasesResponse, Policy } from "../types/database";
import { keys } from "./queryKeys";

export const useDatabaseList = () =>
  useQuery({
    queryKey: keys.databaseList,
    queryFn: ({ signal }) => listDatabases(signal),
    select: (res) => [...res.data.databases].sort((a, b) => a.name.localeCompare(b.name)),
  });

const LIST_CHANGING: ReadonlySet<DatabaseAction> = new Set([
  "delete-database",
  "start-database",
  "stop-database",
  "restart-database",
]);

function applyToList(
  old: ListDatabasesResponse | undefined,
  name: string,
  action: DatabaseAction,
): ListDatabasesResponse | undefined {
  if (!old) return old;
  let dbs = old.data.databases;
  switch (action) {
    case "delete-database":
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
  !!res && ((res.data.reindexing.status === "preparing" || res.data.reindexing.status === "reindexing") || (res.data.backup.status === "preparing" || res.data.backup.status === "running"));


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

export function useRenameDatabase(){
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ name, new_name }: { name: string; new_name: string }) =>
      renameDatabase(name, { name: new_name }),

    onMutate: async ({ name, new_name }) => {
      await qc.cancelQueries({ queryKey: keys.databaseList }); // don't let an old fetch overwrite us
      const previous = qc.getQueryData<ListDatabasesResponse>(keys.databaseList);
      qc.setQueryData<ListDatabasesResponse>(keys.databaseList, (old) => {
        if (!old) return old;
        const databases = old.data.databases.map((db) =>
          db.name === name ? { ...db, name: new_name } : db,
        );
        return { ...old, data: { ...old.data, databases } };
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

export const useCheckDatabase = (name: string) => {
  const { data: databases } = useDatabaseList();
  const database = databases?.find((db) => db.name === name);

  return useQuery({
    queryKey: keys.databaseProblems(name),
    queryFn: ({ signal }) => checkDatabase(name, signal),
    enabled: !!name && database?.running === false,
  });
};

export function useRepairDatabase(name: string){
  const qc=useQueryClient();
  return useMutation({
    mutationFn: () => repairDatabase(name),
    onSuccess: () => {
      qc.setQueryData<ListDatabasesResponse>(keys.databaseList, (old) => {
        if (!old) return old;
        const databases = old.data.databases.map((db) =>
          db.name === name ? { ...db, running: true } : db,
        );
        return { ...old, data: { ...old.data, databases } };
      });
      qc.removeQueries({ queryKey: keys.databaseProblems(name) });
      return Promise.all([
        qc.invalidateQueries({ queryKey: keys.databaseList }),
        qc.invalidateQueries({ queryKey: keys.databaseStatus(name) }),
        qc.invalidateQueries({ queryKey: keys.allFields(name) }),
      ]);
    }
  });
}

export const useDatabaseStatus = (name: string, forcePoll?: boolean) => {
  const { data: databases } = useDatabaseList();
  const database = databases?.find((db) => db.name === name);

  return useQuery({
    queryKey: keys.databaseStatus(name),
    queryFn: ({ signal }) => getDatabaseStatus(name, signal),
    select: (res) => res.data,
    enabled: !!name && database?.running === true,
    refetchInterval: (query) => (forcePoll || hasBackgroundWork(query.state.data) ? 500 : false),
  });
};

export const useDiskUsage = (name: string ) => {
  return useQuery({
    queryKey: keys.databaseDiskUsage(name),
    queryFn: ({ signal }) => DatabaseDiskUsage(name, signal),
    select: (res) => res.data,
  });
};

export const useAllFields = (name: string) => {
  const { data: databases } = useDatabaseList();
  const database = databases?.find((db) => db.name === name);

  return useQuery({
    queryKey: keys.allFields(name),
    queryFn: ({ signal }) => getAllFields(name, signal),
    select: (res) => res.data.fields,
    enabled: !!name && database?.running === true,
  });
};

export function useAbortReindex(name: string) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: () => abortDatabaseReindex(name),
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: keys.databaseStatus(name) });
    },
  });
}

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
        // Nothing to refetch, just forget everything cached for it.
        qc.removeQueries({ queryKey: keys.database(name) });
      } else if (action === "stop-database") {
        qc.removeQueries({ queryKey: keys.databaseStatus(name) });
        qc.removeQueries({ queryKey: keys.allFields(name) });
        return qc.invalidateQueries({ queryKey: keys.databaseProblems(name) });
      } else if (action === "start-database" || action === "restart-database") {
        qc.removeQueries({ queryKey: keys.databaseProblems(name) });
        return Promise.all([
          qc.invalidateQueries({ queryKey: keys.databaseStatus(name) }),
          qc.invalidateQueries({ queryKey: keys.allFields(name) }),
        ]);
      } else {
        return qc.invalidateQueries({ queryKey: keys.database(name) });
      }
    },
  });
}

export function useDatabaseConfig(name: string){
  const qc = useQueryClient();
  const key = keys.databaseConfig(name);

  const query =useQuery({
    queryKey: keys.databaseConfig(name),
    queryFn: ({ signal }) => getDatabaseConfig(name, signal),
    enabled: !!name,
  });
  const mutation = useMutation({
    mutationFn: (config: DatabaseConfig) => setDatabaseConfig(name, config),
    onSuccess: (_res, config) => {
      qc.setQueryData<DatabaseConfig>(key, config);
      qc.invalidateQueries({ queryKey: key });
    },
  });
  return {
    // reading
    config: query.data,
    isLoading: query.isPending,
    loadError: query.error,
    refetch: query.refetch,

    // writing
    save: mutation.mutate,
    saveAsync: mutation.mutateAsync,
    isSaving: mutation.isPending,
    saveError: mutation.error,
    resetSaveError: mutation.reset,
  };
}

export function useDatabasePolicy(name: string){
  const qc = useQueryClient();
  const key = keys.databasePolicy(name);

  const query =useQuery({
    queryKey: keys.databasePolicy(name),
    queryFn: ({ signal }) => getDatabasePolicy(name, signal),
    enabled: !!name,
  });
  const mutation = useMutation({
    mutationFn: (policy: Policy) => setDatabasePolicy(name, policy),
    onSuccess: (_res, policy) => {
      qc.setQueryData<Policy>(key, policy);
      qc.invalidateQueries({ queryKey: key });
    },
  });
  return {
    // reading
    policy: query.data,
    isLoading: query.isPending,
    loadError: query.error,
    refetch: query.refetch,

    // writing
    save: mutation.mutate,
    saveAsync: mutation.mutateAsync,
    isSaving: mutation.isPending,
    saveError: mutation.error,
    resetSaveError: mutation.reset,
  };
}

export function useDatabaseDict(name: string){
  const qc = useQueryClient();
  const key = keys.databaseDict(name);

  const query =useQuery({
    queryKey: keys.databaseDict(name),
    queryFn: ({ signal }) => getDatabaseDict(name, signal),
    enabled: !!name,
  });
  const mutation = useMutation({
    mutationFn: (dict: DatabaseDictionary) => setDatabaseDict(name, dict),
    onSuccess: (_res, dict) => {
      qc.setQueryData<DatabaseDictionary>(key, dict);
      qc.invalidateQueries({ queryKey: key });
    },
  });
  const rel = useMutation({
    mutationFn: () => reloadDatabaseDict(name),
    onSuccess: (_res) => {
      qc.invalidateQueries({ queryKey: key });
    },
  });
  return {
    // reading
    dictionary: query.data,
    isLoading: query.isPending,
    loadError: query.error,
    refetch: query.refetch,

    // writing
    save: mutation.mutate,
    saveAsync: mutation.mutateAsync,
    isSaving: mutation.isPending,
    saveError: mutation.error,
    resetSaveError: mutation.reset,
    
    // reloading
    reload: rel.mutate,
    reloadAsync: rel.mutateAsync,
    isReloading: rel.isPending,
    reloadError: rel.error,
    resetReloadError: rel.reset,
  };
}