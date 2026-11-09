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
    fields: Record<string, unknown>,
}>;

export interface DatabaseSummary { name: string; running: boolean; }
export type ListDatabasesResponse = ApiResponse<{ databases: DatabaseSummary[] }>;

export type FieldType = "none" | "text" | "integer" | "float" | "date" | "id" | "id_auto" | "struct" | "bool";
export interface FieldPolicy {
    $type: FieldType;
    $searchable?: boolean;
    $list?: boolean;
    $weight?: { min: number; max: number };
    $exact?: boolean;
    $repeated?: boolean;
    $subfields?: Record<string, FieldPolicy>;
    $full_path: string;
    $analyzer?: string;
    $row_keyed?: boolean;
    $depth?: number;
    $stemming?: string;
    $vector?: boolean;
}
export type Policy = Record<string, FieldPolicy>;
export type GetPolicyResponse = ApiResponse<Policy>;

export type SyncMode = "Manual"|"SyncEach";
export type Time = { secs: number, nanos: number };
export interface DatabaseConfig {
    enable_background_compaction: boolean,
    dead_file_treshold: number,//nakotne fix spelling
    bootable: boolean,
    sync_mode: SyncMode,
    runtime: {
        flush_threshold: number,
        indexing_batch_size: number,
            compaction: {
            max_segments_per_compaction: number,
            compact_when_segments_at_least: number,
            size_ratio: number,
            min_width: number,
            max_segments: number,
            idle_merge_after: Time
        }
    },
    compaction_interval: Time,
    incremental_backup_interval: Time,
    full_backup_interval: Time,
    backup_lifetime: Time,
    embed: {
        max_docs_per_round: number,
        embed_batch: number,
        wait_for_load: boolean,
        round_time_budget: Time,
    },
    search: {
        cascade: {
            name: number,
            exact: number,
            phrase: number,
            fuzzy: number,
            all: number,
            all_but_one: number,
            any: number,
        }
    }
}