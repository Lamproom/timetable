//! What Timetable does to the desktop: switch to the meeting workspace and
//! open a link (Join), and send notifications (reminders, the end of a
//! focus block). These run on helper threads, never in the bar's path.

use anyhow::{anyhow, Result};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use timetable_core::config::Config;
use timetable_core::links;
use timetable_core::model::Event;

/// The Hyprland dispatch for a workspace: numbers stay bare, names are
/// quoted for Lua.
pub fn dispatch_for(template: &str, workspace: &str) -> String {
    let ws = workspace.trim();
    let value = if ws.parse::<i64>().is_ok() {
        ws.to_string()
    } else {
        format!("\"{}\"", ws.replace('\\', "\\\\").replace('"', "\\\""))
    };
    template.replace("{workspace}", &value)
}

/// How long an opener has to fail before it is taken to have worked. One
/// that is missing or refuses its options is done in a few milliseconds; a
/// browser either hands the link over and exits 0, or stays.
const OPENER_GRACE: Duration = Duration::from_millis(300);

/// Runs a command detached, in its own session, and reaps it. One that fails
/// within `grace` is an error; one that fails later is logged.
fn spawn_detached(mut cmd: Command, grace: Duration) -> Result<()> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    timetable_core::sys::detach(&mut cmd);
    let mut child = cmd.spawn()?;
    let until = Instant::now() + grace;
    while Instant::now() < until {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(anyhow!("{}", ended(status)))
            };
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::spawn(move || {
        if let Ok(status) = child.wait() {
            if !status.success() {
                eprintln!("timetable: the opener ended later: {}", ended(status));
            }
        }
    });
    Ok(())
}

/// Never the command: the link is on it.
fn ended(status: std::process::ExitStatus) -> String {
    match status.code() {
        Some(127) => "no such program".into(),
        Some(126) => "it cannot be run".into(),
        Some(c) => format!("exit status {c}"),
        None => "stopped by a signal".into(),
    }
}

/// Switches to `join.workspace` (when a supported compositor answers) and
/// opens the event's link with `join.opener`. Returns what happened, for the CLI.
pub fn join(cfg: &Config, e: &Event) -> Result<String> {
    let link = e
        .link
        .as_deref()
        .ok_or_else(|| anyhow!("{} has no meeting link", e.title_or_default()))?;
    let mut switched = String::new();
    let ws = cfg.join.workspace.trim();
    if !ws.is_empty() {
        if let Some(kind) = bar_anchor::compositor_kind() {
            let default_dispatch = timetable_core::config::JoinConfig::default().dispatch;
            let custom_hypr = kind == bar_anchor::Compositor::Hyprland
                && !cfg.join.dispatch.trim().is_empty()
                && cfg.join.dispatch != default_dispatch;
            let res = if custom_hypr {
                bar_anchor::hypr::dispatch(&dispatch_for(&cfg.join.dispatch, ws))
            } else {
                bar_anchor::switch_workspace(&bar_anchor::WorkspaceRef::parse(ws))
            };
            match res {
                Ok(()) => switched = format!(" on workspace {ws}"),
                Err(err) => eprintln!("timetable: workspace switch: {err}"),
            }
        }
    }
    open(cfg, link)?;
    Ok(format!(
        "Joining {} ({}){switched}",
        e.title_or_default(),
        links::label(e.kind.as_deref().unwrap_or("link"))
    ))
}

/// Opens a link with `join.opener`, the browser (and profile) meetings
/// open in.
pub fn open(cfg: &Config, link: &str) -> Result<()> {
    spawn_detached(opener_command(&cfg.join.opener, link)?, OPENER_GRACE)
        .map_err(|e| anyhow!("join.opener did not open the link: {e}"))
}

/// `sh -c '<opener> "$1"' timetable <link>`: the link stays one argument
/// whatever it holds.
#[cfg(unix)]
fn opener_command(opener: &str, link: &str) -> Result<Command> {
    let opener = timetable_core::paths::expand_command(opener);
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(format!("{opener} \"$1\""))
        .arg("timetable")
        .arg(link);
    Ok(cmd)
}

