//todo did-you-mean
import type { ApiResponse } from "./api"

export interface InsertRequest{//api/databases/{db_name}/insert (same for all the other commands, but with their command name)
    document: Record<string, unknown>
}
export type InsertResponse=ApiResponse<{
    inserted: number,
    database: string,
}>;

export interface DeleteRequest{
    ids:string[]
}
export type DeleteResponse=ApiResponse<{
    deleted: number,
    database: string,
}>;

export interface RetrieveRequest{
    ids:string[],
}
export type RetrieveResponse=ApiResponse<{//for lookup the same
    documents: Record<string, unknown>[],
    not_found: string[],
    skipped_ids?: string[],
}>;

export interface LookupRequest{
    ids:string[],
    return_fields?: Record<string, boolean>,//optional document fields with boolean values, like "title":true, or nested fields like "info/text":false
}

export interface ReplaceRequest{
    document: Record<string, unknown>,
}
export type ReplaceResponse=ApiResponse<{
    replaced: number,
    database: string,
}>;

export interface PartialReplaceRequest{
    partial_replaces: PartialReplace[],
}
export interface PartialReplace{
    id:string,
    patch: Record<string, unknown>,
}
export type PartialReplaceResponse=ApiResponse<{
    partially_replaced: number,
    database: string,
}>;

export interface UpsertRequest{
    document: Record<string, unknown>,
}
export type UpsertResponse=ApiResponse<{
    upserted: number,
    database: string,
}>;
