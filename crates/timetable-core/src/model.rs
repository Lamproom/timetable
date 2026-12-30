//! What the daemon knows and sends to the bar, the drawer and the CLI.

use serde::{Deserialize, Serialize};

/// A meeting organizer or attendee kept on an event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Attendee {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub email: String,
}

/// One occurrence of an event, placed in time. Times are Unix seconds; an
/// all-day event runs from local midnight to local midnight.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Event {
    pub uid: String,
    pub title: String,
    pub start: i64,
    pub end: i64,
    #[serde(default)]
    pub all_day: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub location: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// `zoom`, `meet`, `teams`, `slack`, `webex`, `whereby` or `link`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Your own time, not a meeting: marked free, nobody else invited and
    /// no meeting link, or a title in `calendar.own_time`. It never calls
    /// for you and counts as free.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own: bool,
    /// An event you own whose title matches `calendar.away` (PTO, OOO,
    /// Vacation): while it runs, Timetable stays quiet unless overridden.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub away: bool,
    /// What you answered the invitation.
    #[serde(default, skip_serializing_if = "Answer::is_yes")]
    pub answer: Answer,
    /// For an occurrence of a recurring event, its original start (the
    /// `RECURRENCE-ID` when it was moved): Google names the occurrence by
    /// it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recur: Option<i64>,
    /// That start was a date, not a time: how Google names it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recur_day: bool,
    /// The meeting organizer, when named and not Google's unknown placeholder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organizer: Option<Attendee>,
    /// Non-resource attendees who have not declined (capped to 32).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attendees: Vec<Attendee>,
}

/// Your reply to an invitation.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// Accepted, or not an invitation at all.
    #[default]
    Yes,
    /// `PARTSTAT=TENTATIVE`.
    Maybe,
    /// `PARTSTAT=NEEDS-ACTION`.
    Unanswered,
}

impl Answer {
    pub fn is_yes(&self) -> bool {
        *self == Answer::Yes
    }

    /// How the drawer says it: `maybe`, `not answered`, or nothing.
    pub fn label(self) -> Option<&'static str> {
        match self {
            Answer::Yes => None,
            Answer::Maybe => Some("maybe"),
            Answer::Unanswered => Some("not answered"),
        }
    }
}

impl Event {
    /// Identifies this occurrence: the same event on another day is another
    /// key.
    pub fn key(&self) -> String {
        format!("{}@{}", self.uid, self.start)
    }

    pub fn title_or_default(&self) -> &str {
        if self.title.trim().is_empty() {
            "Busy"
        } else {
            self.title.trim()
        }
    }

    pub fn timed(&self) -> bool {
        !self.all_day
    }

    /// A timed event that is not your own time or an away block: it can be
    /// next, call for you and make you busy.
    pub fn meeting(&self) -> bool {
        self.timed() && !self.own && !self.away
    }

    pub fn running(&self, now: i64) -> bool {
        self.start <= now && now < self.end
    }
}

/// A focus block: started at `start`, ends (and notifies) at `end`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Focus {
    pub start: i64,
    pub end: i64,
}

impl Focus {
    pub fn running(&self, now: i64) -> bool {
        now < self.end
    }
}

/// Whether Timetable stays quiet on its own, is muted manually, or
/// temporarily overrides an active away event.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Quiet {
    /// Follow `calendar.away` events automatically.
    #[default]
    Auto,
    /// Manually muted until `until` (Unix seconds), or until turned off.
    On {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
    },
    /// Ignore active `calendar.away` events until `until`.
    Override { until: i64 },
}

impl Quiet {
    /// Normalizes an expired manual mute or override back to `Auto`.
    pub fn active(self, now: i64) -> Quiet {
        match self {
            Quiet::On { until: Some(t) } if now >= t => Quiet::Auto,
            Quiet::Override { until: t } if now >= t => Quiet::Auto,
            other => other,
        }
    }

    pub fn is_auto(&self) -> bool {
        *self == Quiet::Auto
    }
}

/// Where the calendar comes from.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    #[default]
    None,
    Command,
    Url,
    File,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::None => "none",
            Source::Command => "url_command",
            Source::Url => "url",
            Source::File => "file",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Snapshot {
    pub version: String,
    /// Unix seconds when this snapshot was made.
    pub now: f64,
    pub source: Source,
    /// Occurrences in the window (yesterday to two weeks out), sorted by
    /// start. Declined and cancelled ones are already gone.
    pub events: Vec<Event>,
    /// When the calendar was last read successfully.
    pub fetched_at: Option<f64>,
    /// When the last attempt ended, successful or not.
    pub attempted_at: Option<f64>,
    /// Why the last attempt failed. Never contains the address.
    pub error: Option<String>,
    /// The agenda came from the cache and no fetch has worked since start.
    #[serde(default)]
    pub cached: bool,
    pub focus: Option<Focus>,
    /// Manual quiet state or away override.
    #[serde(default, skip_serializing_if = "Quiet::is_auto")]
    pub quiet: Quiet,
    /// Keys (`uid@start`) of events Join opened, so the bar stops calling
    /// for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joined: Vec<String>,
    pub config_error: Option<String>,
    /// What in the calendar could not be understood.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Events open in Google Calendar: the calendar is one.
    #[serde(default)]
    pub google: bool,
    /// When the read going on now started.
    #[serde(default)]
    pub fetching_since: Option<f64>,
    /// The span the events cover, `[from, to)`. A day outside it was not
    /// read, whatever the list says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<(i64, i64)>,
    /// Counts the reads that changed anything; 0 from an older daemon.
    #[serde(default)]
    pub revision: u64,
    /// Reads since the daemon started: whole downloads, and the ones the
    /// server answered with "not modified".
    #[serde(default)]
    pub reads: u64,
    #[serde(default)]
    pub unchanged: u64,
    /// When the daemon's clock last ticked; it does at least every few
    /// seconds.
    #[serde(default)]
    pub ticked_at: f64,
}

impl Snapshot {
    /// Whether there is any calendar to show.
    pub fn has_calendar(&self) -> bool {
        self.fetched_at.is_some()
    }

    /// Whether the events cover all of `from` to `to`. An older daemon does
    /// not say, and is taken at its word.
    pub fn covers(&self, from: i64, to: i64) -> bool {
        self.has_calendar() && self.window.is_none_or(|w| w.0 <= from && to <= w.1)
    }
}
