//! The bar's line, for Gantry and waybar: what is next, then the clock. The first class is the
//! state (`free`, `next`, `soon`, `now`, `in`, `own`, `focus`, `quiet`,
//! `offline`); `away` joins `quiet` when triggered by a `calendar.away`
//! event, `pulse` joins `now` for an animation, `stale` means the calendar
//! has not been read for a while and the agenda may be out of date, and
//! `config-error` that the config file cannot be read.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use timetable_core::agenda::{self, QuietReason, State};
use timetable_core::config::Config;
use timetable_core::expand::local_date;
use timetable_core::links;
use timetable_core::model::{Event, Quiet, Snapshot, Source};
use timetable_core::protocol::{BarLine, Strip};
use timetable_core::quiet;
use timetable_core::text::{ago, countdown, ellipsize, escape, minutes};

/// The agenda is stale after this many missed refreshes (and at least 15
/// minutes).
const STALE_REFRESHES: i64 = 3;

pub fn local(t: i64, zone: Tz) -> DateTime<Tz> {
    DateTime::<Utc>::from_timestamp(t, 0)
        .unwrap_or_default()
        .with_timezone(&zone)
}

pub fn hhmm(t: i64, zone: Tz) -> String {
    local(t, zone).format("%H:%M").to_string()
}

/// The clock in `clock.format`. The config refuses formats chrono does not
/// know; should one get here anyway, the clock shows in the default one.
fn clock(now: i64, cfg: &Config) -> String {
    use std::fmt::Write;
    let t = local(now, cfg.local_zone());
    let mut out = String::new();
    if write!(out, "{}", t.format(&cfg.clock.format)).is_err() {
        out = t.format(&Config::default().clock.format).to_string();
    }
    // One line: waybar reads a line at a time, and a break would widen it.
    escape(&out.replace(char::is_control, " "))
}

/// Reads that work may be this far apart while nothing is near (the daemon's
/// `read_every`), with a missed one allowed for.
const IDLE_LIMIT: i64 = 45 * 60;

/// Whether the agenda is older than a few refreshes. While reads work, the
/// daemon may be waiting longer on purpose.
pub fn stale(s: &Snapshot, cfg: &Config, now: i64) -> bool {
    let least = if s.error.is_some() {
        15 * 60
    } else {
        IDLE_LIMIT
    };
    let limit = (cfg.calendar.refresh as i64 * 60 * STALE_REFRESHES).max(least);
    s.source != Source::None && s.fetched_at.is_some_and(|f| now - f as i64 > limit)
}

fn with_icon(icon: &str, text: &str) -> String {
    if icon.is_empty() {
        text.to_string()
    } else {
        format!("{icon} {text}")
    }
}

fn title(e: &Event, cfg: &Config) -> String {
    escape(&ellipsize(e.title_or_default(), cfg.bar.max_chars))
}

/// The status the bar shows.
pub fn status(s: &Snapshot, cfg: &Config, now: i64) -> agenda::Status {
    agenda::status(
        &s.events,
        now,
        s.focus.as_ref(),
        &s.joined,
        s.quiet,
        s.has_calendar(),
        s.source != Source::None,
        cfg,
        cfg.local_zone(),
    )
}

