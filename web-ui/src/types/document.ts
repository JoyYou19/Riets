//todo did-you-mean
import type { ApiResponse } from "./api"

export interface Results{
    index: number,
    id: string,
    code: string,
    status: number,
    message: string
}

export type InsertResponse=ApiResponse<{
    inserted: number,
    database: string,
    failed?:number,
    results?:Results[]
}>;

export type DeleteResponse=ApiResponse<{
    deleted: number,
    database: string,
}>;

export type RetrieveDocument={
    id:string,
    data:Record<string, unknown>
}
export type RetrieveResponse=ApiResponse<{//for lookup the same
    documents: RetrieveDocument[],
    not_found: string[],
    skipped_ids?: string[],
}>;

export interface LookupRequest{
    ids:string[],
    return_fields?: Record<string, boolean>,//optional document fields with boolean values, like "title":true, or nested fields like "info/text":false
}

export type ReplaceResponse=ApiResponse<{
    replaced: number,
    database: string,
    failed?:number,
    results?:Results[]
}>;

export interface PartialReplace{
    id:string,
    patch: Record<string, unknown>,
}
export type PartialReplaceResponse=ApiResponse<{
    partially_replaced: number,
    database: string,
    failed?:number,
    results?:Results[]
}>;

export type UpsertResponse=ApiResponse<{
    upserted: number,
    database: string,
    failed?:number,
    results?:Results[]
}>;
