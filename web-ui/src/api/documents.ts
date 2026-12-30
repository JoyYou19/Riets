import { apiFetch, seg } from "./client";
import type {
  AnalyzeRequest,
  AnalyzeResponse,
  DeleteResponse,
  InfoWordsRequest,
  InfoWordsResponse,
  InsertResponse,
  LookupRequest,
  PartialReplace,
  PartialReplaceResponse,
  ReplaceResponse,
  RetrieveResponse,
  UpsertResponse,
} from "../types/document";

const command = <T>(
  db: string,
  cmd: string,
  body: unknown,
  { method = "POST", signal }: { method?: "POST" | "DELETE"; signal?: AbortSignal } = {},
) => apiFetch<T>(`/api/databases/${seg(db)}/${cmd}`, { method, body, signal });

export const insertDocument = (db: string, req: Record<string, unknown>[]) =>
  command<InsertResponse>(db, "insert", req);

export const deleteDocuments = (db: string, req: string[]) =>
  command<DeleteResponse>(db, "delete", req, { method: "DELETE" });

export const replaceDocument = (db: string, req: Record<string, unknown>[]) =>
  command<ReplaceResponse>(db, "replace", req);

export const partialReplace = (db: string, req: PartialReplace[]) =>
  command<PartialReplaceResponse>(db, "partial-replace", req);

export const upsertDocument = (db: string, req: Record<string, unknown>[]) =>
  command<UpsertResponse>(db, "upsert", req);

export const retrieveDocuments = (db: string, req: string[], signal?: AbortSignal) =>
  command<RetrieveResponse>(db, "retrieve", req, { signal });

export const lookupDocuments = (db: string, req: LookupRequest, signal?: AbortSignal) =>
  command<RetrieveResponse>(db, "lookup", req, { signal });

export const infoWords = (db: string, req: InfoWordsRequest, signal?: AbortSignal) =>
  command<InfoWordsResponse>(db, "lookup", req, { method:"POST", signal });

export const analyze = (db: string, req: AnalyzeRequest, signal?: AbortSignal) =>
  command<AnalyzeResponse>(db, "analyze", req, { method:"POST", signal });

