use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::ops::Bound;
use std::sync::Arc;

use chrono::Utc;
use fjall::Readable;
use serde::Deserialize;
use tantivy::collector::TopDocs;
use tantivy::columnar::Column;
use tantivy::query::{
    AllQuery, BooleanQuery, Occur, PhraseQuery, Query, RangeQuery, RegexQuery, TermQuery,
};
use tantivy::schema::IndexRecordOption;
use tantivy::{Score, SegmentReader, Term};

use crate::db::{encode_u64, DbError, SearchFields, Store, TorrentRecord};
use crate::taxonomy;
use crate::torrents::query::{
    contains_cjk, fold_text, has_operator_chars, MatchScratch, ParsedQuery, QueryTerm,
    SearchFilters, SortDir, SortField,
};
use crate::torrents::repo::{self, FreshCounts, FreshResult};

const MIN_CANDIDATE_POOL: usize = 2_000;
const MAX_CANDIDATE_POOL: usize = 20_000;
const CANDIDATE_MULTIPLIER: usize = 20;
const SEEDER_BOOST_WEIGHT: f32 = 0.15;
const MAX_INITIAL_HEAP_CAP: usize = 4_096;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) struct LatestSortKey {
    key: (u64, i64, Reverse<u64>),
    desc: bool,
}

impl LatestSortKey {
    pub(crate) fn new(primary: u64, published_at: i64, id: u64, desc: bool) -> Self {
        Self {
            key: (primary, published_at, Reverse(id)),
            desc,
        }
    }

    pub(crate) fn id(&self) -> u64 {
        self.key.2 .0
    }
}

impl Ord for LatestSortKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let ord = self.key.cmp(&other.key);
        if self.desc {
            ord.reverse()
        } else {
            ord
        }
    }
}

impl PartialOrd for LatestSortKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, Copy)]
struct RankedHit {
    score: f32,
    published_at: i64,
    seeders: u32,
    size_in_bytes: u64,
    id: u64,
}

struct SegmentFastFields {
    id: Column<u64>,
    seeders: Column<u64>,
    published_at: Column<i64>,
    size_in_bytes: Column<u64>,
    category_id: Column<u64>,
    source_id: Column<u64>,
    is_dht: Column<u64>,
    file_count: Column<u64>,
}

impl SegmentFastFields {
    fn from_segment(seg: &SegmentReader) -> Result<Option<Self>, tantivy::TantivyError> {
        if seg.num_docs() == 0 {
            return Ok(None);
        }
        let fast = seg.fast_fields();
        Ok(Some(Self {
            id: fast.u64("id")?,
            seeders: fast.u64("seeders")?,
            published_at: fast.i64("published_at")?,
            size_in_bytes: fast.u64("size_in_bytes")?,
            category_id: fast.u64("category_id")?,
            source_id: fast.u64("source_id")?,
            is_dht: fast.u64("is_dht")?,
            file_count: fast.u64("file_count")?,
        }))
    }
}

#[derive(Debug, Deserialize)]
struct MatchProbe<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
    #[serde(default, borrow, deserialize_with = "deserialize_opt_cow_str")]
    description: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    file_names: Cow<'a, str>,
}

#[derive(Debug, Deserialize)]
struct NameOnlyProbe<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
}

fn deserialize_opt_cow_str<'de: 'a, 'a, D>(
    deserializer: D,
) -> Result<Option<Cow<'a, str>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct CowStrVisitor;
    impl<'de> serde::de::Visitor<'de> for CowStrVisitor {
        type Value = Cow<'de, str>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a string")
        }

        fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
            Ok(Cow::Borrowed(v))
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
            Ok(Cow::Owned(v.to_owned()))
        }

        fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
            Ok(Cow::Owned(v))
        }
    }

    struct OptCowStrVisitor;
    impl<'de> serde::de::Visitor<'de> for OptCowStrVisitor {
        type Value = Option<Cow<'de, str>>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an optional string")
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_str(CowStrVisitor).map(Some)
        }
    }

    deserializer
        .deserialize_option(OptCowStrVisitor)
        .map(|opt| {
            opt.map(|c| match c {
                Cow::Borrowed(s) => Cow::Borrowed(s),
                Cow::Owned(s) => Cow::Owned(s),
            })
        })
}

/// Paginated torrent search result with exact total match count.
#[derive(Debug, Clone)]
pub struct SearchResult {
    pub items: Vec<TorrentRecord>,
    pub total: usize,
}

/// Live facet counts computed directly from Tantivy fast fields across alive documents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FacetCounts {
    pub by_source: HashMap<u64, u64>,
    pub by_category_non_dht: HashMap<u32, u64>,
    pub by_category_all: HashMap<u32, u64>,
}

