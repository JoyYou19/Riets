import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  analyze,
  deleteDocuments,
  infoWords,
  insertDocument,
  lookupDocuments,
  partialReplace,
  replaceDocument,
  retrieveDocuments,
  upsertDocument,
} from "../api/documents";
import type { AnalyzeRequest, InfoWordsRequest, LookupRequest } from "../types/document";
import { keys } from "./queryKeys";

function useDocumentMutation<TReq, TRes>(
  db: string,
  fn: (db: string, req: TReq) => Promise<TRes>,
) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (req: TReq) => fn(db, req),
    onSuccess: () => qc.invalidateQueries({ queryKey: keys.database(db) }),
  });
}

/** const insert = useInsertDocument("books"); insert.mutate({ document: {...} }) */
export const useInsertDocument = (db: string) => useDocumentMutation(db, insertDocument);
export const useDeleteDocuments = (db: string) => useDocumentMutation(db, deleteDocuments);
export const useReplaceDocument = (db: string) => useDocumentMutation(db, replaceDocument);
export const usePartialReplace = (db: string) => useDocumentMutation(db, partialReplace);
export const useUpsertDocument = (db: string) => useDocumentMutation(db, upsertDocument);


export const useRetrieveDocuments = (db: string, ids: string[]) =>
  useQuery({
    queryKey: keys.retrieve(db, ids),
    queryFn: ({ signal }) => retrieveDocuments(db, ids, signal),
    select: (res) => res.data,
    enabled: !!db && ids.length > 0,
  });

export const useLookupDocuments = (db: string, req: LookupRequest) =>
  useQuery({
    queryKey: keys.lookup(db, req),
    queryFn: ({ signal }) => lookupDocuments(db, req, signal),
    select: (res) => res.data,
    enabled: !!db && req.ids.length > 0,
  });

export function useInfoWords(db:string, req:InfoWordsRequest){
  useQuery({
    queryKey: keys.infoWords(db, req),
    queryFn: ({ signal }) => infoWords(db, req, signal),
    select: (res) => res.data,
  });
}

export function useAnalyze(db:string, req:AnalyzeRequest){
  useQuery({
    queryKey: keys.analyze(db, req),
    queryFn: ({ signal }) => analyze(db, req, signal),
    select: (res) => res.data,
  });
}