//! A small iCalendar (RFC 5545) reader, enough for a calendar feed: it
//! unfolds lines, splits properties into name, parameters and value, and
//! collects each top-level `VEVENT` into a [`RawEvent`]. Zones come from
//! their names (see [`crate::zones`]), and components nested in an event are
//! skipped (a `VALARM` has its own `DESCRIPTION`).
//!
//! Everything here is a pure function over text, tested against samples in
//! `fixtures/`. A Google feed is several megabytes with years of history,
//! so the reader keeps only what the agenda needs: the description is
//! searched for a meeting link and then dropped.

use crate::links;
use crate::model::{Answer, Attendee};
use crate::zones;
use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use chrono_tz::Tz;
use std::collections::{HashMap, HashSet};

/// A date or time as the feed wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum When {
    /// `VALUE=DATE`: an all-day date.
    Date(NaiveDate),
    /// A time ending in `Z`.
    Utc(NaiveDateTime),
    /// A time with a `TZID` the zone database knows.
    Zoned(NaiveDateTime, Tz),
    /// A time with neither: the viewer's local time.
    Floating(NaiveDateTime),
}

impl When {
    pub fn is_date(&self) -> bool {
        matches!(self, When::Date(_))
    }

    /// The wall-clock time, ignoring the zone.
    pub fn naive(&self) -> NaiveDateTime {
        match *self {
            When::Date(d) => d.and_time(NaiveTime::MIN),
            When::Utc(t) | When::Zoned(t, _) | When::Floating(t) => t,
        }
    }
}

/// How long an `RDATE` period runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeriodEnd {
    At(When),
    Secs(i64),
}

/// One `VEVENT`, with values decoded but not yet placed in time.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawEvent {
    pub uid: String,
    pub summary: String,
    pub location: String,
    /// `CONFIRMED`, `TENTATIVE` or `CANCELLED`, upper case.
    pub status: String,
    pub dtstart: Option<When>,
    pub dtend: Option<When>,
    /// `DURATION` in seconds, when there is no `DTEND`.
    pub duration: Option<i64>,
    /// The `RRULE` value, without the `RRULE:` name.
    pub rrule: Option<String>,
    pub rdates: Vec<When>,
    /// The `RDATE`s given as periods, which have an end of their own.
    pub periods: Vec<(When, PeriodEnd)>,
    pub exdates: Vec<When>,
    pub recurrence_id: Option<When>,
    /// `RECURRENCE-ID;RANGE=THISANDFUTURE`: every later occurrence too.
    pub this_and_future: bool,
    /// `SEQUENCE`: of two copies of one event, the higher is the newer.
    pub sequence: i64,
    /// The owner's attendee entry says `PARTSTAT=DECLINED`.
    pub declined: bool,
    /// The owner's attendee entry says `TENTATIVE` or `NEEDS-ACTION`.
    pub answer: Answer,
    /// The owner is among the attendees.
    pub listed: bool,
    /// Attendees besides the owner, rooms and other resources left out. An
    /// organizer who is not the owner counts even when not listed: some
    /// feeds hide the guests or list only the owner.
    pub others: usize,
    /// `TRANSP:TRANSPARENT`: shown as free.
    pub transparent: bool,
    /// Organized by someone other than the calendar owner (excluding
    /// Google's unknown-organizer stand-in).
    pub external: bool,
    /// The meeting link and its kind (`zoom`, `meet`, ...).
    pub link: Option<String>,
    pub kind: Option<String>,
    /// The event organizer, when known and not Google's unknown stand-in.
    pub organizer: Option<Attendee>,
    /// Non-resource, non-declined attendees, deduplicated by email and capped.
    pub attendees: Vec<Attendee>,
}

/// What the reader found besides the events.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Feed {
    pub events: Vec<RawEvent>,
    /// `X-WR-CALNAME`: for a Google primary calendar, the owner's address.
    pub calname: Option<String>,
    /// The owner's address as the reader settled it: the one passed in,
    /// else `X-WR-CALNAME` when it is an address. For Google, the
    /// calendar's id.
    pub owner: Option<String>,
    /// `X-WR-TIMEZONE`: the calendar's own zone.
    pub timezone: Option<String>,
    /// TZIDs no zone was found for, read as local time.
    pub unknown_zones: Vec<String>,
    /// Events without a start that could be read.
    pub undated: usize,
}

