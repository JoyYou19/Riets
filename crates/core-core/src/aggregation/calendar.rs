use chrono::{DateTime, Datelike, Months, NaiveDate, NaiveDateTime, TimeDelta, TimeZone};
use chrono_tz::Tz;

/// Days from 0001-01-01 (chrono's day 1) to 1970-01-01.
const UNIX_EPOCH_DAYS_FROM_CE: i32 = 719_163;
/// 1970-01-01 was a Thursday; the Monday before it is 3 days earlier.
const DAYS_FROM_MONDAY_TO_EPOCH: i64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CalendarUnit {
    Day,
    Week,
    Month,
    Quarter,
    Year,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CalendarPeriod {
    Year,
    Quarter,
    Month,
}
impl CalendarUnit {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text {
            "day" => Some(Self::Day),
            "week" => Some(Self::Week),
            "month" => Some(Self::Month),
            "quarter" => Some(Self::Quarter),
            "year" => Some(Self::Year),
            _ => None,
        }
    }
    pub(crate) const fn to_json(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Quarter => "quarter",
            Self::Year => "year",
        }
    }
}

/// Which bucket a date falls into: consecutive buckets have consecutive indexes.
pub(crate) fn bucket_index(epoch_millis: i64, unit: CalendarUnit, time_zone: Tz) -> Option<i64> {
    let local_date = DateTime::from_timestamp_millis(epoch_millis)?
        .with_timezone(&time_zone)
        .date_naive();
    let year = i64::from(local_date.year());
    let month_index = i64::from(local_date.month0()); // 0..=11
    let days_since_epoch = i64::from(local_date.num_days_from_ce() - UNIX_EPOCH_DAYS_FROM_CE);
    Some(match unit {
        CalendarUnit::Day => days_since_epoch,
        CalendarUnit::Week => (days_since_epoch + DAYS_FROM_MONDAY_TO_EPOCH).div_euclid(7),
        CalendarUnit::Month => year * 12 + month_index,
        CalendarUnit::Quarter => year * 4 + month_index / 3,
        CalendarUnit::Year => year,
    })
}

/// The label of a bucket: "2025-03-14", "2025-03-10" (the week's Monday), "2025-03", "2025-Q1", "2025".
pub(crate) fn bucket_label(bucket_index: i64, unit: CalendarUnit) -> String {
    match unit {
        CalendarUnit::Day | CalendarUnit::Week => bucket_first_day(bucket_index, unit).map_or_else(
            || bucket_index.to_string(),
            |date| date.format("%Y-%m-%d").to_string(),
        ),
        CalendarUnit::Month => format!(
            "{:04}-{:02}",
            bucket_index.div_euclid(12),
            bucket_index.rem_euclid(12) + 1
        ),
        CalendarUnit::Quarter => format!(
            "{:04}-Q{}",
            bucket_index.div_euclid(4),
            bucket_index.rem_euclid(4) + 1
        ),
        CalendarUnit::Year => format!("{bucket_index:04}"),
    }
}
pub(crate) fn bucket_first_day(bucket_index: i64, unit: CalendarUnit) -> Option<NaiveDate> {
    let day_from_epoch = |days_since_epoch: i64| {
        NaiveDate::from_num_days_from_ce_opt(
            i32::try_from(days_since_epoch).ok()? + UNIX_EPOCH_DAYS_FROM_CE,
        )
    };
    let first_of_month = |month_number: i64| {
        NaiveDate::from_ymd_opt(
            i32::try_from(month_number.div_euclid(12)).ok()?,
            u32::try_from(month_number.rem_euclid(12)).ok()? + 1,
            1,
        )
    };
    match unit {
        CalendarUnit::Day => day_from_epoch(bucket_index),
        CalendarUnit::Week => day_from_epoch(bucket_index * 7 - DAYS_FROM_MONDAY_TO_EPOCH),
        CalendarUnit::Month => first_of_month(bucket_index),
        CalendarUnit::Quarter => first_of_month(bucket_index * 3),
        CalendarUnit::Year => first_of_month(bucket_index * 12),
    }
}
/// How far a time comparison moves a date: whole months (clamped at month ends) and days.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CalendarShift {
    pub(crate) months: i32,
    pub(crate) days: i64,
}

