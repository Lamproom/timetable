//! The daemon: reads the calendar on a background thread every few
//! minutes, keeps the agenda, serves the socket, feeds the bar module once
//! a minute (once a second only while a focus block runs), sends reminders
//! and the end of a focus block, and starts the drawer the first time it is
//! asked for.
//!
//! The fetch is the only network or process work, and it runs on its own
//! thread with a timeout; the bar line is computed from memory under a
//! short lock and nothing waits on the fetch. The address of the calendar
//! stays in this process's memory.
//!
//! Files are written and subscribers are fed from threads of their own, so
//! the lock the bar waits on is held for memory work only. A panic while
//! reading the calendar is an error like any other; one in the ticker ends
//! the process, and the bar starts a new daemon.

use anyhow::Result;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use timetable_core::config::Config;
use timetable_core::fetch::{self, Client, Fetched, Location, Validators};
use timetable_core::model::{Event, Focus, Quiet, Snapshot, Source};
use timetable_core::protocol::{
    Event as BoardEvent, FocusAction, QuietAction, Reply, Request, SubKind,
};
use timetable_core::transport::{Listener, Stream};
use timetable_core::{agenda, expand, ical, now, now_secs, paths, quiet as quiet_time};

/// How often the config file is checked for changes.
const CONFIG_EVERY: Duration = Duration::from_secs(2);
/// How often `calendar.away_feeds` are polled.
const AWAY_EVERY: Duration = Duration::from_secs(30 * 60);
/// Rewrite `agenda.json` at least this often even when events match, so the
/// cached `fetched_at` does not age past the startup limit.
const CACHE_MAX_AGE: f64 = 3600.0;
/// Single events are kept this many days back (covers one year plus the full
/// leading weeks of a 6-week month grid after stepping back a year).
const PRUNE_DAYS: i64 = 410;
/// After a failed fetch, try again sooner than the refresh interval.
const RETRY: Duration = Duration::from_secs(60);
/// The longest wait between reads whose address command fails.
const RETRY_MAX: Duration = Duration::from_secs(30 * 60);
/// Lines a subscriber may be behind before it is dropped.
const QUEUE: usize = 16;
/// The longest request line.
const MAX_REQUEST: u64 = 64 * 1024;
/// Reminders sent on one wake; any more share one notification.
const MAX_DUE: usize = 5;

#[inline]
fn trim_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}

struct State {
    cfg: Config,
    cfg_error: Option<String>,
    events: Vec<Event>,
    fetched_at: Option<f64>,
    cache_saved_at: Option<f64>,
    attempted_at: Option<f64>,
    error: Option<String>,
    cached: bool,
    /// The address `url_command` printed, kept until it stops working.
    location: Option<Location>,
    /// Conditional GET validators for the primary feed.
    validators: Option<Validators>,
    /// Window `(from, to)` used for the last primary expansion.
    last_window: Option<(i64, i64)>,
    /// Locations, validators, parsed feeds, warnings and matched events for
    /// `calendar.away_feeds`.
    away_locations: Vec<Option<Location>>,
    away_validators: Vec<Option<Validators>>,
    away_feeds: Vec<Option<Arc<ical::Feed>>>,
    away_events: Vec<Vec<Event>>,
    away_warnings: Vec<Vec<String>>,
    away_fetched_at: Option<Instant>,
    focus: Option<Focus>,
    /// Manual quiet state or away override.
    quiet: Quiet,
    /// Reminders already sent: `uid@start#minutes`.
    reminded: HashSet<String>,
    /// Events Join opened (`uid@start`), sorted. Memory only.
    joined: Vec<String>,
    /// The calendar's id (for Google, the owner's address), from the last
    /// read: event pages in Google Calendar name it.
    calendar: Option<String>,
    /// The last read, parsed: the month view expands other months from it.
    /// Memory only, like the address.
    feed: Option<Arc<ical::Feed>>,
    /// The calendar holds events Google made, so they open there.
    google: bool,
    /// Warnings from the primary calendar's last read.
    primary_warnings: Vec<String>,
    /// Primary warnings combined with away-feed warnings.
    warnings: Vec<String>,
    /// Reads in a row whose address command or address failed.
    backoff: u32,
    fetching_since: Option<f64>,
    /// Where files are written, off the lock.
    disk: mpsc::Sender<Save>,
    /// A fetch was asked for (start, `timetable refresh`, a config change).
    fetch_now: bool,
    /// Whether a board snapshot field changed since the last broadcast.
    board_dirty: bool,
    boards: Vec<Sub>,
    bars: Vec<Sub>,
    /// The last subscriber's number.
    sub_id: u64,
    bar_line: String,
    pending: Option<BoardEvent>,
    board_started: Option<Instant>,
    /// The drawer says it is on screen.
    visible: bool,
}

pub struct Daemon {
    state: Mutex<State>,
    tick_mu: Mutex<()>,
    /// Wakes the ticker (a new agenda, a focus change).
    tick: Condvar,
    tick_dirty: AtomicBool,
    focus_active: AtomicBool,
    ticked_at: AtomicU64,
    /// Wakes the fetcher.
    fetch: Condvar,
}

type Shared = Arc<Daemon>;

impl Daemon {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ticked(&self) -> f64 {
        f64::from_bits(self.ticked_at.load(Ordering::Relaxed))
    }
}

fn wake_ticker(d: &Daemon) {
    let _g = d.tick_mu.lock().unwrap_or_else(|e| e.into_inner());
    d.tick_dirty.store(true, Ordering::Release);
    d.tick.notify_all();
}

fn send_line(s: &mut Stream, line: &str) -> bool {
    s.write_all(line.as_bytes())
        .and_then(|_| s.write_all(b"\n"))
        .and_then(|_| s.flush())
        .is_ok()
}

/// A subscriber. Lines go through a short queue to a thread that writes
/// them: one that stops reading falls behind and is dropped, and nobody
/// waits on it.
struct Sub {
    id: u64,
    tx: mpsc::SyncSender<Arc<str>>,
    stream: Stream,
}

impl Sub {
    fn new(id: u64, stream: Stream) -> std::io::Result<Sub> {
        let mut out = stream.try_clone()?;
        out.set_write_timeout(Some(Duration::from_secs(2)))?;
        let (tx, rx) = mpsc::sync_channel::<Arc<str>>(QUEUE);
        std::thread::spawn(move || {
            while let Ok(line) = rx.recv() {
                if !send_line(&mut out, &line) {
                    let _ = out.shutdown(std::net::Shutdown::Both);
                    return;
                }
            }
        });
        Ok(Sub { id, tx, stream })
    }

    fn send(&self, line: &Arc<str>) -> bool {
        let ok = self.tx.try_send(line.clone()).is_ok();
        if !ok {
            let _ = self.stream.shutdown(std::net::Shutdown::Both);
        }
        ok
    }
}

fn broadcast(subs: &mut Vec<Sub>, line: &str) -> usize {
    let line: Arc<str> = line.into();
    subs.retain(|s| s.send(&line));
    subs.len()
}

fn event_line(e: &BoardEvent) -> String {
    serde_json::to_string(e).unwrap_or_default()
}

fn config_mtime() -> Option<SystemTime> {
    std::fs::metadata(paths::config_file())
        .and_then(|m| m.modified())
        .ok()
}

// ---- persistence

