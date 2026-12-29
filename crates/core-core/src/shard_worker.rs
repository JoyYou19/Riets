use ahash::{HashMap as AHashMap, HashSet, HashSetExt};
use core_index::numeric_values::NumericValue;
use core_query::executor::{EvalMode, EvalOutcome};
use core_query::ranking::{POOL_SIZE, finalize};
use roaring::RoaringTreemap;
use simd_json::OwnedValue;

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use core_backup::backup::{BackupManifest, read_shard_manifests};
use core_index::analyzer::Analyzer;
use core_index::fuzzy::{FuzzyExpansion, FuzzySpec};
use core_index::lsm::IndexSnapshot;
use core_index::search::{SearchIndex, SearchNumeric, SearchStats};
use core_index::vector::{VectorHit, merge_hits};
use core_protocol::command_response_definitions::{
    Fuzziness, LookupResponse, MatchMode, SortModifier, SortOrderRequest,
};
use core_query::planner::RankPlan;
use core_query::resolver::{FieldQuery, QueryGroup};
use core_storage::binary_store::{CompletedSegmentCompaction, ExternalId, SegmentCompactionJob};
use core_storage::document_projections::{id_path_to_strip, project_document};
use core_storage::document_store::StoredDocument;
use core_timing::timed;
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use indexmap::IndexMap;
use tokio::sync::oneshot;

use crate::DatabaseOptions;
use crate::metrics::DbStats;
use crate::reindex::CompletedShardReindex;
use crate::shard_db::ShardDb;
use crate::shard_manager_helpers::{SortField, best_by_sort, order_strict};
use crate::shared_state::SharedShardState;

use core_index::document::IndexPolicy;
use core_index::lsm::index_worker::ReindexProgress;
use core_index::types::{DocId, ShardId, XPathId};
use core_protocol::errors::CorelamoError;
use core_query::{
    CorpusStats, MatchedTerm, PreparedQuery, Query, QueryExecutor, SearchHit, fuzzable_words,
};
use core_storage::search_database::{
    DeleteReport, DocumentInput, InsertReport, ReplaceReport, SearchDocumentHit, WordStats,
};

//how often the worker loop wakes up to run that check
const IDLE_FLUSH_POLL: Duration = Duration::from_secs(1);
//info: i genuenly made this so that the fucking function response isnt this:
pub struct ShardRankedResult {
    pub total: usize,
    pub items: Vec<(SearchHit, Vec<Option<NumericValue>>)>,
    pub exact: bool,
    pub bounds: Vec<(Option<NumericValue>, Option<NumericValue>)>,
}

/// A shard's side of one search: the snapshot every step of the search reads, so the statistics
/// and the ranking cannot see different writes, and what the shard read from it for the query.
/// added Vec<PreparedQuerty>
pub struct PreparedShardSearch {
    pub snapshot: Arc<IndexSnapshot>,
    pub prepared: Vec<PreparedQuery>,
    stats: CorpusStats,
    pub filter: Option<Arc<RoaringTreemap>>,
}

impl PreparedShardSearch {
    /// What this shard adds to the statistics every shard scores the query with.
    #[must_use]
    pub const fn stats(&self) -> &CorpusStats {
        &self.stats
    }
}

//insane portno kur dazaam komandam ir crossbeam_channel dazam ir oneshot
pub enum ShardCmd {
    Insert {
        user: String,
        inputs: Vec<DocumentInput>,
        resp: oneshot::Sender<Result<InsertReport, CorelamoError>>,
    },
    Flush {
        resp: oneshot::Sender<Result<(), CorelamoError>>,
    },
    SetPolicy {
        user: String,
        policy: IndexPolicy,
        resp: oneshot::Sender<Result<(), CorelamoError>>,
    },
    SetConfig {
        user: String,
        options: DatabaseOptions,
        resp: oneshot::Sender<Result<(), CorelamoError>>,
    },
    Clear {
        resp: oneshot::Sender<Result<(), CorelamoError>>,
    },
    Upsert {
        user: String,
        inputs: Vec<DocumentInput>,
        resp: oneshot::Sender<Result<InsertReport, CorelamoError>>,
    },
    Replace {
        user: String,
        inputs: Vec<DocumentInput>,
        resp: oneshot::Sender<Result<ReplaceReport, CorelamoError>>,
    },
    PartialReplace {
        user: String,
        items: Vec<(String, OwnedValue)>,
        resp: oneshot::Sender<Result<ReplaceReport, CorelamoError>>,
    },
    Delete {
        user: String,
        ids: Vec<String>,
        resp: oneshot::Sender<Result<DeleteReport, CorelamoError>>,
    },
    PrepareReindex {
        progress: Arc<ReindexProgress>,
        stats: Arc<DbStats>,
        resp: Sender<Result<(), CorelamoError>>,
    },
    CommitReindex {
        done: CompletedShardReindex,
        stats: Arc<DbStats>,
        started: std::time::Instant,
    },
    ReindexAbandoned {
        generation: u64,
    },
    Start {
        policy: IndexPolicy,
        options: DatabaseOptions,
        resp: oneshot::Sender<Result<(), CorelamoError>>,
    },
    Stop {
        resp: oneshot::Sender<Result<(), CorelamoError>>,
    },
    Shutdown {
        resp: Sender<Result<(), CorelamoError>>,
    },
    BackupFull {
        shard_backup_path: PathBuf,
        backup_id: String,
        resp: oneshot::Sender<Result<BackupManifest, CorelamoError>>,
        user: String,
    },
    BackupIncremental {
        shard_backup_path: PathBuf,
        backup_id: String,
        resp: oneshot::Sender<Result<Option<BackupManifest>, CorelamoError>>,
        user: String,
    },
    ListBackups {
        resp: oneshot::Sender<Result<Vec<BackupManifest>, CorelamoError>>,
    },
    PrepareRestore {
        user: String,
        backup_id: String,
        resp: oneshot::Sender<Result<(), CorelamoError>>,
    },
    /// Swap the prepared data in.
    CommitRestore {
        backup_id: String,
        resp: oneshot::Sender<Result<(), CorelamoError>>,
    },
    /// Throw the prepared data away and keep the old data.
    AbortRestore {
        resp: oneshot::Sender<Result<(), CorelamoError>>,
    },
    DeleteBackup {
        user: String,
        backup_id: String,
        resp: oneshot::Sender<Result<(), CorelamoError>>,
    },

