use core_index::fuzzy::default_max_edits;
//from abstract http text to our commands, useful for complex commands like search, retrieve....
use crate::command_response_helpers::escape_json_text;
use crate::document_out::DocumentOut;
use crate::{errors::CorelamoError, format::Format};
use core_index::fuzzy::levenshtein;
use core_timing::timed;
use indexmap::IndexMap;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use simd_json::prelude::*;
use simd_json::{OwnedValue, json};
use simd_json::owned::Object;


//helper
pub fn parse_json_command<T: DeserializeOwned>(body: &str) -> Result<T, CorelamoError> {
    let mut bytes = body.as_bytes().to_vec();
    simd_json::from_slice(&mut bytes)
        .map_err(|e| CorelamoError::InvalidData(describe_parse_error(&e)))
}

//INFO: fancy hujna lai dabutu smuku error message aaraa
fn describe_parse_error(e: &simd_json::Error) -> String {
    if e.is_syntax() {
        // The document itself isn't valid JSON (bad comma/colon/brace/quote/etc.) -
        return match e.character() {
            Some(c) => format!(
                "Malformed JSON syntax at character {} (near '{c}'). Check for missing commas, colons, qubotes, or braces.",
                e.index()
            ),
            None => format!(
                "Malformed JSON syntax at character {}. Check for missing commas, colons, quotes, or braces.",
                e.index()
            ),
        };
    }

    let msg = match e.error() {
        simd_json::ErrorType::Serde(msg) => msg.clone(),
        _ => e.to_string(),
    };

    format_unknown_field(&msg).unwrap_or(msg)
}

fn format_unknown_field(err_str: &str) -> Option<String> {
    if !err_str.contains("unknown field") {
        return None;
    }

    let field_start = err_str.find('`')?;
    let rest = &err_str[field_start + 1..];
    let field_end = rest.find('`')?;
    let bad_field = &rest[..field_end];

    if let Some(expected_idx) = err_str.find("expected one of ") {
        let expected_str = &err_str[expected_idx + 16..];
        let expected_fields: Vec<&str> = expected_str
            .split(',')
            .map(|s| s.trim().trim_matches('`'))
            .collect();

        if let Some(best_match) = expected_fields
            .iter()
            .min_by_key(|field| levenshtein(bad_field, field))
            && levenshtein(bad_field, best_match) <= 3
        {
            return Some(format!(
                "Unknown field '{bad_field}'. Did you mean '{best_match}'?"
            ));
        }
    }

    Some(format!("Unknown field '{bad_field}'."))
}

//trait Command -> all XXXCommand should have these properties
//functions with #derive Deserialize already have this unless you want to customize like in
//PartialReplace
pub trait Command: Sized + DeserializeOwned {
    fn from_json(body: &str) -> Result<Self, CorelamoError> {
        parse_json_command(body)
    }
    //fn from_xml(body: &str) -> Result<Self, CorelamoError>;

    #[timed(command_parsing)]
    fn parse(body: &str, format: Format) -> Result<Self, CorelamoError> {
        match format {
            Format::JSON => Self::from_json(body),
            //Format::XML => todo!(), //Self::from_xml(body),
        }
    }
}

pub trait ResponseData {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError>;
    fn to_raw_json(&self) -> Option<Vec<u8>> {
        None
    }
    fn extra_fields(&self) -> Vec<(String, OwnedValue)> {
        Vec::new()
    }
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

    /// Semantic (vector) search fused with word search. None: automatic (plain text of 3+
    /// words, the database has vector fields and they are fully embedded). true: always.
    /// false: never.
    #[serde(default)]
    pub semantic: Option<bool>,
}

const fn wildcard_default() -> bool {
    true
}

