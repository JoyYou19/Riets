use ahash::{HashMap, HashMapExt};
use chrono_tz::Tz;
use core_index::{
    analyzer::AnalyzerSet,
    datetimes,
    document::{IndexPolicy, policy::FieldKind},
    types::XPathId,
};
use core_protocol::{
    command_response_definitions::{
        AggregateCommand, DistinctCountSpec, EdgeDirection, EdgeStep, GroupLevel, Measure,
        MeasureSpec, OrderSpec, PercentileSpec, SortDirection,
    },
    errors::CorelamoError,
};
use core_query::resolver::{FieldQuery, resolve_filters};
use indexmap::IndexMap;
use moka::ops::compute::Op;
use simd_json::{OwnedValue, base::ValueAsObject};
use std::collections::HashMap as StdHashMap;

use crate::aggregation::{
    calculate,
    calendar::CalendarUnit,
    time_scan::{self, TimeScan},
};
//max steps in edge path, each step can multipyly the docs reached
const MAX_PATH_STEPS: usize = 3;
/// Groups when the request gives no `size`.
const DEFAULT_TERMS_SIZE: usize = 10;
/// Largest `size` a request may ask for.
const MAX_TERMS_SIZE: usize = 100_000;
pub(super) type Filters = StdHashMap<String, FieldQuery>;
const DEFAULT_AUTO_BUCKETS: usize = 10;
const MAX_AUTO_BUCKETS: usize = 10_000;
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
    pub(crate) target_filters: Option<Filters>,
    /// Used only by a measure's `edge_filters`: it never removes documents from the request,
    /// it only decides which documents that measure counts.
    pub(crate) for_measure: bool,
}
pub(crate) enum MeasureSource {
    /// count of documents ("*")
    Documents,
    /// values of a number or date field
    Values(XPathId),
    /// rows of a struct array field (count_rows / count_missing only)
    ArrayRows(XPathId),
    //exact values
    DistinctTexts(XPathId),
    //values
    DistinctNumbers(XPathId),
    //relations
    DistinctTargets(usize),
    Ordered {
        value: XPathId,
        by: XPathId,
    },
    //Median/percentile
    KeptValues(usize),
}
pub(crate) struct KeptValueList {
    pub(crate) field: XPathId,
    /// Position in `plan.measure_filters`.
    pub(crate) filter: Option<usize>,
}
/// A measure's own `filter` / `edge_filters`, compiled once and shared by every measure that
/// asks for the same filter.
pub(crate) struct MeasureFilter {
    pub(crate) filters: Option<Filters>,
    /// Positions in `plan.relations` (each `for_measure`, each with `target_filters`).
    pub(crate) relations: Vec<usize>,
}
pub(crate) struct PlannedMeasure {
    pub(crate) spec: MeasureSpec,
    pub(crate) source: MeasureSource,
    /// Position in `plan.measure_filters`. None = the measure counts every document of its group.
    pub(crate) filter: Option<usize>,
}
pub(crate) enum PlannedLevel {
    /// Follow edges of `relations[relation]`, then group by `field` of the documents reached.
    Edges {
        relation: usize,
        field: XPathId,
        order: LevelOrder,
        min_count: u64,
    },
    Histogram {
        field: XPathId,
        interval: f64,
        fill_empty: bool,
    },
    AutoHistogram {
        field: XPathId,
        buckets: usize,
        fill_empty: bool,
    },
    DateHistogram {
        field: XPathId,
        unit: CalendarUnit,
        timezone: Tz,
        fill_empty: bool,
    },
    AutoDateHistogram {
        field: XPathId,
        buckets: usize,
        timezone: Tz,
        fill_empty: bool,
    },
    /// Named filters: a document goes into every segment whose filter it matches.
    Segments { segments: Vec<(String, Filters)> },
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
        order: LevelOrder,
        min_count: u64,
        other: bool,
    },
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LevelOrder {
    //doc count
    Count(SortDirection),
    //label
    Key(SortDirection),
    //Measured value
    Measure {
        position: usize,
        direction: SortDirection,
    },
}
pub struct AggregatePlan {
    /// Filters on the documents themselves.
    pub(crate) filters: Option<Filters>,
    /// Every relationship type the request follows, each once.
    pub(crate) relations: Vec<PlannedRelation>,
    /// One per group_by entry, in request order.
    pub(crate) groups: Vec<PlannedLevel>,
    pub(crate) measures: Vec<PlannedMeasure>,
    //distinct measure filters
    pub(crate) measure_filters: Vec<MeasureFilter>,
    pub(crate) kept_value_lists: Vec<KeptValueList>,
    /// A name per group_by entry, used as the key in the response.
    pub(crate) group_by: Vec<String>,
    /// The names in the response: the measures in request order, then the named calculations.
    pub(crate) names: Vec<String>,
    /// In evaluation order, helpers included.
    pub(crate) calculations: Vec<calculate::Calculation>,
    pub(crate) time_scans: Vec<TimeScan>,
    /// Subtotal groups are kept during the scan: asked for, or needed by parent().
    pub(crate) subtotals: bool,
    /// Subtotal groups go into the response: only when asked for.
    pub(crate) show_subtotals: bool,
}