/// Compute exact per-source and per-category counts from Tantivy columnar fast fields, cached
/// per reader generation in `store`.
pub fn compute_facet_counts(store: &Store) -> Result<FacetCounts, DbError> {
    if let Some(cached) = store.cached_facet_counts() {
        return Ok((*cached).clone());
    }
    let generation = store.index_generation();
    let searcher = store.tantivy_reader().searcher();
    let mut counts = FacetCounts::default();

    for seg in searcher.segment_readers() {
        if seg.num_docs() == 0 {
            continue;
        }
        let fast = seg.fast_fields();
        let source_col = fast.u64("source_id")?;
        let category_col = fast.u64("category_id")?;
        let is_dht_col = fast.u64("is_dht")?;
        let alive = seg.alive_bitset();

        for doc_id in 0..seg.max_doc() {
            if let Some(bits) = alive {
                if !bits.is_alive(doc_id) {
                    continue;
                }
            }
            if let Some(source_id) = source_col.first(doc_id) {
                *counts.by_source.entry(source_id).or_insert(0) += 1;
            }
            if let Some(cat_id) = category_col
                .first(doc_id)
                .and_then(|id| u32::try_from(id).ok())
            {
                *counts.by_category_all.entry(cat_id).or_insert(0) += 1;
                if is_dht_col.first(doc_id) == Some(0) {
                    *counts.by_category_non_dht.entry(cat_id).or_insert(0) += 1;
                }
            }
        }
    }

    store.store_facet_counts(generation, Arc::new(counts.clone()));
    Ok(counts)
}

/// Scan Tantivy columnar fast fields to filter, count, and rank latest torrents without touching
/// `fjall` until materializing the final requested page.
pub fn list_latest_from_fast_fields(
    store: &Store,
    filters: &SearchFilters,
    now: i64,
) -> Result<(Vec<TorrentRecord>, usize), DbError> {
    let searcher = store.tantivy_reader().searcher();
    let compiled = filters.compile(now);
    let desc = filters.dir == SortDir::Desc;
    let page_end = filters.offset.saturating_add(filters.limit);
    let mut heap: BinaryHeap<LatestSortKey> =
        BinaryHeap::with_capacity(page_end.min(MAX_INITIAL_HEAP_CAP));
    let mut total = 0usize;

    for seg in searcher.segment_readers() {
        let Some(cols) = SegmentFastFields::from_segment(seg)? else {
            continue;
        };
        let alive = seg.alive_bitset();
        for doc_id in 0..seg.max_doc() {
            if let Some(bits) = alive {
                if !bits.is_alive(doc_id) {
                    continue;
                }
            }
            let Some(id) = cols.id.first(doc_id) else {
                continue;
            };
            let published_at = cols.published_at.first(doc_id).unwrap_or(0);
            let seeders = cols
                .seeders
                .first(doc_id)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(u32::MAX);
            let size_in_bytes = cols.size_in_bytes.first(doc_id).unwrap_or(0);
            let category_id = cols
                .category_id
                .first(doc_id)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let source_id = cols.source_id.first(doc_id).unwrap_or(0);
            let is_dht = cols.is_dht.first(doc_id).unwrap_or(0) != 0;
            let file_count = cols.file_count.first(doc_id).unwrap_or(0);

            if !compiled.matches_scalars(
                category_id,
                source_id,
                is_dht,
                size_in_bytes,
                seeders,
                file_count,
                published_at,
                false,
            ) {
                continue;
            }
            total += 1;
            if page_end == 0 {
                continue;
            }
            let primary = match filters.sort {
                SortField::Relevance | SortField::PublishedAt => 0,
                SortField::Seeders => u64::from(seeders),
                SortField::Size => size_in_bytes,
            };
            let sort_key = LatestSortKey::new(primary, published_at, id, desc);
            if heap.len() < page_end {
                heap.push(sort_key);
            } else if let Some(worst) = heap.peek() {
                if sort_key < *worst {
                    heap.pop();
                    heap.push(sort_key);
                }
            }
        }
    }

    if filters.limit == 0 || filters.offset >= total {
        return Ok((Vec::new(), total));
    }

    let snapshot = store.database().snapshot();
    let ks = store.keyspaces();
    let mut page = Vec::with_capacity(filters.limit.min(total - filters.offset));
    for entry in heap
        .into_sorted_vec()
        .into_iter()
        .skip(filters.offset)
        .take(filters.limit)
    {
        if let Some(raw) = snapshot.get(&ks.torrents, encode_u64(entry.id()))? {
            page.push(serde_json::from_slice(&raw)?);
        }
    }
    Ok((page, total))
}

