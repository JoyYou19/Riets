use chrono_tz::Tz;
use core_index::{
    analyzer::AnalyzerSet,
    document::{IndexPolicy, policy::FieldKind},
    types::XPathId,
};
use core_protocol::{
    command_response_definitions::{
        AggregateCommand, EdgeDirection, EdgeStep, GroupLevel, MeasureSpec,
    },
    errors::CorelamoError,
};
use core_query::resolver::{FieldQuery, resolve_filters};
use indexmap::IndexMap;
use simd_json::{OwnedValue, base::ValueAsObject};
use std::collections::HashMap as StdHashMap;

use crate::aggregation::calendar::CalendarUnit;
//max steps in edge path, each step can multipyly the docs reached
const MAX_PATH_STEPS: usize = 3;
/// Groups when the request gives no `size`.
const DEFAULT_TERMS_SIZE: usize = 10;
/// Largest `size` a request may ask for.
const MAX_TERMS_SIZE: usize = 100_000;
pub(super) type Filters = StdHashMap<String, FieldQuery>;

pub(crate) struct PlannedRange {
    pub(crate) from: Option<f64>,
    pub(crate) to: Option<f64>,
    pub(crate) label: String,
}
//planned edge path
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PlannedStep {
    pub(crate) relation: String,
    pub(crate) direction: EdgeDirection,
}
//edge path the request follows in a group by level or edge filter
pub(crate) struct PlannedRelation {
    pub(crate) steps: Vec<PlannedStep>,
    /// From `edge_filters`: keep a document only if one of the documents at the end of this
    /// path passes these. `None`: no filter through this path.
    pub(crate) target_filters: Option<Filters>,
}
pub(crate) enum MeasureSource {
    /// count of documents ("*")
    Documents,
    /// values of a number or date field
    Values(XPathId),
    /// rows of a struct array field (count_rows / count_missing only)
    ArrayRows(XPathId),
}

pub(crate) enum PlannedLevel {
    /// Follow edges of `relations[relation]`, then group by `field` of the documents reached.
    Edges {
        relation: usize,
        field: XPathId,
    },
    Histogram {
        field: XPathId,
        interval: f64,
    },
    DateHistogram {
        field: XPathId,
        unit: CalendarUnit,
        timezone: Tz,
    },
    /// Named filters: a document goes into every segment whose filter it matches.
    Segments {
        segments: Vec<(String, Filters)>,
    },
    Range {
        field: XPathId,
        ranges: Vec<PlannedRange>,
    },
    Terms {
        field: XPathId,
        size: usize,
        /// groups each shard sends in round 1; more than `size`, so a value that is small
        /// on one shard but large overall still makes it into the merge
        shard_size: usize,
    },
}

pub struct AggregatePlan {
    /// Filters on the documents themselves.
    pub(crate) filters: Option<Filters>,
    /// Every relationship type the request follows, each once.
    pub(crate) relations: Vec<PlannedRelation>,
    /// One per group_by entry, in request order.
    pub(crate) groups: Vec<PlannedLevel>,
    pub(crate) measures: Vec<(MeasureSpec, MeasureSource)>,
    /// A name per group_by entry, used as the key in the response.
    pub(crate) group_by: Vec<String>,
    /// The measure names, in request order.
    pub(crate) names: Vec<String>,
}

