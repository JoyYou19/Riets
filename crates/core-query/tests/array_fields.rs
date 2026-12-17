//! Array fields ranked by the scorer tree must match `evaluate`, which scores every match.

use std::collections::BTreeMap;

use core_index::{
    analyzer::AnalyzerSet, array_rows::ArrayRowAllocator, document::IndexPolicy, mem::MemIndex,
};
use core_protocol::command_response_definitions::MatchMode;
use core_query::{
    PhraseTerm, Query, QueryExecutor,
    executor::{EvalMode, EvalOutcome},
    resolver::compile_query,
};
use core_storage::{json_indexing_helper::index_document, json_parse::parse_into_node};

const POLICY: &str = r#"{
  "analyzers": {
    "$default": { "tokenizer": "word_delimiter", "stemming": null, "ascii_folding": true }
  },
  "document": {
    "title": { "$type": "text" },
    "cast": [ { "name": { "$type": "text" }, "role": { "$type": "text" } } ]
  }
}"#;

fn owned(json: &str) -> simd_json::OwnedValue {
    let mut bytes = json.as_bytes().to_vec();
    simd_json::to_owned_value(&mut bytes).unwrap()
}

fn term(word: &str) -> Query {
    Query::Term(word.to_owned())
}

fn phrase(words: &[&str]) -> Query {
    Query::Phrase(
        (0u32..)
            .zip(words)
            .map(|(offset, word)| PhraseTerm {
                text: (*word).to_owned(),
                offset,
            })
            .collect(),
    )
}

/// Checks that both paths agree on documents and scores, and returns the document ids.
fn same_as_evaluate(query: &Query) -> Vec<u64> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("riets-arrays-{}-{number}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();

    let mut policy = IndexPolicy::from_json(POLICY).unwrap();
    policy.resolve(&root).unwrap();
    let analyzers = AnalyzerSet::from_policy(&policy.analyzers);
    let mut index = MemIndex::new();
    let mut allocator = ArrayRowAllocator::new();
    let documents = [
        (
            1,
            r#"{"title":"space race","cast":[{"name":"tom hanks","role":"pilot"},{"name":"tom hardy","role":"doctor"},{"name":"anna smith","role":"tom"}]}"#,
        ),
        (2, r#"{"title":"tom and the sea","cast":[]}"#),
        (
            3,
            r#"{"title":"quiet town","cast":[{"name":"anna hanks","role":"pilot"}]}"#,
        ),
        (
            4,
            r#"{"title":"pilot","cast":[{"name":"hanks tom","role":"driver"},{"name":"john ray","role":"pilot"}]}"#,
        ),
    ];
    for (doc_id, json) in documents {
        let parsed = parse_into_node(&owned(json), &policy).unwrap();
        let document = index_document(doc_id, &parsed, &policy, &mut allocator);
        index.add_indexed_document(&analyzers, &document);
    }

    let groups = compile_query(&owned(r#""tom""#), None, &analyzers, &policy, None, true).unwrap();
    let group = &groups[0];
    assert!(
        group.ctxs.iter().any(|ctx| ctx.row_keyed),
        "cast must be an array field"
    );
    let executor = QueryExecutor::new(&index, &group.analyzer);

    let found: BTreeMap<u64, f32> = executor
        .rank_retrieve(Some(query), &group.ctxs, 100, None, MatchMode::CrossFields)
        .into_iter()
        .map(|hit| (hit.doc_id, hit.score))
        .collect();
    let EvalOutcome::Scored(scored) = executor.evaluate(query, &group.ctxs, EvalMode::Rank) else {
        panic!("query must be scored");
    };
    let expected: BTreeMap<u64, f32> = scored
        .into_iter()
        .map(|hit| (hit.doc_id, hit.score as f32 / 1000.0))
        .collect();

    assert_eq!(
        found.keys().collect::<Vec<_>>(),
        expected.keys().collect::<Vec<_>>()
    );
    for (doc_id, score) in &found {
        let wanted = expected[doc_id];
        assert!(
            (score - wanted).abs() <= wanted.abs() * 0.01,
            "document {doc_id}: {score} instead of {wanted}"
        );
    }
    found.into_keys().collect()
}

#[test]
fn one_word_adds_up_its_rows() {
    assert_eq!(same_as_evaluate(&term("tom")), vec![1, 2, 4]);
}

#[test]
fn words_may_be_in_different_rows() {
    let query = Query::And(vec![term("tom"), term("pilot")]);
    assert_eq!(same_as_evaluate(&query), vec![1, 4]);
}

#[test]
fn nested_query_over_array_fields() {
    let query = Query::And(vec![
        Query::Or(vec![term("anna"), term("missing"), term("driver")]),
        term("hanks"),
    ]);
    assert_eq!(same_as_evaluate(&query), vec![1, 3, 4]);
}

#[test]
fn phrase_stays_inside_one_row() {
    assert_eq!(same_as_evaluate(&phrase(&["tom", "hanks"])), vec![1]);
}
