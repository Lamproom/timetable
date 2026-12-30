//! Where Timetable keeps things. Every location can be moved with an
//! environment variable, which tests and development builds use to stay away
//! from an installed copy.

use std::path::PathBuf;

pub fn home() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var)
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Expands a leading `~`.
pub fn expand(s: &str) -> PathBuf {
    let s = s.trim();
    if s == "~" {
        home()
    } else if let Some(rest) = s
        .strip_prefix("~/")
        .or_else(|| s.strip_prefix("~\\").filter(|_| cfg!(windows)))
    {
        home().join(rest)
    } else {
        PathBuf::from(s)
    }
}

/// A command line with a leading `~/` expanded, for `sh -c` (or `cmd /C`).
pub fn expand_command(c: &str) -> String {
    let c = c.trim();
    match c.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", home().display()),
        None => c.to_string(),
    }
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn xdg_config() -> PathBuf {
    env_dir("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config"))
}

pub fn config_dir() -> PathBuf {
    if let Some(d) = env_dir("TIMETABLE_CONFIG_DIR") {
        return d;
    }
    if cfg!(windows) {
        return env_dir("APPDATA")
            .unwrap_or_else(|| home().join("AppData/Roaming"))
            .join("timetable");
    }
    // XDG layout on macOS too: it is where developers keep dot-files.
    xdg_config().join("timetable")
}

/// Windows keeps state, cache and the run files under `%LOCALAPPDATA%`.
#[cfg(windows)]
fn local_app_data() -> PathBuf {
    env_dir("LOCALAPPDATA")
        .unwrap_or_else(|| home().join("AppData/Local"))
        .join("timetable")
}

/// Logs, the running focus block and the reminders already sent.
pub fn state_dir() -> PathBuf {
    if let Some(d) = env_dir("TIMETABLE_STATE_DIR") {
        return d;
    }
    #[cfg(windows)]
    return local_app_data().join("state");
    #[cfg(not(windows))]
    env_dir("XDG_STATE_HOME")
        .unwrap_or_else(|| home().join(".local/state"))
        .join("timetable")
}

/// The last good agenda, so a restart shows events before the first fetch.
pub fn cache_dir() -> PathBuf {
    if let Some(d) = env_dir("TIMETABLE_CACHE_DIR") {
        return d;
    }
    #[cfg(windows)]
    return local_app_data().join("cache");
    #[cfg(not(windows))]
    env_dir("XDG_CACHE_HOME")
        .unwrap_or_else(|| home().join(".cache"))
        .join("timetable")
}

/// Per-user directory for the socket, shared by the daemon, bar module and
/// drawer.
pub fn runtime_dir() -> PathBuf {
    if let Some(d) = env_dir("TIMETABLE_RUNTIME_DIR") {
        return d;
    }
    #[cfg(unix)]
    {
        if let Some(d) = env_dir("XDG_RUNTIME_DIR") {
            return d.join("timetable");
        }
        let base = env_dir("TMPDIR").unwrap_or_else(|| PathBuf::from("/tmp"));
        base.join(format!("timetable-{}", unsafe { libc::getuid() }))
    }
    #[cfg(windows)]
    {
        local_app_data().join("run")
    }
}

/// Where clients find the daemon: a Unix socket, or on Windows a file
/// holding the localhost port and the token (see `transport`).
pub fn socket_path() -> PathBuf {
    if cfg!(windows) {
        runtime_dir().join("timetable.port")
    } else {
        runtime_dir().join("timetable.sock")
    }
}

/// Held (flock, or an unshared open on Windows) by the running daemon, so two daemons started at once by
/// the two bars (one per monitor) cannot both bind the socket.
pub fn lock_path() -> PathBuf {
    runtime_dir().join("daemon.lock")
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.toml")
}

/// The user's stylesheet for the drawer, loaded over bar-anchor's look.
pub fn style_file() -> PathBuf {
    config_dir().join("style.css")
}

/// The running focus block survives a daemon restart here.
pub fn focus_file() -> PathBuf {
    state_dir().join("focus.json")
}

/// Reminders already sent, so a restart does not send them twice.
pub fn reminded_file() -> PathBuf {
    state_dir().join("reminded.json")
}

/// Manual quiet state or away override survives a daemon restart here.
pub fn quiet_file() -> PathBuf {
    state_dir().join("quiet.json")
}

/// The drawer's day view (`strip` or `timeline`), as last toggled.
pub fn view_file() -> PathBuf {
    state_dir().join("view")
}

/// The expanded agenda from the last good fetch (never the address).
pub fn agenda_cache() -> PathBuf {
    cache_dir().join("agenda.json")
}

pub fn board_log() -> PathBuf {
    state_dir().join("board.log")
}

pub fn daemon_log() -> PathBuf {
    state_dir().join("daemon.log")
}

/// Rotate the daemon log when it grows past this size.
pub const MAX_LOG_BYTES: u64 = 512 * 1024;

/// Rotates `path` to `<path>.old` (truncating as a fallback) when it exceeds
/// `max_bytes`.
pub fn rotate_log(path: &std::path::Path, max_bytes: u64) {
    if !std::fs::metadata(path).is_ok_and(|m| m.len() > max_bytes) {
        return;
    }
    let mut old = path.as_os_str().to_os_string();
    old.push(".old");
    let old = std::path::PathBuf::from(old);
    #[cfg(windows)]
    let _ = std::fs::remove_file(&old);
    if std::fs::rename(path, &old).is_err() {
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path);
    }
}

/// Opens a log to append to, readable by the user only.
pub fn open_log(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let f = opts.open(path)?;
    // One made before this was so.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    Ok(f)
}

/// The meetings Join opened, so a restart does not call for them again.
pub fn joined_file() -> PathBuf {
    state_dir().join("joined.json")
}

/// Waybar's config directory.
pub fn waybar_dir() -> PathBuf {
    xdg_config().join("waybar")
}

/// Whether a program of this name is on `PATH` and can be run.
pub fn on_path(name: &str) -> bool {
    #[cfg(unix)]
    let runs = |p: PathBuf| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    #[cfg(not(unix))]
    let runs = |p: PathBuf| p.is_file();
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path)
            .any(|d| runs(d.join(name)) || (cfg!(windows) && runs(d.join(format!("{name}.exe")))))
    })
}

/// Shows a path under the home directory as `~/...`.
pub fn tilde(p: &std::path::Path) -> String {
    let home = home();
    match p.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        Err(_) => p.display().to_string(),
    }
}

/// Writes a file only the user can read, through a temporary file so a
/// reader never sees half of it.
pub fn write_private(path: &std::path::Path, body: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut f = opts.open(&tmp)?;
    f.write_all(body)?;
    f.sync_all().ok();
    std::fs::rename(&tmp, path)
}
