use chrono::{DateTime, Datelike, NaiveDate};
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
    let date_of_day = |days_since_epoch: i64| {
        i32::try_from(days_since_epoch)
            .ok()
            .and_then(|days| NaiveDate::from_num_days_from_ce_opt(days + UNIX_EPOCH_DAYS_FROM_CE))
            .map_or_else(
                || bucket_index.to_string(),
                |date| date.format("%Y-%m-%d").to_string(),
            )
    };
    match unit {
        CalendarUnit::Day => date_of_day(bucket_index),
        CalendarUnit::Week => date_of_day(bucket_index * 7 - DAYS_FROM_MONDAY_TO_EPOCH),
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
