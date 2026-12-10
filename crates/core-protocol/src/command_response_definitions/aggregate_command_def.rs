use crate::command_response_definitions::{Command, EdgeDirection, GraphWalkSpec, ResponseData};
use crate::errors::CorelamoError;
use indexmap::IndexMap;
use serde::Deserialize;
use simd_json::OwnedValue;
use simd_json::owned::Object;

//this is for what are the levels of aggregation
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupLevel {
    Terms {
        field: String,
        size: Option<usize>,
    },
    Histogram {
        field: String,
        interval: f64,
    },
    DateHistogram {
        field: String,
        interval: String,
        timezone: Option<String>,
    },
    Range {
        field: String,
        ranges: Vec<RangeSpec>,
    },
    Segments(IndexMap<String, OwnedValue>),
    Edges {
        path: Vec<EdgeStep>,
        field: String,
    },
}
//this is for the Range aggregation
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RangeSpec {
    pub from: Option<f64>,     // included; None = no lower limit
    pub to: Option<f64>,       // not included; None = no upper limit
    pub label: Option<String>, // name in the response; None = make one like "5–7"
}

/// One step of an edge path: the relationship type to follow.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeStep {
    #[serde(rename = "type")]
    pub relation: String,
 
    #[serde(default)]
    pub direction: EdgeDirection,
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
    pub restrict: Option<GraphWalkSpec>
}

impl Command for AggregateCommand {}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeasureSpec {
    Count(String),
    Sum(String),
    Avg(String),
    Min(String),
    Max(String),
    CountRows(String),
    CountMissing(String),
    DistinctCount(String),
    Median(String),
    Percentile(PercentileSpec),
    First(OrderedValueSpec),
    Last(OrderedValueSpec),
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PercentileSpec {
    pub field: String,
    /// 0 to 100
    pub percent: f64,
}

/// `first` / `last`: the value of `field` at the earliest / latest `by`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderedValueSpec {
    pub field: String,
    pub by: String,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MeasureValue {
    Count(u64),
    Number(f64),
    Empty,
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
            o.insert(
                name.clone(),
                match v {
                    MeasureValue::Count(c) => OwnedValue::from(*c),
                    MeasureValue::Number(n) => OwnedValue::from(*n),
                    MeasureValue::Empty => OwnedValue::from(()),
                },
            );
        }
        OwnedValue::from(o)
    }
}

impl ResponseData for AggregateResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        let groups: Vec<OwnedValue> = self
            .groups
            .iter()
            .map(|(key, values)| {
                let mut k = Object::new();
                for (path, label) in self.group_by.iter().zip(key) {
                    k.insert(
                        path.clone(),
                        label
                            .clone()
                            .map_or_else(|| OwnedValue::from(()), OwnedValue::from),
                    );
                }
                let mut g = Object::new();
                g.insert("key".into(), OwnedValue::from(k));
                g.insert("values".into(), self.values(values));
                OwnedValue::from(g)
            })
            .collect();
        let mut out = Object::new();
        out.insert("groups".into(), OwnedValue::from(groups));
        out.insert("total".into(), self.values(&self.total));
        Ok(OwnedValue::from(out))
    }
}