impl AggregatePlan {
    pub fn compile(
        cmd: &AggregateCommand,
        policy: &IndexPolicy,
        analyzers: &AnalyzerSet,
    ) -> Result<Self, CorelamoError> {
        let bad = |message: String| CorelamoError::InvalidData(message);
        let group_by: Vec<String> = cmd.group_by.iter().map(level_name).collect();
        let date_levels: Vec<bool> = cmd
            .group_by
            .iter()
            .map(|level| {
                matches!(
                    level,
                    GroupLevel::DateHistogram { .. } | GroupLevel::AutoDateHistogram { .. }
                )
            })
            .collect();
        let calculations =
            calculate::compile_calcs(&cmd.calculations, &cmd.measures, &group_by, &date_levels)?;
        let time_scans = time_scan::planned_time_scans(&calculations);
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
                GroupLevel::Edges {
                    path,
                    field,
                    order,
                    min_count,
                } => {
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
                        order: level_order(
                            order.as_ref(),
                            &cmd.measures,
                            LevelOrder::Key(SortDirection::Asc),
                            "group_by edges",
                        )?,
                        min_count: min_count.unwrap_or(0),
                    });
                }
                GroupLevel::Histogram {
                    field,
                    interval,
                    fill_empty,
                } => {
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
                        fill_empty: *fill_empty,
                    });
                }
                GroupLevel::AutoHistogram {
                    field,
                    buckets,
                    fill_empty,
                } => {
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
                    groups.push(PlannedLevel::AutoHistogram {
                        field: xpath,
                        buckets: auto_bucket_count(*buckets, "group_by auto_histogram")?,
                        fill_empty: *fill_empty,
                    });
                }
                GroupLevel::DateHistogram {
                    field,
                    interval,
                    timezone,
                    fill_empty,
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
                        fill_empty: *fill_empty,
                    });
                }
                GroupLevel::AutoDateHistogram {
                    field,
                    buckets,
                    timezone,
                    fill_empty,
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
                    let time_zone_name = timezone.as_deref().unwrap_or("UTC");
                    let timezone = time_zone_name.parse::<Tz>().map_err(|_unknown_zone| {
                        bad(format!(
                            "time zone '{time_zone_name}' is not known, e.g. 'Europe/Riga'"
                        ))
                    })?;
                    groups.push(PlannedLevel::AutoDateHistogram {
                        field: xpath,
                        buckets: auto_bucket_count(*buckets, "group_by auto_date_histogram")?,
                        timezone,
                        fill_empty: *fill_empty,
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
                GroupLevel::Terms {
                    field,
                    size,
                    order,
                    min_count,
                    other,
                } => {
                    // values are stored under the exact copy's xpath, not the stemmed one
                    let exact_xpath = exact_text_xpath(policy, field, "group_by terms")?;
                    let size = size.unwrap_or(DEFAULT_TERMS_SIZE);
                    if size == 0 || size > MAX_TERMS_SIZE {
                        return Err(bad(format!(
                            "group_by terms on '{field}': size must be 1 to {MAX_TERMS_SIZE}"
                        )));
                    }
                    let order = level_order(
                        order.as_ref(),
                        &cmd.measures,
                        LevelOrder::Count(SortDirection::Desc),
                        "group_by terms",
                    )?;
                    // the top N by anything but count, or an "Other" group, needs every value as a candidate
                    let needs_every_label =
                        *other || !matches!(order, LevelOrder::Count(SortDirection::Desc));
                    groups.push(PlannedLevel::Terms {
                        field: exact_xpath,
                        size,
                        shard_size: if needs_every_label {
                            usize::MAX
                        } else {
                            size.saturating_mul(3).div_ceil(2).saturating_add(10)
                        },
                        order,
                        min_count: min_count.unwrap_or(0),
                        other: *other,
                    });
                }
                GroupLevel::DateRange { field, ranges } => {
                    let field_policy = policy
                        .field_by_path(field)
                        .filter(|field_policy| field_policy.kind.is_date())
                        .ok_or_else(|| {
                            bad(format!(
                                "group_by date_range: '{field}' must be a date field"
                            ))
                        })?;
                    let date_format = field_policy.date_format.as_deref().unwrap_or("YYYY-MM-DD");
                    if ranges.is_empty() {
                        return Err(bad(format!(
                            "group_by date_range on '{field}': needs at least one range"
                        )));
                    }
                    let to_millis = |position: usize,
                                     raw: &Option<String>|
                     -> Result<Option<f64>, CorelamoError> {
                        raw.as_deref()
                            .map(|date| {
                                datetimes::parse_date(date, date_format)
                    .map(|millis| millis as f64)
                    .map_err(|reason| bad(format!(
                        "group_by date_range on '{field}': range {position}: {reason}"
                    )))
                            })
                            .transpose()
                    };
                    let mut planned_ranges = Vec::with_capacity(ranges.len());
                    for (position, range) in ranges.iter().enumerate() {
                        let (from, to) = (
                            to_millis(position, &range.from)?,
                            to_millis(position, &range.to)?,
                        );
                        if from.is_none() && to.is_none() {
                            return Err(bad(format!(
                                "group_by date_range on '{field}': range {position} needs 'from' or 'to'"
                            )));
                        }
                        if let (Some(from), Some(to)) = (from, to)
                            && from >= to
                        {
                            return Err(bad(format!(
                                "group_by date_range on '{field}': range {position} has 'from' >= 'to'"
                            )));
                        }
                        let label = range.label.clone().unwrap_or_else(|| {
                            format!(
                                "{}..{}",
                                range.from.as_deref().unwrap_or("*"),
                                range.to.as_deref().unwrap_or("*")
                            )
                        });
                        planned_ranges.push(PlannedRange { from, to, label });
                    }
                    groups.push(PlannedLevel::Range {
                        field: field_policy.xpath(policy),
                        ranges: planned_ranges,
                    });
                }
            }
        }
        let mut kept_value_lists: Vec<KeptValueList> = Vec::new();
        let mut measures = Vec::with_capacity(cmd.measures.len());
        let mut measure_filters: Vec<MeasureFilter> = Vec::new();
        // the same filter written twice is compiled once
        let mut measure_filter_position_by_key: HashMap<String, usize> = HashMap::new();
        for (name, measure) in &cmd.measures {
            let filter = match measure_filter_key(measure) {
                None => None,
                Some(key) => Some(
                    if let Some(&position) = measure_filter_position_by_key.get(&key) {
                        position
                    } else {
                        let compiled = compile_measure_filter(
                            name,
                            measure,
                            &mut relations,
                            policy,
                            analyzers,
                        )?;
                        measure_filters.push(compiled);
                        measure_filter_position_by_key.insert(key, measure_filters.len() - 1);
                        measure_filters.len() - 1
                    },
                ),
            };
            if let MeasureSpec::Sum(field)
            | MeasureSpec::Avg(field)
            | MeasureSpec::Min(field)
            | MeasureSpec::Max(field)
            | MeasureSpec::Median(field)
            | MeasureSpec::Percentile(PercentileSpec { field, .. }) = &measure.spec
                && policy
                    .field_by_path(field)
                    .is_some_and(|field_policy| field_policy.row_keyed)
            {
                return Err(bad(format!(
                    "measure '{name}': '{field}' is a list inside a struct list; only count_rows and count_missing work on it yet"
                )));
            }
            let source = match &measure.spec {
                MeasureSpec::Count(field) if field == "*" => MeasureSource::Documents,
                // a struct array: count its rows (must come before the number-field arm)
                MeasureSpec::CountRows(field) | MeasureSpec::CountMissing(field)
                    if policy.field_by_path(field).is_some_and(|field_policy| {
                        field_policy.repeated
                            && (field_policy.kind == FieldKind::Struct || field_policy.row_keyed)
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
                MeasureSpec::DistinctCount(DistinctCountSpec::Connected(connected)) => {
                    let steps = planned_steps(
                        &connected.path,
                        &format!("measure '{name}' distinct_count"),
                    )?;
                    MeasureSource::DistinctTargets(relation_index(&mut relations, steps))
                }
                MeasureSpec::DistinctCount(DistinctCountSpec::Field(field)) => {
                    let field_policy = policy
                        .field_by_path(field)
                        .ok_or_else(|| bad(format!("measure '{name}': no field '{field}'")))?;
                    if field_policy.kind.is_numeric() || field_policy.kind.is_date() {
                        MeasureSource::DistinctNumbers(field_policy.xpath(policy))
                    } else {
                        // text: needs $exact, like terms; values are stored under the exact xpath
                        MeasureSource::DistinctTexts(exact_text_xpath(
                            policy,
                            field,
                            &format!("measure '{name}' distinct_count"),
                        )?)
                    }
                }
                MeasureSpec::First(ordered) | MeasureSpec::Last(ordered) => {
                    let context = format!("measure '{name}'");
                    MeasureSource::Ordered {
                        value: number_or_date_xpath(policy, &ordered.field, &context)?,
                        by: number_or_date_xpath(policy, &ordered.by, &context)?,
                    }
                }
                MeasureSpec::Median(field)
                | MeasureSpec::Percentile(PercentileSpec { field, .. }) => {
                    if let MeasureSpec::Percentile(percentile) = &measure.spec
                        && !(0.0..=100.0).contains(&percentile.percent)
                    {
                        return Err(bad(format!(
                            "measure '{name}': percent must be 0 to 100, not {}",
                            percentile.percent
                        )));
                    }
                    let field = number_or_date_xpath(policy, field, &format!("measure '{name}'"))?;
                    let list = kept_value_lists
                        .iter()
                        .position(|list| list.field == field && list.filter == filter)
                        .unwrap_or_else(|| {
                            kept_value_lists.push(KeptValueList { field, filter });
                            kept_value_lists.len() - 1
                        });
                    MeasureSource::KeptValues(list)
                }
            };

            measures.push(PlannedMeasure {
                spec: measure.spec.clone(),
                source,
                filter,
            });
        }

        let names = cmd
            .measures
            .keys()
            .cloned()
            .chain(
                calculations
                    .iter()
                    .filter_map(|calculation| calculation.name.clone()),
            )
            .collect();
        let uses_parent = calculate::uses_parent(&calculations);
        Ok(Self {
            filters,
            relations,
            groups,
            measures,
            measure_filters,
            kept_value_lists,
            group_by,
            names,
            calculations,
            subtotals: cmd.totals.subtotals || uses_parent,
            show_subtotals: cmd.totals.subtotals,
            time_scans,
        })
    }
}

/// The key a group_by entry gets in the response.
fn level_name(level: &GroupLevel) -> String {
    match level {
        GroupLevel::Edges { path, field, .. } => {
            let step_names: Vec<String> = path
                .iter()
                .map(|step| step_name(&step.relation, step.direction))
                .collect();
            format!("{}/{field}", step_names.join("/"))
        }
        GroupLevel::Histogram { field, .. }
        | GroupLevel::AutoHistogram { field, .. }
        | GroupLevel::DateHistogram { field, .. }
        | GroupLevel::AutoDateHistogram { field, .. }
        | GroupLevel::Range { field, .. }
        | GroupLevel::Terms { field, .. }
        | GroupLevel::DateRange { field, .. } => field.clone(),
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
    if let Some(existing) = relations
        .iter()
        .position(|planned| !planned.for_measure && planned.steps == steps)
    {
        return existing;
    }
    relations.push(PlannedRelation {
        steps,
        target_filters: None,
        for_measure: false,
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
/// Text that is the same for two equal measure filters. None = the measure has no filter.
fn measure_filter_key(measure: &Measure) -> Option<String> {
    if measure.filter.is_none() && measure.edge_filters.is_empty() {
        return None;
    }
    let mut key = measure
        .filter
        .as_ref()
        .map(|filter| simd_json::to_string(filter).unwrap_or_default())
        .unwrap_or_default();
    for edge_filter in &measure.edge_filters {
        for step in &edge_filter.path {
            key.push('|');
            key.push_str(&step_name(&step.relation, step.direction));
        }
        key.push('=');
        key.push_str(&simd_json::to_string(&edge_filter.where_filters).unwrap_or_default());
    }
    Some(key)
}

fn compile_measure_filter(
    measure_name: &str,
    measure: &Measure,
    relations: &mut Vec<PlannedRelation>,
    policy: &IndexPolicy,
    analyzers: &AnalyzerSet,
) -> Result<MeasureFilter, CorelamoError> {
    let context = format!("measure '{measure_name}'");
    let filters = match &measure.filter {
        Some(raw_filters) if raw_filters.is_empty() => {
            return Err(CorelamoError::InvalidData(format!(
                "{context}: filter is empty"
            )));
        }
        Some(raw_filters) => Some(resolve_filters(raw_filters, analyzers, policy, true)?),
        None => None,
    };
    let mut measure_relations = Vec::with_capacity(measure.edge_filters.len());
    let mut filtered_paths: Vec<Vec<PlannedStep>> = Vec::new();
    for edge_filter in &measure.edge_filters {
        let steps = planned_steps(&edge_filter.path, &format!("{context} edge_filters"))?;
        if filtered_paths.contains(&steps) {
            return Err(CorelamoError::InvalidData(format!(
                "{context}: '{}' is filtered twice; put both conditions in one 'where'",
                path_name(&steps)
            )));
        }
        filtered_paths.push(steps.clone());
        relations.push(PlannedRelation {
            steps,
            target_filters: Some(resolve_filters(
                &edge_filter.where_filters,
                analyzers,
                policy,
                true,
            )?),
            for_measure: true,
        });
        measure_relations.push(relations.len() - 1);
    }
    Ok(MeasureFilter {
        filters,
        relations: measure_relations,
    })
}
fn level_order(
    order: Option<&OrderSpec>,
    measure_names: &IndexMap<String, Measure>,
    default_order: LevelOrder,
    context: &str,
) -> Result<LevelOrder, CorelamoError> {
    Ok(match order {
        None => default_order,
        Some(OrderSpec::Count { direction }) => {
            LevelOrder::Count(direction.unwrap_or(SortDirection::Desc))
        }
        Some(OrderSpec::Key { direction }) => {
            LevelOrder::Key(direction.unwrap_or(SortDirection::Asc))
        }
        Some(OrderSpec::Measure { measure, direction }) => LevelOrder::Measure {
            position: measure_names.get_index_of(measure.as_str()).ok_or_else(|| {
                CorelamoError::InvalidData(format!(
                    "{context}: order by measure '{measure}', but there is no measure with that name"
                ))
            })?,
            direction: direction.unwrap_or(SortDirection::Desc),
        },
    })
}
fn number_or_date_xpath(
    policy: &IndexPolicy,
    field: &str,
    context: &str,
) -> Result<XPathId, CorelamoError> {
    Ok(policy
        .field_by_path(field)
        .filter(|field_policy| field_policy.kind.is_numeric() || field_policy.kind.is_date())
        .ok_or_else(|| {
            CorelamoError::InvalidData(format!(
                "{context}: '{field}' is not a number or date field"
            ))
        })?
        .xpath(policy))
}
fn auto_bucket_count(buckets: Option<usize>, context: &str) -> Result<usize, CorelamoError> {
    let buckets = buckets.unwrap_or(DEFAULT_AUTO_BUCKETS);
    if buckets == 0 || buckets > MAX_AUTO_BUCKETS {
        return Err(CorelamoError::InvalidData(format!(
            "{context}: buckets must be 1 to {MAX_AUTO_BUCKETS}"
        )));
    }
    Ok(buckets)
}
