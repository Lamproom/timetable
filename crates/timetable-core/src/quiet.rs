//! Parsing and formatting quiet durations and deadlines (`--for`, `--until`).
//! Pure functions over wall-clock time and an IANA zone.

use crate::expand::{local_date, local_instant, midnight};
use chrono::{DateTime, Datelike, Days, NaiveDate, NaiveDateTime, NaiveTime, Utc, Weekday};
use chrono_tz::Tz;

/// Longest manual quiet span allowed (366 days).
const MAX_SECS: i64 = 366 * 86400;

/// Parses a duration such as `30m`, `2h`, `3d`, `1w`, or `1h30m`
/// (case-insensitive) and returns the Unix timestamp `now + secs`.
pub fn parse_for(spec: &str, now: i64) -> Result<i64, String> {
    let s = spec.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Err("duration is empty (try 30m, 2h, 3d, 1w or 1h30m)".into());
    }
    let mut total: i64 = 0;
    let mut num = String::new();
    let mut saw_part = false;
    for c in s.chars() {
        if c.is_ascii_whitespace() {
            if !num.is_empty() {
                return Err(format!("missing unit in duration `{spec}`"));
            }
            continue;
        }
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        if num.is_empty() {
            return Err(format!(
                "bad duration `{spec}` (try 30m, 2h, 3d, 1w or 1h30m)"
            ));
        }
        let n: i64 = num
            .parse()
            .map_err(|_| format!("duration `{spec}` is too large"))?;
        num.clear();
        let unit: i64 = match c {
            'm' => 60,
            'h' => 3600,
            'd' => 86400,
            'w' => 7 * 86400,
            _ => {
                return Err(format!(
                    "unknown unit `{c}` in duration `{spec}` (use m, h, d or w)"
                ))
            }
        };
        let part = n
            .checked_mul(unit)
            .ok_or_else(|| format!("duration `{spec}` is too large"))?;
        total = total
            .checked_add(part)
            .ok_or_else(|| format!("duration `{spec}` is too large"))?;
        saw_part = true;
    }
    if !num.is_empty() || !saw_part {
        return Err(format!(
            "bad duration `{spec}` (try 30m, 2h, 3d, 1w or 1h30m)"
        ));
    }
    if total <= 0 {
        return Err("duration must be greater than zero".into());
    }
    if total > MAX_SECS {
        return Err("duration must be at most 366 days".into());
    }
    now.checked_add(total)
        .ok_or_else(|| format!("duration `{spec}` is out of range"))
}

/// Local midnight starting `today + 1`.
pub fn next_midnight(now: i64, zone: Tz) -> i64 {
    let today = local_date(now, zone);
    let tomorrow = today.checked_add_days(Days::new(1)).unwrap_or(today);
    midnight(tomorrow, zone)
}

/// The next Monday strictly after `today` (1 to 7 days ahead).
pub fn next_monday(today: NaiveDate) -> NaiveDate {
    let ahead = match Weekday::Mon.days_since(today.weekday()) {
        0 => 7,
        d => d as u64,
    };
    today.checked_add_days(Days::new(ahead)).unwrap_or(today)
}

fn parse_weekday(s: &str) -> Option<Weekday> {
    match s {
        "mon" | "monday" => Some(Weekday::Mon),
        "tue" | "tues" | "tuesday" => Some(Weekday::Tue),
        "wed" | "wednesday" => Some(Weekday::Wed),
        "thu" | "thur" | "thurs" | "thursday" => Some(Weekday::Thu),
        "fri" | "friday" => Some(Weekday::Fri),
        "sat" | "saturday" => Some(Weekday::Sat),
        "sun" | "sunday" => Some(Weekday::Sun),
        _ => None,
    }
}

/// Parses a deadline such as `today`, `eod`, `tomorrow`, a weekday name,
/// `HH:MM`, `YYYY-MM-DD`, `YYYY-MM-DD HH:MM`, or `YYYY-MM-DDTHH:MM` in `zone`.
pub fn parse_until(spec: &str, now: i64, zone: Tz) -> Result<i64, String> {
    let raw = spec.trim();
    let lower = raw.to_ascii_lowercase();
    let today = local_date(now, zone);
    let until = match lower.as_str() {
        "today" | "eod" | "tomorrow" => next_midnight(now, zone),
        _ => {
            if let Some(wd) = parse_weekday(&lower) {
                let ahead = match wd.days_since(today.weekday()) {
                    0 => 7,
                    d => d as u64,
                };
                let target = today.checked_add_days(Days::new(ahead)).unwrap_or(today);
                midnight(target, zone)
            } else if let Ok(t) = NaiveTime::parse_from_str(raw, "%H:%M") {
                let candidate = local_instant(today.and_time(t), zone);
                if candidate > now {
                    candidate
                } else {
                    let tomorrow = today.checked_add_days(Days::new(1)).unwrap_or(today);
                    local_instant(tomorrow.and_time(t), zone)
                }
            } else if let Ok(d) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
                midnight(d, zone)
            } else if let Ok(dt) = NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M")
                .or_else(|_| NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M"))
            {
                local_instant(dt, zone)
            } else {
                return Err(format!(
                    "cannot understand `{raw}` (try today, tomorrow, mon, 17:00, 2027-01-04 or 2027-01-04 09:00)"
                ));
            }
        }
    };
    if until <= now {
        return Err(format!("`{raw}` is already in the past"));
    }
    if until - now > MAX_SECS {
        return Err("quiet deadline must be within 366 days".into());
    }
    Ok(until)
}