const fn blank_query() -> OwnedValue {
    OwnedValue::String(String::new())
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

// fn default_pre_tags() -> Vec<String> {
//     vec!["======".to_string()]
// }
// fn default_post_tags() -> Vec<String> {
//     vec!["======".to_string()]
// }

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

/// How a search used a spelling correction of its query.
#[derive(Debug, Clone)]
pub enum QueryCorrection {
    /// The query was replaced: the results are for this text.
    Applied(String),
    /// The results are for the query as typed; this spelling is offered instead.
    Suggested(String),
}
type Docs = Vec<(String, f32, DocumentOut, IndexMap<String, Vec<String>>)>;
pub struct SearchResponse {
    docs: Docs,
    strip_id: Option<String>,
    total_hits: TotalHits,
    
}

impl SearchResponse {
    #[must_use]
    pub const fn new(
        docs: Docs,
        strip_id: Option<String>,
        total_hits: TotalHits,
      
    ) -> Self {
        Self {
            docs,
            strip_id,
            total_hits,
           
        }
    }
}

impl ResponseData for SearchResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        let items: Vec<OwnedValue> = self
            .docs
            .iter()
            .map(|(id, score, doc, highlights)| {
                let data = doc.value()?;
                Ok(json!({ "id": id, "score": score, "data": data, "highlights": highlights }))
            })
            .collect::<Result<_, CorelamoError>>()?;
        Ok(OwnedValue::Array(Box::new(items)))
    }

    fn to_raw_json(&self) -> Option<Vec<u8>> {
        if self.strip_id.is_some() {
            return None;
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
        let fields = vec![(
            "total_hits".to_owned(),
            json!({ "value": self.total_hits.value, "more": self.total_hits.more }),
        )];
      
        fields
    }
}

#[derive(Deserialize)]
pub struct AnalyzeRequest {
    #[serde(default)]
    pub options: AnalyzeOptions,
    pub docs: serde_json::Value,
}

#[derive(Deserialize, Default)]
pub struct AnalyzeOptions {
    #[serde(default = "default_true")]
    pub full: bool,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(transparent)]
pub struct RetrieveCommand {
    pub ids: Vec<String>,
}

impl Command for RetrieveCommand {}

pub struct RetrieveResponse {
    documents: Vec<(String, Vec<u8>)>,
    not_found: Vec<String>,
    skipped: Vec<String>,
}

impl RetrieveResponse {
    #[must_use]
    pub const fn new(
        documents: Vec<(String, Vec<u8>)>,
        not_found: Vec<String>,
        skipped: Vec<String>,
    ) -> Self {
        Self {
            documents,
            not_found,
            skipped,
        }
    }
}

impl ResponseData for RetrieveResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        let docs = self
            .documents
            .iter()
            .map(|(id, bytes)| {
                let mut buf = bytes.clone();
                let data: OwnedValue = simd_json::from_slice(&mut buf).map_err(|e| {
                    CorelamoError::Internal(format!(
                        "stored document '{id}' is not valid JSON (corruption): {e}"
                    ))
                })?;

                Ok(simd_json::json!({
                    "id": id,
                    "data": data
                }))
            })
            .collect::<Result<Vec<OwnedValue>, CorelamoError>>()?;

        Ok(simd_json::json!({
            "documents": docs,
            "not_found": self.not_found,
            "skipped_ids": self.skipped,
        }))
    }
}

#[derive(Debug, Deserialize)]
#[serde(transparent)]
pub struct DeleteCommand {
    pub ids: Vec<String>,
}

impl Command for DeleteCommand {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LookupCommand {
    pub ids: Vec<String>,
    pub return_fields: Option<IndexMap<String, bool>>,
}

impl Command for LookupCommand {}
pub struct LookupResponse {
    pub docs: Vec<(String, DocumentOut)>,
    pub not_found: Vec<String>,
    strip_id: Option<String>,
}

impl LookupResponse {
    #[must_use]
    pub const fn new(
        docs: Vec<(String, DocumentOut)>,
        not_found: Vec<String>,
        id_field: Option<String>,
    ) -> Self {
        Self {
            docs,
            not_found,
            strip_id: id_field,
        }
    }
}

impl ResponseData for LookupResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        let documents: Vec<OwnedValue> = self
            .docs
            .iter()
            .map(|(id, doc)| {
                let data = doc.value()?;
                Ok(json!({ "id": id, "data": data }))
            })
            .collect::<Result<_, CorelamoError>>()?;
        Ok(json!({ "documents": documents, "not_found": self.not_found }))
    }

    fn to_raw_json(&self) -> Option<Vec<u8>> {
        if self.strip_id.is_some() {
            return None;
        }
        let mut out = Vec::with_capacity(self.docs.len().saturating_mul(64) + 32);
        out.extend_from_slice(b"{\"documents\":[");
        for (i, (id, doc)) in self.docs.iter().enumerate() {
            let bytes = doc.raw_bytes()?;
            if i > 0 {
                out.push(b',');
            }
            out.extend_from_slice(b"{\"id\":\"");
            out.extend_from_slice(escape_json_text(id).as_bytes());
            out.extend_from_slice(b"\",\"data\":");
            out.extend_from_slice(bytes);
            out.push(b'}');
        }
        out.extend_from_slice(b"],\"not_found\":[");
        for (i, id) in self.not_found.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            out.push(b'"');
            out.extend_from_slice(escape_json_text(id).as_bytes());
            out.push(b'"');
        }
        out.extend_from_slice(b"]}");
        Some(out)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetLogsRequest {
    pub date: Option<String>,
    pub max_lines: Option<usize>,
}

