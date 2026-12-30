<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/Lamproom/brand/main/lockups/timetable-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/Lamproom/brand/main/lockups/timetable-light.svg">
    <img alt="Timetable" src="https://raw.githubusercontent.com/Lamproom/brand/main/lockups/timetable-dark.svg" height="64">
  </picture>
</p>

<p align="center">
  <img src="docs/assets/hero.svg" width="100%" alt="A dark desktop under a floating Gantry bar of frosted pills, whose purple clock and day-strip ribbon name the next meeting, Standup in 28m, then ticks to 27m. A click opens the wide Timetable drawer out of the clock, with Day and Month tabs: Chicago, EET and GMT side by side, Standup next with Join on workspace 2 and Copy link, the day strip with every hour ruled, its events, dashed free gaps that say how long they are and a red now line tagged 14:33, the rest of today under it, and a focus block sized to the 25 minutes before Standup. The arrow beside the day steps to tomorrow: an all-day release freeze, an unanswered invite outlined and a maybe striped. The Month tab shows six weeks of days, each a tiny strip with its free time, the release freeze and Thanksgiving as ribbons, today filled and tomorrow outlined; a click on today opens its day again. Starting the focus block turns the clock green, counting down from 25:00, and tints its gap on the strip. With the drawer closed the clock goes amber at Standup in 2m, then red with Standup and Join at 15:00.">
</p>

<!-- docs -->
<p align="center"><a href="https://lamproom.github.io/timetable/"><b>Docs</b></a>: setup, every command and every config key, on one page.</p>
<!-- /docs -->

<p align="center">
  <b>The clock in your bar tells you what's next. "Standup in 7m", then a red Join at start time.</b><br>
  One click opens a drawer with three time zones, the day laid out with its free gaps,<br>
  and focus blocks that end two minutes before your next meeting.
</p>

<p align="center">
  <a href="https://github.com/Lamproom/timetable/releases/latest"><img src="https://img.shields.io/github/v/release/Lamproom/timetable?color=88c0d0&amp;label=release" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/status-early%20(0.8)-ebcb8b" alt="Early, version 0.8">
  <img src="https://img.shields.io/badge/Hyprland%20%C2%B7%20Niri%20%C2%B7%20sway-Linux%20%C2%B7%20Wayland-a3be8c" alt="Hyprland, Niri and sway; Linux with Wayland">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-b48ead" alt="MIT license"></a>
</p>

