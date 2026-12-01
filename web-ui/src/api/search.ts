import { apiFetch, seg } from "./client";
import type { SearchRequest, SearchResponse, DidYouMeanRequest, DidYouMeanResponse} from "../types/search";

export const search = (db: string, req: SearchRequest, signal?: AbortSignal) =>
  apiFetch<SearchResponse>(`/api/databases/${seg(db)}/search`, {
    method: "POST",
    body: req,
    signal,
  });

export const didYouMean =(db: string, req: DidYouMeanRequest, signal?: AbortSignal)=>
  apiFetch<DidYouMeanResponse>(`/api/databases/${seg(db)}/did-you-mean`, {
    method: "POST",
    body: req,
    signal,
  })
