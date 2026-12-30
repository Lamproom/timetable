//! Command-line entry points.

use anyhow::{anyhow, Result};
use std::io::Write;
use std::time::{Duration, Instant};
use timetable_core::config::Config;
use timetable_core::model::{Quiet, Snapshot, Source};
use timetable_core::protocol::{FocusAction, OpenView, QuietAction, Reply, Request, SubKind};
use timetable_core::text::countdown;
use timetable_core::{agenda, expand, fetch, links, now_secs, paths, quiet};

const HELP: &str = "\
timetable: your calendar in the bar's clock

Usage:
  timetable bar                     the lamp for Gantry or waybar (JSON lines)
  timetable toggle [--center] [--month]
                                    open or close the drawer from the clicked clock;
                                    --month opens it on the month
  timetable show [--center] [--month] | hide
                                    open or close the drawer
  timetable join [--dry-run]        switch to the meeting workspace and open the
                                    current or next meeting's link
  timetable calendar [--dry-run]    open today in Google Calendar
  timetable focus start|stop|toggle a focus block until just before the next event
  timetable focus status            the running block
  timetable quiet [on|off|auto|toggle|status] [--for SPAN | --until WHEN]
                                    silence reminders and bar alerts
  timetable agenda [--days N] [--json]
                                    today's events (and N-1 more days) as text
  timetable refresh                 read the calendar again now
  timetable status [--json]         where the calendar stands
  timetable doctor                  check the setup; fails when something is broken
  timetable restart                 start the installed daemon and drawer afresh
                                    (after an upgrade)
  timetable daemon                  run the daemon in the foreground
  timetable --version

Config: ~/.config/timetable/config.toml
";

/// What a command was given, checked against what it takes: a flag it does
/// not know is a mistake, not something to ignore (`join --dryrun` must not
/// join).
#[derive(Debug, Default, PartialEq)]
struct Args {
    flags: Vec<String>,
    values: Vec<(String, String)>,
}