A timetable is the board on the platform that says what leaves next and
when. [Switchyard](https://github.com/Lamproom/switchyard) dispatches
your work, [Roundhouse](https://github.com/Lamproom/roundhouse) says
whether the machine is fit to run it, [Tannoy](https://github.com/Lamproom/tannoy)
tells you what is playing, and Timetable tells you where you need to be.

## Why

My bar had two scripts in that corner. `timezone.sh` showed one zone at a
time: seeing Eastern Europe meant clicking, which ran `pgrep -f` to find the
script and sent it a signal, then clicking twice more to get back to
Chicago. `pomodoro.sh` ran its 25 minutes whether or not a meeting started
in 10, and polled every second to do it. Neither knew about my calendar, so
every meeting started with the same hunt: open the calendar tab, find the
event, find the Zoom link, switch to the Slack and Zoom workspace, join a
minute late. Timetable replaces both scripts and makes that hunt one click.

- **The next thing, in the clock.** Calm while the next event is over an
  hour away ("free until 14:00"), named within the hour ("Standup in 34m"),
  amber at 10 minutes, red and pulsing from its start for 5 minutes
  ("Standup · Join"), then "9m left" while it runs. Once you join, the
  amber and red stop. All-day events never count as next.
- **Your own time stays quiet.** An event nobody else is invited to with
  no meeting link (Focus time, a workout), one marked free, or a title you
  list (`own_time = ["Lunch"]`) never turns the clock amber or red and
  gets no reminders. While it runs the clock relaxes into "Focus time ·
  until 16:30", and a focus block runs right through it to your next real
  meeting.
- **Join from wherever your eyes are.** Middle-click the clock, or Join in
  the drawer, and your desktop (Hyprland, Niri or sway) switches to your
  meeting workspace and the Zoom,
  Meet, Teams or Slack huddle link opens. Timetable finds the link in
  Google's conference data, the location or the description.
- **Three zones side by side.** Chicago, EET and GMT by default, any IANA
  zones you like. No cycling.
- **Focus blocks that fit.** Start one and it runs until 2 minutes before
  your next event (50 minutes when the rest of the day is free), counts down
  in the bar, survives a restart, and notifies you when it ends. This is
  what replaced the pomodoro.
- **Quiet on vacation.** Put substrings like `away = ["PTO", "OOO", "Vacation"]`
  under `[calendar]` and owned events matching them silence reminders,
  keep the bar calm, and stop meetings from cutting focus blocks short
  (with a one-click override in the drawer). If your PTO lives on a
  separate shared calendar, add a `[[calendar.away_feeds]]` entry so
  only matching events are pulled in and teammates' time off stays out
  of your agenda. `timetable quiet --for 2h`
  or `--until 2027-01-04` pauses things manually and resumes on its own.
- **Reminders at 5 and 1 minutes**, once per meeting, as ordinary desktop
  notifications with a Join button. Telegraph's or swaync's do not disturb
  silences them like any other.
- **Your calendar, no OAuth app.** Timetable reads Google Calendar's secret
  iCal address (or any iCal feed, or a file). It keeps the address in memory
  only, never in a log, cache or error message, and it can come from
  [broker](https://github.com/Lamproom/credential-broker) instead of
  a config file.

## What's in the drawer

The date, how many events today, when the calendar was last read and a
state chip. All-day events under that. A tile per zone with its time and
offset. The next meeting (or the one you're in) with its time, where it is,
**Join on workspace 2** and **Copy link**, and with
[Logbook](https://github.com/Lamproom/logbook) 0.10 a **Green room** to check
your camera, mic and lights in first. The day from 08:00 to 18:00
(wider when your day is), with a red now line and each free gap saying how
long it is, two ways: a strip across the drawer with every hour marked and
the rest of today listed under it, or a timeline beside the rest, tall
enough to read every title. The **Timeline** / **Strip** button beside it
switches, and the drawer remembers. **‹** and **›** step to other days for
a look at tomorrow (the drawer opens on today again). Your own time is soft
green; an invite you answered maybe is striped and one you haven't
answered is outlined. Click any event to open it in Google Calendar,
where you change it: Timetable only shows the calendar. The focus card
says what a block would
be right now ("Free until 16:30: 88 min of focus, warned at 16:28") or
counts down the one that is running.

**Day | Month** in the header (or <kbd>m</kbd>, <kbd>Tab</kbd>, <kbd>1</kbd>
and <kbd>2</kbd>) swaps the day for the month: six weeks, each day a tiny copy of the day strip with its free time,
all-day events as ribbons across the days they cover, today filled and the
next meeting amber. Point at a day for its events; click it (or
<kbd>Enter</kbd>) to open it in the day view, and **Month** takes you back.
**«** **‹** **›** **»** page a year or a month at a time, to any month, and
**Today** comes back. Right-click the clock to open straight on the month.
In the timeline layout a small month sits in the left column with the same
buttons: a dot for every two meetings, a click shows that day on the right.

<kbd>j</kbd> joins, <kbd>g</kbd> opens the green room, <kbd>c</kbd> copies the link, <kbd>e</kbd> opens the
card's event in Google Calendar, <kbd>f</kbd> starts or
stops a focus block, <kbd>q</kbd> opens the quiet picker, <kbd>v</kbd> switches the day's view, <kbd>m</kbd>
switches between the day and the month, <kbd>←</kbd> and <kbd>→</kbd> move a
day, <kbd>↑</kbd> and <kbd>↓</kbd> a week, <kbd>PgUp</kbd> and
<kbd>PgDn</kbd> a month (a year with <kbd>Shift</kbd>), <kbd>Enter</kbd>
opens the outlined day of the month, <kbd>t</kbd> comes back to today,
<kbd>r</kbd> reads the calendar again, and <kbd>Esc</kbd> or a click outside
closes it (on Hyprland the click still lands where you aimed it). The keys
work the same in every drawer of the family: a letter never acts with
<kbd>Ctrl</kbd>, <kbd>Alt</kbd> or <kbd>Super</kbd> held, and holding one
acts once. One date is the cursor for both views: the day the day view
shows is the day the month outlines.

`timetable agenda` prints today in a terminal (`--days 3`, `--json`).

## Install

**On Arch**, add [Lamproom/pkgbuilds](https://github.com/Lamproom/pkgbuilds#install) to your paru config once, then:

```sh
paru -Sy --pkgbuilds && paru -S lamproom-timetable-bin
timetable doctor
```

Timetable is at 0.8. It runs on Linux with Wayland. Under Gantry the drawer
opens from the clock on any compositor; under waybar that takes Hyprland.
Join switches workspaces on Hyprland, Niri and sway. Elsewhere,
grab a tarball from the [releases](https://github.com/Lamproom/timetable/releases)
(it needs glibc 2.39 or newer, GTK 4.12 or newer and gtk4-layer-shell) or
build from source with git and Rust 1.92 or newer:

```sh
# Arch: the drawer's libraries, for the tarball too
sudo pacman -S --needed gtk4 gtk4-layer-shell

git clone https://github.com/Lamproom/timetable
cd timetable
cargo build --release
install -Dm755 target/release/timetable target/release/timetable-board -t ~/.local/bin/
timetable doctor
```

Reminders go straight to your notification service over D-Bus
(`notify-send` is only a fallback) and Join opens links with `xdg-open`.

To start the daemon with your session instead of from the bar, so
restarting the bar leaves it running:

```sh
systemctl --user enable --now timetable.service
```

The package installs the unit; for a build of your own, copy it from
[packaging/systemd](packaging/systemd/timetable.service).

After an upgrade, `timetable restart` swaps the running daemon and drawer
for the installed ones (`timetable doctor` says when they differ). Coming
from 0.2 or older, stop the old ones first:
`pkill -x timetable-board; pkill -f 'timetable daemon'`.

### Windows and macOS

The daemon, the calendar, reminders, focus blocks, Join and every command
build and run on Windows and macOS too (`cargo build --release`, then put
`timetable` on your PATH). The bar and the drawer are Linux desktop pieces:

| Piece | Linux | macOS | Windows |
|---|---|---|---|
| Daemon socket | Unix socket | Unix socket | localhost port, guarded by a token in a file only you can read |
| Calendar fetch | rustls | the system's TLS and trusted roots | rustls |
| Reminders, end of focus | D-Bus notifications, with a Join button | Notification Center (`osascript`), no Join button | a Windows toast, no Join button |
| Join | `join.workspace` (Hyprland, Niri, sway), then `join.opener` | `open` | the default browser (`rundll32 url.dll,FileProtocolHandler`) |
| `calendar.url_command` | `sh -c` | `sh -c` | `cmd /C` |
| Bar line | Gantry or waybar | not yet: `timetable bar` prints it | not yet: `timetable bar` prints it |
| Drawer | GTK4 layer-shell | not yet: `timetable agenda` shows the day | not yet: `timetable agenda` shows the day |

Without a Join button, `timetable join` joins the meeting a reminder was
about. On Windows `join.opener` runs directly, its words then the link, with
no shell. Config lives in `~/.config/timetable` on macOS and
`%APPDATA%\timetable` on Windows; state, cache and the daemon's port file
under `%LOCALAPPDATA%\timetable` there. `timetable doctor` lists what stands in
for each Linux piece.

## Point it at your calendar

In Google Calendar, open **Settings**, pick your calendar under **Settings
for my calendars**, and copy **Secret address in iCal format** from
**Integrate calendar**. Anyone with that address can read your calendar, so
treat it like a password.

With [broker](https://github.com/Lamproom/credential-broker), store it
in the public tier (no hardware touch, since the daemon reads it at start)
and tell Timetable to ask for it:

```sh
broker set TIMETABLE_ICAL_URL --public --desc "Google Calendar secret iCal address for Timetable"
```

```toml
# ~/.config/timetable/config.toml
[calendar]
url_command = "broker get TIMETABLE_ICAL_URL"
```

Without broker, keep it in a file only you can read:

```sh
install -m600 /dev/null ~/.config/timetable/ical-url
$EDITOR ~/.config/timetable/ical-url
```

```toml
[calendar]
url_command = "cat ~/.config/timetable/ical-url"
```

The daemon runs `url_command` once when it starts, again when the address
stops working (HTTP 401, 403, 404 or 410) or the command itself failed,
waiting longer each time, and on `timetable refresh`, and never in between.
It reads the feed every 5 minutes on its own thread with a 60 second
timeout. Google sends the whole feed every time, so on nights, weekends and
quiet days it reads every 30 minutes, unless a meeting is within two hours
or the drawer is open. It keeps the last good agenda when a read fails (a
sign-in page or half a download is a failed read); the drawer and the
tooltip say how old it is. A busy work calendar's feed is
over 10 MB with years of history; Timetable reads it in about 30 ms and only
expands the window from yesterday to two weeks out.

Events you declined are skipped. Timetable knows it's you from the Google
address (the calendar id between `/ical/` and `/private-` is your email), or
from `calendar.owner` for another feed.

## Put it in your bar

[Gantry](https://github.com/Lamproom/gantry) knows Timetable already: its
lamp shows today as a small strip beside the clock. For waybar:

```jsonc
"modules-right": ["...", "custom/timetable", "tray"],

"custom/timetable": {
  "exec": "~/.local/bin/timetable bar",
  "return-type": "json",
  "on-click": "~/.local/bin/timetable toggle",
  "on-click-right": "~/.local/bin/timetable toggle --month",
  "on-click-middle": "~/.local/bin/timetable join",
  "tooltip": true
}
```

Use full paths: a waybar started by systemd usually does not have
`~/.local/bin` on its `PATH`. `timetable bar` starts the daemon the first
time it runs (and again if it ever dies), and the daemon starts the drawer
the first time you click. With two monitors, both bars start `timetable
bar` at once; one daemon wins a lock and the other bar just connects.

The bar prints a line when something changes and once a minute for the
clock. It only ticks every second while a focus block counts down.

The module's first class is the state: `free`, `next`, `soon`, `now`,
`in`, `own` (your own time), `focus`, `quiet` (plus `away` when driven by
a `calendar.away` event), or `offline` (a calendar is set but
has never been read).
`now` also gets `pulse`, an agenda that hasn't refreshed in a while gets
`stale`, and a config with a mistake in it gets `config-error`:

```css
#custom-timetable { color: #b48ead; }
#custom-timetable.next,
#custom-timetable.in { color: #88c0d0; }
#custom-timetable.soon { color: #ebcb8b; }
#custom-timetable.now {
  color: #bf616a;
  animation: timetable-pulse 1s ease-in-out infinite alternate;
}
#custom-timetable.own { color: rgba(163, 190, 140, 0.75); }
#custom-timetable.focus { color: #a3be8c; }
#custom-timetable.quiet { color: #616e88; }
#custom-timetable.quiet.away { color: #b48ead; }
#custom-timetable.offline { color: #616e88; }
@keyframes timetable-pulse { to { color: #6e3b40; } }
```

The state colors the whole module. To keep the clock its own color while
an event shows, set `bar.clock_color` and Timetable wraps the clock in Pango
markup.

For a key, point a Hyprland bind at the same commands:

```lua
hl.bind(mod .. " + J", hl.dsp.exec_cmd("~/.local/bin/timetable join"))
hl.bind(mod .. " + SHIFT + F", hl.dsp.exec_cmd("~/.local/bin/timetable focus toggle"))
```

## Commands

| Command | What it does |
|---|---|
| `timetable bar` | The lamp in the bar (JSON lines for Gantry or waybar) |
| `timetable toggle`, `show`, `hide` | The drawer, from the clicked clock (`--center` to center it, `--month` to open on the month; a `toggle --month` while the day is open switches to the month) |
| `timetable join [--dry-run]` | Switch to `join.workspace` and open the current or next meeting's link; `--dry-run` only says which |
| `timetable calendar [--dry-run]` | Open today in Google Calendar |
| `timetable focus start`, `stop`, `toggle` | A focus block until just before the next event |
| `timetable focus status` | The running block, or what one would be |
| `timetable quiet [on\|off\|auto\|toggle\|status] [--for SPAN \| --until WHEN]` | Silence reminders and bar alerts, with optional expiry (`2h`, `tomorrow`, `mon`, `2027-01-04`); `off` overrides an active away event for the day |
| `timetable agenda [--days N] [--json]` | Today (and more days) as text |
| `timetable refresh` | Read the calendar now, and run `url_command` again |
| `timetable status [--json]` | The state, the agenda's age, the zones |
| `timetable doctor` | Checks the config, the calendar, the daemon, the compositor, notifications, the opener, the bar and the drawer; exits 1 when something is broken |
| `timetable restart` | Starts the installed daemon and drawer afresh, after an upgrade |
| `timetable daemon` | The daemon in the foreground |

Join opens what the bar calls for: the meeting that just started, then the
next one within `bar.soon_minutes`, then one that's running, else the next
one today with a link. It skips the ones you already joined and your own
time, and when the bar calls for a meeting without a link it says so.

## Config

Everything is optional; without `[calendar]` the module is a clock.
`~/.config/timetable/config.toml`:

```toml
[calendar]
url_command = ""       # prints the address, e.g. "broker get TIMETABLE_ICAL_URL"
url = ""               # or the address itself
file = ""              # or a local .ics file (wins over both)
owner = ""             # your address, for skipping declines; derived from a Google address
refresh = 5            # minutes between reads (30 on nights, weekends and quiet days)
timeout = 60           # seconds one read may take
past_days = 1          # the agenda runs from this many days back
future_days = 14       # to this many days ahead
week_start = "sunday"  # the month's first column: "sunday" or "monday"
own_time = []          # titles that are your own time even with guests, e.g. ["Lunch"]
away = []              # owned titles that quiet Timetable while running, e.g. ["PTO", "OOO", "Vacation"]

# Watch a separate shared PTO calendar only for your own away events:
# [[calendar.away_feeds]]
# url_command = "broker get TIMETABLE_PTO_URL"   # or url = "" or file = ""
# match = ["Nate PTO"]

[clock]
format = "%a %b %-d  %H:%M"   # chrono strftime
zone = ""              # your zone (IANA); empty reads TZ, then /etc/localtime
zones = [
  { zone = "America/Chicago", label = "Chicago" },
  { zone = "EET", label = "EET" },
  { zone = "GMT", label = "GMT" },
]

[bar]
max_chars = 24         # longest event title, cut at a word
next_minutes = 60      # name the next event within this (class next)
soon_minutes = 10      # amber within this (class soon)
now_minutes = 5        # red with Join for this long after the start (class now)
free_until = true      # "free until 14:00" when something is left today
separator = "  "       # between the event and the clock
clock_color = ""       # Pango color for the clock, e.g. "#B48EAD"
icon_event = "\U000F00ED"    # md-calendar
icon_now = "\U000F0567"      # md-video
icon_in = "\U000F0849"       # md-account-group
icon_focus = "\U000F051B"    # md-timer-outline
icon_own = "\U000F032A"      # md-leaf
icon_quiet = "\U000F009B"    # md-bell-off
icon_offline = "\U000F0164"  # dim, before the clock when the calendar is unreachable
namespace = "waybar"   # waybar's layer-shell namespace, for anchoring

[join]
workspace = "2"        # workspace to switch to; "" stays put
dispatch = "hl.dsp.focus({ workspace = {workspace} })"   # Hyprland only: the Lua dispatcher
opener = "xdg-open"    # gets the link as its last argument, and the
                       # ("open" on macOS, "rundll32 url.dll,FileProtocolHandler" on Windows)
                       # events Timetable opens in Google Calendar
# Chrome opens links in the profile used last; to pin the one your calendar
# signs in to: opener = 'google-chrome-stable --profile-directory="Profile 1"'
# (chrome://version shows a profile's directory under "Profile Path")

[reminders]
minutes = [5, 1]       # [] for none

[focus]
minutes = 50           # a block's length when nothing else is on today
lead = 2               # end this many minutes before the next event
max = 0                # longest block in minutes; 0 is no limit
min = 5                # shortest block worth starting

[day]
start = "08:00"        # the day strip and free gaps
end = "18:00"
min_gap = 15           # shortest gap drawn as free, in minutes

[drawer]
width = 0.6            # of the monitor; above 1 it is pixels (the timeline view needs about 900)
max_height = 0.85      # of the monitor; past it the drawer scrolls
gap = 8
calendar_hint = "right-click the clock for the month"   # the footer's last words

[theme]
# font = "JetBrains Mono"   # the drawer's font; monospace by default
```

A typo in the config keeps the last good one running (or the defaults, if
there was none), and the bar's tooltip, the drawer and `timetable doctor`
say what is wrong.

The drawer wears the look every drawer in the family shares (bar-anchor's
`look`), not the bar's. `~/.config/bar-anchor/style.css` overrides it for
every drawer and `~/.config/timetable/style.css` for Timetable alone;
redefining one of the `@define-color ba_*` tokens (`ba_accent`, `ba_go`,
`ba_caution`, `ba_stop` and the rest) recolors everything that uses it.
Timetable's own widgets are in [style.css](crates/timetable-board/src/style.css).
Edits to either stylesheet show as soon as you save, without a restart.

## Siblings

Timetable is one of the [Lamproom](https://github.com/Lamproom) lamps, each
one module in the bar you already have. Among them: [Switchyard](https://github.com/Lamproom/switchyard) (builds and
launches), [Roundhouse](https://github.com/Lamproom/roundhouse) (the
machine), [Tannoy](https://github.com/Lamproom/tannoy) (now playing),
[Telegraph](https://github.com/Lamproom/telegraph) (notifications),
[Logbook](https://github.com/Lamproom/logbook),
[Points](https://github.com/Lamproom/points),
[Coupler](https://github.com/Lamproom/coupler),
[Concourse](https://github.com/Lamproom/concourse) and Signal Box
(credentials, part of
[broker](https://github.com/Lamproom/credential-broker)). They share
`bar-anchor`, so every drawer opens from its own icon with the same motion,
look and keys, and the same `Anchor` JSON. None of them needs the others.

[Layover](https://github.com/Lamproom/layover) and Gantry read Timetable,
and so can your own scripts: `timetable status --json`, `timetable agenda
--json` and the lines `timetable bar` prints
([the protocol](docs/design.md#protocol)).

## Cost

The daemon wakes once a minute to redraw the clock, once a second only
during a focus block, and every 5 to 30 minutes to read the calendar on a
separate thread. The drawer's process ends after ten minutes out of sight. Reading and expanding a 12 MB feed takes about 30 ms of
CPU after the download. The parsed feed stays in memory so the month view
can expand any month on request, off the bar's lock. Nothing in the bar's
path starts a process or
touches the network; the opener and `url_command` run only when you join or
open an event, or the address is needed.

## Development

```sh
cargo test --workspace
# A dev daemon that leaves an installed one alone:
export TIMETABLE_RUNTIME_DIR=/tmp/tt-dev/run TIMETABLE_STATE_DIR=/tmp/tt-dev/state \
       TIMETABLE_CACHE_DIR=/tmp/tt-dev/cache TIMETABLE_CONFIG_DIR=/tmp/tt-dev/config \
       BAR_ANCHOR_RUNTIME_DIR=/tmp/tt-dev/bar   # or the installed apps' drawers close
mkdir -p /tmp/tt-dev/config
printf '[calendar]\nfile = "%s"\n[reminders]\nminutes = []\n[join]\nworkspace = ""\nopener = "echo"\n' \
  "$PWD/crates/timetable-core/fixtures/edge-cases.ics" > /tmp/tt-dev/config/config.toml
cargo build
target/debug/timetable daemon &
target/debug/timetable agenda --days 14
target/debug/timetable toggle --center
```

See [AGENTS.md](AGENTS.md) for the crate layout and
[docs/design.md](docs/design.md) for how it works.

## License

MIT