#[derive(serde::Serialize, serde::Deserialize)]
struct Cache {
    fetched_at: f64,
    events: Vec<Event>,
}

fn load_cache() -> Option<Cache> {
    let text = std::fs::read_to_string(paths::agenda_cache()).ok()?;
    serde_json::from_str(&text).ok()
}

#[derive(serde::Serialize)]
struct CacheRef<'a> {
    fetched_at: f64,
    events: &'a [Event],
}

fn save_cache(fetched_at: f64, events: &[Event]) {
    let body = match serde_json::to_vec(&CacheRef { fetched_at, events }) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("timetable: cannot encode the agenda cache: {e}");
            return;
        }
    };
    if let Err(e) = paths::write_private(&paths::agenda_cache(), &body) {
        eprintln!("timetable: cannot write the agenda cache: {e}");
    }
}

/// A file to write. The writer thread takes them in order.
enum Save {
    Focus(Option<Focus>),
    Quiet(Quiet),
    Reminded(Vec<String>),
    /// Answers when everything before it is written.
    Flush(mpsc::Sender<()>),
}

fn writer(rx: mpsc::Receiver<Save>) {
    while let Ok(s) = rx.recv() {
        match s {
            Save::Focus(f) => save_focus(f.as_ref()),
            Save::Quiet(q) => save_quiet(q),
            Save::Reminded(v) => {
                let _ = paths::write_private(
                    &paths::reminded_file(),
                    serde_json::to_string(&v).unwrap_or_default().as_bytes(),
                );
            }
            Save::Flush(done) => {
                let _ = done.send(());
            }
        }
    }
}

fn load_focus() -> Option<Focus> {
    let text = std::fs::read_to_string(paths::focus_file()).ok()?;
    serde_json::from_str::<Focus>(&text).ok()
}

fn save_focus(f: Option<&Focus>) {
    match f {
        Some(f) => {
            let _ = paths::write_private(
                &paths::focus_file(),
                serde_json::to_string(f).unwrap_or_default().as_bytes(),
            );
        }
        None => {
            let _ = std::fs::remove_file(paths::focus_file());
        }
    }
}

fn load_quiet() -> Quiet {
    std::fs::read_to_string(paths::quiet_file())
        .ok()
        .and_then(|t| serde_json::from_str::<Quiet>(&t).ok())
        .unwrap_or_default()
}

fn save_quiet(q: Quiet) {
    match q {
        Quiet::Auto => {
            let _ = std::fs::remove_file(paths::quiet_file());
        }
        other => {
            let _ = paths::write_private(
                &paths::quiet_file(),
                serde_json::to_string(&other).unwrap_or_default().as_bytes(),
            );
        }
    }
}

fn load_reminded() -> HashSet<String> {
    std::fs::read_to_string(paths::reminded_file())
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
        .unwrap_or_default()
        .into_iter()
        .collect()
}

/// The start time inside a reminder key (`uid@start#minutes`).
fn key_start(k: &str) -> Option<i64> {
    let (rest, _) = k.rsplit_once('#')?;
    rest.rsplit_once('@')?.1.parse().ok()
}

/// Forgets reminders of events over a day old; the rest, to write.
fn prune_reminded(set: &mut HashSet<String>, now: i64) -> Vec<String> {
    set.retain(|k| key_start(k).is_some_and(|s| s > now - 86400));
    let mut v: Vec<String> = set.iter().cloned().collect();
    v.sort();
    v
}

// ---- the snapshot and what it feeds

fn snapshot_at(st: &State, ticked_at: f64) -> Snapshot {
    let n = now_secs();
    Snapshot {
        version: env!("CARGO_PKG_VERSION").into(),
        now: now(),
        source: fetch::source(&st.cfg),
        events: st.events.clone(),
        fetched_at: st.fetched_at,
        attempted_at: st.attempted_at,
        error: st.error.clone(),
        cached: st.cached,
        focus: st.focus.filter(|f| f.running(n)),
        quiet: st.quiet.active(n),
        joined: st.joined.clone(),
        config_error: st.cfg_error.clone(),
        warnings: st.warnings.clone(),
        google: st.google || st.events.iter().any(is_google),
        fetching_since: st.fetching_since,
        ticked_at,
    }
}

fn snapshot(d: &Daemon, st: &State) -> Snapshot {
    snapshot_at(st, d.ticked())
}

fn is_google(e: &Event) -> bool {
    timetable_core::links::google_id(&e.uid).is_some()
}

/// Recomputes the snapshot and pushes what changed: the bar line to bar
/// subscribers, the snapshot to the drawer when mutated and connected.
fn refresh(st: &mut State, ticked_at: f64) {
    let snap = snapshot_at(st, ticked_at);
    let bar = serde_json::to_string(&crate::bar::line(&snap, &st.cfg, snap.now as i64))
        .unwrap_or_default();
    if bar != st.bar_line {
        st.bar_line = bar.clone();
        broadcast(&mut st.bars, &bar);
    }
    if st.board_dirty {
        st.board_dirty = false;
        if !st.boards.is_empty() {
            let ev = event_line(&BoardEvent::Snapshot {
                snapshot: Box::new(snap),
            });
            broadcast(&mut st.boards, &ev);
        }
    }
}

// ---- reading the calendar

/// Whether the calendar is still the one `cfg` read: the config may change
/// while a read is under way.
fn same_calendar(st: &State, cfg: &Config) -> bool {
    st.cfg.calendar == cfg.calendar && st.cfg.clock.zone == cfg.clock.zone
}