impl CalendarShift {
    pub(crate) const ONE_YEAR: Self = Self {
        months: 12,
        days: 0,
    };

    /// One bucket of `unit`: from a bucket to the one after it.
    pub(crate) const fn one_bucket(unit: CalendarUnit) -> Self {
        match unit {
            CalendarUnit::Day => Self { months: 0, days: 1 },
            CalendarUnit::Week => Self { months: 0, days: 7 },
            CalendarUnit::Month => Self { months: 1, days: 0 },
            CalendarUnit::Quarter => Self { months: 3, days: 0 },
            CalendarUnit::Year => Self {
                months: 12,
                days: 0,
            },
        }
    }

    pub(crate) const fn backwards(self) -> Self {
        Self {
            months: -self.months,
            days: -self.days,
        }
    }
}

/// A moment moved by `shift` in `time_zone`, keeping its local time of day. A day past the end
/// of the month lands on its last day: Mar 31 − 1 month is Feb 28 (29), Feb 29 + 1 year is Feb 28.
pub(crate) fn shifted(epoch_millis: i64, shift: CalendarShift, time_zone: Tz) -> Option<i64> {
    let local = DateTime::from_timestamp_millis(epoch_millis)?
        .with_timezone(&time_zone)
        .naive_local();
    let months = Months::new(shift.months.unsigned_abs());
    let moved_by_months = if shift.months >= 0 {
        local.checked_add_months(months)?
    } else {
        local.checked_sub_months(months)?
    };
    let moved = moved_by_months.checked_add_signed(TimeDelta::try_days(shift.days)?)?;
    local_epoch_millis(moved, time_zone)
}

/// Local time back to epoch milliseconds. A time a clock change skips (02:30 on the spring-forward
/// night) moves an hour on; a time that happens twice takes the first.
fn local_epoch_millis(local: NaiveDateTime, time_zone: Tz) -> Option<i64> {
    time_zone
        .from_local_datetime(&local)
        .earliest()
        .or_else(|| {
            time_zone
                .from_local_datetime(&(local + TimeDelta::hours(1)))
                .earliest()
        })
        .map(|moment| moment.timestamp_millis())
}
/// The date of a moment in `time_zone`.
pub(crate) fn local_date(epoch_millis: i64, time_zone: Tz) -> Option<NaiveDate> {
    Some(
        DateTime::from_timestamp_millis(epoch_millis)?
            .with_timezone(&time_zone)
            .date_naive(),
    )
}

/// Local midnight at the start of `date`, in epoch milliseconds.
pub(crate) fn local_midnight_millis(date: NaiveDate, time_zone: Tz) -> Option<i64> {
    local_epoch_millis(date.and_hms_opt(0, 0, 0)?, time_zone)
}

/// The year / quarter / month a date belongs to, as one number: consecutive periods have
/// consecutive numbers. Years and quarters start in `fiscal_year_start_month` (1 = January).
pub(crate) fn period_index(
    date: NaiveDate,
    period: CalendarPeriod,
    fiscal_year_start_month: u32,
) -> i64 {
    let month_number = i64::from(date.year()) * 12 + i64::from(date.month0());
    let fiscal_month_number = month_number - i64::from(fiscal_year_start_month - 1);
    match period {
        CalendarPeriod::Year => fiscal_month_number.div_euclid(12),
        CalendarPeriod::Quarter => fiscal_month_number.div_euclid(3),
        CalendarPeriod::Month => month_number,
    }
}

/// The first day of the period a date belongs to.
pub(crate) fn period_first_day(
    date: NaiveDate,
    period: CalendarPeriod,
    fiscal_year_start_month: u32,
) -> Option<NaiveDate> {
    let index = period_index(date, period, fiscal_year_start_month);
    let first_month_number = match period {
        CalendarPeriod::Year => index * 12 + i64::from(fiscal_year_start_month - 1),
        CalendarPeriod::Quarter => index * 3 + i64::from(fiscal_year_start_month - 1),
        CalendarPeriod::Month => index,
    };
    NaiveDate::from_ymd_opt(
        i32::try_from(first_month_number.div_euclid(12)).ok()?,
        u32::try_from(first_month_number.rem_euclid(12)).ok()? + 1,
        1,
    )
}
