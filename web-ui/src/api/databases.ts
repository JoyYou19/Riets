import { apiFetch, seg } from "./client";
import type {
  AllFieldsResponse,
  DatabaseStatusResponse,
  ListDatabasesResponse,
  CreateDatabaseRequest,
  Policy,
  DatabaseConfig,
  renameDatabaseRequest,
  DatabaseDictionary,
  RepairDatabaseResponse,
  CheckDatabaseResponse,
  DiskUsageResponse
} from "../types/database";
import type { DefaultResponse } from "../types/api";
const dbPath = (name: string) => `/api/databases/${seg(name)}`;

export const listDatabases = (signal?: AbortSignal) =>
  apiFetch<ListDatabasesResponse>("/api/list-databases", { signal });

export const DATABASE_ACTIONS = [
  "delete-database",
  "start-database",
  "stop-database",
  "restart-database",
  "clear-database",
  "reindex",
  "rename-database",
] as const;
export type DatabaseAction = (typeof DATABASE_ACTIONS)[number];

const ACTION_METHOD: Record<DatabaseAction, "POST" | "DELETE"> = {
  "delete-database": "DELETE",
  "start-database": "POST",
  "stop-database": "POST",
  "restart-database": "POST",
  "clear-database": "DELETE",
  "reindex": "POST",
  "rename-database": "POST",
};

export const runDatabaseAction = (name: string, action: DatabaseAction) =>
  apiFetch<DefaultResponse>(`${dbPath(name)}/${action}`, { method: ACTION_METHOD[action] });

export const abortDatabaseReindex = (name: string) =>
  apiFetch<DefaultResponse>(`${dbPath(name)}/reindex/abort`, { method: "POST" });

export const createDatabase = (name: string, req: CreateDatabaseRequest, signal?: AbortSignal) =>
  apiFetch<DefaultResponse>(`${dbPath(name)}/create-database`, { 
    method:"POST",
    body:req,
    signal
  });

export const getDatabaseStatus = (name: string, signal?: AbortSignal) =>
  apiFetch<DatabaseStatusResponse>(`${dbPath(name)}/status`, { signal });

export const getAllFields = (name: string, signal?: AbortSignal) =>
  apiFetch<AllFieldsResponse>(`${dbPath(name)}/all-fields`, { signal });

export const getDatabasePolicy = (name: string, signal?: AbortSignal) =>
  apiFetch<Policy>(`${dbPath(name)}/get-policy`, { signal });

export const setDatabasePolicy = (name: string, req: Policy, signal?: AbortSignal) =>
  apiFetch<DefaultResponse>(`${dbPath(name)}/set-policy`, { method:"POST", body:req, signal });


export const getDatabaseConfig = (name: string, signal?: AbortSignal) =>
  apiFetch<DatabaseConfig>(`${dbPath(name)}/get-config`, { signal });

export const setDatabaseConfig = (name: string, req: DatabaseConfig, signal?: AbortSignal) =>
  apiFetch<DefaultResponse>(`${dbPath(name)}/set-config`, { method:"POST", TomlBody:req, signal });

export const renameDatabase = (name: string, req: renameDatabaseRequest, signal?: AbortSignal) =>
  apiFetch<DefaultResponse>(`${dbPath(name)}/rename-database`, { method:"POST", body:req, signal });

export const setDatabaseDict = (name: string, req: DatabaseDictionary, signal?: AbortSignal) =>
  apiFetch<DefaultResponse>(`${dbPath(name)}/set-dictionary`, { method:"POST", TomlBody:req, signal });

export const reloadDatabaseDict = (name: string, signal?: AbortSignal) =>
  apiFetch<DefaultResponse>(`${dbPath(name)}/reload-dictionary`, { method:"POST", signal });

export const getDatabaseDict = (name: string, signal?: AbortSignal) =>
  apiFetch<DatabaseDictionary>(`${dbPath(name)}/dictionary`, { signal });

export const repairDatabase = (name: string, signal?: AbortSignal) =>
  apiFetch<RepairDatabaseResponse>(`${dbPath(name)}/repair-database`, { method:"POST", signal });

export const checkDatabase = (name: string, signal?: AbortSignal) =>
  apiFetch<CheckDatabaseResponse>(`${dbPath(name)}/check-database`, { signal });

export const DatabaseDiskUsage = (name: string, signal?: AbortSignal) =>
  apiFetch<DiskUsageResponse>(`${dbPath(name)}/disk-usage`, { signal });

