import { apiFetch, seg } from "./client";
import type {
  AllFieldsResponse,
  DatabaseStatusResponse,
  ListDatabasesResponse,
  CreateDatabaseRequest,
  Policy,
  DatabaseConfig,
} from "../types/database";
import type { DefaultResponse } from "../types/api";
const dbPath = (name: string) => `/api/databases/${seg(name)}`;

export const listDatabases = (signal?: AbortSignal) =>
  apiFetch<ListDatabasesResponse>("/api/list-databases", { signal });

// Same pattern as ROLES: one list gives both the type and a runtime array.
export const DATABASE_ACTIONS = [
  "delete-database",
  "start-database",
  "stop-database",
  "restart-database",
  "clear-database",
  "reindex",
] as const;
export type DatabaseAction = (typeof DATABASE_ACTIONS)[number];

// Record<DatabaseAction, ...> forces an entry for every action: add one to
// DATABASE_ACTIONS and TypeScript errors here until you pick its method.
const ACTION_METHOD: Record<DatabaseAction, "POST" | "DELETE"> = {
  "delete-database": "DELETE",
  "start-database": "POST",
  "stop-database": "POST",
  "restart-database": "POST",
  "clear-database": "DELETE",
  "reindex": "POST",
};

/** Runs any of the "do something to this database" commands. */
export const runDatabaseAction = (name: string, action: DatabaseAction) =>
  apiFetch<DefaultResponse>(`${dbPath(name)}/${action}`, { method: ACTION_METHOD[action] });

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