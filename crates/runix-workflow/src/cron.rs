//! The schedules of `trigger: cron:`, in the five fields of cron, in UTC: minute (0–59),
//! hour (0–23), day of the month (1–31), month (1–12 or `jan`–`dec`), day of the week
//! (0–7 or `sun`–`sat`, 0 and 7 both Sunday). Each field is `*`, a value, a range
//! (`1-5`), a step (`*/15`, `0-30/10`, `5/10`) or a list of them (`1,15,30`). As in
//! cron, when the day of the month and the day of the week are both restricted, a day
//! that matches either is one. `@hourly`, `@daily` (`@midnight`), `@weekly`, `@monthly`
//! and `@yearly` (`@annually`) are the usual shorthands.

use std::fmt;

/// A schedule: the minutes it starts at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schedule {
    minutes: u64,
    hours: u32,
    days: u32,
    months: u16,
    weekdays: u8,
    any_day: bool,
    any_weekday: bool,
}

/// A minute of the calendar, in UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Minute {
    pub year: i64,
    /// 1–12.
    pub month: u32,
    /// 1–31.
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    /// 0 (Sunday) – 6.
    pub weekday: u32,
}

impl Minute {
    /// The minute of `seconds` since 1970.
    pub fn of(seconds: u64) -> Minute {
        let (days, secs) = (seconds / 86_400, seconds % 86_400);
        // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
        let z = days as i64 + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        Minute {
            year: yoe + era * 400 + i64::from(month <= 2),
            month,
            day,
            hour: (secs / 3600) as u32,
            minute: (secs % 3600 / 60) as u32,
            // 1970-01-01 was a Thursday.
            weekday: ((days + 4) % 7) as u32,
        }
    }
}

impl fmt::Display for Minute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02}T{:02}:{:02}:00Z",
            self.year, self.month, self.day, self.hour, self.minute
        )
    }
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// The values of one field, as bits; whether it is `*`.
fn field(text: &str, low: u32, high: u32, names: &[&str]) -> Result<(u64, bool), String> {
    let value = |v: &str| -> Result<u32, String> {
        let lower = v.to_ascii_lowercase();
        if let Some(i) = names.iter().position(|n| *n == lower) {
            return Ok(low + i as u32);
        }
        let n: u32 = v.parse().map_err(|_| format!("`{v}` is not a number"))?;
        if n < low || n > high {
            return Err(format!("{n} is not within {low}-{high}"));
        }
        Ok(n)
    };
    let mut bits = 0u64;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => {
                let step: u32 = step
                    .parse()
                    .map_err(|_| format!("the step `{step}` is not a number"))?;
                if step == 0 {
                    return Err("a step of 0".into());
                }
                (range, step)
            }
            None => (part, 1),
        };
        let (from, to) = if range == "*" {
            (low, high)
        } else if let Some((a, b)) = range.split_once('-') {
            let (a, b) = (value(a)?, value(b)?);
            if a > b {
                return Err(format!("the range `{range}` goes backwards"));
            }
            (a, b)
        } else {
            let a = value(range)?;
            // `5/10`: from 5, every 10, to the end.
            (a, if part.contains('/') { high } else { a })
        };
        let mut n = from;
        while n <= to {
            bits |= 1 << n;
            n += step;
        }
    }
    Ok((bits, text == "*"))
}

impl Schedule {
    /// The schedule of a cron expression, or why it is not one.
    pub fn parse(text: &str) -> Result<Schedule, String> {
        let expanded = match text.trim() {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            "@yearly" | "@annually" => "0 0 1 1 *",
            other => other,
        };
        let fields: Vec<&str> = expanded.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields[..] else {
            return Err(format!(
                "`{text}`: 5 fields (minute hour day month weekday), not {}",
                fields.len()
            ));
        };
        let explain = |name: &str, e: String| format!("`{text}`: {name}: {e}");
        let (minutes, _) = field(minute, 0, 59, &[]).map_err(|e| explain("minute", e))?;
        let (hours, _) = field(hour, 0, 23, &[]).map_err(|e| explain("hour", e))?;
        let (days, any_day) = field(day, 1, 31, &[]).map_err(|e| explain("day", e))?;
        let (months, _) = field(month, 1, 12, &MONTHS).map_err(|e| explain("month", e))?;
        let (weekdays, any_weekday) =
            field(weekday, 0, 7, &WEEKDAYS).map_err(|e| explain("weekday", e))?;
        // 7 is Sunday too.
        let weekdays = (weekdays | (weekdays >> 7)) & 0x7f;
        Ok(Schedule {
            minutes,
            hours: hours as u32,
            days: days as u32,
            months: months as u16,
            weekdays: weekdays as u8,
            any_day,
            any_weekday,
        })
    }

    /// It starts at this minute.
    pub fn matches(&self, at: &Minute) -> bool {
        self.minutes & (1 << at.minute) != 0
            && self.hours & (1 << at.hour) != 0
            && self.months & (1 << at.month) != 0
            && self.day_matches(at)
    }

    /// The first minute after `seconds` (since 1970) it starts at, within five years;
    /// as seconds since 1970.
    pub fn next_after(&self, seconds: u64) -> Option<u64> {
        let mut at = seconds / 60 * 60 + 60;
        let until = at + 5 * 366 * 86_400;
        while at < until {
            let m = Minute::of(at);
            if self.months & (1 << m.month) == 0 {
                // To the first day of the next month.
                at += u64::from(days_in(m.year, m.month) - m.day + 1) * 86_400
                    - u64::from(m.hour) * 3600
                    - u64::from(m.minute) * 60;
                continue;
            }
            if !self.day_matches(&m) {
                at += 86_400 - u64::from(m.hour) * 3600 - u64::from(m.minute) * 60;
                continue;
            }
            if self.hours & (1 << m.hour) == 0 {
                at += 3600 - u64::from(m.minute) * 60;
                continue;
            }
            if self.matches(&m) {
                return Some(at);
            }
            at += 60;
        }
        None
    }

