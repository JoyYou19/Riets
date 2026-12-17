//! A word the index does not hold must not change which documents match.

use core_index::{
    analyzer::AnalyzerSet, array_rows::ArrayRowAllocator, document::IndexPolicy, mem::MemIndex,
};
use core_protocol::command_response_definitions::MatchMode;
use core_query::{Query, QueryExecutor, resolver::compile_query};
use core_storage::{json_indexing_helper::index_document, json_parse::parse_into_node};

const POLICY: &str = r#"{
  "analyzers": {
    "$default": { "tokenizer": "word_delimiter", "stemming": null, "ascii_folding": true }
  },
  "document": {
    "title": { "$type": "text" },
    "body":  { "$type": "text" }
  }
}"#;

fn owned(json: &str) -> simd_json::OwnedValue {
    let mut bytes = json.as_bytes().to_vec();
    simd_json::to_owned_value(&mut bytes).unwrap()
}

fn term(word: &str) -> Query {
    Query::Term(word.to_owned())
}

/// Ids of the matching documents, sorted.
fn matching(query: &Query) -> Vec<u64> {
    let root = tempfile_directory();
    let mut policy = IndexPolicy::from_json(POLICY).unwrap();
    policy.resolve(&root).unwrap();
    let analyzers = AnalyzerSet::from_policy(&policy.analyzers);

    let mut index = MemIndex::new();
    let mut allocator = ArrayRowAllocator::new();
    let documents = [
        (1, r#"{"title":"red fox","body":"quick jumps"}"#),
        (2, r#"{"title":"blue whale","body":"swims far"}"#),
        (3, r#"{"title":"red whale","body":"near the fox"}"#),
    ];
    for (doc_id, json) in documents {
        let parsed = parse_into_node(&owned(json), &policy).unwrap();
        let document = index_document(doc_id, &parsed, &policy, &mut allocator);
        index.add_indexed_document(&analyzers, &document);
    }

    // compiled only for the searched fields
    let groups = compile_query(&owned(r#""fox""#), None, &analyzers, &policy, None, true).unwrap();
    let group = &groups[0];
    let mut ids: Vec<u64> = QueryExecutor::new(&index, &group.analyzer)
        .rank_retrieve(Some(query), &group.ctxs, 10, None, MatchMode::CrossFields)
        .into_iter()
        .map(|hit| hit.doc_id)
        .collect();
    ids.sort_unstable();
    ids
}

fn tempfile_directory() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let directory =
        std::env::temp_dir().join(format!("riets-missing-{}-{number}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

#[test]
fn or_skips_the_missing_word() {
    let query = Query::And(vec![
        Query::Or(vec![term("whale"), term("missing")]),
        term("red"),
    ]);
    assert_eq!(matching(&query), vec![3]);
}

#[test]
fn and_with_a_missing_word_matches_nothing() {
    let query = Query::And(vec![
        Query::Or(vec![term("whale"), term("fox")]),
        term("missing"),
    ]);
    assert_eq!(matching(&query), Vec::<u64>::new());
}

/// Also checks that words after the missing one still get their own posting lists.
#[test]
fn an_impossible_branch_does_not_hide_the_others() {
    let query = Query::Or(vec![
        Query::And(vec![term("missing"), term("red")]),
        term("whale"),
    ]);
    assert_eq!(matching(&query), vec![2, 3]);
}