impl Command for GetLogsRequest {}

pub struct LoginResponse {
    pub token: String,
}
impl ResponseData for LoginResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        Ok(json!({"token":self.token}))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartialReplaceItem {
    pub id: String,
    pub patch: OwnedValue,
}

#[derive(Debug, Deserialize)]
#[serde(transparent)]
pub struct PartialReplaceCommand {
    pub items: Vec<PartialReplaceItem>,
}

impl Command for PartialReplaceCommand {
    fn from_json(body: &str) -> Result<Self, CorelamoError> {
        // Go through the shared fancy-error path first...
        let cmd: Self = parse_json_command(body)?;

        // ...then layer this command's own semantic validation on top.
        if cmd.items.is_empty() {
            return Err(CorelamoError::InvalidData(
                "partial-replace requires at least one document".into(),
            ));
        }

        Ok(cmd)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenameDatabaseRequest {
    pub name: String,
}

impl Command for RenameDatabaseRequest {}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateDatabaseRequest {
    pub shard_count: Option<u16>,
}

impl Command for CreateDatabaseRequest {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimingsRequest {
    pub categories: Option<Vec<String>>,
    pub file: Option<String>,
}

impl Command for TimingsRequest {}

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

#[derive(Debug,Clone,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkEdge{
    pub from:String,
    pub to:String,
    #[serde(rename="type")]
    pub relation:String,
    //Tells apart several edges of the same type between
    pub key: Option<String>,
    pub props:Option<OwnedValue>
}
#[derive(Debug, Deserialize)]
#[serde(transparent)]
pub struct LinkCommand {
    pub edges: Vec<LinkEdge>,
}

impl Command for LinkCommand {
    fn from_json(body: &str) -> Result<Self, CorelamoError> {
        let command: Self = parse_json_command(body)?;
        if command.edges.is_empty() {
            return Err(CorelamoError::InvalidData("graph/link requires at least one edge".into()));
        }
        Ok(command)
    }
}

/// One explicit edge to remove. `key` must match the key it was linked with.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnlinkEdge {
    pub from: String,
    pub to: String,
    #[serde(rename = "type")]
    pub relation: String,
    pub key: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(transparent)]
pub struct UnlinkCommand {
    pub edges: Vec<UnlinkEdge>,
}

impl Command for UnlinkCommand {
    fn from_json(body: &str) -> Result<Self, CorelamoError> {
        let command: Self = parse_json_command(body)?;
        if command.edges.is_empty() {
            return Err(CorelamoError::InvalidData("graph/unlink requires at least one edge".into()));
        }
        Ok(command)
    }
}

/// Which way `graph/edges` follows edges from each requested document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EdgeDirection {
    /// Edges going out of the document (the default).
    #[default]
    Out,
    /// Edges pointing at the document.
    In,
    Both,
}

/// `graph/edges`: the edges of a set of documents, one step, with the documents at the other
/// ends. Embedded and explicit edges together, as aggregations see them.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphEdgesCommand {
    pub ids: Vec<String>,
    #[serde(default)]
    pub direction: EdgeDirection,
    /// Only edges of these types. None: every type.
    pub types: Option<Vec<String>>,
    /// Filter on the document at the other end, in the same grammar as `filters`.
    #[serde(rename = "where")]
    pub where_filters: Option<IndexMap<String, OwnedValue>>,
    /// Edges per requested document, after `offset`.
    pub limit: Option<usize>,
    /// Edges skipped per requested document.
    pub offset: Option<usize>,
    /// Also return the documents at both ends of the listed edges.
    #[serde(default)]
    pub with_documents: bool,
    pub return_fields: Option<IndexMap<String, bool>>,
}

