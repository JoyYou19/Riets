use crate::command_response_definitions::{Command, ResponseData};
use core_index::fuzzy::default_max_edits;
use simd_json::base::ValueAsScalar;
use simd_json::{OwnedValue, json};
//from abstract http text to our commands, useful for complex commands like search, retrieve....
use super::graph_command_def::{
    BoostSpec, SearchGraph, TraversedNode, documents_json, traversed_nodes_json,
};
use crate::command_response_helpers::escape_json_text;
use crate::document_out::DocumentOut;
use crate::errors::CorelamoError;
use indexmap::IndexMap;
use serde::Deserialize;
const fn wildcard_default() -> bool {
    true
}

const fn blank_query() -> OwnedValue {
    OwnedValue::String(String::new())
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct SearchCommand {
    #[serde(default = "blank_query")]
    pub query: OwnedValue,
    pub filters: Option<IndexMap<String, OwnedValue>>,
    pub search_fields: Option<Vec<String>>,
    pub docs: Option<usize>,
    pub offset: Option<usize>,
    pub return_fields: Option<IndexMap<String, bool>>,
    pub sort: Option<SortCommand>,
    pub highlight: Option<HighlightCommand>,
    #[serde(default = "wildcard_default")]
    pub wildcard_enabled: bool,
    #[serde(default)]
    pub match_mode: MatchMode,
    #[serde(default)]
    pub semantic: Option<bool>,
    /// Use the relationships graph: restrict what is searched, or expand the hits.
    pub graph: Option<SearchGraph>,
    /// Rank documents matching these higher: filters or graph walks, each with a weight.
    pub boost: Option<Vec<BoostSpec>>,
}
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchMode {
    #[default]
    CrossFields, // term A anywhere AND term B anywhere
    BestFields, // term A AND term B in the SAME field
}
#[derive(Debug, Clone, Deserialize)]
pub struct HighlightCommand {
    pub fields: IndexMap<String, HighlightFieldOptions>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HighlightFieldOptions {
    #[serde(default = "default_fragment_size")]
    pub fragment_size: usize,
    #[serde(default = "default_number_of_fragments")]
    pub number_of_fragments: usize,
    #[serde(default = "default_pre_tags")]
    pub pre_tags: Vec<String>,
    #[serde(default = "default_post_tags")]
    pub post_tags: Vec<String>,
    #[serde(default)]
    pub sentence: bool,
}

const fn default_fragment_size() -> usize {
    150
}
const fn default_number_of_fragments() -> usize {
    3
}

fn default_pre_tags() -> Vec<String> {
    vec!["<em>".to_owned()]
}
fn default_post_tags() -> Vec<String> {
    vec!["</em>".to_owned()]
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortMode {
    #[default]
    //the one with the ratios
    Blend,

    //strict first then second then third real primitive shit
    Strict,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SortCommand {
    #[serde(default)]
    pub mode: SortMode,
    //bisk serde porno jo gribaas defaul mode = blend bet ja mode=strict tad vajag
    //fields:{year/pagerank...}
    #[serde(default)]
    pub fields: Option<IndexMap<String, SortSpec>>,
    #[serde(default, flatten)]
    pub flat: IndexMap<String, SortSpec>,
}

impl SortCommand {
    #[must_use]
    pub fn sort_fields(&self) -> &IndexMap<String, SortSpec> {
        self.fields.as_ref().unwrap_or(&self.flat)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fuzziness {
    Zero,
    One,
    Two,
    Auto,
}

impl Fuzziness {
    #[must_use]
    pub fn resolve(self, term: &str) -> u8 {
        match self {
            Self::Zero => 0,
            Self::One => 1,
            Self::Two => 2,
            Self::Auto => default_max_edits(term),
        }
    }

    pub fn from_owned(v: &OwnedValue) -> Result<Self, String> {
        if let Some(n) = v.as_u64() {
            return match n {
                0 => Ok(Self::Zero),
                1 => Ok(Self::One),
                2 => Ok(Self::Two),
                other => Err(format!(
                    "fuzziness must be 0, 1, 2 or \"auto\" (got {other})"
                )),
            };
        }
        if let Some(s) = v.as_str() {
            if s.eq_ignore_ascii_case("auto") {
                return Ok(Self::Auto);
            }
            return Err(format!("fuzziness must be 0, 1, 2 or \"auto\" (got '{s}')"));
        }
        Err("fuzziness must be 0, 1, 2 or \"auto\"".to_owned())
    }
}

impl<'de> Deserialize<'de> for Fuzziness {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let v = OwnedValue::deserialize(deserializer)?;
        Self::from_owned(&v).map_err(serde::de::Error::custom)
    }
}

impl Command for SearchCommand {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
#[serde(deny_unknown_fields)]
pub enum SortOrderRequest {
    Asc,
    #[default]
    Desc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortModifier {
    #[default]
    None, //linear — year, price
    Log1p, //ln(1 + v) — power-law fields (pagerank, views)
    Sqrt,  //sqrt(v) — milder compression
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SortSpec {
    #[serde(default)]
    pub order: SortOrderRequest,
    pub ratio: Option<u8>,
    #[serde(default)]
    pub modifier: SortModifier,
}

#[derive(Default)]
pub struct TotalHits {
    pub value: usize,
    pub more: bool,
}

type Docs = Vec<(String, f32, DocumentOut, IndexMap<String, Vec<String>>)>;
pub struct SearchResponse {
    docs: Docs,
    strip_id: Option<String>,
    total_hits: TotalHits,
    //graph expantion per hit in hit order
    expanded: Option<Vec<Vec<TraversedNode>>>,
    //graph with connected documents
    graph_nodes: Option<Vec<(String, DocumentOut)>>,
}

impl SearchResponse {
    #[must_use]
    pub const fn new(docs: Docs, strip_id: Option<String>, total_hits: TotalHits) -> Self {
        Self {
            docs,
            strip_id,
            total_hits,
            expanded: None,
            graph_nodes: None,
        }
    }

    #[must_use]
    pub fn with_expanded(
        mut self,
        expanded: Vec<Vec<TraversedNode>>,
        graph_nodes: Option<Vec<(String, DocumentOut)>>,
    ) -> Self {
        self.expanded = Some(expanded);
        self.graph_nodes = graph_nodes;
        self
    }
}

impl ResponseData for SearchResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        let items: Vec<OwnedValue> = self
            .docs
            .iter()
            .enumerate()
            .map(|(position, (id, score, doc, highlights))| {
                let data = doc.value()?;
                let expanded = self.expanded.as_ref().map(|all_expanded| {
                    traversed_nodes_json(all_expanded.get(position).map_or(&[][..], Vec::as_slice))
                });
                Ok(match expanded {
                    Some(expanded) => json!({ "id": id, "score": score, "data": data, "highlights": highlights, "expanded": expanded }),
                    None => json!({ "id": id, "score": score, "data": data, "highlights": highlights }),
                })
            })
            .collect::<Result<_, CorelamoError>>()?;
        Ok(OwnedValue::Array(Box::new(items)))
    }

    fn to_raw_json(&self) -> Option<Vec<u8>> {
        if self.strip_id.is_some() {
            return None;
        }
        if self.expanded.is_some() {
            return None; // the raw fast path has no place for "expanded"
        }
        let mut out = Vec::with_capacity(self.docs.len().saturating_mul(64) + 32);
        out.push(b'[');
        for (i, (id, score, doc, highlights)) in self.docs.iter().enumerate() {
            let bytes = doc.raw_bytes()?;
            if i > 0 {
                out.push(b',');
            }
            out.extend_from_slice(b"{\"id\":\"");
            out.extend_from_slice(escape_json_text(id).as_bytes());
            out.extend_from_slice(b"\",\"score\":");
            out.extend_from_slice(score.to_string().as_bytes());
            out.extend_from_slice(b",\"data\":");
            out.extend_from_slice(bytes);
            out.extend_from_slice(b",\"highlights\":{");
            for (j, (field, frags)) in highlights.iter().enumerate() {
                if j > 0 {
                    out.push(b',');
                }
                out.push(b'"');
                out.extend_from_slice(escape_json_text(field).as_bytes());
                out.extend_from_slice(b"\":[");
                for (k, h) in frags.iter().enumerate() {
                    if k > 0 {
                        out.push(b',');
                    }
                    out.push(b'"');
                    out.extend_from_slice(escape_json_text(h).as_bytes());
                    out.push(b'"');
                }
                out.push(b']');
            }
            out.extend_from_slice(b"}}");
        }
        out.push(b']');
        Some(out)
    }

    fn extra_fields(&self) -> Vec<(String, OwnedValue)> {
        let mut fields = vec![(
            "total_hits".to_owned(),
            json!({ "value": self.total_hits.value, "more": self.total_hits.more }),
        )];
        if let Some(graph_nodes) = &self.graph_nodes
            && let Ok(nodes) = documents_json(graph_nodes)
        {
            fields.push(("graph_nodes".to_owned(), nodes));
        }
        fields
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InfoWordsRequest {
    pub words: Vec<String>,
}

impl Command for InfoWordsRequest {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DidYouMeanRequest {
    pub value: String,
    pub search_fields: Option<Vec<String>>,

    //corrections per word ,defaults to 3.
    pub did_you_mean_count: Option<usize>,
    //0/1/2/auto
    pub fuzziness: Option<String>,
}

impl Command for DidYouMeanRequest {}