/// A feed's bytes as text: a byte order mark dropped, folded lines joined
/// (before decoding, since a fold may split a character), and bytes that
/// are not UTF-8 replaced, so one bad byte costs one letter and not the
/// calendar. Consumes `bytes` in place so valid UTF-8 avoids copying. An
/// error says why the bytes are not a whole calendar; nothing from them is
/// in it.
pub fn decode(mut bytes: Vec<u8>) -> Result<String, String> {
    let start = if bytes.starts_with(b"\xef\xbb\xbf") {
        3
    } else {
        0
    };
    // Old Macs: CR alone ends a line.
    let cr_only = !bytes[start..].contains(&b'\n');
    let mut r = start;
    let mut w = 0;
    while r < bytes.len() {
        match bytes[r] {
            b'\r' if bytes.get(r + 1) == Some(&b'\n') => {
                r += 1;
                continue;
            }
            b'\r' | b'\n' if bytes[r] == b'\n' || cr_only => {
                if matches!(bytes.get(r + 1), Some(b' ' | b'\t')) && w > 0 {
                    r += 2;
                    continue;
                }
                bytes[w] = b'\n';
                w += 1;
            }
            c => {
                if w != r {
                    bytes[w] = c;
                }
                w += 1;
            }
        }
        r += 1;
    }
    bytes.truncate(w);
    let text = match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    complete(&text)?;
    Ok(text)
}

/// Whether `text` has any carriage returns or folded continuation lines.
fn needs_unfold(text: &str) -> bool {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\r' => return true,
            b'\n' if matches!(b.get(i + 1), Some(b' ' | b'\t')) => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

/// Whether a text is a whole calendar: it opens with `BEGIN:VCALENDAR` and
/// every one is closed. A sign-in page, an empty answer or a download cut
/// short must never pass for an empty calendar.
fn complete(text: &str) -> Result<(), String> {
    let is = |l: &str, want: &str| l.trim().eq_ignore_ascii_case(want);
    let first = text.lines().find(|l| !l.trim().is_empty());
    match first {
        None => return Err("the calendar is empty".into()),
        Some(l) if !is(l, "BEGIN:VCALENDAR") => {
            return Err("the answer is not a calendar (a sign-in page?)".into())
        }
        Some(_) => {}
    }
    let (mut open, mut closed) = (0, 0);
    for l in text.lines() {
        if is(l, "BEGIN:VCALENDAR") {
            open += 1;
        } else if is(l, "END:VCALENDAR") {
            closed += 1;
        }
    }
    if closed < open {
        return Err("the calendar is cut short".into());
    }
    Ok(())
}

/// Joins folded lines (a line starting with a space or a tab continues the
/// previous one) and normalizes line ends to `\n`.
pub fn unfold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut lines = text.split('\n').peekable();
    while let Some(line) = lines.next() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let cont = line.starts_with(' ') || line.starts_with('\t');
        if cont && !out.is_empty() {
            // Continuation: drop the one leading whitespace character and
            // the line break before it.
            if out.ends_with('\n') {
                out.pop();
            }
            out.push_str(&line[1..]);
        } else {
            out.push_str(line);
        }
        if lines.peek().is_some() {
            out.push('\n');
        }
    }
    out
}

/// One content line: `NAME;PARAM=VALUE;PARAM="Q:V":value`.
#[derive(Debug, Clone, PartialEq)]
pub struct Prop<'a> {
    pub name: &'a str,
    pub params: Vec<(&'a str, &'a str)>,
    pub value: &'a str,
}

impl<'a> Prop<'a> {
    pub fn param(&self, name: &str) -> Option<&'a str> {
        self.params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| *v)
    }
}

