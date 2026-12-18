//! Calendar values shared by catalog writes and planner reads.
use std::collections::BTreeMap;

use jiff::{
    ToSpan,
    civil::{Date, Time, Weekday},
    tz::TimeZone,
};

type MonthDay = (i8, i8);

pub(crate) enum RuleDates {
    Once {
        start: Date,
        end: Option<Date>,
    },
    Annual {
        start: MonthDay,
        end: Option<MonthDay>,
    },
    Easter {
        days_before: i64,
    },
    FirstSundayOfMay,
}

const CALCULATED: [(&str, RuleDates); 3] = [
    ("easter", RuleDates::Easter { days_before: 0 }),
    ("carnival", RuleDates::Easter { days_before: 47 }),
    ("first_sunday_of_may", RuleDates::FirstSundayOfMay),
];

impl RuleDates {
    pub(crate) fn parse(
        kind: &str,
        start: Option<&str>,
        end: Option<&str>,
    ) -> Result<Self, String> {
        let annual = match kind {
            "once" => false,
            "annual" => true,
            _ => {
                let (_, dates) = CALCULATED
                    .into_iter()
                    .find(|(name, _)| *name == kind)
                    .ok_or("Choose a valid date type")?;
                if start.is_some() || end.is_some() {
                    return Err("This date is calculated automatically".into());
                }
                return Ok(dates);
            }
        };
        let start = parse_date(start.ok_or("Enter a start date")?, annual, "start")?;
        let end = end
            .map(|value| parse_date(value, annual, "end"))
            .transpose()?;
        if annual {
            let month_day = |date: Date| (date.month(), date.day());
            return Ok(Self::Annual {
                start: month_day(start),
                end: end.map(month_day),
            });
        }
        if end.is_some_and(|end| end < start) {
            return Err("End date must be on or after the start date".into());
        }
        Ok(Self::Once { start, end })
    }

    pub(crate) fn storage_dates(&self) -> (Option<String>, Option<String>) {
        match *self {
            Self::Once { start, end } => (Some(start.to_string()), end.map(|end| end.to_string())),
            Self::Annual { start, end } => {
                let format = |(month, day)| format!("{month:02}-{day:02}");
                (Some(format(start)), end.map(format))
            }
            Self::Easter { .. } | Self::FirstSundayOfMay => (None, None),
        }
    }

    pub(crate) fn anchor(&self, date: Date) -> Option<Date> {
        match *self {
            Self::Once { start, end } => {
                (start <= date && date <= end.unwrap_or(start)).then_some(start)
            }
            Self::Annual { start, end } => {
                let end = end.unwrap_or(start);
                [date.year(), date.year() - 1].into_iter().find_map(|year| {
                    let a = Date::new(year, start.0, start.1).ok()?;
                    let b = Date::new(year + i16::from(end < start), end.0, end.1).ok()?;
                    (a <= date && date <= b).then_some(a)
                })
            }
            Self::Easter { .. } | Self::FirstSundayOfMay => self
                .calculated_in(date.year())
                .filter(|&event| date == event),
        }
    }

    fn calculated_in(&self, year: i16) -> Option<Date> {
        match *self {
            Self::Easter { days_before } => easter(year)?.checked_sub(days_before.days()).ok(),
            Self::FirstSundayOfMay => Date::new(year, 5, 1)
                .ok()?
                .nth_weekday_of_month(1, Weekday::Sunday)
                .ok(),
            Self::Once { .. } | Self::Annual { .. } => None,
        }
    }
}

pub(crate) fn calculated_dates(year: i16) -> BTreeMap<&'static str, Vec<String>> {
    // These three local calendar years cover the planner's 730-day search.
    CALCULATED
        .into_iter()
        .map(|(name, dates)| {
            let events = (year..=year + 2)
                .filter_map(|year| dates.calculated_in(year))
                .map(|date| date.to_string())
                .collect();
            (name, events)
        })
        .collect()
}

pub(crate) fn parse_timezone(name: &str) -> Result<TimeZone, &'static str> {
    TimeZone::get(name).map_err(|_| "Choose a valid IANA timezone, e.g. Europe/Lisbon")
}

#[derive(Clone, Copy)]
pub(crate) enum Cadence {
    Days(i64),
    Hours(i64),
}

impl Cadence {
    pub(crate) fn parse(
        interval: Option<i64>,
        unit: &str,
        time_count: usize,
    ) -> Result<Option<Self>, &'static str> {
        match (unit, interval) {
            ("days", None) => Ok(None), // Special date inherits the household interval.
            ("days", Some(days @ 1..=365)) => Ok(Some(Self::Days(days))),
            ("days", _) => Err("Refresh every 1 to 365 days"),
            ("hours", Some(hours @ 1..=24)) if time_count == 1 => Ok(Some(Self::Hours(hours))),
            ("hours", Some(1..=24)) => Err("Enter one local start time for an hourly schedule"),
            ("hours", _) => Err("Refresh every 1 to 24 hours"),
            _ => Err("Choose days or hours for the refresh interval"),
        }
    }
}

pub(crate) fn parse_times(times: &[impl AsRef<str>]) -> Result<Vec<Time>, &'static str> {
    if times.is_empty() {
        return Err("Enter at least one refresh time");
    }
    times
        .iter()
        .map(|time| {
            let time = time.as_ref();
            Time::strptime("%H:%M", time)
                .ok()
                .filter(|parsed| time.len() == 5 && parsed.strftime("%H:%M").to_string() == time)
                .ok_or("Refresh times must be valid 24-hour times in HH:MM format")
        })
        .collect()
}

pub(crate) fn parse_date(value: &str, annual: bool, field: &str) -> Result<Date, String> {
    let full = if annual && value.len() == 5 {
        format!("2000-{value}") // Validate against a leap year so 02-29 can recur.
    } else {
        value.to_owned()
    };
    Date::strptime("%F", &full)
        .ok()
        .filter(|date| full.len() == 10 && !full.starts_with("0000") && date.to_string() == full)
        .ok_or_else(|| {
            format!(
                "Enter a valid {field} date ({})",
                if annual {
                    "MM-DD or YYYY-MM-DD"
                } else {
                    "YYYY-MM-DD"
                }
            )
        })
}

/// Gregorian computus (Meeus/Jones/Butcher).
fn easter(year: i16) -> Option<Date> {
    let a = year % 19;
    let b = year / 100;
    let c = year % 100;
    let d = (19 * a + b - b / 4 - (b - (b + 8) / 25 + 1) / 3 + 15) % 30;
    let e = (32 + 2 * (b % 4) + 2 * (c / 4) - d - c % 4) % 7;
    let f = d + e - 7 * ((a + 11 * d + 22 * e) / 451) + 114;
    Date::new(
        year,
        (f / 31).try_into().ok()?,
        (f % 31 + 1).try_into().ok()?,
    )
    .ok()
}