    PlanSegmentCompaction {
        dead_ratio_threshold: f64,
        reply: Sender<io::Result<Option<SegmentCompactionJob>>>,
    },
    InstallSegmentCompaction {
        completed: CompletedSegmentCompaction,
        ack: Option<Sender<io::Result<bool>>>,
    },
}
#[derive(Clone)]
pub struct ShardHandle {
    id: ShardId,
    tx: Sender<ShardCmd>,
    progress: Arc<ReindexProgress>,
    analyzer: Analyzer,
    shared: Arc<SharedShardState>,
}

impl ShardHandle {
    #[must_use]
    pub fn shard_root(&self) -> &std::path::Path {
        &self.shared.root
    }
    pub(crate) fn ensure_readable(&self) -> Result<(), CorelamoError> {
        if !self.is_running() {
            return Err(CorelamoError::DatabaseNotRunning(format!(
                "shard {} is not running",
                self.id
            )));
        }
        if self.is_clearing() {
            return Err(CorelamoError::Busy(format!(
                "shard {} is clearing",
                self.id
            )));
        }
        if self.is_restoring() {
            return Err(CorelamoError::Busy(format!(
                "shard {} is restoring from backup",
                self.id
            )));
        }
        Ok(())
    }

    #[must_use]
    pub const fn id(&self) -> ShardId {
        self.id
    }

    #[must_use]
    pub fn is_restoring(&self) -> bool {
        self.shared.is_restoring.load(Ordering::Acquire)
    }