/// Splits a content line. Parameter values may be quoted and contain `:`
/// and `;`, so the split respects quotes.
pub fn prop(line: &str) -> Option<Prop<'_>> {
    let bytes = line.as_bytes();
    let mut in_q = false;
    let mut first_semi = None;
    let mut colon = None;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'"' => in_q = !in_q,
            b':' if !in_q => {
                colon = Some(i);
                break;
            }
            b';' if !in_q && first_semi.is_none() => first_semi = Some(i),
            _ => {}
        }
    }
    let colon = colon?;
    let Some(name_end) = first_semi else {
        let name = &line[..colon];
        if name.is_empty() {
            return None;
        }
        return Some(Prop {
            name,
            params: Vec::new(),
            value: &line[colon + 1..],
        });
    };
    let name = &line[..name_end];
    if name.is_empty() {
        return None;
    }
    let mut params = Vec::new();
    let param_start = name_end + 1;
    let mut start = param_start;
    let mut in_q = false;
    for (i, &b) in bytes[param_start..colon].iter().enumerate() {
        let idx = param_start + i;
        match b {
            b'"' => in_q = !in_q,
            b';' if !in_q => {
                if let Some((k, v)) = line[start..idx].split_once('=') {
                    params.push((k, v.trim_matches('"')));
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    if let Some((k, v)) = line[start..colon].split_once('=') {
        params.push((k, v.trim_matches('"')));
    }
    Some(Prop {
        name,
        params,
        value: &line[colon + 1..],
    })
}

/// Decodes a TEXT value: `\n`, `\,`, `\;` and `\\`.
pub fn unescape(s: &str) -> String {
    if !s.contains('\\') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// A TEXT value for one line of a bar: control characters (a title can
/// carry a line break) become spaces and direction overrides are dropped.
fn one_line(s: &str) -> String {
    unescape(s)
        .chars()
        .filter(|c| !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

/// The zones of one feed, each name looked up once.
#[derive(Debug, Default)]
pub struct Zones {
    /// What the feed's own `VTIMEZONE`s describe.
    described: HashMap<String, Tz>,
    seen: HashMap<String, Option<Tz>>,
    pub unknown: Vec<String>,
}

impl Zones {
    /// `text` is the unfolded feed.
    pub fn of(text: &str) -> Zones {
        Zones {
            described: zones::described(text),
            ..Zones::default()
        }
    }

    fn get(&mut self, id: &str) -> Option<Tz> {
        if let Some(z) = self.seen.get(id) {
            return *z;
        }
        let z = zones::zone(id)
            .or_else(|| self.described.get(id.trim()).copied())
            .or_else(|| zones::fixed(id));
        if z.is_none() {
            self.unknown.push(id.to_string());
        }
        self.seen.insert(id.to_string(), z);
        z
    }
}

fn date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.get(..8)?, "%Y%m%d").ok()
}

fn datetime(s: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(s.get(..15)?, "%Y%m%dT%H%M%S").ok()
}

/// One date or date-time value with its `TZID` and `VALUE` parameters.
pub fn when(value: &str, tzid: Option<&str>, is_date: bool, zones: &mut Zones) -> Option<When> {
    let v = value.trim();
    if is_date || (v.len() == 8 && !v.contains('T')) {
        return date(v).map(When::Date);
    }
    let t = datetime(v)?;
    if v.ends_with('Z') || v.ends_with('z') {
        return Some(When::Utc(t));
    }
    match tzid {
        Some(id) => Some(match zones.get(id) {
            Some(z) => When::Zoned(t, z),
            None => When::Floating(t),
        }),
        None => Some(When::Floating(t)),
    }
}

/// `start/end` or `start/duration`: an `RDATE` period.
fn period(value: &str, tzid: Option<&str>, zones: &mut Zones) -> Option<(When, PeriodEnd)> {
    let (start, end) = value.split_once('/')?;
    let start = when(start, tzid, false, zones)?;
    let end = match duration(end) {
        Some(secs) => PeriodEnd::Secs(secs),
        None => PeriodEnd::At(when(end, tzid, false, zones)?),
    };
    Some((start, end))
}

/// A list property (`EXDATE`, `RDATE`): comma-separated values sharing the
/// parameters.
fn whens(p: &Prop, zones: &mut Zones) -> Vec<When> {
    let is = |v: &str| p.param("VALUE").is_some_and(|x| x.eq_ignore_ascii_case(v));
    let (is_date, is_period) = (is("DATE"), is("PERIOD"));
    p.value
        .split(',')
        .filter_map(|v| {
            let v = if is_period { v.split('/').next()? } else { v };
            when(v, p.param("TZID"), is_date, zones)
        })
        .collect()
}

/// `PT1H30M`, `P1D`, `-PT15M`: seconds.
pub fn duration(s: &str) -> Option<i64> {
    let s = s.trim();
    let (neg, s) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let s = s.strip_prefix('P')?;
    let mut total = 0i64;
    let mut num = String::new();
    let mut in_time = false;
    for c in s.chars() {
        match c {
            'T' => in_time = true,
            '0'..='9' => num.push(c),
            _ => {
                let n: i64 = num.parse().ok()?;
                num.clear();
                let unit = match (c, in_time) {
                    ('W', _) => 7 * 86400,
                    ('D', _) => 86400,
                    ('H', true) => 3600,
                    ('M', true) => 60,
                    ('S', true) => 1,
                    _ => return None,
                };
                total = total.checked_add(n.checked_mul(unit)?)?;
            }
        }
    }
    if !num.is_empty() {
        return None;
    }
    Some(if neg { -total } else { total })
}

/// The address in an attendee or organizer value, lower case.
pub fn address(value: &str) -> String {
    let v = value.trim();
    let v = v
        .get(..7)
        .filter(|p| p.eq_ignore_ascii_case("mailto:"))
        .map(|_| &v[7..])
        .unwrap_or(v);
    v.to_ascii_lowercase()
}

/// Reads a feed. `owner` is the calendar owner's address: their
/// `ATTENDEE` entry with `PARTSTAT=DECLINED` marks the event declined.
/// Without one, `X-WR-CALNAME` is used when it looks like an address.
pub fn parse(text: &str, owner: Option<&str>) -> Feed {
    if needs_unfold(text) {
        let unfolded = unfold(text);
        parse_unfolded(&unfolded, owner)
    } else {
        parse_unfolded(text, owner)
    }
}

/// Reads an already-unfolded feed (such as the output of [`decode`]).
pub fn parse_unfolded(text: &str, owner: Option<&str>) -> Feed {
    parse_unfolded_opts(text, owner, false)
}

/// Reads an already-unfolded away feed, skipping `LOCATION`, `DESCRIPTION`,
/// `ORGANIZER`, `ATTENDEE` and meeting-link parsing, and keeping only series
/// whose master or override matches one of `titles`.
pub fn parse_unfolded_away(text: &str, titles: &[String]) -> Feed {
    let pats = lower_patterns(titles);
    if pats.is_empty() {
        return Feed::default();
    }
    let mut feed = parse_unfolded_opts(text, None, true);
    retain_matching_series(&mut feed, &pats);
    feed
}

fn lower_patterns(titles: &[String]) -> Vec<String> {
    titles
        .iter()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect()
}

fn matches_any(summary: &str, pats: &[String]) -> bool {
    let lower = summary.to_lowercase();
    pats.iter().any(|p| lower.contains(p.as_str()))
}

/// Keeps every event whose series (master or any override sharing its UID)
/// has a summary matching one of `pats`.
fn retain_matching_series(feed: &mut Feed, pats: &[String]) {
    let matched: HashSet<String> = feed
        .events
        .iter()
        .filter(|e| !e.uid.is_empty() && matches_any(&e.summary, pats))
        .map(|e| e.uid.clone())
        .collect();
    feed.events.retain(|e| {
        if e.uid.is_empty() {
            matches_any(&e.summary, pats)
        } else {
            matched.contains(&e.uid)
        }
    });
    feed.events.shrink_to_fit();
}

fn is_date_prop(p: &Prop<'_>) -> bool {
    p.param("VALUE")
        .is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
}

fn parse_unfolded_opts(text: &str, owner: Option<&str>, minimal: bool) -> Feed {
    let mut feed = Feed::default();
    let mut owner = owner
        .map(|o| o.trim().to_ascii_lowercase())
        .filter(|o| !o.is_empty());
    // Components open around the current line, innermost last.
    let mut stack: Vec<&str> = vec![];
    let mut ev: Option<RawEvent> = None;
    let mut description = String::new();
    let mut conference: Option<String> = None;
    let mut organizer: Option<String> = None;
    let mut zones = Zones::of(text);

    for line in text.split('\n') {
        if line.is_empty() {
            continue;
        }
        let Some(p) = prop(line) else { continue };
        let name = p.name;
        if name.eq_ignore_ascii_case("BEGIN") {
            let comp = p.value.trim();
            if comp.eq_ignore_ascii_case("VEVENT") && stack.len() == 1 {
                ev = Some(RawEvent::default());
                description.clear();
                conference = None;
                organizer = None;
            }
            stack.push(comp);
            continue;
        }
        if name.eq_ignore_ascii_case("END") {
            let comp = stack.pop().unwrap_or_default();
            if comp.eq_ignore_ascii_case("VEVENT") && stack.len() == 1 {
                if let Some(mut e) = ev.take() {
                    if !minimal {
                        owner = owner.or_else(|| named_owner(&feed));
                        let external = owner.is_some()
                            && organizer.as_ref().is_some_and(|o| {
                                owner.as_ref() != Some(o) && o != UNKNOWN_ORGANIZER
                            });
                        e.external = external;
                        if e.others == 0 && external {
                            e.others = 1;
                        }
                        if let Some((link, kind)) =
                            links::find(conference.as_deref(), &e.location, &description)
                        {
                            e.link = Some(link);
                            e.kind = Some(kind.to_string());
                        }
                    }
                    if e.dtstart.is_none() {
                        feed.undated += 1;
                    }
                    feed.events.push(e);
                }
            }
            continue;
        }
        // Calendar-level properties.
        if stack.len() == 1 {
            if name.eq_ignore_ascii_case("X-WR-CALNAME") {
                feed.calname = Some(unescape(p.value));
            } else if name.eq_ignore_ascii_case("X-WR-TIMEZONE") {
                feed.timezone = Some(p.value.trim().to_string());
            }
            continue;
        }
        // Only the event's own properties, never a VALARM's.
        if stack.len() != 2 {
            continue;
        }
        let Some(e) = ev.as_mut() else { continue };
        match name.len() {
            3 if name.eq_ignore_ascii_case("UID") => e.uid = p.value.trim().to_string(),
            5 if name.eq_ignore_ascii_case("DTEND") => {
                e.dtend = when(p.value, p.param("TZID"), is_date_prop(&p), &mut zones);
            }
            5 if name.eq_ignore_ascii_case("RRULE") => e.rrule = Some(p.value.trim().to_string()),
            5 if name.eq_ignore_ascii_case("RDATE") => {
                e.rdates.extend(whens(&p, &mut zones));
                e.periods.extend(
                    p.value
                        .split(',')
                        .filter_map(|v| period(v, p.param("TZID"), &mut zones)),
                );
            }
            6 if name.eq_ignore_ascii_case("EXDATE") => e.exdates.extend(whens(&p, &mut zones)),
            6 if name.eq_ignore_ascii_case("STATUS") => {
                e.status = p.value.trim().to_ascii_uppercase();
            }
            6 if name.eq_ignore_ascii_case("TRANSP") => {
                e.transparent = p.value.trim().eq_ignore_ascii_case("TRANSPARENT");
            }
            7 if name.eq_ignore_ascii_case("SUMMARY") => e.summary = one_line(p.value),
            7 if name.eq_ignore_ascii_case("DTSTART") => {
                e.dtstart = when(p.value, p.param("TZID"), is_date_prop(&p), &mut zones);
            }
            8 if name.eq_ignore_ascii_case("DURATION") => e.duration = duration(p.value),
            8 if name.eq_ignore_ascii_case("SEQUENCE") => {
                e.sequence = p.value.trim().parse().unwrap_or(0);
            }
            8 if !minimal && name.eq_ignore_ascii_case("LOCATION") => {
                e.location = one_line(p.value);
            }
            8 if !minimal && name.eq_ignore_ascii_case("ATTENDEE") => {
                owner = owner.or_else(|| named_owner(&feed));
                let email = address(p.value);
                let resource = p.param("CUTYPE").is_some_and(|c| {
                    c.eq_ignore_ascii_case("RESOURCE") || c.eq_ignore_ascii_case("ROOM")
                });
                let partstat = p.param("PARTSTAT").unwrap_or_default();
                let is_declined = partstat.eq_ignore_ascii_case("DECLINED");
                let is_owner = owner.as_deref().is_some_and(|o| email == o);
                if is_owner {
                    e.listed = true;
                    if is_declined {
                        e.declined = true;
                    } else if partstat.eq_ignore_ascii_case("TENTATIVE") {
                        e.answer = Answer::Maybe;
                    } else if partstat.eq_ignore_ascii_case("NEEDS-ACTION") {
                        e.answer = Answer::Unanswered;
                    }
                } else if !resource {
                    e.others += 1;
                }
                if !resource
                    && !is_declined
                    && !email.is_empty()
                    && e.attendees.len() < MAX_ATTENDEES
                    && !e.attendees.iter().any(|a| a.email == email)
                {
                    let cn = p
                        .param("CN")
                        .map(one_line)
                        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&email));
                    e.attendees.push(Attendee { name: cn, email });
                }
            }
            9 if !minimal && name.eq_ignore_ascii_case("ORGANIZER") => {
                let email = address(p.value);
                organizer = Some(email.clone());
                if !email.is_empty() && email != UNKNOWN_ORGANIZER {
                    let cn = p
                        .param("CN")
                        .map(one_line)
                        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&email));
                    e.organizer = Some(Attendee { name: cn, email });
                }
            }
            11 if !minimal && name.eq_ignore_ascii_case("DESCRIPTION") => {
                description = unescape(p.value);
            }
            13 if name.eq_ignore_ascii_case("RECURRENCE-ID") => {
                e.recurrence_id = when(p.value, p.param("TZID"), is_date_prop(&p), &mut zones);
                e.this_and_future = p
                    .param("RANGE")
                    .is_some_and(|r| r.eq_ignore_ascii_case("THISANDFUTURE"));
            }
            19 if !minimal && name.eq_ignore_ascii_case("X-GOOGLE-CONFERENCE") => {
                conference = Some(p.value.trim().to_string());
            }
            _ => {}
        }
    }
    feed.unknown_zones = zones.unknown;
    feed.owner = owner.or_else(|| named_owner(&feed));
    feed
}

