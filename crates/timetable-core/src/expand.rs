//! Places a feed's events in time: recurrence (`RRULE` through the `rrule`
//! crate, plus `RDATE` and `EXDATE`), moved and cancelled instances
//! (`RECURRENCE-ID`), zones, floating and all-day times, and the owner's
//! declines. Only occurrences that overlap a window are produced, so years
//! of history cost one walk through each rule and nothing more.

use crate::ical::{Feed, PeriodEnd, RawEvent, When};
use crate::model::{Answer, Event};
use chrono::{DateTime, Days, Duration, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Instant;

/// Most occurrences one rule may walk through before the window ends. A
/// daily rule from ten years ago is under 4000.
const MAX_STEPS: usize = 50_000;

/// Most times a day `BYHOUR`, `BYMINUTE` and `BYSECOND` may name: every
/// five minutes. The crate builds a whole day's, or a year's, at once.
const MAX_TIMES: usize = 288;

/// How long one expansion may spend on rules. A 12 MB feed takes a few
/// milliseconds; past this the rest show once, like a rule that cannot be
/// read.
const BUDGET: std::time::Duration = std::time::Duration::from_secs(10);

/// What expanding produced.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Expanded {
    pub events: Vec<Event>,
    /// Rules that could not be followed; their events show once, at
    /// DTSTART.
    pub bad_rules: usize,
}

/// What in a feed could not be understood, for `status`, `doctor` and the
/// tooltip. Empty when everything was.
pub fn warnings(feed: &Feed, x: &Expanded) -> Vec<String> {
    let many = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    let mut out = vec![];
    if x.bad_rules > 0 {
        out.push(format!(
            "{} could not be followed: shown only at the start",
            many(x.bad_rules, "repeat rule")
        ));
    }
    if feed.undated > 0 {
        out.push(format!("{} without a start", many(feed.undated, "event")));
    }
    if !feed.unknown_zones.is_empty() {
        let names: Vec<String> = feed
            .unknown_zones
            .iter()
            .take(3)
            .map(|z| z.chars().filter(|c| !c.is_control()).take(40).collect())
            .collect();
        out.push(format!(
            "{} read as local time: {}",
            many(feed.unknown_zones.len(), "unknown time zone"),
            names.join(", ")
        ));
    }
    out
}

/// A local wall-clock time as an instant. A time skipped by a DST change
/// moves forward an hour; a repeated one takes the first.
pub fn local_instant(t: NaiveDateTime, zone: Tz) -> i64 {
    match zone.from_local_datetime(&t).earliest() {
        Some(d) => d.timestamp(),
        None => zone
            .from_local_datetime(&(t + chrono::Duration::hours(1)))
            .earliest()
            .map(|d| d.timestamp())
            .unwrap_or_else(|| t.and_utc().timestamp()),
    }
}

/// Local midnight starting a date.
pub fn midnight(d: NaiveDate, zone: Tz) -> i64 {
    local_instant(d.and_time(NaiveTime::MIN), zone)
}

/// The instant a value names; dates and floating times are local.
pub fn instant(w: &When, local: Tz) -> i64 {
    match *w {
        When::Date(d) => midnight(d, local),
        When::Utc(t) => t.and_utc().timestamp(),
        When::Zoned(t, z) => local_instant(t, z),
        When::Floating(t) => local_instant(t, local),
    }
}

/// The local date an instant falls on.
pub fn local_date(t: i64, zone: Tz) -> NaiveDate {
    DateTime::<Utc>::from_timestamp(t, 0)
        .unwrap_or_default()
        .with_timezone(&zone)
        .date_naive()
}

/// The zone a series repeats in: its own, UTC, or the local one for dates
/// and floating times.
fn series_zone(w: &When, local: Tz) -> Tz {
    match *w {
        When::Utc(_) => chrono_tz::UTC,
        When::Zoned(_, z) => z,
        When::Date(_) | When::Floating(_) => local,
    }
}

/// An instant as wall-clock time.
fn wall(t: i64, zone: Tz) -> NaiveDateTime {
    DateTime::<Utc>::from_timestamp(t, 0)
        .unwrap_or_default()
        .with_timezone(&zone)
        .naive_local()
}

/// The parts of a rule the crate reads, or `None` for one that cannot be
/// followed: it is not ASCII (the crate slices by byte), repeats every
/// second or every minute, would never advance, or packs a day with times.
/// `RSCALE=GREGORIAN`, `SKIP` and `X-` parts change nothing here.
fn usable(rule: &str) -> Option<String> {
    if !rule.is_ascii() {
        return None;
    }
    let mut parts: Vec<(String, String)> = vec![];
    for p in rule.split(';').filter(|p| !p.trim().is_empty()) {
        let (k, v) = p.split_once('=')?;
        let (k, v) = (k.trim().to_ascii_uppercase(), v.trim().to_ascii_uppercase());
        match k.as_str() {
            "RSCALE" if v == "GREGORIAN" => {}
            "SKIP" => {}
            _ if k.starts_with("X-") => {}
            _ => parts.push((k, v)),
        }
    }
    let get = |k: &str| parts.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let interval: u32 = match get("INTERVAL") {
        Some(v) => v.parse().ok().filter(|n| *n > 0)?,
        None => 1,
    };
    if get("COUNT").is_some_and(|c| c.parse() == Ok(0)) {
        return None;
    }
    match get("FREQ")? {
        "SECONDLY" => return None,
        "MINUTELY" if interval < 5 => return None,
        "MINUTELY" | "HOURLY" if get("BYSETPOS").is_some() => return None,
        _ => {}
    }
    let times: usize = ["BYHOUR", "BYMINUTE", "BYSECOND"]
        .iter()
        .map(|k| get(k).map_or(1, |v| v.split(',').count()))
        .product();
    if times > MAX_TIMES {
        return None;
    }
    Some(
        parts
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(";"),
    )
}

/// Seconds between steps of an hourly or minutely rule without a count,
/// which can start close to the window instead of walking years to it.
fn stride(rule: &str) -> Option<i64> {
    let get = |k: &str| {
        rule.split(';')
            .find_map(|p| p.split_once('=').filter(|(n, _)| *n == k))
            .map(|(_, v)| v)
    };
    if get("COUNT").is_some() {
        return None;
    }
    let unit = match get("FREQ")? {
        "HOURLY" => 3600,
        "MINUTELY" => 60,
        _ => return None,
    };
    Some(unit * get("INTERVAL").map_or(Some(1), |v| v.parse().ok())?)
}

/// Splits `UNTIL=` out of a rule, since the crate insists it be UTC when
/// DTSTART has a zone and feeds do not always comply.
fn split_until(rule: &str) -> (String, Option<String>) {
    let mut until = None;
    let rest: Vec<&str> = rule
        .split(';')
        .filter(|part| match part.split_once('=') {
            Some((k, v)) if k.trim().eq_ignore_ascii_case("UNTIL") => {
                until = Some(v.trim().to_string());
                false
            }
            _ => !part.trim().is_empty(),
        })
        .collect();
    (rest.join(";"), until)
}

