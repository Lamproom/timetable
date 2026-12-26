//! Reading the calendar: from a file, from an address in the config, or
//! from an address a command prints (`broker get TIMETABLE_ICAL_URL`).
//!
//! The address of a Google calendar's secret iCal feed is a password: it
//! is kept in memory only, never logged, cached or put in an error message.
//! [`redact`] scrubs it from anything that might carry it.

use crate::config::Config;
use crate::model::Source;
use crate::text::hide_addresses;
use anyhow::{anyhow, Result};
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The largest feed read. Google's carries years of history; 11 MB is a
/// busy work calendar.
pub const MAX_BYTES: u64 = 96 * 1024 * 1024;

pub fn source_of(file: &str, url: &str, url_command: &str) -> Source {
    if !file.trim().is_empty() {
        Source::File
    } else if !url.trim().is_empty() {
        Source::Url
    } else if !url_command.trim().is_empty() {
        Source::Command
    } else {
        Source::None
    }
}

pub fn source(cfg: &Config) -> Source {
    let c = &cfg.calendar;
    source_of(&c.file, &c.url, &c.url_command)
}

/// Where the feed is, once the command has run.
#[derive(Clone, PartialEq)]
pub enum Location {
    File(std::path::PathBuf),
    Url(String),
}

// Never print the address, even in a debug dump.
impl std::fmt::Debug for Location {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Location::File(p) => write!(f, "File({})", p.display()),
            Location::Url(_) => write!(f, "Url(<hidden>)"),
        }
    }
}

/// `webcal://` is `https://`.
pub fn normalize(url: &str) -> Result<String> {
    let u = url.trim();
    let u = match u.strip_prefix("webcal://") {
        Some(rest) => format!("https://{rest}"),
        None => u.to_string(),
    };
    if u.starts_with("https://") || u.starts_with("http://") {
        Ok(u)
    } else {
        Err(anyhow!("the calendar address is not an http(s) address"))
    }
}

/// The longest `url_command` may take.
const COMMAND_TIME: Duration = Duration::from_secs(20);

/// The most of a command's output that is kept. An address is one line.
const COMMAND_OUTPUT: usize = 64 * 1024;

/// Collects a pipe on a thread of its own, so a command that fills it never
/// waits on us. Whatever came before the pipe closed is in the buffer; the
/// rest is read and dropped. A background child may hold the pipe open long
/// after the command is done, and the thread stays until it lets go.
fn drain(pipe: Option<impl Read + Send + 'static>) -> (Arc<Mutex<Vec<u8>>>, Arc<()>) {
    let buf = Arc::new(Mutex::new(vec![]));
    let alive = Arc::new(());
    if let Some(mut p) = pipe {
        let (buf, alive) = (buf.clone(), alive.clone());
        std::thread::spawn(move || {
            let _alive = alive;
            let mut chunk = [0u8; 4096];
            while let Ok(n) = p.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                let mut b = buf.lock().unwrap_or_else(|e| e.into_inner());
                let room = COMMAND_OUTPUT.saturating_sub(b.len());
                b.extend(&chunk[..n.min(room)]);
            }
        });
    }
    (buf, alive)
}

/// Runs `url_command` with `sh -c` (`cmd /C` on Windows) and reads the
/// address from the first non-empty line it prints. At most 20 seconds,
/// whatever it starts and however much it prints.
pub fn run_url_command(cmd: &str) -> Result<String> {
    run_command(cmd, COMMAND_TIME)
}

