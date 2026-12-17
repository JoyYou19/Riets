use chrono_tz::Tz;
use core_index::{
    numeric_values::{NumericBound, NumericRange, NumericValue},
    types::XPathId,
};
use core_query::ast::Query;

use crate::aggregation::{
    Dimensions,
    bucket_setup::BucketRule,
    calculate::{Calculation, CalculationRule, TimeContext},
    calendar::{self, CalendarPeriod, CalendarShift},
    plan::{AggregatePlan, Filters, PlannedLevel},
};

/// An extra round-2 scan a time function needs, as the request plans it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TimeScan {
    /// last year's documents, moved one year forward into this year's buckets
    LastYear { date_level: usize },
    /// the bucket before's documents, moved one bucket forward
    PreviousPeriod { date_level: usize },
    /// the documents from the start of the year (quarter, month) up to the date filter's start,
    /// moved up to the filter's start, so they land in the first bucket
    BeforeFilterStart {
        date_level: usize,
        period: CalendarPeriod,
        fiscal_year_start_month: u32,
    },
}

impl TimeScan {
    pub(crate) const fn date_level(self) -> usize {
        match self {
            Self::LastYear { date_level }
            | Self::PreviousPeriod { date_level }
            | Self::BeforeFilterStart { date_level, .. } => date_level,
        }
    }
}

/// Every extra scan the calculations need, each once.
pub(crate) fn planned_time_scans(calculations: &[Calculation]) -> Vec<TimeScan> {
    let mut time_scans = Vec::new();
    for calculation in calculations {
        let CalculationRule::InTimeContext {
            context,
            date_level,
            ..
        } = calculation.rule
        else {
            continue;
        };
        let time_scan = match context {
            TimeContext::SamePeriodLastYear => TimeScan::LastYear { date_level },
            TimeContext::PreviousPeriod => TimeScan::PreviousPeriod { date_level },
            TimeContext::ToDate {
                period,
                fiscal_year_start_month,
            } => TimeScan::BeforeFilterStart {
                date_level,
                period,
                fiscal_year_start_month,
            },
        };
        if !time_scans.contains(&time_scan) {
            time_scans.push(time_scan);
        }
    }
    time_scans
}

/// Where a scan moves each document's date before it gets its bucket.
#[derive(Clone, Copy, Debug)]
pub(crate) enum DateMove {
    /// forward by this much: last year → this year, the bucket before → this bucket
    Shift(CalendarShift),
    /// up to this moment at least: everything before the filter's start lands in the first bucket
    UpTo(i64),
}

impl DateMove {
    pub(crate) fn moved(self, epoch_millis: i64, time_zone: Tz) -> Option<i64> {
        match self {
            Self::Shift(shift) => calendar::shifted(epoch_millis, shift, time_zone),
            Self::UpTo(moment) => Some(epoch_millis.max(moment)),
        }
    }
}

/// How one extra scan reads documents. Worked out after round 1, when the buckets are known.
pub struct TimeScanSetup {
    pub(crate) time_scan: TimeScan,
    /// the request's filters, its date filter moved or replaced
    pub(crate) filters: Option<Filters>,
    pub(crate) date_move: DateMove,
    /// a document whose moved date is in none of the buckets: true = left out entirely
    /// (no date filter says which documents the totals cover), false = only out of the groups
    pub(crate) skip_outside_buckets: bool,
}

/// One setup per `plan.time_scans`; None where the scan has nothing to read.
pub(crate) fn scan_setups(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
) -> Vec<Option<TimeScanSetup>> {
    plan.time_scans
        .iter()
        .map(|&time_scan| scan_setup(plan, dimensions, time_scan))
        .collect()
}