impl GraphEdgesCommand {
    pub const MAX_IDS: usize = 1_000;
    pub const DEFAULT_LIMIT_PER_DOCUMENT: usize = 100;
    pub const MAX_LIMIT_PER_DOCUMENT: usize = 1_000;
    /// ids × limit: the most edges one reply can hold.
    pub const MAX_EDGES_PER_REPLY: usize = 10_000;

    #[must_use]
    pub fn limit_per_document(&self) -> usize {
        self.limit.unwrap_or(Self::DEFAULT_LIMIT_PER_DOCUMENT)
    }
}

impl Command for GraphEdgesCommand {
    fn from_json(body: &str) -> Result<Self, CorelamoError> {
        let command: Self = parse_json_command(body)?;
        let invalid = |message: String| Err(CorelamoError::InvalidData(message));
        if command.ids.is_empty() {
            return invalid("graph/edges requires at least one id".to_owned());
        }
        if command.ids.len() > Self::MAX_IDS {
            return invalid(format!("graph/edges takes at most {} ids, got {}", Self::MAX_IDS, command.ids.len()));
        }
        if command.ids.iter().any(String::is_empty) {
            return invalid("graph/edges: an id is empty".to_owned());
        }
        let limit_per_document = command.limit_per_document();
        if limit_per_document == 0 || limit_per_document > Self::MAX_LIMIT_PER_DOCUMENT {
            return invalid(format!(
                "graph/edges: limit must be 1 to {}, got {limit_per_document}",
                Self::MAX_LIMIT_PER_DOCUMENT
            ));
        }
        if command.ids.len().saturating_mul(limit_per_document) > Self::MAX_EDGES_PER_REPLY {
            return invalid(format!(
                "graph/edges: ids × limit may be at most {}, got {} × {limit_per_document}; use a smaller limit",
                Self::MAX_EDGES_PER_REPLY,
                command.ids.len()
            ));
        }
        if command.types.as_ref().is_some_and(|types| types.is_empty() || types.iter().any(String::is_empty)) {
            return invalid("graph/edges: types must list at least one non-empty type".to_owned());
        }
        if command.return_fields.is_some() && !command.with_documents {
            return invalid("graph/edges: return_fields needs \"with_documents\": true".to_owned());
        }
        Ok(command)
    }
}

/// One edge in a `graph/edges` reply.
pub struct GraphEdgeOut {
    pub from: String,
    pub to: String,
    pub relation: String,
    pub key: Option<String>,
    pub props: Option<OwnedValue>,
    /// "embedded" or "explicit". Only explicit edges can be unlinked.
    pub source: &'static str,
}

pub struct GraphEdgesResponse {
    pub edges: Vec<GraphEdgeOut>,
    /// Documents at both ends of the listed edges. A placeholder has none, so it is missing.
    pub nodes: Vec<(String, DocumentOut)>,
    pub with_documents: bool,
    /// Requested ids that have more edges after this page.
    pub truncated: Vec<String>,
    /// value: edges that passed the filters, over all requested ids, before paging.
    pub total_hits: TotalHits,
}