fn run_command(cmd: &str, limit: Duration) -> Result<String> {
    let mut c = crate::sys::shell(cmd);
    crate::sys::own_group(&mut c);
    let mut child = c
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| anyhow!("cannot run calendar.url_command: {e}"))?;
    let (out, out_open) = drain(child.stdout.take());
    let (err, err_open) = drain(child.stderr.take());
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if Instant::now() > deadline {
            crate::sys::kill_group(&mut child);
            return Err(anyhow!(
                "calendar.url_command took longer than {} seconds",
                limit.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // What it printed may still be in the pipes.
    let settled = deadline.min(Instant::now() + Duration::from_millis(500));
    while Instant::now() < settled
        && (Arc::strong_count(&out_open) > 1 || Arc::strong_count(&err_open) > 1)
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    let text = |b: &Mutex<Vec<u8>>| {
        String::from_utf8_lossy(&b.lock().unwrap_or_else(|e| e.into_inner())).into_owned()
    };
    if !status.success() {
        let err = redact(&hide_addresses(&text(&err)), "");
        let first: String = err
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("")
            .chars()
            .take(160)
            .collect();
        return Err(anyhow!(
            "calendar.url_command failed ({status}){}",
            if first.is_empty() {
                String::new()
            } else {
                format!(": {first}")
            }
        ));
    }
    let out = text(&out);
    let line = out
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or_else(|| anyhow!("calendar.url_command printed nothing"))?;
    normalize(line)
}

/// Finds a feed from its configured file, address, or command.
pub fn locate_feed(file: &str, url: &str, url_command: &str) -> Result<Location> {
    match source_of(file, url, url_command) {
        Source::File => Ok(Location::File(crate::paths::expand(file))),
        Source::Url => Ok(Location::Url(normalize(url)?)),
        Source::Command => Ok(Location::Url(run_url_command(url_command)?)),
        Source::None => Err(anyhow!("no calendar is configured")),
    }
}

/// Finds the feed: a file, the configured address, or the command's.
pub fn locate(cfg: &Config) -> Result<Location> {
    let c = &cfg.calendar;
    locate_feed(&c.file, &c.url, &c.url_command)
}

/// Percent-decodes.
pub(crate) fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The calendar id in a Google secret address, which for a primary
/// calendar is the owner's address:
/// `https://calendar.google.com/calendar/ical/<id>/private-<key>/basic.ics`.
pub fn owner_from_url(url: &str) -> Option<String> {
    let i = url.find("/ical/")?;
    let rest = &url[i + 6..];
    let j = rest.find("/private-").or_else(|| rest.find("/public/"))?;
    let id = decode(&rest[..j]).trim().to_ascii_lowercase();
    (id.contains('@')).then_some(id)
}

/// Removes the address, and the secret part of a Google address, from a
/// message.
pub fn redact(msg: &str, url: &str) -> String {
    let mut m = msg.to_string();
    let url = url.trim();
    if url.len() > 8 {
        m = m.replace(url, "<calendar address>");
    }
    // Any "private-<key>" left over, whatever the address looked like.
    let mut out = String::with_capacity(m.len());
    let mut rest = m.as_str();
    while let Some(i) = rest.find("private-") {
        out.push_str(&rest[..i]);
        out.push_str("private-<hidden>");
        let after = &rest[i + "private-".len()..];
        let end = after
            .find(|c: char| c == '/' || c.is_whitespace() || c == '"' || c == '\'')
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    m = out;
    m
}

/// Why a fetch failed, with nothing secret in it. `auth` says whether the
/// address itself may be stale (so the command should run again).
#[derive(Debug, Clone, PartialEq)]
pub struct FetchError {
    pub message: String,
    pub auth: bool,
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Conditional GET validators remembered per feed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Validators {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// Result of reading a calendar feed with optional conditional GET headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    Modified {
        text: String,
        validators: Validators,
    },
    NotModified {
        validators: Validators,
    },
}

fn build_agent(timeout: Duration) -> ureq::Agent {
    let builder = ureq::Agent::config_builder();
    #[cfg(target_os = "macos")]
    let builder = builder.tls_config(
        ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build(),
    );
    builder
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .user_agent(concat!("timetable/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn header_str(resp: &ureq::http::Response<ureq::Body>, name: &str) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Reusable HTTP client keeping one `ureq::Agent` across fetches.
pub struct Client {
    agent: ureq::Agent,
    timeout: Duration,
}

impl Client {
    pub fn new(timeout: Duration) -> Client {
        Client {
            agent: build_agent(timeout),
            timeout,
        }
    }

    fn agent_for(&mut self, timeout: Duration) -> &ureq::Agent {
        if self.timeout != timeout {
            self.agent = build_agent(timeout);
            self.timeout = timeout;
        }
        &self.agent
    }

    /// Downloads a feed, sending `If-None-Match` / `If-Modified-Since` when
    /// `validators` are provided.
    pub fn download(
        &mut self,
        url: &str,
        timeout: Duration,
        validators: Option<&Validators>,
    ) -> std::result::Result<Fetched, FetchError> {
        let agent = self.agent_for(timeout);
        let fail = |message: String, auth: bool| FetchError { message, auth };
        let mut req = agent.get(url);
        if let Some(v) = validators {
            if let Some(etag) = v.etag.as_deref().filter(|s| !s.is_empty()) {
                req = req.header("If-None-Match", etag);
            }
            if let Some(lm) = v.last_modified.as_deref().filter(|s| !s.is_empty()) {
                req = req.header("If-Modified-Since", lm);
            }
        }
        let mut resp = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::Timeout(_)) => {
                return Err(fail(
                    format!("no answer within {} s", timeout.as_secs()),
                    false,
                ))
            }
            Err(e) => return Err(fail(redact(&e.to_string(), url), false)),
        };
        let code = resp.status().as_u16();
        if code == 304 {
            let next = Validators {
                etag: header_str(&resp, "etag").or_else(|| validators.and_then(|v| v.etag.clone())),
                last_modified: header_str(&resp, "last-modified")
                    .or_else(|| validators.and_then(|v| v.last_modified.clone())),
            };
            return Ok(Fetched::NotModified { validators: next });
        }
        if !(200..300).contains(&code) {
            return Err(fail(
                format!("the calendar answered HTTP {code}"),
                matches!(code, 401 | 403 | 404 | 410),
            ));
        }
        let next = Validators {
            etag: header_str(&resp, "etag"),
            last_modified: header_str(&resp, "last-modified"),
        };
        let body = resp.body_mut().with_config().limit(MAX_BYTES).reader();
        let bytes = capped(body).map_err(|e| {
            let timed_out = e.kind() == std::io::ErrorKind::TimedOut
                || matches!(
                    e.get_ref().and_then(|i| i.downcast_ref::<ureq::Error>()),
                    Some(ureq::Error::Timeout(_))
                );
            if timed_out {
                fail(format!("no answer within {} s", timeout.as_secs()), false)
            } else {
                fail(redact(&e.to_string(), url), false)
            }
        })?;
        let text = crate::ical::decode(bytes).map_err(|e| fail(e, false))?;
        Ok(Fetched::Modified {
            text,
            validators: next,
        })
    }

    /// Reads a feed from wherever it is: the whole calendar, `NotModified`, or
    /// why not.
    pub fn read(
        &mut self,
        loc: &Location,
        timeout: Duration,
        validators: Option<&Validators>,
    ) -> std::result::Result<Fetched, FetchError> {
        match loc {
            Location::File(p) => std::fs::File::open(p)
                .and_then(capped)
                .map_err(|e| e.to_string())
                .and_then(crate::ical::decode)
                .map(|text| Fetched::Modified {
                    text,
                    validators: Validators::default(),
                })
                .map_err(|e| FetchError {
                    message: hide_addresses(&format!("{}: {e}", p.display())),
                    auth: false,
                }),
            Location::Url(u) => self.download(u, timeout, validators),
        }
    }
}

/// Downloads a feed.
pub fn download(url: &str, timeout: Duration) -> std::result::Result<String, FetchError> {
    match Client::new(timeout).download(url, timeout, None)? {
        Fetched::Modified { text, .. } => Ok(text),
        Fetched::NotModified { .. } => Err(FetchError {
            message: "the calendar answered HTTP 304".into(),
            auth: false,
        }),
    }
}

/// Reads at most [`MAX_BYTES`], counted after decompression: a small gzip
/// can unpack to a lot.
fn capped(r: impl Read) -> std::io::Result<Vec<u8>> {
    let mut out = vec![];
    r.take(MAX_BYTES + 1).read_to_end(&mut out)?;
    if out.len() as u64 > MAX_BYTES {
        return Err(std::io::Error::other(format!(
            "the calendar is over {} MB",
            MAX_BYTES / (1024 * 1024)
        )));
    }
    Ok(out)
}

/// Reads a feed from wherever it is: the whole calendar, or why not.
pub fn read(loc: &Location, timeout: Duration) -> std::result::Result<String, FetchError> {
    match Client::new(timeout).read(loc, timeout, None)? {
        Fetched::Modified { text, .. } => Ok(text),
        Fetched::NotModified { .. } => Err(FetchError {
            message: "the calendar answered HTTP 304".into(),
            auth: false,
        }),
    }
}

/// The owner to match declines against: the config, else the address.
pub fn owner(cfg: &Config, loc: &Location) -> Option<String> {
    let o = cfg.calendar.owner.trim();
    if !o.is_empty() {
        return Some(o.to_ascii_lowercase());
    }
    match loc {
        Location::Url(u) => owner_from_url(u),
        Location::File(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOGLE: &str =
        "https://calendar.google.com/calendar/ical/jane.doe%40example.com/private-0123456789abcdef0123456789abcdef/basic.ics";

    #[test]
    fn owner_comes_from_the_address() {
        assert_eq!(
            owner_from_url(GOOGLE).as_deref(),
            Some("jane.doe@example.com")
        );
        assert_eq!(owner_from_url("https://example.com/cal.ics"), None);
        // A shared calendar's id is not an address.
        assert_eq!(
            owner_from_url("https://calendar.google.com/calendar/ical/c_abc123%40group.calendar.google.com/private-x/basic.ics").as_deref(),
            Some("c_abc123@group.calendar.google.com")
        );
    }

    #[test]
    fn the_address_never_survives_redaction() {
        let m = format!("io error connecting to {GOOGLE}: refused");
        let r = redact(&m, GOOGLE);
        assert!(!r.contains("0123456789abcdef"), "{r}");
        assert!(r.contains("<calendar address>"));
        let other =
            "https://calendar.google.com/calendar/ical/x/private-deadbeef00/basic.ics failed";
        let r = redact(other, GOOGLE);
        assert!(!r.contains("deadbeef00"), "{r}");
        assert!(r.contains("private-<hidden>"));
    }

    #[test]
    fn addresses() {
        assert_eq!(
            normalize("webcal://example.com/a.ics").unwrap(),
            "https://example.com/a.ics"
        );
        assert!(normalize("ftp://x").is_err());
        assert_eq!(
            format!("{:?}", Location::Url(GOOGLE.into())),
            "Url(<hidden>)"
        );
    }

    #[test]
    fn sources() {
        let mut c = Config::default();
        assert_eq!(source(&c), Source::None);
        c.calendar.url_command = "broker get X".into();
        assert_eq!(source(&c), Source::Command);
        c.calendar.file = "/tmp/a.ics".into();
        assert_eq!(source(&c), Source::File);
        assert_eq!(source_of("", "https://example.com/a.ics", ""), Source::Url);
        assert_eq!(
            locate_feed("", "webcal://example.com/a.ics", "").unwrap(),
            Location::Url("https://example.com/a.ics".into())
        );
        assert!(locate_feed("", "", "").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_command_supplies_the_address() {
        assert_eq!(
            run_url_command("echo; echo https://example.com/a.ics").unwrap(),
            "https://example.com/a.ics"
        );
        assert!(run_url_command("exit 3").is_err());
        assert!(run_url_command("true").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_command_is_bounded_whatever_it_does() {
        // A background child holding the pipe open, and a lot of stderr.
        let t = Instant::now();
        assert_eq!(
            run_url_command("sleep 30 & echo https://example.com/a.ics").unwrap(),
            "https://example.com/a.ics"
        );
        assert_eq!(
            run_url_command(
                "head -c 300000 /dev/zero | tr '\\0' x >&2; echo https://example.com/b.ics"
            )
            .unwrap(),
            "https://example.com/b.ics"
        );
        // The other half of a pipeline dies with it.
        let e = run_command("sleep 31.7 | cat", Duration::from_secs(1)).unwrap_err();
        assert!(e.to_string().contains("longer than 1 seconds"), "{e}");
        assert!(t.elapsed() < Duration::from_secs(15));
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_command_never_shows_the_address() {
        for cmd in [
            "echo https://o.example/owa/S3CR3T/cal.ics >&2; exit 1",
            "echo one; echo https://o.example/S3CR3T; echo https://o.example/S3CR3T >&2; exit 1",
            "echo webcal://o.example/S3CR3T; echo at https://o.example/S3CR3T >&2; exit 1",
            "printf '%0150d https://o.example/S3CR3T' 0 >&2; exit 1",
            "echo private-S3CR3T >&2; exit 1",
        ] {
            let e = run_url_command(cmd).unwrap_err().to_string();
            assert!(!e.contains("S3CR3T"), "{e}");
        }
    }

    #[test]
    fn a_file_must_be_a_whole_calendar() {
        let p = std::env::temp_dir().join(format!("timetable-read-{}.ics", std::process::id()));
        let read = |body: &str| {
            std::fs::write(&p, body).unwrap();
            read(&Location::File(p.clone()), Duration::from_secs(5))
        };
        assert!(read("BEGIN:VCALENDAR\nEND:VCALENDAR\n").is_ok());
        assert!(read("BEGIN:VCALENDAR\nBEGIN:VEVENT\n")
            .unwrap_err()
            .message
            .contains("cut short"));
        assert!(read("<html>").is_err());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn the_size_is_capped_after_decoding() {
        assert!(capped(std::io::repeat(b'x')).is_err());
        assert_eq!(capped(&b"abc"[..]).unwrap(), b"abc");
    }

    #[test]
    fn client_handles_conditional_get_304() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut seen = vec![];
            for step in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_headers = vec![];
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    req_headers.push(line.to_ascii_lowercase());
                }
                seen.push(req_headers);
                if step == 0 {
                    let body = "BEGIN:VCALENDAR\nEND:VCALENDAR\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nLast-Modified: Tue, 10 Nov 2026 12:00:00 GMT\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                } else {
                    let resp = "HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n";
                    stream.write_all(resp.as_bytes()).unwrap();
                }
            }
            seen
        });
        let mut client = Client::new(Duration::from_secs(5));
        let url = format!("http://{addr}/cal.ics");
        let first = client.download(&url, Duration::from_secs(5), None).unwrap();
        let validators = match first {
            Fetched::Modified { text, validators } => {
                assert_eq!(text, "BEGIN:VCALENDAR\nEND:VCALENDAR\n");
                assert_eq!(validators.etag.as_deref(), Some("\"v1\""));
                assert_eq!(
                    validators.last_modified.as_deref(),
                    Some("Tue, 10 Nov 2026 12:00:00 GMT")
                );
                validators
            }
            other => panic!("expected Modified, got {other:?}"),
        };
        let second = client
            .download(&url, Duration::from_secs(5), Some(&validators))
            .unwrap();
        assert_eq!(second, Fetched::NotModified { validators });
        let seen = server.join().unwrap();
        assert!(seen[1]
            .iter()
            .any(|h| h.starts_with("if-none-match: \"v1\"")));
        assert!(seen[1]
            .iter()
            .any(|h| h.starts_with("if-modified-since: tue, 10 nov 2026 12:00:00 gmt")));
    }

    #[cfg(windows)]
    #[test]
    fn a_command_supplies_the_address() {
        assert_eq!(
            run_url_command("echo. & echo https://example.com/a.ics").unwrap(),
            "https://example.com/a.ics"
        );
        assert!(run_url_command("exit 3").is_err());
        assert!(run_url_command("rem").is_err());
    }
}
