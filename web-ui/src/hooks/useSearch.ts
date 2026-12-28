import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { didYouMean, search } from "../api/search";
import type { SearchRequest, DidYouMeanRequest } from "../types/search";
import { keys } from "./queryKeys";

export const useSearch = (db: string, req: SearchRequest) =>
  useQuery({
    queryKey: keys.search(db, req),
    queryFn: ({ signal }) => search(db, req, signal),
    select: (res) => ({ hits: res.data, timeTaken: `${res.time_taken_ms} ms` }),
    enabled: !!db && req.query !== undefined,
    placeholderData: keepPreviousData,
  });

export const useDidYouMean = (db:string, req: DidYouMeanRequest)=>
  useQuery({
    queryKey: keys.didYouMean(db, req),
    queryFn: ({signal}) => didYouMean(db, req, signal),
    enabled: !!db && req.value !== undefined && req.value.trim() !== "",
    select: (r) => r.data,
    placeholderData: keepPreviousData,
  });