use core_index::fuzzy::levenshtein;
use core_timing::timed;
use serde::de::DeserializeOwned;
use simd_json::OwnedValue;

use crate::{errors::CorelamoError, format::Format};

//helper
mod aggregate_command_def;
mod database_command_def;
mod document_command_def;
mod graph_command_def;
mod search_command_def;

pub use aggregate_command_def::{
    AggregateCommand, AggregateResponse, ChosenInterval, DateRangeSpec, DistinctCountSpec,
    EdgeFilter, EdgeStep, GroupLevel, Measure, MeasureSpec, MeasureValue, OrderSpec,
    OrderedValueSpec, PercentileSpec, RangeSpec, SortDirection,
};
pub use database_command_def::{
    CreateDatabaseRequest, GetLogsRequest, LoginResponse, RenameDatabaseRequest, TimingsRequest,
};
pub use document_command_def::{
    AnalyzeOptions, AnalyzeRequest, DocumentIds, LookupCommand, LookupResponse,
    PartialReplaceCommand, PartialReplaceItem, RetrieveResponse,
};
pub use graph_command_def::{
    BoostSpec, EdgeDirection, EdgeList, GraphDrift, GraphEdgeOut, GraphEdgesCommand,
    GraphEdgesResponse, GraphExpandSpec, GraphShortestPathCommand, GraphShortestPathResponse,
    GraphTraverseCommand, GraphTraverseResponse, GraphVerifyCommand, GraphVerifyResponse,
    GraphWalkSpec, LinkCommand, LinkEdge, SearchGraph, TraversedNode, UnlinkCommand, UnlinkEdge,
};
pub use search_command_def::{
    DidYouMeanRequest, Fuzziness, HighlightCommand, HighlightFieldOptions, InfoWordsRequest,
    MatchMode, SearchCommand, SearchResponse, SortCommand, SortMode, SortModifier,
    SortOrderRequest, SortSpec, TotalHits,
};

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
                "Malformed JSON syntax at character {} (near '{c}'). Check for missing commas, colons, quotes, or braces.",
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