impl AggregatePlan {
    pub fn compile(
        cmd: &AggregateCommand,
        policy: &IndexPolicy,
        analyzers: &AnalyzerSet,
    ) -> Result<Self, CorelamoError> {
        let bad = |message: String| CorelamoError::InvalidData(message);

        // filters on the documents themselves
        let filters = match &cmd.filters {
            Some(raw_filters) if !raw_filters.is_empty() => {
                Some(resolve_filters(raw_filters, analyzers, policy, true)?)
            }
            _ => None,
        };

        let mut relations: Vec<PlannedRelation> = Vec::new();
        for edge_filter in &cmd.edge_filters {
            let steps = planned_steps(&edge_filter.path, "edge_filters")?;
            let filtered_path = path_name(&steps);
            let target_filters =
                resolve_filters(&edge_filter.where_filters, analyzers, policy, true)?;
            let position = relation_index(&mut relations, steps);
            if let Some(planned) = relations.get_mut(position) {
                if planned.target_filters.is_some() {
                    return Err(bad(format!(
                        "edge_fitlers: '{filtered_path}' is filtered twice; put both conditons in one 'wherer' "
                    )));
                }
                planned.target_filters = Some(target_filters);
            }
        }

        let mut groups = Vec::with_capacity(cmd.group_by.len());
        for level in &cmd.group_by {
            match level {
                GroupLevel::Edges { path, field } => {
                    let steps = planned_steps(path, "group_by edges")?;
                    if field.is_empty() {
                        return Err(bad(
                            "group_by edges: needs a field of the target documents".to_owned()
                        ));
                    }
                    let field_xpath = exact_text_xpath(policy, field, "group_by edges")?;
                    let position = relation_index(&mut relations, steps);
                    groups.push(PlannedLevel::Edges {
                        relation: position,
                        field: field_xpath,
                    });
                }
                GroupLevel::Histogram { field, interval } => {
                    let xpath = policy
                        .field_by_path(field)
                        .filter(|field_policy| {
                            field_policy.kind.is_numeric() || field_policy.kind.is_date()
                        })
                        .ok_or_else(|| {
                            bad(format!(
                                "field '{field}' must be number or date to make histogram"
                            ))
                        })?
                        .xpath(policy);
                    if !interval.is_finite() || *interval <= 0.0 {
                        return Err(bad(format!(
                            "group_by histogram on '{field}': interval must be a number above 0"
                        )));
                    }
                    groups.push(PlannedLevel::Histogram {
                        field: xpath,
                        interval: *interval,
                    });
                }
                GroupLevel::DateHistogram {
                    field,
                    interval,
                    timezone,
                } => {
                    let xpath = policy
                        .field_by_path(field)
                        .filter(|field_policy| field_policy.kind.is_date())
                        .ok_or_else(|| {
                            bad(format!(
                                "field '{field}' must be a date to make a date histogram"
                            ))
                        })?
                        .xpath(policy);
                    let unit = CalendarUnit::parse(interval).ok_or_else(|| {
                        bad(format!("interval '{interval}' is not valid; use day, week, month, quarter or year"))
                    })?;
                    let time_zone_name = timezone.as_deref().unwrap_or("UTC");
                    let timezone = time_zone_name.parse::<Tz>().map_err(|_unknown_zone| {
                        bad(format!(
                            "time zone '{time_zone_name}' is not known, e.g. 'Europe/Riga'"
                        ))
                    })?;
                    groups.push(PlannedLevel::DateHistogram {
                        field: xpath,
                        unit,
                        timezone,
                    });
                }
                GroupLevel::Segments(named_filters) => {
                    if named_filters.is_empty() {
                        return Err(bad(
                            "group_by segments: needs at least one segment".to_owned()
                        ));
                    }
                    let mut segments = Vec::with_capacity(named_filters.len());
                    for (segment_name, filter_value) in named_filters {
                        let Some(filter_fields) = filter_value.as_object() else {
                            return Err(bad(format!(
                                "group_by segments: '{segment_name}' must be an object of filters"
                            )));
                        };
                        let raw_filters: IndexMap<String, OwnedValue> = filter_fields
                            .iter()
                            .map(|(path, value)| (path.clone(), value.clone()))
                            .collect();
                        segments.push((
                            segment_name.clone(),
                            resolve_filters(&raw_filters, analyzers, policy, true)?,
                        ));
                    }
                    groups.push(PlannedLevel::Segments { segments });
                }
                GroupLevel::Range { field, ranges } => {
                    let xpath = policy
                        .field_by_path(field)
                        .filter(|field_policy| {
                            field_policy.kind.is_numeric() || field_policy.kind.is_date()
                        })
                        .ok_or_else(|| {
                            bad(format!(
                                "field '{field}' must be a number or date to make ranges"
                            ))
                        })?
                        .xpath(policy);
                    if ranges.is_empty() {
                        return Err(bad(format!(
                            "group_by range on '{field}': needs at least one range"
                        )));
                    }
                    let mut planned_ranges = Vec::with_capacity(ranges.len());
                    for (position, range) in ranges.iter().enumerate() {
                        if range.from.is_none() && range.to.is_none() {
                            return Err(bad(format!(
                                "group_by range on '{field}': range {position} needs 'from' or 'to'"
                            )));
                        }
                        if let (Some(from), Some(to)) = (range.from, range.to)
                            && from >= to
                        {
                            return Err(bad(format!(
                                "group_by range on '{field}': range {position} has 'from' >= 'to'"
                            )));
                        }
                        let label = range
                            .label
                            .clone()
                            .unwrap_or_else(|| range_label(range.from, range.to));
                        planned_ranges.push(PlannedRange {
                            from: range.from,
                            to: range.to,
                            label,
                        });
                    }
                    groups.push(PlannedLevel::Range {
                        field: xpath,
                        ranges: planned_ranges,
                    });
                }
                GroupLevel::Terms { field, size } => {
                    // values are stored under the exact copy's xpath, not the stemmed one
                    let exact_xpath = exact_text_xpath(policy, field, "group_by terms")?;
                    let size = size.unwrap_or(DEFAULT_TERMS_SIZE);
                    if size == 0 || size > MAX_TERMS_SIZE {
                        return Err(bad(format!(
                            "group_by terms on '{field}': size must be 1 to {MAX_TERMS_SIZE}"
                        )));
                    }
                    groups.push(PlannedLevel::Terms {
                        field: exact_xpath,
                        size,
                        shard_size: size.saturating_mul(3).div_ceil(2).saturating_add(10),
                    });
                }
            }
        }

        let mut measures = Vec::with_capacity(cmd.measures.len());
        for (name, spec) in &cmd.measures {
            let source = match spec {
                MeasureSpec::Count(field) if field == "*" => MeasureSource::Documents,
                // a struct array: count its rows (must come before the number-field arm)
                MeasureSpec::CountRows(field) | MeasureSpec::CountMissing(field)
                    if policy.field_by_path(field).is_some_and(|field_policy| {
                        field_policy.kind == FieldKind::Struct && field_policy.repeated
                    }) =>
                {
                    let field_policy = policy
                        .field_by_path(field)
                        .ok_or_else(|| bad(format!("measure '{name}': no field '{field}'")))?;
                    MeasureSource::ArrayRows(field_policy.xpath(policy))
                }
                MeasureSpec::Count(field)
                | MeasureSpec::Sum(field)
                | MeasureSpec::Avg(field)
                | MeasureSpec::Min(field)
                | MeasureSpec::Max(field)
                | MeasureSpec::CountRows(field)
                | MeasureSpec::CountMissing(field) => MeasureSource::Values(
                    policy
                        .field_by_path(field)
                        .filter(|field_policy| {
                            field_policy.kind.is_numeric() || field_policy.kind.is_date()
                        })
                        .ok_or_else(|| {
                            bad(format!("measure '{name}': '{field}' is not a number field"))
                        })?
                        .xpath(policy),
                ),
                MeasureSpec::DistinctCount(_)
                | MeasureSpec::Median(_)
                | MeasureSpec::Percentile(_)
                | MeasureSpec::First(_)
                | MeasureSpec::Last(_) => {
                    return Err(bad(format!("measure '{name}': not supported yet")));
                }
            };
            measures.push((spec.clone(), source));
        }

        let group_by = cmd.group_by.iter().map(level_name).collect();
        Ok(Self {
            filters,
            relations,
            groups,
            measures,
            group_by,
            names: cmd.measures.keys().cloned().collect(),
        })
    }
}

