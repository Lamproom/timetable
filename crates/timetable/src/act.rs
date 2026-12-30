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
type NotifyDbusArgs<'a> = (
    &'a str,
    u32,
    &'a str,
    &'a str,
    &'a str,
    Vec<&'a str>,
    std::collections::HashMap<&'a str, zbus::Variant<'a>>,
    i32,
);

#[cfg(target_os = "linux")]
fn notify_dbus_args<'a>(
    summary: &'a str,
    escaped_body: &'a str,
    action_label: Option<&'a str>,
) -> NotifyDbusArgs<'a> {
    let actions = match action_label {
        Some(label) => vec!["go", label],
        None => Vec::new(),
    };
    let mut hints = std::collections::HashMap::new();
    hints.insert("urgency", zbus::Variant::U8(1));
    (
        "Timetable",
        0u32,
        ICON,
        summary,
        escaped_body,
        actions,
        hints,
        -1i32,
    )
}

#[cfg(target_os = "linux")]
fn notify_dbus(
    summary: &str,
    escaped_body: &str,
    action_label: Option<&str>,
    on: Option<OnAction>,
) -> std::result::Result<(), (String, Option<OnAction>)> {
    use futures_core::Stream;
    use std::num::NonZeroUsize;
    use std::pin::Pin;
    use std::sync::{Arc, Condvar, Mutex};
    use std::task::{Poll, Waker};
    use std::time::Duration;

    const NOTIF_IFACE: &str = "org.freedesktop.Notifications";
    const NOTIF_PATH: &str = "/org/freedesktop/Notifications";
    const DBUS_NAME: &str = "org.freedesktop.DBus";
    const DBUS_PATH: &str = "/org/freedesktop/DBus";
    const MAX_WAIT: Duration = Duration::from_secs(3600);

    let conn = match zbus::block_on(
        zbus::connection::Builder::session()
            .method_timeout(Duration::from_secs(5))
            .build(),
    ) {
        Ok(c) => c,
        Err(e) => return Err((e.to_string(), on)),
    };

    // Resolve the current owner and subscribe to both its signals and
    // NameOwnerChanged before calling Notify, so an instant click, close, or
    // notification-daemon restart cannot leak this thread or cross-fire IDs.
    let (owner, mut notif_stream, mut owner_stream) = if on.is_some() {
        let get_owner = || {
            zbus::block_on(conn.call_method(
                Some(DBUS_NAME),
                DBUS_PATH,
                Some(DBUS_NAME),
                "GetNameOwner",
                &(NOTIF_IFACE,),
            ))
        };
        let owner_reply = match get_owner() {
            Ok(r) => r,
            Err(_) => {
                // D-Bus activatable daemons (mako, dunst, swaync) have no owner
                // until started; activate once before falling back.
                let _ = zbus::block_on(conn.call_method(
                    Some(DBUS_NAME),
                    DBUS_PATH,
                    Some(DBUS_NAME),
                    "StartServiceByName",
                    &(NOTIF_IFACE, 0u32),
                ));
                match get_owner() {
                    Ok(r) => r,
                    Err(e) => return Err((e.to_string(), on)),
                }
            }
        };
        let owner = match owner_reply.body().deserialize::<String>() {
            Ok(o) => o,
            Err(e) => return Err((e.to_string(), on)),
        };
        let notif_rule = match zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(owner.as_str())
            .interface(NOTIF_IFACE)
            .path(NOTIF_PATH)
            .build()
        {
            Ok(r) => r,
            Err(e) => return Err((e.to_string(), on)),
        };
        let owner_rule = match zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(DBUS_NAME)
            .interface(DBUS_NAME)
            .member("NameOwnerChanged")
            .path(DBUS_PATH)
            .arg(0, NOTIF_IFACE)
            .build()
        {
            Ok(r) => r,
            Err(e) => return Err((e.to_string(), on)),
        };
        let notif_stream = match zbus::block_on(zbus::MessageStream::for_match_rule(
            notif_rule,
            &conn,
            NonZeroUsize::new(64),
        )) {
            Ok(s) => s,
            Err(e) => return Err((e.to_string(), on)),
        };
        let owner_stream = match zbus::block_on(zbus::MessageStream::for_match_rule(
            owner_rule,
            &conn,
            NonZeroUsize::new(16),
        )) {
            Ok(s) => s,
            Err(e) => return Err((e.to_string(), on)),
        };
        (Some(owner), Some(notif_stream), Some(owner_stream))
    } else {
        (None, None, None)
    };

    let args = notify_dbus_args(summary, escaped_body, action_label);
    let reply = match zbus::block_on(conn.call_method(
        Some(NOTIF_IFACE),
        NOTIF_PATH,
        Some(NOTIF_IFACE),
        "Notify",
        &args,
    )) {
        Ok(r) => r,
        Err(e) => return Err((e.to_string(), on)),
    };
    let Ok(notif_id) = reply.body().deserialize::<u32>() else {
        return Ok(());
    };
    let (Some(callback), Some(owner), Some(mut notif_stream), Some(mut owner_stream)) =
        (on, owner, notif_stream.take(), owner_stream.take())
    else {
        return Ok(());
    };

    struct TimerState {
        expired: bool,
        cancelled: bool,
        waker: Option<Waker>,
    }
    struct TimerGuard(Arc<(Mutex<TimerState>, Condvar)>);
    impl Drop for TimerGuard {
        fn drop(&mut self) {
            let (lock, cv) = &*self.0;
            if let Ok(mut st) = lock.lock() {
                st.cancelled = true;
                st.waker = None;
                cv.notify_all();
            }
        }
    }
    let timer = Arc::new((
        Mutex::new(TimerState {
            expired: false,
            cancelled: false,
            waker: None,
        }),
        Condvar::new(),
    ));
    let _timer_guard = TimerGuard(Arc::clone(&timer));
    let timer_thread = Arc::clone(&timer);
    let _ = std::thread::Builder::new()
        .name("timetable-notify-deadline".into())
        .spawn(move || {
            let (lock, cv) = &*timer_thread;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            let deadline = std::time::Instant::now() + MAX_WAIT;
            while !st.cancelled {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    st.expired = true;
                    if let Some(w) = st.waker.take() {
                        w.wake();
                    }
                    return;
                }
                st = cv
                    .wait_timeout(st, left)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        });

    enum WaitEvent {
        Notif(Option<zbus::Result<zbus::Message>>),
        Owner(Option<zbus::Result<zbus::Message>>),
        Expired,
    }
    loop {
        let ev = zbus::block_on(std::future::poll_fn(|cx| {
            if let Poll::Ready(item) = Pin::new(&mut notif_stream).poll_next(cx) {
                return Poll::Ready(WaitEvent::Notif(item));
            }
            if let Poll::Ready(item) = Pin::new(&mut owner_stream).poll_next(cx) {
                return Poll::Ready(WaitEvent::Owner(item));
            }
            let (lock, _) = &*timer;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            if st.expired {
                return Poll::Ready(WaitEvent::Expired);
            }
            st.waker = Some(cx.waker().clone());
            Poll::Pending
        }));
        match ev {
            WaitEvent::Expired => break,
            WaitEvent::Owner(Some(Ok(msg))) => {
                if let Ok((name, old_owner, new_owner)) =
                    msg.body().deserialize::<(String, String, String)>()
                {
                    if name == NOTIF_IFACE && old_owner == owner && new_owner != owner {
                        break;
                    }
                }
            }
            WaitEvent::Owner(_) => break,
            WaitEvent::Notif(Some(Ok(msg))) => {
                let header = msg.header();
                let Some(member) = header.member().map(|m| m.as_str()) else {
                    continue;
                };
                match member {
                    "ActionInvoked" => {
                        if let Ok((id, key)) = msg.body().deserialize::<(u32, String)>() {
                            if id == notif_id && key == "go" {
                                callback();
                                break;
                            }
                        }
                    }
                    "NotificationClosed" => {
                        if let Ok((id, _reason)) = msg.body().deserialize::<(u32, u32)>() {
                            if id == notif_id {
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            WaitEvent::Notif(_) => break,
        }
    }
    Ok(())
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
        let args = notify_dbus_args("Standup", "in 5m", Some("Join"));
        assert_eq!(args.0, "Timetable");
        assert_eq!(args.2, ICON);
        assert_eq!(args.3, "Standup");
        assert_eq!(args.4, "in 5m");
        assert_eq!(args.5, vec!["go", "Join"]);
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
