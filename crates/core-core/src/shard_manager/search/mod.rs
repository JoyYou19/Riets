//! Search: compiling a request, collecting statistics from every shard, ranking on every
//! shard, and merging the hits into one page.

mod boost;
mod graph;
mod results;
mod spelling;
mod vector;
use std::cmp::Ordering;
use std::collections::HashSet;

use std::sync::Arc;
use std::time::Duration;

use core_index::document::IndexPolicy;
use core_index::numeric_values::NumericValue;
use core_index::types::XPathId;
use core_index::vector::VectorHit;
use core_protocol::command_response_definitions::{
    BoostSpec, MatchMode, SearchCommand, SortMode, TotalHits,
};
use core_protocol::errors::CorelamoError;
use core_query::planner::{RankPlan, TierKind};
use core_query::resolver::{FieldQuery, QueryGroup, compile_query};
use core_query::{CorpusStats, Query, SearchHit, rank_order};
use core_storage::search_database::{SearchDocumentHit, WordStats};
use core_timing::timed;
use roaring::RoaringTreemap;
use simd_json::OwnedValue;
use tokio::task::JoinSet;

use crate::shard_manager::search::boost::apply_boosts;
use crate::shard_manager::search::graph::SearchGraphParts;
use crate::shard_manager_helpers::{
    ResolvedSort, compile_filters, fold_sort_bounds, order_blended, order_strict, resolve_sorts,
};
use crate::shard_worker::PreparedShardSearch;

use self::results::{HighlightSpec, highlight_request};
use self::spelling::{SPELLING_CORRECTION, typed_words};
use self::vector::{FUSION_DEPTH, fuse_keeping_named, vector_request};
use super::ShardManager;

/// Most documents one search returns (`docs`).
const MAX_RESULTS_SIZE: usize = 1000;

/// Most documents a search can page through (offset + docs). The total hit count is not
/// limited by it.
const MAX_WINDOW_SIZE: usize = 10000;
const _: () = assert!(MAX_RESULTS_SIZE <= MAX_WINDOW_SIZE);

/// Largest total hit count a search reports exactly.
const MAX_TOTAL_HITS: usize = 10_000;

/// The page a search returns: `fetch` = offset + limit hits are ranked.
#[derive(Debug, Clone, Copy)]
struct PageRequest {
    limit: usize,
    offset: usize,
    fetch: usize,
}

/// Everything a search decides before it asks a shard anything.
/// holly porno
struct CompiledSearch {
    filters: Option<Arc<std::collections::HashMap<String, FieldQuery>>>,
    groups: Arc<[QueryGroup]>,
    //the bools are anything related to arrays
    highlight: Option<HighlightSpec>,
    match_mode: MatchMode,
    plans_full: Arc<[RankPlan]>,
    plans_no_fuzzy: Arc<[RankPlan]>,
    policy: Arc<IndexPolicy>,
    semantic: Option<(String, Vec<XPathId>)>,
    //when pnly asked for example just the lasets movies..
    sort_only: bool,
    sorts: Option<ResolvedSort>,
    /// hits each shard ranks for a sorted search
    window: usize,
    /// hits each shard ranks: the page, or the fusion depth when vectors are fused
    word_fetch: usize,
    //pers shard only documnets search return
    graph_allowed: Option<Arc<[RoaringTreemap]>>,
    //walk stopped at max nodes
    graph_truncated: bool,
}

/// Every shard prepared for ranking, with the statistics of all of them merged.
struct ShardStatistics {
    corpus: Arc<CorpusStats>,
    /// the plans the shards were prepared with: rank with exactly these
    plans: Arc<[RankPlan]>,
    //a typed word is in at most TYPO MAX DOC FREQ documents it may be a typo
    shards: Vec<Arc<PreparedShardSearch>>,
}

/// Every shard's ranked hits, before they are merged into one order.
struct ShardHits {
    items: Vec<(SearchHit, Vec<Option<NumericValue>>)>,
    bounds: Vec<Vec<(Option<NumericValue>, Option<NumericValue>)>>,
    total: usize,
    more: bool,
}

impl ShardManager {
    // --- the search pipeline, in the order it runs ---

