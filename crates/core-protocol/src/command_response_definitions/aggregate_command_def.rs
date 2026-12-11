use crate::command_response_definitions::{Command, EdgeDirection, GraphWalkSpec, ResponseData};
use crate::errors::CorelamoError;
use indexmap::IndexMap;
use serde::Deserialize;
use simd_json::OwnedValue;
use simd_json::owned::Object;

//this is for what are the levels of aggregation
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum GroupLevel {
    Terms {
        field: String,
        size: Option<usize>,
        order: Option<OrderSpec>,
        min_count: Option<u64>,
        #[serde(default)]
        other: bool,
    },
    Histogram {
        field: String,
        interval: f64,
        #[serde(default)]
        fill_empty: bool,
    },
    AutoHistogram {
        field: String,
        buckets: Option<usize>,
        #[serde(default)]
        fill_empty: bool,
    },
    DateHistogram {
        field: String,
        interval: String,
        timezone: Option<String>,
        #[serde(default)]
        fill_empty: bool,
    },
    AutoDateHistogram {
        field: String,
        buckets: Option<usize>,
        timezone: Option<String>,
        #[serde(default)]
        fill_empty: bool,
    },

    Range {
        field: String,
        ranges: Vec<RangeSpec>,
    },
    Segments(IndexMap<String, OwnedValue>),
    Edges {
        path: Vec<EdgeStep>,
        field: String,
        order: Option<OrderSpec>,
        min_count: Option<u64>,
    },
    DateRange {
        field: String,
        ranges: Vec<DateRangeSpec>,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortDirection {
    Asc,
    Desc,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case", deny_unknown_fields)]
pub enum OrderSpec {
    /// by document count; default direction desc
    Count { direction: Option<SortDirection> },
    /// by label (text order); default direction asc
    Key { direction: Option<SortDirection> },
    /// by one measure's value for the label; default direction desc
    Measure {
        measure: String,
        direction: Option<SortDirection>,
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
///
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DateRangeSpec {
    /// included; in the field's $format, e.g. "2025-01-01"
    pub from: Option<String>,
    /// not included
    pub to: Option<String>,
    pub label: Option<String>,
}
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
    DistinctCount(DistinctCountSpec),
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
/// `distinct_count`: a field's name, or a path whose end documents are counted.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum DistinctCountSpec {
    Field(String),
    Connected(ConnectedDocuments),
}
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
#[derive(Debug, Clone)]
pub struct Measure {
    pub spec: MeasureSpec,
    /// Only documents that also pass these count for this measure. ANDed with the request's
    /// `filters`, never wider.
    pub filter: Option<IndexMap<String, OwnedValue>>,
    /// Like the request's `edge_filters`, for this measure only.
    pub edge_filters: Vec<EdgeFilter>,
}
impl<'de> Deserialize<'de> for Measure {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;

        let mut entries = IndexMap::<String, OwnedValue>::deserialize(deserializer)?;

        let filter = entries
            .shift_remove("filter")
            .map(|filter_value| {
                simd_json::serde::from_owned_value::<IndexMap<String, OwnedValue>>(filter_value)
                    .map_err(|error| {
                        D::Error::custom(format!("filter must be an object of filters: {error}"))
                    })
            })
            .transpose()?;

        let edge_filters = entries
            .shift_remove("edge_filters")
            .map(|edge_filters_value| {
                simd_json::serde::from_owned_value::<Vec<EdgeFilter>>(edge_filters_value)
                    .map_err(|error| D::Error::custom(format!("edge_filters: {error}")))
            })
            .transpose()?
            .unwrap_or_default();

        if entries.len() != 1 {
            let kinds: Vec<&str> = entries.keys().map(String::as_str).collect();
            return Err(D::Error::custom(format!(
                "a measure needs exactly one kind (count, sum, avg, min, max, ...) next to \
                 'filter' and 'edge_filters', got {kinds:?}"
            )));
        }
        let (kind, argument) = entries
            .into_iter()
            .next()
            .expect("checked: exactly one entry");
        let mut kind_object = Object::new();
        kind_object.insert(kind, argument);
        let spec = simd_json::serde::from_owned_value::<MeasureSpec>(OwnedValue::Object(Box::new(
            kind_object,
        )))
        .map_err(D::Error::custom)?;

        Ok(Self {
            spec,
            filter,
            edge_filters,
        })
    }
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MeasureValue {
    Count(u64),
    Number(f64),
    Empty,
}
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TotalsSpec {
    /// a row per parent group in a multi-level group_by, with its own accumulators
    #[serde(default)]
    pub subtotals: bool,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectedDocuments {
    pub path: Vec<EdgeStep>,
}
//interval for auto
#[derive(Debug, Clone, PartialEq)]
pub enum ChosenInterval {
    Number(f64),
    Calendar(String),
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
    pub measures: IndexMap<String, Measure>,
    pub restrict: Option<GraphWalkSpec>,
    #[serde(default)]
    pub calculations: IndexMap<String, String>,
    #[serde(default)]
    pub totals: TotalsSpec,
}
impl Command for AggregateCommand {}

pub struct AggregateResponse {
    pub group_by: Vec<String>,
    pub measures: Vec<String>,
    pub groups: Vec<(Vec<Option<String>>, Vec<MeasureValue>)>,
    pub total: Vec<MeasureValue>,
    pub intervals: Vec<(String, ChosenInterval)>,
    pub subtotals: Vec<(Vec<Option<String>>, Vec<MeasureValue>)>,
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
        if !self.intervals.is_empty() {
            let mut intervals = Object::new();
            for (level_key, interval) in &self.intervals {
                let value = match interval {
                    ChosenInterval::Number(number) => OwnedValue::from(*number),
                    ChosenInterval::Calendar(unit) => OwnedValue::from(unit.clone()),
                };
                intervals.insert(level_key.clone().into(), value);
            }
            out.insert("intervals".into(), OwnedValue::from(intervals));
        }
        if !self.subtotals.is_empty() {
            let rows: Vec<OwnedValue> = self
                .subtotals
                .iter()
                .map(|(key, values)| {
                    let mut key_object = Object::new();
                    for (level_name, label) in self.group_by.iter().zip(key) {
                        key_object.insert(
                            level_name.clone(),
                            label
                                .clone()
                                .map_or_else(|| OwnedValue::from(()), OwnedValue::from),
                        );
                    }
                    let mut row = Object::new();
                    row.insert("key".into(), OwnedValue::from(key_object));
                    row.insert("values".into(), self.values(values));
                    OwnedValue::from(row)
                })
                .collect();
            out.insert("subtotals".into(), OwnedValue::from(rows));
        }
        out.insert("groups".into(), OwnedValue::from(groups));
        out.insert("total".into(), self.values(&self.total));
        Ok(OwnedValue::from(out))
    }
}