/// `UNTIL` as an instant: a `Z` time, a date (through the end of that day
/// in the series' zone), or a local time in the series' zone. An all-day
/// series ends on a date, whatever time is written after it.
fn until_instant(v: &str, start: &When, local: Tz) -> Option<i64> {
    let zone = series_zone(start, local);
    if v.len() == 8 || start.is_date() {
        let d = NaiveDate::parse_from_str(v.get(..8)?, "%Y%m%d").ok()?;
        return Some(midnight(d.checked_add_days(Days::new(1))?, zone) - 1);
    }
    let t = NaiveDateTime::parse_from_str(v.get(..15)?, "%Y%m%dT%H%M%S").ok()?;
    if v.ends_with(['Z', 'z']) {
        Some(t.and_utc().timestamp())
    } else {
        Some(local_instant(t, zone))
    }
}

/// Occurrence starts of a recurring event in `[from, to)`, or `None` when
/// the rule cannot be followed.
fn rule_starts(e: &RawEvent, rule: &str, local: Tz, from: i64, to: i64) -> Option<Vec<i64>> {
    let start = e.dtstart?;
    let zone = series_zone(&start, local);
    let tz = rrule::Tz::Tz(zone);
    let (rest, until) = split_until(&usable(rule)?);
    let mut first = local_instant(start.naive(), zone);
    let mut r: rrule::RRule<rrule::Unvalidated> = rest.parse().ok()?;
    let bounded = until.is_some() || rest.contains("COUNT=");
    if let Some(u) = until {
        let u = until_instant(&u, &start, local)?;
        if u < from {
            return Some(vec![]);
        }
        if u < first {
            // Ends before it starts: only DTSTART itself.
            return Some(vec![first]);
        }
        r = r.until(DateTime::<Utc>::from_timestamp(u, 0)?.with_timezone(&rrule::Tz::UTC));
    }
    if let Some(step) = stride(&rest) {
        // Wall-clock steps, as the crate takes them; a day short, for DST.
        let steps = (from - 86400 - first).div_euclid(step);
        if steps > 0 {
            let by = Duration::try_seconds(steps.checked_mul(step)?)?;
            first = local_instant(start.naive().checked_add_signed(by)?, zone);
        }
    }
    let dt_start = DateTime::<Utc>::from_timestamp(first, 0)?.with_timezone(&tz);
    // Limited: the crate gives up on a rule that never yields.
    let set = r.build(dt_start).ok()?.limit();
    let mut out = vec![];
    let mut ended = true;
    for (n, dt) in set.into_iter().enumerate() {
        if n > MAX_STEPS {
            return None;
        }
        let t = dt.timestamp();
        if t >= to {
            ended = false;
            break;
        }
        if t >= from {
            out.push(t);
        }
    }
    // A rule without an end does not run out: the crate gave up on it.
    if ended && !bounded {
        return None;
    }
    Some(out)
}

/// The occurrence's length: all-day events in whole days, an end in the
/// start's own zone in wall-clock time (22:00 to 06:00 is that on a DST
/// night too), anything else in seconds.
#[derive(Clone, Copy)]
enum Length {
    Days(u64),
    Wall(i64, Tz),
    Secs(i64),
}

/// Longer than any real event; keeps the arithmetic in range.
const LONGEST: i64 = 20 * 366 * 86400;

impl Length {
    /// Of an event that says how long it is.
    fn own(e: &RawEvent, local: Tz) -> Option<Length> {
        let start = e.dtstart?;
        if let When::Date(d) = start {
            let days = match (e.dtend, e.duration) {
                (Some(When::Date(end)), _) => (end - d).num_days(),
                (_, Some(secs)) => secs / 86400,
                _ => return None,
            };
            return Some(Length::Days(days.clamp(1, LONGEST / 86400) as u64));
        }
        let secs = |s: i64| s.clamp(0, LONGEST);
        match (e.dtend, e.duration) {
            (Some(When::Zoned(b, z)), _) if matches!(start, When::Zoned(_, y) if y == z) => {
                Some(Length::Wall(secs((b - start.naive()).num_seconds()), z))
            }
            (Some(When::Floating(b)), _) if matches!(start, When::Floating(_)) => {
                Some(Length::Wall(secs((b - start.naive()).num_seconds()), local))
            }
            (Some(end), _) => Some(Length::Secs(secs(
                instant(&end, local) - instant(&start, local),
            ))),
            (None, Some(s)) => Some(Length::Secs(secs(s))),
            (None, None) => None,
        }
    }

    fn of(e: &RawEvent, master: Option<&RawEvent>, local: Tz) -> Length {
        let all_day = e.dtstart.is_some_and(|s| s.is_date());
        Length::own(e, local)
            // An instance that gives no length keeps the series'.
            .or_else(|| {
                master
                    .filter(|m| m.dtstart.is_some_and(|s| s.is_date()) == all_day)
                    .and_then(|m| Length::own(m, local))
            })
            .unwrap_or(if all_day {
                Length::Days(1)
            } else {
                Length::Secs(0)
            })
    }

    /// At most this many seconds, DST included.
    fn most(self) -> i64 {
        match self {
            Length::Days(n) => n as i64 * 86400 + 7200,
            Length::Wall(s, _) => s + 7200,
            Length::Secs(s) => s,
        }
    }
}

fn occurrence(
    e: &RawEvent,
    start: i64,
    len: Length,
    local: Tz,
    fallback: Option<&RawEvent>,
    recur: Option<(i64, bool)>,
    away_pats: &[String],
) -> Event {
    let (start, end, all_day) = match len {
        Length::Days(n) => {
            let d = local_date(start, local);
            let end = d.checked_add_days(Days::new(n)).unwrap_or(d);
            (midnight(d, local), midnight(end, local), true)
        }
        Length::Wall(s, z) => {
            let end = wall(start, z)
                .checked_add_signed(Duration::seconds(s))
                .map_or(start, |t| local_instant(t, z));
            (start, end.max(start), false)
        }
        Length::Secs(s) => (start, start + s, false),
    };
    let pick = |own: &str, other: Option<&str>| {
        if own.is_empty() {
            other.unwrap_or_default().to_string()
        } else {
            own.to_string()
        }
    };
    let (link, kind) = match (&e.link, fallback) {
        (Some(l), _) => (Some(l.clone()), e.kind.clone()),
        (None, Some(m)) => (m.link.clone(), m.kind.clone()),
        (None, None) => (None, None),
    };
    // A moved instance without its own guest list keeps the series'.
    let others = match (e.others, fallback) {
        (0, Some(m)) => m.others,
        (n, _) => n,
    };
    let answer = match fallback {
        Some(m) if !e.listed => m.answer,
        _ => e.answer,
    };
    let title = pick(&e.summary, fallback.map(|m| m.summary.as_str()));
    let external = e.external || fallback.is_some_and(|m| m.external);
    let away = !external && !away_pats.is_empty() && {
        let lower = title.to_lowercase();
        away_pats.iter().any(|p| lower.contains(p.as_str()))
    };
    // An invitation not accepted came from someone, guests shown or not.
    let invited = answer != Answer::Yes;
    let own = away || e.transparent || (others == 0 && link.is_none() && !invited);
    let organizer = e
        .organizer
        .clone()
        .or_else(|| fallback.and_then(|m| m.organizer.clone()));
    let attendees = if !e.attendees.is_empty() {
        e.attendees.clone()
    } else {
        fallback.map(|m| m.attendees.clone()).unwrap_or_default()
    };
    Event {
        uid: if e.uid.is_empty() {
            format!("{}-{}", e.summary, start)
        } else {
            e.uid.clone()
        },
        title,
        start,
        end,
        all_day,
        location: pick(&e.location, fallback.map(|m| m.location.as_str())),
        link,
        kind,
        own,
        away,
        answer,
        recur: recur.map(|r| r.0),
        recur_day: recur.is_some_and(|r| r.1),
        organizer,
        attendees,
    }
}