impl Args {
    fn parse(cmd: &str, given: &[String], flags: &[&str], values: &[&str]) -> Result<Args> {
        let mut out = Args::default();
        let mut it = given.iter();
        while let Some(a) = it.next() {
            let (name, inline) = match a.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (a.as_str(), None),
            };
            if values.contains(&name) {
                let v = inline
                    .or_else(|| it.next().cloned())
                    .ok_or_else(|| anyhow!("{name} takes a value"))?;
                out.values.push((name.into(), v));
            } else if flags.contains(&name) && inline.is_none() {
                out.flags.push(name.into());
            } else {
                return Err(anyhow!(
                    "`timetable {cmd}` does not take `{a}` (try `timetable --help`)"
                ));
            }
        }
        Ok(out)
    }

    fn flag(&self, name: &str) -> bool {
        self.flags.iter().any(|f| f == name)
    }

    fn value(&self, name: &str) -> Option<&str> {
        self.values
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

pub fn run(args: &[String]) -> Result<i32> {
    let rest = args.get(1..).unwrap_or(&[]);
    let Some(cmd) = args.first().map(String::as_str) else {
        print!("{HELP}");
        return Ok(0);
    };
    if [cmd]
        .into_iter()
        .chain(rest.iter().map(String::as_str))
        .any(|a| matches!(a, "-h" | "--help"))
    {
        print!("{HELP}");
        return Ok(0);
    }
    let takes = |flags: &[&str], values: &[&str]| Args::parse(cmd, rest, flags, values);
    match cmd {
        "help" => {
            print!("{HELP}");
            Ok(0)
        }
        "-V" | "--version" | "version" => {
            println!("timetable {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        "daemon" => {
            takes(&[], &[])?;
            crate::daemon::run()
        }
        "bar" => {
            takes(&[], &[])?;
            bar()
        }
        "toggle" | "show" => open(cmd == "toggle", &takes(&["--center", "--month"], &[])?),
        "hide" => {
            takes(&[], &[])?;
            if timetable_core::transport::daemon_alive() {
                send(&Request::Hide)?;
            }
            Ok(0)
        }
        "join" | "calendar" => {
            let a = takes(&["--dry-run"], &["--key"])?;
            let key = a.value("--key").map(String::from);
            let dry_run = a.flag("--dry-run");
            command(if cmd == "join" {
                Request::Join { key, dry_run }
            } else {
                Request::Open { key, dry_run }
            })
        }
        "focus" => {
            let what = rest.first().map_or("toggle", String::as_str);
            Args::parse("focus", rest.get(1..).unwrap_or(&[]), &[], &[])?;
            let action = match what {
                "start" => FocusAction::Start,
                "stop" => FocusAction::Stop,
                "toggle" => FocusAction::Toggle,
                "status" => return focus_status(),
                o => {
                    return Err(anyhow!(
                        "unknown focus command `{o}` (start, stop, toggle, status)"
                    ))
                }
            };
            command(Request::Focus { action })
        }
        "quiet" => quiet_cmd(rest),
        "refresh" => {
            takes(&[], &[])?;
            refresh()
        }
        "agenda" => {
            let a = takes(&["--json"], &["--days"])?;
            let days = a
                .value("--days")
                .map(|d| {
                    d.parse::<u32>()
                        .map_err(|_| anyhow!("--days takes a number"))
                })
                .transpose()?
                .unwrap_or(1);
            agenda_cmd(days, a.flag("--json"))
        }
        "status" => status(takes(&["--json"], &[])?.flag("--json")),
        "doctor" => {
            takes(&[], &[])?;
            doctor()
        }
        "restart" => {
            takes(&[], &[])?;
            restart()
        }
        other => Err(anyhow!(
            "unknown command `{other}` (try `timetable --help`)"
        )),
    }
}

/// The config for a command, saying on stderr when the file is broken.
fn config() -> Config {
    let (cfg, err) = Config::load();
    if let Some(e) = err {
        eprintln!("timetable: config problem, using the defaults here: {e}");
    }
    cfg
}

fn reply(req: &Request) -> Result<Reply> {
    let r = timetable_core::protocol::request(req)?;
    match r.error {
        Some(e) => Err(anyhow!(e)),
        None => Ok(r),
    }
}

fn send(req: &Request) -> Result<()> {
    reply(req).map(|_| ())
}

/// Bar clicks and keys: start the daemon if needed, then ask it.
fn command(req: Request) -> Result<i32> {
    ensure_daemon()?;
    if let Some(m) = reply(&req)?.message {
        println!("{m}");
    }
    Ok(0)
}

/// This binary's path. After an upgrade replaced the file under a running
/// bar module, Linux reports it as `... (deleted)`; the new file is at the
/// same path.
pub fn exe() -> Result<std::path::PathBuf> {
    let p = std::env::current_exe()?;
    let s = p.to_string_lossy();
    Ok(match s.strip_suffix(" (deleted)") {
        Some(live) => std::path::PathBuf::from(live),
        None => p,
    })
}

/// Starts the daemon in the background when it is not running, and waits
/// for its socket.
fn ensure_daemon() -> Result<()> {
    if timetable_core::transport::daemon_alive() {
        return Ok(());
    }
    let exe = exe()?;
    #[cfg(target_os = "linux")]
    if start_unit(&exe) {
        return Ok(());
    }
    let log = paths::daemon_log();
    paths::rotate_log(&log, paths::MAX_LOG_BYTES);
    let out = paths::open_log(&log)?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("daemon")
        .stdin(std::process::Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out);
    // Its own session, so what ends the bar's (a closed terminal) does not
    // end the daemon. A service's cgroup is not left this way: that is what
    // the unit is for.
    timetable_core::sys::detach(&mut cmd);
    let mut child = cmd.spawn()?;
    let mut exited = false;
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(50));
        if timetable_core::transport::daemon_alive() {
            if !exited {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            return Ok(());
        }
        // Lost the race to the other bar's daemon: it answers shortly.
        if !exited && matches!(child.try_wait(), Ok(Some(_))) {
            exited = true;
        }
    }
    if !exited {
        let _ = child.kill();
        let _ = child.wait();
    }
    Err(anyhow!("the daemon did not start; see {}", log.display()))
}

/// Has systemd start the daemon when the user enabled its unit. Started here
/// instead, it would belong to whatever runs the bar, and restarting Gantry's
/// or waybar's service would stop it. False when there is no such unit or it
/// did not come up.
#[cfg(target_os = "linux")]
fn start_unit(exe: &std::path::Path) -> bool {
    const UNIT: &str = "timetable.service";
    // The unit runs the packaged binary, on the real socket.
    std::env::var_os("TIMETABLE_RUNTIME_DIR").is_none_or(|v| v.is_empty())
        && exe == std::path::Path::new("/usr/bin/timetable")
        && bar_anchor::systemd::owns(UNIT)
        && bar_anchor::systemd::start(UNIT)
        && (0..40).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            timetable_core::transport::daemon_alive()
        })
}

