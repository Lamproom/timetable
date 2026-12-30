//! What the drawer decides before it draws: which hours to rule, what span
//! a day takes, which events to list and which months it holds. Pure, so it
//! is tested here and not by looking at a drawer.

use crate::agenda::{self, Span};
use crate::config::Config;
use crate::expand::{local_instant, midnight};
use crate::model::Event;
use chrono::{DateTime, Duration, NaiveDate, Timelike, Utc};
use chrono_tz::Tz;

/// Whole local hours in a span. In a zone half an hour off UTC they are
/// not whole UTC hours, and around a DST change one is missing.
pub fn hours(span: Span, zone: Tz) -> Vec<i64> {
    let Some(first) = DateTime::<Utc>::from_timestamp(floor_hour(span.0, zone), 0) else {
        return vec![];
    };
    let first = first.with_timezone(&zone).naive_local();
    // Never more than two days, whatever the span.
    let mut out: Vec<i64> = (0..=50)
        .map(|h| local_instant(first + Duration::hours(h), zone))
        .filter(|t| span.0 <= *t && *t <= span.1)
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

fn floor_hour(t: i64, zone: Tz) -> i64 {
    let Some(d) = DateTime::<Utc>::from_timestamp(t, 0) else {
        return t;
    };
    let d = d.with_timezone(&zone);
    t - i64::from(d.minute()) * 60 - i64::from(d.second())
}

/// The hours a day shows: the configured span, widened to whole hours that
/// fit its timed events, inside the day.
pub fn day_bounds(day: NaiveDate, timed: &[&Event], cfg: &Config, zone: Tz) -> Span {
    let start = midnight(day, zone);
    let end = day
        .succ_opt()
        .map(|d| midnight(d, zone))
        .unwrap_or(start + 86400);
    let (mut a, mut b) = agenda::day_span(day, cfg, zone);
    for e in timed {
        a = a.min(floor_hour(e.start, zone));
        let f = floor_hour(e.end, zone);
        b = b.max(if f == e.end { f } else { f + 3600 });
    }
    let a = a.max(start);
    (a, b.min(end).max(a + 3600))
}

/// The timed events a day lists. Today: everything that has not ended, and
/// the one that ended last. Another day: all of them.
pub fn listed<'a>(timed: &[&'a Event], now: i64, today: bool) -> Vec<&'a Event> {
    if !today {
        return timed.to_vec();
    }
    let last = timed
        .iter()
        .filter(|e| e.end <= now)
        .max_by_key(|e| (e.end, e.start))
        .map(|e| e.key());
    timed
        .iter()
        .copied()
        .filter(|e| e.end > now || Some(e.key()) == last)
        .collect()
}

/// Whether the events of a span are there to be shown. An empty list means
/// a free day only when they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Loaded {
    Ready,
    /// Asked for, on the way.
    Reading,
    /// The daemon could not say.
    Failed,
}

impl Loaded {
    pub fn ready(self) -> bool {
        self == Loaded::Ready
    }
}

/// Months of events the drawer keeps.
const KEPT: usize = 6;

/// The spans the daemon expanded for the drawer, newest last, and the ones
/// it was asked for: one at a time, then the latest one wanted meanwhile, so
/// a held Page Down does not queue every month it passes. A span is asked for
/// again only after newer ones pushed it out, or after [`RangeCache::clear`].
#[derive(Debug, Default)]
pub struct RangeCache {
    kept: Vec<(Span, Vec<Event>)>,
    asked: Option<Span>,
    wanted: Option<Span>,
    failed: Vec<Span>,
}

impl RangeCache {
    /// The events of the kept span that covers `span`.
    pub fn covering(&self, span: Span) -> Option<&[Event]> {
        self.kept
            .iter()
            .rev()
            .find(|(s, _)| s.0 <= span.0 && span.1 <= s.1)
            .map(|(_, e)| e.as_slice())
    }

    /// Where `span` stands, and whether the daemon has to be asked for it
    /// now.
    pub fn want(&mut self, span: Span) -> (Loaded, bool) {
        if self.kept.iter().any(|(s, _)| *s == span) {
            return (Loaded::Ready, false);
        }
        if self.failed.contains(&span) {
            return (Loaded::Failed, false);
        }
        if self.asked.is_some() {
            self.wanted = Some(span).filter(|s| self.asked != Some(*s));
            return (Loaded::Reading, false);
        }
        self.asked = Some(span);
        (Loaded::Reading, true)
    }

    /// The daemon's answer, `None` when it failed. One for a span that is
    /// no longer waited for (the calendar was read again meanwhile) is out
    /// of date and dropped. Returns the span to ask for next, if one was
    /// wanted meanwhile.
    pub fn answer(&mut self, span: Span, events: Option<Vec<Event>>) -> Option<Span> {
        if self.asked != Some(span) {
            return None;
        }
        self.asked = None;
        match events {
            Some(e) => {
                self.kept.push((span, e));
                let extra = self.kept.len().saturating_sub(KEPT);
                self.kept.drain(..extra);
            }
            None => self.failed.push(span),
        }
        let next = self.wanted.take()?;
        self.want(next).1.then_some(next)
    }