pub fn line(s: &Snapshot, cfg: &Config, now: i64) -> BarLine {
    let zone = cfg.local_zone();
    let st = status(s, cfg, now);
    let b = &cfg.bar;
    let segment = match (st.state, &st.event) {
        (State::Next | State::Soon, Some(e)) => with_icon(
            &b.icon_event,
            &format!(
                "{} in {}",
                title(e, cfg),
                minutes(agenda::minutes_until(e.start, now))
            ),
        ),
        (State::Now, Some(e)) => with_icon(
            &b.icon_now,
            &format!(
                "{} \u{b7} {}",
                title(e, cfg),
                if e.link.is_some() { "Join" } else { "now" }
            ),
        ),
        (State::In, Some(e)) => with_icon(
            &b.icon_in,
            &format!(
                "{} \u{b7} {} left",
                title(e, cfg),
                minutes(agenda::minutes_until(e.end, now))
            ),
        ),
        (State::Own, Some(e)) => with_icon(
            &b.icon_own,
            &format!("{} \u{b7} until {}", title(e, cfg), hhmm(e.end, zone)),
        ),
        (State::Focus, _) => with_icon(
            &b.icon_focus,
            &format!(
                "Focus {}",
                countdown(s.focus.map(|f| f.end - now).unwrap_or_default())
            ),
        ),
        (State::Quiet, Some(e)) => {
            let label = if e.title.trim().is_empty() {
                "Away"
            } else {
                e.title.trim()
            };
            with_icon(&b.icon_quiet, &escape(&ellipsize(label, b.max_chars)))
        }
        (State::Quiet, None) => with_icon(&b.icon_quiet, "Quiet"),
        (State::Free, _) if b.free_until => match st.free_until {
            Some(t) => format!("free until {}", hhmm(t, zone)),
            None => String::new(),
        },
        _ => String::new(),
    };
    let is_stale = stale(s, cfg, now);
    let mut clock = clock(now, cfg);
    if !b.clock_color.trim().is_empty() {
        clock = format!(
            "<span color='{}'>{clock}</span>",
            escape(b.clock_color.trim())
        );
    }
    if (st.state == State::Offline || is_stale) && !b.icon_offline.is_empty() {
        clock = format!("<span alpha='55%'>{}</span> {clock}", b.icon_offline);
    }
    let text = if segment.is_empty() {
        clock
    } else {
        format!("{segment}{}{clock}", escape(&b.separator))
    };
    let mut class = vec![st.state.as_str().to_string()];
    if st.state == State::Quiet && st.event.is_some() {
        class.push("away".into());
    }
    if st.state == State::Now {
        class.push("pulse".into());
    }
    if is_stale {
        class.push("stale".into());
    }
    if s.config_error.is_some() {
        class.push("config-error".into());
    }
    BarLine {
        text,
        class,
        alt: st.state.as_str().into(),
        tooltip: escape(&tooltip(s, cfg, now)),
        strip: strip(s, &st, cfg, now),
    }
}

/// Today's working hours, for a bar that draws them: the meetings, the next
/// one, a focus block and now. Nothing when today was not read: an empty
/// strip would say it is free.
fn strip(s: &Snapshot, st: &agenda::Status, cfg: &Config, now: i64) -> Option<Strip> {
    let zone = cfg.local_zone();
    let today = local_date(now, zone);
    let (from, to) = agenda::day_span(today, cfg, zone);
    if s.source == Source::None || to <= from || !s.covers(from, to) {
        return None;
    }
    // Short: the line is sent every minute.
    let f = |t: i64| {
        let x = (t - from) as f64 / (to - from) as f64;
        (x.clamp(0.0, 1.0) * 1000.0).round() / 1000.0
    };
    let span = |a: i64, b: i64| (a < to && b > from).then(|| [f(a), f(b)]);
    let mut events: Vec<[f64; 2]> = vec![];
    for e in agenda::on_day(&s.events, today, zone) {
        let Some(x) = span(e.start, e.end).filter(|_| e.meeting()) else {
            continue;
        };
        match events.last_mut() {
            Some(last) if x[0] <= last[1] => last[1] = last[1].max(x[1]),
            _ => events.push(x),
        }
    }
    let next = match st.state {
        State::Next | State::Soon | State::Now => st.event.as_ref(),
        _ => None,
    };
    Some(Strip {
        now: f(now),
        events,
        next: next.and_then(|e| span(e.start, e.end)),
        focus: s
            .focus
            .filter(|b| b.running(now))
            .and_then(|b| span(b.start, b.end)),
    })
}

/// `09:30  Standup · Zoom`.
pub fn row(e: &Event, zone: Tz) -> String {
    let when = if e.all_day {
        "all day".to_string()
    } else {
        hhmm(e.start, zone)
    };
    let kind = e
        .kind
        .as_deref()
        .map(|k| format!(" \u{b7} {}", links::label(k)))
        .unwrap_or_default();
    format!("{when:<9}{}{kind}", e.title_or_default())
}

/// The zones, as `Chicago 12:50 CST · EET 20:50 · GMT 18:50`.
pub fn zones_line(cfg: &Config, now: i64) -> String {
    cfg.zones()
        .iter()
        .map(|(tz, label)| {
            let t = DateTime::<Utc>::from_timestamp(now, 0)
                .unwrap_or_default()
                .with_timezone(tz);
            let abbr = t.format("%Z").to_string();
            if abbr == *label {
                format!("{label} {}", t.format("%H:%M"))
            } else {
                format!("{label} {} {abbr}", t.format("%H:%M"))
            }
        })
        .collect::<Vec<_>>()
        .join(" \u{b7} ")
}