/// Reads every configured `calendar.away_feeds` entry when due, keeping only
/// matched away events. Returns `(changed, events, warnings)`. A failed read
/// keeps the previous matched events for that feed so a transient blip does
/// not un-quiet an active vacation.
#[allow(clippy::too_many_arguments)]
fn fetch_away_feeds(
    d: &Shared,
    client: &mut Client,
    cfg: &Config,
    zone: chrono_tz::Tz,
    from: i64,
    to: i64,
    timeout: Duration,
    window_changed: bool,
) -> (bool, Vec<Event>, Vec<String>) {
    let count = cfg.calendar.away_feeds.len();
    if count == 0 {
        let mut st = d.lock();
        if same_calendar(&st, cfg) {
            let had = !st.away_events.is_empty() || !st.away_warnings.is_empty();
            st.away_locations.clear();
            st.away_validators.clear();
            st.away_feeds.clear();
            st.away_events.clear();
            st.away_warnings.clear();
            st.away_fetched_at = None;
            return (had, vec![], vec![]);
        }
        return (false, vec![], vec![]);
    }
    let (mut locs, mut vals, mut feeds, mut prev_events, mut prev_warnings) = {
        let st = d.lock();
        let due = window_changed || st.away_fetched_at.is_none_or(|t| t.elapsed() >= AWAY_EVERY);
        if !due {
            let merged = st
                .away_events
                .iter()
                .flat_map(|v| v.iter().cloned())
                .collect();
            let warnings = st
                .away_warnings
                .iter()
                .flat_map(|v| v.iter().cloned())
                .collect();
            return (false, merged, warnings);
        }
        let mut locs = st.away_locations.clone();
        let mut vals = st.away_validators.clone();
        let mut feeds = st.away_feeds.clone();
        let mut evs = st.away_events.clone();
        let mut warns = st.away_warnings.clone();
        locs.resize(count, None);
        vals.resize(count, None);
        feeds.resize(count, None);
        evs.resize(count, vec![]);
        warns.resize(count, vec![]);
        (locs, vals, feeds, evs, warns)
    };
    let mut all_ok = true;
    let mut changed = false;
    let mut merged = vec![];
    let mut warnings = vec![];
    let mut old_feeds = vec![];
    for (i, af) in cfg.calendar.away_feeds.iter().enumerate() {
        let src = fetch::source_of(&af.file, &af.url, &af.url_command);
        let loc = match locs[i].clone().filter(|_| src == Source::Command) {
            Some(l) => l,
            None => match fetch::locate_feed(&af.file, &af.url, &af.url_command) {
                Ok(l) => {
                    if src == Source::Command {
                        locs[i] = Some(l.clone());
                    }
                    l
                }
                Err(e) => {
                    all_ok = false;
                    let w = vec![format!("away feed {}: {e:#}", i + 1)];
                    warnings.extend(w.iter().cloned());
                    prev_warnings[i] = w;
                    merged.extend(prev_events[i].iter().cloned());
                    continue;
                }
            },
        };
        let send_vals = vals[i].as_ref().filter(|_| !window_changed);
        match client.read(&loc, timeout, send_vals) {
            Ok(Fetched::Modified { text, validators }) => {
                let feed = ical::parse_unfolded_away(&text, &af.titles);
                drop(text);
                let x = expand::expand_away_feed(&feed, zone, from, to, &af.titles, i);
                let w: Vec<String> = expand::warnings(&feed, &x)
                    .into_iter()
                    .map(|msg| format!("away feed {}: {msg}", i + 1))
                    .collect();
                warnings.extend(w.iter().cloned());
                prev_warnings[i] = w;
                if prev_events[i] != x.events {
                    changed = true;
                }
                merged.extend(x.events.iter().cloned());
                prev_events[i] = x.events;
                vals[i] = Some(validators);
                if let Some(old) = feeds[i].replace(Arc::new(feed)) {
                    old_feeds.push(old);
                }
            }
            Ok(Fetched::NotModified { validators }) => {
                vals[i] = Some(validators);
                if window_changed {
                    if let Some(feed) = &feeds[i] {
                        let x = expand::expand_away_feed(feed, zone, from, to, &af.titles, i);
                        let w: Vec<String> = expand::warnings(feed, &x)
                            .into_iter()
                            .map(|msg| format!("away feed {}: {msg}", i + 1))
                            .collect();
                        prev_warnings[i] = w;
                        if prev_events[i] != x.events {
                            changed = true;
                        }
                        prev_events[i] = x.events;
                    }
                }
                warnings.extend(prev_warnings[i].iter().cloned());
                merged.extend(prev_events[i].iter().cloned());
            }
            Err(e) => {
                all_ok = false;
                eprintln!("timetable: away feed {} fetch failed: {e}", i + 1);
                let w = vec![format!("away feed {}: {}", i + 1, e.message)];
                warnings.extend(w.iter().cloned());
                prev_warnings[i] = w;
                if e.auth {
                    locs[i] = None;
                    vals[i] = None;
                }
                merged.extend(prev_events[i].iter().cloned());
            }
        }
    }
    let dropped = {
        let mut st = d.lock();
        if same_calendar(&st, cfg) {
            st.away_locations = locs;
            st.away_validators = vals;
            let old = std::mem::replace(&mut st.away_feeds, feeds);
            st.away_events = prev_events;
            st.away_warnings = prev_warnings;
            if all_ok {
                st.away_fetched_at = Some(Instant::now());
            } else {
                st.away_fetched_at = None;
            }
            old
        } else {
            vec![]
        }
    };
    drop(dropped);
    drop(old_feeds);
    (changed, merged, warnings)
}

fn combine_warnings(primary: &[String], away: &[String]) -> Vec<String> {
    let mut out = primary.to_vec();
    out.extend(away.iter().cloned());
    out
}

