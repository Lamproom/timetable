//! The drawer: the date and the state, three zone tiles, the next (or
//! current) meeting with Join, Green room and Copy link, the day with its free
//! gaps and a now line, and the focus card. The day is a strip across the drawer
//! with the rest of today listed under it, or a timeline beside the rest;
//! a button and `v` switch between them. The Day | Month switch (and `m`)
//! swaps the day for the month: six weeks of days, each a tiny day strip,
//! and a click on one opens it. One date is the cursor for both: the day
//! the day view shows is the day the month outlines.

use crate::canvas::{Axis, Canvas, Place};
use bar_anchor::config::Scale;
use bar_anchor::drawer::{self as shell, Close, Opening, Presence, ToggleAction};
use bar_anchor::keys::{self, Nav, NavKeys, Press};
use bar_anchor::kit;
use bar_anchor::link::Link;
use bar_anchor::widgets::{clear, label, wrapped, Header, Notice, Status, Tabs, Tone};
use bar_anchor::Anchor;
use chrono::{DateTime, Datelike, NaiveDate, Utc, Weekday};
use chrono_tz::Tz;
use gtk::prelude::*;
use gtk::{gdk, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::process::{Command, Stdio};
use std::rc::{Rc, Weak};
use std::time::Duration;
use timetable_core::agenda::{self, QuietReason, Span, State};
use timetable_core::config::Config;
use timetable_core::expand::{self, local_date, midnight};
use timetable_core::links;
use timetable_core::model::{Answer, Event, Focus, Quiet, Snapshot, Source};
use timetable_core::paths;
use timetable_core::protocol::{Event as BoardEvent, FocusAction, OpenView, QuietAction, Request};
use timetable_core::quiet;
use timetable_core::text::{ago, countdown, minutes};
use timetable_core::view::{self, Loaded, RangeCache};

pub enum Msg {
    /// Another app's drawer opened: close this one.
    OtherDrawerOpened,
    /// The daemon's subscription: connected, an event, gone.
    Link(Link<BoardEvent>),
    /// The config changed.
    Reload,
    /// What was asked for could not be done, and why.
    Failed(String),
    /// Logbook's green room opened.
    GreenRoom,
    /// The daemon's answer to a `range` request: `None` when it failed.
    Range {
        span: Span,
        events: Option<Vec<Event>>,
    },
}

// The strip, top to bottom: the now tag, the event lanes, the hour ticks.
// Pixels at the default scale; `Drawer::scale` stretches them with the text.
const TAG_H: f64 = 15.0;
const LANE_H: f64 = 24.0;
const TICK_H: f64 = 14.0;
// The timeline: its hour column, and the inset above and below the day.
const HOURS_W: i32 = 40;
const TL_PAD: f64 = 8.0;
// A day in the month: its height, the band its all-day ribbons run in, and
// the tiny strip along its foot.
const CELL_H: i32 = 70;
const RIB_Y: f64 = 25.0;
const RIB_H: f64 = 15.0;
const MINI_H: i32 = 12;
/// How far the cursor may wander from today, either way.
const MAX_DAYS: i64 = 36500;
/// Timetable's own widgets, over bar-anchor's look.
const APP_CSS: &str = include_str!("style.css");
/// The Lamproom app with the green room.
const LOGBOOK: &str = "logbook";
/// How long `logbook greenroom` has to fail before it is taken to be open.
const GREEN_ROOM_GRACE: Duration = Duration::from_millis(300);

/// How the drawer shows the day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    /// A strip across the drawer, the rest of today listed under it.
    Strip,
    /// A timeline in its own column, beside the zones, Now and Focus.
    Timeline,
}

impl View {
    fn load() -> View {
        match std::fs::read_to_string(paths::view_file()) {
            Ok(s) if s.trim() == "timeline" => View::Timeline,
            _ => View::Strip,
        }
    }

    fn save(self) {
        let _ = std::fs::create_dir_all(paths::state_dir());
        let _ = std::fs::write(
            paths::view_file(),
            match self {
                View::Strip => "strip\n",
                View::Timeline => "timeline\n",
            },
        );
    }

    fn other(self) -> View {
        match self {
            View::Strip => View::Timeline,
            View::Timeline => View::Strip,
        }
    }
}

/// Today as the strip and the timeline draw it.
struct Day<'a> {
    s0: i64,
    s1: i64,
    now: i64,
    zone: Tz,
    timed: &'a [&'a Event],
    /// Each timed event's lane and its overlapping group's lane count.
    lanes: Vec<(usize, usize)>,
    /// Where nothing is on from now on, drawn dashed.
    gaps: Vec<(i64, i64)>,
    next: Option<String>,
    focus: Option<Focus>,
    /// Today is quiet (manual mute or active away event): meetings dim.
    quiet: bool,
    /// Events open in Google Calendar, through this.
    open: Option<&'a async_channel::Sender<Msg>>,
}

impl Day<'_> {
    /// Where `t` falls in the day, 0 to 1.
    fn f(&self, t: i64) -> f64 {
        ((t - self.s0) as f64 / (self.s1 - self.s0) as f64).clamp(0.0, 1.0)
    }

    /// Whole hours in the day.
    fn hours(&self) -> Vec<i64> {
        view::hours((self.s0, self.s1), self.zone)
    }

    fn event(&self, e: &Event, text: &str) -> gtk::Label {
        let l = label(text, &["ev"]);
        l.set_ellipsize(gtk::pango::EllipsizeMode::End);
        if self.quiet && e.meeting() {
            l.add_css_class("silenced");
            if e.end <= self.now {
                l.add_css_class("past");
            }
        } else if e.running(self.now) {
            l.add_css_class("current");
        } else if e.end <= self.now {
            l.add_css_class("past");
        } else if self.next.as_deref() == Some(&e.key()) {
            l.add_css_class("next");
        }
        if e.own {
            l.add_css_class("own");
        }
        match e.answer {
            Answer::Yes => {}
            Answer::Maybe => l.add_css_class("maybe"),
            Answer::Unanswered => l.add_css_class("unanswered"),
        }
        let note = match (e.away, e.own, self.quiet && e.meeting(), e.answer.label()) {
            (true, _, _, _) => " (away)".to_string(),
            (false, true, _, _) => " (own time)".to_string(),
            (false, false, true, _) => " (quiet)".to_string(),
            (false, false, false, Some(a)) => format!(" ({a})"),
            (false, false, false, None) => String::new(),
        };
        let tip = format!(
            "{} to {}  {}{note}",
            hhmm(e.start, self.zone),
            hhmm(e.end, self.zone),
            e.title_or_default()
        );
        match self.open {
            Some(tx) => {
                l.set_tooltip_text(Some(&format!("{tip}\n{EDIT_TIP}")));
                editable(&l, e.key(), tx);
            }
            None => l.set_tooltip_text(Some(&tip)),
        }
        l
    }

    /// A dashed free gap saying how long it is.
    fn gap(&self, a: i64, b: i64) -> gtk::Box {
        let g = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        g.add_css_class("gap");
        if self.focus.is_some_and(|f| f.start < b && f.end > a) {
            g.add_css_class("focus");
        }
        let l = label(&format!("{} free", minutes((b - a) / 60)), &[]);
        l.set_ellipsize(gtk::pango::EllipsizeMode::End);
        l.set_hexpand(true);
        g.append(&l);
        g.set_tooltip_text(Some(&format!(
            "Free {} to {} ({})",
            hhmm(a, self.zone),
            hhmm(b, self.zone),
            minutes((b - a) / 60)
        )));
        g
    }
}

fn rule(w: i32, h: i32, class: &str) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    b.add_css_class(class);
    b.set_size_request(w, h);
    b
}

fn button(text: &str, tip: &str) -> gtk::Button {
    let b = gtk::Button::with_label(text);
    b.set_tooltip_text(Some(tip));
    b.set_focus_on_click(false);
    b
}

const EDIT_TIP: &str = "Click to open it in Google Calendar";

/// A click opens the event in Google Calendar, where it is edited: the
/// drawer only shows the calendar.
fn editable(w: &impl IsA<gtk::Widget>, key: String, tx: &async_channel::Sender<Msg>) {
    w.add_css_class("editable");
    w.set_cursor_from_name(Some("pointer"));
    let click = gtk::GestureClick::new();
    let tx = tx.clone();
    click.connect_released(move |g, _, _, _| {
        g.set_state(gtk::EventSequenceState::Claimed);
        send(
            &tx,
            Request::Open {
                key: Some(key.clone()),
                dry_run: false,
            },
        );
    });
    w.add_controller(click);
}

/// Asks the daemon, on a thread of its own. What it could not do comes back
/// to be shown: a click that does nothing says why.
fn send(tx: &async_channel::Sender<Msg>, req: Request) {
    let tx = tx.clone();
    std::thread::spawn(move || {
        let failed = match timetable_core::protocol::request(&req) {
            Ok(r) => r.error,
            Err(e) => Some(format!("{e:#}")),
        };
        if let Some(e) = failed {
            let _ = tx.send_blocking(Msg::Failed(e));
        }
    });
}

/// Without layer-shell (an X11 session) nothing stretches the window over
/// the monitor: it is the first monitor's size instead.
fn plain_size() -> (i32, i32) {
    gdk::Display::default()
        .and_then(|d| d.monitors().item(0))
        .and_downcast::<gdk::Monitor>()
        .map(|m| (m.geometry().width(), m.geometry().height()))
        .unwrap_or((480, 640))
}

/// The monitor the drawer opens on: the anchor's, else the one it was on,
/// else the first.
fn open_monitor(anchor: Option<&Anchor>, window: &gtk::ApplicationWindow) -> Option<gdk::Monitor> {
    if let Some(m) = anchor
        .and_then(|a| a.monitor.as_deref())
        .and_then(shell::find_monitor)
    {
        return Some(m);
    }
    let display = gdk::Display::default()?;
    window
        .surface()
        .and_then(|s| display.monitor_at_surface(&s))
        .or_else(|| display.monitors().item(0).and_downcast::<gdk::Monitor>())
}

/// The drawers' state color for the bar's state: free time and focus are
/// go, a meeting coming or under way is frost, one about to start caution,
/// one starting now stop. Own time is go too, softened by `own`.
fn status(state: State) -> Status {
    match state {
        State::Free | State::Focus | State::Own => Status::Go,
        State::Next | State::In => Status::Frost,
        State::Soon => Status::Caution,
        State::Now => Status::Stop,
        State::Quiet | State::Offline => Status::Idle,
    }
}

fn local(t: i64, zone: Tz) -> DateTime<Tz> {
    DateTime::<Utc>::from_timestamp(t, 0)
        .unwrap_or_default()
        .with_timezone(&zone)
}

fn hhmm(t: i64, zone: Tz) -> String {
    local(t, zone).format("%H:%M").to_string()
}

/// `+8h`, `-5h30m`: a zone's offset from the local one.
fn offset(tz: Tz, zone: Tz, now: i64) -> String {
    use chrono::Offset;
    let at = |z: Tz| {
        local(now, zone)
            .with_timezone(&z)
            .offset()
            .fix()
            .local_minus_utc()
    };
    let diff = (at(tz) - at(zone)) / 60;
    if diff == 0 {
        return "same".into();
    }
    let sign = if diff > 0 { "+" } else { "-" };
    let (h, m) = (diff.abs() / 60, diff.abs() % 60);
    if m == 0 {
        format!("{sign}{h}h")
    } else {
        format!("{sign}{h}h{m:02}")
    }
}

/// "TODAY", "TOMORROW", "THU DEC 17", "MON JAN 4 2027".
fn day_title(day: NaiveDate, today: NaiveDate) -> String {
    match day.signed_duration_since(today).num_days() {
        0 => "TODAY".into(),
        1 => "TOMORROW".into(),
        -1 => "YESTERDAY".into(),
        _ if day.year() == today.year() => day.format("%a %b %-d").to_string().to_uppercase(),
        _ => day.format("%a %b %-d %Y").to_string().to_uppercase(),
    }
}

/// `10h`, `6h 15m`, `45m`: free time in a month cell.
fn short_minutes(m: i64) -> String {
    match (m / 60, m % 60) {
        (0, r) => format!("{r}m"),
        (h, 0) => format!("{h}h"),
        (h, r) => format!("{h}h {r}m"),
    }
}

fn weekend(day: NaiveDate) -> bool {
    matches!(day.weekday(), Weekday::Sat | Weekday::Sun)
}

/// A row of small buttons styled like the day's.
fn nav_box(buttons: &[&gtk::Button]) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    b.add_css_class("actions");
    b.add_css_class("view");
    for x in buttons {
        b.append(*x);
    }
    b
}

/// What a button does.
type Action = Box<dyn Fn(&Rc<Drawer>)>;

fn set_class(w: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        if !w.has_css_class(class) {
            w.add_css_class(class);
        }
    } else if w.has_css_class(class) {
        w.remove_css_class(class);
    }
}

#[derive(Clone, PartialEq, Eq)]
struct DaySig {
    large: u32,
    view: View,
    offset: i64,
    minute: i64,
    today: NaiveDate,
    snap_rev: u64,
    range_rev: u64,
    focus: Option<Focus>,
    quiet: Quiet,
    google: bool,
    connected: bool,
    ws: Weekday,
}