/// Formats a deadline relative to `now` in `zone`, e.g. `until 17:00`,
/// `until tomorrow`, or `until Mon Jan 4`.
pub fn format_until(until: i64, now: i64, zone: Tz) -> String {
    let dt = DateTime::<Utc>::from_timestamp(until, 0)
        .unwrap_or_default()
        .with_timezone(&zone);
    let today = local_date(now, zone);
    let tomorrow = today.checked_add_days(Days::new(1)).unwrap_or(today);
    let target = dt.date_naive();
    let is_midnight = dt.time() == NaiveTime::MIN;
    let far = (until - now) > 180 * 86400;
    if target == today {
        format!("until {}", dt.format("%H:%M"))
    } else if target == tomorrow && is_midnight {
        "until tomorrow".into()
    } else if is_midnight {
        if far {
            format!("until {}", dt.format("%a %b %-d %Y"))
        } else {
            format!("until {}", dt.format("%a %b %-d"))
        }
    } else if far {
        format!("until {}", dt.format("%a %b %-d %Y %H:%M"))
    } else {
        format!("until {}", dt.format("%a %b %-d %H:%M"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono_tz::America::Chicago;

    fn at(s: &str) -> i64 {
        local_instant(
            NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap(),
            Chicago,
        )
    }

    #[test]
    fn parses_durations() {
        let now = at("2026-12-21 10:00");
        assert_eq!(parse_for("30m", now).unwrap(), now + 1800);
        assert_eq!(parse_for("2H", now).unwrap(), now + 7200);
        assert_eq!(parse_for("1h30m", now).unwrap(), now + 5400);
        assert_eq!(parse_for("2d 12h", now).unwrap(), now + (2 * 86400 + 43200));
        assert_eq!(parse_for("1w", now).unwrap(), now + 7 * 86400);
        for bad in ["", "0m", "2", "h", "5x", "400d", "-2h", "1h 2"] {
            assert!(parse_for(bad, now).is_err(), "{bad}");
        }
    }

    #[test]
    fn parses_deadlines_and_weekdays() {
        // 2026-12-21 is a Monday.
        let now = at("2026-12-21 10:00");
        assert_eq!(
            parse_until("today", now, Chicago).unwrap(),
            at("2026-12-22 00:00")
        );
        assert_eq!(
            parse_until("eod", now, Chicago).unwrap(),
            at("2026-12-22 00:00")
        );
        assert_eq!(
            parse_until("tomorrow", now, Chicago).unwrap(),
            at("2026-12-22 00:00")
        );
        assert_eq!(
            parse_until("mon", now, Chicago).unwrap(),
            at("2026-12-28 00:00")
        );
        assert_eq!(
            parse_until("Wednesday", now, Chicago).unwrap(),
            at("2026-12-23 00:00")
        );
        assert_eq!(
            parse_until("17:00", now, Chicago).unwrap(),
            at("2026-12-21 17:00")
        );
        assert_eq!(
            parse_until("09:00", now, Chicago).unwrap(),
            at("2026-12-22 09:00")
        );
        assert_eq!(
            parse_until("2027-01-04", now, Chicago).unwrap(),
            at("2027-01-04 00:00")
        );
        assert_eq!(
            parse_until("2027-01-04 09:30", now, Chicago).unwrap(),
            at("2027-01-04 09:30")
        );
        assert_eq!(
            parse_until("2027-01-04T09:30", now, Chicago).unwrap(),
            at("2027-01-04 09:30")
        );
        assert!(parse_until("2026-12-21", now, Chicago).is_err());
        assert!(parse_until("2026-12-21 09:00", now, Chicago).is_err());
        assert!(parse_until("2028-02-01", now, Chicago).is_err());
        assert!(parse_until("someday", now, Chicago).is_err());
    }

    #[test]
    fn next_monday_always_advances() {
        let mon = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        let tue = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let sun = NaiveDate::from_ymd_opt(2026, 12, 27).unwrap();
        assert_eq!(
            next_monday(mon),
            NaiveDate::from_ymd_opt(2026, 12, 28).unwrap()
        );
        assert_eq!(
            next_monday(tue),
            NaiveDate::from_ymd_opt(2026, 12, 28).unwrap()
        );
        assert_eq!(
            next_monday(sun),
            NaiveDate::from_ymd_opt(2026, 12, 28).unwrap()
        );
        assert_eq!(next_monday(mon).weekday(), Weekday::Mon);
    }

    #[test]
    fn formats_deadlines() {
        let now = at("2026-12-21 10:00");
        assert_eq!(
            format_until(at("2026-12-21 17:00"), now, Chicago),
            "until 17:00"
        );
        assert_eq!(
            format_until(at("2026-12-22 00:00"), now, Chicago),
            "until tomorrow"
        );
        assert_eq!(
            format_until(at("2027-01-04 00:00"), now, Chicago),
            "until Mon Jan 4"
        );
        assert_eq!(
            format_until(at("2027-01-04 09:30"), now, Chicago),
            "until Mon Jan 4 09:30"
        );
        assert_eq!(
            format_until(at("2027-08-01 00:00"), now, Chicago),
            "until Sun Aug 1 2027"
        );
        assert_eq!(
            format_until(at("2027-08-01 12:00"), now, Chicago),
            "until Sun Aug 1 2027 12:00"
        );
    }

    #[test]
    fn dst_midnight_uses_zone() {
        // Spring forward in Chicago is 2026-03-08; next_midnight still lands on 00:00 local.
        let now = at("2026-03-07 12:00");
        assert_eq!(next_midnight(now, Chicago), at("2026-03-08 00:00"));
        assert_eq!(
            parse_until("2026-03-09", now, Chicago).unwrap(),
            at("2026-03-09 00:00")
        );
    }
}