/// One fetch, run on the fetcher thread without the lock.
fn fetch_once(d: &Shared, client: &mut Client) {
    let (cfg, known, validators, last_window) = {
        let mut st = d.lock();
        st.fetching_since = Some(now());
        (
            st.cfg.clone(),
            st.location.clone(),
            st.validators.clone(),
            st.last_window,
        )
    };
    let src = fetch::source(&cfg);
    let ticked_at = d.ticked();
    let finish = |st: &mut State, board_changed: bool| {
        st.attempted_at = Some(now());
        if board_changed {
            st.board_dirty = true;
        }
        refresh(st, ticked_at);
    };
    if src == Source::None {
        let old_feed = {
            let mut st = d.lock();
            if !same_calendar(&st, &cfg) {
                return;
            }
            st.events.clear();
            let old = st.feed.take();
            st.google = false;
            st.primary_warnings.clear();
            st.warnings.clear();
            st.fetched_at = None;
            st.cache_saved_at = None;
            st.error = None;
            st.location = None;
            st.validators = None;
            st.last_window = None;
            st.away_locations.clear();
            st.away_validators.clear();
            st.away_feeds.clear();
            st.away_events.clear();
            st.away_warnings.clear();
            st.away_fetched_at = None;
            st.backoff = 0;
            finish(&mut st, true);
            old
        };
        drop(old_feed);
        wake_ticker(d);
        return;
    }
    let loc = match known.filter(|_| src == Source::Command) {
        Some(l) => l,
        None => match fetch::locate(&cfg) {
            Ok(l) => {
                let mut st = d.lock();
                // The command of a calendar that was just replaced.
                if !same_calendar(&st, &cfg) {
                    return;
                }
                if src == Source::Command {
                    st.location = Some(l.clone());
                }
                l
            }
            Err(e) => {
                let mut st = d.lock();
                if !same_calendar(&st, &cfg) {
                    return;
                }
                st.error = Some(format!("{e:#}"));
                st.backoff = st.backoff.saturating_add(1);
                finish(&mut st, true);
                drop(st);
                wake_ticker(d);
                return;
            }
        },
    };
    let timeout = Duration::from_secs(cfg.calendar.timeout.max(5));
    let started = Instant::now();
    let zone = cfg.local_zone();
    let n = now_secs();
    let (from, to) = expand::window(n, zone, cfg.calendar.past_days, cfg.calendar.future_days);
    let window_changed = last_window != Some((from, to));
    let send_vals = validators.as_ref().filter(|_| !window_changed);
    match client.read(&loc, timeout, send_vals) {
        Ok(Fetched::Modified {
            text,
            validators: next_vals,
        }) => {
            let mut feed = ical::parse_unfolded(&text, fetch::owner(&cfg, &loc).as_deref());
            drop(text);
            let mut x = expand::expand_with(&feed, zone, from, to, &cfg.calendar.away);
            agenda::mark_own(&mut x.events, &cfg.calendar.own_time);
            let primary_warnings = expand::warnings(&feed, &x);
            let (_, away_events, away_warnings) =
                fetch_away_feeds(d, client, &cfg, zone, from, to, timeout, window_changed);
            if !away_events.is_empty() {
                x.events.extend(away_events);
                x.events.sort_by(|a, b| {
                    (a.start, !a.all_day, &a.title, &a.uid)
                        .cmp(&(b.start, !b.all_day, &b.title, &b.uid))
                });
            }
            let warnings = combine_warnings(&primary_warnings, &away_warnings);
            let total_events = feed.events.len();
            eprintln!(
                "timetable: read {total_events} events, {} in the window, in {:.1} s{}",
                x.events.len(),
                started.elapsed().as_secs_f64(),
                if warnings.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", warnings.join("; "))
                }
            );
            let owner = feed.owner.clone();
            let google = feed
                .events
                .iter()
                .any(|e| timetable_core::links::google_id(&e.uid).is_some());
            let active_uids: HashSet<String> = x.events.iter().map(|e| e.uid.clone()).collect();
            expand::shrink_feed(
                &mut feed,
                &active_uids,
                zone,
                from,
                to,
                n - PRUNE_DAYS * 86400,
            );
            let at = now();
            let should_save = {
                let st = d.lock();
                if !same_calendar(&st, &cfg) {
                    return;
                }
                st.events != x.events || st.cache_saved_at.is_none_or(|t| at - t >= CACHE_MAX_AGE)
            };
            if should_save {
                save_cache(at, &x.events);
            }
            let feed = Arc::new(feed);
            let old_feed = {
                let mut st = d.lock();
                if !same_calendar(&st, &cfg) {
                    return;
                }
                st.events = x.events;
                st.calendar = owner;
                st.google = google;
                st.primary_warnings = primary_warnings;
                st.warnings = warnings;
                let old = st.feed.replace(feed);
                st.validators = Some(next_vals);
                st.last_window = Some((from, to));
                st.fetched_at = Some(at);
                if should_save {
                    st.cache_saved_at = Some(at);
                }
                st.error = None;
                st.backoff = 0;
                st.cached = false;
                if let Some(f) = st.focus {
                    let c = agenda::clamp_focus(f, &st.events, n, st.quiet, &st.cfg);
                    if c != f {
                        st.focus = Some(c);
                        let _ = st.disk.send(Save::Focus(Some(c)));
                    }
                }
                d.focus_active
                    .store(st.focus.is_some_and(|f| f.running(n)), Ordering::Release);
                finish(&mut st, true);
                old
            };
            drop(old_feed);
            trim_memory();
            wake_ticker(d);
        }
        Ok(Fetched::NotModified {
            validators: next_vals,
        }) => {
            let (away_changed, away_events, away_warnings) =
                fetch_away_feeds(d, client, &cfg, zone, from, to, timeout, window_changed);
            let at = now();
            if away_changed || window_changed {
                let cached_feed = d.lock().feed.clone();
                if let Some(feed) = cached_feed {
                    let mut x = expand::expand_with(&feed, zone, from, to, &cfg.calendar.away);
                    agenda::mark_own(&mut x.events, &cfg.calendar.own_time);
                    let primary_warnings = expand::warnings(&feed, &x);
                    if !away_events.is_empty() {
                        x.events.extend(away_events);
                        x.events.sort_by(|a, b| {
                            (a.start, !a.all_day, &a.title, &a.uid)
                                .cmp(&(b.start, !b.all_day, &b.title, &b.uid))
                        });
                    }
                    let warnings = combine_warnings(&primary_warnings, &away_warnings);
                    let should_save = {
                        let st = d.lock();
                        if !same_calendar(&st, &cfg) {
                            return;
                        }
                        st.events != x.events
                            || st.cache_saved_at.is_none_or(|t| at - t >= CACHE_MAX_AGE)
                    };
                    if should_save {
                        save_cache(at, &x.events);
                    }
                    let mut st = d.lock();
                    if !same_calendar(&st, &cfg) {
                        return;
                    }
                    let mut focus_changed = false;
                    let board_changed = st.events != x.events
                        || st.warnings != warnings
                        || st.error.is_some()
                        || st.cached;
                    st.events = x.events;
                    st.primary_warnings = primary_warnings;
                    st.warnings = warnings;
                    st.validators = Some(next_vals);
                    st.last_window = Some((from, to));
                    st.fetched_at = Some(at);
                    if should_save {
                        st.cache_saved_at = Some(at);
                    }
                    st.error = None;
                    st.backoff = 0;
                    st.cached = false;
                    if let Some(f) = st.focus {
                        let c = agenda::clamp_focus(f, &st.events, n, st.quiet, &st.cfg);
                        if c != f {
                            st.focus = Some(c);
                            focus_changed = true;
                            let _ = st.disk.send(Save::Focus(Some(c)));
                        }
                    }
                    d.focus_active
                        .store(st.focus.is_some_and(|f| f.running(n)), Ordering::Release);
                    finish(&mut st, board_changed || focus_changed);
                    drop(st);
                    wake_ticker(d);
                    return;
                }
            }
            let stale_cache = {
                let st = d.lock();
                if !same_calendar(&st, &cfg) {
                    return;
                }
                st.cache_saved_at
                    .is_none_or(|t| at - t >= CACHE_MAX_AGE)
                    .then(|| st.events.clone())
            };
            if let Some(events) = stale_cache {
                save_cache(at, &events);
            }
            let mut st = d.lock();
            if !same_calendar(&st, &cfg) {
                return;
            }
            let warnings = combine_warnings(&st.primary_warnings, &away_warnings);
            let board_changed = st.warnings != warnings || st.error.is_some() || st.cached;
            st.warnings = warnings;
            st.validators = Some(next_vals);
            st.fetched_at = Some(at);
            if st.cache_saved_at.is_none_or(|t| at - t >= CACHE_MAX_AGE) {
                st.cache_saved_at = Some(at);
            }
            st.error = None;
            st.backoff = 0;
            st.cached = false;
            finish(&mut st, board_changed);
            drop(st);
            wake_ticker(d);
        }
        Err(e) => {
            eprintln!("timetable: fetch failed: {e}");
            let mut st = d.lock();
            if !same_calendar(&st, &cfg) {
                return;
            }
            st.error = Some(e.message.clone());
            if e.auth {
                // The address may have changed: ask the command again.
                st.location = None;
                st.validators = None;
                st.backoff = st.backoff.saturating_add(1);
            } else {
                st.backoff = 0;
            }
            finish(&mut st, true);
            drop(st);
            wake_ticker(d);
        }
    }
}

/// How long to wait for the next read: the refresh interval, a minute after
/// a failed one, and twice as long each time while the address itself is
/// the trouble, since finding it again runs a command that may ask for a
/// password.
fn next_read(refresh: u64, failing: bool, backoff: u32) -> Duration {
    let every = Duration::from_secs(refresh.max(1) * 60);
    match (failing, backoff) {
        (false, _) => every,
        (true, 0 | 1) => RETRY.min(every),
        (true, n) => (RETRY * 2u32.pow((n - 1).min(6))).min(RETRY_MAX),
    }
}

fn fetcher(d: Shared) {
    let initial_timeout = Duration::from_secs(d.lock().cfg.calendar.timeout.max(5));
    let mut client = Client::new(initial_timeout);
    loop {
        let fine = catch_unwind(AssertUnwindSafe(|| fetch_once(&d, &mut client))).is_ok();
        let mut st = d.lock();
        st.fetching_since = None;
        if !fine {
            st.error = Some("reading the calendar failed inside Timetable (see its log)".into());
            st.attempted_at = Some(now());
            st.board_dirty = true;
            refresh(&mut st, d.ticked());
        }
        let every = next_read(st.cfg.calendar.refresh, st.error.is_some(), st.backoff);
        let deadline = Instant::now() + every;
        while !st.fetch_now {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            st = d
                .fetch
                .wait_timeout(st, left)
                .map(|(g, _)| g)
                .unwrap_or_else(|e| e.into_inner().0);
        }
        st.fetch_now = false;
    }
}