/// Scan Tantivy columnar fast fields to compute Fresh feed counts and return the requested newest
/// page without touching `fjall` until materializing the final page items.
pub fn list_fresh_from_fast_fields(
    store: &Store,
    window_secs: i64,
    category_ids: &[u32],
    include_dht: bool,
    limit: usize,
    offset: usize,
    now: i64,
) -> Result<FreshResult, DbError> {
    let cutoff = now.saturating_sub(window_secs.max(0));
    let mut selected: Vec<u32> = category_ids.to_vec();
    if selected.len() > 1 {
        selected.sort_unstable();
        selected.dedup();
    }
    let page_end = offset.saturating_add(limit);
    let mut heap: BinaryHeap<LatestSortKey> =
        BinaryHeap::with_capacity(page_end.min(MAX_INITIAL_HEAP_CAP));
    let mut counts = FreshCounts::default();
    let mut total = 0usize;

    let searcher = store.tantivy_reader().searcher();
    for seg in searcher.segment_readers() {
        if seg.num_docs() == 0 {
            continue;
        }
        let fast = seg.fast_fields();
        let id_col = fast.u64("id")?;
        let pub_col = fast.i64("published_at")?;
        let cat_col = fast.u64("category_id")?;
        let dht_col = fast.u64("is_dht")?;
        let alive = seg.alive_bitset();

        for doc_id in 0..seg.max_doc() {
            if let Some(bits) = alive {
                if !bits.is_alive(doc_id) {
                    continue;
                }
            }
            let Some(published_at) = pub_col.first(doc_id) else {
                continue;
            };
            if !(cutoff..=now).contains(&published_at) {
                continue;
            }
            if !include_dht && dht_col.first(doc_id).unwrap_or(0) != 0 {
                continue;
            }
            let Some(id) = id_col.first(doc_id) else {
                continue;
            };
            let category_id = cat_col
                .first(doc_id)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);

            counts.total += 1;
            let parent = taxonomy::by_id(category_id).and_then(|cat| cat.parent_id);
            *counts.categories.entry(category_id).or_default() += 1;
            if let Some(parent_id) = parent {
                *counts.categories.entry(parent_id).or_default() += 1;
            }

            let matches_cat = selected.is_empty()
                || selected.binary_search(&category_id).is_ok()
                || parent.is_some_and(|pid| selected.binary_search(&pid).is_ok());
            if !matches_cat {
                continue;
            }

            total += 1;
            if page_end == 0 {
                continue;
            }
            let sort_key = LatestSortKey::new(0, published_at, id, true);
            if heap.len() < page_end {
                heap.push(sort_key);
            } else if let Some(worst) = heap.peek() {
                if sort_key < *worst {
                    heap.pop();
                    heap.push(sort_key);
                }
            }
        }
    }

    if limit == 0 || offset >= total {
        return Ok(FreshResult {
            items: Vec::new(),
            total,
            counts,
        });
    }

    let snapshot = store.database().snapshot();
    let ks = store.keyspaces();
    let mut items = Vec::with_capacity(limit.min(total - offset));
    for entry in heap.into_sorted_vec().into_iter().skip(offset).take(limit) {
        if let Some(raw) = snapshot.get(&ks.torrents, encode_u64(entry.id()))? {
            items.push(serde_json::from_slice(&raw)?);
        }
    }

    Ok(FreshResult {
        items,
        total,
        counts,
    })
}

