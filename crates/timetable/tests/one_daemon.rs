//! The real daemon, twice in one runtime directory: only one stays, however
//! the one before it ended.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};
use timetable_core::transport::ALREADY_RUNNING;

/// Ends its daemon, a failed test's too.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(dir: &Path) -> Daemon {
    let mut c = Command::new(env!("CARGO_BIN_EXE_timetable"));
    c.arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (var, sub) in [
        ("TIMETABLE_RUNTIME_DIR", "run"),
        ("TIMETABLE_STATE_DIR", "state"),
        ("TIMETABLE_CACHE_DIR", "cache"),
        ("TIMETABLE_CONFIG_DIR", "config"),
    ] {
        c.env(var, dir.join(sub));
    }
    Daemon(c.spawn().expect("start the daemon"))
}

fn within<T>(mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        match f() {
            None if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            got => return got,
        }
    }
}

fn answers(dir: &Path) -> Option<()> {
    std::os::unix::net::UnixStream::connect(dir.join("run/timetable.sock"))
        .ok()
        .map(|_| ())
}

fn exit(d: &mut Daemon) -> Option<ExitStatus> {
    within(|| d.0.try_wait().unwrap())
}

#[test]
fn a_runtime_directory_has_one_daemon() {
    let dir: PathBuf = std::env::temp_dir().join(format!("tt-one-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut first = start(&dir);
    within(|| answers(&dir)).expect("the first one answers");

    // Several at once, as after a restart with two bars. None stays, and the
    // first one's socket is still the first one's.
    let mut more: Vec<Daemon> = (0..4).map(|_| start(&dir)).collect();
    for d in &mut more {
        let s = exit(d).expect("a second daemon stays");
        assert_eq!(s.code(), Some(ALREADY_RUNNING));
    }
    assert!(first.0.try_wait().unwrap().is_none());
    answers(&dir).expect("the first one still answers");

    // Killed, it leaves its lock file and its socket behind. Neither holds
    // up the next one.
    first.0.kill().unwrap();
    exit(&mut first).unwrap();
    let mut next = start(&dir);
    within(|| answers(&dir)).expect("the next one answers");
    assert!(next.0.try_wait().unwrap().is_none());
    drop(next);
    let _ = std::fs::remove_dir_all(&dir);
}