/// Where the calendar stands, for the tooltip, the drawer and status.
pub fn freshness(s: &Snapshot, now: i64) -> String {
    freshness_at(s, now)
}

fn freshness_at(s: &Snapshot, now: i64) -> String {
    match (s.source, s.fetched_at, &s.error) {
        (Source::None, _, _) => "no calendar configured".into(),
        (_, None, Some(e)) => format!("calendar unreachable: {e}"),
        (_, None, None) => "reading the calendar".into(),
        (_, Some(f), Some(e)) => {
            format!("refreshed {} \u{b7} now failing: {e}", ago(now - f as i64))
        }
        (_, Some(f), None) => format!("refreshed {}", ago(now - f as i64)),
    }
}

pub fn tooltip(s: &Snapshot, cfg: &Config, now: i64) -> String {
    let zone = cfg.local_zone();
    let mut out = vec![];
    let today = agenda::remaining_today(&s.events, now, zone);
    let timed = today.iter().filter(|e| !e.all_day).count();
    out.push(format!(
        "{} \u{b7} {}",
        local(now, zone).format("%a %b %-d"),
        match timed {
            _ if s.source != Source::None && !s.has_calendar() =>
                "calendar not read yet".to_string(),
            0 => "nothing left today".to_string(),
            1 => "1 left today".to_string(),
            n => format!("{n} left today"),
        }
    ));
    for e in today.iter().take(10) {
        out.push(format!("  {}", row(e, zone)));
    }
    if let Some(f) = s.focus.filter(|f| f.running(now)) {
        out.push(format!(
            "Focus until {} ({} left)",
            hhmm(f.end, zone),
            countdown(f.end - now)
        ));
    }
    match agenda::quiet_now(&s.events, now, s.quiet) {
        Some(QuietReason::Away(e)) => {
            out.push(format!("Away: {} (reminders paused)", e.title_or_default()))
        }
        Some(QuietReason::Manual { until: Some(t) }) => out.push(format!(
            "Quiet {} (reminders paused)",
            quiet::format_until(t, now, zone)
        )),
        Some(QuietReason::Manual { until: None }) => out.push("Quiet (reminders paused)".into()),
        None => {
            if let Quiet::Override { until } = s.quiet.active(now) {
                if let Some(e) = agenda::active_away(&s.events, now) {
                    out.push(format!(
                        "Away overridden ({}) {}",
                        e.title_or_default(),
                        quiet::format_until(until, now, zone)
                    ));
                }
            }
        }
    }
    out.push(String::new());
    out.push(zones_line(cfg, now));
    out.push(freshness_at(s, now.div_euclid(60) * 60));
    if !s.warnings.is_empty() {
        out.push("Not everything could be read; see `timetable doctor`".into());
    }
    if let Some(e) = &s.config_error {
        out.push(format!("Config problem, {e}"));
    }
    out.join("\n")
}

