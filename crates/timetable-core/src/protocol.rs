//! The daemon socket: newline-delimited JSON, one request per line. The
//! shapes follow Roundhouse's, Switchyard's and Tannoy's (`{"cmd":"toggle","anchor":
//! {...}}`, `{"event":"show",...}`), so a sibling can talk to any of them
//! without a shared crate.

use crate::model::{Event as CalEvent, Snapshot};
use crate::Anchor;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SubKind {
    /// Snapshots and show/hide events, for the drawer.
    Board,
    /// Waybar JSON lines, already formatted.
    Bar,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum FocusAction {
    Start,
    Stop,
    Toggle,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum QuietAction {
    On,
    Off,
    Auto,
    Toggle,
}

/// Which view the drawer opens on: the day (the default) or the month.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum OpenView {
    #[default]
    Day,
    Month,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Ping,
    Snapshot,
    Subscribe {
        kind: SubKind,
    },
    Toggle {
        #[serde(default)]
        anchor: Option<Anchor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<OpenView>,
    },
    Show {
        #[serde(default)]
        anchor: Option<Anchor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<OpenView>,
    },
    Hide,
    /// Events from `from` to `to` (Unix seconds, at most 100 days apart),
    /// expanded from the last read of the calendar: the month view pages
    /// beyond the agenda's window with it. Non-recurring events older than
    /// ~410 days are pruned and out-of-window events omit `organizer` and
    /// `attendees`.
    Range {
        from: i64,
        to: i64,
    },
    /// The drawer reports whether it is on screen.
    BoardVisible {
        visible: bool,
    },
    /// The drawer's closing motion is over and its surface is gone.
    BoardHidden,
    /// Switches to the meeting workspace and opens the link of the event
    /// with this key (`uid@start`), or of the current or next meeting.
    /// `dry_run` only says what it would open.
    Join {
        #[serde(default)]
        key: Option<String>,
        #[serde(default)]
        dry_run: bool,
    },
    /// Opens the event with this key on its page in Google Calendar, or
    /// today when there is no key. `dry_run` only says what it would open.
    Open {
        #[serde(default)]
        key: Option<String>,
        #[serde(default)]
        dry_run: bool,
    },
    /// Reads the calendar again now.
    Refresh,
    Focus {
        action: FocusAction,
    },
    /// Turns manual quiet on, off (overriding an active away event for the
    /// day), back to auto, or toggles it.
    Quiet {
        action: QuietAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
    },
    /// Stops the daemon and the drawer (`timetable restart`, an upgrade).
    Quit,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Reply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<Box<Snapshot>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// What a command did, for the CLI to print.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// A `range` request's events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<CalEvent>>,
}

impl Reply {
    pub fn ok() -> Reply {
        Reply {
            ok: true,
            ..Default::default()
        }
    }

    pub fn err(e: impl ToString) -> Reply {
        Reply {
            ok: false,
            error: Some(e.to_string()),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Snapshot {
        snapshot: Box<Snapshot>,
    },
    Show {
        #[serde(default)]
        anchor: Option<Anchor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<OpenView>,
    },
    Toggle {
        #[serde(default)]
        anchor: Option<Anchor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<OpenView>,
    },
    Hide,
    /// The daemon is going away for good: the drawer exits.
    Quit,
}

/// Today as fractions of its hours, for a bar that draws it (Gantry's
/// day-strip ribbon). Waybar ignores it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Strip {
    pub now: f64,
    /// Meetings, overlapping ones joined.
    pub events: Vec<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<[f64; 2]>,
}

/// The line a waybar `custom` module with `"return-type": "json"` reads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct BarLine {
    pub text: String,
    /// The state first (`soon`), then helper classes (`stale`, `pulse`).
    pub class: Vec<String>,
    pub alt: String,
    pub tooltip: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strip: Option<Strip>,
}

/// Sends one request and reads one reply, waiting at most `timeout`.
pub fn request_within(req: &Request, timeout: Duration) -> Result<Reply> {
    let path = crate::paths::socket_path();
    let mut s = crate::transport::connect_to(&path, Some(timeout))?;
    let mut line = serde_json::to_string(req)?;
    line.push('\n');
    s.write_all(line.as_bytes())?;
    let mut reader = BufReader::new(s);
    let mut out = String::new();
    reader.read_line(&mut out)?;
    serde_json::from_str(&out).map_err(|e| anyhow!("bad reply from daemon: {e}"))
}

/// Sends one request and reads one reply.
pub fn request(req: &Request) -> Result<Reply> {
    request_within(req, Duration::from_secs(5))
}

/// Subscribes and yields raw lines until the daemon goes away.
pub fn subscribe_raw(kind: SubKind) -> Result<impl Iterator<Item = std::io::Result<String>>> {
    let mut s = crate::transport::connect()?;
    let mut line = serde_json::to_string(&Request::Subscribe { kind })?;
    line.push('\n');
    s.write_all(line.as_bytes())?;
    Ok(BufReader::new(s).lines())
}

/// Subscribes and yields parsed events.
pub fn subscribe(kind: SubKind) -> Result<impl Iterator<Item = Result<Event>>> {
    Ok(subscribe_raw(kind)?.map(|l| {
        let l = l?;
        serde_json::from_str::<Event>(&l).map_err(|e| anyhow!("bad event: {e}"))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_shapes() {
        let r: Request = serde_json::from_str(r#"{"cmd":"toggle"}"#).unwrap();
        assert_eq!(
            r,
            Request::Toggle {
                anchor: None,
                view: None
            }
        );
        let r: Request = serde_json::from_str(r#"{"cmd":"toggle","view":"month"}"#).unwrap();
        assert_eq!(
            r,
            Request::Toggle {
                anchor: None,
                view: Some(OpenView::Month)
            }
        );
        let s = serde_json::to_string(&Request::Range { from: 1, to: 2 }).unwrap();
        assert_eq!(s, r#"{"cmd":"range","from":1,"to":2}"#);
        let s = serde_json::to_string(&Request::Subscribe { kind: SubKind::Bar }).unwrap();
        assert_eq!(s, r#"{"cmd":"subscribe","kind":"bar"}"#);
        let s = serde_json::to_string(&Request::Focus {
            action: FocusAction::Toggle,
        })
        .unwrap();
        assert_eq!(s, r#"{"cmd":"focus","action":"toggle"}"#);
        let s = serde_json::to_string(&Request::Quiet {
            action: QuietAction::On,
            until: Some(123),
        })
        .unwrap();
        assert_eq!(s, r#"{"cmd":"quiet","action":"on","until":123}"#);
        let r: Request = serde_json::from_str(r#"{"cmd":"quiet","action":"off"}"#).unwrap();
        assert_eq!(
            r,
            Request::Quiet {
                action: QuietAction::Off,
                until: None
            }
        );
        let r: Request = serde_json::from_str(r#"{"cmd":"join"}"#).unwrap();
        assert_eq!(
            r,
            Request::Join {
                key: None,
                dry_run: false
            }
        );
        let r: Request = serde_json::from_str(
            r#"{"cmd":"show","anchor":{"monitor":"DP-2","edge":"bottom","x":2310,"y":1428,"width":2560,"height":1440,"reserved":[0,0,0,24],"center":false}}"#,
        )
        .unwrap();
        assert!(matches!(
            r,
            Request::Show {
                anchor: Some(_),
                view: None
            }
        ));
    }

    #[test]
    fn event_shapes() {
        let e = serde_json::to_string(&Event::Hide).unwrap();
        assert_eq!(e, r#"{"event":"hide"}"#);
    }
}