/// Search torrents using dual-tokenizer Tantivy queries, facet filters, exact DSL post-filtering,
/// and BM25 + logarithmic seeder ranking.
pub fn search_torrents(
    store: &Store,
    query: &ParsedQuery,
    filters: &SearchFilters,
) -> Result<SearchResult, DbError> {
    if !query.has_positive_clauses() && !query.has_exclusions() {
        let (items, total) = repo::list_latest(store, filters)?;
        return Ok(SearchResult { items, total });
    }

    let now = Utc::now().timestamp();
    let fields = store.search_fields();
    let mut must_clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
    let mut needs_scan = false;

    for phrase in &query.phrases {
        match build_phrase_clause(fields, phrase, filters.names_only) {
            Some(clause) => must_clauses.push((Occur::Must, clause)),
            None => needs_scan = true,
        }
    }

    for term in &query.terms {
        match build_term_clause(fields, term, filters.names_only, query.plain_mode) {
            Some(clause) => must_clauses.push((Occur::Must, clause)),
            None => needs_scan = true,
        }
    }

    let is_scan_fallback = must_clauses.is_empty() || needs_scan;
    if is_scan_fallback {
        must_clauses.push((Occur::Must, Box::new(AllQuery)));
    }

    for raw in &query.excluded_words {
        if !has_operator_chars(raw) && !contains_cjk(raw) {
            let folded = fold_text(raw);
            if !folded.is_empty() && !folded.contains(char::is_whitespace) {
                let name_term = Term::from_field_text(fields.name_words, &folded);
                must_clauses.push((
                    Occur::MustNot,
                    Box::new(TermQuery::new(name_term, IndexRecordOption::Basic)),
                ));
                if !filters.names_only {
                    let body_term = Term::from_field_text(fields.body_words, &folded);
                    must_clauses.push((
                        Occur::MustNot,
                        Box::new(TermQuery::new(body_term, IndexRecordOption::Basic)),
                    ));
                }
            }
        }
    }

    let exclude_dht =
        !query.has_positive_clauses() && !filters.include_dht && filters.source_ids.is_empty();
    append_filter_clauses(&mut must_clauses, fields, filters, now, exclude_dht);

    let tantivy_query = BooleanQuery::new(must_clauses);
    let candidate_limit = filters
        .offset
        .saturating_add(filters.limit)
        .saturating_mul(CANDIDATE_MULTIPLIER)
        .clamp(MIN_CANDIDATE_POOL, MAX_CANDIDATE_POOL);

    let searcher = store.tantivy_reader().searcher();
    let top_docs: Vec<(Score, tantivy::DocAddress)> = if is_scan_fallback {
        searcher
            .search(
                &tantivy_query,
                &TopDocs::with_limit(candidate_limit)
                    .order_by_fast_field::<i64>("published_at", tantivy::Order::Desc),
            )?
            .into_iter()
            .map(|(_, doc_addr)| (1.0, doc_addr))
            .collect()
    } else {
        searcher.search(&tantivy_query, &TopDocs::with_limit(candidate_limit))?
    };

    let seg_fields: Vec<Option<SegmentFastFields>> = searcher
        .segment_readers()
        .iter()
        .map(SegmentFastFields::from_segment)
        .collect::<Result<Vec<_>, tantivy::TantivyError>>()?;

    let snapshot = store.database().snapshot();
    let ks = store.keyspaces();
    let mut scratch = MatchScratch::default();
    let compiled_filters = filters.compile(now);
    let query_has_terms = query.has_positive_clauses();

    let mut ranked: Vec<RankedHit> = Vec::with_capacity(top_docs.len());
    for (bm25, doc_addr) in top_docs {
        let Some(Some(cols)) = seg_fields.get(doc_addr.segment_ord as usize) else {
            continue;
        };
        let doc_id = doc_addr.doc_id;
        let Some(id) = cols.id.first(doc_id) else {
            continue;
        };
        let seeders = cols
            .seeders
            .first(doc_id)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(u32::MAX);
        let published_at = cols.published_at.first(doc_id).unwrap_or(0);
        let size_in_bytes = cols.size_in_bytes.first(doc_id).unwrap_or(0);
        let category_id = cols
            .category_id
            .first(doc_id)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let source_id = cols.source_id.first(doc_id).unwrap_or(0);
        let is_dht = cols.is_dht.first(doc_id).unwrap_or(0) != 0;
        let file_count = cols.file_count.first(doc_id).unwrap_or(0);

        if !compiled_filters.matches_scalars(
            category_id,
            source_id,
            is_dht,
            size_in_bytes,
            seeders,
            file_count,
            published_at,
            query_has_terms,
        ) {
            continue;
        }
        let Some(raw) = snapshot.get(&ks.torrents, encode_u64(id))? else {
            continue;
        };
        let matched = if filters.names_only {
            let probe: NameOnlyProbe<'_> = serde_json::from_slice(&raw)?;
            query.matches_record_with_scratch(&probe.name, None, "", true, &mut scratch)
        } else {
            let probe: MatchProbe<'_> = serde_json::from_slice(&raw)?;
            query.matches_record_with_scratch(
                &probe.name,
                probe.description.as_deref(),
                &probe.file_names,
                false,
                &mut scratch,
            )
        };
        if !matched {
            continue;
        }
        let score = bm25 * (1.0 + SEEDER_BOOST_WEIGHT * (1.0 + seeders as f32).ln());
        ranked.push(RankedHit {
            score,
            published_at,
            seeders,
            size_in_bytes,
            id,
        });
    }

    sort_ranked(&mut ranked, filters.sort, filters.dir);
    let total = ranked.len();
    let mut items = Vec::with_capacity(total.saturating_sub(filters.offset).min(filters.limit));
    for hit in ranked.into_iter().skip(filters.offset).take(filters.limit) {
        if let Some(raw) = snapshot.get(&ks.torrents, encode_u64(hit.id))? {
            items.push(serde_json::from_slice(&raw)?);
        }
    }

    Ok(SearchResult { items, total })
}

fn append_filter_clauses(
    must: &mut Vec<(Occur, Box<dyn Query>)>,
    fields: &SearchFields,
    filters: &SearchFilters,
    now: i64,
    exclude_dht: bool,
) {
    if exclude_dht {
        let term = Term::from_field_u64(fields.is_dht, 0);
        must.push((
            Occur::Must,
            Box::new(TermQuery::new(term, IndexRecordOption::Basic)),
        ));
    }

    let expanded_cats = filters.expanded_category_ids();
    if !expanded_cats.is_empty() {
        let cat_clauses: Vec<(Occur, Box<dyn Query>)> = expanded_cats
            .into_iter()
            .map(|cat_id| {
                let term = Term::from_field_u64(fields.category_id, u64::from(cat_id));
                (
                    Occur::Should,
                    Box::new(TermQuery::new(term, IndexRecordOption::Basic)) as Box<dyn Query>,
                )
            })
            .collect();
        must.push((Occur::Must, Box::new(BooleanQuery::new(cat_clauses))));
    }

    if !filters.source_ids.is_empty() {
        let src_clauses: Vec<(Occur, Box<dyn Query>)> = filters
            .source_ids
            .iter()
            .map(|&src_id| {
                let term = Term::from_field_u64(fields.source_id, src_id);
                (
                    Occur::Should,
                    Box::new(TermQuery::new(term, IndexRecordOption::Basic)) as Box<dyn Query>,
                )
            })
            .collect();
        must.push((Occur::Must, Box::new(BooleanQuery::new(src_clauses))));
    }

    if filters.min_size.is_some() || filters.max_size.is_some() {
        let lower = filters.min_size.map_or(Bound::Unbounded, Bound::Included);
        let upper = filters.max_size.map_or(Bound::Unbounded, Bound::Included);
        must.push((
            Occur::Must,
            Box::new(RangeQuery::new_u64_bounds(
                "size_in_bytes".to_string(),
                lower,
                upper,
            )),
        ));
    }

    if filters.min_seeders.is_some() || filters.max_seeders.is_some() {
        let lower = filters
            .min_seeders
            .map_or(Bound::Unbounded, |v| Bound::Included(u64::from(v)));
        let upper = filters
            .max_seeders
            .map_or(Bound::Unbounded, |v| Bound::Included(u64::from(v)));
        must.push((
            Occur::Must,
            Box::new(RangeQuery::new_u64_bounds(
                "seeders".to_string(),
                lower,
                upper,
            )),
        ));
    }

    if filters.min_age_secs.is_some() || filters.max_age_secs.is_some() {
        let lower = filters.max_age_secs.map_or(Bound::Unbounded, |s| {
            Bound::Included(now.saturating_sub(s.max(0)))
        });
        let upper = filters.min_age_secs.map_or(Bound::Unbounded, |s| {
            Bound::Included(now.saturating_sub(s.max(0)))
        });
        must.push((
            Occur::Must,
            Box::new(RangeQuery::new_i64_bounds(
                "published_at".to_string(),
                lower,
                upper,
            )),
        ));
    }
}