/// Stops the daemon and the drawer and starts the installed ones: after an
/// upgrade the old ones would keep running.
fn restart() -> Result<i32> {
    let alive = timetable_core::transport::daemon_alive;
    if alive() {
        if let Err(e) = send(&Request::Quit) {
            // A daemon older than 0.3 does not know how. One that exits
            // before its answer is read is one that did.
            if e.to_string().contains("bad request") {
                return Err(anyhow!(
                    "this daemon is older than 0.3: stop it with `pkill -x timetable-board; pkill -f 'timetable daemon'`, then run this again"
                ));
            }
        }
        // It exits right after its answer. A bar may start the new one
        // before this sees the old one gone.
        let deadline = Instant::now() + Duration::from_millis(500);
        while alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    ensure_daemon()?;
    println!(
        "Running {}",
        running_version().unwrap_or_else(|| "a daemon that did not answer".into())
    );
    Ok(0)
}

fn running_version() -> Option<String> {
    timetable_core::protocol::request_within(&Request::Ping, Duration::from_secs(2))
        .ok()?
        .version
}

/// Gantry is a Linux bar, and bar-anchor only looks for it on Unix.
fn gantry_running() -> bool {
    #[cfg(unix)]
    let running = bar_anchor::gantry::running();
    #[cfg(not(unix))]
    let running = false;
    running
}

fn open(toggle: bool, args: &Args) -> Result<i32> {
    if !cfg!(target_os = "linux") {
        return Err(anyhow!(
            "the drawer is a Linux (Wayland layer-shell) panel and is not on this platform yet; \
             `timetable agenda` shows the day"
        ));
    }
    let (cfg, _) = Config::load();
    // Ask the compositor first: the cursor is still on the clock.
    // A waybar config left behind says nothing about Gantry, whose own
    // `bar_anchor::anchor` reads.
    let hint = if gantry_running() {
        bar_anchor::BarHint::default()
    } else {
        timetable_core::waybar::load_layout()
            .unwrap_or_default()
            .hint()
    };
    let anchor = bar_anchor::anchor(&cfg.bar.namespace, hint, args.flag("--center"));
    let view = args.flag("--month").then_some(OpenView::Month);
    ensure_daemon()?;
    send(&if toggle {
        Request::Toggle { anchor, view }
    } else {
        Request::Show { anchor, view }
    })?;
    Ok(0)
}

fn bar() -> Result<i32> {
    let mut out = std::io::stdout().lock();
    let mut last = String::new();
    // Starts the daemon when it is missing (first run, a crash, an
    // upgrade), at most every 10 seconds, and keeps trying.
    let mut started: Option<Instant> = None;
    loop {
        match timetable_core::protocol::subscribe_raw(SubKind::Bar) {
            Ok(lines) => {
                for line in lines {
                    let Ok(line) = line else { break };
                    if line != last {
                        writeln!(out, "{line}")?;
                        out.flush()?;
                        last = line;
                    }
                }
            }
            Err(_) if started.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) => {
                started = Some(Instant::now());
                let _ = ensure_daemon();
                continue;
            }
            Err(_) => {}
        }
        // Without the daemon the clock still runs.
        let (cfg, _) = Config::load();
        let offline = serde_json::to_string(&crate::bar::offline(&cfg, now_secs()))?;
        if last != offline {
            writeln!(out, "{offline}")?;
            out.flush()?;
            last = offline;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn snapshot() -> Option<Snapshot> {
    timetable_core::protocol::request(&Request::Snapshot)
        .ok()?
        .snapshot
        .map(|s| *s)
}

/// A snapshot with a calendar read (or an error), waiting up to `wait`
/// for the first fetch.
fn snapshot_with_data(wait: Duration) -> Result<Snapshot> {
    ensure_daemon()?;
    let deadline = Instant::now() + wait;
    loop {
        let s = snapshot().ok_or_else(|| anyhow!("the daemon did not answer"))?;
        if s.source == Source::None || s.fetched_at.is_some() || s.attempted_at.is_some() {
            return Ok(s);
        }
        if Instant::now() > deadline {
            return Ok(s);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn focus_status() -> Result<i32> {
    let cfg = config();
    let zone = cfg.local_zone();
    let s = snapshot_with_data(Duration::from_secs(5))?;
    let n = now_secs();
    match s.focus.filter(|f| f.running(n)) {
        Some(f) => println!(
            "Focus until {} ({} left)",
            crate::bar::hhmm(f.end, zone),
            countdown(f.end - n)
        ),
        None => match agenda::focus_plan(&s.events, n, s.quiet, &cfg, zone) {
            Ok(p) => println!(
                "No focus block. Starting one now runs {} min, until {}{}.",
                p.minutes(),
                crate::bar::hhmm(p.end, zone),
                p.before
                    .map(|e| format!(", before {}", e.title_or_default()))
                    .unwrap_or_default()
            ),
            Err(e) => println!("No focus block ({e})."),
        },
    }
    Ok(0)
}

#[derive(Debug, PartialEq, Eq)]
enum QuietCmd {
    Status,
    Set {
        action: QuietAction,
        until: Option<i64>,
    },
}

fn parse_quiet_args(rest: &[String], now: i64, zone: chrono_tz::Tz) -> Result<QuietCmd> {
    let (action, flags) = match rest.first().map(String::as_str) {
        None | Some("status") => (None, rest.get(1..).unwrap_or(&[])),
        Some("on") => (Some(QuietAction::On), &rest[1..]),
        Some("off") => (Some(QuietAction::Off), &rest[1..]),
        Some("auto") => (Some(QuietAction::Auto), &rest[1..]),
        Some("toggle") => (Some(QuietAction::Toggle), &rest[1..]),
        Some(a) if a.starts_with('-') => (Some(QuietAction::On), rest),
        Some(other) => {
            return Err(anyhow!(
                "unknown quiet command `{other}` (on, off, auto, toggle, status)"
            ))
        }
    };
    let a = Args::parse("quiet", flags, &[], &["--for", "--until"])?;
    let for_v = a.value("--for");
    let until_v = a.value("--until");
    if for_v.is_some() && until_v.is_some() {
        return Err(anyhow!("pass either --for or --until, not both"));
    }
    let Some(action) = action else {
        if for_v.is_some() || until_v.is_some() {
            return Err(anyhow!(
                "`timetable quiet status` does not take --for or --until"
            ));
        }
        return Ok(QuietCmd::Status);
    };
    if matches!(action, QuietAction::Off | QuietAction::Auto)
        && (for_v.is_some() || until_v.is_some())
    {
        return Err(anyhow!("--for and --until only apply to `on` or `toggle`"));
    }
    let until = match (for_v, until_v) {
        (Some(d), None) => Some(quiet::parse_for(d, now).map_err(|e| anyhow!(e))?),
        (None, Some(u)) => Some(quiet::parse_until(u, now, zone).map_err(|e| anyhow!(e))?),
        _ => None,
    };
    Ok(QuietCmd::Set { action, until })
}

fn quiet_cmd(rest: &[String]) -> Result<i32> {
    let cfg = config();
    let zone = cfg.local_zone();
    match parse_quiet_args(rest, now_secs(), zone)? {
        QuietCmd::Status => quiet_status(&cfg),
        QuietCmd::Set { action, until } => command(Request::Quiet { action, until }),
    }
}

fn quiet_status(cfg: &Config) -> Result<i32> {
    let s = snapshot_with_data(Duration::from_secs(5))?;
    let n = now_secs();
    let zone = cfg.local_zone();
    match agenda::quiet_now(&s.events, n, s.quiet) {
        Some(agenda::QuietReason::Away(e)) => {
            println!("Away: {} (reminders and bar paused).", e.title_or_default());
        }
        Some(agenda::QuietReason::Manual { until: Some(t) }) => {
            println!(
                "Quiet {} (reminders and bar paused).",
                quiet::format_until(t, n, zone)
            );
        }
        Some(agenda::QuietReason::Manual { until: None }) => {
            println!("Quiet until turned off (reminders and bar paused).");
        }
        None => {
            if let Quiet::Override { until } = s.quiet.active(n) {
                if let Some(e) = agenda::active_away(&s.events, n) {
                    println!(
                        "Active: overriding {} {}.",
                        e.title_or_default(),
                        quiet::format_until(until, n, zone)
                    );
                    return Ok(0);
                }
            }
            println!("Not quiet (auto).");
        }
    }
    Ok(0)
}

fn refresh() -> Result<i32> {
    ensure_daemon()?;
    let before = snapshot().and_then(|s| s.attempted_at);
    send(&Request::Refresh)?;
    let (cfg, _) = Config::load();
    let deadline = Instant::now() + Duration::from_secs(cfg.calendar.timeout.max(5) + 25);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(250));
        let Some(s) = snapshot() else { continue };
        if s.attempted_at != before && s.attempted_at.is_some() {
            return Ok(match (&s.error, s.source) {
                (_, Source::None) => {
                    println!("No calendar is configured.");
                    0
                }
                (Some(e), _) => {
                    println!("Refresh failed: {e}");
                    1
                }
                (None, _) => {
                    println!(
                        "Refreshed: {} events in the next {} days.",
                        s.events.len(),
                        cfg.calendar.future_days
                    );
                    0
                }
            });
        }
    }
    println!("Still reading the calendar; `timetable status` shows when it is done.");
    Ok(1)
}

fn agenda_cmd(days: u32, json: bool) -> Result<i32> {
    let cfg = config();
    // Days past the window were never read: they are not empty.
    let most = cfg.calendar.future_days.saturating_add(1);
    if !(1..=most).contains(&days) {
        return Err(anyhow!(
            "--days takes 1 to {most} (the agenda reaches calendar.future_days ahead)"
        ));
    }
    let zone = cfg.local_zone();
    let s = snapshot_with_data(Duration::from_secs(cfg.calendar.timeout.max(5) + 15))?;
    if s.source == Source::None {
        return Err(anyhow!("no calendar is configured; see `timetable doctor`"));
    }
    if s.fetched_at.is_none() {
        // Not an empty day: nothing is known about it.
        return Err(anyhow!(
            "{}",
            s.error
                .map(|e| format!("calendar unreachable: {e}"))
                .unwrap_or_else(|| "the calendar is still being read".into())
        ));
    }
    let n = now_secs();
    let today = expand::local_date(n, zone);
    let mut shown = vec![];
    for i in 0..days {
        let Some(day) = today.checked_add_days(chrono::Days::new(i as u64)) else {
            break;
        };
        let next = day.succ_opt().unwrap_or(day);
        let read = s.covers(expand::midnight(day, zone), expand::midnight(next, zone));
        shown.push((day, agenda::on_day(&s.events, day, zone), read));
    }
    if json {
        let v: Vec<serde_json::Value> = shown
            .iter()
            .map(|(d, evs, read)| {
                serde_json::json!({ "date": d.to_string(), "events": evs, "read": read })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(0);
    }
    for (i, (day, evs, read)) in shown.iter().enumerate() {
        if i > 0 {
            println!();
        }
        println!("{}", day.format("%a %b %-d"));
        if !read {
            println!("  not read yet");
        } else if evs.is_empty() {
            println!("  nothing");
        }
        for e in evs {
            let when = if e.all_day {
                format!("{:<13}", "all day")
            } else {
                format!(
                    "{} to {}",
                    crate::bar::hhmm(e.start, zone),
                    crate::bar::hhmm(e.end, zone)
                )
            };
            let mark = if !e.all_day && e.running(n) { "*" } else { " " };
            let kind = e
                .kind
                .as_deref()
                .map(|k| format!("  [{}]", links::label(k)))
                .unwrap_or_default();
            let note = match (e.away, e.own && !e.all_day, e.answer.label()) {
                (true, _, _) => "  (away)".to_string(),
                (false, true, _) => "  (own time)".to_string(),
                (false, false, Some(a)) => format!("  ({a})"),
                (false, false, None) => String::new(),
            };
            println!("{mark} {when}  {}{kind}{note}", e.title_or_default());
        }
    }
    println!("\n{}", crate::bar::freshness(&s, n));
    Ok(0)
}

fn status(json: bool) -> Result<i32> {
    let Some(s) = snapshot() else {
        if json {
            println!("null");
        } else {
            println!("The Timetable daemon is not running (`timetable bar` or `timetable daemon` starts it).");
        }
        return Ok(1);
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&s)?);
        return Ok(0);
    }
    let cfg = config();
    let n = now_secs();
    let st = crate::bar::status(&s, &cfg, n);
    println!("{:<10}{}", "state", st.state.as_str());
    println!("{:<10}{}", "calendar", s.source.as_str());
    println!("{:<10}{}", "agenda", crate::bar::freshness(&s, n));
    println!("{:<10}{} events in the window", "events", s.events.len());
    println!("{:<10}{}", "zones", crate::bar::zones_line(&cfg, n));
    if let Some(f) = s.focus.filter(|f| f.running(n)) {
        println!(
            "{:<10}until {}",
            "focus",
            crate::bar::hhmm(f.end, cfg.local_zone())
        );
    }
    match agenda::quiet_now(&s.events, n, s.quiet) {
        Some(agenda::QuietReason::Away(e)) => {
            println!("{:<10}away ({})", "quiet", e.title_or_default());
        }
        Some(agenda::QuietReason::Manual { until: Some(t) }) => {
            println!(
                "{:<10}{}",
                "quiet",
                quiet::format_until(t, n, cfg.local_zone())
            );
        }
        Some(agenda::QuietReason::Manual { until: None }) => {
            println!("{:<10}until turned off", "quiet");
        }
        None => {
            if let Quiet::Override { until } = s.quiet.active(n) {
                if let Some(e) = agenda::active_away(&s.events, n) {
                    println!(
                        "{:<10}overriding {} {}",
                        "quiet",
                        e.title_or_default(),
                        quiet::format_until(until, n, cfg.local_zone())
                    );
                }
            }
        }
    }
    for w in &s.warnings {
        println!("{:<10}{w}", "warning");
    }
    if let Some(e) = &s.config_error {
        println!("\nconfig: {e}");
    }
    Ok(0)
}

/// Doctor's findings: any `Some(false)` fails it.
#[derive(Default)]
struct Doctor {
    failed: bool,
}

impl Doctor {
    fn check(&mut self, ok: Option<bool>, what: &str, detail: &str) {
        self.failed |= ok == Some(false);
        print_check(ok, what, detail);
    }
}

fn print_check(ok: Option<bool>, what: &str, detail: &str) {
    let tag = match ok {
        Some(true) => "ok  ",
        Some(false) => "fail",
        None => "info",
    };
    if detail.is_empty() {
        println!("{tag} {what}");
    } else {
        println!("{tag} {what}: {detail}");
    }
}

fn on_path(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| {
            std::env::split_paths(&p).any(|d| {
                d.join(bin).is_file() || (cfg!(windows) && d.join(format!("{bin}.exe")).is_file())
            })
        })
        .unwrap_or(false)
}

/// The program `join.opener` runs, past any `NAME=value` before it.
fn opener_program(opener: &str) -> Option<String> {
    let line = paths::expand_command(opener);
    line.split_whitespace()
        .find(|w| !(w.contains('=') && !w.starts_with(['/', '.', '-'])))
        .map(|w| w.trim_matches(['"', '\'']).to_string())
}

fn check_opener(d: &mut Doctor, cfg: &Config) {
    let program = opener_program(&cfg.join.opener).unwrap_or_default();
    // A path with quotes or a variable in it is the shell's to resolve.
    if program.contains(['$', '"', '\'', '(']) {
        d.check(None, "join.opener", &format!("{program} (not checked)"));
        return;
    }
    let ok = if program.contains(['/', '\\']) {
        std::path::Path::new(&program).exists()
    } else {
        !program.is_empty() && on_path(&program)
    };
    d.check(
        Some(ok),
        "join.opener",
        &if ok {
            format!("{program} opens Join's links")
        } else {
            format!("`{program}` not found")
        },
    );
}

/// Runs `timetable-board --version`: a board that cannot load its libraries
/// says so here instead of on the first click.
fn check_board(d: &mut Doctor) {
    let local = exe()
        .ok()
        .and_then(|e| e.parent().map(|p| p.join("timetable-board")))
        .filter(|p| p.exists());
    let bin = local.unwrap_or_else(|| "timetable-board".into());
    let out = std::process::Command::new(&bin)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .output();
    let shown = paths::tilde(&bin);
    match out {
        Ok(o) if o.status.success() => {
            let v = String::from_utf8_lossy(&o.stdout).trim().to_string();
            let same = v.ends_with(&format!(" {}", env!("CARGO_PKG_VERSION")));
            d.check(
                Some(same),
                "drawer",
                &if same {
                    shown
                } else {
                    format!("{shown} is {v}, not {}", env!("CARGO_PKG_VERSION"))
                },
            );
        }
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr);
            d.check(
                Some(false),
                "drawer",
                &format!(
                    "{shown} does not start: {}",
                    err.lines().next().unwrap_or("no message")
                ),
            );
        }
        Err(e) => d.check(
            Some(false),
            "drawer",
            &format!("{shown}: {e} (next to timetable or on PATH)"),
        ),
    }
}

fn describe_location(loc: &fetch::Location, src: Source) -> String {
    match (loc, src) {
        (fetch::Location::File(p), _) => format!("file {}", p.display()),
        (fetch::Location::Url(u), Source::Command) => format!(
            "url_command gives an {} address{}",
            if u.starts_with("https://") {
                "https"
            } else {
                "http"
            },
            if u.contains("calendar.google.com") {
                " for Google Calendar"
            } else {
                ""
            }
        ),
        (fetch::Location::Url(_), _) => "url".into(),
    }
}

fn doctor() -> Result<i32> {
    let mut d = Doctor::default();
    let (cfg, err) = Config::load();
    match err {
        Some(e) => {
            d.check(Some(false), "config", &e);
        }
        None if paths::config_file().exists() => {
            d.check(Some(true), "config", &paths::tilde(&paths::config_file()))
        }
        None => d.check(None, "config", "no config file, using defaults"),
    }
    let zone = cfg.local_zone();
    d.check(Some(true), "zone", zone.name());
    match fetch::source(&cfg) {
        Source::None => d.check(
            None,
            "calendar",
            "none configured; the bar is a clock (set [calendar] url_command, url or file)",
        ),
        src => match fetch::locate(&cfg) {
            Ok(loc) => {
                let owner = fetch::owner(&cfg, &loc).is_some();
                let what = describe_location(&loc, src);
                d.check(
                    Some(true),
                    "calendar",
                    &format!(
                        "{what}; declines are matched {}",
                        if owner {
                            "against your address"
                        } else {
                            "against the feed's X-WR-CALNAME, if it is an address"
                        }
                    ),
                );
            }
            Err(e) => {
                d.check(Some(false), "calendar", &format!("{e:#}"));
            }
        },
    }
    for (i, af) in cfg.calendar.away_feeds.iter().enumerate() {
        let label = format!("away feed {}", i + 1);
        let src = fetch::source_of(&af.file, &af.url, &af.url_command);
        if fetch::source(&cfg) == Source::None {
            d.check(
                Some(false),
                &label,
                "not read: [calendar] has no calendar of its own (set url_command, url or file)",
            );
            continue;
        }
        match fetch::locate_feed(&af.file, &af.url, &af.url_command) {
            Ok(loc) => {
                let what = describe_location(&loc, src);
                d.check(
                    Some(true),
                    &label,
                    &format!("{what}; matching {}", af.titles.join(", ")),
                );
            }
            Err(e) => {
                d.check(Some(false), &label, &format!("{e:#}"));
            }
        }
    }
    let alive = timetable_core::transport::daemon_alive();
    if alive {
        let mine = env!("CARGO_PKG_VERSION");
        match running_version() {
            Some(v) if v == mine => d.check(Some(true), "daemon", &format!("running {v}")),
            Some(v) => d.check(
                Some(false),
                "daemon",
                &format!("running {v}, this is {mine}: `timetable restart`"),
            ),
            None => d.check(Some(false), "daemon", "does not answer"),
        }
    } else {
        d.check(
            None,
            "daemon",
            "not running (`timetable bar` or a command starts it)",
        );
    }
    if let Some(s) = alive.then(snapshot).flatten() {
        let n = now_secs();
        if let Some(e) = &s.config_error {
            d.check(Some(false), "daemon config", e);
        }
        // It ticks every couple of seconds.
        let quiet = n - s.ticked_at as i64;
        if quiet > 30 {
            d.check(
                Some(false),
                "clock",
                &format!("stopped {quiet} s ago: `timetable restart`"),
            );
        }
        let slow = s.fetching_since.map_or(0, |t| n - t as i64);
        if slow > cfg.calendar.timeout as i64 + 60 {
            d.check(
                Some(false),
                "reading",
                &format!("one read has taken {slow} s: `timetable restart`"),
            );
        }
        for w in &s.warnings {
            d.check(None, "calendar", w);
        }
        let ok = s.source == Source::None
            || (s.fetched_at.is_some() && s.error.is_none() && !crate::bar::stale(&s, &cfg, n));
        d.check(
            Some(ok),
            "agenda",
            &format!(
                "{} ({} events in the window)",
                crate::bar::freshness(&s, n),
                s.events.len()
            ),
        );
        if s.reads + s.unchanged > 0 {
            d.check(
                None,
                "reads",
                &format!(
                    "{} since the daemon started, {} answered \"not modified\"",
                    s.reads + s.unchanged,
                    s.unchanged
                ),
            );
        }
    }
    if cfg!(target_os = "linux") {
        match bar_anchor::compositor() {
            Some(name) => d.check(
                Some(true),
                "compositor IPC",
                &format!(
                    "{name}: the drawer opens from the clicked clock; Join switches workspace"
                ),
            ),
            None => d.check(
                None,
                "compositor IPC",
                "not found; the drawer opens centered",
            ),
        }
        let dbus_has_owner = {
            #[cfg(target_os = "linux")]
            {
                zbus::block_on(
                    zbus::connection::Builder::session()
                        .method_timeout(std::time::Duration::from_secs(2))
                        .build(),
                )
                .ok()
                .map(|conn| {
                    let owned = zbus::block_on(conn.call_method(
                        Some("org.freedesktop.DBus"),
                        "/org/freedesktop/DBus",
                        Some("org.freedesktop.DBus"),
                        "NameHasOwner",
                        &("org.freedesktop.Notifications",),
                    ))
                    .ok()
                    .and_then(|reply| reply.body().deserialize::<bool>().ok())
                    .unwrap_or(false);
                    if owned {
                        return true;
                    }
                    zbus::block_on(conn.call_method(
                        Some("org.freedesktop.DBus"),
                        "/org/freedesktop/DBus",
                        Some("org.freedesktop.DBus"),
                        "ListActivatableNames",
                        &(),
                    ))
                    .ok()
                    .and_then(|reply| reply.body().deserialize::<Vec<String>>().ok())
                    .is_some_and(|names| names.iter().any(|n| n == "org.freedesktop.Notifications"))
                })
                .unwrap_or(false)
            }
            #[cfg(not(target_os = "linux"))]
            {
                std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some()
            }
        };
        let has_notify_send = on_path("notify-send");
        d.check(
            Some(dbus_has_owner || has_notify_send),
            "notifications",
            if dbus_has_owner {
                "D-Bus org.freedesktop.Notifications (reminders and focus blocks)"
            } else if has_notify_send {
                "notify-send fallback (no org.freedesktop.Notifications owner answered)"
            } else {
                "no org.freedesktop.Notifications owner or notify-send; no notifications"
            },
        );
        check_opener(&mut d, &cfg);
        match timetable_core::waybar::config_path() {
            // A waybar config left behind says nothing about Gantry.
            _ if gantry_running() => d.check(
                Some(true),
                "bar",
                "Gantry is running; `gantry doctor` says which lamps it has",
            ),
            Some(p) => {
                let text = std::fs::read_to_string(&p).unwrap_or_default();
                let has = text.contains("timetable bar");
                d.check(
                    Some(has),
                    "waybar config",
                    &format!(
                        "{}: {}",
                        paths::tilde(&p),
                        if has {
                            "has `timetable bar`"
                        } else {
                            "no module runs `timetable bar`"
                        }
                    ),
                );
            }
            None => d.check(None, "bar", "no Gantry running and no waybar config found"),
        }
        check_board(&mut d);
    } else {
        desktop_checks(&mut d, &cfg);
    }
    Ok(if d.failed { 1 } else { 0 })
}

/// Windows and macOS: what stands in for the Linux desktop pieces.
fn desktop_checks(d: &mut Doctor, cfg: &Config) {
    if cfg!(target_os = "macos") {
        let ok = on_path("osascript");
        d.check(
            Some(ok),
            "osascript",
            if ok {
                "reminders and the end of a focus block (no Join button)"
            } else {
                "not on PATH; no notifications"
            },
        );
    } else {
        d.check(
            Some(true),
            "notifications",
            "Windows toasts for reminders and the end of a focus block (no Join button)",
        );
    }
    check_opener(d, cfg);
    d.check(
        None,
        "drawer",
        "not on this platform yet (it is a Linux layer-shell panel); `timetable agenda` shows the day",
    );
    d.check(
        None,
        "waybar",
        "not on this platform; `timetable bar` still prints the bar line as JSON",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn unknown_flags_are_refused() {
        let p = |a: &[&str]| Args::parse("join", &args(a), &["--dry-run"], &["--key", "--days"]);
        assert!(p(&["--dryrun"]).is_err());
        assert!(p(&["now"]).is_err());
        assert!(p(&["--dry-run=yes"]).is_err());
        assert!(p(&["--key"]).is_err());
        let a = p(&["--dry-run", "--key", "a@1"]).unwrap();
        assert!(a.flag("--dry-run"));
        assert_eq!(a.value("--key"), Some("a@1"));
        assert_eq!(p(&["--days=3"]).unwrap().value("--days"), Some("3"));
        assert_eq!(p(&[]).unwrap(), Args::default());
    }

    #[test]
    fn help_never_runs_the_command() {
        for cmd in [
            "join", "calendar", "daemon", "bar", "restart", "refresh", "quiet",
        ] {
            assert_eq!(run(&args(&[cmd, "--help"])).unwrap(), 0);
            assert_eq!(run(&args(&[cmd, "-h"])).unwrap(), 0);
            assert!(run(&args(&[cmd, "--nonsense"])).is_err());
        }
    }

    #[test]
    fn quiet_arg_parsing() {
        let z = chrono_tz::America::Chicago;
        let now = timetable_core::expand::local_instant(
            chrono::NaiveDateTime::parse_from_str("2026-12-21 10:00", "%Y-%m-%d %H:%M").unwrap(),
            z,
        );
        assert_eq!(parse_quiet_args(&[], now, z).unwrap(), QuietCmd::Status);
        assert_eq!(
            parse_quiet_args(&args(&["status"]), now, z).unwrap(),
            QuietCmd::Status
        );
        assert_eq!(
            parse_quiet_args(&args(&["off"]), now, z).unwrap(),
            QuietCmd::Set {
                action: QuietAction::Off,
                until: None
            }
        );
        assert_eq!(
            parse_quiet_args(&args(&["auto"]), now, z).unwrap(),
            QuietCmd::Set {
                action: QuietAction::Auto,
                until: None
            }
        );
        assert_eq!(
            parse_quiet_args(&args(&["--for", "2h"]), now, z).unwrap(),
            QuietCmd::Set {
                action: QuietAction::On,
                until: Some(now + 7200)
            }
        );
        assert_eq!(
            parse_quiet_args(&args(&["on", "--until", "2027-01-04"]), now, z).unwrap(),
            QuietCmd::Set {
                action: QuietAction::On,
                until: Some(quiet::parse_until("2027-01-04", now, z).unwrap())
            }
        );
        assert!(parse_quiet_args(&args(&["--for", "2h", "--until", "tomorrow"]), now, z).is_err());
        assert!(parse_quiet_args(&args(&["off", "--for", "2h"]), now, z).is_err());
        assert!(parse_quiet_args(&args(&["status", "--for", "2h"]), now, z).is_err());
        assert!(parse_quiet_args(&args(&["bogus"]), now, z).is_err());
    }

    #[test]
    fn the_opener_is_the_program_that_runs() {
        let p = |o: &str| opener_program(o).unwrap_or_default();
        assert_eq!(p("xdg-open"), "xdg-open");
        assert_eq!(
            p("google-chrome-stable --profile-directory=\"Profile 1\""),
            "google-chrome-stable"
        );
        assert_eq!(p("BROWSER=x firefox --new-tab"), "firefox");
        assert_eq!(p(""), "");
    }
}