/// Windows has no `sh`, and `cmd /C` would read `&` and `%` in a link. The
/// opener runs directly: its words, then the link as one argument.
#[cfg(windows)]
fn opener_command(opener: &str, link: &str) -> Result<Command> {
    let opener = timetable_core::paths::expand_command(opener);
    let mut words = opener.split_whitespace();
    let prog = words
        .next()
        .ok_or_else(|| anyhow!("join.opener is empty"))?;
    let mut cmd = Command::new(prog);
    cmd.args(words).arg(link);
    Ok(cmd)
}

/// Called when a notification's button is pressed, or when it could not be
/// shown.
pub type OnAction = Box<dyn FnOnce() + Send>;

/// A desktop notification over D-Bus (`org.freedesktop.Notifications`), with
/// `notify-send` as a fallback when D-Bus is unavailable. With `action`, waits
/// on a helper thread for the button and calls `on_action` when it is pressed.
/// `failed` is called when neither could show it.
#[cfg(target_os = "linux")]
pub fn notify(
    summary: &str,
    body: &str,
    action: Option<(&str, OnAction)>,
    failed: Option<OnAction>,
) {
    let summary = summary.to_string();
    let body = timetable_core::text::escape(body);
    let (action_label, on) = match action {
        Some((label, f)) => (Some(label.to_string()), Some(f)),
        None => (None, None),
    };
    std::thread::spawn(
        move || match notify_dbus(&summary, &body, action_label.as_deref(), on) {
            Ok(()) => {}
            Err((err, fallback_on)) => {
                eprintln!("timetable: D-Bus notify failed ({err}); trying notify-send");
                let (mut cmd, on) =
                    notify_command(&summary, &body, action_label.as_deref(), fallback_on);
                send_notification(&mut cmd, on, failed);
            }
        },
    );
}

/// Timetable's own mark, which the packages install.
#[cfg(target_os = "linux")]
const ICON: &str = "lamproom-timetable";

#[cfg(target_os = "linux")]
fn build_notification<'a>(
    summary: &'a str,
    escaped_body: &'a str,
    action_label: Option<&'a str>,
) -> bar_anchor::notify::Notification<'a> {
    let mut notif = bar_anchor::notify::Notification::new("Timetable", summary, escaped_body)
        .icon(ICON)
        .urgency(bar_anchor::notify::Urgency::Normal)
        .raw_body();
    if let Some(label) = action_label {
        notif = notif.action("go", label);
    }
    notif
}

#[cfg(target_os = "linux")]
fn notify_dbus(
    summary: &str,
    escaped_body: &str,
    action_label: Option<&str>,
    on: Option<OnAction>,
) -> std::result::Result<(), (String, Option<OnAction>)> {
    const MAX_WAIT: Duration = Duration::from_secs(3600);
    let notif = build_notification(summary, escaped_body, action_label);
    if let Some(callback) = on {
        match bar_anchor::notify::send_and_wait_action(&notif, MAX_WAIT) {
            Ok(Some(key)) if key == "go" => {
                callback();
                Ok(())
            }
            Ok(_) => Ok(()),
            Err(e) => Err((e, Some(callback))),
        }
    } else {
        bar_anchor::notify::send(&notif)
            .map(|_| ())
            .map_err(|e| (e, None))
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "linux")))]
pub fn notify(
    summary: &str,
    body: &str,
    action: Option<(&str, OnAction)>,
    failed: Option<OnAction>,
) {
    let escaped = timetable_core::text::escape(body);
    let (label, on) = match action {
        Some((l, f)) => (Some(l.to_string()), Some(f)),
        None => (None, None),
    };
    let (mut cmd, on) = notify_command(summary, &escaped, label.as_deref(), on);
    std::thread::spawn(move || send_notification(&mut cmd, on, failed));
}