/// The key a group_by entry gets in the response.
fn level_name(level: &GroupLevel) -> String {
    match level {
        GroupLevel::Edges { path, field } => {
            let step_names: Vec<String> = path
                .iter()
                .map(|step| step_name(&step.relation, step.direction))
                .collect();
            format!("{}/{field}", step_names.join("/"))
        }
        GroupLevel::Histogram { field, .. }
        | GroupLevel::DateHistogram { field, .. }
        | GroupLevel::Range { field, .. }
        | GroupLevel::Terms { field, .. } => field.clone(),
        GroupLevel::Segments(_) => "segment".to_owned(),
    }
}

/// The steps of an edge path: 1 to `MAX_PATH_STEPS`, each with a relationship type.
fn planned_steps(path: &[EdgeStep], context: &str) -> Result<Vec<PlannedStep>, CorelamoError> {
    if path.is_empty() || path.len() > MAX_PATH_STEPS {
        return Err(CorelamoError::InvalidData(format!(
            "{context}: a path needs 1 to {MAX_PATH_STEPS} steps, got {}",
            path.len()
        )));
    }
    path.iter()
        .map(|step| {
            if step.relation.is_empty() {
                return Err(CorelamoError::InvalidData(format!(
                    "{context}: needs a relationship type"
                )));
            }
            Ok(PlannedStep {
                relation: step.relation.clone(),
                direction: step.direction,
            })
        })
        .collect()
}

/// `ACTED_IN` for out, `in:ACTED_IN`, `both:ACTED_IN`. Out stays plain, so the names of
/// requests that worked before don't change.
fn step_name(relation: &str, direction: EdgeDirection) -> String {
    match direction {
        EdgeDirection::Out => relation.to_owned(),
        EdgeDirection::In => format!("in:{relation}"),
        EdgeDirection::Both => format!("both:{relation}"),
    }
}

fn path_name(steps: &[PlannedStep]) -> String {
    let step_names: Vec<String> = steps
        .iter()
        .map(|step| step_name(&step.relation, step.direction))
        .collect();
    step_names.join("/")
}

/// Position of the path `steps` in `relations`, adding it the first time it's used.
fn relation_index(relations: &mut Vec<PlannedRelation>, steps: Vec<PlannedStep>) -> usize {
    if let Some(existing) = relations.iter().position(|planned| planned.steps == steps) {
        return existing;
    }
    relations.push(PlannedRelation {
        steps,
        target_filters: None,
    });
    relations.len() - 1
}

/// "500-1500", "*-500", "1500-*": * means no limit on that side.
fn range_label(from: Option<f64>, to: Option<f64>) -> String {
    let side =
        |limit: Option<f64>| limit.map_or_else(|| "*".to_owned(), |number| number.to_string());
    format!("{}-{}", side(from), side(to))
}
/// The xpath a text field's whole values are stored under: its exact copy.
fn exact_text_xpath(
    policy: &IndexPolicy,
    field: &str,
    context: &str,
) -> Result<XPathId, CorelamoError> {
    let field_policy = policy
        .field_by_path(field)
        .ok_or_else(|| CorelamoError::InvalidData(format!("{context}: no field '{field}'")))?;
    let is_text_kind = matches!(
        field_policy.kind,
        FieldKind::Text | FieldKind::Id | FieldKind::IdAuto
    );
    field_policy
        .exact_xpath(policy)
        .filter(|_| is_text_kind)
        .ok_or_else(|| {
            CorelamoError::InvalidData(format!(
                "{context} on '{field}': the field needs $exact (add it to the policy and reindex)"
            ))
        })
}