    #[timed(search)]
    pub async fn search(
        &self,
        command: &SearchCommand,
    ) -> Result<(Vec<SearchDocumentHit>, TotalHits), CorelamoError> {
        let Some(page) = requested_page(command)? else {
            return Ok((Vec::new(), TotalHits::default()));
        };

        // check everything first, so no request half-runs before it fails
        if let Some(search_graph) = &command.graph {
            search_graph.check()?;
        }
        if let Some(boosts) = &command.boost {
            BoostSpec::check_all(boosts)?;
        }

        if let Some(request) = vector_request(&command.query)? {
            let restricted = command
                .graph
                .as_ref()
                .is_some_and(|search_graph| search_graph.restrict.is_some());
            if restricted || command.boost.is_some() {
                return Err(CorelamoError::InvalidData(
                    "graph.restrict and boost don't work with a vector-only query yet".to_owned(),
                ));
            }
            return self
                .search_vectors_only(command, request, page.fetch, page.offset, page.limit)
                .await;
        }

        let graph_parts = self.search_graph_parts(command.graph.as_ref()).await?;
        let planned_boosts = self.plan_boosts(command.boost.as_deref()).await?;
        let search = self.compile_search(command, page, graph_parts, !planned_boosts.is_empty())?;
        let stats = self.collect_statistics(&search, &command.query).await?;
        let boosts = self.resolve_boosts(&planned_boosts, &stats.shards).await?;

        // started only now: a corrected re-run must not leave an embedding search running
        let vector_task = search.semantic.clone().map(|(text, xpaths)| {
            self.spawn_vector_search(text, xpaths, FUSION_DEPTH, stats.shards.clone())
        });
        let strict_hits = match search.sorts.as_ref() {
            Some(sorts) if matches!(sorts.mode, SortMode::Strict) => {
                self.rank_strict(&search, &stats, sorts, &command.query)
                    .await?
            }
            _ => None,
        };
        let ranked_hits = match strict_hits {
            Some(strict_hits) => Ok(strict_hits),
            None => self.rank_on_shards(&search, &stats).await,
        };
        let shard_hits = match ranked_hits {
            Ok(shard_hits) => shard_hits,
            Err(e) => {
                if let Some(task) = vector_task {
                    task.abort();
                }
                return Err(e);
            }
        };
        let vectors = match vector_task {
            Some(task) => task.await.ok().flatten(),
            None => None,
        };

        let total_hits = shard_hits.total;
        let shard_more = shard_hits.more;
        let mut items = merge_and_sort(
            &search,
            &stats.plans,
            shard_hits,
            vectors.as_deref(),
            page.fetch,
        );

        // before truncate: a boosted hit below the page must be able to move into it
        if !boosts.is_empty() {
            items = apply_boosts(items, &boosts);
        }

        let complete = search.semantic.is_none() && items.len() < page.fetch;
        let total_hits = total_hits.max(items.len());
        let more =
            (!complete && (shard_more || total_hits > MAX_TOTAL_HITS)) || search.graph_truncated;
        let total_hits = total_hits.min(MAX_TOTAL_HITS);
        let groups = search.groups;
        items.truncate(page.fetch);
        let hits: Vec<SearchHit> = items.into_iter().map(|(hit, _)| hit).collect();
        let CompiledSearch {
            policy, highlight, ..
        } = search;
        let (docs, total) = self
            .resolve_page(
                hits,
                page.offset,
                page.limit,
                total_hits,
                more,
                command,
                policy,
                highlight,
                groups,
                &stats.shards,
                Some(Arc::clone(&stats.corpus)),
                Arc::clone(&stats.plans),
            )
            .await?;
        Ok((docs, total))
    }