fn scan_setup(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    time_scan: TimeScan,
) -> Option<TimeScanSetup> {
    let date_level = time_scan.date_level();
    let field = match plan.groups.get(date_level)? {
        PlannedLevel::DateHistogram { field, .. }
        | PlannedLevel::AutoDateHistogram { field, .. } => *field,
        _ => return None,
    };
    // no document had a date: there are no buckets to compare
    let BucketRule::DateHistogram { unit, timezone, .. } = dimensions.lookups.get(date_level)?
    else {
        return None;
    };
    let date_filter = date_filter_of(plan.filters.as_ref(), field);
    match time_scan {
        TimeScan::LastYear { .. } | TimeScan::PreviousPeriod { .. } => {
            let shift = match time_scan {
                TimeScan::LastYear { .. } => CalendarShift::ONE_YEAR,
                _ => CalendarShift::one_bucket(*unit),
            };
            let filters = match date_filter {
                Some(_) => Some(with_date_filter_moved(
                    plan.filters.as_ref()?,
                    field,
                    shift.backwards(),
                    *timezone,
                )?),
                None => plan.filters.clone(),
            };
            Some(TimeScanSetup {
                time_scan,
                filters,
                date_move: DateMove::Shift(shift),
                skip_outside_buckets: date_filter.is_none(),
            })
        }
        TimeScan::BeforeFilterStart {
            period,
            fiscal_year_start_month,
            ..
        } => {
            // without a date filter every document of the year is already in the buckets
            let filter_start = date_filter_start(date_filter?)?;
            let NumericValue::Int(filter_start_millis) = filter_start.value else {
                return None;
            };
            let start_date = calendar::local_date(filter_start_millis, *timezone)?;
            let period_start_millis = calendar::local_midnight_millis(
                calendar::period_first_day(start_date, period, fiscal_year_start_month)?,
                *timezone,
            )?;
            if period_start_millis >= filter_start_millis {
                return None; // the filter starts on the period's first day: nothing before it
            }
            let before_start = NumericRange {
                lo: Some(NumericBound {
                    value: NumericValue::Int(period_start_millis),
                    inclusive: true,
                }),
                hi: Some(NumericBound {
                    value: filter_start.value,
                    inclusive: !filter_start.inclusive,
                }),
            };
            Some(TimeScanSetup {
                time_scan,
                filters: Some(with_date_filter_replaced(
                    plan.filters.as_ref()?,
                    field,
                    &before_start,
                )),
                date_move: DateMove::UpTo(filter_start_millis),
                skip_outside_buckets: false,
            })
        }
    }
}

/// The request's filter on the date field, if it has one.
fn date_filter_of(filters: Option<&Filters>, field: XPathId) -> Option<&Query> {
    filters?
        .values()
        .find(|field_query| field_query.ctx.xpath == field)
        .map(|field_query| &field_query.query)
}

/// Where a date filter starts: the latest lower bound of its ranges. None for Or / Not.
fn date_filter_start(query: &Query) -> Option<NumericBound> {
    match query {
        Query::Range(range) => range.lo,
        Query::And(parts) => parts
            .iter()
            .filter_map(date_filter_start)
            .max_by(|left, right| left.value.cmp(&right.value)),
        _ => None,
    }
}

fn with_date_filter_moved(
    filters: &Filters,
    field: XPathId,
    shift: CalendarShift,
    time_zone: Tz,
) -> Option<Filters> {
    let mut moved_filters = filters.clone();
    for field_query in moved_filters.values_mut() {
        if field_query.ctx.xpath == field {
            field_query.query = shifted_query(&field_query.query, shift, time_zone)?;
        }
    }
    Some(moved_filters)
}

fn with_date_filter_replaced(filters: &Filters, field: XPathId, range: &NumericRange) -> Filters {
    let mut replaced_filters = filters.clone();
    for field_query in replaced_filters.values_mut() {
        if field_query.ctx.xpath == field {
            field_query.query = Query::Range(*range);
        }
    }
    replaced_filters
}

/// The query with every date bound moved by `shift`. None when a bound can't move.
fn shifted_query(query: &Query, shift: CalendarShift, time_zone: Tz) -> Option<Query> {
    let shifted_bound = |bound: Option<NumericBound>| -> Option<Option<NumericBound>> {
        match bound {
            Some(NumericBound {
                value: NumericValue::Int(millis),
                inclusive,
            }) => Some(Some(NumericBound {
                value: NumericValue::Int(calendar::shifted(millis, shift, time_zone)?),
                inclusive,
            })),
            other => Some(other),
        }
    };
    let shifted_parts = |parts: &[Query]| -> Option<Vec<Query>> {
        parts
            .iter()
            .map(|part| shifted_query(part, shift, time_zone))
            .collect()
    };
    Some(match query {
        Query::Range(range) => Query::Range(NumericRange {
            lo: shifted_bound(range.lo)?,
            hi: shifted_bound(range.hi)?,
        }),
        Query::And(parts) => Query::And(shifted_parts(parts)?),
        Query::Or(parts) => Query::Or(shifted_parts(parts)?),
        Query::Not(inner) => Query::Not(Box::new(shifted_query(inner, shift, time_zone)?)),
        other => other.clone(),
    })
}