    fn day_matches(&self, at: &Minute) -> bool {
        let day = self.days & (1 << at.day) != 0;
        let weekday = self.weekdays & (1 << at.weekday) != 0;
        match (self.any_day, self.any_weekday) {
            (false, false) => day || weekday,
            _ => day && weekday,
        }
    }
}

fn days_in(year: i64, month: u32) -> u32 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Seconds since 1970 of a UTC time.
    fn at(text: &str) -> u64 {
        // YYYY-MM-DDTHH:MM
        let n = |r: std::ops::Range<usize>| text[r].parse::<u64>().unwrap();
        let (y, mo, d, h, mi) = (n(0..4), n(5..7), n(8..10), n(11..13), n(14..16));
        let mut days = 0;
        for year in 1970..y {
            days += if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                366
            } else {
                365
            };
        }
        for month in 1..mo {
            days += u64::from(days_in(y as i64, month as u32));
        }
        days += d - 1;
        days * 86_400 + h * 3600 + mi * 60
    }

    #[test]
    fn a_minute_of_the_calendar() {
        let m = Minute::of(at("2026-12-08T09:05"));
        assert_eq!(
            (m.year, m.month, m.day, m.hour, m.minute),
            (2026, 12, 8, 9, 5)
        );
        assert_eq!(m.weekday, 2, "a Tuesday");
        assert_eq!(m.to_string(), "2026-12-08T09:05:00Z");
        assert_eq!(Minute::of(0).weekday, 4, "a Thursday");
        assert_eq!(Minute::of(at("2024-02-29T00:00")).day, 29);
    }

    #[test]
    fn schedules_start_at_their_minutes() {
        let s = |text: &str| Schedule::parse(text).unwrap();
        let m = |text: &str| Minute::of(at(text));
        assert!(s("* * * * *").matches(&m("2026-12-08T09:05")));
        assert!(s("0 3 * * *").matches(&m("2026-12-08T03:00")));
        assert!(!s("0 3 * * *").matches(&m("2026-12-08T03:01")));
        assert!(s("*/15 * * * *").matches(&m("2026-12-08T03:45")));
        assert!(!s("*/15 * * * *").matches(&m("2026-12-08T03:50")));
        assert!(s("5/20 * * * *").matches(&m("2026-12-08T03:45")));
        assert!(s("0 9-17/4 * * mon-fri").matches(&m("2026-12-08T13:00")));
        assert!(
            !s("0 9-17/4 * * mon-fri").matches(&m("2026-12-12T13:00")),
            "a Saturday"
        );
        assert!(
            s("0 0 * * 7").matches(&m("2026-12-13T00:00")),
            "7 is Sunday"
        );
        assert!(s("0 0 * * SUN").matches(&m("2026-12-13T00:00")));
        assert!(s("30 6 1,15 jan,jul *").matches(&m("2027-07-15T06:30")));
        assert!(!s("30 6 1,15 jan,jul *").matches(&m("2027-08-15T06:30")));
        // Day of the month and day of the week both set: either.
        assert!(
            s("0 0 13 * fri").matches(&m("2026-12-11T00:00")),
            "a Friday"
        );
        assert!(
            s("0 0 13 * fri").matches(&m("2026-12-13T00:00")),
            "the 13th"
        );
        assert!(!s("0 0 13 * fri").matches(&m("2026-12-12T00:00")));
        assert_eq!(s("@daily"), s("0 0 * * *"));
        assert_eq!(s("@weekly"), s("0 0 * * 0"));
    }

    #[test]
    fn the_next_minute_of_a_schedule() {
        let next = |text: &str, from: &str| {
            Schedule::parse(text)
                .unwrap()
                .next_after(at(from))
                .map(|s| Minute::of(s).to_string())
        };
        assert_eq!(
            next("0 3 * * *", "2026-12-08T09:05").unwrap(),
            "2026-12-09T03:00:00Z"
        );
        assert_eq!(
            next("* * * * *", "2026-12-08T09:05").unwrap(),
            "2026-12-08T09:06:00Z"
        );
        assert_eq!(
            next("@monthly", "2026-12-08T09:05").unwrap(),
            "2027-01-01T00:00:00Z"
        );
        assert_eq!(
            next("0 0 29 2 *", "2026-12-08T09:05").unwrap(),
            "2028-02-29T00:00:00Z"
        );
        assert_eq!(
            next("0 12 * * sat", "2026-12-08T09:05").unwrap(),
            "2026-12-12T12:00:00Z"
        );
        assert_eq!(next("0 0 31 2 *", "2026-12-08T09:05"), None, "never");
    }

    #[test]
    fn what_is_not_a_schedule_says_why() {
        for (text, why) in [
            ("* * * *", "5 fields"),
            ("60 * * * *", "minute: 60 is not within 0-59"),
            ("* 24 * * *", "hour"),
            ("* * 0 * *", "day: 0 is not within 1-31"),
            ("* * * 13 *", "month"),
            ("* * * * 8", "weekday"),
            ("*/0 * * * *", "a step of 0"),
            ("5-1 * * * *", "goes backwards"),
            ("x * * * *", "`x` is not a number"),
            ("@often", "5 fields"),
        ] {
            let e = Schedule::parse(text).unwrap_err();
            assert!(e.contains(why), "{text}: {e}");
        }
    }
}
