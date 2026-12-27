//! What Timetable does to the desktop: switch to the meeting workspace and
//! open a link (Join), and send notifications (reminders, the end of a
//! focus block). These run on helper threads, never in the bar's path.

use anyhow::{anyhow, Result};
use std::process::{Command, Stdio};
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

/// Runs a command detached, in its own session, and reaps it.
fn spawn_detached(mut cmd: Command) -> Result<()> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    timetable_core::sys::detach(&mut cmd);
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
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
    spawn_detached(opener_command(&cfg.join.opener, link)?)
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

/// Called when a notification's button is pressed.
pub type OnAction = Box<dyn FnOnce() + Send>;

/// A desktop notification through `notify-send`. With `action`, waits on
/// a helper thread for the button and calls `on_action` when it is
/// pressed.
#[cfg(not(any(target_os = "macos", windows)))]
pub fn notify(summary: &str, body: &str, action: Option<(&str, OnAction)>) {
    let (mut cmd, on) = notify_command(summary, body, action);
    std::thread::spawn(move || match on {
        Some(f) => {
            if let Ok(out) = cmd.stdout(Stdio::piped()).output() {
                if String::from_utf8_lossy(&out.stdout).trim() == "go" {
                    f();
                }
            }
        }
        None => {
            let _ = cmd.stdout(Stdio::null()).status();
        }
    });
}

#[cfg(not(any(target_os = "macos", windows)))]
fn notify_command(
    summary: &str,
    body: &str,
    action: Option<(&str, OnAction)>,
) -> (Command, Option<OnAction>) {
    let mut cmd = Command::new("notify-send");
    cmd.arg("--app-name=Timetable")
        .arg("--icon=x-office-calendar")
        .arg("--urgency=normal");
    let mut on = None;
    if let Some((label, f)) = action {
        cmd.arg(format!("--action=go={label}"));
        on = Some(f);
    }
    // The text comes from invitations: never an option, never markup.
    cmd.arg("--")
        .arg(summary)
        .arg(timetable_core::text::escape(body));
    cmd.stdin(Stdio::null()).stderr(Stdio::null());
    (cmd, on)
}

/// A notification through Notification Center. `osascript` needs no app
/// bundle and no Objective-C build step, but it has no buttons: the action
/// is left out (`timetable join` does the same).
#[cfg(target_os = "macos")]
pub fn notify(summary: &str, body: &str, _action: Option<(&str, OnAction)>) {
    let q = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!(
        "display notification \"{}\" with title \"Timetable\" subtitle \"{}\"",
        q(body),
        q(summary)
    );
    let mut cmd = Command::new("osascript");
    cmd.arg("-e").arg(script);
    let _ = spawn_detached(cmd);
}

/// A Windows toast. It has no buttons here: the action is left out
/// (`timetable join` does the same).
#[cfg(windows)]
pub fn notify(summary: &str, body: &str, _action: Option<(&str, OnAction)>) {
    let (summary, body) = (summary.to_string(), body.to_string());
    std::thread::spawn(move || {
        let _ = notify_rust::Notification::new()
            .appname("Timetable")
            .summary(&summary)
            .body(&body)
            .show();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(any(target_os = "macos", windows)))]
    #[test]
    fn an_invitation_is_never_an_option_or_markup() {
        let (cmd, _) = notify_command("--hint=byte:urgency:2", "<b>x</b> & y", None);
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let i = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[i + 1], "--hint=byte:urgency:2");
        assert_eq!(args[i + 2], "&lt;b&gt;x&lt;/b&gt; &amp; y");
        assert_eq!(args.len(), i + 3);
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