#[derive(Clone, PartialEq, Eq)]
struct MonthSig {
    large: u32,
    year: i32,
    month: u32,
    today: NaiveDate,
    minute: i64,
    snap_rev: u64,
    range_rev: u64,
    ws: Weekday,
}

#[derive(Clone, PartialEq, Eq)]
struct MiniSig {
    year: i32,
    month: u32,
    today: NaiveDate,
    snap_rev: u64,
    range_rev: u64,
    ws: Weekday,
}

struct ZoneTile {
    tz: Tz,
    meta: gtk::Label,
    big: gtk::Label,
}

pub struct Drawer {
    me: RefCell<Weak<Drawer>>,
    tx: async_channel::Sender<Msg>,
    /// The window, the panel's place and motion, and the click outside.
    shell: Rc<shell::Drawer>,
    #[cfg(test)]
    panel: gtk::Box,
    snap: RefCell<Option<Snapshot>>,
    cfg: RefCell<Config>,
    /// The daemon answers.
    connected: Cell<bool>,

    header: Header,
    quiet_btn: gtk::Button,
    quiet_picker: gtk::Box,
    quiet_2h_btn: gtk::Button,
    quiet_today_btn: gtk::Button,
    quiet_mon_btn: gtk::Button,
    quiet_indef_btn: gtk::Button,
    quiet_resume_btn: gtk::Button,
    picker_open: Cell<bool>,
    quiet_banner: gtk::Box,
    quiet_banner_text: gtk::Label,
    quiet_banner_btn: gtk::Button,
    quiet_banner_action: Cell<QuietAction>,
    allday: gtk::Label,
    /// What went wrong: just now, with the daemon, the config or the
    /// calendar.
    notice: Notice,

    zones: gtk::Box,
    tiles: RefCell<Vec<ZoneTile>>,
    zones_sig: RefCell<Vec<(Tz, String)>>,

    next_card: gtk::Box,
    next_head: gtk::Label,
    next_kind: gtk::Label,
    next_title: gtk::Label,
    next_when: gtk::Label,
    next_then: gtk::Label,
    join_btn: gtk::Button,
    green_btn: gtk::Button,
    copy_btn: gtk::Button,
    next_event: RefCell<Option<Event>>,

    view: Cell<View>,
    /// The day or the month.
    mode: Cell<OpenView>,
    /// Day | Month.
    tabs: Tabs<OpenView>,
    /// The cursor, in days from today: the day the day view shows and the
    /// month view outlines. Back to 0 when the drawer closes.
    offset: Cell<i64>,
    day_name: gtk::Label,
    today_btn: gtk::Button,
    body: gtk::Box,
    cols: gtk::Box,
    /// Around both, when they do not fit.
    scroll: gtk::ScrolledWindow,
    left: gtk::Box,
    right: gtk::Box,
    today: gtk::Box,
    view_btn: gtk::Button,
    strip_aside: gtk::Label,
    strip: Canvas,
    timeline: gtk::Box,
    hours: Canvas,
    lanes: Canvas,
    rows: gtk::Box,
    day_sig: RefCell<Option<DaySig>>,

    focus_card: gtk::Box,
    focus_aside: gtk::Label,
    focus_count: gtk::Label,
    focus_text: gtk::Label,
    focus_btn: gtk::Button,
    footer: gtk::Box,
    hints_sig: RefCell<Vec<(String, String)>>,

    month: gtk::Box,
    month_name: gtk::Label,
    month_aside: gtk::Label,
    month_today: gtk::Button,
    dow: gtk::Box,
    weeks: gtk::Box,
    month_sig: RefCell<Option<MonthSig>>,
    month_cells: RefCell<Vec<(NaiveDate, gtk::Box)>>,
    month_cur: Cell<Option<NaiveDate>>,

    mini: gtk::Box,
    mini_name: gtk::Label,
    mini_today: gtk::Button,
    mini_grid: gtk::Grid,
    mini_sig: RefCell<Option<MiniSig>>,
    mini_cells: RefCell<Vec<(NaiveDate, gtk::Box)>>,
    mini_cur: Cell<Option<NaiveDate>>,
    /// Navigation buttons and the steps they take: days, then months.
    steps: Vec<(gtk::Button, i64, i32)>,

    /// Months the daemon expanded, newest last, and the spans asked for.
    /// Both are dropped when the calendar is read again.
    ranges: RefCell<RangeCache>,
    ranges_for: Cell<Option<f64>>,
    snap_rev: Cell<u64>,
    range_rev: Cell<u64>,
    render_dirty: Cell<bool>,
    last_minute: Cell<i64>,
    last_focus_active: Cell<bool>,
}

impl Drawer {
    pub fn new(app: &gtk::Application, tx: async_channel::Sender<Msg>) -> Rc<Drawer> {
        let (cfg, _) = Config::load();

        // ---- header: the lamp, the name over the day, Day | Month, the chip
        let header = Header::new("TIMETABLE");
        let tabs = Tabs::new(&[(OpenView::Day, "Day"), (OpenView::Month, "Month")], true);
        tabs.set_compact(true);
        tabs.widget().set_valign(gtk::Align::Center);
        tabs.select(OpenView::Day);
        header
            .root
            .insert_child_after(tabs.widget(), header.brand.parent().as_ref());
        let quiet_btn = button("Quiet", "Pause reminders and bar alerts (q)");
        let qbox = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        qbox.add_css_class("actions");
        qbox.add_css_class("view");
        qbox.set_valign(gtk::Align::Center);
        qbox.append(&quiet_btn);
        header.root.insert_child_after(&qbox, Some(tabs.widget()));

        let allday = wrapped("", &["allday"], Some(2));
        allday.set_visible(false);

        let quiet_banner_text = label("", &["banner-text"]);
        quiet_banner_text.set_hexpand(true);
        quiet_banner_text.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let quiet_banner_btn = button("Resume", "Resume reminders and bar alerts");
        let qb_actions = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        qb_actions.add_css_class("actions");
        qb_actions.add_css_class("view");
        qb_actions.append(&quiet_banner_btn);
        let quiet_banner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        quiet_banner.add_css_class("quiet-banner");
        quiet_banner.append(&quiet_banner_text);
        quiet_banner.append(&qb_actions);
        quiet_banner.set_visible(false);

        let quiet_2h_btn = button("2 hours", "Quiet for 2 hours");
        let quiet_today_btn = button("Rest of today", "Quiet until midnight");
        let quiet_mon_btn = button("Until Monday", "Quiet until next Monday at midnight");
        let quiet_indef_btn = button("Until turned off", "Stay quiet until you resume");
        let quiet_resume_btn = button("Resume", "Resume reminders and bar alerts");
        let qp_btns = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        qp_btns.add_css_class("actions");
        qp_btns.add_css_class("view");
        for b in [
            &quiet_2h_btn,
            &quiet_today_btn,
            &quiet_mon_btn,
            &quiet_indef_btn,
            &quiet_resume_btn,
        ] {
            qp_btns.append(b);
        }
        let quiet_picker = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        quiet_picker.add_css_class("quiet-picker");
        quiet_picker.append(&label("QUIET FOR", &["t-label"]));
        quiet_picker.append(&qp_btns);
        quiet_picker.set_visible(false);

        let notice = Notice::new();

        // ---- zones
        let zones = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        zones.set_homogeneous(true);

        // ---- next
        let next_head = label("NEXT", &["t-label"]);
        next_head.set_hexpand(true);
        let next_kind = label("", &["t-label"]);
        let nrow = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        nrow.append(&next_head);
        nrow.append(&next_kind);
        let next_title = label("", &["event-title"]);
        next_title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let next_when = label("", &["when"]);
        next_when.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let next_then = label("", &["then"]);
        next_then.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let join_btn = button(
            "Join",
            "Switch to the meeting workspace and open the link (j)",
        );
        let green_btn = button(
            "Green room",
            "Check your camera, mic and lights first, in Logbook (g)",
        );
        let copy_btn = button("Copy link", "Copy the meeting link (c)");
        let btns = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        btns.add_css_class("actions");
        btns.append(&join_btn);
        btns.append(&green_btn);
        btns.append(&copy_btn);
        let next_card = gtk::Box::new(gtk::Orientation::Vertical, 5);
        next_card.add_css_class("card");
        next_card.append(&nrow);
        next_card.append(&next_title);
        next_card.append(&next_when);
        next_card.append(&btns);
        next_card.append(&next_then);

        // ---- today
        let trow = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let prev_btn = button("\u{2039}", "The day before (\u{2190})");
        let next_btn = button("\u{203a}", "The day after (\u{2192})");
        let today_btn = button("Today", "Back to today (t)");
        let nav = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        nav.add_css_class("actions");
        nav.add_css_class("view");
        nav.append(&prev_btn);
        nav.append(&next_btn);
        let tl = label("TODAY", &["t-label", "day-name"]);
        tl.set_hexpand(true);
        let back = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        back.add_css_class("actions");
        back.add_css_class("view");
        back.append(&today_btn);
        let strip_aside = label("", &["t-label"]);
        strip_aside.set_valign(gtk::Align::Center);
        let view_btn = button("", "");
        let vbox = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        vbox.add_css_class("actions");
        vbox.add_css_class("view");
        vbox.append(&view_btn);
        tl.set_valign(gtk::Align::Center);
        trow.append(&nav);
        trow.append(&tl);
        trow.append(&back);
        trow.append(&strip_aside);
        trow.append(&vbox);
        let strip = Canvas::new();
        strip.add_css_class("daystrip");
        let hours = Canvas::new();
        hours.set_size_request(HOURS_W, -1);
        let lanes = Canvas::new();
        lanes.set_hexpand(true);
        let timeline = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        timeline.add_css_class("daystrip");
        timeline.add_css_class("timeline");
        timeline.append(&hours);
        timeline.append(&lanes);
        let rows = gtk::Box::new(gtk::Orientation::Vertical, 2);
        rows.add_css_class("rows");
        let today = gtk::Box::new(gtk::Orientation::Vertical, 6);
        today.append(&trow);
        today.append(&strip);
        today.append(&timeline);
        today.append(&rows);

        // ---- focus
        let frow = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let fl = label("FOCUS", &["t-label", "head"]);
        fl.set_hexpand(true);
        let focus_aside = label("", &["t-label"]);
        frow.append(&fl);
        frow.append(&focus_aside);
        let focus_count = label("", &["countdown"]);
        let focus_text = wrapped("", &[], None);
        let focus_btn = button("Start focus block", "Start or stop a focus block (f)");
        let fbtns = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        fbtns.add_css_class("actions");
        fbtns.append(&focus_btn);
        let focus_card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        focus_card.add_css_class("card");
        focus_card.append(&frow);
        focus_card.append(&focus_count);
        focus_card.append(&focus_text);
        focus_card.append(&fbtns);

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        footer.add_css_class("footer");

        // ---- the month
        let m_prev_year = button("\u{ab}", "The year before (Shift+PgUp)");
        let m_prev = button("\u{2039}", "The month before (PgUp)");
        let m_next = button("\u{203a}", "The month after (PgDn)");
        let m_next_year = button("\u{bb}", "The year after (Shift+PgDn)");
        let month_today = button("Today", "Back to today (t)");
        let month_name = label("", &["t-label", "month-name"]);
        month_name.set_valign(gtk::Align::Center);
        let month_aside = label("", &["t-label", "free-left"]);
        month_aside.set_valign(gtk::Align::Center);
        month_aside.set_hexpand(true);
        month_aside.set_xalign(1.0);
        let mrow = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        mrow.append(&nav_box(&[&m_prev_year, &m_prev, &m_next, &m_next_year]));
        mrow.append(&month_name);
        mrow.append(&nav_box(&[&month_today]));
        mrow.append(&month_aside);
        let dow = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dow.set_homogeneous(true);
        let weeks = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let month = gtk::Box::new(gtk::Orientation::Vertical, 6);
        month.add_css_class("month");
        month.append(&mrow);
        month.append(&dow);
        month.append(&weeks);

        // ---- the mini month (the timeline's left column)
        let n_prev_year = button("\u{ab}", "The year before (Shift+PgUp)");
        let n_prev = button("\u{2039}", "The month before (PgUp)");
        let n_next = button("\u{203a}", "The month after (PgDn)");
        let n_next_year = button("\u{bb}", "The year after (Shift+PgDn)");
        let mini_today = button("Today", "Back to today (t)");
        let mini_name = label("", &["t-label"]);
        mini_name.set_hexpand(true);
        mini_name.set_valign(gtk::Align::Center);
        let nrow = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        nrow.append(&mini_name);
        nrow.append(&nav_box(&[&mini_today]));
        nrow.append(&nav_box(&[&n_prev_year, &n_prev, &n_next, &n_next_year]));
        let mini_grid = gtk::Grid::new();
        mini_grid.set_column_homogeneous(true);
        mini_grid.set_row_spacing(1);
        mini_grid.set_column_spacing(1);
        mini_grid.add_css_class("mm");
        let mini = gtk::Box::new(gtk::Orientation::Vertical, 6);
        mini.add_css_class("card");
        mini.append(&nrow);
        mini.append(&mini_grid);
        let steps = vec![
            (prev_btn.clone(), -1, 0),
            (next_btn.clone(), 1, 0),
            (m_prev_year, 0, -12),
            (m_prev, 0, -1),
            (m_next, 0, 1),
            (m_next_year, 0, 12),
            (n_prev_year, 0, -12),
            (n_prev, 0, -1),
            (n_next, 0, 1),
            (n_next_year, 0, 12),
        ];

        // The strip view stacks everything in `body`; the timeline view
        // puts the day in the right column of `cols`. `apply_view` moves
        // the parts between them.
        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let left = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let right = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let cols = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        cols.set_homogeneous(true);
        cols.append(&left);
        cols.append(&right);

        let panel = gtk::Box::new(gtk::Orientation::Vertical, 12);
        panel.add_css_class("panel");
        panel.append(&header.root);
        panel.append(&allday);
        panel.append(&quiet_banner);
        panel.append(&quiet_picker);
        panel.append(notice.widget());
        // Everything between the header and the footer scrolls when the
        // monitor (or `drawer.max_height`) has no room for it.
        let middle = gtk::Box::new(gtk::Orientation::Vertical, 0);
        middle.append(&body);
        middle.append(&cols);
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_propagate_natural_height(true);
        scroll.set_propagate_natural_width(true);
        scroll.set_vexpand(true);
        scroll.set_child(Some(&middle));
        panel.append(&scroll);
        panel.append(&footer);

        // The width is set again as it opens, from `drawer.width` and the
        // monitor it opens on.
        let shell = shell::Drawer::new(
            app,
            &panel,
            shell::Options {
                max_height: cfg.drawer.max_height,
                gap: cfg.drawer.gap,
                plain_size: plain_size(),
                ..shell::Options::new("timetable", "Timetable")
            },
        );
        bar_anchor::look::install(
            shell.window(),
            "timetable",
            APP_CSS,
            Some(paths::style_file()),
        );
        bar_anchor::look::set_font(cfg.theme.font.as_deref());

        let d = Rc::new(Drawer {
            me: RefCell::new(Weak::new()),
            tx,
            shell,
            #[cfg(test)]
            panel,
            snap: RefCell::new(None),
            cfg: RefCell::new(cfg),
            connected: Cell::new(false),
            header,
            quiet_btn,
            quiet_picker,
            quiet_2h_btn,
            quiet_today_btn,
            quiet_mon_btn,
            quiet_indef_btn,
            quiet_resume_btn,
            picker_open: Cell::new(false),
            quiet_banner,
            quiet_banner_text,
            quiet_banner_btn,
            quiet_banner_action: Cell::new(QuietAction::Off),
            allday,
            notice,
            zones,
            tiles: RefCell::new(vec![]),
            zones_sig: RefCell::new(vec![]),
            next_card,
            next_head,
            next_kind,
            next_title,
            next_when,
            next_then,
            join_btn,
            green_btn,
            copy_btn,
            next_event: RefCell::new(None),
            view: Cell::new(View::load()),
            mode: Cell::new(OpenView::Day),
            tabs,
            offset: Cell::new(0),
            day_name: tl,
            today_btn,
            body,
            cols,
            scroll,
            left,
            right,
            today,
            view_btn,
            strip_aside,
            strip,
            timeline,
            hours,
            lanes,
            rows,
            day_sig: RefCell::new(None),
            focus_card,
            focus_aside,
            focus_count,
            focus_text,
            focus_btn,
            footer,
            hints_sig: RefCell::new(vec![]),
            month,
            month_name,
            month_aside,
            month_today,
            dow,
            weeks,
            month_sig: RefCell::new(None),
            month_cells: RefCell::new(vec![]),
            month_cur: Cell::new(None),
            mini,
            mini_name,
            mini_today,
            mini_grid,
            mini_sig: RefCell::new(None),
            mini_cells: RefCell::new(vec![]),
            mini_cur: Cell::new(None),
            steps,
            ranges: RefCell::new(RangeCache::default()),
            ranges_for: Cell::new(None),
            snap_rev: Cell::new(0),
            range_rev: Cell::new(0),
            render_dirty: Cell::new(true),
            last_minute: Cell::new(-1),
            last_focus_active: Cell::new(false),
        });
        *d.me.borrow_mut() = Rc::downgrade(&d);
        d.apply_view();
        d.connect();
        d
    }