fn overlaps(ev: &Event, from: i64, to: i64) -> bool {
    ev.end.max(ev.start + 1) > from && ev.start < to
}

/// Whether an instance is off: cancelled or declined, or silent about it in
/// a series that is.
fn off(e: &RawEvent, master: Option<&RawEvent>) -> bool {
    let cancelled = |x: &RawEvent| x.status == "CANCELLED";
    if cancelled(e) || e.declined {
        return true;
    }
    master.is_some_and(|m| {
        (e.status.is_empty() && cancelled(m)) || (!e.listed && e.others == 0 && m.declined)
    })
}

/// A series' exceptions: the instants and dates its occurrences leave.
#[derive(Default)]
struct Except {
    at: HashSet<i64>,
    on: HashSet<NaiveDate>,
}

impl Except {
    /// Adds a value read in the series' zone: a date takes the whole day
    /// there, a floating time is in that zone.
    fn add(&mut self, w: &When, series: &When, local: Tz) {
        let zone = series_zone(series, local);
        match *w {
            When::Date(d) => {
                self.on.insert(d);
            }
            When::Floating(t) => {
                self.at.insert(local_instant(t, zone));
            }
            _ => {
                self.at.insert(instant(w, local));
            }
        }
    }

    fn has(&self, t: i64, zone: Tz) -> bool {
        self.at.contains(&t) || (!self.on.is_empty() && self.on.contains(&local_date(t, zone)))
    }
}

/// The occurrence an instance stands for, in its series' zone.
fn recurrence_instant(e: &RawEvent, master: Option<&RawEvent>, local: Tz) -> Option<i64> {
    let series = master.and_then(|m| m.dtstart).or(e.dtstart)?;
    let zone = series_zone(&series, local);
    Some(match e.recurrence_id? {
        When::Floating(t) => local_instant(t, zone),
        // A date for a timed series: its occurrence that day.
        When::Date(d) if !series.is_date() => {
            local_instant(d.and_time(series.naive().time()), zone)
        }
        w => instant(&w, local),
    })
}

/// The events to place: of copies of one event (or one instance) only the
/// newest, by `SEQUENCE`, and of equal ones the last. Two events that share
/// a UID and a `SEQUENCE` but start apart both stay: missing a meeting is
/// worse than showing one twice.
fn newest<'a>(feed: &'a Feed, filter: Option<(&HashSet<&str>, &[String])>) -> Vec<&'a RawEvent> {
    type Id<'a> = (&'a str, Option<When>);
    let mut kept: Vec<&RawEvent> = Vec::with_capacity(match filter {
        Some((uids, _)) => uids.len().min(feed.events.len()),
        None => feed.events.len(),
    });
    let mut at: HashMap<Id, usize> = HashMap::new();
    for e in &feed.events {
        if let Some((uids, pats)) = filter {
            let keep = if e.uid.is_empty() {
                let lower = e.summary.to_lowercase();
                pats.iter().any(|p| lower.contains(p.as_str()))
            } else {
                uids.contains(e.uid.as_str())
            };
            if !keep {
                continue;
            }
        }
        if e.uid.is_empty() {
            kept.push(e);
            continue;
        }
        let id = (e.uid.as_str(), e.recurrence_id);
        match at.get(&id).copied() {
            Some(i) if e.sequence < kept[i].sequence => {}
            Some(i)
                if e.sequence > kept[i].sequence
                    || e.recurrence_id.is_some()
                    || e.dtstart == kept[i].dtstart =>
            {
                kept[i] = e;
            }
            _ => {
                at.insert(id, kept.len());
                kept.push(e);
            }
        }
    }
    kept
}

/// Drops expired non-recurring events ending before `prune_before` (with a
/// one-day safety cushion), and clears `organizer` and `attendees` from events
/// outside `[from, to)` while preserving them on masters and `THISANDFUTURE`
/// overrides whose UID is in `active_uids`.
pub fn shrink_feed(
    feed: &mut Feed,
    active_uids: &HashSet<String>,
    local: Tz,
    from: i64,
    to: i64,
    prune_before: i64,
) {
    let referenced_uids: HashSet<String> = feed
        .events
        .iter()
        .filter(|e| !e.uid.is_empty() && e.recurrence_id.is_some())
        .map(|e| e.uid.clone())
        .collect();
    let cutoff = prune_before.saturating_sub(86400);
    feed.events.retain(|e| {
        let single = e.rrule.is_none()
            && e.rdates.is_empty()
            && e.periods.is_empty()
            && e.recurrence_id.is_none()
            && (e.uid.is_empty() || !referenced_uids.contains(&e.uid));
        if !single {
            return true;
        }
        let Some(start) = e.dtstart else {
            return true;
        };
        let len = Length::of(e, None, local);
        instant(&start, local) + len.most().max(1) >= cutoff
    });
    for e in &mut feed.events {
        let active_series = !e.uid.is_empty()
            && active_uids.contains(&e.uid)
            && (e.recurrence_id.is_none() || e.this_and_future);
        if active_series {
            continue;
        }
        let in_window = e.dtstart.is_some_and(|start| {
            let s = instant(&start, local);
            let len = Length::of(e, None, local);
            s < to && s + len.most().max(1) > from
        });
        if !in_window {
            e.organizer = None;
            e.attendees = Vec::new();
        }
    }
    feed.events.shrink_to_fit();
}

/// Every occurrence overlapping `[from, to)`, sorted by start.
pub fn expand(feed: &Feed, local: Tz, from: i64, to: i64) -> Expanded {
    expand_with(feed, local, from, to, &[])
}

/// Expands a secondary calendar strictly for events whose title contains any
/// `titles` substring (any case), without filtering on external organizer.
/// Matched events are marked `away` and `own`, and get a prefixed UID so they
/// never collide with the primary calendar or produce a wrong Google `eid`.
pub fn expand_away_feed(
    feed: &Feed,
    local: Tz,
    from: i64,
    to: i64,
    titles: &[String],
    tag: usize,
) -> Expanded {
    let pats: Vec<String> = titles
        .iter()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if pats.is_empty() {
        return Expanded::default();
    }
    let matched_uids: HashSet<&str> = feed
        .events
        .iter()
        .filter(|e| {
            !e.uid.is_empty() && {
                let lower = e.summary.to_lowercase();
                pats.iter().any(|p| lower.contains(p.as_str()))
            }
        })
        .map(|e| e.uid.as_str())
        .collect();
    let mut x = expand_core(feed, local, from, to, &[], Some((&matched_uids, &pats)));
    x.events.retain(|e| {
        let lower = e.title.to_lowercase();
        pats.iter().any(|p| lower.contains(p.as_str()))
    });
    for e in &mut x.events {
        e.away = true;
        e.own = true;
        let raw = e.uid.trim_end_matches("@google.com");
        e.uid = format!("away-{tag}:{raw}");
    }
    x
}