    /// The calendar was read again, the config changed, or the daemon came
    /// back.
    pub fn clear(&mut self) {
        *self = RangeCache::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono_tz::America::Chicago;
    use chrono_tz::Asia::Kolkata;

    fn day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 10).unwrap()
    }

    fn at(h: u32, m: u32, zone: Tz) -> i64 {
        local_instant(day().and_hms_opt(h, m, 0).unwrap(), zone)
    }

    fn ev(title: &str, a: i64, b: i64) -> Event {
        Event {
            uid: title.into(),
            title: title.into(),
            start: a,
            end: b,
            ..Default::default()
        }
    }

    #[test]
    fn hours_are_local_ones() {
        for zone in [Chicago, Kolkata, chrono_tz::Asia::Kathmandu] {
            let span = (at(8, 0, zone), at(18, 0, zone));
            let want: Vec<i64> = (8..=18).map(|h| at(h, 0, zone)).collect();
            assert_eq!(hours(span, zone), want, "{zone}");
            // A span that starts between hours begins with the next one.
            assert_eq!(
                hours((at(8, 30, zone), at(10, 0, zone)), zone),
                vec![at(9, 0, zone), at(10, 0, zone)]
            );
        }
    }

    #[test]
    fn hours_across_a_dst_change() {
        // 2026-03-08 has no 02:00 in Chicago.
        let d = NaiveDate::from_ymd_opt(2026, 3, 8).unwrap();
        let span = (
            midnight(d, Chicago),
            midnight(d.succ_opt().unwrap(), Chicago),
        );
        assert_eq!(hours(span, Chicago).len(), 24);
        assert!(hours(span, Chicago).windows(2).all(|w| w[1] - w[0] == 3600));
    }

    #[test]
    fn a_day_widens_to_whole_local_hours() {
        let z = Kolkata;
        let early = ev("early", at(6, 45, z), at(7, 15, z));
        let late = ev("late", at(19, 0, z), at(20, 10, z));
        let b = day_bounds(day(), &[&early, &late], &Config::default(), z);
        assert_eq!(b, (at(6, 0, z), at(21, 0, z)));
        assert_eq!(
            day_bounds(day(), &[], &Config::default(), z),
            (at(8, 0, z), at(18, 0, z))
        );
        // An event past midnight ends with the day.
        let over = ev("over", at(23, 0, z), at(23, 0, z) + 2 * 3600);
        assert_eq!(
            day_bounds(day(), &[&over], &Config::default(), z).1,
            at(23, 0, z) + 3600
        );
    }

    #[test]
    fn a_long_hold_does_not_hide_the_afternoon() {
        let t = |h, m| at(h, m, Chicago);
        let mut d = vec![ev("On call", t(8, 0), t(18, 0))];
        for h in 8..14 {
            d.push(ev(&format!("m{h}"), t(h, 30), t(h, 45)));
        }
        d.push(ev("now", t(14, 30), t(15, 0)));
        d.push(ev("next", t(15, 0), t(16, 0)));
        d.push(ev("last", t(16, 0), t(17, 0)));
        let refs: Vec<&Event> = d.iter().collect();
        let titles: Vec<&str> = listed(&refs, t(14, 35), true)
            .iter()
            .map(|e| e.title.as_str())
            .collect();
        assert_eq!(titles, vec!["On call", "m13", "now", "next", "last"]);
        assert_eq!(listed(&refs, t(14, 35), false).len(), d.len());
        assert_eq!(listed(&refs, t(19, 0), true).len(), 1);
    }

    #[test]
    fn a_month_pushed_out_is_asked_for_again() {
        let mut c = RangeCache::default();
        let span = |i: i64| (i * 100, i * 100 + 100);
        assert_eq!(c.want(span(0)), (Loaded::Reading, true));
        assert_eq!(c.want(span(0)), (Loaded::Reading, false));
        c.answer(span(0), Some(vec![]));
        assert_eq!(c.want(span(0)), (Loaded::Ready, false));
        assert!(c.covering((10, 20)).is_some());
        for i in 1..=KEPT as i64 {
            c.want(span(i));
            c.answer(span(i), Some(vec![]));
        }
        assert!(c.covering((10, 20)).is_none());
        assert_eq!(c.want(span(0)), (Loaded::Reading, true));
    }

    #[test]
    fn months_passed_on_the_way_are_not_asked_for() {
        let mut c = RangeCache::default();
        assert_eq!(c.want((0, 1)), (Loaded::Reading, true));
        for i in 1..9 {
            assert_eq!(c.want((i, i + 1)), (Loaded::Reading, false));
        }
        assert_eq!(c.answer((0, 1), Some(vec![])), Some((8, 9)));
        assert_eq!(c.answer((8, 9), Some(vec![])), None);
        assert!(c.covering((8, 9)).is_some());
        // Back on the month that is on its way: nothing else is needed.
        c.want((20, 21));
        c.want((21, 22));
        c.want((20, 21));
        assert_eq!(c.answer((20, 21), Some(vec![])), None);
    }

    #[test]
    fn a_failed_month_waits_for_the_next_read() {
        let mut c = RangeCache::default();
        c.want((0, 1));
        c.answer((0, 1), None);
        assert_eq!(c.want((0, 1)), (Loaded::Failed, false));
        c.clear();
        assert_eq!(c.want((0, 1)), (Loaded::Reading, true));
        // An answer from before the calendar was read again.
        c.clear();
        c.answer((0, 1), Some(vec![]));
        assert!(c.covering((0, 1)).is_none());
    }
}