/// Google's stand-in for the organizer of an imported event.
const UNKNOWN_ORGANIZER: &str = "unknownorganizer@calendar.google.com";
/// Upper bound on retained attendees per event.
const MAX_ATTENDEES: usize = 32;

/// A Google primary calendar is named after its owner.
fn named_owner(feed: &Feed) -> Option<String> {
    feed.calname
        .as_deref()
        .filter(|c| c.contains('@'))
        .map(|c| c.trim().to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfolds_crlf_and_tabs() {
        let t = "SUMMARY:Long\r\n  title\r\n\t continued\r\nUID:1\r\n";
        assert_eq!(unfold(t), "SUMMARY:Long title continued\nUID:1\n");
    }

    #[test]
    fn splits_quoted_params() {
        let p = prop(r#"ATTENDEE;CN="Doe, Jane: PM";PARTSTAT=DECLINED:mailto:jane@example.com"#)
            .unwrap();
        assert_eq!(p.name, "ATTENDEE");
        assert_eq!(p.param("cn"), Some("Doe, Jane: PM"));
        assert_eq!(p.param("PARTSTAT"), Some("DECLINED"));
        assert_eq!(p.value, "mailto:jane@example.com");
        let p = prop("DTSTART;TZID=America/Chicago:20261110T090000").unwrap();
        assert_eq!(p.param("TZID"), Some("America/Chicago"));
        assert!(prop("garbage").is_none());
    }

    #[test]
    fn text_escapes() {
        assert_eq!(unescape(r"a\, b\; c\\d\ne"), "a, b; c\\d\ne");
    }

    #[test]
    fn values() {
        let mut u = Zones::default();
        assert_eq!(
            when("20261110", None, true, &mut u),
            Some(When::Date(NaiveDate::from_ymd_opt(2026, 11, 10).unwrap()))
        );
        assert!(matches!(
            when("20261110T180000Z", None, false, &mut u),
            Some(When::Utc(_))
        ));
        assert!(matches!(
            when("20261110T090000", Some("Europe/Kiev"), false, &mut u),
            Some(When::Zoned(_, _))
        ));
        assert!(matches!(
            when(
                "20261110T090000",
                Some("Central Standard Time"),
                false,
                &mut u
            ),
            Some(When::Zoned(_, chrono_tz::America::Chicago))
        ));
        assert!(matches!(
            when("20261110T090000", Some("Mars/Olympus"), false, &mut u),
            Some(When::Floating(_))
        ));
        assert_eq!(u.unknown, vec!["Mars/Olympus".to_string()]);
    }

    #[test]
    fn durations() {
        assert_eq!(duration("PT1H30M"), Some(5400));
        assert_eq!(duration("P1D"), Some(86400));
        assert_eq!(duration("P1W"), Some(604800));
        assert_eq!(duration("-PT15M"), Some(-900));
        assert_eq!(duration("PT"), Some(0));
        assert_eq!(duration("1H"), None);
        assert_eq!(duration("P9999999999999999W"), None);
    }

    #[test]
    fn only_a_whole_calendar_is_read() {
        let ok = b"\xef\xbb\xbfBEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n";
        assert_eq!(
            decode(ok.to_vec()).unwrap(),
            "BEGIN:VCALENDAR\nEND:VCALENDAR\n"
        );
        assert!(decode(b"".to_vec()).unwrap_err().contains("empty"));
        assert!(decode(b"<html>Sign in</html>".to_vec())
            .unwrap_err()
            .contains("not a calendar"));
        for cut in [
            "BEGIN:VCALENDAR\nBEGIN:VEVENT\nSUMM",
            "BEGIN:VCALENDAR\n",
            "BEGIN:VCALENDAR\nEND:VCALENDAR\nBEGIN:VCALENDAR\n",
        ] {
            assert!(decode(cut.as_bytes().to_vec())
                .unwrap_err()
                .contains("cut short"));
        }
        // Old line ends.
        let t = decode(b"BEGIN:VCALENDAR\rX-A:1\r 2\rEND:VCALENDAR\r".to_vec()).unwrap();
        assert!(t.contains("X-A:12\n"));
    }

    #[test]
    fn bad_bytes_cost_a_letter() {
        let mut b = b"BEGIN:VCALENDAR\nBEGIN:VEVENT\nSUMMARY:Caf".to_vec();
        b.push(0xe9);
        b.extend(b"\nDTSTART:20261110T150000Z\nEND:VEVENT\nEND:VCALENDAR\n");
        let f = parse_unfolded(&decode(b).unwrap(), None);
        assert_eq!(f.events[0].summary, "Caf\u{fffd}");
        // A fold in the middle of a character.
        let t = "BEGIN:VCALENDAR\r\nX-WR-CALNAME:Caf\u{e9}\r\nEND:VCALENDAR\r\n";
        let i = t.find('\u{e9}').unwrap() + 1;
        let mut b = t.as_bytes()[..i].to_vec();
        b.extend(b"\r\n ");
        b.extend(&t.as_bytes()[i..]);
        let f = parse_unfolded(&decode(b).unwrap(), None);
        assert_eq!(f.calname.as_deref(), Some("Caf\u{e9}"));
    }

    #[test]
    fn decode_reuses_valid_utf8_buffer_and_parse_unfolded_matches() {
        let raw = b"BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:u1\nSUMMARY:Clean\nDTSTART:20261110T150000Z\nEND:VEVENT\nEND:VCALENDAR\n".to_vec();
        let ptr = raw.as_ptr();
        let decoded = decode(raw).unwrap();
        assert_eq!(decoded.as_ptr(), ptr);
        assert!(!needs_unfold(&decoded));
        assert_eq!(parse_unfolded(&decoded, None), parse(&decoded, None));
        assert!(needs_unfold("A:1\r\nB:2"));
        assert!(needs_unfold("A:1\n 2"));
        assert!(needs_unfold("A:1\n\t2"));
    }

    #[test]
    fn prop_fast_path_and_away_series_filter() {
        let plain = prop("SUMMARY:Weekly sync").unwrap();
        assert_eq!(plain.name, "SUMMARY");
        assert!(plain.params.is_empty());
        assert_eq!(plain.value, "Weekly sync");
        let multi = prop(r#"ATTENDEE;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;CN="Doe, Jane: PM";PARTSTAT=ACCEPTED:mailto:jane@example.com"#).unwrap();
        assert_eq!(multi.params.len(), 4);
        assert_eq!(multi.param("PARTSTAT"), Some("ACCEPTED"));
        assert_eq!(multi.param("CN"), Some("Doe, Jane: PM"));
        assert!(prop(":missing-name").is_none());

        let cal = "\
BEGIN:VCALENDAR
BEGIN:VEVENT
UID:keep-master
SUMMARY:Nate PTO
LOCATION:Zoom
DESCRIPTION:https://zoom.us/j/123
ORGANIZER;CN=HR:mailto:hr@example.com
ATTENDEE;CN=Alice:mailto:alice@example.com
DTSTART;VALUE=DATE:20261221
DTEND;VALUE=DATE:20261222
RRULE:FREQ=DAILY;COUNT=2
END:VEVENT
BEGIN:VEVENT
UID:keep-master
RECURRENCE-ID;VALUE=DATE:20261222
DTSTART;VALUE=DATE:20261222
STATUS:CANCELLED
END:VEVENT
BEGIN:VEVENT
UID:keep-override
SUMMARY:Team Calendar
DTSTART;VALUE=DATE:20261221
DTEND;VALUE=DATE:20261222
RRULE:FREQ=WEEKLY
END:VEVENT
BEGIN:VEVENT
UID:keep-override
RECURRENCE-ID;VALUE=DATE:20261228
SUMMARY:Nate PTO
DTSTART;VALUE=DATE:20261228
END:VEVENT
BEGIN:VEVENT
UID:drop-me
SUMMARY:Alex PTO
DTSTART;VALUE=DATE:20261221
DTEND;VALUE=DATE:20261222
END:VEVENT
END:VCALENDAR
";
        let f = parse_unfolded_away(cal, &["nate pto".into()]);
        assert_eq!(f.events.len(), 4);
        assert!(f
            .events
            .iter()
            .all(|e| e.uid == "keep-master" || e.uid == "keep-override"));
        assert!(f
            .events
            .iter()
            .all(|e| e.attendees.is_empty() && e.organizer.is_none() && e.link.is_none()));
    }

    #[test]
    fn titles_are_one_line() {
        let f = parse(
            "BEGIN:VCALENDAR\nBEGIN:VEVENT\nSUMMARY:One\\nTwo\u{202e}\nEND:VEVENT\nEND:VCALENDAR\n",
            None,
        );
        assert_eq!(f.events[0].summary, "One Two");
        assert_eq!(f.undated, 1);
    }

    #[test]
    fn someone_elses_invitation_has_someone_else_in_it() {
        let cal = |body: &str| {
            parse(
                &format!("BEGIN:VCALENDAR\nX-WR-CALNAME:me@example.com\nBEGIN:VEVENT\n{body}\nEND:VEVENT\nEND:VCALENDAR\n"),
                None,
            )
            .events
            .remove(0)
        };
        let me = "ATTENDEE;PARTSTAT=ACCEPTED:mailto:me@example.com";
        let e = cal(&format!("ORGANIZER:mailto:boss@example.com\n{me}"));
        assert_eq!((e.others, e.listed, e.external), (1, true, true));
        // My own event, a solo event with no organizer, and one Google imported.
        let own = cal(&format!("ORGANIZER:mailto:Me@example.com\n{me}"));
        assert_eq!((own.others, own.external), (0, false));
        let solo = cal("SUMMARY:Nate PTO");
        assert_eq!((solo.others, solo.external), (0, false));
        let imported = cal("ORGANIZER:mailto:unknownorganizer@calendar.google.com");
        assert_eq!((imported.others, imported.external), (0, false));
    }

    #[test]
    fn alarms_do_not_leak_into_the_event() {
        let t = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:a\nSUMMARY:Real\nDTSTART:20261110T150000Z\nBEGIN:VALARM\nDESCRIPTION:https://zoom.us/j/999\nSUMMARY:Alarm\nEND:VALARM\nEND:VEVENT\nEND:VCALENDAR\n";
        let f = parse(t, None);
        assert_eq!(f.events.len(), 1);
        assert_eq!(f.events[0].summary, "Real");
        assert_eq!(f.events[0].link, None);
    }

    #[test]
    fn timezones_are_skipped() {
        let t = "BEGIN:VCALENDAR\nX-WR-TIMEZONE:America/Chicago\nBEGIN:VTIMEZONE\nTZID:America/Chicago\nBEGIN:DAYLIGHT\nDTSTART:19700308T020000\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=2SU\nEND:DAYLIGHT\nEND:VTIMEZONE\nEND:VCALENDAR\n";
        let f = parse(t, None);
        assert!(f.events.is_empty());
        assert_eq!(f.timezone.as_deref(), Some("America/Chicago"));
    }

    #[test]
    fn owner_declines() {
        let t = "BEGIN:VCALENDAR\nX-WR-CALNAME:owner@example.com\nBEGIN:VEVENT\nUID:a\nATTENDEE;CN=Other;PARTSTAT=DECLINED:mailto:other@example.com\nATTENDEE;CN=Me;PARTSTAT=ACCEPTED:mailto:owner@example.com\nEND:VEVENT\nBEGIN:VEVENT\nUID:b\nATTENDEE;CN=Me;PARTSTAT=DECLINED:mailto:Owner@Example.com\nEND:VEVENT\nEND:VCALENDAR\n";
        let f = parse(t, None);
        assert!(!f.events[0].declined);
        assert!(f.events[1].declined);
        assert_eq!(f.owner.as_deref(), Some("owner@example.com"));
        // An explicit owner wins over the calendar name.
        let f = parse(t, Some("other@example.com"));
        assert!(f.events[0].declined);
        assert!(!f.events[1].declined);
        assert_eq!(f.owner.as_deref(), Some("other@example.com"));
        // Without attendees the calendar name still names the owner.
        let f = parse(
            "BEGIN:VCALENDAR\nX-WR-CALNAME:Owner@Example.com\nEND:VCALENDAR\n",
            None,
        );
        assert_eq!(f.owner.as_deref(), Some("owner@example.com"));
        assert_eq!(
            parse("BEGIN:VCALENDAR\nX-WR-CALNAME:Team\nEND:VCALENDAR\n", None).owner,
            None
        );
    }

    #[test]
    fn retains_organizer_and_attendees_cleanly() {
        let mut lines = vec![
            "BEGIN:VCALENDAR".to_string(),
            "X-WR-CALNAME:owner@example.com".to_string(),
            "BEGIN:VEVENT".to_string(),
            "UID:att1".to_string(),
            "SUMMARY:Sync".to_string(),
            "ORGANIZER;CN=\"Boss Name\":mailto:boss@example.com".to_string(),
            "ATTENDEE;CN=Owner;PARTSTAT=ACCEPTED:mailto:owner@example.com".to_string(),
            "ATTENDEE;CN=Alice Dev;PARTSTAT=ACCEPTED:mailto:alice@example.com".to_string(),
            "ATTENDEE;CN=Alice Dup;PARTSTAT=ACCEPTED:mailto:ALICE@example.com".to_string(),
            "ATTENDEE;CN=Declined;PARTSTAT=DECLINED:mailto:no@example.com".to_string(),
            "ATTENDEE;CN=Room 1;CUTYPE=ROOM:mailto:room1@example.com".to_string(),
            "ATTENDEE;CN=Projector;CUTYPE=RESOURCE:mailto:proj@example.com".to_string(),
            "ATTENDEE;CN=bob@example.com:mailto:bob@example.com".to_string(),
        ];
        for i in 0..40 {
            lines.push(format!("ATTENDEE;CN=Guest {i}:mailto:guest{i}@example.com"));
        }
        lines.push("END:VEVENT".to_string());
        lines.push("BEGIN:VEVENT".to_string());
        lines.push("UID:att2".to_string());
        lines.push("ORGANIZER:mailto:unknownorganizer@calendar.google.com".to_string());
        lines.push("END:VEVENT".to_string());
        lines.push("END:VCALENDAR".to_string());
        let f = parse(&lines.join("\n"), None);
        let e = &f.events[0];
        assert_eq!(
            e.organizer,
            Some(Attendee {
                name: Some("Boss Name".into()),
                email: "boss@example.com".into()
            })
        );
        assert_eq!(e.attendees.len(), MAX_ATTENDEES);
        assert_eq!(e.attendees[0].name.as_deref(), Some("Owner"));
        assert_eq!(e.attendees[1].email, "alice@example.com");
        assert_eq!(e.attendees[1].name.as_deref(), Some("Alice Dev"));
        assert_eq!(e.attendees[2].email, "bob@example.com");
        assert_eq!(e.attendees[2].name, None);
        assert!(!e.attendees.iter().any(|a| a.email == "no@example.com"
            || a.email == "room1@example.com"
            || a.email == "proj@example.com"));
        assert_eq!(f.events[1].organizer, None);
    }
}