fn build_term_clause(
    fields: &SearchFields,
    term: &QueryTerm,
    names_only: bool,
    plain_mode: bool,
) -> Option<Box<dyn Query>> {
    match term {
        QueryTerm::Word(word) => build_word_clause(fields, word, names_only, plain_mode),
        QueryTerm::Wildcard(pattern) => build_wildcard_clause(fields, pattern, names_only),
        QueryTerm::Or(branches) => {
            let mut should = Vec::new();
            for branch in branches {
                let clause = build_term_clause(fields, branch, names_only, plain_mode)?;
                should.push((Occur::Should, clause));
            }
            if should.is_empty() {
                None
            } else {
                Some(Box::new(BooleanQuery::new(should)))
            }
        }
    }
}

fn build_phrase_clause(
    fields: &SearchFields,
    phrase: &str,
    names_only: bool,
) -> Option<Box<dyn Query>> {
    let folded = fold_text(phrase);
    if contains_cjk(&folded) {
        return build_word_clause(fields, phrase, names_only, false);
    }
    let words: Vec<&str> = folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return None;
    }
    if words.len() == 1 {
        return Some(field_words_query(fields, words[0], names_only));
    }

    let name_terms: Vec<Term> = words
        .iter()
        .map(|w| Term::from_field_text(fields.name_words, w))
        .collect();
    let name_phrase: Box<dyn Query> = Box::new(PhraseQuery::new(name_terms));
    if names_only {
        return Some(name_phrase);
    }

    let body_terms: Vec<Term> = words
        .iter()
        .map(|w| Term::from_field_text(fields.body_words, w))
        .collect();
    let body_phrase: Box<dyn Query> = Box::new(PhraseQuery::new(body_terms));
    Some(Box::new(BooleanQuery::new(vec![
        (Occur::Should, name_phrase),
        (Occur::Should, body_phrase),
    ])))
}

fn build_word_clause(
    fields: &SearchFields,
    word: &str,
    names_only: bool,
    plain_mode: bool,
) -> Option<Box<dyn Query>> {
    let folded = fold_text(word);
    if folded.is_empty() {
        return None;
    }
    if plain_mode && has_operator_chars(&folded) {
        let parts: Vec<&str> = folded
            .split(|c: char| !c.is_alphanumeric())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.is_empty() {
            return None;
        }
        let mut must = Vec::new();
        for part in parts {
            must.push((
                Occur::Must,
                build_single_atom_clause(fields, part, names_only)?,
            ));
        }
        return Some(Box::new(BooleanQuery::new(must)));
    }

    if contains_cjk(&folded) {
        return build_cjk_ngram_clause(fields, &folded, names_only);
    }

    let parts: Vec<&str> = folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    if parts.len() == 1 {
        return build_single_atom_clause(fields, parts[0], names_only);
    }

    let mut must = Vec::new();
    for part in parts {
        must.push((
            Occur::Must,
            build_single_atom_clause(fields, part, names_only)?,
        ));
    }
    Some(Box::new(BooleanQuery::new(must)))
}

fn build_single_atom_clause(
    fields: &SearchFields,
    token: &str,
    names_only: bool,
) -> Option<Box<dyn Query>> {
    if contains_cjk(token) {
        return build_cjk_ngram_clause(fields, token, names_only);
    }
    let char_len = token.chars().count();
    if char_len < 3 {
        return Some(field_words_query(fields, token, names_only));
    }

    // Query both word tokens (handles accent folding) and trigrams (handles joined compounds).
    let mut should = vec![(Occur::Should, field_words_query(fields, token, names_only))];
    if let Some(trigram_q) = build_trigram_clause(fields, token, names_only) {
        should.push((Occur::Should, trigram_q));
    }
    Some(Box::new(BooleanQuery::new(should)))
}

fn build_cjk_ngram_clause(
    fields: &SearchFields,
    token: &str,
    names_only: bool,
) -> Option<Box<dyn Query>> {
    let chars: Vec<char> = token.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.len() < 3 {
        return None;
    }
    let trigrams: Vec<String> = chars.windows(3).map(|w| w.iter().collect()).collect();
    let name_q = all_trigrams_query(fields.name_ngrams, &trigrams);
    if names_only {
        return Some(name_q);
    }
    let body_q = all_trigrams_query(fields.body_ngrams, &trigrams);
    Some(Box::new(BooleanQuery::new(vec![
        (Occur::Should, name_q),
        (Occur::Should, body_q),
    ])))
}

