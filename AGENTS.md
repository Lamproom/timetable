# Timetable

`docs/design.md` is the spec; the README is the tour. Read the spec section
for whatever you change.

## Crates

- `bar-anchor` is no longer in this repo: it's the shared
  [bar-anchor](https://github.com/Lamproom/bar-anchor) crate, pinned by tag in the root `Cargo.toml`.
  Change it there and move the tag; its `Anchor` JSON must stay
  identical across the apps.
- `timetable-core`: the model, the iCal reader (`ical.rs`), time zone names
  (`zones.rs`), recurrence and placing events in time (`expand.rs`),
  meeting links and events' Google Calendar pages (`links.rs`), the agenda
  logic (`agenda.rs`: bar states, gaps, focus plans, Join's target, due
  reminders), what the drawer decides before it draws (`view.rs`: hours,
  the day's list, the months it holds), fetching (`fetch.rs`), config, the socket protocol and the waybar reader. No threads, no UI.
- `timetable`: the daemon (`daemon.rs`), the waybar line (`bar.rs`), Join
  and notifications (`act.rs`) and the CLI (one binary, `timetable`).
- `timetable-board`: the Linux GTK4 layer-shell drawer. The window, its
  placement, the open motion and the click outside are bar-anchor's
  `drawer` (no scaled drawing: bar-anchor's `motion` says why); `canvas.rs`
  places the day's events.

## Build and test

`cargo build --workspace --locked`, `cargo test --workspace --locked` and
`cargo clippy --workspace --all-targets -- -D warnings`. The drawer needs
gtk4-layer-shell; CI gets it from bar-anchor's `gtk4-layer-shell` action,
and a release is bar-anchor's shared `release.yml`, called after the checks
(both pinned by the same tag as the crate). A release bumps the workspace
`version` (and the README's "at 0.x" and status badge), adds
`docs/releases/<version>.md` for the release notes, then pushes tag
`v<version>`. The board's stylesheet test
needs a display and skips without one: run it under
`env -u WAYLAND_DISPLAY GDK_BACKEND=x11 xvfb-run -a cargo test -p timetable-board`.

Parsers are pure functions over text and are tested against samples in
`crates/timetable-core/fixtures/`: an anonymized cut of a real Google feed
and hand-written edge cases. Expansion results were checked against
Python's `recurring_ical_events`; when you change `ical.rs` or `expand.rs`,
check again and add a case to `edge-cases.ics` or `tests/fixtures.rs`.

## Privacy

The repo is public; calendars are not.

- Never commit a real feed, event title, attendee, address or link. A new
  fixture is cut from a real feed only after every summary, description,
  location, address, UID and URL is replaced with a placeholder.
- The calendar's address is a password. It lives in the daemon's memory
  only: never log it, cache it, print it or put it in an error.
  `fetch::redact` and `text::hide_addresses` scrub it from anything that
  might carry it, a config error never quotes its line, a panic's message is
  never printed, and `Location`'s `Debug` hides it. Test with `broker exec
  TIMETABLE_ICAL_URL -- ...`, never by pasting it.
- Never join a real meeting while testing. Use a fixture event with a
  harmless link, `join --dry-run`, or a dev config whose `join.opener`
  writes to a file and whose `join.workspace` is empty.

## Isolation

The machine you work on may run an installed Timetable. Point a dev build
somewhere else with `TIMETABLE_RUNTIME_DIR`, `TIMETABLE_STATE_DIR` and
`TIMETABLE_CACHE_DIR`, and `TIMETABLE_CONFIG_DIR` for a test config with
`[calendar] file = ...` and `[reminders] minutes = []`. A dev drawer also
needs `BAR_ANCHOR_RUNTIME_DIR`, or it closes the installed apps' drawers.
Keep the runtime directory's path short: a socket path has about 100 bytes.

## Rules

- Nothing in the bar's path starts a process or touches the network. The
  fetch runs on its own thread with a timeout; `url_command` runs at start,
  on an auth failure and on `refresh`; `notify-send`, the opener and the
  Hyprland dispatch run only when something is due or asked for.
- Nothing may stall the bar stream. The lock that feeds the bar is held for
  memory work only: parse and expand happen before it is taken, files are
  written by the writer thread, and each subscriber has its own.
- Nothing fails calmly. What could not be read or understood is an error or
  a warning the user can see, never an empty day.
- A feed is untrusted: its text is never an option, markup or a pattern, and
  no rule in it may hang or kill the reader (`expand::usable`).
- No one-second polling. The ticker wakes at the next minute, and every
  second only while a focus block runs.
- All-day events are never "next" and never get reminders.
- Do not add global do not disturb logic: reminders are ordinary
  notifications and swaync/Telegraph silences them. Calendar-level quiet
  (`calendar.away` and `timetable quiet`) is separate and only silences
  Timetable itself.

## When behavior changes

Update in the same commit:

- `docs/design.md` for a new config key, protocol message, state or rule.
- The README for anything a new user meets (CLI, keys, install, config).

Commits are conventional, scoped by area: `anchor`, `core`, `ical`,
`expand`, `links`, `agenda`, `fetch`, `bar`, `cli`, `daemon`, `board`,
`docs`, `ci`.

## Platforms

The suite targets Linux, Windows and macOS. `platforms` in
`docs/assets/suite.toml` lists where this app builds today, and `planned`
what a port still owes; CI and the pre-push hook hold it to `platforms`.

- Turn the hook on once per clone: `git config core.hooksPath .githooks`.
  `.githooks/pre-push` is a verbatim copy of bar-anchor's `tools/pre-push`:
  change it there and copy it out. Before a push it runs rustfmt, then
  clippy for every platform listed, and skips one whose target is not
  installed, with a note (install them with
  `rustup target add x86_64-pc-windows-gnu aarch64-apple-darwin` and, for
  crates with C code, `mingw-w64-gcc`). A failure there is a broken build on
  that platform: fix it, don't push past it with `--no-verify`.
- Code for one platform goes behind `#[cfg(...)]`, helpers included: a
  function only Linux calls is dead code on Windows, and `-D warnings` fails
  the build there.
- A test that needs something one platform has (a Linux-only binary, Unix
  socket behavior, a POSIX shell, a path layout) is gated with `#[cfg(...)]`
  or skips elsewhere.

## The installed copy

This desk runs the released package, `lamproom-timetable-bin` from
[Lamproom/pkgbuilds](https://github.com/Lamproom/pkgbuilds), in `/usr/bin`.
`lamproom-release` (`~/Sites/bar-anchor/tools/release.sh`) updates the package
and installs it here. By hand:

```sh
paru -Sy --pkgbuilds && paru -S lamproom-timetable-bin
```

Never copy a build into `~/.local/bin`: a shell would find that one and the
bar the other. Test a build from `target/`, isolated as above.
