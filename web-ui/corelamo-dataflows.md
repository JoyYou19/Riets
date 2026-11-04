# Corelamo data flows

Traced from `JoyYou19/riets` **main at `fcde58c`** ("fuzzy-new", 25 Oct 2026). Local changes that are not on main (the BEIR patches, for example) are not in here.

The diagrams are Mermaid. They render on GitHub, in VS Code (Markdown Preview Mermaid Support), in Obsidian and in most Markdown viewers. Functions are named as `Type::function` or `module::function`, so you can grep for them. Line numbers appear only in the last section.

**How to read the diagrams.** Solid arrows are calls or data. Dotted arrows are reads that do not queue, or effects that show up later. Cylinders are files on disk.

## Contents

1. [The big picture](#1-the-big-picture)
2. [Every request: layers, auth, the database gate](#2-every-request-layers-auth-the-database-gate)
3. [Route map: API → handler → ShardManager → shard](#3-route-map-api--handler--shardmanager--shard)
4. [Write operations](#4-write-operations)
   1. [insert](#41-insert)
   2. [Inside the index worker: memtable to segment](#42-inside-the-index-worker-memtable-to-segment)
   3. [Checkpoints, the WAL and durability](#43-checkpoints-the-wal-and-durability)
   4. [upsert, replace, partial-replace, delete](#44-upsert-replace-partial-replace-delete)
   5. [Shard start and crash recovery](#45-shard-start-and-crash-recovery)
   6. [Background work: compaction, embedding, store compaction, backups](#46-background-work-compaction-embedding-store-compaction-backups)
   7. [Policy, config and dictionary changes](#47-policy-config-and-dictionary-changes)
   8. [Database lifecycle](#48-database-lifecycle)
   9. [Reindex](#49-reindex)
   10. [Backup and restore](#410-backup-and-restore)
   11. [Users and tokens](#411-users-and-tokens)
5. [Search commands](#5-search-commands)
   1. [search, end to end](#51-search-end-to-end)
   2. [Query compilation](#52-query-compilation)
   3. [The rank plan (cascade tiers)](#53-the-rank-plan-cascade-tiers)
   4. [Per-shard ranking: rank_cascade](#54-per-shard-ranking-rank_cascade)
   5. [rank_retrieve and the WAND paths](#55-rank_retrieve-and-the-wand-paths)
   6. [How a score is made](#56-how-a-score-is-made)
   7. [Filters](#57-filters)
   8. [Sorting](#58-sorting)
   9. [Hybrid search (semantic fusion)](#59-hybrid-search-semantic-fusion)
   10. [Vector-only search](#510-vector-only-search)
   11. [Highlighting](#511-highlighting)
   12. [did-you-mean](#512-did-you-mean)
   13. [info-words](#513-info-words)
6. [Document retrieval: retrieve, lookup, search hits](#6-document-retrieval-retrieve-lookup-search-hits)
7. [Read-only admin endpoints](#7-read-only-admin-endpoints)
8. [Threads and channels](#8-threads-and-channels)
9. [Files on disk](#9-files-on-disk)
10. [Function index, by crate](#10-function-index-by-crate)
11. [Flaws found while tracing](#11-flaws-found-while-tracing)

---

## 1. The big picture

Corelamo runs as one process: `core-runtime`, axum on tokio. Each database is a `ShardManager` with N shards. Inside a shard, writes and reads take different paths:

- **Writes** go through one command thread, which owns the shard's `ShardDb` (WAL, store and index worker).
- **Reads** never queue behind writes. Search, retrieve and lookup read `SharedShardState` directly: the index snapshot published through an `ArcSwap`, the document cache and the id maps.

```mermaid
flowchart TB
    client(["HTTP client"])
    subgraph runtime["core-runtime: axum + tokio"]
        mw["layers + middleware<br/>request_context · auth"]
        h["handlers.rs<br/>one handler per route"]
        reg["Databases registry<br/>one DbSlot + gate per database"]
        auth["AuthService<br/>users store · tokens"]
    end
    subgraph db["core-core: ShardManager, one per database"]
        sm["ShardManager<br/>route · fan out · merge · fuse · page"]
        sh0["ShardHandle 0"]
        shn["ShardHandle N"]
    end
    subgraph shard["one shard"]
        thread["shard-N thread<br/>shard_worker::run → ShardDb"]
        wal[("wal/*.wal")]
        sdb["SearchDatabase"]
        store[("documents/seg_*.bin")]
        iw["index-worker thread<br/>LsmIndex"]
        segs[("index/segment-*.idx<br/>+ *.vec")]
        shared["SharedShardState<br/>snapshot · doc cache · id maps"]
        bg["shard-background thread<br/>compaction, then embedding"]
        sc["segment-compaction thread<br/>document store"]
    end
    embed["ModelRegistry / Embedder<br/>one per server"]

    client --> mw --> h
    h --> auth
    h --> reg --> sm
    sm --> sh0 & shn
    sh0 -->|"writes: ShardCmd, bounded queue"| thread
    sh0 -.->|"reads: no queue"| shared
    thread --> wal
    thread --> sdb
    sdb --> store
    sdb --> iw --> segs
    iw -->|"publish snapshot"| shared
    store -.->|"same id maps and cache"| shared
    bg --> iw
    bg --> embed
    sc --> thread
    sm -->|"embed the query"| embed
```

---

## 2. Every request: layers, auth, the database gate

```mermaid
sequenceDiagram
    autonumber
    participant C as Client
    participant L as Tower layers
    participant RC as request_context_middleware
    participant AM as auth_middleware
    participant H as handler
    participant A as AuthService
    participant S as DbSlot
    participant M as ShardManager
    C->>L: HTTP request
    Note over L: TraceLayer → CorsLayer (permissive) → request_context_middleware → Timeout (408) → body limit → gzip decompression
    L->>RC: request
    RC->>RC: RequestContext: request_id, format (always JSON), pretty from Accept, start time
    RC->>AM: protected routes only (login is public)
    AM->>A: authenticate(X-Corelamo-Key)
    A-->>AM: Principal, or 401 as plain text
    Note over AM: auth = false: disabled_auth_middleware inserts anonymous with role admin
    AM->>H: request + RequestContext + Principal
    H->>A: check_permission(Permission::…)
    H->>S: AppState::db_read or db_write (tokio RwLock gate of the slot)
    S-->>H: Arc of ShardManager + gate guard
    H->>M: all_running()? then the operation
    M-->>H: result
    H-->>C: HttpOk envelope or HttpError problem JSON
```

**The gate.** Each `DbSlot` has one tokio `RwLock<()>`:

| Holds the **read** gate | Holds the **write** gate |
|---|---|
| search, did-you-mean, info-words | start, stop, restart, clear |
| insert, upsert, replace, partial-replace, delete | set-policy, set-config, set-dictionary, reload-dictionary |
| retrieve, lookup, status, logs, policy, config | reindex (only while it prepares) |
| backup and incremental backup (the spawned task keeps it until the backup ends) | restore-backup |
| disk-usage | delete-database, rename-database (take `slot.gate` directly) |

A slot also has a state: `Creating`, `Live`, `Deleting` or `Renaming`. `DbSlot::manager()` returns 409 while the slot is not `Live`.

**The response envelope.**

- **Success:** `{status, title, instance, request_id, time_taken, data, …}`. `search` and `lookup` write `data` straight from the stored bytes (`to_raw_json` + `envelope_raw`). They re-serialise only when `pretty` is on, when `return_fields` or hidden fields reshape a document, or when the id field has to be stripped.
- **Error:** a problem JSON object: `{type, title, status, detail, instance, request_id, time_taken_ms}`.

---

## 3. Route map: API → handler → ShardManager → shard

Two kinds of shard access appear in the last column:

- **cmd**: a `ShardCmd` sent to the shard thread, which runs commands one at a time.
- **direct**: read from `SharedShardState`, with no queue.

| Method and route | Handler | Permission | Gate | ShardManager | Per shard |
|---|---|---|---|---|---|
| `POST /api/login` | `login_handler` | public | — | — (`AuthService::login`) | — |
| `POST …/{db}/search` | `search_handler` | Search | read | `search` | direct: `prepare_search`, `rank_top_k` or `rank_sorted`, `vector_search`, `resolve_hits_direct` |
| `POST …/{db}/insert` | `insert_handler` | Insert | read | `insert` | cmd `Insert` → `ShardDb::insert` |
| `POST …/{db}/upsert` | `upsert_document_handler` | Upsert | read | `upsert` | cmd `Upsert` → `ShardDb::upsert` |
| `POST …/{db}/replace` | `replace_document_handler` | Replace | read | `replace` | cmd `Replace` → `ShardDb::replace` |
| `POST …/{db}/partial-replace` | `partial_replace_handler` | Replace | read | `retrieve_one` per id, then `replace` | direct `get_document_direct`, then cmd `Replace` |
| `DELETE …/{db}/delete` | `delete_document_handler` | Delete | read | `delete` | cmd `Delete` → `ShardDb::delete` |
| `POST …/{db}/retrieve` | `retrieve_handler` | Retrieve | read | `retrieve` | direct `get_document_direct` |
| `POST …/{db}/lookup` | `lookup_handler` | Lookup | read | `lookup` | direct `lookup_direct` |
| `POST …/{db}/did-you-mean` | `did_you_mean_handler` | DidYouMean | read | `did_you_mean` | direct `suggest_direct` |
| `POST …/{db}/info-words` | `info_words_handler` | Search | read | `info_words` | direct `info_words_direct` |
| `POST …/{db}/create-database` | `create_database_handler` | CreateDatabase | `Databases::reserve` | `ShardManager::create` | `ShardDb::create_shard` + `shard_worker::spawn` |
| `POST …/{db}/start-database` | `start_database_handler` | StartDB | write | `start` | cmd `Start` |
| `POST …/{db}/stop-database` | `stop_database_handler` | StopDB | write | `stop` | cmd `Stop` |
| `POST …/{db}/restart-database` | `restart_database_handler` | RestartDB | write | `restart` | cmd `Stop`, then `Start` |
| `DELETE …/{db}/clear-database` | `clear_database_handler` | ClearDB | write | `clear_all` | cmd `Clear` |
| `DELETE …/{db}/delete-database` | `delete_database_handler` | DeleteDatabase | write | `shutdown` | cmd `Shutdown`, then move to `.deleting-*` and remove |
| `POST …/{db}/rename-database` | `rename_database_handler` | RenameDatabase | write | `shutdown`, `ShardManager::load(new, false)` | cmd `Shutdown` |
| `POST …/{db}/reindex` | `reindex_handler` | Reindex | write (prepare) | `reindex` | cmd `PrepareReindex` → `ReindexPool` → cmd `CommitReindex` |
| `POST …/{db}/reindex/abort` | `abort_reindex_handler` | Reindex | write | `abort_reindex` | cancel flag, remove `index.new` |
| `POST …/{db}/set-policy` | `set_policy_handler` | SetPolicy | write | `set_policy_all` | cmd `SetPolicy` |
| `POST …/{db}/set-config` | `set_config_handler` | SetConfig | write | `set_options_all` | cmd `SetConfig` |
| `POST …/{db}/set-dictionary` | `set_dictionary_handler` | SetConfig | write | `set_dictionary` | — |
| `POST …/{db}/reload-dictionary` | `reset_dictionary_handler` | SetConfig | write | `reload_dictionary` | — |
| `POST …/{db}/backup` | `backup_handler` | BackupFull | read, kept by the task | `try_start_backup`, `backup_full` | cmd `BackupFull` |
| `POST …/{db}/backup/incremental` | `backup_incremental_handler` | BackupIncremental | read, kept by the task | `backup_incremental` | cmd `BackupIncremental` |
| `POST …/{db}/restore-backup/{id}` | `backup_restore_handler` | Restore | write | `restore_backup`, then `start` | cmd `Restore` |
| `DELETE …/{db}/delete-backup/{id}` | `backup_delete_handler` | DeleteBackup | read | `delete_backup` | — (removes the directory) |
| `GET …/{db}/list-backups` | `list_backups_handler` | ListBackups | read | `list_backups` | reads `manifest.json` files |
| `GET …/{db}/status` | `stats_handler` | Status | read | `stats` | atomics only |
| `GET /api/list-databases` | `list_databases_handler` | ListDatabases | — | `all_running` | atomics |
| `GET …/{db}/get-policy` | `get_policy_handler` | GetPolicy | read | `policy` | — |
| `GET …/{db}/get-config` | `get_config_handler` | GetConfig | read | `options` | — |
| `GET …/{db}/dictionary` | `get_dictionary_handler` | GetConfig | read | `dictionary_text` | — |
| `GET …/{db}/all-fields` | `get_all_fields_handler` | AllFields | read | `all_fields` | — |
| `GET …/{db}/get-logs` | `get_logs_handler` | GetLogs | read | `get_logs` | reads `logs/*.log` |
| `DELETE …/{db}/clear-logs` | `clear_logs_handler` | ClearLogs | read | `clear_logs` | deletes `logs/*.log` |
| `GET …/{db}/disk-usage` | `disk_usage_handler` | Status | read | — (`compute_disk_usage`) | walks the directory |
| `POST /api/timings` | `timings_handler` | Status | — | — (`core_timing::report_filtered`) | — |
| `POST /api/users` | `create_user_handler` | CreateUser | — | — (`AuthService::create_user`) | — |
| `DELETE /api/users/{username}` | `delete_user_handler` | DeleteUser | — | — (`delete_user`) | — |
| `GET /api/users/list-users` | `list_users_handler` | ListUsers | — | — (`list_users`) | — |
| `POST /api/users/{username}/password` | `update_user_password_handler` | UpdatePwd | — | — (`update_user_password`) | — |
| `POST /api/users/{username}/roles` | `update_user_roles_handler` | UpdateRole | — | — (`update_user_roles`) | — |

---

## 4. Write operations

### 4.1 insert

```mermaid
sequenceDiagram
    autonumber
    participant H as insert_handler
    participant P as doc_parser
    participant M as ShardManager
    participant SH as ShardHandle
    participant T as shard thread
    participant D as ShardDb
    participant W as Wal
    participant DB as SearchDatabase
    participant ST as BinaryDocumentStore
    participant R as rayon
    participant IW as IndexWorker
    H->>P: spawn_blocking parse_documents(body, policy)
    Note over P: simd-json. An array of more than 10 documents is parsed on rayon.<br/>parse_one: to_vec (stored bytes), parse_into_node (policy fields only), extract_external_id (UUID for id_auto)
    P-->>H: ParseOutcome: docs, original indices, failures
    H->>M: insert(docs, user)
    M->>M: collect_leaf_values → update_all_fields_from_fields (all_fields.json)
    M->>M: shard_for(external_id) → one batch per shard
    loop one tokio task per shard, in parallel (JoinSet)
        M->>SH: insert(batch, user)
        SH->>T: ShardCmd::Insert on a crossbeam queue of 256, reply on a oneshot
        T->>D: insert(inputs, user)
        D->>W: wal_append_record(Create): bincode, fsync only in SyncEach mode
        D->>DB: put_documents_parallel(inputs, indexing_batch_size)
        loop every document
            DB->>DB: IndexPipeline::push: id already stored or in this batch → DuplicatePrimaryId<br/>allocate_internal_id (shard id + local sequence), index_document
        end
        DB->>ST: flush_batch → put_batch: append OP_PUT records, update locations, cache
        DB->>R: analyze_batch: tokenize, lowercase, stem, weights
        DB->>IW: AddIndexedDocuments with a deferred ack (PendingAck)
        D->>D: pending ≥ indexing_batch_size → start_checkpoint
        D-->>SH: InsertReport
    end
    M-->>H: merged InsertReport
    H-->>H: failure indices mapped back to the request array → BatchOutcome
```

**When the request returns:**

- The batch is in the WAL. It is fsynced only in `SyncEach` mode; `Manual` is the default for new databases.
- The batch is in the store's OS page cache. It is fsynced at the next checkpoint.
- The batch is queued for the index. An index error comes back on the next batch or at the checkpoint.

**When search sees it:** the index worker publishes a new snapshot at least every 100 documents or every 20 ms (section 4.2).

**Batching in `IndexPipeline::push`:** a batch is sent when it reaches `indexing_batch_size` (100,000 by default). It is also sent early once it holds 4,096 documents and the index worker is idle.

| Step | Function | File |
|---|---|---|
| Parse | `parse_documents` → `Json::into_document_inputs` → `parse_raw_items` → `parse_one` | `core-runtime/src/doc_parser.rs` |
| Fields | `ParsedNode::collect_leaf_values`, `ShardManager::update_all_fields_from_fields` | `core-storage/src/json_parse.rs`, `core-core/src/shard_manager.rs` |
| Route | `shard_for` (FNV-1a → fmix64 → jump consistent hash) | `core-core/src/lib.rs` |
| Queue | `ShardHandle::insert` → `call` → `shard_worker::run` | `core-core/src/shard_worker.rs` |
| Log | `ShardDb::insert` → `wal_append_record` → `Wal::append` | `core-core/src/shard_db.rs`, `core-storage/src/wal.rs` |
| Store + index | `put_documents_parallel` → `IndexPipeline::{push, flush_batch, finish}` | `core-storage/src/search_database.rs` |
| Flatten | `index_document` → `index_leaves`, `index_arrays`, `flatten_scalar_array` | `core-storage/src/json_indexing_helper.rs` |
| Analyse | `analyze_batch` → `IndexedDocument::analyze` → `add_weighted` | `core-index/src/document/analyzed.rs` |
| Hand over | `IndexWorker::add_indexed_documents_deferred` | `core-index/src/lsm/index_worker.rs` |

### 4.2 Inside the index worker: memtable to segment

```mermaid
flowchart TD
    A["AddIndexedDocuments<br/>analyzed batch from rayon"] --> B["stage_and_merge<br/>into a staging MemIndex"]
    B --> C["LsmIndex::merge_into_memtable<br/>active memtable"]
    C --> D{"memtable_size ≥ flush_threshold<br/>(128 MB)?"}
    D -- yes --> Q
    F["IndexCommand::Flush<br/>from a checkpoint"] --> Q["queue_flush<br/>seal → merge generations → freeze"]
    Q --> R["ImmutableSegment in memory<br/>searchable at once"]
    R --> S["FlushQueue → segment-writer thread"]
    S --> T["background pool: write_segment<br/>segment-K.idx, fsync, DiskSegment::open (mmap)"]
    T --> U["IndexCommand::SegmentWritten → complete_flush"]
    U --> V["manifest::append_segment (fsync)<br/>Memory handle replaced by Disk handle"]
    V --> X["release_flush_waiters → Flush ack"]
    C -.-> P
    D -- no --> P
    U -.-> P
    P["publish triggers: 100 docs · 20 ms<br/>delete · flush · compaction · vectors"] --> Y["publish_snapshot: seal the memtable into generations<br/>IndexSnapshot = memtable + generations + segments + deletes + vectors"]
    Y --> Z["SharedIndexSnapshot (ArcSwap)<br/>read by every search"]
    DEL["IndexCommand::DeleteDocument"] --> DL["LsmIndex::delete_document<br/>DeleteSet + append to deletes.txt"]
    DL --> P
```

- `seal` moves the active memtable into a list of generations, merging generations of similar size. A snapshot then shares the generations instead of copying the memtable.
- Deleted ids live in a `DeleteSet` that every lookup filters. They leave the files only when a compaction merges every segment.

### 4.3 Checkpoints, the WAL and durability

```mermaid
flowchart TD
    W1["write command<br/>insert, upsert, replace, delete"] --> W2["Wal::append<br/>SyncEach: fsync now · Manual: page cache only"]
    W2 --> W3["apply to the store and the index"]
    W3 --> C0{"pending ≥ indexing_batch_size?"}
    I0["shard thread idle, polls every 1 s<br/>ShardDb::maybe_idle_flush"] --> I1{"pending > 0, no checkpoint running,<br/>quiet for 2 s?"}
    C0 -- yes --> C1
    I1 -- yes --> C1["start_checkpoint"]
    C1 --> C2["reap finished checkpoints<br/>wait for all but the newest"]
    C2 --> C3["Wal::rotate<br/>fsync the closed segment, open the next one"]
    C3 --> C4["SearchDatabase::start_flush<br/>store.sync, then IndexWorker Flush (deferred)"]
    C4 --> C5["PendingCheckpoint: through_segment + FlushTicket"]
    C5 --> C6["later reap or wait → finish_checkpoint"]
    C6 --> C7{"flushed?"}
    C7 -- yes --> C8["Wal::remove_through(segment)<br/>publish_stats"]
    C7 -- no --> C9["failed = true<br/>writes refused, WAL kept for the replay"]
    S0["stop or shutdown"] --> S1["stop the background worker → wait_checkpoints → SearchDatabase::shutdown"]
    S1 --> S2["save_maps → documents.maps.bin<br/>Wal::reset → SharedShardState::release"]
```

Checkpoints are double-buffered. A new one starts while the previous one is still writing its segment, and only checkpoints older than that are waited for. That keeps unflushed data to about three checkpoint intervals.

### 4.4 upsert, replace, partial-replace, delete

```mermaid
flowchart TD
    subgraph entry["handlers"]
        U["upsert_document_handler"] --> PD["doc_parser::parse_documents"]
        R["replace_document_handler"] --> PD
        PR["partial_replace_handler"] --> RO["ShardManager::retrieve_one<br/>one id after another"]
        RO --> MP["parse_partial_replace_to_inputs<br/>apply_merge_patch → parse_into_node → to_vec"]
        DEL["delete_document_handler"] --> DC["DeleteCommand::parse<br/>array of ids"]
    end
    PD --> MU["ShardManager::upsert or replace<br/>update_all_fields_from_fields · shard_for"]
    MP --> MR["ShardManager::replace"]
    DC --> MD["ShardManager::delete · shard_for"]
    MU --> SC["ShardCmd::Upsert or Replace"]
    MR --> SC
    MD --> SD["ShardCmd::Delete"]
    SC --> WA["ShardDb: wal_append_record(Upsert or Replace)"]
    SD --> WD["ShardDb: wal_append_record(Delete)"]
    WA --> L1["for each document: store.get(id)<br/>replace with no stored document → NotFound"]
    L1 --> UD["SearchDatabase::upsert_document<br/>allocate a new internal id"]
    UD --> D1["IndexWorker::delete_document_wait(old id)<br/>tombstone, snapshot published"]
    D1 --> A1["IndexWorker::add_indexed_document_wait(new version)"]
    A1 --> P1["store.put: new version appended<br/>the old bytes become dead space"]
    WD --> L2["for each id: store.get(id)<br/>missing → NotFound"]
    L2 --> DD["SearchDatabase::delete_document<br/>delete_document_wait + store.delete (OP_DELETE)"]
    P1 --> CK["pending ≥ batch size → start_checkpoint"]
    DD --> CK
```

An update never changes a document in place: it writes a new version under a new internal id and tombstones the old one. Insert works in batches; these four operations go one document at a time, with one (delete) or two (the others) synchronous round trips to the index worker per document.

### 4.5 Shard start and crash recovery

```mermaid
flowchart TD
    S["ShardDb::start"] --> A["LsmIndex::persistent(index/)<br/>manifest.txt, deletes.txt, mmap every segment, attach .vec files"]
    A --> B["BinaryDocumentStore::open_with_maps(documents/)"]
    B --> C{"documents.maps.bin readable?"}
    C -- yes --> C1["load the id maps from it"]
    C -- no --> C2["scan every seg_*.bin<br/>OP_PUT and OP_DELETE records"]
    C1 --> D["SearchDatabase::with_shard_policy_and_snapshot<br/>next_local_id = largest stored internal id + 1<br/>IndexWorker::start publishes the first snapshot"]
    C2 --> D
    D --> E["Wal::replay_all<br/>every segment still present, oldest first"]
    E --> F{"record"}
    F -- Create --> F1["stored, same bytes → upsert_document (re-index)<br/>stored, other bytes → keep it<br/>not stored → put_documents_parallel"]
    F -- "Upsert or Replace" --> F2["upsert_document"]
    F -- Delete --> F3["delete_document"]
    F -- Clear --> F4["ignored"]
    F1 --> G["start_background · publish_stats<br/>report_misplaced_documents"]
    F2 --> G
    F3 --> G
    F4 --> G
```

`Wal::open` cuts a torn record off the end of the newest segment. It refuses to open if a damaged record sits in front of valid ones, because that is corruption, not a torn write. Replayed records are not checkpointed straight away: `pending` is set, so the next idle flush checkpoints them.

### 4.6 Background work: compaction, embedding, store compaction, backups

```mermaid
flowchart TD
    subgraph bgw["shard-background thread (BackgroundWorker), one per shard"]
        L1["run_compaction_cycle"] --> L2["IndexCommand::PlanCompaction → LsmIndex::plan_compaction<br/>quiet for idle_merge_after and all on disk: merge everything (merge_all_due) or a tiered window<br/>otherwise, at compact_when_segments_at_least: tiered_window, or cheapest_window above max_segments"]
        L2 -->|"job"| L3["background pool: compact_segments_streaming<br/>k-way term merge, deleted documents dropped<br/>compact_vectors merges the .vec files"]
        L3 --> L4["IndexCommand::InstallCompaction<br/>swap handles · compact_manifest · delete inputs<br/>clear tombstones if every segment was merged"]
        L4 -->|"installed: check again"| L1
        L2 -->|"nothing to merge"| E0["embed_once"]
        E0 --> E1{"vector fields? load settled?<br/>model lease free?"}
        E1 -- yes --> E2["EmbeddingJob::step: the largest segment with missing vectors<br/>load_text from the store → embed_isolating → write_vectors → InstallVectors"]
        E1 -- no --> SL["sleep compaction_interval (30 s)"]
        E2 --> L1
        SL --> L1
    end
    subgraph scw["segment-compaction thread, one per shard (document store)"]
        S1["ShardCmd::PlanSegmentCompaction<br/>store segments with a dead ratio ≥ dead_file_treshold (0.5)"] --> S2["background pool: run_segment_compaction<br/>copy live records, 64 MB/s, at most 2 at once"]
        S2 --> S3["ShardCmd::InstallSegmentCompaction<br/>rename tmp, move locations, save_maps, delete old segments"]
        S3 --> S4["sleep compaction_interval"] --> S1
    end
    subgraph bs["backup scheduler, one tokio task per database"]
        B1["intervals: incremental 1 h, full 24 h"] --> B2["try_start_backup → backup_full or backup_incremental"]
        B2 --> B3["delete_backups_old (backup_lifetime, 7 days)"]
    end
```

- **Compaction comes first.** Embedding runs only when compaction has nothing to do.
- **Bulk loads.** With `wait_for_load`, embedding waits until the load has settled into one merged segment (`LsmIndex::settling`). The shard is then embedded once, not segment by segment.
- **Embedding rounds.** A round handles at most 10,000 documents within 120 s. A text the model rejects is skipped, and `embed_isolating` splits the batch until it finds that text.

### 4.7 Policy, config and dictionary changes

```mermaid
flowchart LR
    SP["set_policy_handler<br/>parse_policy (serde_json)"] --> SPA["ShardManager::set_policy_all<br/>validate · resolve (xpath_registry.json)"]
    SPA --> SPS["every shard: ShardCmd::SetPolicy<br/>ShardDb::set_policy → SearchDatabase::set_policy<br/>background worker restarted"]
    SPS --> SPF["policy.save (policy.json)<br/>update_all_fields_from_policy"]
    SPF -.-> RI["documents already indexed keep their old analysis until a reindex"]
    SC["set_config_handler<br/>toml → DatabaseOptions"] --> SCA["ShardManager::set_options_all<br/>config.toml saved first"]
    SCA --> SCS["every shard: ShardCmd::SetConfig<br/>ShardDb::set_options stores the struct"]
    SD["set_dictionary_handler<br/>DictionaryDocument::parse"] --> SDA["ShardManager::set_dictionary<br/>spawn_blocking SynonymManager::replace_document<br/>compile, save dictionary.toml, swap the Arc"]
    RD["reset_dictionary_handler"] --> RDA["ShardManager::reload_dictionary<br/>SynonymManager::reload"]
    SDA -.-> QQ["next search: synonyms.snapshot() in compile_query"]
    RDA -.-> QQ
```

### 4.8 Database lifecycle

```mermaid
flowchart TD
    subgraph boot["server boot: main"]
        b1["parse_args → load_or_init_settings → validate_settings"] --> b2["init_synonyms (CorelamoDictionary.toml)<br/>init_models (ModelRegistry)"]
        b2 --> b3["sweep_trash: remove .deleting-* directories"]
        b3 --> b4["load_saved_shard_managers<br/>ShardManager::load(dir, true) for every database directory"]
        b4 --> b5["start_backup_scheduler · DbSlot::live → Databases"]
        b5 --> b6["AuthService::bootstrap (users store) · axum::serve"]
    end
    subgraph create["create-database"]
        c1["normalize + validate the name<br/>shard_count 1 to 128, default 4"] --> c2["Databases::reserve → slot Creating"]
        c2 --> c3["spawn_blocking ShardManager::create<br/>policy.json, config.toml, all_fields.json, dictionary.toml<br/>ShardDb::create_shard + shard_worker::spawn per shard"]
        c3 --> c4["boot replies → start_backup_scheduler → set_live"]
        c3 -->|"error"| c5["remove the directory · Databases::remove"]
    end
    subgraph runstate["start · stop · restart"]
        r1["start: reload policy.json and config.toml<br/>ShardCmd::Start → apply_config + ShardDb::start"]
        r2["stop: ShardCmd::Stop → ShardDb::stop"]
        r3["restart: stop, then start"]
    end
    subgraph clear["clear-database"]
        k1["all_fields reset → ShardCmd::Clear"] --> k2["ShardDb::clear: WAL Clear record · stop background · shut the index<br/>delete index/, documents/, index.new/, index.old/, maps · Wal::reset"]
        k2 --> k3["reopen an empty store and index if it was running"]
    end
    subgraph del["delete-database"]
        d1["slot.gate write · slot Deleting"] --> d2["ShardManager::shutdown<br/>ShardCmd::Shutdown, join the threads"]
        d2 --> d3["rename to .deleting-name-pid-nanos → remove_dir_all<br/>Databases::remove"]
    end
    subgraph ren["rename-database, stopped databases only"]
        n1["reserve the new name · slot Renaming · shutdown"] --> n2["fs::rename → ShardManager::load(new, false)"]
        n2 --> n3["new slot live, then the old slot removed<br/>rolled back if it does not open"]
    end
    subgraph down["server shutdown"]
        s1["SIGINT, SIGTERM, SIGHUP or SIGQUIT → graceful shutdown"] --> s2["ShardManager::shutdown for every live slot"]
    end
```

### 4.9 Reindex

```mermaid
sequenceDiagram
    autonumber
    participant H as reindex_handler
    participant M as ShardManager
    participant T as shard thread
    participant P as ReindexPool worker
    participant S as staging SearchDatabase (index.new)
    H->>M: spawn_blocking reindex() — the write gate is held only for this
    M->>M: DbStats::begin_reindex (503 Busy if one is running)
    loop every shard
        M->>T: ShardCmd::PrepareReindex
        M->>P: submit PendingReindexJob
    end
    H-->>H: 200 reindex started, poll /status
    T->>T: prepare_reindex: flush (checkpoint), stop the background worker, generation + 1
    T-->>P: ReindexParams: policy, options, WAL watermark, document count
    P->>S: build_staging_index: BinaryDocumentStore::open (full scan), LsmIndex::persistent(index.new)
    S->>S: reindex_existing_documents: for_each_document → parse_source_into_node → index_document
    S->>S: publish_window: build_segments_parallel → add_segment_wait
    P->>P: carry_vectors: copy the rows of surviving documents into staging .vec files
    P->>T: ShardCmd::CommitReindex
    T->>T: commit_reindex: generation check, shut the live index, index → index.old, index.new → index, start(), remove index.old
    T-->>P: ok → finish_shard_reindex
    Note over T,P: failed or cancelled → ShardCmd::ReindexAbandoned → background worker restarted
```

### 4.10 Backup and restore

```mermaid
sequenceDiagram
    autonumber
    participant H as backup handlers
    participant M as ShardManager
    participant T as shard thread
    participant B as BackupManager
    H->>M: try_start_backup (one at a time)
    H-->>H: 200 backup started — the spawned task keeps the read gate
    alt full backup
        M->>M: backups/full_TIME: gzip config, policy, xpath registry, all_fields, dictionary
        M->>T: ShardCmd::BackupFull, all shards in parallel
        T->>T: flush, stop the background worker
        T->>B: create_full_backup: tar.gz of index/ and documents/ on 2 threads, manifest.json
        B->>B: remember the last segment and offset, delete the previous incremental chain
        T->>T: restart the background worker
    else incremental backup
        M->>T: ShardCmd::BackupIncremental (needs an earlier backup)
        T->>B: create_incremental_backup: document segment bytes written since the last backup
    end
    M-->>H: finish_backup(ok)
    Note over H,B: restore-backup/{id}: write gate, try_start_restore, ShardCmd::Restore per shard<br/>ShardDb::restore_backup: stop → restore_chain (check the chain, unpack the full backup,<br/>append the incrementals, delete documents.maps.bin) → ShardManager::start
```

### 4.11 Users and tokens

```mermaid
flowchart LR
    LG["POST /api/login"] --> LA["AuthService::login<br/>(auth write lock)"]
    LA --> LV["UserDatabase::verify<br/>Argon2 check against users/documents"]
    LV --> LT["TokenStore::issue<br/>256 random bits, stored as SHA-256, 24 h"]
    LT --> LR2["token in the response"]
    RQ["every protected request"] --> RA["auth_middleware → AuthService::authenticate<br/>(auth read lock)"]
    RA --> RU["TokenStore::resolve_username → UserDatabase::load_principal (roles)"]
    RU --> RC2["handler: AuthService::check(principal, permission)<br/>PolicyStore role permissions"]
    UW["create / delete user, password, roles"] --> UP["UserDatabase::put_user<br/>SearchDatabase::put_document (StoreOnly)"]
    BT["server boot"] --> BA["AuthService::bootstrap<br/>add_user admin / secret"]
```

---

## 5. Search commands

### 5.1 search, end to end

```mermaid
sequenceDiagram
    autonumber
    participant H as search_handler
    participant M as ShardManager::search
    participant Q as core-query
    participant E as embedder (blocking task)
    participant S as every shard (spawn_blocking)
    participant R as resolve_page
    H->>M: SearchCommand::parse (unknown fields rejected)
    M->>M: fetch = offset + docs (default 10)
    alt the query is only {vector: …}
        M->>M: search_vectors_only (section 5.10)
    else word search
        M->>Q: compile_query: parse_json_query → expand_synonyms → analyze_query, field contexts
        M->>Q: compile_filters · resolve_sorts
        M->>M: semantic_fields: plain text, 3+ words, vector fields at least 95% embedded (or semantic true)
        M->>Q: RankPlan::cascade (plain text only) → without_fuzzy
        M-)E: spawn_vector_search(text, FUSION_DEPTH 100, filters)
        M->>M: highlight fields + collect_highlight_matchers
        loop pass 1, and pass 2 only when a typed word is in no document
            M->>S: prepare_search: pin the snapshot, QueryExecutor::prepare (posting lists + statistics)
            S-->>M: PreparedShardSearch → CorpusStats::merge
        end
        M->>S: rank_top_k(word_fetch) or rank_sorted(window 1000 to 5000)
        S->>S: filter_doc_ids → QueryExecutor::rank (rank_cascade or rank_retrieve)
        S-->>M: ShardRankedResult: total, hits, sort bounds
        E--)M: vector hits, or nothing on any failure
        M->>M: sort by (tier, score, doc id) · fuse_keeping_named or fuse_rrf · order_blended or order_strict · truncate to fetch
        M->>R: resolve_page(hits, offset, limit)
        R->>S: resolve_hits_direct per shard: internal id → external id → document
        R->>R: highlight_text per hit (spawn_blocking)
        R-->>M: SearchDocumentHit list + TotalHits (capped at 1000)
    end
    M-->>H: hits
    H-->>H: record_search · SearchResponse → raw JSON envelope
```

**Why two passes.** Scores must not depend on which shard holds a document. So every shard first reports its document frequencies and field totals, and all shards then rank with the merged `CorpusStats`. Each shard ranks from the snapshot it pinned in `prepare_search`, so the statistics and the ranking see the same writes.

| Step | Function | File |
|---|---|---|
| Parse | `SearchCommand::parse` → `parse_json_command` | `core-protocol/src/command_reponse_definitions.rs` |
| Compile | `compile_query`, `compile_filters`, `resolve_sorts` | `core-query/src/resolver.rs`, `core-core/src/shard_manager_helpers.rs` |
| Plan | `RankPlan::cascade`, `without_fuzzy`, `stopping_after` | `core-query/src/planner.rs` |
| Statistics | `ShardHandle::prepare_search` → `QueryExecutor::prepare` → `prepare_leaves`; `CorpusStats::merge` | `core-core/src/shard_worker.rs`, `core-query/src/executor.rs`, `core-query/src/corpus_stats.rs` |
| Rank | `rank_top_k` / `rank_sorted` → `rank_candidates` → `filter_doc_ids` + `rank` | `core-core/src/shard_worker.rs`, `core-query/src/executor.rs` |
| Vectors | `spawn_vector_search` → `Embedder::embed_query` → `ShardHandle::vector_search` → `merge_hits` | `core-core/src/shard_manager.rs` |
| Merge | `hits_cmp`, `fuse_keeping_named`, `fuse_rrf`, `fold_sort_bounds`, `order_blended`, `order_strict` | `core-core/src/shard_manager.rs`, `shard_manager_helpers.rs` |
| Page | `resolve_page` → `resolve_hits_direct` → `SharedShardState::get_document` → `project_document` | `core-core/src/shard_manager.rs`, `shard_worker.rs`, `shared_state.rs` |
| Highlight | `field_texts`, `highlight_text` | `core-query/src/highlight.rs` |
| Respond | `SearchResponse::to_raw_json`, `envelope_raw` | `core-protocol/…`, `core-runtime/src/http_response.rs` |

### 5.2 Query compilation

```mermaid
flowchart TD
    A["SearchCommand.query (JSON)"] --> B{"blank: empty string or empty object?"}
    B -- yes --> B1["no query: filters only<br/>400 if there are no filters either"]
    B -- no --> C["reject_filter_only_operators<br/>range and same_element only work as filters"]
    C --> D["parse_json_query"]
    D --> D1["string: match_all, or classify_word<br/>→ Term, Prefix or Wildcard"]
    D --> D2["object: AND / OR / WAND (array or words)<br/>term · exact · phrase · fuzzy"]
    D1 --> E["expand_synonyms with the database dictionary snapshot<br/>known spans → Query::Synonym with weighted forms"]
    D2 --> E
    E --> F["analyze_query: lowercase, stem, drop stopwords<br/>a term that splits → And of terms · phrase offsets kept"]
    F --> G["Query AST"]
    A2["search_fields"] --> HH{"given?"}
    HH -- yes --> H1["resolve_search_fields<br/>leaves of each field, searchable and exact checks"]
    HH -- no --> H2["policy.searchable_fields()"]
    H1 --> I["FieldCtx list: xpath, exact_xpath, row_keyed"]
    H2 --> I
```

The analyzer is the same everywhere: `WordDelimiterTokenizer` → drop tokens over 40 characters → lowercase → seven stopwords (the, a, of, in, to, and, is) → cached English stemmer.

### 5.3 The rank plan (cascade tiers)

A cascade is planned only when the query is a plain string. A JSON query (`AND`, `term`, `exact`, …) gets an empty plan and goes straight to `rank_retrieve`.

```mermaid
flowchart LR
    T0["Name<br/>an exact field whose whole value is the query or a dictionary form<br/>level 0 as written, level 1 without a qualifier"] --> T1["Exact<br/>only when the query has capitals"]
    T1 --> T2["Phrase<br/>2+ words, in typed order"]
    T2 --> T3["Fuzzy<br/>kept in the plan only if a typed word is in no document<br/>(checked on the merged statistics of every shard)"]
    T3 --> T4["All<br/>every word or a synonym · flat cross_fields queries:<br/>one coverage pool (≥ 50% of the idf, 200 hits) + name bonus + density"]
    T4 --> T5["AllButOne<br/>3 to 7 words"]
    T5 --> T6["Any<br/>2+ words · pool of 1000 · ordered by words matched"]
```

- **Tier numbers.** Hits of the n-th tier are numbered from `n × 16`. The Name tier adds its level (0 or 1), and the Any tier adds the number of missing words. That number sorts first everywhere: the shard merge, the pages and semantic fusion.
- **Stopping.** The cascade stops at k hits, or at `stop_after` (the sort window or the fetch). A document appears once, at the best tier that found it.
- **Fusion.** The "named" tiers in front (Name, Exact) stay above semantic fusion: `named_tier_limit`.

### 5.4 Per-shard ranking: rank_cascade

```mermaid
flowchart TD
    A["QueryExecutor::rank"] --> B{"plan has tiers?"}
    B -- no --> RR["rank_retrieve(query)"]
    B -- yes --> C["rank_cascade"]
    C --> D["pick the shared query (cross_fields, non-flat)<br/>and the pool parts (flat cross_fields)"]
    D --> E["next tier, while fewer than k hits"]
    E --> N{"tier"}
    N -- Name --> N1["name_docs: NAME_KEY / QUALIFIED_NAME_KEY in the exact field<br/>ranked(score_with) on those documents"]
    N -- Exact --> N2["ranked(Query::Exact)"]
    N -- Phrase --> N3["phrase_docs → ranked(score_with) on those documents<br/>skipped when the pool runs"]
    N -- Fuzzy --> N4["all_words_known? skip<br/>else ranked(Query::Fuzzy) → execute_scored_fuzzy"]
    N -- All --> N5["pool: execute_grouped_retrieval(WAND, coverage 0.5) + NAME_BONUS<br/>else ranked(query) · then apply_density"]
    N -- AllButOne --> N6["OR of the ANDs that leave one word out<br/>skipped when the pool runs"]
    N -- Any --> N7["ranked(WAND, pool 1000) → order_by_words_matched"]
    N1 & N2 & N3 & N4 & N5 & N6 & N7 --> F["drop documents already seen<br/>tier = index × 16, + level or words missing"]
    F --> E
```

`execute_scored_fuzzy` handles each typed word on its own:

1. `fuzzy_options` sets the edit budget: 0 for numbers, otherwise from `default_max_edits`.
2. `fuzzy_candidates` collects the candidate words.
3. `select_expansions` picks at most 3 of them with the noisy-channel score.
4. Each expansion's postings get a BM25 score multiplied by `fuzzy_decay(edits)`, and only the best expansion counts in each field.
5. A document must match every word.

### 5.5 rank_retrieve and the WAND paths

```mermaid
flowchart TD
    A["rank_retrieve(query, ctxs, k, restrict, match_mode)"] --> B{"query"}
    B -- none --> B1["filters only: allowed documents, score 0"]
    B -- match_all --> B2["allowed documents, or every live id in doc_range"]
    B -- other --> C{"match_mode"}
    C -- best_fields --> D["execute_top_k_retrieval on the plain fields<br/>Term or WAND of terms → wand_top_k_multi_field<br/>AND of terms → conjunctive_top_k_multi_field"]
    D -->|"other shapes"| D2["execute_grouped_retrieval per field<br/>wand_top_k_grouped / conjunctive_top_k_grouped"]
    D --> D3["row-keyed fields: rank_single_field → evaluate"]
    D2 --> D3
    C -- cross_fields --> E{"WAND or one term?"}
    E -- yes --> D
    E -- no --> F{"plain fields and a flat query?"}
    F -- yes --> F1["execute_grouped_retrieval, cross_fields"]
    F -- no --> F2["cross_field_hits → evaluate(Rank)<br/>leaf scoring, AND / OR / synonym / fuzzy trees"]
    D3 --> G["top_k_from_hits: tier, score, doc id"]
    F1 --> G
    F2 --> G
    B1 --> G
    B2 --> G
```

`evaluate` has two modes:

- **`Filter`** returns document ids. Filters use it.
- **`Rank`** returns scored postings. AND intersects its parts, smallest first. OR and WAND add up. A synonym group keeps the best weighted form for each document.

### 5.6 How a score is made

| Part | Formula | Where |
|---|---|---|
| Posting weight | `$weight.min` + extra occurrences of the term in the field, capped at `$weight.max` | `add_weighted` (`analyzed.rs`) |
| BM25 | `weight × ln((N − df + 0.5)/(df + 0.5) + 1) × (tf·(k1+1)/(tf + k1·norm) + 1)`, k1 1.2, b 0.75, ×1000 as an integer | `bm25_score` (`scorer.rs`) |
| Statistics | N, df and average length from `CorpusStats` (all shards); the document's length from its own shard | `ScoringStats` (`corpus_stats.rs`) |
| Fields | the scores of every field add up (cross_fields: the best form of each part in each field) | `score_leaf`, `wand.rs` |
| Synonyms | form score × form weight / 1000 · a non-typed form gets an idf no larger than the typed word's | `eval_synonym`, `clause_forms` |
| Fuzzy | × 1 / (1 + edits) | `fuzzy_decay` |
| Coverage pool | only documents holding ≥ 50% of the query's idf · score × (covered / all)² | `wand_top_k_grouped` |
| Density (All tier) | × (1 + 0.5 × closeness × share of the words); out of order × 0.8 | `apply_density` |
| Name bonus (pool) | × (1 + 1.5 × the share of the query's idf the name holds) | `rank_cascade` |
| Order | tier first, then score, then doc id | `hits_cmp`, `TopHit` |

### 5.7 Filters

```mermaid
flowchart LR
    A["filters: field → value"] --> B["compile_filters · field_by_path"]
    B --> C{"value"}
    C -- "same_element" --> C1["resolve_same_element<br/>clauses per subfield, nested arrays → SameElement + binding"]
    C -- "range" --> C2["parse_numeric_range → Query::Range"]
    C -- "true / false" --> C3["Query::Bool"]
    C -- "anything else" --> C4["parse_json_query + analyze_query"]
    C1 & C2 & C3 & C4 --> D["FieldQuery per filter"]
    D --> E["every shard: filter_doc_ids<br/>evaluate(Filter) → ids, array rows → documents, AND of all filters"]
    E --> F["restrict set for ranking and for vector search"]
```

### 5.8 Sorting

```mermaid
flowchart TD
    A["sort"] --> B["resolve_sorts: numeric or bool fields<br/>blend ratios add up to at most 100 · one field alone may leave it out (100)"]
    B --> C["every shard: rank_sorted<br/>window = fetch × 50, 1000 to 5000<br/>sort keys: numeric_value or bool_value · per-shard min/max"]
    C --> D["fold_sort_bounds across shards"]
    D --> E{"mode"}
    E -- blend --> E1["vector hits? fuse_rrf without vector-only documents<br/>order_blended: (100 − Σ ratio) × score / best score + Σ ratio × normalised key"]
    E -- strict --> E2["order_strict: tier, then the keys in order, then score, then doc id<br/>semantic search is off for strict"]
```

### 5.9 Hybrid search (semantic fusion)

```mermaid
flowchart TD
    A["word hits sorted by (tier, score)"] --> B["truncate to word_fetch (at least 100)"]
    V["vector hits: top 100 over every shard and vector field"] --> C
    B --> C["fuse_keeping_named(items, vectors, named_tier_limit)"]
    C --> D["hits below named_limit (Name and Exact tiers)<br/>stay first, in order"]
    C --> E["the rest + vector hits not already kept → fuse_rrf<br/>Σ 1 / (60 + rank + 1), scaled so the best is 1.0<br/>documents only the vectors found are added"]
    D --> F["named hits, then fused hits (tier = named_limit)"]
    E --> F
```

It runs automatically when all of these hold: the query is plain text of three or more words, the database has `$vector` fields, those fields are at least 95% embedded (or complete), and the sort is not strict. `semantic: true` skips the word-count and embedding checks (a strict sort still turns it off), and `semantic: false` turns it off.

### 5.10 Vector-only search

```mermaid
flowchart LR
    A["query: {vector: text} or {vector: {text, field}}"] --> B["no sort · compile_filters<br/>vector_xpaths (field or search_fields)"]
    B --> C["spawn_vector_search<br/>default_embedder → embed_query (L2-normalised)"]
    C --> D["every shard on a scoped thread: ShardHandle::vector_search<br/>filter_doc_ids on the same snapshot → IndexSnapshot::vector_search<br/>exact int8 dot-product scan of each segment's .vec file"]
    D --> E["merge_hits, k = min(fetch, 1000)"]
    E --> F["resolve_page, no highlights"]
```

### 5.11 Highlighting

```mermaid
flowchart LR
    A["highlight.fields"] --> B["policy.field_by_path → full paths"]
    Q["resolved Query"] --> M["collect_highlight_matchers<br/>Term/Prefix → Prefix · Wildcard · Exact · Phrase · Fuzzy (FuzzyMatcher)"]
    B --> H
    M --> H["after the page is resolved, spawn_blocking:<br/>DocumentOut::to_value → field_texts(path)"]
    H --> T["highlight_text → find_ranges → merge_ranges"]
    T --> F["fragments_by_sentence or fragments_by_chars<br/>fragment_size 150 · 3 fragments · em tags"]
    F --> O["SearchDocumentHit.highlights"]
```

### 5.12 did-you-mean

```mermaid
sequenceDiagram
    autonumber
    participant H as did_you_mean_handler
    participant M as ShardManager::did_you_mean
    participant S as every shard (spawn_blocking)
    H->>M: DidYouMeanRequest: value, search_fields, did_you_mean_count (3), fuzziness
    M->>M: xpaths: resolve_suggest_xpaths or searchable_xpaths · parse_fuzziness · prefix 0
    M->>M: fuzzable_words(value): the analysed form of each typed word
    M->>S: suggest_direct: snapshot.fuzzy_expansions(word, xpath, fuzzy_options)
    S-->>M: expansions per word: term, edits, doc_freq
    M->>M: merge per term (fewest edits, summed doc_freq) → select_expansions (noisy-channel score)
    M->>M: rebuild the sentence: a word whose best expansion is itself stays as typed
    M-->>H: DidYouMeanReport: original, corrected, words with suggestions
```

### 5.13 info-words

```mermaid
flowchart LR
    A["InfoWordsRequest.words"] --> B["ShardManager::info_words<br/>policy.searchable_xpaths()"]
    B --> C["every shard (spawn_blocking): info_words_direct<br/>Analyzer::analyze(word) → each token × each field → snapshot.lookup"]
    C --> D["per word: occurrences (positions) + distinct documents"]
    D --> E["summed over shards → WordStats list"]
```

---

## 6. Document retrieval: retrieve, lookup, search hits

```mermaid
flowchart TD
    subgraph retrieve["POST retrieve: the stored bytes"]
        r1["RetrieveCommand: array of ids"] --> r2["ShardManager::retrieve<br/>shard_for → group by shard"]
        r2 --> r3["shards one after another: get_document_direct<br/>ids one after another"]
        r3 --> r4["back in request order"]
        r4 --> r5["convert_from_storage: keep the documents stored in the request format"]
        r5 --> r6["RetrieveResponse: documents, not_found, skipped_ids"]
    end
    subgraph lookup["POST lookup: projected documents"]
        l1["LookupCommand: ids, return_fields"] --> l2["ShardManager::lookup<br/>group by shard, tokio::spawn per shard"]
        l2 --> l3["lookup_direct: get_document → project_document"]
        l3 --> l4["back in request order → LookupResponse<br/>raw bytes when nothing has to be stripped"]
    end
    subgraph hits["search results"]
        h1["page of SearchHit (internal ids)"] --> h2["group by shard_of(doc_id)"]
        h2 --> h3["resolve_hits_direct: internal_to_external<br/>get_document per hit (JoinSet)"]
        h3 --> h4["project_document → SearchDocumentHit, in rank order"]
    end
    r3 --> G
    l3 --> G
    h3 --> G
    G["SharedShardState::get_document(external id)"] --> G1{"in the moka cache<br/>(10,000 documents)?"}
    G1 -- yes --> OUT["StoredDocument"]
    G1 -- no --> G2["locations map → segment + offset"]
    G2 --> G3["spawn_blocking read_document_at_path<br/>open seg_*.bin, seek, decode"]
    G3 --> G4["put it in the cache"] --> OUT
    P["project_document"] --> P1{"return_fields given, or hidden fields in the policy?"}
    P1 -- no --> P2["DocumentOut::Raw: the stored bytes, no copy"]
    P1 -- yes --> P3["parse JSON, prune by return_fields, then the policy list flag<br/>DocumentOut::Json"]
```

- Every path checks `ensure_readable` first: the shard must be running, not clearing and not restoring.
- A document is always found through `shard_for(external id)`. A document stored in the wrong shard (after a shard-count change, say) cannot be reached by id; `report_misplaced_documents` logs those at start.
- The store and `SharedShardState` share one cache and one set of maps. Writes refresh them, and store compaction moves the locations.

---

## 7. Read-only admin endpoints

| Endpoint | Where the data comes from |
|---|---|
| `status` | `ShardManager::stats` → `DbStats::snapshot`: atomics only, never waits for a shard |
| `list-databases` | `Databases::list` + `all_running` |
| `get-policy` | `ShardManager::policy` → `serialize_policy` |
| `get-config` | `ShardManager::options` → TOML |
| `dictionary` | `SynonymManager::config_text` |
| `all-fields` | `AllFields` (all_fields.json): every field path seen in an inserted document |
| `get-logs` | every shard's `logs/*.log`, optional date filter, merged and sorted by timestamp |
| `disk-usage` | `compute_disk_usage` walks the database directory |
| `list-backups` | every shard's `backups/*/shard-N/manifest.json`, merged by backup id |
| `timings` | `core_timing::report_filtered` (needs the `timing` feature) |

---

## 8. Threads and channels

```mermaid
flowchart LR
    subgraph tokio["tokio runtime"]
        hw["HTTP handlers (async)"]
        bp["spawn_blocking pool<br/>parsing · prepare and rank per shard · highlights · disk reads"]
        sched["backup scheduler task per database"]
    end
    subgraph pershard["per shard"]
        st["shard-N thread<br/>ShardCmd: crossbeam, bounded 256"]
        iwt["index-worker thread<br/>IndexCommand: mpsc, unbounded"]
        swt["segment-writer thread"]
        bgt["shard-background thread<br/>compaction + embedding"]
        sct["segment-compaction thread<br/>document store"]
        snap["SharedShardState<br/>ArcSwap snapshot"]
    end
    subgraph global["process-wide"]
        bgpool["background rayon pool, one thread per core<br/>segment writes · compactions"]
        rayon["global rayon pool<br/>JSON parsing · batch analysis · staging segments"]
        reindex["ReindexPool: one worker per shard"]
        model["embedding model leases"]
    end
    hw -->|"command + oneshot reply"| st
    hw --> bp
    bp -->|"load"| snap
    iwt -->|"publish"| snap
    st --> iwt
    iwt --> swt --> bgpool
    bgt --> iwt
    bgt --> bgpool
    bgt --> model
    sct --> st
    sct --> bgpool
    st --> rayon
    reindex --> st
    sched --> st
```

---

## 9. Files on disk

```text
<root-path>/
├── CorelamoSettings.toml               server settings            load_or_init_settings
├── CorelamoDictionary.toml             default synonyms           init_synonyms
├── logs/                               program log                logger::program_logger
├── users/documents/seg_*.bin           users                      AuthService / UserDatabase
└── databases/
    ├── .deleting-<db>-<pid>-<nanos>/   half-deleted database      removed by sweep_trash at boot
    └── <db>/
        ├── config.toml                 DatabaseOptions            set-config
        ├── policy.json                 IndexPolicy                set-policy
        ├── xpath_registry.json         stable field ids           IndexPolicy::resolve
        ├── all_fields.json             every field path seen      update_all_fields_from_fields
        ├── dictionary.toml             database synonyms          set-dictionary
        ├── backups/
        │   ├── backup_state_shard-N.json            last backup id, segment, offset
        │   └── full_<time>/ or incr_<time>/
        │       ├── *.toml.gz                         database files (full backups)
        │       └── shard-N/  index.tar.gz + documents.tar.gz (full) or documents/ (incremental), manifest.json
        └── shards/shard-N/
            ├── wal/00000000000000000001.wal          WAL segments, one per checkpoint interval
            ├── documents/seg_00000.bin               append-only store, 128 MB segments
            ├── documents.maps.bin                    id → location maps (written on stop and after store compaction)
            ├── index/
            │   ├── manifest.txt                      live segments
            │   ├── deletes.txt                       tombstoned internal ids
            │   ├── segment-K.idx                     postings, FST dictionary, doc lengths, numeric, bool, array rows
            │   └── segment-K.<xpath>.vec             int8 vectors of a $vector field
            ├── index.new/  index.old/                reindex staging and swap
            └── logs/*.log                            shard log, one file per day
```

A segment file is `[header][postings][doc lengths][dictionary: one FST per field + term metadata][numeric fields][array rows][bool fields][footer]`, read through mmap. See `core-index/src/disk/format.rs`.

---

## 10. Function index, by crate

**core-runtime**

| Function | Role |
|---|---|
| `main` | settings, logging, dictionaries, models, load databases, routes, layers, graceful shutdown |
| `request_context_middleware`, `auth_middleware`, `disabled_auth_middleware` | request id and format; token → `Principal` |
| `AppState::db_read`, `db_write` | registry lookup + gate |
| `handlers::*` | one per route (section 3) |
| `doc_parser::parse_documents`, `parse_one`, `extract_external_id`, `parse_partial_replace_to_inputs`, `convert_from_storage`, `parse_policy`, `serialize_policy` | request bodies ↔ `DocumentInput` / `StoredDocument` |
| `Databases::{get, reserve, insert, remove, list}`, `DbSlot::{read, write, manager, set_live, set_state}` | database registry and lifecycle state |
| `load_saved_shard_managers`, `validate_db_name`, `normalize_db_name`, `trash_dir_for`, `sweep_trash`, `compute_disk_usage` | database directories |
| `HttpOk`, `HttpError`, `BatchOutcome`, `envelope_raw` | response envelopes |

**core-protocol**

| Function | Role |
|---|---|
| `Command::parse` (SearchCommand, RetrieveCommand, LookupCommand, DeleteCommand, PartialReplaceCommand, …), `describe_parse_error` | JSON → commands, with "did you mean" for unknown fields |
| `SearchResponse`, `LookupResponse`, `RetrieveResponse`: `to_json`, `to_raw_json`, `extra_fields` | response bodies |
| `DocumentOut::{Raw, Json}` | a stored document as bytes or as a pruned value |

**core-core**

| Function | Role |
|---|---|
| `ShardManager::{create, load, start, stop, restart, shutdown}` | database lifecycle |
| `ShardManager::{insert, upsert, replace, delete}` | route by `shard_for`, fan out, merge reports |
| `ShardManager::{retrieve, retrieve_one, lookup}` | reads by id |
| `ShardManager::{search, search_vectors_only, resolve_page, did_you_mean, info_words}` | search commands |
| `fuse_keeping_named`, `fuse_rrf`, `vector_request`, `vector_xpaths`, `semantic_fields`, `spawn_vector_search` | hybrid and vector search |
| `ShardManager::{set_policy_all, set_options_all, set_dictionary, reload_dictionary, reindex, abort_reindex}` | configuration |
| `ShardManager::{backup_full, backup_incremental, restore_backup, list_backups, delete_backup, start_backup_scheduler}` | backups |
| `shard_for`, `stable_hash64`, `jump_consistent_hash` | document → shard |
| `compile_filters`, `resolve_sorts`, `fold_sort_bounds`, `order_blended`, `order_strict` | filters and sorting (`shard_manager_helpers.rs`) |
| `shard_worker::spawn`, `run` | shard thread and its command loop |
| `ShardHandle::{call, insert, upsert, replace, delete, start, stop, clear, set_policy, set_config, backup_full, …}` | commands to the shard thread |
| `ShardHandle::{prepare_search, rank_top_k, rank_sorted, vector_search, get_document_direct, lookup_direct, resolve_hits_direct, suggest_direct, info_words_direct}` | direct reads |
| `ShardDb::{create_shard, load, start, stop, insert, upsert, replace, delete, clear, flush}` | shard writes and recovery |
| `ShardDb::{start_checkpoint, reap_checkpoints, wait_checkpoints, finish_checkpoint, maybe_idle_flush}` | checkpoints |
| `ShardDb::{prepare_reindex, commit_reindex, backup_full, backup_incremental, restore_backup, set_policy, set_options, start_background}` | maintenance |
| `SharedShardState::{get_document, read_document_by_doc_id, release}` | read path shared with the store |
| `BackgroundWorker` (`run_loop`, `embed_once`, `waiting_for_load`), `EmbeddingJob::{step, measure, next_task, embed_task}`, `embed_isolating`, `write_vectors` | compaction + embedding |
| `SegmentCompactionWorker::start` | document store compaction |
| `ReindexPool`, `worker_loop`, `build_staging_index`, `carry_vectors` | reindex |
| `DbStats` | metrics and progress |

**core-storage**

| Function | Role |
|---|---|
| `SearchDatabase::{put_documents_parallel, begin_import}`, `IndexPipeline::{push, flush_batch, finish}`, `analyze_batch` | batched insert |
| `SearchDatabase::{upsert_document, delete_document, get_document, lookup_documents}` | one-document writes and reads |
| `SearchDatabase::{start_flush, flush, shutdown, reindex_existing_documents}`, `FlushTicket` | flush, shutdown, rebuild |
| `parse_into_node`, `parse_source_into_node`, `ParsedNode::collect_leaf_values` | JSON → policy fields |
| `index_document` (`index_leaves`, `index_arrays`, `flatten_scalar_array`) | fields → `DocumentPart`s, numeric and bool points, array rows |
| `BinaryDocumentStore::{open, open_with_maps, put, put_batch, get, delete, sync, for_each_document, plan_compaction, install_segment_compaction}`, `run_segment_compaction`, `read_document_at_path`, `save_maps` | document store |
| `Wal::{open, append, rotate, remove_through, replay_all, reset}` | write-ahead log |
| `project_document`, `id_path_to_strip` | return_fields and hidden fields |

**core-index**

| Function | Role |
|---|---|
| `Analyzer::{for_each_token, analyze, analyze_query, name_key, name_terms}` | text analysis, name keys |
| `IndexedDocument::analyze` → `add_weighted` | positions + posting weights |
| `IndexWorker` (`run_index_worker`, `stage_and_merge`, `SegmentWriter`), `PendingAck` | index thread |
| `LsmIndex::{persistent, merge_into_memtable, seal, publish_snapshot, queue_flush, complete_flush, plan_compaction, install_compaction, delete_document, install_vectors, settling}` | LSM index |
| `IndexSnapshot::{lookup, lookup_prefix, lookup_wildcard, lookup_fuzzy, fuzzy_expansions, doc_count, total_doc_len, vector_search}`, `SharedIndexSnapshot` | what search reads |
| `DiskSegment::open`, `write_segment`, `compact_segments_streaming`, `compact_vectors` | segment files |
| `default_max_edits`, `LevenshteinAutomaton`, `select_expansions`, `weighted_distance`, `TermDict::fuzzy_expansions` | fuzzy matching over the FST |
| `search_segments`, `merge_hits`, `VectorFile`, `VectorFileWriter` | vectors |

**core-query**

| Function | Role |
|---|---|
| `compile_query`, `compile_filters`, `resolve_search_fields`, `resolve_same_element`, `parse_numeric_range` | request → `Query` + `FieldCtx` |
| `parse_json_query`, `classify_word`, `analyze_query` | JSON → AST → analysed AST |
| `expand_synonyms`, `SynonymManager::{snapshot, replace_document, reload}` | dictionary |
| `RankPlan::{cascade, without_fuzzy, stopping_after, named_tier_limit, phrase_terms}` | cascade plan |
| `QueryExecutor::{prepare, filter_doc_ids, rank, rank_cascade, rank_retrieve, evaluate, execute_scored_fuzzy, apply_density, order_by_words_matched}` | per-shard execution |
| `wand_top_k_multi_field`, `conjunctive_top_k_multi_field`, `wand_top_k_grouped`, `conjunctive_top_k_grouped` | top-k without scoring every match |
| `bm25_score`, `score_term_into`, `fuzzy_decay`, `CorpusStats::merge` | scoring |
| `collect_highlight_matchers`, `highlight_text`, `field_texts` | highlights |

**core-embed · core-auth · core-backup**

| Function | Role |
|---|---|
| `ModelRegistry::{new, default_embedder, default_vector_id}`, `Embedder::{embed_query, embed_documents, try_lease}` | embedding models, shared by every database |
| `AuthService::{bootstrap, login, authenticate, check, create_user, delete_user, update_user_password, update_user_roles}`, `TokenStore`, `UserDatabase` | users, tokens, permissions |
| `BackupManager::{create_full_backup, create_incremental_backup, restore_chain, restore, list_backups, delete_backup, delete_backups_old}` | backups per shard |

---

## 11. Flaws found while tracing

I confirmed three of these with throwaway tests in a scratch copy, marked **confirmed**. I wrote nothing to your folder, and the tests were deleted afterwards. The rest come from reading the code. Line numbers are at `fcde58c`.

### Durability and correctness

**1. A stale `documents.maps.bin` hides documents and reuses internal ids.** High, **confirmed**.

- **Where.** `BinaryDocumentStore::open_with_maps` trusts the maps file whenever it decodes (`core-storage/src/binary_store.rs:230`). It is saved only on a clean stop (`shard_db.rs:395`) and after store compaction. Two paths reopen the store without a fresh save: a restart after a crash, and `commit_reindex`, which calls `start()` without `stop()` (`shard_db.rs:792`).
- **Effect.** Documents written since the last save drop out of the maps. Retrieve and lookup report them missing, and their search hits vanish from the page. `next_local_id_for_shard` (`search_database.rs:701`) then hands out their internal ids again, while the index still has postings under those ids. A search can therefore return the wrong document.
- **The test:**
  1. Clean stop.
  2. Insert `b`, then checkpoint.
  3. Crash and restart.

  Result: `b` is gone, and the next insert, `c`, got `b`'s internal id 2.
- **Fix.** Treat the file as a cache with a checkpoint: store each segment's end offset in it, and on open, scan the store past those offsets. Also keep the next local id from the index's `doc_range` as well as the store.

**2. A crash during `clear` brings the data back.** High, **confirmed**.

- **Where.** `ShardDb::clear` writes `WalRecord::Clear` first "so a crash mid-clear is completed on replay" (`shard_db.rs:1017`). But replay ignores that record: `WalRecord::Clear => {}` (`shard_db.rs:332`).
- **The test.** Crash right after the Clear record: the shard comes back with its document.
- **Fix.** On `Clear` during replay, finish the clear: wipe the store and the index, and drop what was replayed before it.

**3. Writes made during a reindex are lost from the new index.** High, from reading.

- **Where.** `prepare_reindex` checkpoints and lets writes continue (`shard_db.rs:739`). Idle flushes (`shard_worker.rs:885`) and batch checkpoints then delete the WAL segments that hold those writes. The staging store was opened at the start of the build and skips documents appended later. `commit_reindex` replays only what is left in the WAL. `Phase::CatchUp` exists, but nothing sets it.
- **Effect.** Documents added or changed during a reindex are missing from the new index. Documents deleted during it come back as hits that cannot be resolved. Reindex also inherits flaw 1.
- **Fix.** Keep WAL segments from the reindex watermark until the commit. At commit, replay them into the new index before the swap, under the write gate.

**4. Restore is not point-in-time, and incremental restores are not searchable.** Medium-high, from reading.

- **Restore leaves newer files.** `BackupManager::restore` unpacks over the shard directory without clearing it (`core-backup/src/backup.rs:429`). The store's full scan then reads every `seg_*.bin`, including segments created after the backup, so newer documents come back without index entries.
- **Incremental backups have no index.** They copy only document segment bytes (`shard_worker.rs:992`). After restoring a chain, the documents added since the full backup can be retrieved but not searched until a reindex.
- **Fix.** Restore into a fresh directory and swap it in, as reindex does. Follow an incremental restore with a reindex, or include index segments in incremental backups.

**5. The manifest rewrite is not atomic.** Medium, from reading.

- **Where.** `compact_manifest` truncates and rewrites `manifest.txt` with `fs::write`, without fsync or rename (`lsm/manifest.rs:43`). The merged inputs are deleted right after (`lsm/manager.rs:773-778`).
- **Effect.** A crash in that window loses index segments, while the documents stay in the store.
- **Fix.** Write a temporary file, fsync it, rename it, and fsync the directory, as `save_maps` already does.

**6. The admin password goes back to `secret` on every boot.** High (security), **confirmed**.

- **Where.** `AuthService::bootstrap` calls `add_user("admin", "secret", …)` on every start (`core-auth/src/lib.rs:37`). `put_user` → `put_document` overwrites the existing user without a check.
- **The test.** After changing the password and restarting, the new password fails and `secret` works.
- **Fix.** Create the admin only when the users store is empty, with a random password printed once or taken from the settings.

### Search behaviour

**7. Fuzzy candidates never cross shards.** Medium.

- **Where.** `CorpusStats.fuzzy` has no insert (`corpus_stats.rs:62`), and `prepare_leaves` skips `Query::Fuzzy` (`executor.rs:1052`). `fuzzy_candidates` therefore always falls back to the shard's own term dictionary (`executor.rs:184`).
- **Effect.**
  - Each shard picks its own corrections, scored with a shard-local df against the global N. Fuzzy scores therefore depend on which shard holds the document, against the design comment at `shard_manager.rs:1289`.
  - The second prepare pass (`shard_manager.rs:1332`) re-reads every posting list for nothing.
- **Fix.** Gather `fuzzy_expansions` per word in `prepare_leaves`; `CorpusStats::merge` already merges them. Select from the merged candidates.

**8. `total_hits` is not a hit count.** Medium.

- **Where.** Each shard reports `hits.len()` of its own top k (`shard_worker.rs:316`), and the manager sums them (`shard_manager.rs:1390`).
- **Effect.** About shards × fetch: for example, 40 with 4 shards and `docs: 10`. A page past the last hit reports 0.
- **Fix.** Count the candidates of the tiers that ran, or report the number as a lower bound.

**9. `$stemming` is stored but never applied.** Medium.

- **Where.** The setting is only parsed and serialised (`policy.rs:79, 202, 888`). Every text field goes through the one global `Analyzer::new()`: English stemmer, seven stopwords.
- **Why it matters.** Adding other languages needs the field's analyzer chosen from the policy, on both the indexing side and the query side.

**10. Blend sort ignores the cascade tier, strict sort keeps it.** Low.

- **Where.** `order_blended` (`shard_manager_helpers.rs:105`) versus `order_strict` (`:251`).
- **Effect.** With blend, a fuzzy-tier hit can rank above a Name-tier hit. If that is not intended, blend within each tier.

**11. Highlights follow only the resolved query.** Low.

- **Where.** `shard_manager.rs:1271-1274`.
- **Effect.** A word found by the fuzzy tier is not highlighted. A term is matched as a prefix of each word (it is a stem), so `cat` also highlights `category`.

### Performance

**12. Every search pays for tombstones.** Medium.

- **Where.** `IndexSnapshot::doc_count` and `total_doc_len` walk every deleted id and look up its length in the segments (`snapshot.rs:213-259`). `prepare_leaves` calls them for every leaf in every field (`executor.rs:1076, 1088`).
- **Effect.** After a large upsert or delete, search slows down until a full merge clears the tombstones.
- **Fix.** Keep per-field deleted counts and lengths when deleting, since the length is known then.

**13. upsert, replace and partial-replace go one document at a time.** Medium.

- **Where.** Two synchronous index-worker round trips per document (`search_database.rs:370-400`), and every delete publishes a snapshot (`index_worker.rs:403-416`). `partial_replace_handler` also fetches documents one by one. Insert is batched; these are not.
- **Fix.** Batch them like insert: one delete command for all old ids, rayon analysis, one publish.

**14. Blocking sends on async threads.** Low.

- **Where.** `ShardHandle::call` uses a blocking crossbeam `send` into a queue of 256 (`shard_worker.rs:619-626, 832`).
- **Effect.** When a shard is busy and its queue is full, tokio worker threads block, and other databases' requests wait too.
- **Fix.** Use a tokio mpsc channel or `try_send` with an async wait.

**15. Reads by id run sequentially.** Low.

- **Where.** `retrieve` goes shard by shard and id by id. `lookup` goes id by id within a shard.

### Operations and API

**16. Policy and config changes are not atomic across shards.** Medium.

- **Policy.** `set_policy_all` applies the new policy to the shards, then saves it (`shard_manager.rs:856-899`). One failing shard leaves the others on the new policy in memory while `policy.json` is old.
- **Config.** `set_options_all` saves `config.toml` first. `ShardDb::set_options` only stores the struct (`shard_db.rs:463`), so the WAL sync mode and the background settings change only after a restart.
- **Fix.** Validate on every shard first, then commit. Report which settings need a restart.

**17. Login blocks every request.** Low-medium.

- **Where.** Login holds the global auth write lock during the Argon2 check (`handlers.rs:105-114`). Every request takes the read lock (`middleware.rs:127-135`).
- **Effect.** All traffic waits while someone logs in. `verify` needs only `&self`, and `TokenStore` already has its own lock. Expired tokens are never removed.

**18. Smaller things:**

- **Two defaults for `sync_mode`.** `DatabaseOptions::default()` has `Manual` (`options.rs:63`). A `config.toml` without the key gets `SyncMode::default()` = `SyncEach` (`wal.rs:26`, `options.rs:20`).
- **ReindexPool size.** Its comment says one worker, because a rebuild saturates disk and CPU, but it starts one per shard (`shard_manager.rs:247, 385`).
- **Plain-text 401.** The auth middleware answers in plain text (`middleware.rs:124`); everything else is problem JSON.
- **delete-backup.** It removes the directory behind the shards' `BackupManager` state (`shard_manager.rs:1854`). Deleting the latest backup leaves the next incremental pointing at a missing parent.
- **Stale status after updates.** `ShardDb::upsert` and `replace` do not call `publish_stats` or update `last_write`, so status counts lag after updates.
- **Own password.** `AuthService::update_user_password` lets users change their own password, but the handler checks `UpdatePwd` first (`handlers.rs:217`), so that path is never reached.