    /// Shared open flag for background listeners (`boot::join_drawers_when`).
    pub fn open_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.shell.open_flag()
    }

    /// Exits `app` after staying hidden past `default_timeout` (or the suite
    /// config's `idle_exit_secs`).
    pub fn enable_idle_exit(
        &self,
        app: &gtk::Application,
        default_timeout: Duration,
        can_exit: impl Fn() -> bool + 'static,
    ) {
        self.shell.enable_idle_exit(app, default_timeout, can_exit);
    }

    /// Puts the parts where the current mode and view want them.
    fn apply_view(&self) {
        let view = self.view.get();
        let mode = self.mode.get();
        let parts: [gtk::Widget; 6] = [
            self.zones.clone().upcast(),
            self.next_card.clone().upcast(),
            self.today.clone().upcast(),
            self.focus_card.clone().upcast(),
            self.month.clone().upcast(),
            self.mini.clone().upcast(),
        ];
        for w in &parts {
            if let Some(p) = w.parent().and_downcast::<gtk::Box>() {
                p.remove(w);
            }
        }
        let [zones, next, today, focus, month, mini] = &parts;
        match (mode, view) {
            (OpenView::Month, _) => {
                self.body.append(next);
                self.body.append(month);
            }
            (OpenView::Day, View::Strip) => {
                for w in [zones, next, today, focus] {
                    self.body.append(w);
                }
            }
            (OpenView::Day, View::Timeline) => {
                self.left.append(zones);
                self.left.append(next);
                self.left.append(mini);
                self.left.append(focus);
                self.right.append(today);
            }
        }
        let flat = mode == OpenView::Month || view == View::Strip;
        self.body.set_visible(flat);
        self.cols.set_visible(!flat);
        let strip = view == View::Strip;
        self.strip.set_visible(strip);
        self.timeline.set_visible(!strip);
        let (text, tip) = match view {
            View::Strip => ("Timeline", "Show the day as a timeline beside the rest (v)"),
            View::Timeline => ("Strip", "Show the day as a strip across the drawer (v)"),
        };
        self.view_btn.set_label(text);
        self.view_btn.set_tooltip_text(Some(tip));
        self.tabs.select(mode);
        self.scroll.vadjustment().set_value(0.0);
        *self.day_sig.borrow_mut() = None;
        self.render_dirty.set(true);
    }

    fn clear_sigs(&self) {
        *self.day_sig.borrow_mut() = None;
        *self.month_sig.borrow_mut() = None;
        *self.mini_sig.borrow_mut() = None;
        self.render_dirty.set(true);
    }

    fn today_date(&self) -> NaiveDate {
        local_date(timetable_core::now_secs(), self.cfg.borrow().local_zone())
    }

    /// The day the cursor is on.
    fn cursor(&self) -> NaiveDate {
        let today = self.today_date();
        today
            .checked_add_signed(chrono::Duration::days(self.offset.get()))
            .unwrap_or(today)
    }

    /// Moves the cursor to `day`, in whichever mode is showing.
    fn go_to(&self, day: NaiveDate) {
        let to = day
            .signed_duration_since(self.today_date())
            .num_days()
            .clamp(-MAX_DAYS, MAX_DAYS);
        if to == self.offset.get() {
            return;
        }
        self.offset.set(to);
        self.scroll.vadjustment().set_value(0.0);
        *self.day_sig.borrow_mut() = None;
        self.render_dirty.set(true);
        if self.shell.is_open() {
            self.render();
        }
    }

    /// Moves the cursor by `by` days.
    fn step_day(&self, by: i64) {
        let c = self.cursor();
        self.go_to(
            c.checked_add_signed(chrono::Duration::days(by))
                .unwrap_or(c),
        );
    }

    /// Moves the cursor by whole months (12 for a year).
    fn step_month(&self, by: i32) {
        self.go_to(agenda::add_months(self.cursor(), by));
    }

    fn set_mode(&self, mode: OpenView) {
        if self.mode.replace(mode) == mode {
            return;
        }
        self.apply_view();
        if self.shell.is_open() {
            self.render();
        }
    }

    fn toggle_mode(&self) {
        self.set_mode(match self.mode.get() {
            OpenView::Day => OpenView::Month,
            OpenView::Month => OpenView::Day,
        });
    }

    /// Opens `day` in the day view.
    fn open_day(&self, day: NaiveDate) {
        self.go_to(day);
        self.set_mode(OpenView::Day);
    }

    /// Events overlapping `span`: the snapshot's inside the agenda's window,
    /// joined by those the daemon expanded for the month holding `month`
    /// outside it, and whether that month is there.
    fn events_in(&self, s: &Snapshot, span: Span, month: NaiveDate) -> (Vec<Event>, Loaded) {
        let (window, grid) = {
            // What was read, not what should have been by today.
            let cfg = self.cfg.borrow();
            let zone = cfg.local_zone();
            (
                s.window.unwrap_or_else(|| {
                    // A daemon from before 0.8 does not say.
                    expand::window(
                        timetable_core::now_secs(),
                        zone,
                        cfg.calendar.past_days,
                        cfg.calendar.future_days,
                    )
                }),
                agenda::grid_span(month, cfg.week_start(), zone),
            )
        };
        let over = |e: &Event| e.start < span.1 && e.end.max(e.start + 1) > span.0;
        let mut out: Vec<Event> = s.events.iter().filter(|e| over(e)).cloned().collect();
        if s.source == Source::None {
            return (out, Loaded::Ready);
        }
        // Nothing is known before the first read.
        if !s.has_calendar() {
            return (
                out,
                match s.error {
                    Some(_) => Loaded::Failed,
                    None => Loaded::Reading,
                },
            );
        }
        if span.0 >= window.0 && span.1 <= window.1 {
            return (out, Loaded::Ready);
        }
        let mut ranges = self.ranges.borrow_mut();
        let Some(far) = ranges.covering(span) else {
            let (state, ask) = ranges.want(grid);
            drop(ranges);
            if ask {
                self.ask(grid);
            }
            return (out, state);
        };
        // The same event from both: the snapshot's copy is the fresher.
        let have: HashSet<String> = out.iter().map(|e| e.key()).collect();
        out.extend(
            far.iter()
                .filter(|e| over(e) && !have.contains(&e.key()))
                .cloned(),
        );
        out.sort_by_key(|e| (e.start, e.end));
        (out, Loaded::Ready)
    }

    /// Asks the daemon to expand a span, on a thread of its own.
    fn ask(&self, span: Span) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let events = timetable_core::protocol::request(&Request::Range {
                from: span.0,
                to: span.1,
            })
            .ok()
            .filter(|r| r.ok)
            .and_then(|r| r.events);
            let _ = tx.send_blocking(Msg::Range { span, events });
        });
    }

    /// Forgets expanded months: the calendar was read again or the config
    /// changed.
    fn drop_ranges(&self) {
        self.ranges.borrow_mut().clear();
        self.range_rev.set(self.range_rev.get().wrapping_add(1));
    }

    fn toggle_view(&self) {
        let view = self.view.get().other();
        self.view.set(view);
        view.save();
        self.apply_view();
        if self.shell.is_open() {
            self.render();
        }
    }

    fn connect(self: &Rc<Self>) {
        // However it closes (Esc, a click outside, another drawer), a look
        // at another day is brief: the next open is today again.
        let w = Rc::downgrade(self);
        self.shell.on_close(move |_| {
            if let Some(d) = w.upgrade() {
                d.offset.set(0);
                d.picker_open.set(false);
                d.quiet_picker.set_visible(false);
                d.scroll.vadjustment().set_value(0.0);
                *d.day_sig.borrow_mut() = None;
                d.render_dirty.set(true);
            }
        });
        // The keyboard is given back once the surface is gone, not as it
        // starts to go: Join switches workspace then.
        self.shell.on_hidden(|| {
            std::thread::spawn(|| timetable_core::protocol::request(&Request::BoardHidden));
        });
        // The daemon hears whether the drawer is open, again after it
        // restarts.
        self.shell.set_presence(Presence::new(|visible| {
            let _ = timetable_core::protocol::request(&Request::BoardVisible { visible });
        }));
        let bind = |b: &gtk::Button, f: Action| {
            let w = Rc::downgrade(self);
            b.connect_clicked(move |_| {
                if let Some(d) = w.upgrade() {
                    f(&d);
                }
            });
        };
        bind(&self.join_btn, Box::new(|d| d.join()));
        bind(&self.green_btn, Box::new(|d| d.green_room()));
        bind(&self.copy_btn, Box::new(|d| d.copy()));
        {
            let t = &self.next_title;
            let click = gtk::GestureClick::new();
            let w = Rc::downgrade(self);
            click.connect_released(move |_, _, _, _| {
                if let Some(d) = w.upgrade() {
                    d.edit();
                }
            });
            t.add_controller(click);
        }
        bind(&self.view_btn, Box::new(|d| d.toggle_view()));
        for (b, days, months) in &self.steps {
            let (days, months) = (*days, *months);
            bind(
                b,
                Box::new(move |d| {
                    if months != 0 {
                        d.step_month(months);
                    } else {
                        d.step_day(days);
                    }
                }),
            );
        }
        for b in [&self.today_btn, &self.month_today, &self.mini_today] {
            bind(b, Box::new(|d| d.go_to(d.today_date())));
        }
        {
            let w = Rc::downgrade(self);
            self.tabs.connect_selected(move |mode| {
                if let Some(d) = w.upgrade() {
                    d.set_mode(mode);
                }
            });
        }
        bind(&self.focus_btn, Box::new(|d| d.toggle_focus()));
        bind(&self.quiet_btn, Box::new(|d| d.toggle_quiet_picker()));
        bind(
            &self.quiet_2h_btn,
            Box::new(|d| d.set_quiet_until(Some(timetable_core::now_secs() + 2 * 3600))),
        );
        bind(
            &self.quiet_today_btn,
            Box::new(|d| {
                let z = d.cfg.borrow().local_zone();
                d.set_quiet_until(Some(quiet::next_midnight(timetable_core::now_secs(), z)));
            }),
        );
        bind(
            &self.quiet_mon_btn,
            Box::new(|d| {
                let z = d.cfg.borrow().local_zone();
                let today = local_date(timetable_core::now_secs(), z);
                d.set_quiet_until(Some(midnight(quiet::next_monday(today), z)));
            }),
        );
        bind(&self.quiet_indef_btn, Box::new(|d| d.set_quiet_until(None)));
        bind(
            &self.quiet_resume_btn,
            Box::new(|d| {
                d.picker_open.set(false);
                d.quiet_picker.set_visible(false);
                send(
                    &d.tx,
                    Request::Quiet {
                        action: QuietAction::Off,
                        until: None,
                    },
                );
            }),
        );
        bind(
            &self.quiet_banner_btn,
            Box::new(|d| {
                send(
                    &d.tx,
                    Request::Quiet {
                        action: d.quiet_banner_action.get(),
                        until: None,
                    },
                );
            }),
        );
        {
            // The drawers' keyboard: taken before any focused button (Enter
            // and Space belong to the month), chords left to GTK, a held
            // letter acting once.
            let w = Rc::downgrade(self);
            keys::attach(self.shell.window(), move |p| match w.upgrade() {
                Some(d) => d.key(p),
                None => glib::Propagation::Proceed,
            });
        }
        // The clocks and countdowns move while the drawer is open, and only
        // then.
        let w = Rc::downgrade(self);
        self.shell.every(Duration::from_secs(1), move || {
            if let Some(d) = w.upgrade() {
                d.render();
            }
        });
    }

    fn toggle_focus(&self) {
        send(
            &self.tx,
            Request::Focus {
                action: FocusAction::Toggle,
            },
        );
    }

    fn toggle_quiet_picker(&self) {
        let next = !self.picker_open.get();
        self.picker_open.set(next);
        self.quiet_picker.set_visible(next);
        self.render_dirty.set(true);
        if self.shell.is_open() {
            self.render();
        }
    }

    fn set_quiet_until(&self, until: Option<i64>) {
        self.picker_open.set(false);
        self.quiet_picker.set_visible(false);
        send(
            &self.tx,
            Request::Quiet {
                action: QuietAction::On,
                until,
            },
        );
    }

    /// Takes the config (and its font) as it is now. A config that
    /// cannot be read leaves the last good one in place, as the daemon does.
    fn reload(&self) {
        if let Ok(cfg) = Config::read() {
            *self.cfg.borrow_mut() = cfg;
            self.set_geometry(None);
        }
        bar_anchor::look::set_font(self.cfg.borrow().theme.font.as_deref());
        self.snap_rev.set(self.snap_rev.get().wrapping_add(1));
        self.drop_ranges();
        self.zones_sig.borrow_mut().clear();
        self.clear_sigs();
        if self.shell.is_open() {
            self.render();
        }
    }

    pub fn handle(self: &Rc<Self>, msg: Msg) {
        match msg {
            Msg::OtherDrawerOpened => self.hide(Close::OtherDrawer),
            // A daemon that just came back thinks the drawer is closed.
            Msg::Link(Link::Up) => self.shell.reconnected(),
            Msg::Link(Link::Down) => {
                if self.connected.replace(false) {
                    self.snap_rev.set(self.snap_rev.get().wrapping_add(1));
                    self.drop_ranges();
                    *self.day_sig.borrow_mut() = None;
                    self.render_dirty.set(true);
                    if self.shell.is_open() {
                        self.render();
                    }
                }
            }
            // Said for 8 seconds once the drawer is open.
            Msg::Failed(e) => {
                self.green_btn.set_sensitive(true);
                self.notice.flash(&e, Tone::Error, Tone::Error.lasts());
            }
            Msg::GreenRoom => {
                self.green_btn.set_sensitive(true);
                self.hide(Close::Asked);
            }
            Msg::Link(Link::Event(BoardEvent::Quit)) => {
                if let Some(app) = self.shell.window().application() {
                    self.quit(&app);
                }
            }
            Msg::Link(Link::Event(BoardEvent::Snapshot { snapshot })) => {
                self.connected.set(true);
                self.snap_rev.set(self.snap_rev.get().wrapping_add(1));
                // Another calendar, not only another read of the same one.
                // A daemon from before 0.8 does not count them.
                let of = match snapshot.revision {
                    0 => snapshot.fetched_at,
                    r => Some(r as f64),
                };
                if self.ranges_for.replace(of) != of {
                    self.drop_ranges();
                }
                if self.cfg.borrow_mut().recheck_zone() {
                    self.drop_ranges();
                    self.zones_sig.borrow_mut().clear();
                    self.clear_sigs();
                }
                *self.snap.borrow_mut() = Some(*snapshot);
                *self.day_sig.borrow_mut() = None;
                self.render_dirty.set(true);
                if self.shell.is_open() {
                    self.render();
                }
            }
            Msg::Link(Link::Event(BoardEvent::Show { anchor, view })) => self.show(anchor, view),
            Msg::Link(Link::Event(BoardEvent::Toggle { anchor, view })) => {
                // A toggle naming the other view switches to it, open or
                // just closed by that same click (a right click on the clock
                // while the day is open goes to the month).
                let same_view = view.is_none_or(|v| v == self.mode.get());
                match self.shell.toggle(same_view) {
                    ToggleAction::Hide => self.hide(Close::Asked),
                    ToggleAction::Open => self.show(anchor, view),
                    ToggleAction::Switch => self.set_mode(view.unwrap_or(OpenView::Day)),
                    ToggleAction::Ignore => {}
                }
            }
            Msg::Range { span, events } => {
                let next = self.ranges.borrow_mut().answer(span, events);
                if let Some(next) = next {
                    self.ask(next);
                }
                // A month passed on the way changes nothing on screen.
                let shown = {
                    let cfg = self.cfg.borrow();
                    agenda::grid_span(self.cursor(), cfg.week_start(), cfg.local_zone())
                };
                if span != shown {
                    return;
                }
                self.range_rev.set(self.range_rev.get().wrapping_add(1));
                *self.day_sig.borrow_mut() = None;
                self.render_dirty.set(true);
                if self.shell.is_open() {
                    self.render();
                }
            }
            Msg::Link(Link::Event(BoardEvent::Hide)) => self.hide(Close::Asked),
            Msg::Reload => self.reload(),
        }
    }

    fn key(self: &Rc<Self>, p: Press) -> glib::Propagation {
        let nav = p.nav(NavKeys {
            tabs: self.tabs.count(),
            ..NavKeys::default()
        });
        if let Some(nav) = nav {
            match nav {
                Nav::Close | Nav::Back => {
                    self.hide(Close::Escape);
                }
                Nav::Tab(i) => {
                    if let Some(mode) = self.tabs.nth(i) {
                        self.set_mode(mode);
                    }
                }
                Nav::NextTab | Nav::PrevTab => {
                    let by = if nav == Nav::NextTab { 1 } else { -1 };
                    if let Some(mode) = self.tabs.step(by) {
                        self.set_mode(mode);
                    }
                }
                Nav::Filter => return glib::Propagation::Proceed,
            }
            return glib::Propagation::Stop;
        }
        let months = if p.shift() { 12 } else { 1 };
        match p.key {
            gdk::Key::m => self.toggle_mode(),
            gdk::Key::Up => self.step_day(-7),
            gdk::Key::Down => self.step_day(7),
            gdk::Key::Page_Up => self.step_month(-months),
            gdk::Key::Page_Down => self.step_month(months),
            gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter | gdk::Key::space
                if p.fresh && self.mode.get() == OpenView::Month =>
            {
                if p.is_enter() && p.yields_enter(self.shell.window()) {
                    return glib::Propagation::Proceed;
                }
                self.set_mode(OpenView::Day)
            }
            gdk::Key::j => self.join(),
            gdk::Key::g => self.green_room(),
            gdk::Key::c => self.copy(),
            gdk::Key::e => self.edit(),
            gdk::Key::f => self.toggle_focus(),
            gdk::Key::q => self.toggle_quiet_picker(),
            gdk::Key::r => send(&self.tx, Request::Refresh),
            gdk::Key::v => self.toggle_view(),
            gdk::Key::Left => self.step_day(-1),
            gdk::Key::Right => self.step_day(1),
            gdk::Key::t => self.go_to(self.today_date()),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    /// `drawer.width` in pixels on the monitor the drawer opens on (a
    /// fraction of it when 1 or less), with the height share and the gap.
    fn set_geometry(&self, anchor: Option<&Anchor>) {
        let cfg = self.cfg.borrow();
        let monitor = open_monitor(anchor, self.shell.window())
            .map(|m| m.geometry().width() as f64)
            .unwrap_or(1920.0);
        self.shell.set_geometry(
            timetable_core::config::panel_width(cfg.drawer.width, monitor),
            cfg.drawer.max_height,
            cfg.drawer.gap,
        );
    }

    fn show(self: &Rc<Self>, anchor: Option<Anchor>, view: Option<OpenView>) {
        self.set_geometry(anchor.as_ref());
        self.shell.open(anchor, |opening| {
            // A fresh open starts on the day unless the month was asked for.
            let want = match (opening, view) {
                (_, Some(v)) => v,
                (Opening::Fresh, None) => OpenView::Day,
                (Opening::Again, None) => self.mode.get(),
            };
            if self.mode.replace(want) != want {
                self.apply_view();
            }
            self.render_dirty.set(true);
            self.render();
        });
    }

    fn hide(self: &Rc<Self>, why: Close) {
        self.shell.close(why);
    }

    /// Gives the mouse binds back to the compositor and quits: a Quit from
    /// the daemon, SIGTERM or SIGINT.
    pub fn quit(&self, app: &gtk::Application) {
        self.shell.quit(app);
    }

    /// Joins the meeting on the card. The daemon closes the drawer first
    /// (an open drawer keeps Hyprland on its workspace), then switches
    /// workspace and opens the link.
    fn join(self: &Rc<Self>) {
        let Some(e) = self.next_event.borrow().clone() else {
            return;
        };
        if e.link.is_none() {
            return;
        }
        send(
            &self.tx,
            Request::Join {
                key: Some(e.key()),
                dry_run: false,
            },
        );
    }

    /// Opens Logbook's green room for the meeting on the card. Its Join
    /// comes back here through the daemon, which knows the link.
    fn green_room(&self) {
        // Hidden without a link or without Logbook, off while one opens (a
        // second would end the first), and the key with it.
        if !self.green_btn.is_visible() || !self.green_btn.get_sensitive() {
            return;
        }
        let Some(mut cmd) = self
            .next_event
            .borrow()
            .as_ref()
            .and_then(green_room_command)
        else {
            return;
        };
        self.green_btn.set_sensitive(false);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let failed = |why: String| Msg::Failed(format!("Logbook's green room: {why}"));
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    let _ = tx.send_blocking(failed(e.to_string()));
                    return;
                }
            };
            // It stays while its window is open. One that ends at once did
            // not know the command.
            std::thread::sleep(GREEN_ROOM_GRACE);
            let _ = tx.send_blocking(match child.try_wait() {
                Ok(Some(s)) if !s.success() => {
                    failed(format!("it did not open ({s}); it needs Logbook 0.10"))
                }
                _ => Msg::GreenRoom,
            });
            let _ = child.wait();
        });
    }

    /// Events open in Google Calendar: the calendar is one.
    fn google(&self) -> bool {
        self.snap.borrow().as_ref().is_some_and(|s| s.google)
    }

    /// Opens the card's event in Google Calendar.
    fn edit(&self) {
        if !self.google() {
            return;
        }
        if let Some(e) = self.next_event.borrow().as_ref() {
            send(
                &self.tx,
                Request::Open {
                    key: Some(e.key()),
                    dry_run: false,
                },
            );
        }
    }

    fn copy(self: &Rc<Self>) {
        let Some(link) = self
            .next_event
            .borrow()
            .as_ref()
            .and_then(|e| e.link.clone())
        else {
            return;
        };
        if let Some(display) = gdk::Display::default() {
            display.clipboard().set_text(&link);
            self.copy_btn.set_label("Copied");
            let b = self.copy_btn.clone();
            glib::timeout_add_local_once(Duration::from_millis(1500), move || {
                b.set_label("Copy link");
            });
        }
    }

    fn render(&self) {
        let snap = self.snap.borrow();
        let cfg = self.cfg.borrow();
        let zone = cfg.local_zone();
        let now = timetable_core::now_secs();
        let minute = now / 60;
        let focus_active = snap
            .as_ref()
            .and_then(|s| s.focus)
            .is_some_and(|f| f.running(now));
        let focus_flipped = self.last_focus_active.replace(focus_active) != focus_active;
        let dirty = self.render_dirty.replace(false);
        let minute_changed = self.last_minute.replace(minute) != minute;
        if !dirty && !minute_changed && !focus_flipped {
            if focus_active && self.mode.get() == OpenView::Day {
                if let Some(s) = snap.as_ref() {
                    self.focus_count
                        .set_label(&countdown(s.focus.map_or(0, |f| f.end - now)));
                }
            }
            return;
        }
        self.render_zones(&cfg, zone, now);
        let Some(s) = snap.as_ref() else {
            self.header.set_sub("waiting for the daemon");
            self.render_notice(None);
            self.next_card.set_visible(false);
            self.focus_card.set_visible(false);
            return;
        };
        let st = agenda::status(
            &s.events,
            now,
            s.focus.as_ref(),
            &s.joined,
            s.quiet,
            s.has_calendar(),
            s.source != Source::None,
            &cfg,
            zone,
        );
        self.render_header(s, &st, zone, now);
        self.render_next(s, &st, zone, now);
        match self.mode.get() {
            OpenView::Month => {
                self.render_month(s, &cfg, zone, now);
                self.set_hints(&[
                    ("Esc", "close"),
                    ("arrows", "move"),
                    ("Enter", "opens the day"),
                    ("PgUp PgDn", "months"),
                    ("Shift+PgUp PgDn", "years"),
                    ("t", "today"),
                    ("m", "the day"),
                ]);
            }
            OpenView::Day => {
                self.render_day(s, &cfg, zone, now);
                self.render_focus(s, &cfg, zone, now);
                if self.view.get() == View::Timeline {
                    self.render_mini(s, &cfg, zone, now);
                }
                let mut hints = vec![
                    ("Esc", "close"),
                    ("j", "join"),
                    ("e", "edit"),
                    ("f", "focus"),
                    ("q", "quiet"),
                    ("v", "view"),
                    ("m", "month"),
                    ("\u{2190} \u{2192}", "days"),
                    ("r", "refresh"),
                ];
                // "right-click the clock for the month": what to do, then
                // what it does.
                let hint = cfg.drawer.calendar_hint.trim();
                if !hint.is_empty() {
                    hints.push(hint.split_once(' ').unwrap_or((hint, "")));
                }
                self.set_hints(&hints);
            }
        }
    }

    /// The keys, on a second line where the drawer is narrow or its text
    /// large: a hint cut short says nothing.
    fn set_hints(&self, hints: &[(&str, &str)]) {
        let new: Vec<(String, String)> = hints
            .iter()
            .map(|(k, w)| (k.to_string(), w.to_string()))
            .collect();
        if *self.hints_sig.borrow() == new {
            return;
        }
        *self.hints_sig.borrow_mut() = new;
        clear(&self.footer);
        let row = kit::footer_hints(hints);
        row.set_hexpand(true);
        row.update_property(&[gtk::accessible::Property::Label(&keys::hints(hints))]);
        self.footer.append(&row);
    }

    /// How much larger than the default the drawer's text is, for what is
    /// placed by pixels under it.
    fn scale(&self) -> f64 {
        let w = self.shell.window();
        if w.has_css_class("scale-large") {
            Scale::Large.factor()
        } else if w.has_css_class("scale-comfort") {
            Scale::Comfort.factor()
        } else {
            1.0
        }
    }

    fn render_header(&self, s: &Snapshot, st: &agenda::Status, zone: Tz, now: i64) {
        let today = agenda::on_day(&s.events, local_date(now, zone), zone);
        let timed = today.iter().filter(|e| !e.all_day).count();
        let fresh = match (s.source, s.fetched_at) {
            _ if !self.connected.get() => "the daemon is not running".to_string(),
            (Source::None, _) => "no calendar configured".to_string(),
            (_, None) if s.error.is_some() => "calendar unreachable".into(),
            (_, None) => "reading the calendar".into(),
            (_, Some(f)) => format!("refreshed {}", ago(now - f as i64)),
        };
        self.header.set_sub(&format!(
            "{} \u{b7} {} \u{b7} {fresh}",
            local(now, zone).format("%a %b %-d"),
            match timed {
                1 => "1 event".to_string(),
                n => format!("{n} events"),
            }
        ));
        let until = |e: &Option<Event>| {
            e.as_ref()
                .map(|e| minutes(agenda::minutes_until(e.start, now)))
                .unwrap_or_default()
        };
        let qnow = agenda::quiet_now(&s.events, now, s.quiet);
        let (tone, chip) = match st.state {
            State::Free => (status(st.state), "free".to_string()),
            State::Next | State::Soon => (status(st.state), format!("next {}", until(&st.event))),
            State::Now => (status(st.state), "starting".into()),
            State::In => (status(st.state), "in a meeting".into()),
            State::Own => (status(st.state), "own time".into()),
            State::Focus => (status(st.state), "focus".into()),
            State::Quiet => match &qnow {
                Some(QuietReason::Away(_)) => (Status::Violet, "away".into()),
                _ => (Status::Idle, "quiet".into()),
            },
            State::Offline => (status(st.state), "offline".into()),
        };
        self.header.set_tone(tone, &chip);
        // Own time is go, softer.
        for w in [&self.header.lamp, &self.header.chip] {
            set_class(w, "own", st.state == State::Own);
        }
        set_class(
            &self.quiet_btn,
            "away-on",
            matches!(&qnow, Some(QuietReason::Away(_))),
        );
        set_class(
            &self.quiet_btn,
            "quiet-on",
            matches!(&qnow, Some(QuietReason::Manual { .. })),
        );
        let next_mon = quiet::next_monday(local_date(now, zone));
        self.quiet_mon_btn
            .set_label(&next_mon.format("Until %a %b %-d").to_string());
        self.quiet_resume_btn.set_visible(qnow.is_some());
        self.quiet_picker.set_visible(self.picker_open.get());
        self.render_quiet_banner(s, qnow.as_ref(), zone, now);
        if self.mode.get() == OpenView::Month {
            self.render_all_day(&today, None);
        }
        self.render_notice(Some(s));
    }

    fn render_quiet_banner(&self, s: &Snapshot, qnow: Option<&QuietReason>, zone: Tz, now: i64) {
        match qnow {
            Some(QuietReason::Away(e)) => {
                set_class(&self.quiet_banner, "away", true);
                set_class(&self.quiet_banner, "manual", false);
                let text = if e.all_day {
                    format!(
                        "All day: {} \u{b7} reminders and bar paused",
                        e.title_or_default()
                    )
                } else {
                    format!(
                        "Away: {} \u{b7} reminders and bar paused",
                        e.title_or_default()
                    )
                };
                self.quiet_banner_text.set_label(&text);
                self.quiet_banner_btn.set_label("Resume today");
                self.quiet_banner_btn
                    .set_tooltip_text(Some("Resume reminders and bar alerts for today"));
                self.quiet_banner_action.set(QuietAction::Off);
                self.quiet_banner.set_visible(true);
            }
            Some(QuietReason::Manual { until }) => {
                set_class(&self.quiet_banner, "away", false);
                set_class(&self.quiet_banner, "manual", true);
                let when = until
                    .map(|t| quiet::format_until(t, now, zone))
                    .unwrap_or_else(|| "until turned off".into());
                self.quiet_banner_text.set_label(&format!(
                    "Calendar quiet {when} \u{b7} reminders and bar paused"
                ));
                self.quiet_banner_btn.set_label("Resume");
                self.quiet_banner_btn
                    .set_tooltip_text(Some("Turn manual quiet off"));
                self.quiet_banner_action.set(QuietAction::Off);
                self.quiet_banner.set_visible(true);
            }
            None => {
                if let Quiet::Override { until } = s.quiet.active(now) {
                    if let Some(e) = agenda::active_away(&s.events, now) {
                        set_class(&self.quiet_banner, "away", false);
                        set_class(&self.quiet_banner, "manual", true);
                        self.quiet_banner_text.set_label(&format!(
                            "Away overridden ({}) \u{b7} active {}",
                            e.title_or_default(),
                            quiet::format_until(until, now, zone)
                        ));
                        self.quiet_banner_btn.set_label("Back to away");
                        self.quiet_banner_btn
                            .set_tooltip_text(Some("Return to automatic away mode"));
                        self.quiet_banner_action.set(QuietAction::Auto);
                        self.quiet_banner.set_visible(true);
                        return;
                    }
                }
                set_class(&self.quiet_banner, "away", false);
                set_class(&self.quiet_banner, "manual", false);
                self.quiet_banner.set_visible(false);
            }
        }
    }

    /// The all-day events of the day on show: today's in the month view.
    fn render_all_day(&self, on_day: &[&Event], title: Option<&str>) {
        let all: Vec<&str> = on_day
            .iter()
            .filter(|e| e.all_day)
            .map(|e| e.title_or_default())
            .collect();
        let text = match title {
            Some(t) => format!("All day {t}: {}", all.join(" \u{b7} ")),
            None => format!("All day: {}", all.join(" \u{b7} ")),
        };
        self.allday.set_visible(!all.is_empty());
        self.allday.set_label(&text);
        self.allday.set_tooltip_text(Some(&all.join("\n")));
    }

    /// What is wrong with the daemon, the config or the calendar. What just
    /// went wrong (a click, a key) is the notice's flash.
    fn render_notice(&self, s: Option<&Snapshot>) {
        let offline = s.is_some() && !self.connected.get();
        self.notice.set_offline(
            offline.then_some("The daemon is not running; this is what it last knew."),
        );
        let mut errors = vec![];
        let mut warnings = vec![];
        if let Some(s) = s {
            if let Some(e) = &s.config_error {
                errors.push(format!("Config problem, {e}"));
            }
            if let Some(e) = &s.error {
                errors.push(match s.fetched_at {
                    Some(_) => {
                        format!("Calendar refresh failing, showing the last good copy: {e}")
                    }
                    None => format!("Calendar unreachable: {e}"),
                });
            }
            if !s.warnings.is_empty() {
                warnings.push(format!("Calendar: {}", s.warnings.join("; ")));
            }
        }
        // An error in the error color, a warning alone in the warning's.
        let tone = if errors.is_empty() {
            Tone::Info
        } else {
            Tone::Error
        };
        errors.extend(warnings);
        let text = errors.join("\n");
        self.notice
            .set_standing((!text.is_empty()).then_some((text.as_str(), tone)));
    }

    fn render_zones(&self, cfg: &Config, zone: Tz, now: i64) {
        let zones = cfg.zones();
        if self.zones_sig.borrow().as_slice() != zones.as_ref() {
            *self.zones_sig.borrow_mut() = zones.as_ref().to_vec();
            clear(&self.zones);
            let mut tiles = vec![];
            for (tz, name) in zones.iter() {
                let tz = *tz;
                let card = gtk::Box::new(gtk::Orientation::Vertical, 2);
                card.add_css_class("card");
                card.add_css_class("zone");
                if tz == zone {
                    card.add_css_class("local");
                }
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                let n = label(&name.to_uppercase(), &["t-label"]);
                n.set_hexpand(true);
                n.set_ellipsize(gtk::pango::EllipsizeMode::End);
                let meta = label("", &["t-label"]);
                row.append(&n);
                row.append(&meta);
                let big = label("", &["big"]);
                card.append(&row);
                card.append(&big);
                self.zones.append(&card);
                tiles.push(ZoneTile { tz, meta, big });
            }
            *self.tiles.borrow_mut() = tiles;
        }
        for t in self.tiles.borrow().iter() {
            let at = local(now, zone).with_timezone(&t.tz);
            t.big.set_label(&at.format("%H:%M").to_string());
            t.meta.set_label(&if t.tz == zone {
                at.format("%Z").to_string()
            } else {
                offset(t.tz, zone, now)
            });
            let day = at
                .date_naive()
                .signed_duration_since(local(now, zone).date_naive())
                .num_days();
            t.big.set_tooltip_text(Some(&format!(
                "{}{}",
                at.format("%a %b %-d %H:%M %Z"),
                match day {
                    1 => " (tomorrow)",
                    -1 => " (yesterday)",
                    _ => "",
                }
            )));
        }
    }

    fn render_next(&self, s: &Snapshot, st: &agenda::Status, zone: Tz, now: i64) {
        let card = &self.next_card;
        if s.source == Source::None {
            card.set_visible(false);
            *self.next_event.borrow_mut() = None;
            return;
        }
        card.set_visible(true);
        let upcoming = agenda::upcoming(&s.events, now).cloned();
        let (head, ev) = match st.state {
            State::Now | State::In | State::Own => ("NOW", st.event.clone()),
            _ => ("NEXT", upcoming.clone()),
        };
        if let Some(reason) = agenda::quiet_now(&s.events, now, s.quiet) {
            set_class(card, "quiet", true);
            set_class(card, "caution", false);
            set_class(card, "stop", false);
            set_class(card, "own", false);
            set_class(card, "violet", false);
            set_class(&self.next_head, "quiet", false);
            set_class(&self.next_head, "caution", false);
            set_class(&self.next_head, "stop", false);
            set_class(&self.next_head, "own", false);
            match reason {
                QuietReason::Away(_) => {
                    set_class(&self.next_head, "violet", true);
                    self.next_head.set_label("AWAY");
                }
                QuietReason::Manual { .. } => {
                    set_class(&self.next_head, "violet", false);
                    self.next_head.set_label("QUIET");
                }
            }
            self.next_kind.set_label("REMINDERS OFF");
            let rem = agenda::remaining_today(&s.events, now, zone);
            let skipped: Vec<&Event> = rem.into_iter().filter(|e| e.meeting()).collect();
            set_class(&self.next_title, "editable", false);
            self.next_title.set_cursor_from_name(None);
            self.next_title.set_label(&match skipped.len() {
                0 => "Nothing else on the calendar".to_string(),
                1 => "1 meeting skipped today".into(),
                n => format!("{n} meetings skipped today"),
            });
            self.next_title.set_tooltip_text(None);
            if let Some(first) = skipped.first() {
                self.next_when.set_label(&format!(
                    "Next skipped: {} {} to {}",
                    first.title_or_default(),
                    hhmm(first.start, zone),
                    hhmm(first.end, zone)
                ));
                self.next_when.set_visible(true);
            } else {
                self.next_when.set_visible(false);
            }
            self.join_btn.set_visible(false);
            self.green_btn.set_visible(false);
            self.copy_btn.set_visible(false);
            self.next_then.set_visible(false);
            *self.next_event.borrow_mut() = None;
            return;
        }
        set_class(card, "quiet", false);
        set_class(card, "violet", false);
        set_class(card, "caution", st.state == State::Soon);
        set_class(card, "stop", st.state == State::Now);
        set_class(card, "own", st.state == State::Own);
        set_class(&self.next_head, "quiet", false);
        set_class(&self.next_head, "violet", false);
        set_class(&self.next_head, "caution", st.state == State::Soon);
        set_class(&self.next_head, "stop", st.state == State::Now);
        set_class(&self.next_head, "own", st.state == State::Own);
        self.next_head.set_label(head);
        let Some(e) = ev else {
            self.next_kind.set_label("");
            self.next_title.set_label("Nothing else on the calendar");
            self.next_when.set_visible(false);
            self.join_btn.set_visible(false);
            self.green_btn.set_visible(false);
            self.copy_btn.set_visible(false);
            self.next_then.set_visible(false);
            *self.next_event.borrow_mut() = None;
            return;
        };
        let kind = match &e.kind {
            Some(k) => links::label(k).to_uppercase(),
            None if e.own => "OWN TIME".into(),
            None => "NO LINK".into(),
        };
        self.next_kind.set_label(&match e.answer.label() {
            Some(a) => format!("{} \u{b7} {kind}", a.to_uppercase()),
            None => kind,
        });
        self.next_title.set_label(e.title_or_default());
        set_class(&self.next_title, "editable", s.google);
        if s.google {
            self.next_title.set_cursor_from_name(Some("pointer"));
            self.next_title
                .set_tooltip_text(Some(&format!("{}\n{EDIT_TIP} (e)", e.title_or_default())));
        } else {
            self.next_title.set_cursor_from_name(None);
            self.next_title.set_tooltip_text(Some(e.title_or_default()));
        }
        let same_day = local_date(e.start, zone) == local_date(now, zone);
        let range = format!("{} to {}", hhmm(e.start, zone), hhmm(e.end, zone));
        let when = if e.running(now) {
            format!(
                "{range} \u{b7} {} left",
                minutes(agenda::minutes_until(e.end, now))
            )
        } else if e.start <= now {
            // Just started and without a length.
            range
        } else if same_day {
            format!(
                "{range} \u{b7} in {}",
                minutes(agenda::minutes_until(e.start, now))
            )
        } else {
            format!(
                "{} \u{b7} {range}",
                local(e.start, zone).format("%a %b %-d")
            )
        };
        let when = if e.location.is_empty() || e.location.starts_with("http") {
            when
        } else {
            format!("{when} \u{b7} {}", e.location)
        };
        self.next_when.set_label(&when);
        self.next_when.set_tooltip_text(Some(&when));
        self.next_when.set_visible(true);
        let has_link = e.link.is_some();
        self.join_btn.set_sensitive(self.connected.get());
        self.join_btn.set_visible(has_link);
        self.green_btn
            .set_visible(has_link && paths::on_path(LOGBOOK));
        self.copy_btn.set_visible(has_link);
        let urgent = matches!(st.state, State::Soon | State::Now);
        set_class(&self.join_btn, "primary", urgent);
        self.join_btn
            .set_label(&match cfg_workspace(&self.cfg.borrow()) {
                Some(ws) => format!("Join on workspace {ws}"),
                None => "Join".into(),
            });
        let then = if head == "NOW" {
            upcoming
                .filter(|u| u.key() != e.key())
                .map(|u| format!("Then {} at {}", u.title_or_default(), hhmm(u.start, zone)))
        } else {
            None
        };
        self.next_then.set_visible(then.is_some());
        self.next_then.set_label(&then.unwrap_or_default());
        *self.next_event.borrow_mut() = Some(e);
    }

    fn render_day(&self, s: &Snapshot, cfg: &Config, zone: Tz, now: i64) {
        let offset = self.offset.get();
        let today = local_date(now, zone);
        let view = self.view.get();
        let minute = now / 60;
        let ws = cfg.week_start();
        let sig = DaySig {
            large: (self.scale() * 100.0) as u32,
            view,
            offset,
            minute,
            today,
            snap_rev: self.snap_rev.get(),
            range_rev: self.range_rev.get(),
            focus: s.focus.filter(|f| f.running(now)),
            quiet: s.quiet.active(now),
            google: s.google,
            connected: self.connected.get(),
            ws,
        };
        if self.day_sig.borrow().as_ref() == Some(&sig) {
            return;
        }
        *self.day_sig.borrow_mut() = Some(sig);

        let day = today
            .checked_add_signed(chrono::Duration::days(offset))
            .unwrap_or(today);
        let start = midnight(day, zone);
        let after = day
            .succ_opt()
            .map(|d| midnight(d, zone))
            .unwrap_or(start + 86400);
        let (events, loaded) = self.events_in(s, (start, after), day);
        let ready = loaded.ready();
        let on_day = agenda::on_day(&events, day, zone);
        let when = match offset {
            0 => "today".to_string(),
            1 => "tomorrow".into(),
            -1 => "yesterday".into(),
            2..=6 => day.format("on %A").to_string(),
            _ => day.format("on %a %b %-d").to_string(),
        };
        self.render_all_day(&on_day, (offset != 0).then_some(when.as_str()));
        let all_day = on_day.iter().any(|e| e.all_day);
        let timed: Vec<&Event> = on_day.into_iter().filter(|e| !e.all_day).collect();
        // The configured span, widened to fit the day's events.
        let (s0, s1) = view::day_bounds(day, &timed, cfg, zone);
        let day_quiet = offset == 0 && agenda::quiet_now(&s.events, now, s.quiet).is_some();
        self.today_btn
            .parent()
            .inspect(|p| p.set_visible(offset != 0));
        self.day_name.set_label(&day_title(day, today));
        // Free time from now on: your own time counts, and a day gone by
        // has none left.
        let ahead = (now.max(s0), s1.max(now));
        let free = agenda::gaps(&events, ahead, cfg.day.min_gap)
            .iter()
            .map(|(a, b)| (b - a) / 60)
            .sum::<i64>();
        let span = format!("{} TO {}", hhmm(s0, zone), hhmm(s1, zone));
        self.strip_aside.set_label(&match offset.signum() {
            // Not known yet is not free.
            0 | 1 if !ready => span,
            0 if day_quiet => format!("{span} \u{b7} QUIET"),
            0 => format!("{span} \u{b7} {} FREE LEFT", minutes(free).to_uppercase()),
            1 => format!("{span} \u{b7} {} FREE", minutes(free).to_uppercase()),
            _ => span,
        });
        let d = Day {
            s0,
            s1,
            now,
            zone,
            timed: &timed,
            lanes: agenda::lanes(&timed),
            gaps: if ready {
                agenda::empty_gaps(&events, ahead, cfg.day.min_gap)
            } else {
                vec![]
            },
            next: agenda::upcoming(&s.events, now).map(|e| e.key()),
            focus: s.focus.filter(|f| f.running(now)),
            quiet: day_quiet,
            open: s.google.then_some(&self.tx),
        };
        match view {
            View::Strip => self.render_strip(&d),
            View::Timeline => self.render_timeline(&d),
        }

        // ---- the rows
        clear(&self.rows);
        // Today: what is left, plus the one just finished. Another day:
        // all of it. The timeline shows them itself.
        let list = match view {
            View::Strip => view::listed(&timed, now, offset == 0),
            View::Timeline => vec![],
        };
        for e in list {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            let t = label(
                &format!("{} to {}", hhmm(e.start, zone), hhmm(e.end, zone)),
                &["time"],
            );
            let title = label(e.title_or_default(), &[]);
            title.set_hexpand(true);
            title.set_ellipsize(gtk::pango::EllipsizeMode::End);
            let kind = e.kind.as_deref().map(links::label).unwrap_or("");
            let note = match (e.own, e.answer.label()) {
                (true, _) => "own time".to_string(),
                (false, Some(a)) if kind.is_empty() => a.to_string(),
                (false, Some(a)) => format!("{a} \u{b7} {kind}"),
                (false, None) => kind.to_string(),
            };
            let kind = label(&note, &["kind"]);
            if day_quiet && e.meeting() {
                t.add_css_class("silenced");
                title.add_css_class("silenced");
            } else if e.end <= now {
                t.add_css_class("past");
                title.add_css_class("past");
            } else if e.running(now) {
                title.add_css_class("current");
            }
            for c in [
                e.own.then_some("own"),
                (e.answer == Answer::Maybe).then_some("maybe"),
                (e.answer == Answer::Unanswered).then_some("unanswered"),
            ]
            .into_iter()
            .flatten()
            {
                title.add_css_class(c);
            }
            row.append(&t);
            row.append(&title);
            row.append(&kind);
            if s.google {
                row.set_tooltip_text(Some(EDIT_TIP));
                editable(&row, e.key(), &self.tx);
            }
            self.rows.append(&row);
        }
        let note = match loaded {
            Loaded::Reading if timed.is_empty() => {
                Some("Reading that day from the calendar\u{2026}".to_string())
            }
            Loaded::Failed if timed.is_empty() => {
                Some("That day could not be read; it is tried again with the calendar.".into())
            }
            Loaded::Ready if timed.is_empty() && all_day => {
                Some(format!("Nothing else on the calendar {when}."))
            }
            Loaded::Ready if timed.is_empty() => Some(format!("Nothing on the calendar {when}.")),
            _ if offset == 0 && timed.iter().all(|e| e.end <= now) => {
                Some("That was the last one today.".into())
            }
            _ => None,
        };
        if let Some(n) = note {
            let l = label(&n, &["dim"]);
            l.set_ellipsize(gtk::pango::EllipsizeMode::End);
            self.rows.append(&l);
        }
        self.rows.set_visible(self.rows.first_child().is_some());
    }

    /// The day across the drawer: overlapping events in lanes, every hour
    /// ruled, each free gap saying how long it is, the time on the now line.
    fn render_strip(&self, d: &Day) {
        let c = &self.strip;
        c.clear();
        let n = d.lanes.iter().map(|l| l.1).max().unwrap_or(1) as f64;
        let k = self.scale();
        let (tag_h, tick_h) = (TAG_H * k, TICK_H * k);
        let band = n * LANE_H * k;
        c.set_size_request(-1, (tag_h + band + 4.0 + tick_h) as i32);
        let step = if (d.s1 - d.s0) / 3600 > 14 { 2 } else { 1 };
        for t in d.hours() {
            c.put(
                &rule(1, -1, "grid"),
                Place {
                    x: Axis::centered(d.f(t)),
                    y: Axis::Px {
                        pos: tag_h - 2.0,
                        size: band + 4.0,
                    },
                },
            );
            let h = local(t, d.zone).format("%-H").to_string();
            if h.parse::<i64>().unwrap_or(0) % step == 0 {
                c.put(
                    &label(&h, &["tick"]),
                    Place {
                        x: Axis::centered(d.f(t)),
                        y: Axis::Px {
                            pos: tag_h + band + 3.0,
                            size: tick_h,
                        },
                    },
                );
            }
        }
        for &(a, b) in &d.gaps {
            c.put(
                &d.gap(a, b),
                Place {
                    x: Axis::span(d.f(a), d.f(b), 1.0),
                    y: Axis::Px {
                        pos: tag_h,
                        size: band,
                    },
                },
            );
        }
        for (e, &(lane, group)) in d.timed.iter().zip(&d.lanes) {
            let (a, b) = (e.start.max(d.s0), e.end.min(d.s1));
            if b <= a {
                continue;
            }
            let h = band / group as f64;
            c.put(
                &d.event(e, e.title_or_default()),
                Place {
                    x: Axis::Span {
                        from: d.f(a),
                        to: d.f(b),
                        inset: (0.0, 1.0),
                    },
                    y: Axis::Px {
                        pos: tag_h + lane as f64 * h,
                        size: if group > 1 { h - 2.0 } else { h },
                    },
                },
            );
        }
        if d.now > d.s0 && d.now < d.s1 {
            c.put(
                &rule(2, -1, "nowline"),
                Place {
                    x: Axis::centered(d.f(d.now)),
                    y: Axis::Px {
                        pos: tag_h - 3.0,
                        size: band + 6.0,
                    },
                },
            );
            c.put(
                &label(&hhmm(d.now, d.zone), &["nowtag"]),
                Place {
                    x: Axis::centered(d.f(d.now)),
                    y: Axis::Px {
                        pos: 0.0,
                        size: tag_h - 2.0,
                    },
                },
            );
        }
    }

    /// The day top to bottom: tall enough to read whole titles, overlapping
    /// events side by side.
    fn render_timeline(&self, d: &Day) {
        let span_h = (d.s1 - d.s0) as f64 / 3600.0;
        let per_hour = (560.0 / span_h).clamp(24.0, 48.0);
        let height = span_h * per_hour + 2.0 * TL_PAD;
        let y = |t: i64| (TL_PAD + d.f(t) * span_h * per_hour) / height;
        let (hc, lc) = (&self.hours, &self.lanes);
        hc.clear();
        lc.clear();
        hc.set_size_request(HOURS_W, height as i32);
        lc.set_size_request(-1, height as i32);
        for t in d.hours() {
            let h = label(&local(t, d.zone).format("%-H").to_string(), &["tick"]);
            h.set_xalign(1.0);
            hc.put(
                &h,
                Place {
                    x: Axis::Span {
                        from: 0.0,
                        to: 1.0,
                        inset: (0.0, 8.0),
                    },
                    y: Axis::centered(y(t)),
                },
            );
            lc.put(
                &rule(-1, 1, "grid"),
                Place {
                    x: Axis::span(0.0, 1.0, 0.0),
                    y: Axis::centered(y(t)),
                },
            );
        }
        for &(a, b) in &d.gaps {
            let g = d.gap(a, b);
            if let Some(l) = g.first_child() {
                l.set_valign(gtk::Align::Start);
            }
            lc.put(
                &g,
                Place {
                    x: Axis::Span {
                        from: 0.0,
                        to: 1.0,
                        inset: (2.0, 6.0),
                    },
                    y: Axis::span(y(a), y(b), 1.0),
                },
            );
        }
        for (e, &(lane, group)) in d.timed.iter().zip(&d.lanes) {
            let (a, b) = (e.start.max(d.s0), e.end.min(d.s1));
            if b <= a {
                continue;
            }
            let px = (b - a) as f64 / 3600.0 * per_hour;
            let l = d.event(
                e,
                &format!("{}  {}", hhmm(e.start, d.zone), e.title_or_default()),
            );
            l.set_wrap(true);
            l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            l.set_lines((((px - 4.0) / 13.0).floor() as i32).max(1));
            l.set_yalign(0.0);
            let lanes = group as f64;
            lc.put(
                &l,
                Place {
                    x: Axis::Span {
                        from: lane as f64 / lanes,
                        to: (lane + 1) as f64 / lanes,
                        inset: (2.0, 6.0),
                    },
                    y: Axis::span(y(a), y(b), 1.0),
                },
            );
        }
        if d.now > d.s0 && d.now < d.s1 {
            lc.put(
                &rule(-1, 2, "nowline"),
                Place {
                    x: Axis::span(0.0, 1.0, 0.0),
                    y: Axis::centered(y(d.now)),
                },
            );
            hc.put(
                &label(&hhmm(d.now, d.zone), &["nowtag"]),
                Place {
                    x: Axis::At {
                        at: 1.0,
                        px: -3.0,
                        align: 1.0,
                    },
                    y: Axis::centered(y(d.now)),
                },
            );
        }
    }

    /// A click on `w` opens `day` in the day view.
    fn opens_day(&self, w: &impl IsA<gtk::Widget>, day: NaiveDate) {
        w.set_cursor_from_name(Some("pointer"));
        let click = gtk::GestureClick::new();
        let me = self.me.borrow().clone();
        click.connect_released(move |g, _, _, _| {
            g.set_state(gtk::EventSequenceState::Claimed);
            if let Some(d) = me.upgrade() {
                d.open_day(day);
            }
        });
        w.add_controller(click);
    }

    /// A click on `w` moves the cursor to `day` and stays in the view.
    fn moves_to(&self, w: &impl IsA<gtk::Widget>, day: NaiveDate) {
        w.set_cursor_from_name(Some("pointer"));
        let click = gtk::GestureClick::new();
        let me = self.me.borrow().clone();
        click.connect_released(move |g, _, _, _| {
            g.set_state(gtk::EventSequenceState::Claimed);
            if let Some(d) = me.upgrade() {
                d.go_to(day);
            }
        });
        w.add_controller(click);
    }

    /// Six weeks around the cursor's month, each day a tiny day strip with
    /// its free time, all-day events as ribbons across the days they cover.
    fn render_month(&self, s: &Snapshot, cfg: &Config, zone: Tz, now: i64) {
        let today = local_date(now, zone);
        let cur = self.cursor();
        let ws = cfg.week_start();
        let first_day = agenda::grid_start(cur, ws);
        let last_day = first_day
            .checked_add_days(chrono::Days::new(agenda::GRID_DAYS - 1))
            .unwrap_or(first_day);
        let grid_has_today = today >= first_day && today <= last_day;
        let this_month = (cur.year(), cur.month()) == (today.year(), today.month());
        let sig = MonthSig {
            large: (self.scale() * 100.0) as u32,
            year: cur.year(),
            month: cur.month(),
            today,
            minute: if grid_has_today { now / 60 } else { 0 },
            snap_rev: self.snap_rev.get(),
            range_rev: self.range_rev.get(),
            ws,
        };
        if self.month_sig.borrow().as_ref() == Some(&sig) {
            let prev = self.month_cur.replace(Some(cur));
            if prev != Some(cur) {
                self.month_today.set_visible(cur != today);
                for (day, cell) in self.month_cells.borrow().iter() {
                    if Some(*day) == prev || *day == cur {
                        set_class(cell, "sel", *day == cur);
                    }
                }
            }
            return;
        }

        let days = agenda::month_grid(cur, ws);
        let span = agenda::grid_span(cur, ws, zone);
        let (events, loaded) = self.events_in(s, span, cur);
        let ready = loaded.ready();
        *self.month_sig.borrow_mut() = Some(sig);
        self.month_cur.set(Some(cur));

        self.month_name
            .set_label(&cur.format("%B %Y").to_string().to_uppercase());
        self.month_today.set_visible(cur != today);
        // Free time left on this month's weekdays, or all of a month ahead.
        let ahead = (cur.year(), cur.month()) > (today.year(), today.month());
        let free: i64 = days
            .iter()
            .filter(|d| d.month() == cur.month() && **d >= today && !weekend(**d))
            .map(|d| {
                agenda::free_minutes(
                    &events,
                    agenda::day_span(*d, cfg, zone),
                    now,
                    cfg.day.min_gap,
                )
            })
            .sum();
        self.month_aside
            .set_label(&match (loaded, this_month, ahead) {
                (Loaded::Reading, _, _) => "READING\u{2026}".to_string(),
                (Loaded::Failed, _, _) => "COULD NOT BE READ".to_string(),
                (_, true, _) => format!("{}H FREE LEFT ON WEEKDAYS", free / 60),
                (_, _, true) => format!("{}H FREE ON WEEKDAYS", free / 60),
                _ => String::new(),
            });

        clear(&self.dow);
        for d in days.iter().take(7) {
            let l = label(&d.format("%a").to_string().to_uppercase(), &["dow"]);
            if weekend(*d) {
                l.add_css_class("we");
            }
            self.dow.append(&l);
        }

        clear(&self.weeks);
        let mut cells = Vec::with_capacity(days.len());
        let next = agenda::upcoming(&s.events, now).map(|e| e.key());
        for week in days.chunks(7) {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            row.set_homogeneous(true);
            for &day in week {
                let cell = self.month_cell(
                    &events,
                    ready,
                    day,
                    cur,
                    today,
                    now,
                    next.as_deref(),
                    cfg,
                    zone,
                );
                row.append(&cell);
                cells.push((day, cell));
            }
            let ribbons = Canvas::new();
            ribbons.set_can_target(false);
            self.ribbons(&ribbons, &events, week, zone);
            let o = gtk::Overlay::new();
            o.set_child(Some(&row));
            o.add_overlay(&ribbons);
            self.weeks.append(&o);
        }
        *self.month_cells.borrow_mut() = cells;
    }

    #[allow(clippy::too_many_arguments)]
    fn month_cell(
        &self,
        events: &[Event],
        ready: bool,
        day: NaiveDate,
        cur: NaiveDate,
        today: NaiveDate,
        now: i64,
        next: Option<&str>,
        cfg: &Config,
        zone: Tz,
    ) -> gtk::Box {
        let cell = gtk::Box::new(gtk::Orientation::Vertical, 0);
        cell.add_css_class("cell");
        cell.set_size_request(-1, (f64::from(CELL_H) * self.scale()) as i32);
        for (on, class) in [
            (weekend(day), "we"),
            (day.month() != cur.month(), "out"),
            (day < today, "past"),
            (day == today, "today"),
            (day == cur, "sel"),
        ] {
            if on {
                cell.add_css_class(class);
            }
        }
        let on_day = agenda::on_day(events, day, zone);
        let timed: Vec<&Event> = on_day.iter().copied().filter(|e| !e.all_day).collect();
        let span = agenda::day_span(day, cfg, zone);

        let top = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let num = label(&day.day().to_string(), &["num"]);
        num.set_valign(gtk::Align::Start);
        top.append(&num);
        let free = label("", &["free"]);
        free.set_hexpand(true);
        free.set_xalign(1.0);
        if ready && day >= today && (!weekend(day) || !timed.is_empty()) {
            let m = agenda::free_minutes(events, span, now, cfg.day.min_gap);
            free.set_label(&short_minutes(m));
        }
        top.append(&free);
        cell.append(&top);
        let gap = gtk::Box::new(gtk::Orientation::Vertical, 0);
        gap.set_vexpand(true);
        cell.append(&gap);

        let mini = Canvas::new();
        mini.add_css_class("mini");
        mini.set_size_request(-1, MINI_H);
        let f = |t: i64| ((t - span.0) as f64 / (span.1 - span.0) as f64).clamp(0.0, 1.0);
        for e in &timed {
            let (a, b) = (e.start.max(span.0), e.end.min(span.1));
            if b <= a {
                continue;
            }
            let blk = rule(-1, -1, "blk");
            for (on, class) in [
                (e.own, "own"),
                (e.answer == Answer::Maybe, "maybe"),
                (e.answer == Answer::Unanswered, "unanswered"),
                (e.end <= now, "past"),
                (next == Some(e.key().as_str()), "next"),
            ] {
                if on {
                    blk.add_css_class(class);
                }
            }
            mini.put(
                &blk,
                Place {
                    x: Axis::Span {
                        from: f(a),
                        to: f(b),
                        inset: (0.0, 1.0),
                    },
                    y: Axis::Px {
                        pos: 2.0,
                        size: (MINI_H - 4) as f64,
                    },
                },
            );
        }
        if day == today && now > span.0 && now < span.1 {
            mini.put(
                &rule(2, -1, "nowline"),
                Place {
                    x: Axis::centered(f(now)),
                    y: Axis::span(0.0, 1.0, 0.0),
                },
            );
        }
        cell.append(&mini);

        // What a glance needs, without a click.
        let mut tip = vec![day.format("%A %B %-d").to_string()];
        for e in &on_day {
            tip.push(if e.all_day {
                format!("all day  {}", e.title_or_default())
            } else {
                format!(
                    "{} to {}  {}",
                    hhmm(e.start, zone),
                    hhmm(e.end, zone),
                    e.title_or_default()
                )
            });
        }
        if !ready {
            tip.push("Not read yet".into());
        } else if on_day.is_empty() {
            tip.push("Nothing on the calendar".into());
        }
        tip.push("Click to open the day (Enter)".into());
        cell.set_tooltip_text(Some(&tip.join("\n")));
        self.opens_day(&cell, day);
        cell
    }

    /// All-day events across a week row: a ribbon per event, two lanes,
    /// squared off where it carries on into the next or the last week.
    fn ribbons(&self, c: &Canvas, events: &[Event], week: &[NaiveDate], zone: Tz) {
        let (first, last) = (week[0], week[week.len() - 1]);
        let k = self.scale();
        let (rib_y, rib_h) = (RIB_Y * k, RIB_H * k);
        let mut lanes: Vec<NaiveDate> = vec![];
        for e in events.iter().filter(|e| e.all_day) {
            let a = local_date(e.start, zone);
            let b = local_date(e.end.max(e.start + 1) - 1, zone);
            if b < first || a > last {
                continue;
            }
            let (from, to) = (a.max(first), b.min(last));
            // The first lane free by this ribbon's start.
            let lane = match lanes.iter().position(|end| *end < from) {
                Some(i) => {
                    lanes[i] = to;
                    i
                }
                None => {
                    lanes.push(to);
                    lanes.len() - 1
                }
            };
            if lane >= 2 {
                continue;
            }
            let col = |d: NaiveDate| d.signed_duration_since(first).num_days() as f64 / 7.0;
            let r = label(e.title_or_default(), &["rib"]);
            r.set_ellipsize(gtk::pango::EllipsizeMode::End);
            let (l, rt) = (a < first, b > last);
            if l {
                r.add_css_class("cont-l");
            }
            if rt {
                r.add_css_class("cont-r");
            }
            c.put(
                &r,
                Place {
                    x: Axis::Span {
                        from: col(from),
                        to: col(to) + 1.0 / 7.0,
                        inset: (if l { 2.0 } else { 5.0 }, if rt { 2.0 } else { 5.0 }),
                    },
                    y: Axis::Px {
                        pos: rib_y + lane as f64 * rib_h,
                        size: rib_h - 1.0,
                    },
                },
            );
        }
    }

    /// The month in the timeline's left column: a dot for every two
    /// meetings (up to three), today filled, the day on the right outlined.
    fn render_mini(&self, s: &Snapshot, cfg: &Config, zone: Tz, now: i64) {
        let today = local_date(now, zone);
        let cur = self.cursor();
        let ws = cfg.week_start();
        let sig = MiniSig {
            year: cur.year(),
            month: cur.month(),
            today,
            snap_rev: self.snap_rev.get(),
            range_rev: self.range_rev.get(),
            ws,
        };
        if self.mini_sig.borrow().as_ref() == Some(&sig) {
            let prev = self.mini_cur.replace(Some(cur));
            if prev != Some(cur) {
                self.mini_today.set_visible(cur != today);
                for (day, cell) in self.mini_cells.borrow().iter() {
                    if Some(*day) == prev || *day == cur {
                        set_class(cell, "shown", *day == cur);
                    }
                }
            }
            return;
        }
        let days = agenda::month_grid(cur, ws);
        let (events, loaded) = self.events_in(s, agenda::grid_span(cur, ws, zone), cur);
        *self.mini_sig.borrow_mut() = Some(sig);
        self.mini_cur.set(Some(cur));
        self.mini_name
            .set_label(&cur.format("%B %Y").to_string().to_uppercase());
        self.mini_today.set_visible(cur != today);
        let g = &self.mini_grid;
        while let Some(c) = g.first_child() {
            g.remove(&c);
        }
        for (i, d) in days.iter().take(7).enumerate() {
            let h = label(&d.format("%a").to_string()[..2].to_uppercase(), &["h"]);
            h.set_xalign(0.5);
            g.attach(&h, i as i32, 0, 1, 1);
        }
        let mut cells = Vec::with_capacity(days.len());
        for (i, &day) in days.iter().enumerate() {
            let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
            b.add_css_class("mday");
            for (on, class) in [
                (weekend(day), "we"),
                (day.month() != cur.month(), "out"),
                (day == today, "today"),
                (day == cur, "shown"),
            ] {
                if on {
                    b.add_css_class(class);
                }
            }
            let n = label(&day.day().to_string(), &["n"]);
            n.set_xalign(0.5);
            let meetings = agenda::on_day(&events, day, zone)
                .iter()
                .filter(|e| e.meeting())
                .count();
            let dots = label(&"\u{2022}".repeat(meetings.div_ceil(2).min(3)), &["dots"]);
            dots.set_xalign(0.5);
            b.append(&n);
            b.append(&dots);
            b.set_tooltip_text(Some(&format!(
                "{} \u{b7} {}",
                day.format("%a %b %-d"),
                match meetings {
                    _ if !loaded.ready() => "not read yet".to_string(),
                    0 => "no meetings".to_string(),
                    1 => "1 meeting".into(),
                    n => format!("{n} meetings"),
                }
            )));
            self.moves_to(&b, day);
            g.attach(&b, (i % 7) as i32, (i / 7) as i32 + 1, 1, 1);
            cells.push((day, b));
        }
        *self.mini_cells.borrow_mut() = cells;
    }

    fn render_focus(&self, s: &Snapshot, cfg: &Config, zone: Tz, now: i64) {
        let card = &self.focus_card;
        card.set_visible(true);
        match s.focus.filter(|f| f.running(now)) {
            Some(f) => {
                set_class(card, "focus-on", true);
                self.focus_aside
                    .set_label(&format!("UNTIL {}", hhmm(f.end, zone)));
                self.focus_count.set_visible(true);
                self.focus_count.set_label(&countdown(f.end - now));
                self.focus_btn.set_sensitive(self.connected.get());
                let after = agenda::upcoming(&s.events, f.end - 1)
                    .filter(|e| e.start - f.end <= cfg.focus.lead * 60 + 60);
                self.focus_text.set_label(&match after {
                    Some(e) => format!(
                        "Started at {}. Ends {} min before {}.",
                        hhmm(f.start, zone),
                        (e.start - f.end) / 60,
                        e.title_or_default()
                    ),
                    None => format!("Started at {}.", hhmm(f.start, zone)),
                });
                self.focus_btn.set_label("Stop");
                set_class(&self.focus_btn, "danger", true);
            }
            None => {
                set_class(card, "focus-on", false);
                self.focus_count.set_visible(false);
                set_class(&self.focus_btn, "danger", false);
                self.focus_btn.set_label("Start focus block");
                match agenda::focus_plan(&s.events, now, s.quiet, cfg, zone) {
                    Ok(p) => {
                        self.focus_aside.set_label(&format!("{} MIN", p.minutes()));
                        let quiet_on = agenda::quiet_now(&s.events, now, s.quiet).is_some();
                        let mut text = match &p.before {
                            Some(e) => format!(
                                "Free until {}: {} min of focus, warned at {}.",
                                hhmm(e.start, zone),
                                p.minutes(),
                                hhmm(p.end, zone)
                            ),
                            None if quiet_on => format!(
                                "Calendar is quiet: {} min of focus, until {}.",
                                p.minutes(),
                                hhmm(p.end, zone)
                            ),
                            None => format!(
                                "Nothing else today: {} min of focus, until {}.",
                                p.minutes(),
                                hhmm(p.end, zone)
                            ),
                        };
                        if p.minutes() < 25 {
                            text.push_str(&self.long_gap(s, cfg, zone, now));
                        }
                        self.focus_text.set_label(&text);
                        self.focus_btn.set_sensitive(self.connected.get());
                    }
                    Err(e) => {
                        self.focus_aside.set_label("");
                        let mut text = format!("{e}.");
                        text.push_str(&self.long_gap(s, cfg, zone, now));
                        self.focus_text.set_label(&text);
                        self.focus_btn.set_sensitive(false);
                    }
                }
            }
        }
    }

    /// " Next long gap: 15:00 to 16:30." for when the gap now is short.
    fn long_gap(&self, s: &Snapshot, cfg: &Config, zone: Tz, now: i64) -> String {
        let day = local_date(now, zone);
        let span = agenda::day_span(day, cfg, zone);
        agenda::gaps(&s.events, (now.max(span.0), span.1.max(now)), 30)
            .into_iter()
            .find(|(a, _)| *a > now + 60)
            .map(|(a, b)| {
                format!(
                    " Next long gap: {} to {} ({}).",
                    hhmm(a, zone),
                    hhmm(b, zone),
                    minutes((b - a) / 60)
                )
            })
            .unwrap_or_default()
    }
}

