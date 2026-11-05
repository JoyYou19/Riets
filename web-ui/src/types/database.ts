// todo: backup & restore(jauna faila), logs, disk-usage, reindex/abort, info-words, get-policy, set-policy, get-config, set-config, dictionary, set-dictionary, reload-dictionary
import type { ApiResponse } from "./api"
export const STATUS =["disabled", "preparing", "waiting", "embedding", "active","failing", "failed", "idle", "complete"] as const;
export type Status = (typeof STATUS)[number];

export interface CreateDatabaseRequest{
    shard_count:number,
}
export type DatabaseStatusResponse= ApiResponse<{
    background_compaction_enabled: boolean,
    shard_count: number,
    metrics: {
        search_requests: number,
        search_errors: number,
        average_search_ms: number | null,
        indexing_requests: number,
        indexing_errors: number,
        average_indexing_ms: number | null,
        reindex_requests:number,
        reindex_errors:number,
    },
    indexed: {
        documents: number,
        deleted: number,
        segments: number,
    },
    reindexing: {
        status: Status,
        progress: number,
        documents_indexed: number,
        eta_seconds: number|null,
    },
    background:{
        shards_compacting: number,
        shards_embedding: number,
        compactions_completed: number,
        compaction_failures: number,
        last_compaction_ms: number | null,
        embedding:{
            status: Status,
            progress: number,
            vectors_total: number,
            vectors_done: number,
            docs_per_second: number|null,
            eta_seconds: number|null,
            error: string|null,
        }
    }
    backup: {
        status: Status
        progress_percent: number,
        mb_done: number,
        mb_total: number,
        eta_seconds: number | null,
        restoring: boolean,
    },
}>;

export type AllFieldsResponse= ApiResponse<{
    fields: Record<string, unknown>,//lists all different fields in the database and their policy index setting.
}>;

export interface DatabaseSummary { name: string; running: boolean; }
export type ListDatabasesResponse = ApiResponse<{ databases: DatabaseSummary[] }>;