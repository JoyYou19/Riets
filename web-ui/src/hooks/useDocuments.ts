import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  deleteDocuments,
  insertDocument,
  lookupDocuments,
  partialReplace,
  replaceDocument,
  retrieveDocuments,
  upsertDocument,
} from "../api/documents";
import type { LookupRequest } from "../types/document";
import { keys } from "./queryKeys";

// ---- writes -----------------------------------------------------------------
// Every write changes document counts, search results and retrieved docs for that
// database, so they all invalidate keys.database(db).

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

// ---- reads ------------------------------------------------------------------

/** data is { documents, not_found, skipped_ids }. Disabled until ids is non-empty. */
export const useRetrieveDocuments = (db: string, ids: string[]) =>
  useQuery({
    queryKey: keys.retrieve(db, ids),
    queryFn: ({ signal }) => retrieveDocuments(db, { ids }, signal),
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