    //Turns the request into analyzed queries, filters, sorts, highlighting and rank plans.
    fn compile_search(
        &self,
        command: &SearchCommand,
        page: PageRequest,
        graph_parts: SearchGraphParts,
        has_boosts: bool,
    ) -> Result<CompiledSearch, CorelamoError> {
        let policy = self.policy.read().clone();
        let cascade_order = self.options.read().search.cascade_order();
        let dictionary = self.synonyms.snapshot();
        // one read guard: two reads could see two different analyzer sets
        let (groups, filters) = {
            let analyzers = self.analyzer_set.read();
            let groups = compile_query(
                &command.query,
                command.search_fields.as_deref(),
                &analyzers,
                &policy,
                Some(&dictionary),
                command.wildcard_enabled,
            )?;

            (groups, compile_filters(&analyzers, command, &policy)?)
        };

        let sorts = resolve_sorts(command, &policy)?;
        if has_boosts && sorts.is_some() {
            return Err(CorelamoError::InvalidData(
                "boost: can't be used with sort".to_owned(),
            ));
        }
        let sort_only = sorts.is_some()
            && groups
                .iter()
                .all(|g| matches!(g.query.as_ref(), Some(Query::MatchAll)));

        let strict_sort = sorts
            .as_ref()
            .is_some_and(|s| matches!(s.mode, SortMode::Strict));

        let semantic = self.semantic_fields(&command.query, command, &policy, strict_sort);

        let word_fetch = if semantic.is_some() || has_boosts {
            page.fetch.max(FUSION_DEPTH)
        } else {
            page.fetch
        };

        let window = page.fetch.saturating_mul(50).clamp(1000, 5_000);
        let (plans_full, plans_no_fuzzy) = Self::build_plans(
            &command.query,
            &groups,
            &cascade_order,
            sorts.is_some(),
            window,
            word_fetch,
        );

        let searched: HashSet<XPathId> = groups
            .iter()
            .flat_map(|g| g.ctxs.iter().map(|c| c.xpath))
            .collect();
        let highlight = {
            let analyzers = self.analyzer_set.read();
            highlight_request(command, &policy, &analyzers, &searched)?
        };

        Ok(CompiledSearch {
            policy,
            groups,
            filters,
            sorts,
            sort_only,
            semantic,
            highlight,
            plans_full,
            plans_no_fuzzy,
            match_mode: command.match_mode,
            word_fetch,
            window,
            graph_allowed: graph_parts.allowed,
            graph_truncated: graph_parts.truncated,
        })
    }

    fn build_plans(
        query: &OwnedValue,
        query_groups: &[QueryGroup],
        cascade_order: &[TierKind],
        has_sort: bool,
        window: usize,
        word_fetch: usize,
    ) -> (Arc<[RankPlan]>, Arc<[RankPlan]>) {
        let full: Arc<[RankPlan]> = Arc::from(
            query_groups
                .iter()
                .map(|group| match (query, group.query.as_ref()) {
                    (OwnedValue::String(text), Some(resolved)) => {
                        let has_exact = group.ctxs.iter().any(|ctx| ctx.exact_xpath.is_some());
                        RankPlan::cascade(
                            text,
                            resolved.clone(),
                            &group.analyzer,
                            has_exact,
                            cascade_order,
                        )
                        .stopping_after(if has_sort {
                            window
                        } else {
                            word_fetch
                        })
                    }
                    _ => RankPlan::default(),
                })
                .collect::<Vec<_>>(),
        );
        let no_fuzzy = Arc::from(full.iter().map(RankPlan::without_fuzzy).collect::<Vec<_>>());
        (full, no_fuzzy)
    }

    /// Every shard reads the query and reports its statistics; merged, they make scores the
    /// same whichever shard a document is in. Fuzzy expansions are the costly part, so they are
    /// collected only when a typed word is in no document at all (a second round).
    async fn collect_statistics(
        &self,
        search: &CompiledSearch,
        typed: &OwnedValue,
    ) -> Result<ShardStatistics, CorelamoError> {
        let (corpus, shards) = self
            .collect_statistics_once(
                &search.groups,
                &search.plans_no_fuzzy,
                search.filters.clone(),
                None,
                search.graph_allowed.clone(),
            )
            .await?;
        let words = typed_words(typed, &search.groups, &corpus);
        let has_fuzzy = search
            .plans_full
            .iter()
            .zip(search.plans_no_fuzzy.iter())
            .any(|(full, plain)| full.tiers.len() != plain.tiers.len());
        if !((words.unknown || (SPELLING_CORRECTION && words.rare)) && has_fuzzy) {
            return Ok(ShardStatistics {
                corpus: Arc::new(corpus),
                shards: shards.into_iter().map(Arc::new).collect(),
                plans: search.plans_full.clone(),
            });
        }
        // only the fuzzy leaves are new: everything else is already in `shards`
        let (corpus, shards) = self
            .collect_statistics_once(
                &search.groups,
                &search.plans_full,
                search.filters.clone(),
                Some(shards),
                search.graph_allowed.clone(),
            )
            .await?;
        Ok(ShardStatistics {
            corpus: Arc::new(corpus),
            shards: shards.into_iter().map(Arc::new).collect(),
            plans: search.plans_full.clone(),
        })
    }

