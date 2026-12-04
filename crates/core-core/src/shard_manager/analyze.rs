//! `analyze`: how a document would be indexed, field by field.

use core_index::analyzer::text_analyzer::AnalyzerSet;
use core_index::document::IndexPolicy;
use core_index::document::policy::{ExactMode, FieldKind, FieldPolicy};
use core_index::types::exact_len_marker;
use core_protocol::errors::CorelamoError;
use core_query::resolver::field_analyzer;
use core_storage::json_parse::{leaf_text, validate_leaf};
use simd_json::{OwnedValue, StaticNode};

use super::ShardManager;

impl ShardManager {
    //just analyzez a document and returns results
    pub fn analyze_document(
        &self,
        doc: &OwnedValue,
        full: bool,
    ) -> Result<serde_json::Value, CorelamoError> {
        let policy = self.policy.read().clone();
        let analyzers = self.analyzer_set.read().clone();
        analyze_json(doc, None, &policy, &analyzers, full)
    }
}

fn analyze_json(
    value: &OwnedValue,
    field: Option<&FieldPolicy>,
    policy: &IndexPolicy,
    analyzers: &AnalyzerSet,
    full: bool,
) -> Result<serde_json::Value, CorelamoError> {
    match value {
        OwnedValue::Object(obj) => {
            let mut out = serde_json::Map::new();
            for (name, v) in obj.iter() {
                let sub = child_field(field, name, policy);
                out.insert(name.clone(), analyze_json(v, sub, policy, analyzers, full)?);
                if let Some(sub) = sub
                    && sub.exact_xpath(policy).is_some()
                {
                    out.insert(format!("{name}$exact"), analyze_exact_json(v, sub, full));
                }
            }
            Ok(serde_json::Value::Object(out))
        }
        OwnedValue::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items.iter() {
                out.push(analyze_json(item, field, policy, analyzers, full)?);
            }
            Ok(serde_json::Value::Array(out))
        }
        leaf => {
            let raw = leaf_text(leaf).unwrap_or_default();
            match field {
                Some(f) if f.kind == FieldKind::Text => {
                    let analyzer = field_analyzer(f, analyzers);
                    let (filtered, tokens) = analyzer.analyze_text(&raw);
                    if full {
                        let tokens_json: Vec<serde_json::Value> = tokens
                            .iter()
                            .map(|t| {
                                serde_json::json!({
                                    "text": t.text,
                                    "position": t.position,
                                    "position_length": t.position_length,
                                    "start": t.start_byte,
                                    "end": t.end_byte,
                                })
                            })
                            .collect();
                        Ok(serde_json::json!({
                            "value": raw,
                            "filtered": filtered,
                            "tokens": tokens_json,
                        }))
                    } else {
                        Ok(serde_json::Value::String(
                            tokens
                                .iter()
                                .map(|t| t.text.as_str())
                                .collect::<Vec<_>>()
                                .join(" "),
                        ))
                    }
                }
                Some(f) => {
                    // same rule insert uses ("year": "eight" -> invalid_field)
                    validate_leaf(f, leaf)
                        .map_err(|e| CorelamoError::InvalidData(e.to_string()))?;
                    Ok(owned_to_json(leaf))
                }
                None => Ok(owned_to_json(leaf)),
            }
        }
    }
}

//analyze helpers
fn child_field<'a>(
    parent: Option<&'a FieldPolicy>,
    name: &str,
    policy: &'a IndexPolicy,
) -> Option<&'a FieldPolicy> {
    match parent {
        Some(p) => p.subfields.iter().find(|s| s.name == name),
        None => policy.field_by_path(name),
    }
}

fn analyze_exact_json(value: &OwnedValue, field: &FieldPolicy, full: bool) -> serde_json::Value {
    match value {
        OwnedValue::Array(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|item| analyze_exact_json(item, field, full))
                .collect(),
        ),
        // exact indexes only exist on leaves
        OwnedValue::Object(_) => serde_json::Value::Null,
        leaf => {
            let raw = leaf_text(leaf).unwrap_or_default();
            let mode = field.exact.unwrap_or(ExactMode::CaseInsensitive);
            let tokens: Vec<String> = raw
                .split_whitespace()
                .map(|token| {
                    if mode.lowercases() {
                        token.to_lowercase()
                    } else {
                        token.to_owned()
                    }
                })
                .collect();

            if tokens.is_empty() {
                return if full {
                    serde_json::json!({ "value": raw, "tokens": [] })
                } else {
                    serde_json::Value::String(String::new())
                };
            }

            let marker = exact_len_marker(tokens.len());
            if full {
                serde_json::json!({
                    "value": raw,
                    "marker": marker,
                    "tokens": tokens,
                })
            } else {
                serde_json::Value::String(format!("{marker} {}", tokens.join(" ")))
            }
        }
    }
}

fn owned_to_json(value: &OwnedValue) -> serde_json::Value {
    match value {
        OwnedValue::String(s) => serde_json::Value::String(s.clone()),
        OwnedValue::Static(StaticNode::Bool(b)) => serde_json::Value::Bool(*b),
        OwnedValue::Static(StaticNode::I64(i)) => serde_json::Value::from(*i),
        OwnedValue::Static(StaticNode::U64(u)) => serde_json::Value::from(*u),
        OwnedValue::Static(StaticNode::F64(f)) => serde_json::Value::from(*f),
        _ => serde_json::Value::Null,
    }
}