fn build_trigram_clause(
    fields: &SearchFields,
    token: &str,
    names_only: bool,
) -> Option<Box<dyn Query>> {
    let chars: Vec<char> = token.chars().collect();
    if chars.len() < 3 {
        return None;
    }
    let trigrams: Vec<String> = chars.windows(3).map(|w| w.iter().collect()).collect();
    let name_q = all_trigrams_query(fields.name_ngrams, &trigrams);
    if names_only {
        return Some(name_q);
    }
    let body_q = all_trigrams_query(fields.body_ngrams, &trigrams);
    Some(Box::new(BooleanQuery::new(vec![
        (Occur::Should, name_q),
        (Occur::Should, body_q),
    ])))
}

fn all_trigrams_query(field: tantivy::schema::Field, trigrams: &[String]) -> Box<dyn Query> {
    if trigrams.len() == 1 {
        let term = Term::from_field_text(field, &trigrams[0]);
        return Box::new(TermQuery::new(term, IndexRecordOption::Basic));
    }
    let must = trigrams
        .iter()
        .map(|g| {
            let term = Term::from_field_text(field, g);
            (
                Occur::Must,
                Box::new(TermQuery::new(term, IndexRecordOption::Basic)) as Box<dyn Query>,
            )
        })
        .collect();
    Box::new(BooleanQuery::new(must))
}

fn field_words_query(fields: &SearchFields, token: &str, names_only: bool) -> Box<dyn Query> {
    let name_q: Box<dyn Query> = Box::new(TermQuery::new(
        Term::from_field_text(fields.name_words, token),
        IndexRecordOption::WithFreqs,
    ));
    if names_only {
        return name_q;
    }
    let body_q: Box<dyn Query> = Box::new(TermQuery::new(
        Term::from_field_text(fields.body_words, token),
        IndexRecordOption::WithFreqs,
    ));
    Box::new(BooleanQuery::new(vec![
        (Occur::Should, name_q),
        (Occur::Should, body_q),
    ]))
}

fn build_wildcard_clause(
    fields: &SearchFields,
    pattern: &str,
    names_only: bool,
) -> Option<Box<dyn Query>> {
    let folded = fold_text(pattern);
    if folded.is_empty() || contains_cjk(&folded) {
        return None;
    }
    // SimpleTokenizer splits words on non-alphanumeric chars; fall back to scan if pattern spans punctuation.
    if folded.chars().any(|c| c != '*' && !c.is_alphanumeric()) {
        return None;
    }

    let mut regex_pat = String::with_capacity(folded.len() + 4);
    for ch in folded.chars() {
        if ch == '*' {
            regex_pat.push_str(".*");
        } else {
            push_regex_escaped(&mut regex_pat, ch);
        }
    }

    let name_q = RegexQuery::from_pattern(&regex_pat, fields.name_words).ok()?;
    if names_only {
        return Some(Box::new(name_q));
    }
    let body_q = RegexQuery::from_pattern(&regex_pat, fields.body_words).ok()?;
    Some(Box::new(BooleanQuery::new(vec![
        (Occur::Should, Box::new(name_q) as Box<dyn Query>),
        (Occur::Should, Box::new(body_q) as Box<dyn Query>),
    ])))
}

fn push_regex_escaped(out: &mut String, ch: char) {
    if matches!(
        ch,
        '.' | '+' | '?' | '^' | '$' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\\'
    ) {
        out.push('\\');
    }
    out.push(ch);
}