// ---- the ticker: the clock, focus blocks, reminders, config

fn housekeeping(d: &Shared, st: &mut State) {
    let n = now_secs();
    let zone = st.cfg.local_zone();
    // Drop an expired manual mute or away override.
    let q = st.quiet.active(n);
    if q != st.quiet {
        st.quiet = q;
        st.board_dirty = true;
        let _ = st.disk.send(Save::Quiet(q));
    }
    // A focus block that ended.
    if let Some(f) = st.focus.filter(|f| !f.running(n)) {
        st.focus = None;
        st.board_dirty = true;
        d.focus_active.store(false, Ordering::Release);
        let _ = st.disk.send(Save::Focus(None));
        // Do not announce one that ended long ago (the machine slept).
        if n - f.end < 120 {
            let next = if agenda::quiet_now(&st.events, n, st.quiet).is_none() {
                agenda::upcoming(&st.events, n)
                    .filter(|e| e.start - n < 3600)
                    .map(|e| {
                        format!(
                            "{} at {}",
                            e.title_or_default(),
                            crate::bar::hhmm(e.start, zone)
                        )
                    })
            } else {
                None
            };
            act_notify(
                "Focus block over",
                &match next {
                    Some(t) => format!("Next: {t}"),
                    None => format!("{} min of focus", (f.end - f.start) / 60),
                },
                None,
                d,
            );
        }
    }
    // Reminders.
    let due = agenda::due_reminders(
        &st.events,
        n,
        &st.cfg.reminders.minutes,
        &st.reminded,
        &st.joined,
        st.quiet,
    );
    if !due.is_empty() {
        for (i, r) in due.iter().enumerate() {
            st.reminded.insert(r.key.clone());
            if i >= MAX_DUE {
                continue;
            }
            let e = &r.event;
            let mut body = format!(
                "{} to {}",
                crate::bar::hhmm(e.start, zone),
                crate::bar::hhmm(e.end, zone)
            );
            if let Some(k) = &e.kind {
                body.push_str(&format!(" \u{b7} {}", timetable_core::links::label(k)));
            }
            let summary = format!("{} in {} min", e.title_or_default(), r.minutes);
            let join = e.link.as_ref().map(|_| e.key());
            act_notify(&summary, &body, join, d);
        }
        if due.len() > MAX_DUE {
            act_notify(
                &format!("{} more starting soon", due.len() - MAX_DUE),
                "`timetable agenda` lists them",
                None,
                d,
            );
        }
        let keep = prune_reminded(&mut st.reminded, n);
        let _ = st.disk.send(Save::Reminded(keep));
    }
}

/// A notification; with a key, its Join button joins that event.
fn act_notify(summary: &str, body: &str, join_key: Option<String>, d: &Shared) {
    let action = join_key.map(|key| {
        let d = d.clone();
        let f: crate::act::OnAction = Box::new(move || {
            let _ = do_join(&d, Some(&key), false);
        });
        ("Join", f)
    });
    crate::act::notify(summary, body, action);
}

/// The config file as last seen, watched by the ticker.
struct Watch {
    at: Instant,
    mtime: Option<SystemTime>,
    /// The file was not there on the last look. One replaced by removing
    /// and writing it is gone for a moment.
    missing: bool,
    /// The socket this daemon bound.
    socket: Option<(u64, u64)>,
    /// Next clock boundary when housekeeping and refresh must run.
    next_clock: f64,
}

impl Watch {
    /// The config, when the file changed since the last look.
    fn look(&mut self) -> Option<Result<Config, String>> {
        if self.at.elapsed() < CONFIG_EVERY {
            return None;
        }
        self.at = Instant::now();
        let m = config_mtime();
        if m == self.mtime {
            self.missing = false;
            return None;
        }
        if m.is_none() && !std::mem::replace(&mut self.missing, true) {
            return None;
        }
        self.missing = false;
        self.mtime = m;
        Some(Config::read())
    }
}

/// One wake of the ticker. Config and socket checks run every 2 seconds
/// without locking `state`; housekeeping and refresh run only when the config
/// changes, a focus block is active, a mutation woke the ticker, or the minute
/// deadline elapses.
fn tick(d: &Shared, watch: &mut Watch) {
    let n = now();
    let step = if d.focus_active.load(Ordering::Acquire) {
        1.0
    } else {
        60.0
    };
    if watch.next_clock == 0.0 || watch.next_clock - n > step + 1.0 {
        watch.next_clock = ((n / step).floor() + 1.0) * step + 0.02;
    }
    let wait = if watch.next_clock <= n {
        Duration::ZERO
    } else {
        Duration::from_secs_f64((watch.next_clock - n).min(60.0)).min(CONFIG_EVERY)
    };
    {
        let guard = d.tick_mu.lock().unwrap_or_else(|e| e.into_inner());
        if !d.tick_dirty.load(Ordering::Acquire) && !wait.is_zero() {
            let _ = d.tick.wait_timeout(guard, wait);
        }
    }
    // Files are looked at without the lock.
    let change = watch.look();
    if watch.socket.is_some() && timetable_core::transport::socket_identity() != watch.socket {
        eprintln!("timetable: the socket is gone; stopping so the bar starts a new daemon");
        std::process::exit(1);
    }
    let now_f = now();
    d.ticked_at.store(now_f.to_bits(), Ordering::Relaxed);
    let dirty = d.tick_dirty.swap(false, Ordering::AcqRel);
    let focus = d.focus_active.load(Ordering::Acquire);
    let clock_due = now_f >= watch.next_clock;
    if change.is_none() && !dirty && !focus && !clock_due {
        return;
    }
    let mut st = d.lock();
    match change {
        Some(Ok(cfg)) => {
            let source_changed =
                cfg.calendar != st.cfg.calendar || cfg.clock.zone != st.cfg.clock.zone;
            st.cfg = cfg;
            st.cfg_error = None;
            st.board_dirty = true;
            if source_changed {
                st.location = None;
                st.validators = None;
                st.last_window = None;
                st.away_locations.clear();
                st.away_validators.clear();
                st.away_feeds.clear();
                st.away_events.clear();
                st.away_warnings.clear();
                st.away_fetched_at = None;
                st.backoff = 0;
                st.fetch_now = true;
                d.fetch.notify_all();
            }
        }
        Some(Err(e)) => {
            eprintln!("timetable: {e}");
            st.cfg_error = Some(format!("keeping the last good one: {e}"));
            st.board_dirty = true;
        }
        None => {}
    }
    housekeeping(d, &mut st);
    let focus_now = st.focus.is_some_and(|f| f.running(now_f as i64));
    d.focus_active.store(focus_now, Ordering::Release);
    refresh(&mut st, now_f);
    let next_step = if focus_now { 1.0 } else { 60.0 };
    if clock_due || dirty || focus_now {
        watch.next_clock = ((now_f / next_step).floor() + 1.0) * next_step + 0.02;
    }
}

fn ticker(d: Shared, mut watch: Watch) {
    loop {
        if catch_unwind(AssertUnwindSafe(|| tick(&d, &mut watch))).is_err() {
            // A clock that stopped must not look like a calm day.
            eprintln!("timetable: the clock failed; stopping so the bar starts a new daemon");
            std::process::exit(1);
        }
    }
}

// ---- requests