    /// One round of `collect_statistics` on every shard. `previous`: the first round's shards,
    /// which a second round extends instead of preparing again.
    async fn collect_statistics_once(
        &self,
        groups: &Arc<[QueryGroup]>,
        plans: &Arc<[RankPlan]>,
        filters: Option<Arc<std::collections::HashMap<String, FieldQuery>>>,
        previous: Option<Vec<PreparedShardSearch>>,
        allowed: Option<Arc<[RoaringTreemap]>>,
    ) -> Result<(CorpusStats, Vec<PreparedShardSearch>), CorelamoError> {
        let mut previous: Vec<Option<PreparedShardSearch>> = match previous {
            Some(shards) => shards.into_iter().map(Some).collect(),
            None => (0..self.shards.len()).map(|_| None).collect(),
        };
        let mut set = JoinSet::new();
        for (index, handle) in self.shards.iter().enumerate() {
            let handle = handle.clone();
            let groups = Arc::clone(groups);
            let plans = Arc::clone(plans);
            let filters = filters.clone();
            let base = previous.get_mut(index).and_then(Option::take);
            let allowed = allowed.clone();
            set.spawn_blocking(move || {
                let shard_allowed = allowed
                    .as_deref()
                    .and_then(|per_shard| per_shard.get(index));
                (
                    index,
                    handle.prepare_search(&groups, &plans, filters.as_deref(), shard_allowed, base),
                )
            });
        }
        let mut prepared: Vec<Option<PreparedShardSearch>> =
            (0..self.shards.len()).map(|_| None).collect();
        let mut corpus = CorpusStats::new();
        while let Some(res) = set.join_next().await {
            let (index, shard) =
                res.map_err(|je| CorelamoError::Internal(format!("shard prepare panicked: {je}")))?;
            corpus.merge(shard.stats());
            prepared[index] = Some(shard);
        }
        let shards = prepared
            .into_iter()
            .enumerate()
            .map(|(index, shard)| {
                shard.ok_or_else(|| {
                    CorelamoError::Internal(format!("shard {index} returned no statistics"))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok((corpus, shards))
    }

    async fn strict_matches_on_shards(
        &self,
        search: &CompiledSearch,
        stats: &ShardStatistics,
        any_word: bool,
    ) -> Result<Vec<RoaringTreemap>, CorelamoError> {
        let match_mode = search.match_mode;
        let tasks: Vec<_> = self
            .shards
            .iter()
            .zip(&stats.shards)
            .map(|(handle, prepared)| {
                let handle = handle.clone();
                let prepared = Arc::clone(prepared);
                let groups = Arc::clone(&search.groups);
                tokio::task::spawn_blocking(move || {
                    handle.strict_matches(&prepared, &groups, match_mode, any_word)
                })
            })
            .collect();

        let mut matches = Vec::with_capacity(tasks.len());
        for task in tasks {
            matches.push(task.await.map_err(|error| {
                CorelamoError::Internal(format!("shard match panicked: {error}"))
            })?);
        }
        Ok(matches)
    }

    /// Strict sort over every match. `None`: no document has all the words and one of them is
    /// probably misspelled, so the caller sorts the most relevant hits instead.
    async fn rank_strict(
        &self,
        search: &CompiledSearch,
        stats: &ShardStatistics,
        sorts: &ResolvedSort,
        typed: &OwnedValue,
    ) -> Result<Option<ShardHits>, CorelamoError> {
        let mut matches = self.strict_matches_on_shards(search, stats, false).await?;
        let is_text = matches!(typed, OwnedValue::String(_)) && !search.sort_only;
        if is_text && matches.iter().all(RoaringTreemap::is_empty) {
            if typed_words(typed, &search.groups, &stats.corpus).unknown {
                return Ok(None);
            }
            matches = self.strict_matches_on_shards(search, stats, true).await?;
        }

        let (keep, match_mode, sort_only) =
            (search.word_fetch, search.match_mode, search.sort_only);
        let tasks: Vec<_> = self
            .shards
            .iter()
            .zip(&stats.shards)
            .zip(matches)
            .map(|((handle, prepared), shard_matches)| {
                let handle = handle.clone();
                let prepared = Arc::clone(prepared);
                let corpus = Arc::clone(&stats.corpus);
                let groups = Arc::clone(&search.groups);
                let plans = Arc::clone(&stats.plans);
                let sort_fields = Arc::clone(&sorts.fields);
                tokio::task::spawn_blocking(move || {
                    handle.rank_strict(
                        &prepared,
                        &corpus,
                        &groups,
                        &plans,
                        &sort_fields,
                        &shard_matches,
                        keep,
                        match_mode,
                        sort_only,
                    )
                })
            })
            .collect();

        let mut shard_hits = ShardHits {
            items: Vec::new(),
            bounds: Vec::new(),
            total: 0,
            more: false,
        };
        for task in tasks {
            let ranked = task.await.map_err(|error| {
                CorelamoError::Internal(format!("shard search panicked: {error}"))
            })?;
            shard_hits.total += ranked.total;
            shard_hits.items.extend(ranked.items);
        }
        Ok(Some(shard_hits))
    }
    /// Every shard ranks its documents with the merged statistics and the plans it was
    /// prepared with.
    async fn rank_on_shards(
        &self,
        search: &CompiledSearch,
        stats: &ShardStatistics,
    ) -> Result<ShardHits, CorelamoError> {
        let mut set = JoinSet::new();
        for (handle, prepared) in self.shards.iter().zip(&stats.shards) {
            let handle = handle.clone();
            let prepared = Arc::clone(prepared);
            let corpus = Arc::clone(&stats.corpus);
            let groups = Arc::clone(&search.groups);
            let plans = Arc::clone(&stats.plans);
            let sort_fields = search.sorts.as_ref().map(|s| Arc::clone(&s.fields));
            let (window, word_fetch, match_mode) =
                (search.window, search.word_fetch, search.match_mode);
            let sort_only = search.sort_only;
            set.spawn_blocking(move || match sort_fields.as_ref() {
                Some(sort_fields) => handle.rank_sorted(
                    &prepared,
                    &corpus,
                    &groups,
                    &plans,
                    sort_fields,
                    window,
                    match_mode,
                    sort_only,
                ),
                None => {
                    handle.rank_top_k(&prepared, &corpus, &groups, &plans, word_fetch, match_mode)
                }
            });
        }

        let mut shard_hits = ShardHits {
            items: Vec::new(),
            bounds: Vec::new(),
            total: 0,
            more: false,
        };
        let mut first_err = None;
        while let Some(res) = set.join_next().await {
            match res {
                Ok(Ok(ranked)) => {
                    shard_hits.total += ranked.total;
                    shard_hits.items.extend(ranked.items);
                    shard_hits.more |= !ranked.exact;
                    if !ranked.bounds.is_empty() {
                        shard_hits.bounds.push(ranked.bounds);
                    }
                }
                Ok(Err(e)) if first_err.is_none() => {
                    first_err = Some(e);
                }
                Err(je) if first_err.is_none() => {
                    first_err = Some(CorelamoError::Internal(format!(
                        "shard search panicked: {je}"
                    )));
                }
                _ => {}
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(shard_hits),
        }
    }

    pub fn record_search(&self, failed: bool, elapsed: Duration) {
        self.db_stats.record_search(failed, elapsed);
    }

    // --- word statistics ---

    #[timed(retrieve_opps)]
    pub async fn info_words(&self, words: Vec<String>) -> Result<Vec<WordStats>, CorelamoError> {
        if words.is_empty() {
            return Ok(Vec::new());
        }

        let xpaths = Arc::new(self.policy.read().searchable_xpaths());
        let analyzers_map = self
            .policy
            .read()
            .field_analyzers(&self.analyzer_set.read());

        let mut set = JoinSet::new();
        for handle in &self.shards {
            let handle = handle.clone();
            let words = words.clone();
            let xpaths = Arc::clone(&xpaths);
            let analyzers_map = analyzers_map.clone();
            set.spawn_blocking(move || handle.info_words_direct(&words, &xpaths, &analyzers_map));
        }

        let mut merged: Vec<WordStats> = words
            .iter()
            .map(|word| WordStats {
                word: word.clone(),
                occurrences: 0,
                documents: 0,
            })
            .collect();

        let mut first_err = None;
        while let Some(res) = set.join_next().await {
            match res {
                Ok(Ok(shard_stats)) => {
                    for (i, s) in shard_stats.into_iter().enumerate() {
                        if let Some(m) = merged.get_mut(i) {
                            m.occurrences += s.occurrences;
                            m.documents += s.documents;
                        }
                    }
                }
                Ok(Err(e)) if first_err.is_none() => {
                    first_err = Some(e);
                }
                Err(je) if first_err.is_none() => {
                    first_err = Some(CorelamoError::Internal(format!(
                        "info-words shard task panicked: {je}"
                    )));
                }
                _ => {}
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        Ok(merged)
    }
}

/// The requested page, or `None` when it holds no documents.
fn requested_page(command: &SearchCommand) -> Result<Option<PageRequest>, CorelamoError> {
    let limit = command.docs.unwrap_or(10);
    if limit > MAX_RESULTS_SIZE {
        return Err(CorelamoError::InvalidData(format!(
            "docs may be at most {MAX_RESULTS_SIZE}, got {limit}"
        )));
    }

    let offset = command.offset.unwrap_or(0);
    let fetch = offset
        .checked_add(limit)
        .filter(|&fetch| fetch <= MAX_WINDOW_SIZE)
        .ok_or_else(|| {
            CorelamoError::InvalidData(format!(
                "offset + docs may be at most {MAX_WINDOW_SIZE}, got {offset} + {limit}"
            ))
        })?;
    Ok((fetch > 0).then_some(PageRequest {
        limit,
        offset,
        fetch,
    }))
}

fn merge_and_sort(
    search: &CompiledSearch,
    plans: &[RankPlan],
    shard_hits: ShardHits,
    vectors: Option<&[VectorHit]>,
    keep: usize,
) -> Vec<(SearchHit, Vec<Option<NumericValue>>)> {
    let mut items = shard_hits.items;
    let named_limit = plans
        .iter()
        .map(RankPlan::named_tier_limit)
        .min()
        .unwrap_or(0);
    let order = |(a, _): &(SearchHit, _), (b, _): &(SearchHit, _)| rank_order(a, b);
    match search.sorts.as_ref() {
        Some(sorts) => {
            // the blend and strict orders read every item
            items.sort_unstable_by(order);
            if let Some(vectors) = vectors {
                // vector-only documents carry no sort keys: fuse only what the words found
                items = fuse_keeping_named(items, vectors, named_limit, false);
            }
            let bounds = fold_sort_bounds(&sorts.fields, shard_hits.bounds);
            match sorts.mode {
                SortMode::Blend => order_blended(&mut items, &sorts.fields, &bounds),
                SortMode::Strict => order_strict(&mut items, &sorts.fields),
            }
        }
        None => {
            if let Some(vectors) = vectors {
                sort_best(&mut items, search.word_fetch, order);
                items.truncate(search.word_fetch);
                items = fuse_keeping_named(items, vectors, named_limit, true);
            } else {
                sort_best(&mut items, keep, order);
            }
        }
    }
    items
}

/// Puts the best `keep` items first, in order, and leaves the rest unsorted: only the first
/// `keep` are read, the others only counted.
fn sort_best<T>(items: &mut [T], keep: usize, mut order: impl FnMut(&T, &T) -> Ordering) {
    if keep < items.len() {
        items.select_nth_unstable_by(keep, &mut order);
    }
    if let Some(best) = items.get_mut(..keep.min(items.len())) {
        best.sort_unstable_by(order);
    }
}