/// Runs `notify-send` to its end: with a button, that is when the
/// notification closes.
#[cfg(not(any(target_os = "macos", windows)))]
fn send_notification(cmd: &mut Command, on: Option<OnAction>, failed: Option<OnAction>) {
    let why = match cmd.stdout(Stdio::piped()).output() {
        Ok(out) if out.status.success() => {
            if let (Some(f), "go") = (on, String::from_utf8_lossy(&out.stdout).trim()) {
                f();
            }
            return;
        }
        Ok(out) => ended(out.status),
        Err(e) => e.to_string(),
    };
    eprintln!("timetable: notify-send failed too ({why}); nothing was shown");
    if let Some(f) = failed {
        f();
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn notify_command(
    summary: &str,
    escaped_body: &str,
    action_label: Option<&str>,
    on: Option<OnAction>,
) -> (Command, Option<OnAction>) {
    let mut cmd = Command::new("notify-send");
    cmd.arg("--app-name=Timetable")
        .arg("--icon=lamproom-timetable")
        .arg("--urgency=normal");
    let mut keep_on = None;
    if let Some(label) = action_label {
        cmd.arg(format!("--action=go={label}"));
        keep_on = on;
    }
    // The text comes from invitations: never an option, never markup.
    cmd.arg("--").arg(summary).arg(escaped_body);
    cmd.stdin(Stdio::null()).stderr(Stdio::null());
    (cmd, keep_on)
}

/// A notification through Notification Center. `osascript` needs no app
/// bundle and no Objective-C build step, but it has no buttons: the action
/// is left out (`timetable join` does the same).
#[cfg(target_os = "macos")]
pub fn notify(
    summary: &str,
    body: &str,
    _action: Option<(&str, OnAction)>,
    failed: Option<OnAction>,
) {
    let q = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!(
        "display notification \"{}\" with title \"Timetable\" subtitle \"{}\"",
        q(body),
        q(summary)
    );
    let mut cmd = Command::new("osascript");
    cmd.arg("-e").arg(script);
    std::thread::spawn(move || {
        if let Err(e) = spawn_detached(cmd, Duration::from_secs(5)) {
            eprintln!("timetable: osascript: {e}; nothing was shown");
            if let Some(f) = failed {
                f();
            }
        }
    });
}

/// A Windows toast. It has no buttons here: the action is left out
/// (`timetable join` does the same).
#[cfg(windows)]
pub fn notify(
    summary: &str,
    body: &str,
    _action: Option<(&str, OnAction)>,
    failed: Option<OnAction>,
) {
    let (summary, body) = (summary.to_string(), body.to_string());
    std::thread::spawn(move || {
        let shown = notify_rust::Notification::new()
            .appname("Timetable")
            .summary(&summary)
            .body(&body)
            .show();
        if let Err(e) = shown {
            eprintln!("timetable: toast: {e}; nothing was shown");
            if let Some(f) = failed {
                f();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(any(target_os = "macos", windows)))]
    #[test]
    fn an_invitation_is_never_an_option_or_markup() {
        let escaped = timetable_core::text::escape("<b>x</b> & y");
        let (cmd, _) = notify_command("--hint=byte:urgency:2", &escaped, None, None);
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let i = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[i + 1], "--hint=byte:urgency:2");
        assert_eq!(args[i + 2], "&lt;b&gt;x&lt;/b&gt; &amp; y");
        assert_eq!(args.len(), i + 3);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dbus_payload_sets_app_icon_and_actions() {
        let notif = build_notification("Standup", "in 5m", Some("Join"));
        assert_eq!(notif.app_name, "Timetable");
        assert_eq!(notif.icon, ICON);
        assert_eq!(notif.summary, "Standup");
        assert_eq!(notif.body, "in 5m");
        assert_eq!(notif.actions, vec![("go", "Join")]);
        assert!(!notif.escape_body);
    }

    #[cfg(unix)]
    #[test]
    fn an_opener_that_fails_is_an_error() {
        let run = |opener: &str| {
            let cmd = opener_command(opener, "https://example.com/x").unwrap();
            spawn_detached(cmd, Duration::from_secs(5))
        };
        assert!(run("true").is_ok());
        let e = run("no-such-browser-here").unwrap_err().to_string();
        assert_eq!(e, "no such program");
        assert_eq!(run("false").unwrap_err().to_string(), "exit status 1");
        // One that stays (a browser that was not running) has worked.
        let stays = opener_command("sleep 2; true", "x").unwrap();
        assert!(spawn_detached(stays, Duration::from_millis(50)).is_ok());
    }

    #[test]
    fn dispatches() {
        let t = Config::default().join.dispatch;
        assert_eq!(dispatch_for(&t, "2"), "hl.dsp.focus({ workspace = 2 })");
        assert_eq!(
            dispatch_for(&t, "name:work"),
            "hl.dsp.focus({ workspace = \"name:work\" })"
        );
    }
}