/// Every occurrence overlapping `[from, to)`, sorted by start, marking
/// non-external events whose title matches any `away` substring (any case)
/// as `away` and `own`.
pub fn expand_with(feed: &Feed, local: Tz, from: i64, to: i64, away: &[String]) -> Expanded {
    expand_core(feed, local, from, to, away, None)
}

fn expand_core(
    feed: &Feed,
    local: Tz,
    from: i64,
    to: i64,
    away: &[String],
    filter: Option<(&HashSet<&str>, &[String])>,
) -> Expanded {
    let started = Instant::now();
    let mut out = Expanded::default();
    let away_pats: Vec<String> = away
        .iter()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    let events = newest(feed, filter);
    let mut masters: HashMap<&str, &RawEvent> = HashMap::new();
    for &e in events.iter().filter(|e| e.recurrence_id.is_none()) {
        masters.insert(e.uid.as_str(), e);
    }
    // Moved or cancelled instances by series, and the changes to every
    // later one, oldest first.
    let mut moved: HashMap<&str, HashSet<i64>> = HashMap::new();
    let mut later: HashMap<&str, Vec<(i64, &RawEvent)>> = HashMap::new();
    for &e in events.iter().filter(|e| e.recurrence_id.is_some()) {
        let master = masters.get(e.uid.as_str()).copied();
        let Some(t) = recurrence_instant(e, master, local) else {
            continue;
        };
        moved.entry(e.uid.as_str()).or_default().insert(t);
        if e.this_and_future {
            later.entry(e.uid.as_str()).or_default().push((t, e));
        }
    }
    for l in later.values_mut() {
        l.sort_by_key(|(t, _)| *t);
    }

    for e in events {
        let Some(start) = e.dtstart else { continue };
        if e.recurrence_id.is_some() {
            // An instance moved, renamed or cancelled: it stands on its own.
            let master = masters.get(e.uid.as_str()).copied();
            if off(e, master) {
                continue;
            }
            let s = instant(&start, local);
            let len = Length::of(e, master, local);
            if s >= to || s + len.most().max(1) <= from {
                continue;
            }
            let recur = recurrence_instant(e, master, local)
                .map(|t| (t, e.recurrence_id.is_some_and(|r| r.is_date())));
            let ev = occurrence(e, s, len, local, master, recur, &away_pats);
            if overlaps(&ev, from, to) {
                out.events.push(ev);
            }
            continue;
        }
        let changes = later.get(e.uid.as_str()).map_or(&[][..], |v| &v[..]);
        if off(e, None) && changes.is_empty() {
            continue;
        }

        let len = Length::of(e, None, local);
        let first = instant(&start, local);
        if e.rrule.is_none()
            && e.rdates.is_empty()
            && e.periods.is_empty()
            && changes.is_empty()
            && (first >= to || first + len.most().max(1) <= from)
        {
            continue;
        }

        let zone = series_zone(&start, local);
        // How far a change to later occurrences moves them, in wall-clock
        // seconds, and how long they run then.
        let shifted: Vec<(i64, &RawEvent, Duration, Length)> = changes
            .iter()
            .filter_map(|&(t, c)| {
                let by = wall(instant(&c.dtstart?, local), zone) - wall(t, zone);
                Some((t, c, by, Length::of(c, Some(e), local)))
            })
            .collect();
        let shift = shifted
            .iter()
            .map(|s| s.2.num_seconds().abs().min(LONGEST))
            .max()
            .unwrap_or(0);
        let longest = shifted
            .iter()
            .map(|s| s.3.most())
            .chain([len.most()])
            .max()
            .unwrap_or(0);
        let (lo, hi) = (from - longest - shift, to + shift);

        let mut starts = vec![];
        if let Some(rule) = &e.rrule {
            let rule = (started.elapsed() < BUDGET)
                .then(|| {
                    // The crate is strict about what it takes; a panic in
                    // one rule must not cost the calendar.
                    catch_unwind(AssertUnwindSafe(|| rule_starts(e, rule, local, lo, hi)))
                        .ok()
                        .flatten()
                })
                .flatten();
            match rule {
                Some(s) => starts = s,
                None => out.bad_rules += 1,
            }
        }
        // DTSTART is the first occurrence whether the rule names it or not.
        starts.push(first);
        let placed = |w: &When| match *w {
            When::Floating(t) => local_instant(t, zone),
            _ => instant(w, local),
        };
        starts.extend(e.rdates.iter().map(placed));
        let periods: HashMap<i64, i64> = e
            .periods
            .iter()
            .map(|(s, end)| {
                let s = placed(s);
                let secs = match end {
                    PeriodEnd::Secs(n) => *n,
                    PeriodEnd::At(w) => placed(w) - s,
                };
                (s, secs.clamp(0, LONGEST))
            })
            .collect();
        let mut except = Except::default();
        for x in &e.exdates {
            except.add(x, &start, local);
        }
        let moved = moved.get(e.uid.as_str());
        let recurring = e.rrule.is_some() || !e.rdates.is_empty();
        starts.sort_unstable();
        starts.dedup();
        for s in starts {
            if except.has(s, zone) || moved.is_some_and(|m| m.contains(&s)) {
                continue;
            }
            let recur = recurring.then_some((s, start.is_date()));
            let ev = match shifted.iter().rev().find(|c| c.0 <= s) {
                Some(&(_, c, by, len)) => {
                    if off(c, Some(e)) {
                        continue;
                    }
                    let at = local_instant(wall(s, zone) + by, zone);
                    if at >= to || at + len.most().max(1) <= from {
                        continue;
                    }
                    occurrence(c, at, len, local, Some(e), recur, &away_pats)
                }
                None => {
                    if off(e, None) {
                        continue;
                    }
                    let len = periods.get(&s).map_or(len, |n| Length::Secs(*n));
                    if s >= to || s + len.most().max(1) <= from {
                        continue;
                    }
                    occurrence(e, s, len, local, None, recur, &away_pats)
                }
            };
            if overlaps(&ev, from, to) {
                out.events.push(ev);
            }
        }
    }
    out.events.sort_by(|a, b| {
        (a.start, !a.all_day, &a.title, &a.uid).cmp(&(b.start, !b.all_day, &b.title, &b.uid))
    });
    out
}