/// `logbook greenroom` for an event with a link. The title and the link come
/// from an invitation: each is one argument, after the flag that takes it,
/// and no shell reads them.
fn green_room_command(e: &Event) -> Option<Command> {
    let link = e.link.as_deref()?;
    let mut c = Command::new(LOGBOOK);
    c.args(["greenroom", "--meeting", e.title_or_default()])
        .args(["--join-url", link])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // The drawer's process ends when it is idle; the green room stays.
    timetable_core::sys::detach(&mut c);
    Some(c)
}

fn cfg_workspace(cfg: &Config) -> Option<String> {
    let ws = cfg.join.workspace.trim();
    (!ws.is_empty()).then(|| ws.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stylesheet_uses_only_the_drawers_tokens() {
        let defined: Vec<&str> = bar_anchor::palette::TOKENS
            .iter()
            .map(|(n, _)| *n)
            .collect();
        // Without the comments.
        let mut css = String::new();
        for (i, part) in APP_CSS.split("/*").enumerate() {
            css.push_str(if i == 0 {
                part
            } else {
                part.split_once("*/").map_or("", |(_, rest)| rest)
            });
        }
        for word in css.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '@')) {
            if let Some(name) = word.strip_prefix('@') {
                let token = name.strip_prefix("ba_");
                assert!(
                    token.is_some_and(|t| defined.contains(&t)),
                    "@{name} is not a bar-anchor token"
                );
            }
        }
    }

    #[test]
    fn an_invitations_title_stays_one_argument() {
        let mut e = Event {
            title: "--device=/dev/x; $(id)".into(),
            link: Some("https://zoom.us/j/1?pwd=a&b=c".into()),
            ..Default::default()
        };
        let c = green_room_command(&e).unwrap();
        let args: Vec<_> = c.get_args().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(c.get_program(), "logbook");
        assert_eq!(
            args,
            [
                "greenroom",
                "--meeting",
                "--device=/dev/x; $(id)",
                "--join-url",
                "https://zoom.us/j/1?pwd=a&b=c"
            ]
        );
        e.link = None;
        assert!(green_room_command(&e).is_none());
    }

    /// GTK reads the stylesheet without an error. Needs a display; skips
    /// without one.
    #[test]
    fn the_stylesheet_parses() {
        if gtk::init().is_err() {
            eprintln!("skipped: no display");
            return;
        }
        let errors = Rc::new(RefCell::new(vec![]));
        let provider = gtk::CssProvider::new();
        let e = errors.clone();
        provider.connect_parsing_error(move |_, section, err| {
            e.borrow_mut().push(format!("{section}: {err}"));
        });
        provider.load_from_string(&(bar_anchor::look::base_css() + APP_CSS));
        assert!(errors.borrow().is_empty(), "{:?}", errors.borrow());
    }

    #[test]
    fn stylesheet_has_no_hex_colors() {
        assert_eq!(
            bar_anchor::kit::has_hex_color(APP_CSS),
            None,
            "style.css must use only @ba_* tokens"
        );
    }

    #[test]
    #[ignore = "requires an isolated display (xvfb-run / broadway)"]
    fn drawer_audit_fits_width_and_font_floor() {
        if gtk::init().is_err() {
            return;
        }
        let app = gtk::Application::new(None::<&str>, gtk::gio::ApplicationFlags::NON_UNIQUE);
        let _ = app.register(None::<&gtk::gio::Cancellable>);
        let ctx = glib::MainContext::default();
        let pump = |ms: u64| {
            let done = Rc::new(Cell::new(false));
            let d = done.clone();
            glib::timeout_add_local_once(Duration::from_millis(ms), move || d.set(true));
            while !done.get() {
                ctx.iteration(true);
            }
        };
        let Some(display) = gdk::Display::default() else {
            return;
        };
        for (scale_name, scale, is_large) in [
            ("default", bar_anchor::config::Scale::Default, false),
            ("large", bar_anchor::config::Scale::Large, true),
        ] {
            let bcfg = bar_anchor::config::Config {
                scale,
                ..bar_anchor::config::Config::default()
            };
            let prov = gtk::CssProvider::new();
            if is_large {
                prov.load_from_string(&bar_anchor::look::base_css_for(&bcfg));
                gtk::style_context_add_provider_for_display(
                    &display,
                    &prov,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 5,
                );
            }
            let (tx, _rx) = async_channel::unbounded();
            let b = Drawer::new(&app, tx);
            if is_large {
                b.shell.window().add_css_class("scale-large");
            }
            b.shell.window().present();
            let base_w = timetable_core::config::panel_width(b.cfg.borrow().drawer.width, 1920.0);
            let cap = bcfg.effective_width(base_w).round() as i32;
            let floor = bar_anchor::kit::DEFAULT_FONT_FLOOR_PX * scale.factor();
            for mode in [OpenView::Day, OpenView::Month] {
                b.set_mode(mode);
                pump(40);
                let ctx_name = format!("{scale_name}/{mode:?}");
                bar_anchor::kit::assert_width_fit(&b.panel, cap, &ctx_name);
                bar_anchor::kit::assert_font_floor(&b.panel, floor, &ctx_name);
            }
            b.shell.window().destroy();
            if is_large {
                gtk::style_context_remove_provider_for_display(&display, &prov);
            }
        }
    }
}