fn spawn_board() -> Result<std::process::Child, String> {
    let exe = crate::cli::exe().ok();
    let local = exe
        .as_ref()
        .and_then(|e| e.parent())
        .map(|dir| dir.join("timetable-board"))
        .filter(|p| p.exists());
    let bin = local
        .map(|p| p.into_os_string())
        .unwrap_or_else(|| "timetable-board".into());
    let mut cmd = std::process::Command::new(&bin);
    cmd.stdin(std::process::Stdio::null());
    if let Ok(f) = paths::open_log(&paths::board_log()) {
        if let Ok(f2) = f.try_clone() {
            cmd.stdout(f).stderr(f2);
        }
    }
    cmd.spawn()
        .map_err(|e| format!("cannot start {}: {e}", bin.to_string_lossy()))
}

/// Delivers a show or toggle to the drawer. `true` when none is connected
/// and one has to be started.
fn to_board(st: &mut State, ev: BoardEvent) -> bool {
    if broadcast(&mut st.boards, &event_line(&ev)) > 0 {
        return false;
    }
    let show = match ev {
        BoardEvent::Toggle { anchor, view } | BoardEvent::Show { anchor, view } => {
            BoardEvent::Show { anchor, view }
        }
        other => other,
    };
    if matches!(show, BoardEvent::Hide) {
        return false;
    }
    st.pending = Some(show);
    let start = st
        .board_started
        .is_none_or(|t| t.elapsed() > Duration::from_secs(5));
    if start {
        st.board_started = Some(Instant::now());
    }
    start
}

/// Shows or toggles the drawer, starting it when needed. A drawer that
/// cannot start (no binary, a missing library) is the caller's to know.
fn open_board(d: &Shared, ev: BoardEvent) -> Reply {
    if !to_board(&mut d.lock(), ev) {
        return Reply::ok();
    }
    let failed = |e: String| {
        eprintln!("timetable: {e}");
        let mut st = d.lock();
        st.pending = None;
        st.board_started = None;
        Reply::err(e)
    };
    let mut child = match spawn_board() {
        Ok(c) => c,
        Err(e) => return failed(e),
    };
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(30));
        if !d.lock().boards.is_empty() {
            break;
        }
        if let Ok(Some(status)) = child.try_wait() {
            return failed(format!(
                "the drawer stopped as it started ({status}); see {}",
                paths::tilde(&paths::board_log())
            ));
        }
    }
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Reply::ok()
}

/// The event with this key (`uid@start`): from the agenda, else from the
/// last read (recurring series, and single events within ~410 days;
/// out-of-window events omit `organizer` and `attendees`).
fn find_event(d: &Shared, key: &str) -> Option<Event> {
    let (feed, zone) = {
        let st = d.lock();
        if let Some(e) = st.events.iter().find(|e| e.key() == key) {
            return Some(e.clone());
        }
        (st.feed.clone()?, st.cfg.local_zone())
    };
    let (uid, start) = key.rsplit_once('@')?;
    let start: i64 = start.parse().ok()?;
    let series = ical::Feed {
        events: feed
            .events
            .iter()
            .filter(|e| e.uid == uid)
            .cloned()
            .collect(),
        ..Default::default()
    };
    expand::expand(&series, zone, start, start.checked_add(1)?)
        .events
        .into_iter()
        .find(|e| e.key() == key)
}

/// Joins the event with `key`, or the current or next meeting.
fn do_join(d: &Shared, key: Option<&str>, dry_run: bool) -> Result<String, String> {
    let target = match key {
        Some(k) => find_event(d, k).ok_or("that event is no longer in the agenda"),
        None => {
            let st = d.lock();
            let n = now_secs();
            if agenda::quiet_now(&st.events, n, st.quiet).is_some() {
                return Err("calendar is quiet; run `timetable quiet off` to resume".into());
            }
            let zone = st.cfg.local_zone();
            let t = agenda::join_target(&st.events, n, &st.joined, &st.cfg, zone);
            Ok(t?.clone())
        }
    };
    let e = target?;
    if e.link.is_none() {
        return Err(format!("{} has no meeting link", e.title_or_default()));
    }
    let cfg = d.lock().cfg.clone();
    if dry_run {
        return Ok(format!(
            "Would join {} ({}) at {}",
            e.title_or_default(),
            timetable_core::links::label(e.kind.as_deref().unwrap_or("link")),
            e.link.as_deref().unwrap_or_default()
        ));
    }
    close_drawer(d);
    let done = crate::act::join(&cfg, &e).map_err(|e| format!("{e:#}"))?;
    let mut st = d.lock();
    mark_joined(&mut st.joined, e.key(), now_secs());
    st.board_dirty = true;
    refresh(&mut st, d.ticked());
    Ok(done)
}

/// Opens the event with `key` (or today) in Google Calendar, closing the
/// drawer first as Join does.
fn do_open(d: &Shared, key: Option<&str>, dry_run: bool) -> Result<String, String> {
    let event = match key {
        Some(k) => Some(find_event(d, k).ok_or("that event is no longer in the agenda")?),
        None => None,
    };
    let (cfg, link, what) = {
        let st = d.lock();
        let zone = st.cfg.local_zone();
        if !st.google && !st.events.iter().any(is_google) {
            return Err("only a Google calendar opens in the browser".into());
        }
        let (link, what) = match &event {
            Some(e) => (
                timetable_core::links::google_page(e, st.calendar.as_deref(), zone),
                e.title_or_default().to_string(),
            ),
            None => (
                timetable_core::links::google_day(now_secs(), zone),
                "today".to_string(),
            ),
        };
        (st.cfg.clone(), link, what)
    };
    if dry_run {
        return Ok(format!("Would open {what} at {link}"));
    }
    close_drawer(d);
    crate::act::open(&cfg, &link).map_err(|e| format!("{e:#}"))?;
    Ok(format!("Opened {what} in Google Calendar"))
}

/// An open drawer holds the keyboard on its monitor, and Hyprland keeps
/// that workspace focused while it does: closes it and waits for it to go.
fn close_drawer(d: &Shared) {
    let open = {
        let mut st = d.lock();
        if st.visible {
            st.pending = None;
            broadcast(&mut st.boards, &event_line(&BoardEvent::Hide));
        }
        st.visible
    };
    if open {
        std::thread::sleep(Duration::from_millis(450));
    }
}

/// Adds a joined event's key and forgets those that started over a day ago.
fn mark_joined(joined: &mut Vec<String>, key: String, now: i64) {
    joined.retain(|k| {
        k.rsplit_once('@')
            .and_then(|(_, s)| s.parse::<i64>().ok())
            .is_some_and(|s| s > now - 86400)
    });
    if !joined.contains(&key) {
        joined.push(key);
        joined.sort();
    }
}