fn sort_ranked(ranked: &mut [RankedHit], sort: SortField, dir: SortDir) {
    ranked.sort_by(|a, b| {
        let ord = match sort {
            SortField::Relevance => a
                .score
                .partial_cmp(&b.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.seeders.cmp(&b.seeders))
                .then_with(|| a.published_at.cmp(&b.published_at))
                .then_with(|| b.id.cmp(&a.id)),
            SortField::Seeders => a
                .seeders
                .cmp(&b.seeders)
                .then_with(|| a.published_at.cmp(&b.published_at))
                .then_with(|| b.id.cmp(&a.id)),
            SortField::Size => a
                .size_in_bytes
                .cmp(&b.size_in_bytes)
                .then_with(|| a.published_at.cmp(&b.published_at))
                .then_with(|| b.id.cmp(&a.id)),
            SortField::PublishedAt => a
                .published_at
                .cmp(&b.published_at)
                .then_with(|| b.id.cmp(&a.id)),
        };
        match dir {
            SortDir::Asc => ord,
            SortDir::Desc => ord.reverse(),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::torrents::repo::{index_torrents, NewTorrent};

    fn hash(n: u8) -> String {
        format!("{n:02x}").repeat(20)
    }

    fn torrent(
        n: u8,
        name: &str,
        cat: u32,
        size: u64,
        seeders: u32,
        published_at: i64,
    ) -> NewTorrent {
        let h = hash(n);
        NewTorrent {
            magnet_url: format!("magnet:?xt=urn:btih:{h}"),
            magnet_hash: h,
            name: name.to_string(),
            description: None,
            canonical_url: None,
            published_at,
            size_in_bytes: size,
            seeders: Some(seeders),
            leechers: Some(1),
            category_id: cat,
            source_id: 2,
            is_dht: false,
            files: Vec::new(),
        }
    }

    #[test]
    fn search_handles_phrases_exclusions_or_wildcards_hyphen_numbers_and_cjk() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let now = Utc::now().timestamp();
        index_torrents(
            &store,
            vec![
                torrent(1, "Dune Part Two 2160p REMUX", 2045, 50_000, 100, now - 100),
                torrent(2, "Dune.Part.Two.1080p", 2040, 10_000, 50, now - 200),
                torrent(3, "Dune 4K REMUX HDCAM", 2045, 45_000, 10, now - 300),
                torrent(4, "Spider.Man.2002.1080p", 2040, 8_000, 80, now - 400),
                torrent(5, "Toy.Story.4.2019.1080p", 2040, 6_000, 60, now - 500),
                torrent(6, "Show.S05E14.1080p", 5040, 2_000, 40, now - 600),
                torrent(7, "進撃の巨人 第01話", 5070, 1_500, 30, now - 700),
                torrent(8, "El Camino 1080p", 2040, 5_000, 20, now - 800),
            ],
        )
        .expect("seed torrents");

        let filters = SearchFilters::default();

        let exact = search_torrents(&store, &ParsedQuery::parse("\"part two\""), &filters)
            .expect("exact phrase");
        assert_eq!(exact.total, 1);
        assert_eq!(exact.items[0].name, "Dune Part Two 2160p REMUX");

        let or_excl = search_torrents(&store, &ParsedQuery::parse("dune 2160p|4k -*cam"), &filters)
            .expect("or + excl");
        assert_eq!(or_excl.total, 1);
        assert_eq!(or_excl.items[0].name, "Dune Part Two 2160p REMUX");

        let cam_word = search_torrents(&store, &ParsedQuery::parse("el -cam"), &filters)
            .expect("whole word exclusion");
        assert_eq!(cam_word.total, 1);
        assert_eq!(cam_word.items[0].name, "El Camino 1080p");

        let spider = search_torrents(&store, &ParsedQuery::parse("spider-man"), &filters)
            .expect("hyphen query");
        assert_eq!(spider.total, 1);
        assert_eq!(spider.items[0].name, "Spider.Man.2002.1080p");

        let toy = search_torrents(&store, &ParsedQuery::parse("toy story 4"), &filters)
            .expect("short number");
        assert_eq!(toy.total, 1);
        assert_eq!(toy.items[0].name, "Toy.Story.4.2019.1080p");

        let prefix = search_torrents(&store, &ParsedQuery::parse("s05e1*"), &filters)
            .expect("prefix wildcard");
        assert_eq!(prefix.total, 1);
        assert_eq!(prefix.items[0].name, "Show.S05E14.1080p");

        let infix = search_torrents(&store, &ParsedQuery::parse("s0*e14"), &filters)
            .expect("infix wildcard");
        assert_eq!(infix.total, 1);
        assert_eq!(infix.items[0].name, "Show.S05E14.1080p");

        let cjk_short = search_torrents(&store, &ParsedQuery::parse("巨人"), &filters)
            .expect("short cjk substring");
        assert_eq!(cjk_short.total, 1);
        assert_eq!(cjk_short.items[0].name, "進撃の巨人 第01話");

        let cjk_trigram = search_torrents(&store, &ParsedQuery::parse("の巨人"), &filters)
            .expect("trigram cjk substring");
        assert_eq!(cjk_trigram.total, 1);
        assert_eq!(cjk_trigram.items[0].name, "進撃の巨人 第01話");
    }

    #[test]
    fn search_applies_facet_filters_and_seeder_boost() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let now = Utc::now().timestamp();
        index_torrents(
            &store,
            vec![
                torrent(1, "Ubuntu Linux ISO", 4020, 4_000, 5, now - 86_400),
                torrent(2, "Ubuntu Linux ISO", 4020, 4_000, 500, now - 86_400 * 10),
                torrent(3, "Ubuntu Movie", 2040, 20_000, 100, now - 3_600),
            ],
        )
        .expect("seed");

        // Seeder boost puts 500-seeder match ahead of 5-seeder match with identical text.
        let pc_filter = SearchFilters {
            category_ids: vec![4000],
            ..SearchFilters::default()
        };
        let res =
            search_torrents(&store, &ParsedQuery::parse("ubuntu"), &pc_filter).expect("pc search");
        assert_eq!(res.total, 2);
        assert_eq!(res.items[0].seeders, Some(500));

        // Age filter restricts to items published within 3 days.
        let recent_filter = SearchFilters {
            category_ids: vec![4000],
            max_age_secs: Some(3 * 86_400),
            ..SearchFilters::default()
        };
        let recent = search_torrents(&store, &ParsedQuery::parse("ubuntu"), &recent_filter)
            .expect("recent search");
        assert_eq!(recent.total, 1);
        assert_eq!(recent.items[0].seeders, Some(5));
    }

    #[test]
    fn compute_facet_counts_handles_sources_dht_and_deleted_docs() {
        use crate::torrents::repo::{admin_update_torrent, TorrentPatch};

        let (store, _dir) = Store::open_temp().expect("open temp store");
        let empty = compute_facet_counts(&store).expect("empty facets");
        assert!(empty.by_source.is_empty());
        assert!(empty.by_category_non_dht.is_empty());
        assert!(empty.by_category_all.is_empty());

        let now = Utc::now().timestamp();
        let mut t_a = torrent(1, "Alpha Movie", 2040, 1_000, 10, now - 10);
        t_a.source_id = 2;
        let mut t_b = torrent(2, "Beta UHD", 2045, 2_000, 20, now - 20);
        t_b.source_id = 2;
        let mut t_c = torrent(3, "Gamma Show", 5040, 3_000, 30, now - 30);
        t_c.source_id = 3;
        let mut t_dht = torrent(4, "Delta DHT", 2040, 4_000, 5, now - 40);
        t_dht.source_id = 1;
        t_dht.is_dht = true;

        let inserted = index_torrents(&store, vec![t_a, t_b, t_c, t_dht]).expect("seed facets");
        let t_a_id = inserted[0].id;

        // Replace t_a in Tantivy so segment 0 retains a deleted doc in alive_bitset().
        admin_update_torrent(
            &store,
            t_a_id,
            TorrentPatch {
                category_id: Some(4020),
                ..TorrentPatch::default()
            },
            "admin",
        )
        .expect("update t_a");

        let facets = compute_facet_counts(&store).expect("compute facets");
        assert_eq!(facets.by_source.get(&1).copied(), Some(1));
        assert_eq!(facets.by_source.get(&2).copied(), Some(2));
        assert_eq!(facets.by_source.get(&3).copied(), Some(1));
        assert_eq!(facets.by_source.len(), 3);

        // Non-DHT category counts exclude DHT (2040) and old deleted doc (2040).
        assert_eq!(facets.by_category_non_dht.get(&2040), None);
        assert_eq!(facets.by_category_non_dht.get(&4020).copied(), Some(1));
        assert_eq!(facets.by_category_non_dht.get(&2045).copied(), Some(1));
        assert_eq!(facets.by_category_non_dht.get(&5040).copied(), Some(1));
        assert_eq!(facets.by_category_non_dht.len(), 3);

        // Inclusive counts add the DHT record but not the deleted document.
        let mut expected_all = facets.by_category_non_dht.clone();
        expected_all.insert(2040, 1);
        assert_eq!(facets.by_category_all, expected_all);
    }

    #[test]
    fn operator_and_exclusion_only_queries_respect_include_dht() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let now = Utc::now().timestamp();
        let non_dht = torrent(1, "Clean Movie 1080p", 2040, 4_000, 50, now - 10);
        let non_dht_cam = torrent(2, "Movie CAM 1080p", 2040, 2_000, 5, now - 20);
        let mut dht_clean = torrent(3, "DHT Clean Release", 2040, 3_000, 10, now - 30);
        dht_clean.source_id = 1;
        dht_clean.is_dht = true;
        let mut dht_cam = torrent(4, "DHT CAM Release", 2040, 1_500, 2, now - 40);
        dht_cam.source_id = 1;
        dht_cam.is_dht = true;

        index_torrents(&store, vec![non_dht, non_dht_cam, dht_clean, dht_cam]).expect("seed");

        let exclude_dht = SearchFilters {
            include_dht: false,
            ..SearchFilters::default()
        };

        for raw in ["*", "---"] {
            let res = search_torrents(&store, &ParsedQuery::parse(raw), &exclude_dht)
                .expect("operator-only search");
            assert_eq!(res.total, 2, "query {raw:?} leaked DHT records");
            assert!(res.items.iter().all(|r| !r.is_dht));
        }

        let excl = search_torrents(&store, &ParsedQuery::parse("-cam"), &exclude_dht)
            .expect("exclusion-only search");
        assert_eq!(excl.total, 1);
        assert_eq!(excl.items[0].name, "Clean Movie 1080p");
        assert!(!excl.items[0].is_dht);

        let include_dht = SearchFilters {
            include_dht: true,
            ..SearchFilters::default()
        };
        let excl_all = search_torrents(&store, &ParsedQuery::parse("-cam"), &include_dht)
            .expect("exclusion-only search with dht");
        assert_eq!(excl_all.total, 2);

        // Verify DHT exclusion is pushed into Tantivy before TopDocs truncation.
        let fields = store.search_fields();
        let searcher = store.tantivy_reader().searcher();
        let mut clauses_excl: Vec<(Occur, Box<dyn Query>)> =
            vec![(Occur::Must, Box::new(AllQuery))];
        append_filter_clauses(&mut clauses_excl, fields, &exclude_dht, now, true);
        let hits_excl = searcher
            .search(&BooleanQuery::new(clauses_excl), &TopDocs::with_limit(100))
            .expect("tantivy exclude_dht search");
        assert_eq!(hits_excl.len(), 2);

        let mut clauses_incl: Vec<(Occur, Box<dyn Query>)> =
            vec![(Occur::Must, Box::new(AllQuery))];
        append_filter_clauses(&mut clauses_incl, fields, &include_dht, now, false);
        let hits_incl = searcher
            .search(&BooleanQuery::new(clauses_incl), &TopDocs::with_limit(100))
            .expect("tantivy include_dht search");
        assert_eq!(hits_incl.len(), 4);
    }
}
