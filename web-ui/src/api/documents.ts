import { apiFetch, seg } from "./client";
import type {
  DeleteResponse,
  InsertResponse,
  LookupRequest,
  PartialReplaceRequest,
  PartialReplaceResponse,
  ReplaceResponse,
  RetrieveResponse,
  UpsertResponse,
} from "../types/document";

/** All document commands live at /api/databases/{db}/{command}. */
const command = <T>(
  db: string,
  cmd: string,
  body: unknown,
  { method = "POST", signal }: { method?: "POST" | "DELETE"; signal?: AbortSignal } = {},
) => apiFetch<T>(`/api/databases/${seg(db)}/${cmd}`, { method, body, signal });

export const insertDocument = (db: string, req: Record<string, unknown>[]) =>
  command<InsertResponse>(db, "insert", req);

// DELETE with a JSON body ({ ids: [...] }).
export const deleteDocuments = (db: string, req: string[]) =>
  command<DeleteResponse>(db, "delete", req, { method: "DELETE" });

export const replaceDocument = (db: string, req: Record<string, unknown>[]) =>
  command<ReplaceResponse>(db, "replace", req);

// NOTE: check the exact command name on the server ("partial-replace"?).
export const partialReplace = (db: string, req: PartialReplaceRequest) =>
  command<PartialReplaceResponse>(db, "partial-replace", req);

export const upsertDocument = (db: string, req: Record<string, unknown>[]) =>
  command<UpsertResponse>(db, "upsert", req);

// Reads (POST because the ids go in the body, but they don't change anything).
export const retrieveDocuments = (db: string, req: string[], signal?: AbortSignal) =>
  command<RetrieveResponse>(db, "retrieve", req, { signal });

export const lookupDocuments = (db: string, req: LookupRequest, signal?: AbortSignal) =>
  command<RetrieveResponse>(db, "lookup", req, { signal });