fn focus(d: &Shared, action: FocusAction) -> Reply {
    let mut st = d.lock();
    let n = now_secs();
    let zone = st.cfg.local_zone();
    let running = st.focus.is_some_and(|f| f.running(n));
    let start = match action {
        FocusAction::Start => true,
        FocusAction::Stop => false,
        FocusAction::Toggle => !running,
    };
    let reply = if start {
        match agenda::focus_plan(&st.events, n, st.quiet, &st.cfg, zone) {
            Ok(p) => {
                let f = Focus {
                    start: p.start,
                    end: p.end,
                };
                st.focus = Some(f);
                let _ = st.disk.send(Save::Focus(Some(f)));
                Reply {
                    message: Some(format!(
                        "Focus until {} ({} min{})",
                        crate::bar::hhmm(p.end, zone),
                        p.minutes(),
                        p.before
                            .as_ref()
                            .map(|e| format!(", before {}", e.title_or_default()))
                            .unwrap_or_default()
                    )),
                    ..Reply::ok()
                }
            }
            Err(e) => Reply::err(e),
        }
    } else {
        let was = st.focus.take();
        let _ = st.disk.send(Save::Focus(None));
        Reply {
            message: Some(match was.filter(|f| f.running(n)) {
                Some(f) => format!("Focus stopped after {} min", (n - f.start) / 60),
                None => "No focus block was running".into(),
            }),
            ..Reply::ok()
        }
    };
    d.focus_active
        .store(st.focus.is_some_and(|f| f.running(n)), Ordering::Release);
    st.board_dirty = true;
    refresh(&mut st, d.ticked());
    drop(st);
    wake_ticker(d);
    reply
}

fn quiet(d: &Shared, action: QuietAction, until: Option<i64>) -> Reply {
    let mut st = d.lock();
    let n = now_secs();
    let zone = st.cfg.local_zone();
    st.quiet = st.quiet.active(n);
    let enable = match action {
        QuietAction::On => Some(true),
        QuietAction::Off => Some(false),
        QuietAction::Auto => None,
        QuietAction::Toggle => Some(agenda::quiet_now(&st.events, n, st.quiet).is_none()),
    };
    let (next, message) = match enable {
        Some(true) => {
            if let Some(t) = until {
                if t <= n {
                    return Reply::err("quiet deadline must be in the future");
                }
            }
            let msg = match until {
                Some(t) => format!("Quiet {}", quiet_time::format_until(t, n, zone)),
                None => "Quiet until turned off".into(),
            };
            (Quiet::On { until }, msg)
        }
        Some(false) => match agenda::active_away(&st.events, n) {
            Some(e) => {
                let until = e.end.min(quiet_time::next_midnight(n, zone)).max(n + 60);
                let msg = format!(
                    "Resumed {} (overriding {})",
                    quiet_time::format_until(until, n, zone),
                    e.title_or_default()
                );
                (Quiet::Override { until }, msg)
            }
            None => (Quiet::Auto, "Quiet off (auto)".into()),
        },
        None => match agenda::active_away(&st.events, n) {
            Some(e) => (
                Quiet::Auto,
                format!("Quiet set to auto (away: {})", e.title_or_default()),
            ),
            None => (Quiet::Auto, "Quiet set to auto".into()),
        },
    };
    st.quiet = next;
    let _ = st.disk.send(Save::Quiet(next));
    st.board_dirty = true;
    refresh(&mut st, d.ticked());
    drop(st);
    wake_ticker(d);
    Reply {
        message: Some(message),
        ..Reply::ok()
    }
}

/// The longest span one `range` request may ask for.
const RANGE_MAX: i64 = 100 * 86400;

/// Expands the last read for a span the agenda does not cover. The lock is
/// held only to copy the feed's handle and the config: the expansion runs
/// without it, so the bar never waits on a month view.
fn range(d: &Shared, from: i64, to: i64) -> Reply {
    if to <= from || to - from > RANGE_MAX {
        return Reply::err("a range runs forward and covers at most 100 days");
    }
    let (feed, away_feeds, cfg, held) = {
        let st = d.lock();
        let held = match st.feed {
            Some(_) => vec![],
            // Before the first read (started from the cache): what the
            // agenda has.
            None => st
                .events
                .iter()
                .filter(|e| e.start < to && e.end.max(e.start + 1) > from)
                .cloned()
                .collect(),
        };
        (st.feed.clone(), st.away_feeds.clone(), st.cfg.clone(), held)
    };
    let events = match feed {
        Some(feed) => {
            let zone = cfg.local_zone();
            let mut x = expand::expand_with(&feed, zone, from, to, &cfg.calendar.away);
            agenda::mark_own(&mut x.events, &cfg.calendar.own_time);
            let mut added = false;
            for (i, af) in away_feeds.into_iter().enumerate() {
                if let (Some(af), Some(ac)) = (af, cfg.calendar.away_feeds.get(i)) {
                    let ax = expand::expand_away_feed(&af, zone, from, to, &ac.titles, i);
                    if !ax.events.is_empty() {
                        x.events.extend(ax.events);
                        added = true;
                    }
                }
            }
            if added {
                x.events.sort_by(|a, b| {
                    (a.start, !a.all_day, &a.title, &a.uid)
                        .cmp(&(b.start, !b.all_day, &b.title, &b.uid))
                });
            }
            x.events
        }
        None => held,
    };
    Reply {
        events: Some(events),
        ..Reply::ok()
    }
}

/// The next request line, or `None` when the client is gone or sends more
/// than any request holds.
fn read_request(reader: &mut BufReader<Stream>) -> Option<String> {
    let mut line = vec![];
    let n = reader
        .by_ref()
        .take(MAX_REQUEST)
        .read_until(b'\n', &mut line)
        .ok()?;
    if n == 0 || (n as u64 == MAX_REQUEST && !line.ends_with(b"\n")) {
        return None;
    }
    Some(String::from_utf8_lossy(&line).into_owned())
}

/// Adds a subscriber and, when its client goes away, removes it.
fn subscribe(d: &Shared, kind: SubKind, stream: Stream, mut reader: BufReader<Stream>) {
    let id = {
        let mut st = d.lock();
        st.sub_id += 1;
        let Ok(sub) = Sub::new(st.sub_id, stream) else {
            return;
        };
        match kind {
            SubKind::Board => {
                let ev = event_line(&BoardEvent::Snapshot {
                    snapshot: Box::new(snapshot(d, &st)),
                });
                sub.send(&ev.into());
                if let Some(p) = st.pending.take() {
                    sub.send(&event_line(&p).into());
                }
                st.boards.push(sub);
            }
            SubKind::Bar => {
                if !st.bar_line.is_empty() {
                    sub.send(&st.bar_line.as_str().into());
                }
                st.bars.push(sub);
            }
        }
        st.sub_id
    };
    let mut rest = [0u8; 256];
    while matches!(reader.read(&mut rest), Ok(n) if n > 0) {}
    let mut st = d.lock();
    st.bars.retain(|s| s.id != id);
    st.boards.retain(|s| s.id != id);
    if st.boards.is_empty() {
        st.visible = false;
    }
}

