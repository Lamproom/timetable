//! The daemon's local socket. A Unix socket only the user can open on Linux
//! and macOS; on Windows a localhost TCP port guarded by a random token,
//! both written to a file in the user's own profile (`paths::socket_path`).

use anyhow::{anyhow, Context, Result};
use std::path::Path;
use std::time::Duration;

#[cfg(unix)]
pub type Stream = std::os::unix::net::UnixStream;
#[cfg(windows)]
pub type Stream = std::net::TcpStream;

#[cfg(unix)]
pub fn connect_to(path: &Path, timeout: Option<Duration>) -> Result<Stream> {
    let s = Stream::connect(path).with_context(|| format!("cannot reach {}", path.display()))?;
    s.set_read_timeout(timeout)?;
    s.set_write_timeout(timeout)?;
    Ok(s)
}

/// Reads the port and token the daemon wrote, connects and sends the token
/// as the first line.
#[cfg(windows)]
pub fn connect_to(path: &Path, timeout: Option<Duration>) -> Result<Stream> {
    use std::io::Write;
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("cannot reach {}", path.display()))?;
    let mut it = text.split_whitespace();
    let port: u16 = it
        .next()
        .and_then(|p| p.parse().ok())
        .ok_or_else(|| anyhow!("bad {}", path.display()))?;
    let token = it.next().unwrap_or_default();
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = match timeout {
        Some(t) => Stream::connect_timeout(&addr, t),
        None => Stream::connect(addr),
    }
    .with_context(|| format!("cannot reach {}", path.display()))?;
    s.set_read_timeout(timeout)?;
    s.set_write_timeout(timeout)?;
    s.write_all(format!("AUTH {token}\n").as_bytes())?;
    Ok(s)
}

/// Connects to the Timetable daemon.
pub fn connect() -> Result<Stream> {
    let path = crate::paths::socket_path();
    connect_to(&path, None).map_err(|_| {
        anyhow!(
            "cannot reach the Timetable daemon at {} (start it with `timetable daemon`)",
            path.display()
        )
    })
}

pub fn daemon_alive() -> bool {
    connect().is_ok()
}

/// Which file the socket is. When it changes (the runtime directory was
/// cleaned, another daemon bound its own) nothing can reach the daemon that
/// bound the old one. `None` where that cannot be told.
pub fn socket_identity() -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(crate::paths::socket_path()).ok()?;
        Some((m.dev(), m.ino()))
    }
    #[cfg(windows)]
    None
}

pub struct Listener {
    #[cfg(unix)]
    inner: std::os::unix::net::UnixListener,
    #[cfg(windows)]
    inner: std::net::TcpListener,
    #[cfg(windows)]
    token: std::sync::Arc<str>,
    /// Held for the daemon's lifetime; the system drops the lock if it dies.
    _lock: std::fs::File,
}

/// A client that has connected but not yet shown it may talk to the
/// daemon. [`Incoming::authorize`] runs on the client's own thread, so a
/// slow or silent client never holds up `accept`.
pub struct Incoming {
    stream: Stream,
    #[cfg(windows)]
    token: std::sync::Arc<str>,
}

impl Listener {
    pub fn bind() -> Result<Listener> {
        let dir = crate::paths::runtime_dir();
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        let path = crate::paths::socket_path();
        let lock = lock(&path)?;
        let _ = std::fs::remove_file(&path);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let inner = std::os::unix::net::UnixListener::bind(&path)
                .with_context(|| format!("binding {}", path.display()))?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            Ok(Listener { inner, _lock: lock })
        }
        #[cfg(windows)]
        {
            let inner = std::net::TcpListener::bind(("127.0.0.1", 0))
                .context("binding a localhost port")?;
            let port = inner.local_addr()?.port();
            let token: std::sync::Arc<str> = random_token().into();
            crate::paths::write_private(&path, format!("{port} {token}\n").as_bytes())?;
            Ok(Listener {
                inner,
                token,
                _lock: lock,
            })
        }
    }

    pub fn accept(&self) -> std::io::Result<Incoming> {
        let (stream, _) = self.inner.accept()?;
        Ok(Incoming {
            stream,
            #[cfg(windows)]
            token: self.token.clone(),
        })
    }
}

impl Incoming {
    /// The stream, once the client is allowed in. On Unix the socket's file
    /// mode already decided; on Windows the first line must carry the token.
    pub fn authorize(self) -> Option<Stream> {
        #[cfg(unix)]
        {
            Some(self.stream)
        }
        #[cfg(windows)]
        {
            use std::io::Read;
            let mut s = self.stream;
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            // Byte by byte, so nothing after the token is read away from
            // the request reader.
            let mut line = Vec::new();
            let mut b = [0u8; 1];
            while line.len() < 256 {
                // For the whole line, however slowly it drips in.
                let left = deadline.checked_duration_since(std::time::Instant::now())?;
                s.set_read_timeout(Some(left.max(Duration::from_millis(1))))
                    .ok()?;
                if s.read(&mut b).ok()? == 0 {
                    return None;
                }
                if b[0] == b'\n' {
                    break;
                }
                line.push(b[0]);
            }
            let ok = std::str::from_utf8(&line)
                .ok()
                .and_then(|l| l.trim_end().strip_prefix("AUTH "))
                .is_some_and(|t| t == &*self.token);
            s.set_read_timeout(None).ok()?;
            ok.then_some(s)
        }
    }
}

/// Another daemon holds the lock.
#[derive(Debug)]
pub struct AlreadyRunning(String);

impl std::fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "a Timetable daemon is already running ({})", self.0)
    }
}

impl std::error::Error for AlreadyRunning {}

/// The exit status of a daemon that is not needed: another one runs, or
/// nothing uses this one (EX_TEMPFAIL).
/// `packaging/systemd/timetable.service` names it in
/// `RestartPreventExitStatus`.
pub const ALREADY_RUNNING: i32 = 75;

/// Two daemons started at once (one per bar) must not both bind: the second
/// would take the first one's socket. Only a lock someone holds means one
/// runs; a file system that cannot lock is an error of its own, or the
/// service would take it for a daemon and never try again.
#[cfg(unix)]
fn lock(path: &Path) -> Result<std::fs::File> {
    let at = crate::paths::lock_path();
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&at)
        .with_context(|| format!("opening {}", at.display()))?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err(AlreadyRunning(path.display().to_string()).into())
        }
        Err(std::fs::TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking {}", at.display()))
        }
    }
}

/// Windows: an open with no sharing fails while another daemon holds it.
#[cfg(windows)]
fn lock(path: &Path) -> Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let at = crate::paths::lock_path();
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .share_mode(0)
        .open(&at)
        .map_err(|e| match e.raw_os_error() {
            Some(ERROR_SHARING_VIOLATION) => AlreadyRunning(path.display().to_string()).into(),
            _ => anyhow::Error::new(e).context(format!("opening {}", at.display())),
        })
}

#[cfg(windows)]
fn random_token() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    for i in 0..4u64 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(i ^ std::process::id() as u64);
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        );
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}
