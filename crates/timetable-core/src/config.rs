//! `~/.config/timetable/config.toml`. Every key is optional; an empty or
//! missing file gives a working clock, and one `[calendar]` key adds the
//! agenda.

use crate::text::hide_addresses;
use chrono::format::{Item, StrftimeItems};
use chrono::NaiveTime;
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use std::borrow::Cow;

#[derive(Debug, Clone, Default)]
struct ZoneCache {
    local: Option<Tz>,
    zones: Option<Vec<(Tz, String)>>,
}

impl PartialEq for ZoneCache {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub calendar: CalendarConfig,
    pub clock: ClockConfig,
    pub bar: BarConfig,
    pub join: JoinConfig,
    pub reminders: RemindersConfig,
    pub focus: FocusConfig,
    pub day: DayConfig,
    pub drawer: DrawerConfig,
    pub theme: ThemeConfig,
    #[serde(skip)]
    zone_cache: ZoneCache,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CalendarConfig {
    /// A command (run with `sh -c`) that prints the calendar's address,
    /// e.g. `broker get TIMETABLE_ICAL_URL`. Run when the daemon starts and
    /// again when the address stops working; never in between.
    pub url_command: String,
    /// The address itself. `url_command` keeps it out of this file.
    pub url: String,
    /// A local `.ics` file, read instead of fetching.
    pub file: String,
    /// Your address on the calendar, for skipping events you declined.
    /// Derived from a Google address (`/ical/<you>/private-...`) or the
    /// feed's `X-WR-CALNAME` when empty.
    pub owner: String,
    /// Minutes between fetches.
    pub refresh: u64,
    /// Seconds one fetch may take.
    pub timeout: u64,
    /// Days of the past kept in the agenda.
    pub past_days: u32,
    /// Days ahead expanded.
    pub future_days: u32,
    /// Titles that are your own time even with others invited (`Lunch`),
    /// matched case-insensitively anywhere in the title.
    pub own_time: Vec<String>,
    /// Titles of events you own that put Timetable into quiet mode while
    /// they run (`["PTO", "OOO", "Vacation"]`), matched case-insensitively
    /// anywhere in the title.
    pub away: Vec<String>,
    /// Extra calendars watched only for events matching `match`, treated as
    /// away time without showing the rest of the calendar.
    pub away_feeds: Vec<AwayFeedConfig>,
    /// The first column of the month: `sunday` or `monday`.
    pub week_start: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct AwayFeedConfig {
    /// A command (run with `sh -c`) that prints the feed's address.
    pub url_command: String,
    /// The address itself. `url_command` keeps it out of this file.
    pub url: String,
    /// A local `.ics` file, read instead of fetching.
    pub file: String,
    /// Titles that mark away time on this feed, matched case-insensitively
    /// anywhere in the title.
    #[serde(rename = "match")]
    pub titles: Vec<String>,
}

impl Default for CalendarConfig {
    fn default() -> Self {
        CalendarConfig {
            url_command: String::new(),
            url: String::new(),
            file: String::new(),
            owner: String::new(),
            refresh: 5,
            timeout: 60,
            past_days: 1,
            future_days: 14,
            own_time: vec![],
            away: vec![],
            away_feeds: vec![],
            week_start: "sunday".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Zone {
    /// An IANA name: `America/Chicago`, `EET`, `Europe/London`.
    pub zone: String,
    /// What the drawer and tooltip call it; the zone's name when empty.
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ClockConfig {
    /// strftime format of the bar clock (chrono's: `%a %b %-d  %H:%M`).
    pub format: String,
    /// Your zone, an IANA name. Empty reads the system's (`TZ`, then
    /// `/etc/localtime`).
    pub zone: String,
    /// The zones in the drawer and the tooltip, in order.
    pub zones: Vec<Zone>,
}

impl Default for ClockConfig {
    fn default() -> Self {
        ClockConfig {
            format: "%a %b %-d  %H:%M".into(),
            zone: String::new(),
            zones: vec![
                Zone {
                    zone: "America/Chicago".into(),
                    label: "Chicago".into(),
                },
                Zone {
                    zone: "EET".into(),
                    label: "EET".into(),
                },
                Zone {
                    zone: "GMT".into(),
                    label: "GMT".into(),
                },
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct BarConfig {
    /// Longest event title in the bar, cut at a word boundary.
    pub max_chars: usize,
    /// Within this many minutes the bar names the next event (`next`).
    pub next_minutes: i64,
    /// Within this many minutes it turns amber (`soon`).
    pub soon_minutes: i64,
    /// From the start for this many minutes it is red and says Join (`now`).
    pub now_minutes: i64,
    /// While free, say until when if something is left today.
    pub free_until: bool,
    /// Between the event and the clock.
    pub separator: String,
    /// Pango color for the clock while an event shows (`#B48EAD`); empty
    /// leaves it the module's color.
    pub clock_color: String,
    /// Glyphs before the event text, by state; empty for none.
    pub icon_event: String,
    pub icon_now: String,
    pub icon_in: String,
    pub icon_focus: String,
    pub icon_own: String,
    /// Shown before the text when quiet or away.
    pub icon_quiet: String,
    /// Shown before the clock when the calendar cannot be reached.
    pub icon_offline: String,
    /// The bar's layer-shell namespace, for anchoring the drawer.
    pub namespace: String,
}

impl Default for BarConfig {
    fn default() -> Self {
        BarConfig {
            max_chars: 24,
            next_minutes: 60,
            soon_minutes: 10,
            now_minutes: 5,
            free_until: true,
            separator: "  ".into(),
            clock_color: String::new(),
            icon_event: "\u{f00ed}".into(),
            icon_now: "\u{f0567}".into(),
            icon_in: "\u{f0849}".into(),
            icon_focus: "\u{f051b}".into(),
            icon_own: "\u{f032a}".into(),
            icon_quiet: "\u{f009b}".into(),
            icon_offline: "\u{f0164}".into(),
            namespace: "waybar".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct JoinConfig {
    /// Hyprland workspace to switch to before opening the link; empty
    /// stays put.
    pub workspace: String,
    /// The Hyprland dispatch, with `{workspace}` replaced. The default is
    /// the Lua config's `hl.dsp.focus`.
    pub dispatch: String,
    /// Opens the link, which is passed as one more argument (`sh -c
    /// '<opener> "$1"'`; on Windows the opener's words run directly, the
    /// link last).
    pub opener: String,
}

impl Default for JoinConfig {
    fn default() -> Self {
        JoinConfig {
            workspace: "2".into(),
            dispatch: "hl.dsp.focus({ workspace = {workspace} })".into(),
            opener: default_opener().into(),
        }
    }
}

/// The platform's way to open a link in the default browser.
pub fn default_opener() -> &'static str {
    if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "rundll32 url.dll,FileProtocolHandler"
    } else {
        "xdg-open"
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct RemindersConfig {
    /// Minutes before each timed event to notify; empty sends none.
    pub minutes: Vec<i64>,
}

impl Default for RemindersConfig {
    fn default() -> Self {
        RemindersConfig {
            minutes: vec![5, 1],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct FocusConfig {
    /// Length of a block when nothing else is on today.
    pub minutes: i64,
    /// A block ends this many minutes before the next event.
    pub lead: i64,
    /// Longest block in minutes; 0 is no limit.
    pub max: i64,
    /// Shortest block worth starting.
    pub min: i64,
}

impl Default for FocusConfig {
    fn default() -> Self {
        FocusConfig {
            minutes: 50,
            lead: 2,
            max: 0,
            min: 5,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct DayConfig {
    /// The day strip and free gaps run from `start` to `end` (`HH:MM`).
    pub start: String,
    pub end: String,
    /// Shortest gap drawn as free, in minutes.
    pub min_gap: i64,
}

impl Default for DayConfig {
    fn default() -> Self {
        DayConfig {
            start: "08:00".into(),
            end: "18:00".into(),
            min_gap: 15,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct DrawerConfig {
    /// Panel width: a fraction of the monitor when 1 or less, else logical
    /// pixels.
    pub width: f64,
    /// Largest height as a fraction of the monitor.
    pub max_height: f64,
    /// Gap between the bar and the panel.
    pub gap: f64,
    /// Shown in the drawer's footer: what right-clicking the clock opens.
    pub calendar_hint: String,
}

/// `drawer.width` in logical pixels on a monitor `monitor` wide: 1 or less
/// is a fraction of it.
pub fn panel_width(width: f64, monitor: f64) -> f64 {
    if width <= 1.0 {
        width * monitor
    } else {
        width
    }
}

impl Default for DrawerConfig {
    fn default() -> Self {
        DrawerConfig {
            width: 0.6,
            max_height: 0.85,
            gap: 8.0,
            calendar_hint: "right-click the clock for the month".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeConfig {
    /// Ignored. The drawer used to follow waybar's stylesheet; it now wears
    /// bar-anchor's look like every drawer. Kept so an old config still
    /// reads.
    #[serde(skip_serializing)]
    pub from: Option<toml::Value>,
    /// Ignored, like `from`: `@define-color ba_accent` in a style.css
    /// recolors the accent.
    #[serde(skip_serializing)]
    pub accent: Option<toml::Value>,
    /// The drawer's font family; none keeps the drawers' monospace.
    pub font: Option<String>,
}

/// The system zone: `TZ`, then the `/etc/localtime` link.
pub fn system_zone() -> Option<Tz> {
    if let Ok(tz) = std::env::var("TZ") {
        if let Ok(z) = tz.trim_start_matches(':').parse() {
            return Some(z);
        }
    }
    let link = std::fs::read_link("/etc/localtime").ok()?;
    let s = link.to_string_lossy();
    let name = s.split("zoneinfo/").nth(1)?;
    name.parse().ok()
}

fn hhmm(s: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(s.trim(), "%H:%M").ok()
}

fn resolve_local_zone(zone: &str) -> Tz {
    zone.parse()
        .ok()
        .or_else(system_zone)
        .unwrap_or(chrono_tz::UTC)
}

fn resolve_zones(zones: &[Zone]) -> Vec<(Tz, String)> {
    zones
        .iter()
        .filter_map(|z| {
            let tz: Tz = z.zone.parse().ok()?;
            let label = if z.label.trim().is_empty() {
                z.zone
                    .rsplit('/')
                    .next()
                    .unwrap_or(&z.zone)
                    .replace('_', " ")
            } else {
                z.label.clone()
            };
            Some((tz, label))
        })
        .collect()
}

impl Config {
    /// Looks at the system zone again when `clock.zone` is empty (a trip,
    /// `timedatectl set-timezone`), and says whether times are now shown in
    /// another one. A zone that cannot be told keeps the last.
    pub fn recheck_zone(&mut self) -> bool {
        self.take_zone(system_zone())
    }

    fn take_zone(&mut self, system: Option<Tz>) -> bool {
        // One `clock.zone` names is not the system's to change.
        if self.clock.zone.parse::<Tz>().is_ok() {
            return false;
        }
        match system {
            Some(z) if z != self.local_zone() => {
                self.zone_cache.local = Some(z);
                true
            }
            _ => false,
        }
    }

    fn cache_zones(&mut self) {
        self.zone_cache.local = Some(resolve_local_zone(&self.clock.zone));
        self.zone_cache.zones = Some(resolve_zones(&self.clock.zones));
    }

    pub fn parse(text: &str) -> Result<Config, String> {
        let mut c: Config = toml::from_str(text).map_err(|e| {
            // Never the error's own text: it quotes the line, and the line
            // may hold the calendar's address.
            let line = e
                .span()
                .and_then(|s| text.get(..s.start))
                .map(|before| format!("line {}: ", before.matches('\n').count() + 1))
                .unwrap_or_default();
            hide_addresses(&format!("{line}{}", e.message().trim().replace('\n', " ")))
        })?;
        c.check().map_err(|e| hide_addresses(&e))?;
        c.cache_zones();
        Ok(c)
    }

    /// Values serde cannot check.
    fn check(&self) -> Result<(), String> {
        if StrftimeItems::new(&self.clock.format).any(|i| i == Item::Error) {
            return Err(format!(
                "clock.format: `{}` is not a strftime format chrono knows",
                self.clock.format
            ));
        }
        if self.calendar.file.contains("://") {
            return Err("calendar.file is a path; an address goes in calendar.url".into());
        }
        for (i, f) in self.calendar.away_feeds.iter().enumerate() {
            if f.file.contains("://") {
                return Err("calendar.away_feeds: file is a path; an address goes in url".into());
            }
            if f.file.trim().is_empty()
                && f.url.trim().is_empty()
                && f.url_command.trim().is_empty()
            {
                return Err(format!(
                    "calendar.away_feeds[{i}]: set file, url or url_command"
                ));
            }
            if !f.titles.iter().any(|t| !t.trim().is_empty()) {
                return Err(format!(
                    "calendar.away_feeds[{i}]: match must list at least one title"
                ));
            }
        }
        if !self.clock.zone.is_empty() && self.clock.zone.parse::<Tz>().is_err() {
            return Err(format!("clock.zone: unknown zone `{}`", self.clock.zone));
        }
        for z in &self.clock.zones {
            if z.zone.parse::<Tz>().is_err() {
                return Err(format!("clock.zones: unknown zone `{}`", z.zone));
            }
        }
        for (k, v) in [("day.start", &self.day.start), ("day.end", &self.day.end)] {
            if hhmm(v).is_none() {
                return Err(format!("{k}: `{v}` is not HH:MM"));
            }
        }
        if !matches!(self.calendar.week_start.as_str(), "sunday" | "monday") {
            return Err(format!(
                "calendar.week_start: `{}` is not sunday or monday",
                self.calendar.week_start
            ));
        }
        let d = &self.drawer;
        if !(d.width > 0.0 && d.width.is_finite()) {
            return Err("drawer.width must be above 0".into());
        }
        if !(d.max_height > 0.0 && d.max_height <= 1.0) {
            return Err("drawer.max_height must be above 0 and at most 1".into());
        }
        if !(d.gap >= 0.0 && d.gap.is_finite()) {
            return Err("drawer.gap must be 0 or more".into());
        }
        // Minutes far past a day, or before the epoch, are typing mistakes.
        let week = 7 * 24 * 60;
        for (k, v, least) in [
            ("bar.next_minutes", self.bar.next_minutes, 0),
            ("bar.soon_minutes", self.bar.soon_minutes, 0),
            ("bar.now_minutes", self.bar.now_minutes, 0),
            ("focus.minutes", self.focus.minutes, 1),
            ("focus.lead", self.focus.lead, 0),
            ("focus.max", self.focus.max, 0),
            ("focus.min", self.focus.min, 0),
            ("day.min_gap", self.day.min_gap, 1),
            (
                "calendar.refresh",
                i64::try_from(self.calendar.refresh).unwrap_or(i64::MAX),
                1,
            ),
            (
                "calendar.timeout",
                i64::try_from(self.calendar.timeout).unwrap_or(i64::MAX),
                1,
            ),
        ] {
            if v < least || v > week {
                return Err(format!("{k} must be from {least} to {week}"));
            }
        }
        if self.reminders.minutes.iter().any(|m| *m < 0 || *m > week) {
            return Err(format!("reminders.minutes must be from 0 to {week}"));
        }
        if self.calendar.past_days > 366 || self.calendar.future_days > 366 {
            return Err("calendar.past_days and future_days must be at most 366".into());
        }
        if self.day_span().0 >= self.day_span().1 {
            return Err("day.start must be before day.end".into());
        }
        Ok(())
    }

    /// The config and, when the file is broken, why (the defaults are used).
    pub fn load() -> (Config, Option<String>) {
        match Config::read() {
            Ok(c) => (c, None),
            Err(e) => {
                let mut c = Config::default();
                c.cache_zones();
                (c, Some(e))
            }
        }
    }

    /// The config as the file has it now; none is the defaults.
    pub fn read() -> Result<Config, String> {
        let path = crate::paths::config_file();
        let why = |e: String| format!("{}: {e}", crate::paths::tilde(&path));
        match std::fs::read(&path) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => Config::parse(text.trim_start_matches('\u{feff}')).map_err(why),
                Err(_) => Err(why("not UTF-8 text".into())),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut c = Config::default();
                c.cache_zones();
                Ok(c)
            }
            Err(e) => Err(why(e.to_string())),
        }
    }

    /// The zone times are shown in.
    pub fn local_zone(&self) -> Tz {
        self.zone_cache
            .local
            .unwrap_or_else(|| resolve_local_zone(&self.clock.zone))
    }

    /// The day strip's start and end.
    pub fn day_span(&self) -> (NaiveTime, NaiveTime) {
        (
            hhmm(&self.day.start).unwrap_or(NaiveTime::from_hms_opt(8, 0, 0).unwrap_or_default()),
            hhmm(&self.day.end).unwrap_or(NaiveTime::from_hms_opt(18, 0, 0).unwrap_or_default()),
        )
    }

    /// The zones with labels filled in.
    pub fn zones(&self) -> Cow<'_, [(Tz, String)]> {
        match self.zone_cache.zones.as_deref() {
            Some(z) => Cow::Borrowed(z),
            None => Cow::Owned(resolve_zones(&self.clock.zones)),
        }
    }

    /// The first day of a week in the month view.
    pub fn week_start(&self) -> chrono::Weekday {
        match self.calendar.week_start.as_str() {
            "monday" => chrono::Weekday::Mon,
            _ => chrono::Weekday::Sun,
        }
    }

    /// Whether any calendar source is set.
    pub fn has_calendar(&self) -> bool {
        let c = &self.calendar;
        !(c.url_command.trim().is_empty() && c.url.trim().is_empty() && c.file.trim().is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_zone_is_followed_only_when_none_is_set() {
        use chrono_tz::{America::Chicago, Asia::Tokyo};
        let mut c = Config::parse("").unwrap();
        c.zone_cache.local = Some(Chicago);
        assert!(c.take_zone(Some(Tokyo)));
        assert_eq!(c.local_zone(), Tokyo);
        assert!(!c.take_zone(Some(Tokyo)));
        // The link is gone for a moment while it is replaced.
        assert!(!c.take_zone(None));
        assert_eq!(c.local_zone(), Tokyo);
        let mut c = Config::parse("[clock]\nzone = \"America/Chicago\"").unwrap();
        assert!(!c.take_zone(Some(Tokyo)));
        assert_eq!(c.local_zone(), Chicago);
    }

    #[test]
    fn empty_is_default() {
        let c = Config::parse("").unwrap();
        assert_eq!(c, Config::default());
        assert!(!c.has_calendar());
        assert_eq!(c.zones().len(), 3);
        assert_eq!(c.zones()[0].1, "Chicago");
    }

    #[test]
    fn partial_tables() {
        let c = Config::parse(
            "[calendar]\nurl_command = \"broker get TIMETABLE_ICAL_URL\"\n[clock]\nzones = [{ zone = \"Asia/Tokyo\" }]\n[reminders]\nminutes = [10]\n",
        )
        .unwrap();
        assert!(c.has_calendar());
        assert_eq!(c.calendar.refresh, 5);
        assert_eq!(
            c.zones().as_ref(),
            &[(chrono_tz::Asia::Tokyo, "Tokyo".to_string())]
        );
        assert_eq!(c.reminders.minutes, vec![10]);
        assert_eq!(c.focus.lead, 2);
    }

    #[test]
    fn mistakes_are_errors() {
        assert!(Config::parse("[bar]\nmax_char = 3\n").is_err());
        assert!(Config::parse("[clock]\nzone = \"Mars/Olympus\"\n").is_err());
        assert!(Config::parse("[clock]\nzones = [{ zone = \"Nowhere\" }]\n").is_err());
        assert!(Config::parse("[day]\nstart = \"9am\"\n").is_err());
        assert!(Config::parse("[day]\nstart = \"18:00\"\nend = \"08:00\"\n").is_err());
        assert!(Config::parse("[drawer]\nwidth = 0\n").is_err());
        assert!(Config::parse("[calendar]\nweek_start = \"Monday\"\n").is_err());
    }

    #[test]
    fn values_out_of_range_are_errors() {
        for bad in [
            "[clock]\nformat = \"%H:%\"\n",
            "[clock]\nformat = \"%Q\"\n",
            "[clock]\nformat = \"%^a\"\n",
            "[calendar]\nfile = \"https://example.com/a.ics\"\n",
            "[calendar]\nrefresh = 0\n",
            "[calendar]\nfuture_days = 100000\n",
            "[drawer]\nmax_height = -3\n",
            "[drawer]\ngap = -1\n",
            "[focus]\nminutes = -10\n",
            "[bar]\nsoon_minutes = -1\n",
            "[reminders]\nminutes = [-5]\n",
        ] {
            assert!(Config::parse(bad).is_err(), "{bad}");
        }
        for ok in [
            // Ignored now, and still read.
            "[theme]\nfrom = \"none\"\naccent = \"#88c0d0\"\n",
            "[theme]\nfrom = \"Waybar\"\naccent = \"teal\"\nfont = \"Iosevka\"\n",
            "[clock]\nformat = \"%A %-d %B %Y %I:%M %p %Z\"\n",
            "[reminders]\nminutes = [0]\n",
        ] {
            assert!(Config::parse(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn an_error_never_carries_the_address() {
        for bad in [
            "[calendar]\nurl = \"https://x.example/ical/private-S3CR3T/basic.ics\n",
            "[calendar]\nuri = \"https://x.example/ical/private-S3CR3T/basic.ics\"\n",
            "[calendar]\nurl = https://x.example/ical/private-S3CR3T/basic.ics\n",
            "[calendar]\nurl = \"https://x.example/ical/private-S3CR3T/basic.ics\" x\n",
            "[calendar]\nrefresh = \"https://x.example/ical/private-S3CR3T/basic.ics\"\n",
            "[calendar]\nfile = \"https://x.example/ical/private-S3CR3T/basic.ics\"\n",
            "https://x.example/ical/private-S3CR3T/basic.ics\n",
        ] {
            let e = Config::parse(bad).unwrap_err();
            assert!(!e.contains("S3CR3T") && !e.contains("x.example"), "{e}");
        }
        let e = Config::parse("[bar]\nmax_chars = 3\nmax_char = 3\n").unwrap_err();
        assert!(e.starts_with("line 3: ") && e.contains("max_char"), "{e}");
    }

    #[test]
    fn weeks_start_on_sunday_unless_asked() {
        assert_eq!(Config::default().week_start(), chrono::Weekday::Sun);
        let c = Config::parse("[calendar]\nweek_start = \"monday\"\n").unwrap();
        assert_eq!(c.week_start(), chrono::Weekday::Mon);
    }

    #[test]
    fn drawer_width_is_a_fraction_or_pixels() {
        assert_eq!(panel_width(Config::default().drawer.width, 2560.0), 1536.0);
        let c = Config::parse("[drawer]\nwidth = 420\n").unwrap();
        assert_eq!(panel_width(c.drawer.width, 2560.0), 420.0);
    }

    #[test]
    fn zones_resolve() {
        let c = Config::parse("[clock]\nzone = \"America/Chicago\"\n").unwrap();
        assert_eq!(c.local_zone(), chrono_tz::America::Chicago);
    }

    #[test]
    fn away_and_quiet_icon_parse() {
        let c = Config::parse(
            "[calendar]\naway = [\"PTO\", \"OOO\", \"Vacation\"]\n[bar]\nicon_quiet = \"Q\"\n",
        )
        .unwrap();
        assert_eq!(c.calendar.away, vec!["PTO", "OOO", "Vacation"]);
        assert_eq!(c.bar.icon_quiet, "Q");
        assert!(Config::default().calendar.away.is_empty());
        assert_eq!(Config::default().bar.icon_quiet, "\u{f009b}");
    }

    #[test]
    fn away_feeds_validate_and_hide_addresses() {
        let ok = Config::parse(
            "[[calendar.away_feeds]]\nurl_command = \"broker get TIMETABLE_PTO_URL\"\nmatch = [\"Nate PTO\"]\n[[calendar.away_feeds]]\nfile = \"/tmp/pto.ics\"\nmatch = [\"Nate OOO\", \"Nate Vacation\"]\n",
        )
        .unwrap();
        assert_eq!(ok.calendar.away_feeds.len(), 2);
        assert_eq!(
            ok.calendar.away_feeds[0].url_command,
            "broker get TIMETABLE_PTO_URL"
        );
        assert_eq!(ok.calendar.away_feeds[0].titles, vec!["Nate PTO"]);
        assert_eq!(ok.calendar.away_feeds[1].file, "/tmp/pto.ics");

        assert!(Config::parse("[[calendar.away_feeds]]\nmatch = [\"Nate PTO\"]\n").is_err());
        assert!(Config::parse("[[calendar.away_feeds]]\nfile = \"/tmp/pto.ics\"\n").is_err());
        assert!(Config::parse(
            "[[calendar.away_feeds]]\nfile = \"/tmp/pto.ics\"\nmatch = [\"   \"]\n"
        )
        .is_err());
        for bad in [
            "[[calendar.away_feeds]]\nfile = \"https://x.example/ical/private-S3CR3T/basic.ics\"\nmatch = [\"Nate PTO\"]\n",
            "[[calendar.away_feeds]]\nurl = \"https://x.example/ical/private-S3CR3T/basic.ics\"\n",
            "[[calendar.away_feeds]]\nurl = \"https://x.example/ical/private-S3CR3T/basic.ics\nmatch = [\"Nate PTO\"]\n",
        ] {
            let e = Config::parse(bad).unwrap_err();
            assert!(!e.contains("S3CR3T") && !e.contains("x.example"), "{e}");
        }
    }
}
