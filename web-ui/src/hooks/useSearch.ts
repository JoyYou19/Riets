import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { didYouMean, search } from "../api/search";
import type { SearchRequest, DidYouMeanRequest } from "../types/search";
import { keys } from "./queryKeys";

/**
 * data is { hits, timeTaken }: the result documents plus the server's time_taken.
 * - Doesn't fire while req.query is undefined (nothing to search yet).
 * - Keeps showing the previous results while a new query loads (no flicker).
 * - Cancels the in-flight request when the query changes (via `signal`).
 * Debounce the text in the page (useDebounce) before building `req`.
 */
export const useSearch = (db: string, req: SearchRequest) =>
  useQuery({
    queryKey: keys.search(db, req),
    queryFn: ({ signal }) => search(db, req, signal),
    select: (res) => ({ hits: res.data, timeTaken: res.time_taken }),
    enabled: !!db && req.query !== undefined,
    placeholderData: keepPreviousData,
  });

export const useDidYouMean = (db:string, req: DidYouMeanRequest)=>
  useQuery({
    queryKey: keys.didYouMean(db, req),
    queryFn: ({signal}) => didYouMean(db, req, signal),
    enabled: !!db && req.value !== undefined,
    placeholderData: keepPreviousData,
  });