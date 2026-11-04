import { apiFetch, seg } from "./client";
import type { SearchRequest, SearchResponse } from "../types/search";

export const search = (db: string, req: SearchRequest, signal?: AbortSignal) =>
  apiFetch<SearchResponse>(`/api/databases/${seg(db)}/search`, {
    method: "POST",
    body: req,
    signal,
  });