/// The window an agenda covers around `now`: from local midnight `past`
/// days back to local midnight `future` days ahead.
pub fn window(now: i64, local: Tz, past: u32, future: u32) -> (i64, i64) {
    let today = local_date(now, local);
    let from = today
        .checked_sub_days(Days::new(past as u64))
        .unwrap_or(today);
    let to = today
        .checked_add_days(Days::new(future as u64 + 1))
        .unwrap_or(today);
    (midnight(from, local), midnight(to, local))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ical::parse;
    use chrono_tz::America::Chicago;

    fn at(s: &str) -> i64 {
        let t = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap();
        local_instant(t, Chicago)
    }

    fn cal(body: &str) -> String {
        format!("BEGIN:VCALENDAR\nVERSION:2.0\n{body}\nEND:VCALENDAR\n")
    }

    fn titles(x: &Expanded) -> Vec<(String, String)> {
        x.events
            .iter()
            .map(|e| {
                let t = DateTime::<Utc>::from_timestamp(e.start, 0)
                    .unwrap()
                    .with_timezone(&Chicago);
                (t.format("%m-%d %H:%M").to_string(), e.title.clone())
            })
            .collect()
    }

    #[test]
    fn weekly_rule_with_exdate_and_override() {
        let f = parse(
            &cal("BEGIN:VEVENT\nUID:standup\nSUMMARY:Standup\nDTSTART;TZID=America/Chicago:20261102T093000\nDTEND;TZID=America/Chicago:20261102T094500\nRRULE:FREQ=WEEKLY;UNTIL=20261231T000000Z;BYDAY=MO,TU,WE,TH,FR\nEXDATE;TZID=America/Chicago:20261111T093000\nEND:VEVENT\nBEGIN:VEVENT\nUID:standup\nSUMMARY:Standup (moved)\nRECURRENCE-ID;TZID=America/Chicago:20261112T093000\nDTSTART;TZID=America/Chicago:20261112T110000\nDTEND;TZID=America/Chicago:20261112T111500\nEND:VEVENT\nBEGIN:VEVENT\nUID:standup\nRECURRENCE-ID;TZID=America/Chicago:20261113T093000\nDTSTART;TZID=America/Chicago:20261113T093000\nSTATUS:CANCELLED\nEND:VEVENT"),
            None,
        );
        let x = expand(&f, Chicago, at("2026-11-10 00:00"), at("2026-11-17 00:00"));
        assert_eq!(
            titles(&x),
            vec![
                ("11-10 09:30".into(), "Standup".into()),
                ("11-12 11:00".into(), "Standup (moved)".into()),
                ("11-16 09:30".into(), "Standup".into()),
            ]
        );
        assert_eq!(x.events[0].end - x.events[0].start, 15 * 60);
        // Each occurrence knows its original start; the moved one keeps
        // the time it was moved from.
        assert_eq!(x.events[0].recur, Some(at("2026-11-10 09:30")));
        assert_eq!(x.events[1].recur, Some(at("2026-11-12 09:30")));
    }

    #[test]
    fn other_zones_follow_their_own_dst() {
        // New York 10:00 is Chicago 09:00 on both sides of a DST change.
        let f = parse(
            &cal("BEGIN:VEVENT\nUID:ny\nSUMMARY:NY sync\nDTSTART;TZID=America/New_York:20261026T100000\nDTEND;TZID=America/New_York:20261026T103000\nRRULE:FREQ=WEEKLY;BYDAY=MO\nEND:VEVENT"),
            None,
        );
        let x = expand(&f, Chicago, at("2026-10-26 00:00"), at("2026-11-10 00:00"));
        assert_eq!(
            titles(&x),
            vec![
                ("10-26 09:00".into(), "NY sync".into()),
                ("11-02 09:00".into(), "NY sync".into()),
                ("11-09 09:00".into(), "NY sync".into()),
            ]
        );
    }

    #[test]
    fn utc_floating_and_all_day() {
        let f = parse(
            &cal("BEGIN:VEVENT\nUID:u\nSUMMARY:UTC\nDTSTART:20261110T180000Z\nDTEND:20261110T183000Z\nEND:VEVENT\nBEGIN:VEVENT\nUID:f\nSUMMARY:Floating\nDTSTART:20261110T080000\nDURATION:PT45M\nEND:VEVENT\nBEGIN:VEVENT\nUID:a\nSUMMARY:Holiday\nDTSTART;VALUE=DATE:20261110\nDTEND;VALUE=DATE:20261112\nEND:VEVENT"),
            None,
        );
        let x = expand(&f, Chicago, at("2026-11-10 00:00"), at("2026-11-11 00:00"));
        assert_eq!(
            titles(&x),
            vec![
                ("11-10 00:00".into(), "Holiday".into()),
                ("11-10 08:00".into(), "Floating".into()),
                ("11-10 12:00".into(), "UTC".into()),
            ]
        );
        assert!(x.events[0].all_day);
        assert_eq!(x.events[0].end, at("2026-11-12 00:00"));
        assert_eq!(x.events[1].end - x.events[1].start, 45 * 60);
        // Single events are not occurrences of anything.
        assert!(x.events.iter().all(|e| e.recur.is_none()));
    }

    #[test]
    fn cancelled_and_declined_are_dropped() {
        let f = parse(
            &cal("X-WR-CALNAME:me@example.com\nBEGIN:VEVENT\nUID:c\nSUMMARY:Gone\nSTATUS:CANCELLED\nDTSTART:20261110T180000Z\nEND:VEVENT\nBEGIN:VEVENT\nUID:d\nSUMMARY:Declined\nDTSTART:20261110T190000Z\nATTENDEE;PARTSTAT=DECLINED:mailto:me@example.com\nEND:VEVENT\nBEGIN:VEVENT\nUID:k\nSUMMARY:Kept\nDTSTART:20261110T200000Z\nATTENDEE;PARTSTAT=DECLINED:mailto:you@example.com\nEND:VEVENT"),
            None,
        );
        let x = expand(&f, Chicago, at("2026-11-10 00:00"), at("2026-11-11 00:00"));
        assert_eq!(titles(&x), vec![("11-10 14:00".into(), "Kept".into())]);
    }

    #[test]
    fn declining_one_instance_keeps_the_series() {
        let f = parse(
            &cal("X-WR-CALNAME:me@example.com\nBEGIN:VEVENT\nUID:s\nSUMMARY:Sync\nDTSTART;TZID=America/Chicago:20261109T130000\nDTEND;TZID=America/Chicago:20261109T133000\nRRULE:FREQ=DAILY;COUNT=3\nEND:VEVENT\nBEGIN:VEVENT\nUID:s\nSUMMARY:Sync\nRECURRENCE-ID;TZID=America/Chicago:20261110T130000\nDTSTART;TZID=America/Chicago:20261110T130000\nDTEND;TZID=America/Chicago:20261110T133000\nATTENDEE;PARTSTAT=DECLINED:mailto:me@example.com\nEND:VEVENT"),
            None,
        );
        let x = expand(&f, Chicago, at("2026-11-09 00:00"), at("2026-11-12 00:00"));
        assert_eq!(
            titles(&x),
            vec![
                ("11-09 13:00".into(), "Sync".into()),
                ("11-11 13:00".into(), "Sync".into())
            ]
        );
    }

    #[test]
    fn until_in_local_time_and_dates() {
        // A local UNTIL and an all-day series ending on a date.
        let f = parse(
            &cal("BEGIN:VEVENT\nUID:l\nSUMMARY:Local until\nDTSTART;TZID=America/Chicago:20261109T100000\nRRULE:FREQ=DAILY;UNTIL=20261110T100000\nEND:VEVENT\nBEGIN:VEVENT\nUID:d\nSUMMARY:Trip\nDTSTART;VALUE=DATE:20261109\nRRULE:FREQ=DAILY;UNTIL=20261110\nEND:VEVENT"),
            None,
        );
        let x = expand(&f, Chicago, at("2026-11-09 00:00"), at("2026-11-13 00:00"));
        assert_eq!(
            titles(&x),
            vec![
                ("11-09 00:00".into(), "Trip".into()),
                ("11-09 10:00".into(), "Local until".into()),
                ("11-10 00:00".into(), "Trip".into()),
                ("11-10 10:00".into(), "Local until".into()),
            ]
        );
    }

    #[test]
    fn an_old_series_still_reaches_today() {
        let f = parse(
            &cal("BEGIN:VEVENT\nUID:o\nSUMMARY:Old daily\nDTSTART:20160104T150000Z\nDTEND:20160104T151500Z\nRRULE:FREQ=DAILY\nEND:VEVENT"),
            None,
        );
        let x = expand(&f, Chicago, at("2026-11-10 00:00"), at("2026-11-11 00:00"));
        assert_eq!(titles(&x), vec![("11-10 09:00".into(), "Old daily".into())]);
    }

    #[test]
    fn a_bad_rule_shows_once() {
        let f = parse(
            &cal("BEGIN:VEVENT\nUID:b\nSUMMARY:Odd\nDTSTART:20261110T150000Z\nRRULE:FREQ=SOMETIMES\nEND:VEVENT"),
            None,
        );
        let x = expand(&f, Chicago, at("2026-11-10 00:00"), at("2026-11-11 00:00"));
        assert_eq!(x.bad_rules, 1);
        assert_eq!(x.events.len(), 1);
    }

    fn one(body: &str, from: &str, to: &str) -> Expanded {
        let f = parse(
            &cal(&format!(
                "BEGIN:VEVENT\nUID:x\nSUMMARY:X\n{body}\nEND:VEVENT"
            )),
            None,
        );
        expand(&f, Chicago, at(from), at(to))
    }

    fn starts(x: &Expanded) -> Vec<String> {
        titles(x).into_iter().map(|(t, _)| t).collect()
    }

    #[test]
    fn rules_that_would_hang_or_panic_show_once() {
        for rule in [
            "FREQ=MINUTELY;BYSECOND=0;BYSETPOS=2",
            "FREQ=SECONDLY",
            "FREQ=MINUTELY",
            "FREQ=HOURLY;BYSETPOS=2",
            "FREQ=WEEKLY;BYDAY=\u{2013}O",
            "FREQ=DAILY;INTERVAL=0",
            "FREQ=DAILY;COUNT=0",
            "FREQ=DAILY;BYMONTH=2;BYMONTHDAY=30",
            "FREQ=YEARLY;BYHOUR=0,1,2,3,4,5,6,7;BYMINUTE=0,1,2,3,4,5,6,7,8,9;BYSECOND=0,1,2,3",
        ] {
            let x = one(
                &format!("DTSTART:20261110T150000Z\nRRULE:{rule}"),
                "2026-11-10 00:00",
                "2026-11-12 00:00",
            );
            assert_eq!(x.bad_rules, 1, "{rule}");
            assert_eq!(starts(&x), vec!["11-10 09:00"], "{rule}");
        }
    }

    #[test]
    fn an_old_hourly_series_reaches_today() {
        let x = one(
            "DTSTART;TZID=America/Chicago:20200101T003000\nRRULE:FREQ=HOURLY;INTERVAL=6",
            "2026-11-10 00:00",
            "2026-11-11 00:00",
        );
        assert_eq!(x.bad_rules, 0);
        assert_eq!(
            starts(&x),
            vec!["11-10 00:30", "11-10 06:30", "11-10 12:30", "11-10 18:30"]
        );
    }

    #[test]
    fn dtstart_counts_even_outside_the_rule() {
        let x = one(
            "DTSTART;TZID=America/Chicago:20261103T090000\nRRULE:FREQ=WEEKLY;BYDAY=TH;COUNT=3",
            "2026-11-01 00:00",
            "2026-11-30 00:00",
        );
        assert_eq!(starts(&x)[0], "11-03 09:00");
        assert_eq!(starts(&x)[1], "11-05 09:00");
    }

    #[test]
    fn rfc7529_and_x_parts_do_not_cost_the_series() {
        let x = one(
            "DTSTART;TZID=America/Chicago:20261103T090000\nRRULE:RSCALE=GREGORIAN;FREQ=WEEKLY;SKIP=OMIT;X-A=1",
            "2026-11-09 00:00",
            "2026-11-18 00:00",
        );
        assert_eq!(starts(&x), vec!["11-10 09:00", "11-17 09:00"]);
        assert_eq!(x.bad_rules, 0);
    }

    #[test]
    fn an_all_day_until_is_a_date() {
        let x = one(
            "DTSTART;VALUE=DATE:20261103\nRRULE:FREQ=DAILY;UNTIL=20261105T000000Z",
            "2026-11-01 00:00",
            "2026-11-10 00:00",
        );
        assert_eq!(
            starts(&x),
            vec!["11-03 00:00", "11-04 00:00", "11-05 00:00"]
        );
    }

    #[test]
    fn exceptions_are_read_in_the_series_zone() {
        // 08:00 Tokyo is 17:00 the day before in Chicago.
        let x = one(
            "DTSTART;TZID=Asia/Tokyo:20261109T080000\nRRULE:FREQ=DAILY\nEXDATE;VALUE=DATE:20261111",
            "2026-11-09 00:00",
            "2026-11-12 00:00",
        );
        assert_eq!(starts(&x), vec!["11-09 17:00", "11-11 17:00"]);
        let x = one(
            "DTSTART;TZID=America/New_York:20261109T100000\nRRULE:FREQ=DAILY;COUNT=3\nEXDATE:20261110T100000",
            "2026-11-09 00:00",
            "2026-11-13 00:00",
        );
        assert_eq!(starts(&x), vec!["11-09 09:00", "11-11 09:00"]);
    }

    #[test]
    fn the_newest_copy_wins() {
        let two = |a: &str, b: &str| {
            let f = parse(
                &cal(&format!("BEGIN:VEVENT\nUID:x\nSUMMARY:Old\nSEQUENCE:1\nDTSTART:20261110T150000Z\n{a}\nEND:VEVENT\nBEGIN:VEVENT\nUID:x\nSUMMARY:New\n{b}\nEND:VEVENT")),
                None,
            );
            titles(&expand(
                &f,
                Chicago,
                at("2026-11-10 00:00"),
                at("2026-11-11 00:00"),
            ))
        };
        assert_eq!(
            two("", "SEQUENCE:2\nDTSTART:20261110T160000Z"),
            vec![("11-10 10:00".to_string(), "New".to_string())]
        );
        assert_eq!(
            two("", "SEQUENCE:0\nDTSTART:20261110T160000Z"),
            vec![("11-10 09:00".to_string(), "Old".to_string())]
        );
        assert!(two("", "SEQUENCE:2\nSTATUS:CANCELLED\nDTSTART:20261110T150000Z").is_empty());
        // Nothing says which is newer: show both.
        assert_eq!(two("", "SEQUENCE:1\nDTSTART:20261110T160000Z").len(), 2);
    }

    #[test]
    fn this_and_future_moves_the_rest() {
        let f = parse(
            &cal("BEGIN:VEVENT\nUID:x\nSUMMARY:Sync\nDTSTART;TZID=America/Chicago:20261014T100000\nDTEND;TZID=America/Chicago:20261014T103000\nRRULE:FREQ=WEEKLY\nEND:VEVENT\nBEGIN:VEVENT\nUID:x\nSUMMARY:Sync (later)\nRECURRENCE-ID;RANGE=THISANDFUTURE;TZID=America/Chicago:20261028T100000\nDTSTART;TZID=America/Chicago:20261028T150000\nDTEND;TZID=America/Chicago:20261028T160000\nEND:VEVENT"),
            None,
        );
        let x = expand(&f, Chicago, at("2026-10-20 00:00"), at("2026-11-12 00:00"));
        assert_eq!(
            titles(&x),
            vec![
                ("10-21 10:00".into(), "Sync".into()),
                ("10-28 15:00".into(), "Sync (later)".into()),
                // Across the end of DST: still 15:00.
                ("11-04 15:00".into(), "Sync (later)".into()),
                ("11-11 15:00".into(), "Sync (later)".into()),
            ]
        );
        assert_eq!(x.events[2].end - x.events[2].start, 3600);
        assert_eq!(x.events[2].recur, Some(at("2026-11-04 10:00")));
    }

    #[test]
    fn an_instance_silent_about_it_follows_its_series() {
        let f = parse(
            &cal("X-WR-CALNAME:me@example.com\nBEGIN:VEVENT\nUID:x\nSUMMARY:Sync\nDTSTART:20261109T150000Z\nDTEND:20261109T153000Z\nRRULE:FREQ=DAILY\nATTENDEE;PARTSTAT=DECLINED:mailto:me@example.com\nATTENDEE:mailto:you@example.com\nEND:VEVENT\nBEGIN:VEVENT\nUID:x\nRECURRENCE-ID:20261110T150000Z\nDTSTART:20261110T160000Z\nEND:VEVENT\nBEGIN:VEVENT\nUID:x\nRECURRENCE-ID:20261111T150000Z\nDTSTART:20261111T160000Z\nATTENDEE;PARTSTAT=ACCEPTED:mailto:me@example.com\nEND:VEVENT"),
            None,
        );
        let x = expand(&f, Chicago, at("2026-11-09 00:00"), at("2026-11-13 00:00"));
        assert_eq!(starts(&x), vec!["11-11 10:00"]);
        // It gave no end: the series' half hour.
        assert_eq!(x.events[0].end - x.events[0].start, 1800);
    }

    #[test]
    fn lengths_follow_the_clock() {
        // First held on the night DST ends: 22:00 to 06:00 every week.
        let x = one(
            "DTSTART;TZID=America/Chicago:20261031T220000\nDTEND;TZID=America/Chicago:20261101T060000\nRRULE:FREQ=WEEKLY",
            "2026-10-31 12:00",
            "2026-11-08 12:00",
        );
        let ends: Vec<i64> = x.events.iter().map(|e| e.end).collect();
        assert_eq!(ends, vec![at("2026-11-01 06:00"), at("2026-11-08 06:00")]);
        let x = one(
            "DTSTART:20261110T150000Z\nDTEND:20261110T153000Z\nRDATE;VALUE=PERIOD:20261111T150000Z/PT3H,20261112T150000Z/20261112T170000Z",
            "2026-11-10 00:00",
            "2026-11-13 00:00",
        );
        let mins: Vec<i64> = x.events.iter().map(|e| (e.end - e.start) / 60).collect();
        assert_eq!(mins, vec![30, 180, 120]);
    }

    #[test]
    fn an_unanswered_invitation_is_a_meeting() {
        let f = parse(
            &cal("X-WR-CALNAME:me@example.com\nBEGIN:VEVENT\nUID:a\nSUMMARY:A\nDTSTART:20261110T150000Z\nATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@example.com\nEND:VEVENT\nBEGIN:VEVENT\nUID:b\nSUMMARY:B\nDTSTART:20261110T160000Z\nATTENDEE;PARTSTAT=ACCEPTED:mailto:me@example.com\nEND:VEVENT\nBEGIN:VEVENT\nUID:c\nSUMMARY:C\nDTSTART:20261110T170000Z\nORGANIZER:mailto:boss@example.com\nATTENDEE;PARTSTAT=ACCEPTED:mailto:me@example.com\nEND:VEVENT"),
            None,
        );
        let x = expand(&f, Chicago, at("2026-11-10 00:00"), at("2026-11-11 00:00"));
        let own: Vec<bool> = x.events.iter().map(|e| e.own).collect();
        assert_eq!(own, vec![false, true, false]);
    }

    #[test]
    fn warnings_say_what_was_not_understood() {
        let f = parse(
            &cal("BEGIN:VEVENT\nUID:a\nDTSTART;TZID=Mars/Olympus:20261110T150000\nRRULE:FREQ=SOMETIMES\nEND:VEVENT\nBEGIN:VEVENT\nUID:b\nEND:VEVENT"),
            None,
        );
        let x = expand(&f, Chicago, at("2026-11-10 00:00"), at("2026-11-11 00:00"));
        assert_eq!(
            warnings(&f, &x),
            vec![
                "1 repeat rule could not be followed: shown only at the start",
                "1 event without a start",
                "1 unknown time zone read as local time: Mars/Olympus",
            ]
        );
        assert!(warnings(&Feed::default(), &Expanded::default()).is_empty());
    }

    #[test]
    fn windows() {
        let (from, to) = window(at("2026-11-10 12:50"), Chicago, 1, 14);
        assert_eq!(from, at("2026-11-09 00:00"));
        assert_eq!(to, at("2026-11-25 00:00"));
    }

    #[test]
    fn away_matches_owned_events_and_ignores_coworker_invites() {
        let body = "\
X-WR-CALNAME:me@example.com
BEGIN:VEVENT
UID:my-pto
SUMMARY:Nate PTO
DTSTART;VALUE=DATE:20261221
DTEND;VALUE=DATE:20261223
END:VEVENT
BEGIN:VEVENT
UID:my-ooo
SUMMARY:Out of office
DTSTART;TZID=America/Chicago:20261221T090000
DTEND;TZID=America/Chicago:20261221T170000
END:VEVENT
BEGIN:VEVENT
UID:coworker
SUMMARY:Alex PTO
TRANSP:TRANSPARENT
ORGANIZER:mailto:alex@example.com
ATTENDEE;PARTSTAT=ACCEPTED:mailto:me@example.com
DTSTART;VALUE=DATE:20261221
DTEND;VALUE=DATE:20261222
END:VEVENT
BEGIN:VEVENT
UID:series
SUMMARY:Team OOO
ORGANIZER:mailto:boss@example.com
DTSTART;TZID=America/Chicago:20261214T090000
DTEND;TZID=America/Chicago:20261214T100000
RRULE:FREQ=WEEKLY
END:VEVENT
BEGIN:VEVENT
UID:series
RECURRENCE-ID;TZID=America/Chicago:20261221T090000
DTSTART;TZID=America/Chicago:20261221T100000
DTEND;TZID=America/Chicago:20261221T110000
END:VEVENT";
        let f = parse(&cal(body), None);
        let pats = vec!["PTO".into(), "OOO".into(), "Out of office".into()];
        let x = expand_with(
            &f,
            Chicago,
            at("2026-12-21 00:00"),
            at("2026-12-22 00:00"),
            &pats,
        );
        let by_uid = |id: &str| x.events.iter().find(|e| e.uid == id).unwrap();
        assert!((by_uid("my-pto").away, by_uid("my-pto").own) == (true, true));
        assert!((by_uid("my-ooo").away, by_uid("my-ooo").own) == (true, true));
        assert!(!by_uid("coworker").away);
        assert!(by_uid("coworker").own);
        // Moved instance inherits external organizer from its master series.
        assert!(!by_uid("series").away);
        assert!(!by_uid("series").own);
    }

    #[test]
    fn away_feed_matches_external_organizer_and_prefixes_uid() {
        let body = "\
BEGIN:VEVENT
UID:abc123@google.com
SUMMARY:Nate PTO
ORGANIZER:mailto:hr@example.com
DTSTART;VALUE=DATE:20261221
DTEND;VALUE=DATE:20261223
END:VEVENT
BEGIN:VEVENT
UID:other1@google.com
SUMMARY:Alex PTO
ORGANIZER:mailto:hr@example.com
DTSTART;VALUE=DATE:20261221
DTEND;VALUE=DATE:20261222
END:VEVENT
BEGIN:VEVENT
UID:other2@google.com
SUMMARY:Sarah Vacation
DTSTART;VALUE=DATE:20261221
DTEND;VALUE=DATE:20261222
END:VEVENT
BEGIN:VEVENT
UID:gone@google.com
SUMMARY:Nate PTO
STATUS:CANCELLED
DTSTART;VALUE=DATE:20261221
DTEND;VALUE=DATE:20261222
END:VEVENT";
        let f = parse(&cal(body), None);
        let x = expand_away_feed(
            &f,
            Chicago,
            at("2026-12-21 00:00"),
            at("2026-12-22 00:00"),
            &["nate pto".into()],
            0,
        );
        assert_eq!(x.events.len(), 1);
        let e = &x.events[0];
        assert_eq!(e.title, "Nate PTO");
        assert!(e.away);
        assert!(e.own);
        assert_eq!(e.uid, "away-0:abc123");
        assert_eq!(crate::links::google_id(&e.uid), None);
    }

    #[test]
    fn moved_occurrence_inherits_organizer_and_attendees_and_round_trips_json() {
        let body = "\
BEGIN:VEVENT
UID:series-1@example.com
SUMMARY:Weekly Sync
ORGANIZER;CN=Lead:mailto:lead@example.com
ATTENDEE;CN=Alice:mailto:alice@example.com
ATTENDEE;CN=Bob:mailto:bob@example.com
DTSTART:20261110T150000Z
DTEND:20261110T153000Z
RRULE:FREQ=WEEKLY;COUNT=2
END:VEVENT
BEGIN:VEVENT
UID:series-1@example.com
RECURRENCE-ID:20261117T150000Z
DTSTART:20261117T160000Z
DTEND:20261117T163000Z
END:VEVENT";
        let f = parse(&cal(body), Some("alice@example.com"));
        let x = expand(&f, Chicago, at("2026-11-09 00:00"), at("2026-11-20 00:00"));
        assert_eq!(x.events.len(), 2);
        for ev in &x.events {
            assert_eq!(
                ev.organizer.as_ref().and_then(|a| a.name.as_deref()),
                Some("Lead")
            );
            assert_eq!(ev.attendees.len(), 2);
            let json = serde_json::to_string(ev).unwrap();
            let back: Event = serde_json::from_str(&json).unwrap();
            assert_eq!(&back, ev);
        }
    }

    #[test]
    fn until_before_window_short_circuits_without_walking() {
        // 1800 to 2020 daily exceeds MAX_STEPS (50,000), so without the
        // UNTIL < from short-circuit rule_starts would return None (bad_rules == 1).
        let x = one(
            "DTSTART:18000101T120000Z\nRRULE:FREQ=DAILY;UNTIL=20200101T120000Z",
            "2026-11-09 00:00",
            "2026-11-25 00:00",
        );
        assert_eq!(x.bad_rules, 0);
        assert!(x.events.is_empty());
    }

    #[test]
    fn away_feed_prefilters_before_expanding() {
        let body = "\
BEGIN:VEVENT
UID:match-1
SUMMARY:Nate PTO
DTSTART;VALUE=DATE:20261221
DTEND;VALUE=DATE:20261222
END:VEVENT
BEGIN:VEVENT
UID:unrelated-bad
SUMMARY:Other Person
DTSTART:20261221T100000Z
RRULE:FREQ=SOMETIMES
END:VEVENT";
        let f = parse(&cal(body), None);
        let x = expand_away_feed(
            &f,
            Chicago,
            at("2026-12-21 00:00"),
            at("2026-12-22 00:00"),
            &["nate pto".into()],
            1,
        );
        assert_eq!(x.bad_rules, 0);
        assert_eq!(x.events.len(), 1);
        assert_eq!(x.events[0].uid, "away-1:match-1");
    }

    #[test]
    fn shrink_feed_prunes_old_singles_and_clears_inactive_attendees() {
        let body = "\
BEGIN:VEVENT
UID:ancient
SUMMARY:Ancient
ORGANIZER:mailto:a@example.com
ATTENDEE:mailto:b@example.com
DTSTART:20200101T150000Z
DTEND:20200101T160000Z
END:VEVENT
BEGIN:VEVENT
UID:future
SUMMARY:Future
ORGANIZER:mailto:a@example.com
ATTENDEE:mailto:b@example.com
DTSTART:20270301T150000Z
DTEND:20270301T160000Z
END:VEVENT
BEGIN:VEVENT
UID:series
SUMMARY:Series
ORGANIZER:mailto:lead@example.com
ATTENDEE:mailto:b@example.com
DTSTART:20250101T150000Z
DTEND:20250101T160000Z
RRULE:FREQ=WEEKLY
END:VEVENT
BEGIN:VEVENT
UID:series
SUMMARY:Series (updated)
RECURRENCE-ID;RANGE=THISANDFUTURE:20260101T150000Z
ORGANIZER:mailto:newlead@example.com
ATTENDEE:mailto:c@example.com
DTSTART:20260101T153000Z
DTEND:20260101T163000Z
END:VEVENT";
        let mut f = parse(&cal(body), None);
        let active: HashSet<String> = ["series".to_string()].into_iter().collect();
        let from = at("2026-11-09 00:00");
        let to = at("2026-11-25 00:00");
        shrink_feed(&mut f, &active, Chicago, from, to, from - 410 * 86400);
        assert!(!f.events.iter().any(|e| e.uid == "ancient"));
        let future = f.events.iter().find(|e| e.uid == "future").unwrap();
        assert!(future.organizer.is_none() && future.attendees.is_empty());
        let series = f
            .events
            .iter()
            .find(|e| e.uid == "series" && e.recurrence_id.is_none())
            .unwrap();
        assert!(series.organizer.is_some() && series.attendees.len() == 1);
        let taf = f
            .events
            .iter()
            .find(|e| e.uid == "series" && e.this_and_future)
            .unwrap();
        assert_eq!(
            taf.organizer.as_ref().map(|a| a.email.as_str()),
            Some("newlead@example.com")
        );
        assert_eq!(taf.attendees.len(), 1);
    }
}