fn handle(d: Shared, stream: Stream) {
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut writer = stream;
    let mut reader = BufReader::new(read_half);
    while let Some(line) = read_request(&mut reader) {
        if line.trim().is_empty() {
            continue;
        }
        let req: Request = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                let _ = send_line(
                    &mut writer,
                    &serde_json::to_string(&Reply::err(format!("bad request: {e}")))
                        .unwrap_or_default(),
                );
                continue;
            }
        };
        let reply = match req {
            Request::Ping => Reply {
                version: Some(env!("CARGO_PKG_VERSION").into()),
                ..Reply::ok()
            },
            Request::Snapshot => Reply {
                snapshot: Some(Box::new(snapshot(&d, &d.lock()))),
                ..Reply::ok()
            },
            Request::Subscribe { kind } => {
                subscribe(&d, kind, writer, reader);
                return;
            }
            Request::Toggle { anchor, view } => open_board(&d, BoardEvent::Toggle { anchor, view }),
            Request::Show { anchor, view } => open_board(&d, BoardEvent::Show { anchor, view }),
            Request::Range { from, to } => range(&d, from, to),
            Request::Hide => {
                let mut st = d.lock();
                st.pending = None;
                broadcast(&mut st.boards, &event_line(&BoardEvent::Hide));
                Reply::ok()
            }
            Request::BoardVisible { visible } => {
                d.lock().visible = visible;
                Reply::ok()
            }
            Request::Join { key, dry_run } => match do_join(&d, key.as_deref(), dry_run) {
                Ok(m) => Reply {
                    message: Some(m),
                    ..Reply::ok()
                },
                Err(e) => Reply::err(e),
            },
            Request::Open { key, dry_run } => match do_open(&d, key.as_deref(), dry_run) {
                Ok(m) => Reply {
                    message: Some(m),
                    ..Reply::ok()
                },
                Err(e) => Reply::err(e),
            },
            Request::Refresh => {
                let mut st = d.lock();
                st.fetch_now = true;
                // A refresh also asks the command for the address again and
                // bypasses cached validators and away-feed cadence.
                st.location = None;
                st.validators = None;
                st.away_locations.clear();
                st.away_validators.clear();
                st.away_fetched_at = None;
                st.backoff = 0;
                d.fetch.notify_all();
                Reply::ok()
            }
            Request::Focus { action } => focus(&d, action),
            Request::Quiet { action, until } => quiet(&d, action, until),
            Request::Quit => {
                quit(&d, &mut writer);
                return;
            }
        };
        if !send_line(
            &mut writer,
            &serde_json::to_string(&reply).unwrap_or_default(),
        ) {
            return;
        }
    }
}

/// Stops: the drawer is told, files are finished, the client is answered.
fn quit(d: &Shared, client: &mut Stream) {
    let (tx, done) = mpsc::channel();
    {
        let mut st = d.lock();
        broadcast(&mut st.boards, &event_line(&BoardEvent::Quit));
        let _ = st.disk.send(Save::Flush(tx));
    }
    let _ = done.recv_timeout(Duration::from_secs(2));
    // Time for the drawer's line to go out.
    std::thread::sleep(Duration::from_millis(100));
    send_line(
        client,
        &serde_json::to_string(&Reply::ok()).unwrap_or_default(),
    );
    std::process::exit(0);
}

pub fn run() -> Result<i32> {
    // Where a panic was, never what it says: it may quote an event.
    std::panic::set_hook(Box::new(|info| {
        eprintln!(
            "timetable: internal error at {}",
            info.location().map(|l| l.to_string()).unwrap_or_default()
        );
    }));
    let listener = Listener::bind()?;
    paths::rotate_log(&paths::daemon_log(), paths::MAX_LOG_BYTES);
    let socket = timetable_core::transport::socket_identity();
    let mtime = config_mtime();
    let (cfg, cfg_error) = Config::load();
    let cfg_error = cfg_error.map(|e| {
        eprintln!("timetable: {e}");
        format!("using the defaults: {e}")
    });
    let n = now_secs();
    let cache = load_cache().filter(|c| n - (c.fetched_at as i64) < 7 * 86400);
    let focus = load_focus().filter(|f| f.running(n));
    if focus.is_none() {
        save_focus(None);
    }
    let quiet = load_quiet().active(n);
    if quiet.is_auto() {
        save_quiet(Quiet::Auto);
    }
    let has_source = fetch::source(&cfg) != Source::None;
    let (disk, saves) = mpsc::channel();
    std::thread::spawn(move || writer(saves));
    let started_at = now();
    let initial_focus_active = focus.is_some_and(|f| f.running(n));
    let mut st = State {
        cfg,
        cfg_error,
        events: vec![],
        fetched_at: None,
        cache_saved_at: None,
        attempted_at: None,
        error: None,
        cached: false,
        location: None,
        validators: None,
        last_window: None,
        away_locations: vec![],
        away_validators: vec![],
        away_feeds: vec![],
        away_events: vec![],
        away_warnings: vec![],
        away_fetched_at: None,
        focus,
        quiet,
        reminded: load_reminded(),
        joined: vec![],
        calendar: None,
        feed: None,
        google: false,
        primary_warnings: vec![],
        warnings: vec![],
        backoff: 0,
        fetching_since: None,
        disk,
        fetch_now: false,
        board_dirty: false,
        boards: vec![],
        bars: vec![],
        sub_id: 0,
        bar_line: String::new(),
        pending: None,
        board_started: None,
        visible: false,
    };
    if let (Some(c), true) = (cache, has_source) {
        st.events = c.events;
        st.fetched_at = Some(c.fetched_at);
        st.cache_saved_at = Some(c.fetched_at);
        st.cached = true;
    }
    refresh(&mut st, started_at);
    let d: Shared = Arc::new(Daemon {
        state: Mutex::new(st),
        tick_mu: Mutex::new(()),
        tick: Condvar::new(),
        tick_dirty: AtomicBool::new(false),
        focus_active: AtomicBool::new(initial_focus_active),
        ticked_at: AtomicU64::new(started_at.to_bits()),
        fetch: Condvar::new(),
    });
    {
        let d = d.clone();
        std::thread::spawn(move || fetcher(d));
    }
    {
        let d = d.clone();
        let watch = Watch {
            at: Instant::now(),
            mtime,
            missing: false,
            socket,
            next_clock: 0.0,
        };
        std::thread::spawn(move || ticker(d, watch));
    }
    eprintln!("timetable: listening on {}", paths::socket_path().display());
    loop {
        match listener.accept() {
            Ok(incoming) => {
                let d = d.clone();
                std::thread::spawn(move || {
                    if let Some(stream) = incoming.authorize() {
                        handle(d, stream);
                    }
                });
            }
            Err(e) => {
                eprintln!("timetable: accept failed: {e}");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reminder_keys() {
        assert_eq!(key_start("abc@google.com@1794333600#5"), Some(1794333600));
        assert_eq!(key_start("bad"), None);
    }

    #[test]
    fn reads_back_off_while_the_address_fails() {
        let mins = |failing, n| next_read(5, failing, n).as_secs() / 60;
        assert_eq!(mins(false, 0), 5);
        assert_eq!(mins(true, 0), 1);
        let waits: Vec<u64> = (1..9).map(|n| mins(true, n)).collect();
        assert_eq!(waits, vec![1, 2, 4, 8, 16, 30, 30, 30]);
    }

    #[cfg(unix)]
    #[test]
    fn a_subscriber_that_never_reads_is_dropped_and_waited_for_by_no_one() {
        let (ours, _theirs) = Stream::pair().unwrap();
        let mut subs = vec![Sub::new(1, ours).unwrap()];
        let line = "x".repeat(1 << 20);
        let t = Instant::now();
        for _ in 0..QUEUE + 3 {
            broadcast(&mut subs, &line);
        }
        assert!(subs.is_empty());
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn joined_keys_are_kept_a_day() {
        let mut j = vec!["old@google.com@1000".to_string()];
        mark_joined(&mut j, "b@200000".into(), 100_000);
        mark_joined(&mut j, "a@200000".into(), 100_000);
        mark_joined(&mut j, "a@200000".into(), 100_000);
        assert_eq!(j, vec!["a@200000", "b@200000"]);
    }
}
