import type { ApiResponse } from "./api"
export const STATUS =["disabled", "preparing", "waiting", "embedding", "active","failing", "failed", "idle", "complete", "running", "reindexing"] as const;
export type Status = (typeof STATUS)[number];

export interface CreateDatabaseRequest{
    shard_count:number,
}
export type DatabaseStatusResponse= ApiResponse<{
    background_compaction_enabled: boolean,
    shard_count: number,
    metrics: {
        average_search_ms: number | null,
        search_p50_ms: number | null,
        search_p95_ms: number | null,
        search_p99_ms: number | null,
        indexing_requests: number,
        indexing_errors: number,
        average_indexing_ms: number | null,
        indexing_p50_ms: number | null,
        indexing_p95_ms: number | null,
        indexing_p99_ms: number | null,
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
    fields: Record<string, FieldType>,
}>;

export interface DatabaseSummary { name: string; running: boolean; }
export type ListDatabasesResponse = ApiResponse<{ databases: DatabaseSummary[] }>;

export const TOKENIZERS = ["word_delimiter","keyword","whitespace","standard","url","code","filepath"] as const;
export type Tokenizer = (typeof TOKENIZERS)[number];

export const STEM_LANGS = ["arabic", "danish", "dutch", "english", "finnish", "french", "german", "greek", "hungarian", "italian", "norwegian", "portuguese", "romanian", "russian", "spanish", "swedish", "tamil", "turkish"] as const;
export type StemLang = (typeof STEM_LANGS)[number];

export type CharFilter =
  | { html_strip: Record<string, never> }
  | { markdown_strip: Record<string, never> }
  | {
      pattern_replace: {
        pattern: string;
        replacement: string;
      };
    };

export type Analyzers =Record<string, Analyzer>;
export interface Analyzer{
    tokenizer?: Tokenizer,
    stemming?: StemLang|null,
    lowercase?: boolean,
    ascii_folding?: boolean,
    stopwords?: StemLang|string[]|null,
    min_length?: number,
    max_length?: number,
    preserve_original?: boolean,
    literal_symbols?: string[],
    char_filters?: CharFilter[]
}

export const FIELD_TYPES = [
  "none", "text", "int", "float", "date",
  "id", "id_auto", "struct", "bool",
] as const;
export type FieldType = (typeof FIELD_TYPES)[number];

export const DATE_FORMATS = ["YYYY-MM-DD-HH", "YYYY-MM-DD-HH-mm-ss"] as const;//vajag pievienot te formatus
export type DateFormat = (typeof DATE_FORMATS)[number];

export interface FieldPolicy {
    $type: FieldType,
    $format?: DateFormat,
    $searchable?: boolean,
    $list?: boolean,
    $weight?: { min: number, max: number };
    $exact?: ExactMode,
    $analyzer?: string,
    $vector?: boolean,
}

export const EXACT_MODES = ["case-sensitive", "case-insensitive"] as const;
export type ExactMode = (typeof EXACT_MODES)[number];

export type PolicyNode = FieldPolicy | [DocumentPolicy];
export type DocumentPolicy = { [field: string]: PolicyNode };
export type SyncMode = "SyncEach"|"Manual";
export type Time = { secs: number, nanos: number };
export interface DatabaseConfig {
    enable_background_compaction: boolean,
    dead_file_treshold: number,//nakotne fix spelling
    bootable: boolean,
    sync_mode: SyncMode,
    skip_unreplayable_wal_records: boolean,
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

export interface Policy{
    analyzers:Analyzers,
    document:DocumentPolicy
}

export interface renameDatabaseRequest{//needs stopped
    name: string,
}

export interface DatabaseDictionary{//from TOML
    default: boolean,
    // roman?:{
    //     enabled:boolean,
    //     min_value:number,
    //     max_value:number,
    //     min_len:number,
    //     arabic_to_roman:boolean,
    //     denylist:string[],
    // },
    // acronyms:{
    //     groups:Record<string,string>,
    // },
    // formulas:{
    //     groups:Record<string,string>,
    // },
    synonyms:{
        groups:string[][],
    },
    one_way:{
        groups:string[][],
    }
}

export interface Problem{
    problem: string,
    repairable: boolean,
}

export type CheckDatabaseResponse=ApiResponse<{
    problems:Problem[]
}>;

export type RepairDatabaseResponse=ApiResponse<{
    actions:string[],
    shards_rebuilding:number,
}>;

export type ShardUsage = {
    "shard-0": string|IndexShardUsage|null;
    total: string|null;
} & Partial<Record<`shard-${number}`, string|IndexShardUsage|null>>;

export interface IndexShardUsage{
    index: string|null,
    index_new: string|null,
    index_old: string|null,
    total: string|null
}

export type DiskUsageResponse= ApiResponse<{
    database:string|null,
    config:{
        config_toml: string|null,
        policy_json: string|null,
        xpath_registry_json: string|null,
        all_fields_json: string|null,
        total: string|null
    },
    baskups: string|null,
    documents: ShardUsage,
    wal: ShardUsage,
    logs: ShardUsage,
    index: ShardUsage,
}>;