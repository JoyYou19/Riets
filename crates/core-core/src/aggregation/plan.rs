use chrono_tz::Tz;
use core_index::{analyzer::AnalyzerSet, document::IndexPolicy, types::XPathId};
use core_protocol::{
    command_reponse_definitions::{AggregateCommand, GroupBySpec, GroupLevel, MeasureSpec},
    errors::CorelamoError,
};
use core_query::resolver::{FieldQuery, resolve_filters};
use indexmap::IndexMap;
use simd_json::{OwnedValue, base::ValueAsObject};
use std::collections::HashMap as StdHashMap;

use crate::aggregation::calendar::CalendarUnit;

pub(super) type Filters = StdHashMap<String, FieldQuery>;

pub(crate) struct LinkUse {
    pub(crate) link: XPathId,
    pub(crate) target: XPathId,
    pub(crate) filters: Option<Filters>,
}
pub(crate) struct PlannedRange {
    pub(crate) from: Option<f64>,
    pub(crate) to: Option<f64>,
    pub(crate) label: String,
}
pub(crate) enum PlannedLevel {
    LinkedLabel {
        link: usize,
        field: String,
    },
    Histogram {
        field: XPathId,
        interval: f64,
    },
    //DateHistogram
    DateHistogram {
        field: XPathId,
        unit: CalendarUnit,
        timezone: Tz,
    },
    //Filters / segments datu
    Segments {
        segments: Vec<(String, Filters)>,
    },
    Range {
        field: XPathId,
        ranges: Vec<PlannedRange>,
    }, //OwnField terms
}
pub struct AggregatePlan {
    pub(crate) filters: Option<Filters>,
    pub(crate) links: Vec<LinkUse>,
    pub(crate) groups: Vec<PlannedLevel>, // (link, field on the linked doc)
    pub(crate) measures: Vec<(MeasureSpec, Option<XPathId>)>,
    pub(crate) group_by: Vec<String>,
    pub(crate) names: Vec<String>,
}

impl AggregatePlan {
    pub fn compile(
        cmd: &AggregateCommand,
        policy: &IndexPolicy,
        analyzers: &AnalyzerSet,
    ) -> Result<Self, CorelamoError> {
        let bad = |m: String| CorelamoError::InvalidData(m);
        let mut links: Vec<LinkUse> = Vec::new();
        let link_of = |links: &mut Vec<LinkUse>, path: &str| -> Option<(usize, String)> {
            let (f, rest) = policy.link_fields().into_iter().find_map(|f| {
                path.strip_prefix(f.full_path.as_str())?
                    .strip_prefix('/')
                    .map(|r| (f, r.to_owned()))
            })?;
            let x = f.xpath(policy);
            let i = if let Some(i) = links.iter().position(|l| l.link == x) {
                i
            } else {
                let target = policy.link_target_of(f).map_or(x, |t| t.xpath(policy));
                links.push(LinkUse {
                    link: x,
                    target,
                    filters: None,
                });
                links.len() - 1
            };
            Some((i, rest))
        };

        let mut own = IndexMap::new();
        let mut linked: Vec<(usize, IndexMap<String, OwnedValue>)> = Vec::new();
        for (path, v) in cmd.filters.iter().flatten() {
            match link_of(&mut links, path) {
                Some((i, rest)) => match linked.iter_mut().find(|(j, _)| *j == i) {
                    Some((_, m)) => {
                        m.insert(rest, v.clone());
                    }
                    None => linked.push((i, IndexMap::from([(rest, v.clone())]))),
                },
                None => {
                    own.insert(path.clone(), v.clone());
                }
            }
        }
        for (i, raw) in linked {
            let compiled = resolve_filters(&raw, analyzers, policy, true)?;
            if let Some(l) = links.get_mut(i) {
                l.filters = Some(compiled);
            }
        }
        let filters = if own.is_empty() {
            None
        } else {
            Some(resolve_filters(&own, analyzers, policy, true)?)
        };

        let mut groups = Vec::new();
        for spec in &cmd.group_by {
            match spec {
                //Grupe pec ta kada gregacija attiecigi ko jadara
                GroupBySpec::LinkedField(path) => {
                    let (link, field) = link_of(&mut links, path).ok_or_else(|| {
                        bad(format!(
                            "group_by '{path}': must start with a field that has $link"
                        ))
                    })?;
                    groups.push(PlannedLevel::LinkedLabel { link, field });
                }
                GroupBySpec::Level(GroupLevel::Histogram { field, interval }) => {
                    let xpath = policy
                        .field_by_path(field)
                        .filter(|f| f.kind.is_numeric() || f.kind.is_date())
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
                GroupBySpec::Level(GroupLevel::DateHistogram {
                    field,
                    interval,
                    timezone,
                }) => {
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
                    let timezone = time_zone_name.parse::<Tz>().map_err(|_timezone| {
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
                GroupBySpec::Level(GroupLevel::Segments(named_filters)) => {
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
                        if raw_filters
                            .keys()
                            .any(|path| link_of(&mut links, path).is_some())
                        {
                            return Err(bad(format!(
                                "group_by segments: '{segment_name}' filters through a link, not supported yet"
                            )));
                        }
                        segments.push((
                            segment_name.clone(),
                            resolve_filters(&raw_filters, analyzers, policy, true)?,
                        ));
                    }
                    groups.push(PlannedLevel::Segments { segments });
                }
                GroupBySpec::Level(GroupLevel::Range { field, ranges }) => {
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
                // GroupBySpec::Level(GroupLevel::Terms { field, size }) =>{

                // }
                GroupBySpec::Level(_) => {
                    return Err(bad("group_by: this kind is not supported yet".to_owned()));
                }
            }
        }
        let mut measures = Vec::new();
        for (name, spec) in &cmd.measures {
            let xpath = match spec {
                MeasureSpec::Count(fields) if fields == "*" => None,
                MeasureSpec::Count(field) | MeasureSpec::Sum(field) | MeasureSpec::Avg(field) => {
                    Some(
                        policy
                            .field_by_path(field)
                            .filter(|policy| policy.kind.is_numeric() || policy.kind.is_date())
                            .ok_or_else(|| {
                                bad(format!("measure '{name}': '{field}' is not a number field"))
                            })?
                            .xpath(policy),
                    )
                }
            };
            measures.push((spec.clone(), xpath));
        }
        let group_by = cmd
            .group_by
            .iter()
            .map(|spec| match spec {
                GroupBySpec::LinkedField(path) => path.clone(),
                GroupBySpec::Level(
                    GroupLevel::Histogram { field, .. } | GroupLevel::DateHistogram { field, .. },
                ) => field.clone(),
                GroupBySpec::Level(GroupLevel::Segments(_)) => "segment".to_owned(),
                GroupBySpec::Level(_) => String::new(),
            })
            .collect();
        Ok(Self {
            filters,
            links,
            groups,
            measures,
            group_by,
            names: cmd.measures.keys().cloned().collect(),
        })
    }
}
fn range_label(from: Option<f64>, to: Option<f64>) -> String {
    let side = |limit: Option<f64>| limit.map_or_else(|| "*".to_owned(), |number| number.to_string());
    format!("{}-{}", side(from), side(to))
}