    #[must_use]
    pub const fn progress(&self) -> &Arc<ReindexProgress> {
        &self.progress
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.shared.is_running.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn is_clearing(&self) -> bool {
        self.shared.is_clearing.load(Ordering::Acquire)
    }

    pub(crate) const fn shared(&self) -> &Arc<SharedShardState> {
        &self.shared
    }
    pub(crate) const fn query_analyzer(&self) -> &Analyzer {
        &self.analyzer
    }

    /// For each candidate, the documents of this shard holding it together with every context
    /// word, each word in any of `xpaths`. No context: the documents holding the candidate.
    #[must_use]
    pub fn co_occurrence_fuzzy(
        &self,
        candidates: &[String],
        context: &[String],
        xpaths: &[XPathId],
    ) -> Vec<u64> {
        let snapshot = self.shared.snapshot.get();
        let docs_of = |term: &str| -> HashSet<DocId> {
            xpaths
                .iter()
                .flat_map(|&xpath| {
                    snapshot
                        .lookup(term, xpath)
                        .items()
                        .iter()
                        .map(|posting| posting.doc_id)
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        let context_docs: Option<HashSet<DocId>> = context
            .iter()
            .map(|word| docs_of(word))
            .reduce(|kept, next| kept.intersection(&next).copied().collect());
        candidates
            .iter()
            .map(|candidate| {
                let docs = docs_of(candidate);
                let together = match &context_docs {
                    Some(context) => docs.intersection(context).count(),
                    None => docs.len(),
                };
                together as u64
            })
            .collect()
    }
    // CHANGED: analyzes each word with each field's own analyzer, not one shared default.
    pub fn info_words_direct(
        &self,
        words: &[String],
        xpaths: &[XPathId],
        analyzers: &AHashMap<XPathId, Analyzer>,
    ) -> Result<Vec<WordStats>, CorelamoError> {
        self.ensure_readable()?;
        let snapshot = self.shared.snapshot.get();

        let mut out = Vec::with_capacity(words.len());
        for word in words {
            let mut occurrences: u64 = 0;
            let mut docs = HashSet::new();
            for &xpath in xpaths {
                let analyzer = analyzers.get(&xpath).unwrap_or(&self.analyzer);
                for token in analyzer.analyze(word) {
                    for posting in snapshot.lookup(&token.text, xpath).items() {
                        docs.insert(posting.doc_id);
                        occurrences += posting.positions.len() as u64;
                    }
                }
            }
            out.push(WordStats {
                word: word.clone(),
                occurrences,
                documents: docs.len() as u64,
            });
        }
        Ok(out)
    }

    pub fn suggest_direct(
        &self,
        raw: &str,
        xpaths: &[XPathId],
        fuzziness: Fuzziness,
        spec: FuzzySpec,
        analyzers: &AHashMap<XPathId, Analyzer>,
    ) -> Result<Vec<Vec<FuzzyExpansion>>, CorelamoError> {
        self.ensure_readable()?;
        let snapshot = self.shared.snapshot.get();

        // one list per typed word (the order the manager reads them in), holding the word's
        // expansions from every field, each field analyzing the word its own way
        let typed: Vec<&str> = raw.split_whitespace().collect();
        let mut per_word: Vec<Vec<FuzzyExpansion>> = vec![Vec::new(); typed.len()];
        for &xpath in xpaths {
            let analyzer = analyzers.get(&xpath).unwrap_or(&self.analyzer);
            for (index, piece) in typed.iter().enumerate() {
                for word in fuzzable_words(analyzer, piece) {
                    let opts = core_query::fuzzy_options(&word, fuzziness, spec);
                    per_word[index].extend(snapshot.fuzzy_expansions(&word, xpath, opts));
                }
            }
        }
        Ok(per_word)
    }

    /// Pins the snapshot the search reads and reads the query from it once: the posting lists
    /// ranking needs, and from them what this shard adds to the statistics of the search.
    //INFO:  changed to &[querygroup]
    #[timed(search)]
    pub fn prepare_search(
        &self,
        groups: &[QueryGroup],
        plans: &[RankPlan],
        filters: Option<&HashMap<String, FieldQuery>>,
        allowed: Option<&RoaringTreemap>,
        previous: Option<PreparedShardSearch>,
    ) -> PreparedShardSearch {
        // a second round extends the first: same snapshot, same filter, its lists kept
        let (snapshot, mut earlier, earlier_filter) = match previous {
            Some(p) => (p.snapshot, p.prepared.into_iter(), Some(p.filter)),
            None => (self.shared.snapshot.get(), Vec::new().into_iter(), None),
        };
        let mut prepared = Vec::with_capacity(groups.len());
        for (group, plan) in groups.iter().zip(plans) {
            let Some(query) = group.query.as_ref() else {
                continue;
            };
            let queries = std::iter::once(query).chain(
                plan.queries()
                    .filter(|tier| Some(*tier) != group.query.as_ref()),
            );
            // groups with a query are prepared in the same order every round
            let base = earlier.next().unwrap_or_default();
            let p =
                QueryExecutor::new(&*snapshot, &group.analyzer).prepare(queries, &group.ctxs, base);
            prepared.push(p);
        }

        let mut stats = CorpusStats::new();
        for p in &prepared {
            stats.merge(p.stats());
        }

        let filter = if let Some(filter) = earlier_filter {
            filter
        } else {
            let mut restrict = filters
                .and_then(|f| QueryExecutor::new(&*snapshot, &self.analyzer).filter_doc_ids(f));
            if let Some(allowed) = allowed {
                restrict = Some(match restrict {
                    Some(current) => current & allowed,
                    None => allowed.clone(),
                });
            }
            for group in groups {
                for negative in &group.negatives {
                    let executor = QueryExecutor::new(&*snapshot, &group.analyzer);
                    if let EvalOutcome::Docs(docs) =
                        executor.evaluate(negative, &group.ctxs, EvalMode::Filter)
                    {
                        restrict = Some(match restrict {
                            Some(cur) => cur & docs,
                            None => docs,
                        });
                        if restrict.as_ref().is_some_and(RoaringTreemap::is_empty) {
                            break;
                        }
                    }
                }
            }
            restrict.map(Arc::new)
        };

        PreparedShardSearch {
            snapshot,
            prepared,
            stats,
            filter,
        }
    }

    fn rank_candidates(
        &self,
        snapshot: &IndexSnapshot,
        prepared: &[PreparedQuery],
        corpus: &CorpusStats,
        groups: &[QueryGroup],
        plans: &[RankPlan],
        filters: Option<&RoaringTreemap>,
        k: usize,
        mactmode: MatchMode,
    ) -> (usize, bool, Vec<SearchHit>) {
        if k == 0 || filters.is_some_and(RoaringTreemap::is_empty) {
            return (0, true, Vec::new());
        }
        // each group sees only part of a document's evidence: keep more of its candidates, so
        // documents strong across groups but middling in each survive until they are merged
        let group_k = if groups.len() > 1 {
            k.max(POOL_SIZE)
        } else {
            k
        };

        // `prepare_search` prepared only the groups that kept a query, in order
        let searched = groups
            .iter()
            .zip(plans)
            .filter_map(|(group, plan)| group.query.as_ref().map(|query| (group, plan, query)));
        let mut ranked = Vec::with_capacity(groups.len());

        //WARN: this is done sequencially for each query group we might need to do some par_iter()
        //bs if slow
        for ((group, plan, query), prepared_group) in searched.zip(prepared) {
            let executor = QueryExecutor::new(snapshot, &group.analyzer)
                .with_corpus(corpus)
                .with_prepared(prepared_group);
            ranked.push(executor.rank_features(
                Some(query),
                &group.ctxs,
                group_k,
                filters,
                mactmode,
                plan,
            ));
        }

        let mut seen = HashSet::new();
        for group in &ranked {
            seen.extend(group.hits.iter().map(|hit| hit.doc_id));
        }
        let candidates = seen.len();

        let (stats_total, stats_exact) =
            stats_match_count(snapshot, groups, plans, prepared, filters);
        let total = candidates.max(stats_total);
        // stats are exact only if they cover the whole match set
        let exact = stats_exact && candidates <= stats_total;

        let hits = finalize(ranked, k);
        (total, exact, hits)
    }

    #[timed(search)]
    pub fn rank_top_k(
        &self,
        prepared: &PreparedShardSearch,
        corpus: &CorpusStats,
        groups: &[QueryGroup],
        plans: &[RankPlan],
        k: usize,
        mactmode: MatchMode,
    ) -> Result<ShardRankedResult, CorelamoError> {
        let snapshot = &prepared.snapshot;
        let (total, exact, hits) = self.rank_candidates(
            snapshot,
            &prepared.prepared,
            corpus,
            groups,
            plans,
            prepared.filter.as_deref(),
            k,
            mactmode,
        );
        Ok(ShardRankedResult {
            total,
            exact,
            items: hits.into_iter().map(|hit| (hit, Vec::new())).collect(),
            bounds: Vec::new(),
        })
    }

    //VECTOR SEACH
    /// Exact vector search over this shard's published segments. `query` must be L2-normalized.
    pub fn vector_search(
        &self,
        xpaths: &[XPathId],
        query: &[f32],
        k: usize,
        prepared: &PreparedShardSearch,
    ) -> Result<Vec<VectorHit>, CorelamoError> {
        self.ensure_readable()?;
        if prepared.filter.as_ref().is_some_and(|f| f.is_empty()) {
            return Ok(Vec::new());
        }
        let mut lists = Vec::with_capacity(xpaths.len());
        for &xpath in xpaths {
            lists.push(
                prepared
                    .snapshot
                    .vector_search(xpath, query, k, prepared.filter.as_deref())
                    .map_err(|e| CorelamoError::Internal(format!("vector search: {e}")))?,
            );
        }
        Ok(merge_hits(lists, k))
    }
    /// Every document of this shard a strict sort has to consider. `any_word`: one of the words is
    /// enough, instead of all of them.
    #[timed(search)]
    pub fn strict_matches(
        &self,
        prepared: &PreparedShardSearch,
        query_groups: &[QueryGroup],
        match_mode: MatchMode,
        any_word: bool,
    ) -> RoaringTreemap {
        let snapshot = &*prepared.snapshot;
        // `prepare_search` prepared only the groups that kept a query, in order
        let searched: Vec<(QueryExecutor<'_, IndexSnapshot>, &QueryGroup, &Query)> = query_groups
            .iter()
            .filter_map(|group| group.query.as_ref().map(|query| (group, query)))
            .zip(&prepared.prepared)
            .map(|((group, query), prepared_group)| {
                let executor =
                    QueryExecutor::new(snapshot, &group.analyzer).with_prepared(prepared_group);
                (executor, group, query)
            })
            .collect();

        let words_of_groups: Vec<&[Query]> = searched
            .iter()
            .map(|(_, _, query)| match query {
                Query::And(parts) => parts.as_slice(),
                single => std::slice::from_ref(*single),
            })
            .collect();
        let word_count = words_of_groups.first().map_or(0, |words| words.len());
        let same_word_count = words_of_groups
            .iter()
            .all(|words| words.len() == word_count);

        let mut matches = RoaringTreemap::new();
        if matches!(match_mode, MatchMode::CrossFields) && same_word_count {
            // word by word, so the words may be in fields with different analyzers
            for word_index in 0..word_count {
                let mut with_word = RoaringTreemap::new();
                for ((executor, group, _), words) in searched.iter().zip(&words_of_groups) {
                    if let Some(word) = words.get(word_index) {
                        with_word |= executor.matched_documents(word, &group.ctxs, match_mode);
                    }
                }
                if any_word || word_index == 0 {
                    matches |= with_word;
                } else {
                    matches &= with_word;
                }
            }
        } else {
            for ((executor, group, query), words) in searched.iter().zip(&words_of_groups) {
                if any_word {
                    for word in *words {
                        matches |= executor.matched_documents(word, &group.ctxs, match_mode);
                    }
                } else {
                    matches |= executor.matched_documents(query, &group.ctxs, match_mode);
                }
            }
        }

        if let Some(filter) = prepared.filter.as_deref() {
            matches &= filter;
        }
        matches
    }
    /// The first `keep` of `matches` in strict sort order. Relevance is read only for these
    /// documents, to order the ones with equal values.
    #[timed(search)]
    pub fn rank_strict(
        &self,
        prepared: &PreparedShardSearch,
        corpus: &CorpusStats,
        query_groups: &[QueryGroup],
        plans: &[RankPlan],
        sort_fields: &[SortField],
        matches: &RoaringTreemap,
        keep: usize,
        match_mode: MatchMode,
        sort_only: bool,
    ) -> ShardRankedResult {
        let snapshot = &*prepared.snapshot;
        let total = usize::try_from(matches.len()).unwrap_or(usize::MAX);
        let result = |items| ShardRankedResult {
            total,
            exact: true,
            items,
            bounds: Vec::new(),
        };

        // no query, no filter, one number: read the top straight from the sorted column
        if sort_only
            && prepared.filter.is_none()
            && let [field] = sort_fields
            && !field.is_bool
        {
            let descending = matches!(field.order, SortOrderRequest::Desc);
            let top = snapshot.numeric_top(field.xpath, keep, descending);
            // fewer than asked: documents without a value have to fill the rest
            if top.len() == keep {
                return result(
                    top.into_iter()
                        .map(|(document, value)| {
                            let hit = SearchHit {
                                doc_id: document,
                                ..SearchHit::default()
                            };
                            (hit, vec![Some(value)])
                        })
                        .collect(),
                );
            }
        }

        let mut items = best_by_sort(snapshot, matches, sort_fields, keep);
        if !sort_only {
            let last_values = items
                .get(keep.saturating_sub(1))
                .or_else(|| items.last())
                .map(|(_, values)| values.clone())
                .unwrap_or_default();
            let mut tied_with_last = RoaringTreemap::new();
            let mut before_last = RoaringTreemap::new();
            for (hit, values) in &items {
                if *values == last_values {
                    tied_with_last.insert(hit.doc_id);
                } else {
                    before_last.insert(hit.doc_id);
                }
            }

            let mut ranked: HashMap<DocId, SearchHit> = HashMap::new();
            for documents in [&before_last, &tied_with_last] {
                let (_, _, hits) = self.rank_candidates(
                    snapshot,
                    &prepared.prepared,
                    corpus,
                    query_groups,
                    plans,
                    Some(documents),
                    keep,
                    match_mode,
                );
                ranked.extend(hits.into_iter().map(|hit| (hit.doc_id, hit)));
            }
            for (hit, _) in &mut items {
                match ranked.remove(&hit.doc_id) {
                    Some(ranked_hit) => *hit = ranked_hit,
                    // not among the most relevant: last within its tie
                    None => hit.tier = u8::MAX,
                }
            }
            order_strict(&mut items, sort_fields);
        }
        items.truncate(keep);
        result(items)
    }
    #[timed(search)]
    pub fn rank_sorted(
        &self,
        prepared: &PreparedShardSearch,
        corpus: &CorpusStats,
        query_groups: &[QueryGroup],
        plans: &[RankPlan],
        sort_fields: &[SortField],
        window: usize,
        matchmode: MatchMode,
        sort_only: bool,
    ) -> Result<ShardRankedResult, CorelamoError> {
        if window == 0 {
            return Ok(ShardRankedResult {
                total: 0,
                exact: true,
                items: Vec::new(),
                bounds: Vec::new(),
            });
        }

        let snapshot = &prepared.snapshot;
        let sort_xpaths: Vec<XPathId> = sort_fields.iter().map(|f| f.xpath).collect();

        let (total, exact, candidates) = if sort_only {
            //just get the top numeric values per-ffield
            let mut doc_ids: Vec<DocId> = Vec::new();
            for field in sort_fields {
                let descending = matches!(field.order, SortOrderRequest::Desc);
                let Some(filter) = prepared.filter.as_deref() else {
                    doc_ids.extend(
                        snapshot
                            .numeric_top(field.xpath, window, descending)
                            .into_iter()
                            .map(|(doc_id, _)| doc_id),
                    );
                    continue;
                };
                let mut allowed_values: Vec<(NumericValue, DocId)> = Vec::new();
                snapshot.for_each_doc_value(field.xpath, &mut |doc_id, value| {
                    if filter.contains(doc_id) {
                        allowed_values.push((value, doc_id));
                    }
                });
                allowed_values.sort_unstable();
                if descending {
                    allowed_values.reverse();
                }
                allowed_values.truncate(window);
                // documents without a value come last, so they matter only when there's room left
                if allowed_values.len() < window {
                    doc_ids.extend(filter.iter().take(window + allowed_values.len()));
                }
                doc_ids.extend(allowed_values.into_iter().map(|(_, doc_id)| doc_id));
            }

            doc_ids.sort_unstable();
            doc_ids.dedup();
            // match-all: every document the filters allow
            let total = match prepared.filter.as_deref() {
                Some(filter) => usize::try_from(filter.len()).unwrap_or(usize::MAX),
                None => live_doc_count(snapshot),
            };
            let hits: Vec<SearchHit> = doc_ids
                .into_iter()
                .map(|doc_id| SearchHit {
                    doc_id,
                    ..Default::default()
                })
                .collect();
            (total, true, hits)
        } else {
            //the smart sort search+numerics
            self.rank_candidates(
                snapshot,
                &prepared.prepared,
                corpus,
                query_groups,
                plans,
                prepared.filter.as_deref(),
                window,
                matchmode,
            )
        };

        if candidates.is_empty() {
            return Ok(ShardRankedResult {
                total,
                exact: true,
                items: Vec::new(),
                bounds: Vec::new(),
            });
        }

        // bounds from the SAME snapshot as the keys
        let bounds: Vec<(Option<NumericValue>, Option<NumericValue>)> = sort_xpaths
            .iter()
            .map(|&x| snapshot.numeric_bounds(x))
            .collect();

        //some sorts with modifiers like sqrt cant compute sqrt(-3) so error
        for (field, bounds_for_field) in sort_fields.iter().zip(&bounds) {
            if field.is_bool || field.modifier == SortModifier::None {
                continue;
            }
            let (min, _max) = *bounds_for_field;
            let Some(min) = min else {
                continue;
            };
            let min = min.as_f64();
            let ok = match field.modifier {
                SortModifier::Sqrt => min >= 0.0,
                SortModifier::Log1p => min > -1.0,
                SortModifier::None => true,
            };
            if !ok {
                return Err(CorelamoError::InvalidData(format!(
                    "sort modifier {modifier:?} cannot be applied: minimum value is {min}",
                    modifier = field.modifier
                )));
            }
        }

        let items: Vec<(SearchHit, Vec<Option<NumericValue>>)> = candidates
            .into_iter()
            .map(|hit| {
                let keys = sort_xpaths
                    .iter()
                    .map(|&xpath| {
                        snapshot.numeric_value(xpath, hit.doc_id).or_else(|| {
                            snapshot.bool_value(xpath, hit.doc_id).map(|b| {
                                if b {
                                    NumericValue::Int(1)
                                } else {
                                    NumericValue::Int(0)
                                }
                            })
                        })
                    })
                    .collect();
                (hit, keys)
            })
            .collect();

        Ok(ShardRankedResult {
            total,
            items,
            exact,
            bounds,
        })
    }

    #[timed(retrieve_opps)]
    pub async fn get_document_direct(
        &self,
        ids: &[String],
    ) -> Result<Vec<(String, Option<StoredDocument>)>, CorelamoError> {
        self.ensure_readable()?;

        // one batched read: a task per id would open one file per document at the same time
        let documents = self
            .shared
            .get_documents(ids.to_vec())
            .await
            .map_err(|e| CorelamoError::Internal(e.to_string()))?;
        Ok(ids.iter().cloned().zip(documents).collect())
    }

    pub fn get_logs_direct(
        &self,
        date: Option<&str>,
        max_lines: usize,
    ) -> Result<Vec<String>, CorelamoError> {
        let lines =
            core_logs::logger::read_log_tail(&self.shared.root.join("logs"), date, max_lines)?;
        Ok(lines)
    }

    pub fn clear_logs_direct(&self) -> Result<(), CorelamoError> {
        core_logs::logger::remove_logs(&self.shared.root.join("logs"))?;
        Ok(())
    }

    #[timed(retrieve_opps)]
    pub async fn lookup_direct(
        &self,
        ids: &[String],
        return_fields: Option<&IndexMap<String, bool>>,
        policy: &IndexPolicy,
    ) -> Result<LookupResponse, CorelamoError> {
        self.ensure_readable()?;

        // one batched read: a task per id would open one file per document at the same time
        let docs = self
            .shared
            .get_documents(ids.to_vec())
            .await
            .map_err(|e| CorelamoError::Internal(e.to_string()))?;

        let mut found = Vec::new();
        let mut not_found = Vec::new();
        for (id, doc) in ids.iter().zip(docs) {
            match doc {
                Some(doc) => found.push((
                    doc.external_id.clone(),
                    project_document(&doc, policy, return_fields)
                        .map_err(|e| CorelamoError::Internal(e.to_string()))?
                        .0,
                )),
                None => not_found.push(id.clone()),
            }
        }

        let strip_id = id_path_to_strip(policy.id_field().map(|f| f.name.as_str()), return_fields)
            .map(String::from);

        Ok(LookupResponse::new(found, not_found, strip_id))
    }

    #[timed(search)]
    pub async fn resolve_hits_direct(
        &self,
        hits: Vec<SearchHit>,
        return_fields: Option<IndexMap<String, bool>>,
        policy: Arc<IndexPolicy>,
    ) -> Result<Vec<Option<SearchDocumentHit>>, CorelamoError> {
        self.ensure_readable()?;

        let external_ids: Vec<Option<ExternalId>> = hits
            .iter()
            .map(|hit| {
                self.shared
                    .internal_to_external
                    .get(&hit.doc_id)
                    .map(|r| r.value().clone())
            })
            .collect();

        // every document of the page in one batched read
        let (hit_positions, wanted_ids): (Vec<usize>, Vec<String>) = external_ids
            .into_iter()
            .enumerate()
            .filter_map(|(position, external_id)| {
                external_id.map(|external_id| (position, external_id.to_string()))
            })
            .unzip();
        let found_documents = self
            .shared
            .get_documents(wanted_ids)
            .await
            .map_err(|e| CorelamoError::Internal(e.to_string()))?;
        let mut docs: Vec<Option<StoredDocument>> = vec![None; hits.len()];
        for (position, document) in hit_positions.into_iter().zip(found_documents) {
            if let Some(slot) = docs.get_mut(position) {
                *slot = document;
            }
        }

        //projection on a blocking pool
        let scores: Vec<f32> = hits.iter().map(|h| h.score).collect();
        tokio::task::spawn_blocking(move || {
            let mut results: Vec<Option<SearchDocumentHit>> = Vec::with_capacity(docs.len());
            for (i, doc) in docs.into_iter().enumerate() {
                let Some(doc) = doc else {
                    results.push(None);
                    continue;
                };
                let (doc_out, full_doc) = project_document(&doc, &policy, return_fields.as_ref())
                    .map_err(|e| CorelamoError::Internal(e.to_string()))?;
                results.push(Some(SearchDocumentHit {
                    external_id: doc.external_id,
                    internal_id: doc.internal_id,
                    score: scores[i],
                    doc: doc_out,
                    full_doc,
                    highlights: IndexMap::new(),
                }));
            }
            Ok(results)
        })
        .await
        .map_err(|je| CorelamoError::Internal(format!("projection panicked: {je}")))?
    }

    //reusing the cached snapshots so no index reads for the final document highlights
    #[timed(highlight)]
    #[must_use]
    pub fn matched_terms_for(
        &self,
        hits: &[SearchHit],
        groups: &[QueryGroup],
        plans: &[RankPlan],
        prepared: &PreparedShardSearch,
        corpus: &CorpusStats,
    ) -> Vec<Vec<MatchedTerm>> {
        let mut out: Vec<Vec<MatchedTerm>> = vec![Vec::new(); hits.len()];
        let docs: Vec<DocId> = hits.iter().map(|hit| hit.doc_id).collect();

        let mut prepared_iter = prepared.prepared.iter();
        for (group, plan) in groups.iter().zip(plans) {
            let Some(query) = group.query.as_ref() else {
                continue;
            };
            let Some(prepared_group) = prepared_iter.next() else {
                break;
            };
            let executor = QueryExecutor::new(&*prepared.snapshot, &group.analyzer)
                .with_corpus(corpus)
                .with_prepared(prepared_group);

            // the fuzzy (and other tier) queries live in the plan, not in group.query
            let tier_queries: Vec<&Query> = plan
                .queries()
                .filter(|quer| Some(*quer) != group.query.as_ref())
                .collect();

            // the main query first, then every tier: the order each hit's matches had before
            let main = executor.matched_terms(query, &docs, &group.ctxs);
            for (i, matches) in main.into_iter().enumerate() {
                out[i].extend(matches);
            }
            for tier_query in &tier_queries {
                let tier = executor.matched_terms(tier_query, &docs, &group.ctxs);
                for (i, matches) in tier.into_iter().enumerate() {
                    out[i].extend(matches);
                }
            }
        }

        //adds the array[index] so that highlighter can find the precise place where search found it
        for matches in &mut out {
            Self::fill_row_paths(prepared.snapshot.as_ref(), matches);
        }

        out
    }

    fn fill_row_paths(snapshot: &IndexSnapshot, matches: &mut [MatchedTerm]) {
        for m in matches.iter_mut() {
            let Some(row_id) = m.row_id else {
                continue;
            };
            let mut path = Vec::new();
            let mut cur = Some(row_id);
            while let Some(r) = cur {
                let Some(idx) = snapshot.element_index_of_row(r) else {
                    break;
                };
                path.push(idx);
                cur = snapshot.parent_of_row(r);
            }
            path.reverse();
            m.row_path = path;
        }
    }

    pub(crate) fn send_raw(&self, cmd: ShardCmd) -> Result<(), (CorelamoError, ShardCmd)> {
        self.tx.send(cmd).map_err(|e| (self.dead(), e.0))
    }

    fn dead(&self) -> CorelamoError {
        CorelamoError::Internal(format!("shard {} is not running", self.id))
    }

    async fn call<T>(
        &self,
        make: impl FnOnce(oneshot::Sender<T>) -> ShardCmd,
    ) -> Result<T, CorelamoError> {
        let (reply_sender, reply_receiver) = oneshot::channel();
        let mut command = make(reply_sender);
        // a blocking send would hold a server thread while the queue is full
        loop {
            match self.tx.try_send(command) {
                Ok(()) => break,
                Err(TrySendError::Full(returned)) => {
                    command = returned;
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                Err(TrySendError::Disconnected(_)) => return Err(self.dead()),
            }
        }
        reply_receiver.await.map_err(|_closed| self.dead())
    }

    #[timed(inserting)]
    pub async fn insert(
        &self,
        inputs: Vec<DocumentInput>,
        user: String,
    ) -> Result<InsertReport, CorelamoError> {
        let total_bytes: u64 = inputs.iter().map(|d| d.source.len() as u64).sum();
        core_timing::add_bytes("inserting", "insert", file!(), total_bytes);
        self.call(|resp| ShardCmd::Insert { user, inputs, resp })
            .await?
    }
    #[timed(flushing)]
    pub async fn flush(&self) -> Result<(), CorelamoError> {
        self.call(|resp| ShardCmd::Flush { resp }).await?
    }
    #[timed(modifying_documents)]
    pub async fn upsert(
        &self,
        inputs: Vec<DocumentInput>,
        user: String,
    ) -> Result<InsertReport, CorelamoError> {
        self.call(|resp| ShardCmd::Upsert { user, inputs, resp })
            .await?
    }
    #[timed(modifying_documents)]
    pub async fn replace(
        &self,
        inputs: Vec<DocumentInput>,
        user: String,
    ) -> Result<ReplaceReport, CorelamoError> {
        self.call(|resp| ShardCmd::Replace { user, inputs, resp })
            .await?
    }
    pub async fn partial_replace(
        &self,
        items: Vec<(String, OwnedValue)>,
        user: String,
    ) -> Result<ReplaceReport, CorelamoError> {
        self.call(|resp| ShardCmd::PartialReplace { user, items, resp })
            .await?
    }
    #[timed(modifying_documents)]
    pub async fn delete(
        &self,
        ids: Vec<String>,
        user: String,
    ) -> Result<DeleteReport, CorelamoError> {
        self.call(|resp| ShardCmd::Delete { user, ids, resp })
            .await?
    }
    #[timed(database_lifecycle)]
    pub async fn set_policy(&self, policy: IndexPolicy, user: String) -> Result<(), CorelamoError> {
        self.call(|resp| ShardCmd::SetPolicy { user, policy, resp })
            .await?
    }
    #[timed(database_lifecycle)]
    pub async fn set_config(
        &self,
        options: DatabaseOptions,
        user: String,
    ) -> Result<(), CorelamoError> {
        self.call(|resp| ShardCmd::SetConfig {
            user,
            options,
            resp,
        })
        .await?
    }
    #[timed(database_lifecycle)]
    pub async fn start(
        &self,
        policy: IndexPolicy,
        options: DatabaseOptions,
    ) -> Result<(), CorelamoError> {
        self.call(|resp| ShardCmd::Start {
            policy,
            options,
            resp,
        })
        .await?
    }
    #[timed(database_lifecycle)]
    pub async fn stop(&self) -> Result<(), CorelamoError> {
        self.call(|resp| ShardCmd::Stop { resp }).await?
    }
    #[timed(database_lifecycle)]
    pub async fn clear(&self) -> Result<(), CorelamoError> {
        self.call(|resp| ShardCmd::Clear { resp }).await?
    }
    #[timed(backup)]
    pub async fn backup_full(
        &self,
        shard_backup_path: PathBuf,
        backup_id: String,
        user: String,
    ) -> Result<BackupManifest, CorelamoError> {
        self.call(|resp| ShardCmd::BackupFull {
            shard_backup_path,
            backup_id,
            resp,
            user,
        })
        .await?
    }

    #[timed(backup)]
    pub fn list_backups(&self) -> Result<Vec<BackupManifest>, CorelamoError> {
        let backup_dir = self
            .shared
            .root
            .parent() // .../movies/shards
            .and_then(|p| p.parent()) // .../movies
            .ok_or_else(|| CorelamoError::Internal("shard root too shallow".into()))?
            .join("backups");

        let shard_name = self
            .shared
            .root
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| CorelamoError::Internal("invalid shard root path".into()))?;

        read_shard_manifests(&backup_dir, shard_name)
            .map_err(|e| CorelamoError::Internal(e.to_string()))
    }
    #[timed(backup)]
    pub async fn backup_incremental(
        &self,
        user: String,
        shard_backup_path: PathBuf,
        backup_id: String,
    ) -> Result<Option<BackupManifest>, CorelamoError> {
        self.call(|resp| ShardCmd::BackupIncremental {
            shard_backup_path,
            backup_id,
            resp,
            user,
        })
        .await?
    }

    #[timed(backup)]
    pub async fn delete_backup(
        &self,
        backup_id: String,
        user: String,
    ) -> Result<(), CorelamoError> {
        self.call(|resp| ShardCmd::DeleteBackup {
            backup_id,
            user,
            resp,
        })
        .await?
    }

    #[timed(restore)]
    pub async fn prepare_restore(
        &self,
        backup_id: &str,
        user: String,
    ) -> Result<(), CorelamoError> {
        let backup_id = backup_id.to_owned();
        self.call(move |resp| ShardCmd::PrepareRestore {
            user,
            backup_id,
            resp,
        })
        .await?
    }

    #[timed(restore)]
    pub async fn commit_restore(&self, backup_id: &str) -> Result<(), CorelamoError> {
        let backup_id = backup_id.to_owned();
        self.call(move |resp| ShardCmd::CommitRestore { backup_id, resp })
            .await?
    }

    pub async fn abort_restore(&self) -> Result<(), CorelamoError> {
        self.call(|resp| ShardCmd::AbortRestore { resp }).await?
    }
}

struct AliveGuard(Arc<SharedShardState>);
impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.0.is_running.store(false, Ordering::Release);
    }
}
type Response = Result<
    (
        ShardHandle,
        JoinHandle<()>,
        Receiver<Result<(), CorelamoError>>,
    ),
    CorelamoError,
>;
#[timed(database_lifecycle)]
pub fn spawn(mut shard: ShardDb, queue_depth: usize, bootable: bool) -> Response {
    let id = shard.shard_id();
    let progress = shard.progress();
    let alive = Arc::new(AtomicBool::new(true));
    let shared = shard.shared_state();
    let analyzer = Analyzer::new();

    let (tx, rx) = bounded(queue_depth.max(1));
    shard.set_command_sender(tx.clone());
    let (boot_tx, boot_rx) = bounded(1);
    let alive_worker = alive;
    let shared_worker = shared.clone();
    let join = thread::Builder::new()
        .name(format!("shard-{id}"))
        .spawn(move || {
            let _guard = AliveGuard(Arc::clone(&shared_worker));

            let started = if bootable { shard.start() } else { Ok(()) };

            let ok = started.is_ok();
            shared_worker
                .is_running
                .store(bootable && ok, Ordering::Release);
            drop(boot_tx.send(started));
            if ok {
                run(shard, &rx, &shared_worker);
            }
        })
        .map_err(|e| CorelamoError::Internal(format!("failed to spawn shard {id}: {e}")))?;

    Ok((
        ShardHandle {
            id,
            tx,
            progress,
            analyzer,
            shared,
        },
        join,
        boot_rx,
    ))
}

fn run(mut shard: ShardDb, rx: &Receiver<ShardCmd>, shared: &Arc<SharedShardState>) {
    loop {
        let cmd = match rx.recv_timeout(IDLE_FLUSH_POLL) {
            Ok(cmd) => cmd,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                // No command arrived: opportunistically flush a quiet shard.
                if let Err(e) = shard.maybe_idle_flush() {
                    slog::warn!(slog_scope::logger(), "idle flush failed"; "shard" => %shard.shard_id(), "error" => %e);
                }
                continue;
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                break;
            }
        };
        match cmd {
            ShardCmd::Insert { inputs, resp, user } => {
                drop(resp.send(shard.insert(inputs, user)));
            }
            ShardCmd::Flush { resp } => {
                drop(resp.send(shard.flush()));
            }
            ShardCmd::SetConfig {
                options,
                resp,
                user,
            } => {
                drop(resp.send(shard.set_options(options, user)));
            }
            ShardCmd::SetPolicy { policy, resp, user } => {
                drop(resp.send(shard.set_policy(policy, user)));
            }
            ShardCmd::Upsert { inputs, resp, user } => {
                drop(resp.send(shard.upsert(inputs, user)));
            }
            ShardCmd::Replace { inputs, resp, user } => {
                drop(resp.send(shard.replace(inputs, user)));
            }
            ShardCmd::PartialReplace { user, items, resp } => {
                drop(resp.send(shard.partial_replace(items, user)));
            }
            ShardCmd::Delete { ids, resp, user } => {
                drop(resp.send(shard.delete(ids, user)));
            }
            ShardCmd::PrepareReindex {
                progress,
                stats,
                resp,
            } => {
                drop(resp.send(shard.prepare_reindex(progress, stats)));
            }
            ShardCmd::CommitReindex {
                done,
                stats,
                started,
            } => {
                let generation = done.generation;
                let result = shard.commit_reindex(&done);
                if let Err(e) = &result {
                    slog::warn!(slog_scope::logger(), "reindex commit failed";
                        "shard" => %shard.shard_id(), "error" => %e);
                    shard.abondoned_reindex(generation);
                    // the worker that sent this is parked until it is replaced
                    shard.replace_background();
                }
                stats.finish_shard_reindex(result.is_ok(), started.elapsed());
            }
            ShardCmd::ReindexAbandoned { generation } => {
                shard.abondoned_reindex(generation);
            }
            ShardCmd::Start {
                policy,
                options,
                resp,
            } => {
                shard.apply_config(policy, options);
                let result = shard.start();
                shared.is_running.store(result.is_ok(), Ordering::Release);
                drop(resp.send(result));
            }
            ShardCmd::Stop { resp } => {
                let result = shard.stop();
                shared.is_running.store(false, Ordering::Release);
                drop(resp.send(result));
            }
            ShardCmd::Shutdown { resp } => {
                let result = shard.stop();
                shared.is_running.store(false, Ordering::Release);
                drop(resp.send(result));
                return;
            }
            ShardCmd::Clear { resp } => {
                shared.is_clearing.store(true, Ordering::Release);
                let result = shard.clear();
                shared.is_clearing.store(false, Ordering::Release);
                drop(resp.send(result));
            }
            ShardCmd::BackupFull {
                shard_backup_path,
                backup_id,
                resp,
                user,
            } => {
                shared.is_backing_up.store(true, Ordering::Release);
                let result = shard.backup_full(&user, &shard_backup_path, &backup_id);
                shared.is_backing_up.store(false, Ordering::Release);
                drop(resp.send(result));
            }
            ShardCmd::BackupIncremental {
                shard_backup_path,
                backup_id,
                user,
                resp,
            } => {
                shared.is_backing_up.store(true, Ordering::Release);
                let segment_dir = shard.root().join("documents");
                let result =
                    shard.backup_incremental(&shard_backup_path, &backup_id, user, &segment_dir);
                shared.is_backing_up.store(false, Ordering::Release);
                drop(resp.send(result));
            }

            ShardCmd::PrepareRestore {
                user,
                backup_id,
                resp,
            } => {
                shared.is_restoring.store(true, Ordering::Release);
                let result = shard.prepare_restore(&backup_id, user);
                shared
                    .is_running
                    .store(shard.is_running(), Ordering::Release);
                shared.is_restoring.store(false, Ordering::Release);
                drop(resp.send(result));
            }
            ShardCmd::CommitRestore { backup_id, resp } => {
                shared.is_restoring.store(true, Ordering::Release);
                let result = shard.commit_restore(&backup_id);
                shared
                    .is_running
                    .store(shard.is_running(), Ordering::Release);
                shared.is_restoring.store(false, Ordering::Release);
                drop(resp.send(result));
            }
            ShardCmd::AbortRestore { resp } => {
                let result = shard.abort_restore();
                drop(resp.send(result));
            }

            ShardCmd::ListBackups { resp } => {
                drop(resp.send(shard.list_backups()));
            }

            ShardCmd::DeleteBackup {
                backup_id,
                user,
                resp,
            } => {
                drop(resp.send(shard.delete_backup(&backup_id, user)));
            }
            ShardCmd::PlanSegmentCompaction {
                dead_ratio_threshold,
                reply,
            } => {
                let job = shard.plan_segment_compaction(dead_ratio_threshold);
                drop(reply.send(job));
            }

            ShardCmd::InstallSegmentCompaction { completed, ack } => {
                let result = shard.install_segment_compaction_cmd(completed);
                if let Some(ack) = ack {
                    drop(ack.send(result));
                }
            }
        }
    }
}

/// A cheap match count from the statistics `prepare_search` already read. Exact only for a
/// single term in a single field and for match-all; otherwise a lower bound.
fn stats_match_count(
    snapshot: &IndexSnapshot,
    groups: &[QueryGroup],
    plans: &[RankPlan],
    prepared: &[PreparedQuery],
    filters: Option<&RoaringTreemap>,
) -> (usize, bool) {
    if let Some(filters) = filters {
        //only match-all has an exact filtered count without evaluating the query
        let all_match_all = groups
            .iter()
            .all(|group| matches!(group.query.as_ref(), Some(Query::MatchAll)));
        return if all_match_all {
            (usize::try_from(filters.len()).unwrap_or(usize::MAX), true)
        } else {
            (0, false)
        };
    }

    let mut total = 0;
    let mut exact = true;
    let mut prepared_index = 0;
    for (group, _plan) in groups.iter().zip(plans) {
        let Some(query) = group.query.as_ref() else {
            continue;
        };
        let Some(prep) = prepared.get(prepared_index) else {
            exact = false;
            break;
        };
        prepared_index += 1;
        let local = prep.stats();

        let (count, group_exact) = match query {
            Query::MatchAll => (live_doc_count(snapshot), true),
            Query::Term(term) => {
                let df = group
                    .ctxs
                    .iter()
                    .map(|ctx| local.term_doc_freq(ctx.xpath, term))
                    .max()
                    .unwrap_or(0);
                (
                    usize::try_from(df).unwrap_or(usize::MAX),
                    group.ctxs.len() == 1,
                )
            }
            Query::Wand(parts) | Query::Or(parts) => {
                let mut best = 0;
                for part in parts {
                    let Query::Term(term) = part else {
                        continue;
                    };
                    let df = group
                        .ctxs
                        .iter()
                        .map(|ctx| local.term_doc_freq(ctx.xpath, term))
                        .max()
                        .unwrap_or(0);
                    best = best.max(usize::try_from(df).unwrap_or(usize::MAX));
                }
                (best, false)
            }
            // AND, phrase, fuzzy, prefix, wildcard, filters: no safe stat count
            _ => (0, false),
        };
        total = total.max(count);
        exact &= group_exact;
    }
    (total, exact)
}

fn live_doc_count(snapshot: &IndexSnapshot) -> usize {
    let live = snapshot.live_doc_ids().unwrap_or_else(|| {
        snapshot
            .doc_range()
            .map_or_else(RoaringTreemap::new, |(min, max)| {
                (min..=max).filter(|id| !snapshot.is_deleted(*id)).collect()
            })
    });
    usize::try_from(live.len()).unwrap_or(usize::MAX)
}