/// What the bar shows while the daemon cannot be reached: still the clock.
pub fn offline(cfg: &Config, now: i64) -> BarLine {
    BarLine {
        text: clock(now, cfg),
        class: vec!["offline".into()],
        alt: "offline".into(),
        tooltip: "Timetable daemon is not running".into(),
        strip: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDateTime;
    use timetable_core::expand::local_instant;
    use timetable_core::model::Focus;

    fn at(s: &str) -> i64 {
        local_instant(
            NaiveDateTime::parse_from_str(&format!("2026-11-10 {s}"), "%Y-%m-%d %H:%M").unwrap(),
            chrono_tz::America::Chicago,
        )
    }

    fn cfg() -> Config {
        let mut c = Config::parse("[clock]\nzone = \"America/Chicago\"\n").unwrap();
        c.bar.icon_event = String::new();
        c.bar.icon_now = String::new();
        c.bar.icon_in = String::new();
        c.bar.icon_focus = String::new();
        c.bar.icon_own = String::new();
        c.bar.icon_quiet = String::new();
        c
    }

    fn snap() -> Snapshot {
        Snapshot {
            source: Source::Command,
            fetched_at: Some(at("12:48") as f64),
            events: vec![
                Event {
                    uid: "s".into(),
                    title: "Standup & sync".into(),
                    start: at("13:00"),
                    end: at("13:15"),
                    link: Some("https://meet.google.com/abc-defg-hij".into()),
                    kind: Some("meet".into()),
                    ..Default::default()
                },
                Event {
                    uid: "r".into(),
                    title: "Sprint review".into(),
                    start: at("14:00"),
                    end: at("15:00"),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    /// A line from an agenda read a minute ago.
    fn fresh(s: &Snapshot, c: &Config, now: i64) -> BarLine {
        let mut s = s.clone();
        s.fetched_at = Some((now - 60) as f64);
        line(&s, c, now)
    }

    #[test]
    fn soon_now_in() {
        let c = cfg();
        let l = fresh(&snap(), &c, at("12:53"));
        assert_eq!(l.text, "Standup &amp; sync in 7m  Tue Nov 10  12:53");
        assert_eq!(l.class, vec!["soon"]);
        let l = fresh(&snap(), &c, at("13:01"));
        assert_eq!(l.text, "Standup &amp; sync · Join  Tue Nov 10  13:01");
        assert_eq!(l.class, vec!["now", "pulse"]);
        let l = fresh(&snap(), &c, at("13:06"));
        assert_eq!(l.text, "Standup &amp; sync · 9m left  Tue Nov 10  13:06");
        assert_eq!(l.class, vec!["in"]);
    }

    #[test]
    fn own_time_is_relaxed() {
        let c = cfg();
        let mut s = snap();
        s.events.push(Event {
            uid: "f".into(),
            title: "Focus time".into(),
            start: at("15:00"),
            end: at("16:30"),
            own: true,
            ..Default::default()
        });
        // Never "next": the clock stays free until the review ends.
        let l = fresh(&s, &c, at("14:55"));
        assert_eq!(l.class, vec!["in"]);
        let l = fresh(&s, &c, at("15:00"));
        assert_eq!(l.text, "Focus time · until 16:30  Tue Nov 10  15:00");
        assert_eq!(l.class, vec!["own"]);
    }

    #[test]
    fn free_next_and_focus() {
        let c = cfg();
        let mut s = snap();
        s.fetched_at = Some(at("11:00") as f64);
        let l = fresh(&s, &c, at("11:10"));
        assert_eq!(l.text, "free until 13:00  Tue Nov 10  11:10");
        assert_eq!(l.class, vec!["free"]);
        let l = fresh(&s, &c, at("12:10"));
        assert_eq!(l.text, "Standup &amp; sync in 50m  Tue Nov 10  12:10");
        assert_eq!(l.class, vec!["next"]);
        s.focus = Some(Focus {
            start: at("15:00"),
            end: at("16:28"),
        });
        let l = fresh(&s, &c, at("15:04") + 46);
        assert_eq!(l.text, "Focus 1:23:14  Tue Nov 10  15:04");
        assert_eq!(l.class, vec!["focus"]);
        let l = fresh(&s, &c, at("17:00"));
        assert_eq!(l.text, "Tue Nov 10  17:00");
    }

    #[test]
    fn offline_and_stale() {
        let mut c = cfg();
        c.bar.icon_offline = "!".into();
        let mut s = snap();
        s.fetched_at = None;
        s.error = Some("no answer within 60 s".into());
        let l = line(&s, &c, at("12:53"));
        assert_eq!(l.class, vec!["offline"]);
        assert_eq!(l.text, "<span alpha='55%'>!</span> Tue Nov 10  12:53");
        assert!(l
            .tooltip
            .contains("calendar unreachable: no answer within 60 s"));
        let mut s = snap();
        s.fetched_at = Some(at("12:00") as f64);
        let l = line(&s, &c, at("12:53"));
        assert_eq!(l.class, vec!["soon", "stale"]);
        // No calendar at all is just a clock.
        let l = line(&Snapshot::default(), &c, at("12:53"));
        assert_eq!(l.text, "Tue Nov 10  12:53");
        assert_eq!(l.class, vec!["free"]);
    }

    #[test]
    fn a_failing_read_is_never_hidden() {
        let c = cfg();
        let mut s = snap();
        s.error = Some("no answer within 60 s".into());
        // Five minutes old: the bar stays calm, the words do not.
        let l = line(&s, &c, at("12:53"));
        assert_eq!(l.class, vec!["soon"]);
        assert!(l
            .tooltip
            .ends_with("refreshed 5 min ago · now failing: no answer within 60 s"));
        assert!(line(&s, &c, at("13:04")).class.contains(&"stale".into()));
        // Nothing read is not "nothing left".
        s.fetched_at = None;
        assert!(tooltip(&s, &c, at("12:53")).starts_with("Tue Nov 10 · calendar not read yet"));
    }

    #[test]
    fn the_strip_is_today_and_only_when_it_was_read() {
        let c = cfg();
        let mut s = snap();
        s.events.push(Event {
            uid: "o".into(),
            title: "Overlap".into(),
            start: at("14:30"),
            end: at("16:00"),
            ..Default::default()
        });
        let strip = |s: &Snapshot| fresh(s, &c, at("12:30")).strip;
        // 08:00 to 18:00; overlapping meetings are one block.
        assert_eq!(
            strip(&s),
            Some(Strip {
                now: 0.45,
                events: vec![[0.5, 0.525], [0.6, 0.8]],
                next: Some([0.5, 0.525]),
                focus: None,
            })
        );
        s.window = Some((at("00:00") - 86400, at("00:00")));
        assert_eq!(strip(&s), None);
        assert_eq!(strip(&Snapshot::default()), None);
    }

    #[test]
    fn a_bad_format_and_a_broken_config_still_show_the_clock() {
        let mut c = cfg();
        c.clock.format = "%H:%".into();
        assert_eq!(offline(&c, at("12:53")).text, "Tue Nov 10  12:53");
        let mut s = snap();
        s.config_error = Some("keeping the last good one: line 3: x".into());
        s.warnings = vec!["1 event without a start".into()];
        let l = fresh(&s, &cfg(), at("12:53"));
        assert_eq!(l.class, vec!["soon", "config-error"]);
        assert!(l.tooltip.contains("keeping the last good one: line 3"));
        assert!(l.tooltip.contains("timetable doctor"));
    }

    #[test]
    fn clock_color_and_tooltip() {
        let mut c = cfg();
        c.bar.clock_color = "#B48EAD".into();
        let l = line(&snap(), &c, at("12:53"));
        assert!(l
            .text
            .ends_with("<span color='#B48EAD'>Tue Nov 10  12:53</span>"));
        let t = tooltip(&snap(), &c, at("12:53"));
        assert!(t.starts_with("Tue Nov 10 · 2 left today\n  13:00    Standup & sync · Google Meet\n  14:00    Sprint review"));
        assert!(t.contains("Chicago 12:53 CST · EET 20:53 · GMT 18:53"));
        assert!(t.ends_with("refreshed 5 min ago"));
        // Mid-minute timestamps stay aligned to clock minute boundaries.
        let mut s = snap();
        s.fetched_at = Some((at("12:50") + 15) as f64);
        assert!(tooltip(&s, &c, at("12:51") + 14).ends_with("refreshed just now"));
        assert!(tooltip(&s, &c, at("12:51") + 59).ends_with("refreshed just now"));
        assert!(tooltip(&s, &c, at("12:52")).ends_with("refreshed 1 min ago"));
    }

    #[test]
    fn quiet_and_away_lines() {
        let c = cfg();
        let mut s = snap();
        s.quiet = Quiet::On {
            until: Some(at("18:00")),
        };
        let l = fresh(&s, &c, at("13:01"));
        assert_eq!(l.text, "Quiet  Tue Nov 10  13:01");
        assert_eq!(l.class, vec!["quiet"]);
        assert!(l.tooltip.contains("Quiet until 18:00 (reminders paused)"));

        let mut s = snap();
        s.events.push(Event {
            uid: "pto".into(),
            title: "Nate PTO".into(),
            start: at("00:00"),
            end: at("00:00") + 86400,
            all_day: true,
            own: true,
            away: true,
            ..Default::default()
        });
        let l = fresh(&s, &c, at("13:01"));
        assert_eq!(l.text, "Nate PTO  Tue Nov 10  13:01");
        assert_eq!(l.class, vec!["quiet", "away"]);
        assert!(l.tooltip.contains("Away: Nate PTO (reminders paused)"));
    }
}