impl ResponseData for GraphEdgesResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        let edges: Vec<OwnedValue> = self
            .edges
            .iter()
            .map(|edge| {
                let mut edge_object = Object::new();
                edge_object.insert("from".into(), OwnedValue::from(edge.from.clone()));
                edge_object.insert("to".into(), OwnedValue::from(edge.to.clone()));
                edge_object.insert("type".into(), OwnedValue::from(edge.relation.clone()));
                edge_object.insert("key".into(), edge.key.clone().map_or_else(|| OwnedValue::from(()), OwnedValue::from));
                edge_object.insert("props".into(), edge.props.clone().unwrap_or_else(|| OwnedValue::from(())));
                edge_object.insert("source".into(), OwnedValue::from(edge.source));
                OwnedValue::from(edge_object)
            })
            .collect();
        let mut reply = Object::new();
        reply.insert("edges".into(), OwnedValue::from(edges));
        if self.with_documents {
            let mut nodes = Object::new();
            for (document_id, document) in &self.nodes {
                nodes.insert(document_id.clone(), document.value()?.into_owned());
            }
            reply.insert("nodes".into(), OwnedValue::from(nodes));
        }
        let truncated: Vec<OwnedValue> = self.truncated.iter().cloned().map(OwnedValue::from).collect();
        reply.insert("truncated".into(), OwnedValue::from(truncated));
        Ok(OwnedValue::from(reply))
    }

    fn extra_fields(&self) -> Vec<(String, OwnedValue)> {
        vec![(
            "total_hits".to_owned(),
            json!({ "value": self.total_hits.value, "more": self.total_hits.more }),
        )]
    }
}






/// One step of an edge path: the relationship type to follow.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeStep {
    #[serde(rename = "type")]
    pub relation: String,
    /// "out" (default): follow edges from the document. "in": not supported yet.
    pub direction: Option<String>,
}
/// Keeps a document only if a document it reaches through `path` passes `where`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeFilter {
    pub path: Vec<EdgeStep>,
    #[serde(rename = "where")]
    pub where_filters: IndexMap<String, OwnedValue>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AggregateCommand {
    /// Filters on the documents themselves.
    pub filters: Option<IndexMap<String, OwnedValue>>,
    /// Filters through edges: keep a document only if one of its targets passes.
    #[serde(default)]
    pub edge_filters: Vec<EdgeFilter>,
    #[serde(default)]
    pub group_by: Vec<GroupLevel>,
    pub measures: IndexMap<String, MeasureSpec>,
}

impl Command for AggregateCommand {}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MeasureSpec { Count(String), Sum(String), Avg(String) }

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MeasureValue { Count(u64), Number(f64), Empty }

//this is for aggregation structure 
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum GroupBySpec{
    LinkedField(String), //group by 
    Level(GroupLevel) //histograms, range utt
}
//this is for what are the levels of aggregation
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupLevel {
    Terms { field: String, size: Option<usize> },
    Histogram { field: String, interval: f64 },
    DateHistogram { field: String, interval: String, timezone: Option<String> },
    Range { field: String, ranges: Vec<RangeSpec> },
    Segments(IndexMap<String, OwnedValue>),
    Edges {path:Vec<EdgeStep>, field:String}
}
//this is for the Range aggregation
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RangeSpec {
    pub from: Option<f64>,      // included; None = no lower limit
    pub to: Option<f64>,        // not included; None = no upper limit
    pub label: Option<String>,  // name in the response; None = make one like "5–7"
}

pub struct AggregateResponse {
    pub group_by: Vec<String>,
    pub measures: Vec<String>,
    pub groups: Vec<(Vec<Option<String>>, Vec<MeasureValue>)>,
    pub total: Vec<MeasureValue>,
}

impl AggregateResponse {
    fn values(&self, values: &[MeasureValue]) -> OwnedValue {
        let mut o = Object::new();
        for (name, v) in self.measures.iter().zip(values) {
            o.insert(name.clone(), match v {
                MeasureValue::Count(c) => OwnedValue::from(*c),
                MeasureValue::Number(n) => OwnedValue::from(*n),
                MeasureValue::Empty => OwnedValue::from(()),
            });
        }
        OwnedValue::from(o)
    }
}

impl ResponseData for AggregateResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        let groups: Vec<OwnedValue> = self.groups.iter().map(|(key, values)| {
            let mut k = Object::new();
            for (path, label) in self.group_by.iter().zip(key) {
                k.insert(path.clone(), label.clone().map_or_else(|| OwnedValue::from(()), OwnedValue::from));
            }
            let mut g = Object::new();
            g.insert("key".into(), OwnedValue::from(k));
            g.insert("values".into(), self.values(values));
            OwnedValue::from(g)
        }).collect();
        let mut out = Object::new();
        out.insert("groups".into(), OwnedValue::from(groups));
        out.insert("total".into(), self.values(&self.total));
        Ok(OwnedValue::from(out))
    }
}