# Timetable design

Timetable is an agenda clock for a Wayland bar. The bar shows the next
event and the time; clicking it opens a drawer with the zones, the next
meeting and its Join button, the day strip and focus blocks. This document
is the reference for how it works and why. The README is the tour; this is
the spec.

## Goals

1. **The next thing at a glance.** The clock carries the next event and how
   urgent it is, so no calendar tab has to stay open.
2. **One click to the meeting.** Join switches to the meeting workspace and
   opens the link.
3. **Focus that respects the calendar.** A focus block is sized to the gap
   before the next event.
4. **The address is a secret.** The secret iCal address never leaves the
   daemon's memory.
5. **Cheap.** A redraw a minute, a read every 5 to 30 minutes, nothing in between.

## Non-goals

- **Not a calendar client.** No editing, no accepting invites, no OAuth.
  The month view shows the calendar's shape; changes happen in Google
  Calendar, which any event opens.
- **Calendar-level quiet only.** Reminders remain ordinary notifications
  and swaync/Telegraph still decides global do not disturb, while Timetable
  itself supports `calendar.away` and timed `timetable quiet` so work
  calendars can stay silent without muting unrelated desktop alerts.
- **One primary calendar.** One main agenda feed (or file) per daemon, plus
  optional `[[calendar.away_feeds]]` watched strictly for matching away
  events.

## Architecture

```mermaid
flowchart LR
  G["iCal feed (https or file)"] -- "every 5 to 30 min, own thread" --> D["timetable daemon"]
  K["url_command (broker get)"] -. "at start, on 401/403/404/410, on refresh" .-> D
  D <-- "local socket, JSON lines" --> B["timetable-board (GTK4 layer-shell)"]
  D -- socket --> W["timetable bar<br/>Gantry or waybar"]
  D <-- socket --> C["timetable CLI"]
  D -- "D-Bus notification" --> N["Telegraph, swaync"]
  D -- "switch workspace" --> H["Hyprland, Niri or sway IPC"]
  C -. "anchor from" .-> H
```

| Crate | Role |
|---|---|
| [`bar-anchor`](https://github.com/Lamproom/bar-anchor) | Anchoring and panel placement, shared by the Lamproom apps and pinned by tag in the root `Cargo.toml`. |
| `timetable-core` | The model, the iCal reader, recurrence, links, agenda logic, fetching, config, protocol and the waybar reader. Pure where it can be. |
| `timetable` | The `timetable` binary: daemon, CLI, waybar module, Join and notifications. |
| `timetable-board` | The Linux drawer: GTK4 on `gtk4-layer-shell`, overlay layer, namespace `timetable`, holds the keyboard while open (`bar_anchor::outside`). |

## Paths

| What | Where | Override |
|---|---|---|
| Config | `~/.config/timetable/config.toml` | `TIMETABLE_CONFIG_DIR` |
| User stylesheet | `~/.config/timetable/style.css` | `TIMETABLE_CONFIG_DIR` |
| Every drawer's stylesheet | `~/.config/bar-anchor/style.css` | `XDG_CONFIG_HOME` |
| Running focus block | `$XDG_STATE_HOME/timetable/focus.json` | `TIMETABLE_STATE_DIR` |
| Quiet state / away override | `$XDG_STATE_HOME/timetable/quiet.json` | `TIMETABLE_STATE_DIR` |
| Reminders sent | `$XDG_STATE_HOME/timetable/reminded.json` | `TIMETABLE_STATE_DIR` |
| Meetings joined | `$XDG_STATE_HOME/timetable/joined.json` | `TIMETABLE_STATE_DIR` |
| Drawer's day view | `$XDG_STATE_HOME/timetable/view` (`strip` or `timeline`) | `TIMETABLE_STATE_DIR` |
| Logs | `$XDG_STATE_HOME/timetable/daemon.log`, `board.log` | `TIMETABLE_STATE_DIR` |
| Last good agenda | `$XDG_CACHE_HOME/timetable/agenda.json` | `TIMETABLE_CACHE_DIR` |
| Socket | `$XDG_RUNTIME_DIR/timetable/timetable.sock` | `TIMETABLE_RUNTIME_DIR` |
| Daemon lock | `$XDG_RUNTIME_DIR/timetable/daemon.lock` | `TIMETABLE_RUNTIME_DIR` |

The runtime directory is mode 0700, the socket 0600, the logs 0600, and the
state and cache files are written 0600 through a temporary file. The daemon holds an
`flock` on the lock file for its lifetime: two bars (one per monitor) start
`timetable bar` at the same moment, and the loser exits (status 75) instead
of unlinking the winner's socket. A lock file that cannot be opened or locked
is an error (status 1), not a daemon that runs. A daemon whose socket file is gone or is
another one (the runtime directory was cleaned) cannot be reached: it exits
within 2 seconds and the bar starts a new one. The cache holds expanded events (titles,
times, links), the window they cover, when they were read and a hash of the
settings that say which calendar it is, never the address; it is used at
start when it is under a week old and that calendar is still the one
configured, so the bar has an agenda before the first read finishes. Away
events in it stand until their feed is read again.

### The daemon's life

`timetable bar` starts the daemon when none answers. Then it belongs to
whatever runs the bar, and restarting that service stops it. The packaged
`timetable.service` (`packaging/systemd`, part of `graphical-session.target`)
owns it instead: when the unit is enabled or running, the installed binary
starts the daemon through systemd. The unit restarts it after a crash and
after `timetable restart`, except on status 75: another daemon holds the
lock, or this one ended for want of use. The lock is one per runtime
directory, so a test with a directory of its own gets a daemon of its own,
which nothing stops when the test ends. A daemon with no calendar, no bar, no
drawer and no focus block therefore ends after 5 minutes; the next bar or
command starts it again.

On Windows the config is under `%APPDATA%\timetable`; state, cache and the
runtime directory are `state`, `cache` and `run` under
`%LOCALAPPDATA%\timetable`. macOS keeps the Linux layout, with `$TMPDIR`
(already per user) for the runtime directory when `XDG_RUNTIME_DIR` is
unset. See Windows and macOS for the socket there.

## Reading the calendar

The source is the first of `calendar.file`, `calendar.url` and
`calendar.url_command` that is set. With none, the bar is a clock and the
agenda is empty.

`url_command` runs with `sh -c` (a leading `~/` expanded), at most 20
seconds; the first non-empty line of its output is the address, and
`webcal://` becomes `https://`. It runs in its own process group, killed
whole when the time is up; a child it leaves in the background may keep its
output open without holding the read up, and what it prints past 64 KB is
dropped. On failure the error is its exit status and the first line of its
stderr with every address in it hidden. The daemon keeps the address in
memory and runs the command again only when the command itself failed, when
a read answers HTTP 401, 403, 404 or 410, on `timetable refresh`, or when
`[calendar]` changes. While those failures repeat, the wait doubles from a
minute to half an hour, since the command may ask for a password.

The fetcher thread reads the feed with ureq and rustls (gzip accepted),
`calendar.timeout` seconds, at most 96 MB once unpacked, every
`calendar.refresh` minutes, or every minute while reads are failing. A
server that answers a conditional request with "not modified" costs
nothing; Google always sends the whole feed, so `calendar.refresh` holds
only while an answer can matter: on weekdays from an hour before `day.start`
to `day.end`, with a meeting running or within 2 hours, and while the
drawer is open. Otherwise, and while quiet, reads are 30 minutes apart (or
`calendar.refresh`, if longer). A `calendar.file` is always read at
`calendar.refresh`. The wait follows the wall clock, so a machine that slept
reads when it wakes. An away feed is read every 30 minutes, with a wait of
its own when it fails. An answer counts only when it is a whole calendar (`ical::decode`): it opens
with `BEGIN:VCALENDAR` and every one is closed. A sign-in page, an empty
body, a download cut short or a file caught half written is a failed read.
A failed read keeps the previous agenda and records the error; errors never
contain the address (`fetch::redact` replaces it and any `private-<key>`
path segment, `text::hide_addresses` anything with `://` in it). A read
that finishes after `[calendar]` or the zone changed is dropped. A panic
while reading is a failed read too; what it says is never logged, since it
may quote an event. After
a successful read the agenda is replaced, cached, and a running focus block
is shortened if a new event now cuts into it.

## iCal handling

`ical::decode` drops a byte order mark, joins folded lines (CRLF, LF or CR
alone, a leading space or tab continues the line) before decoding, since a
fold may split a character, and replaces bytes that are not UTF-8: one bad
byte costs a letter, not the calendar. `ical::parse` splits each property
into name, quoted parameters and value, and decodes TEXT escapes; titles
and locations lose control characters and direction overrides. It collects
top-level `VEVENT`s only: anything nested in an event is skipped (a
`VALARM` has its own `DESCRIPTION` and `SUMMARY`). The description is
searched for a link and then dropped.

| Value | Read as |
|---|---|
| `VALUE=DATE` | An all-day date, from local midnight to local midnight |
| `...Z` | UTC |
| `TZID=America/Chicago` | That IANA zone (chrono-tz, aliases like `Europe/Kiev` included) |
| `TZID="Central Standard Time"` | A Windows name (CLDR's list, any case) or Outlook's display name, mapped to IANA |
| `TZID=/prefix/America/Chicago` | The name at the end |
| Any other `TZID` | What the feed's own `VTIMEZONE` describes: the zone it names, else the one with the same offsets and changes through a year (`zones.rs`); else a plain offset (`GMT-0500`) |
| No `TZID` | Floating: the local zone |
| A `TZID` none of that finds | The local zone, with a warning |

`expand::expand` places every event in time for a window (`calendar.past_days`
back to `calendar.future_days` ahead, local midnights):

- `RRULE` goes through the `rrule` crate. `UNTIL` is taken out of the rule
  first and turned into a UTC instant (a `Z` time as is, a date as the end
  of that day in the series' zone, a local time in the series' zone; for an
  all-day series only its date counts), because the crate insists on UTC and
  feeds do not always comply. A rule that ends before it starts yields only
  `DTSTART`, which always counts, in the rule or not. `RSCALE=GREGORIAN`,
  `SKIP` and `X-` parts are left out.
- A rule that cannot be followed shows once, at `DTSTART`, and is a
  warning: the crate refuses it or panics on it, it is not ASCII, it
  repeats every second or more often than every 5 minutes, it uses
  `BYSETPOS` below a day, names over 288 times a day, has `INTERVAL=0` or
  `COUNT=0`, never yields, or takes over 50,000 steps. Hourly and minutely
  rules without a `COUNT` start near the window instead of walking to it,
  and one expansion spends at most 10 seconds on rules.
- `RDATE` adds starts (a period keeps its own end); `EXDATE` (several per
  line, several lines) removes them by instant, and a date-valued `EXDATE`
  removes that day in the series' zone. Floating `RDATE`, `EXDATE` and
  `RECURRENCE-ID` values are in the series' zone.
- An event with `RECURRENCE-ID` is an instance on its own: the master's
  occurrence at that original start is removed, and the instance is placed
  at its own `DTSTART` unless it is cancelled or declined. Missing fields
  (title, location, link, length, status, guests and your answer) come from
  the master. With `RANGE=THISANDFUTURE` it also moves every later
  occurrence by the same wall-clock shift, with its length and fields.
- Of copies of one event (same UID and `RECURRENCE-ID`) the highest
  `SEQUENCE` wins, and of equal ones the last. Two events that share a UID
  and a `SEQUENCE` but start apart both show: missing a meeting is worse
  than seeing it twice.
- `STATUS:CANCELLED` drops the event (or the instance).
- **Declined:** an `ATTENDEE` whose address is the owner's with
  `PARTSTAT=DECLINED` drops the event (or the instance; the rest of the
  series stays). The owner is `calendar.owner`, else the calendar id in a
  Google address (`/ical/<id>/private-...`, percent-decoded), else the
  feed's `X-WR-CALNAME` when it contains `@`.
- Length: `DTEND` minus `DTSTART`, else `DURATION`, else zero; all-day
  events in whole days (at least one), and a start and an end in one zone
  in wall-clock time, so a DST change does not shift them.
- **Answer:** the owner's `PARTSTAT=TENTATIVE` is `maybe` and
  `NEEDS-ACTION` is `unanswered`; both still show.
- **Own time:** `TRANSP:TRANSPARENT`, or no attendee besides the owner
  (rooms and other `CUTYPE=RESOURCE` entries do not count; a moved
  instance without a guest list keeps the series'), no organizer besides
  the owner (feeds that hide guests still name one), no meeting link and no
  invitation left unaccepted. The daemon adds titles containing a `calendar.own_time` entry (any case).
- **Participants:** each `Event` retains `organizer` (when known and not
  Google's unknown placeholder) and up to 32 deduplicated, non-resource,
  non-declined `attendees` (`name` from `CN` when distinct from `email`).
  Moved instances inherit both from their series master when omitted.
- **Away:** events you own (no external organizer, inheriting the series'
  organizer on moved instances) whose title contains a `calendar.away`
  entry (any case). Away events also count as own time. While an away
  event runs (and is not overridden), Timetable is quiet: no reminders
  fire, the bar stays calm as `quiet` (with class `away`), Join without a
  key refuses to open a meeting, and focus blocks ignore meetings.

Own time is yours, not a meeting: it is never next, never `soon`, `now`
or `in`, gets no reminders and counts as free for gaps, "free until" and
focus blocks, so a focus block can run through a Focus time hold to the
next real meeting.

What could not be understood (rules, zones, events without a start) is in
the snapshot's `warnings`: `status` and `doctor` list them, the drawer
shows them and the tooltip points there.

Only occurrences overlapping the window are kept, sorted by start. A
12 MB feed with about 3,000 events parses in about 25 ms and expands in a
few.

## Meeting links

`links::find` looks, in order, for a meeting URL in the location, then
Google's `X-GOOGLE-CONFERENCE`, then a meeting URL in the description,
then a location that is a bare URL (kind `link`). A location link wins
over Google's own conference because an invite with a pasted Zoom link
often also gets an automatic Meet. HTML character references are decoded
first (`&amp;` between a link's parameters), schemes count in any case, a
location may leave the scheme out, and an address wrapped by Google,
Outlook's safelinks or urldefense is recognized by where it leads. Meeting
URLs are recognized by host:

| Kind | Hosts |
|---|---|
| `zoom` | `zoom.us`, `*.zoom.us`, `zoomgov.com` with `/j/`, `/my/`, `/w/`, `/wc/` or `/s/` |
| `meet` | `meet.google.com/<code>` |
| `teams` | `teams.microsoft.com`, `teams.microsoft.us`, `teams.live.com` meeting paths (not a channel or a chat) |
| `slack` | `*.slack.com` paths containing `huddle` |
| `webex` | `*.webex.com` sites with a path (not `help`, `www`, `developer` or `status`) |
| `whereby` | `whereby.com` |

A URL ends at whitespace, `<`, `>`, quotes or `]`, and loses trailing
punctuation.

## The bar

`timetable bar` subscribes to the daemon and prints a waybar JSON line
whenever it changes. Each subscriber has a queue of 16 lines and a thread
that writes them; one that stops reading is dropped, so none holds the bar
up. If the daemon is not running it starts one (detached,
in its own session), at most every 10 seconds, and meanwhile prints the
clock alone with class `offline`, retrying every 2 seconds.

The daemon's ticker wakes at the next minute boundary, or the next second
while a focus block runs, and at least every 2 seconds to check the config
and the socket file, without the lock. Each wake recomputes the line from
memory and sends it only if it changed. A panic in the ticker ends the
daemon and the bar starts a new one: a clock that stopped must not look
like a calm day. State files are written by a thread of their own, so the
lock the bar waits on is held for memory work only.

The state is `agenda::status`, first match wins. "Event" means a timed
event that is not your own time:

| State | When | Text |
|---|---|---|
| `now` | A timed event started less than `bar.now_minutes` (5) ago, over already or not (some have no length) | `icon_now Standup · Join` (`· now` without a link) |
| `focus` | A focus block is running | `icon_focus Focus 23:14` |
| `quiet` | Manual quiet is active, or a `calendar.away` event runs (unless overridden) | `icon_quiet Nate PTO` (with class `away`) or `icon_quiet Quiet` |
| `offline` | A calendar is set but has never been read | the clock with a dim `icon_offline` |
| `soon` | The next timed event starts within `bar.soon_minutes` (10) | `icon_event Standup in 7m` |
| `in` | A timed event is running | `icon_in Standup · 9m left` |
| `own` | Your own time is running and nothing above is | `icon_own Focus time · until 16:30` |
| `next` | The next timed event starts within `bar.next_minutes` (60) | `icon_event Standup in 34m` |
| `free` | Otherwise | `free until 14:00` when an event is left today and `bar.free_until`, else the clock alone |

Then `bar.separator` and the clock (`clock.format` in the local zone,
wrapped in `<span color>` when `bar.clock_color` is set). Minutes round up:
at 12:53:00 a 13:00 start is "in 7m". Titles are cut to `bar.max_chars` at
a word boundary. All-day events never set a state.

A meeting Join opened is never `soon` or `now`: joined early it counts
down calmly as `next`, and from its start it is `in`. The daemon keeps the
joined keys (`uid@start`) in `joined.json`, pruned a day after the start.

The class is a list: the state, `away` with an automatic `quiet` state,
`pulse` with `now`, `config-error` when
the config file cannot be read (the tooltip says why), and `stale` when the
agenda is older than it should be, which also puts the dim `icon_offline`
before the clock: three refresh intervals and at least 15 minutes when
reads are failing, at least 45 when none has failed. A failing read shows
in the tooltip from the first one ("now failing: ..."). `alt` is the state. The
tooltip lists what is left today, a running focus block, the zones
(`Chicago 12:50 CST · EET 20:50 · GMT 18:50`) and the agenda's age or the
last error. Text and tooltip are escaped for Pango markup.

A line may also carry `strip`, the day Gantry draws beside the clock: `now`,
`events` (meetings, overlapping ones as one block), `next` and `focus`, as
fractions of `day.start` to `day.end`. It is left out until the calendar
was read; waybar ignores it.

Colors are by meaning, the same in the bar and the drawer: `now` red,
`soon` amber, `next` and `in` frost, `focus` and `own` green, `away` violet,
`stale` orange, `config-error` yellow. A clock with nothing to say (`free`)
is violet in the bar, as the local clock is in the drawer; green there
marks free time, not the clock.

## Join

`timetable join` (middle-click), the drawer's Join button and `j`, and a
reminder's Join button all ask the daemon. The target is the event named by
key (`uid@start`, from the drawer and reminders), else
`agenda::join_target`, which follows the bar. Of meetings with a link, the
first of these: one that started within `bar.now_minutes` and is not
joined (latest start first), the next to start within `bar.soon_minutes`
and not joined, one running (one not joined first, then the latest
started), one joined early, and the next one today. Your own time is never
joined without its key, whatever link it carries. When the bar calls for a
meeting without a link, Join says so instead of opening one hours away.

The daemon closes the drawer first if it is open (while a layer surface
holds the keyboard exclusively, Hyprland keeps its workspace focused and
undoes the switch) and waits until it says its surface is gone
(`board_hidden`), 450 ms at most. Then, when `join.workspace` is set, it
switches to it through bar-anchor: on Niri and sway by the workspace's
number or name, on Hyprland by writing `dispatch <join.dispatch>` to its
IPC socket, with `{workspace}` replaced by the workspace (bare
when it is a number, a quoted Lua string otherwise); the default is the
Lua config's `hl.dsp.focus({ workspace = 2 })`. Last it runs
`sh -c '<join.opener> "$1"' timetable <link>` detached. An opener that
fails within 300 ms is an error, shown in the drawer or as a "Could not
join" notification when a reminder's button asked; otherwise the event is
marked joined (see the bar). `--dry-run` only reports the event and link.

### The green room

With `logbook` on `PATH`, the card's **Green room** button and `g` run
`logbook greenroom --meeting <title> --join-url <link>` detached (0.10 or
newer): Logbook's window with the camera, the mic's level and the key lights.
Title and link are arguments, never a shell's. The drawer closes once it has
run for 300 ms; one that failed by then is said in the drawer. Its Join sends
`join` with the event's key to this daemon, once the camera is free, so
`join.workspace`, `join.opener` and the joined mark work as from the drawer.

## Editing in Google Calendar

Timetable never changes the calendar; it gets you to where you can. A
click on an event in the drawer (in the day, the rows under it, or the
card's title) and `e` for the card's event ask the daemon to `open` it,
and `timetable calendar` opens today. Only a Google calendar opens: one
with any event in the feed whose UID is `<id>@google.com` (the snapshot's
`google`); for any other the drawer's events are not clickable. An event
the agenda does not hold (another month's) is found by its UID in the last
read.

Google's page for an event is
`https://calendar.google.com/calendar/event?eid=<eid>`, with `eid` the
URL-safe base64 (unpadded) of `<event id> <calendar id>`. The event id is
the UID without `@google.com`; an occurrence of a recurring event adds
`_` and its original start (`recur`, the `RECURRENCE-ID` when it moved)
in UTC as `20261111T153000Z`, or as the date `20261111` when that start
was one (an all-day series, whatever the instance became). The calendar id is the owner the reader settled on (see iCal
handling), known after the first read of a session. An event Google did
not create (an invitation from another calendar keeps its sender's UID)
or one read before the calendar id opens on its day,
`https://calendar.google.com/calendar/r/day/2026/11/11`.

The daemon closes the drawer as Join does and runs
`sh -c '<join.opener> "$1"' timetable <page>`: the profile meetings open
in is the one signed in to the calendar. `--dry-run` only says what it
would open.

## Quiet and away

`calendar.away` lists title substrings (`["PTO", "OOO", "Vacation"]`,
any case) matched against events you own (no external organizer). While
one runs, or while manual quiet is on, Timetable skips reminders,
ignores meetings in focus planning and clamping, refuses bare `join`
requests (explicit event keys still work), and shows `quiet` in the bar
(with class `away` and the event title when automatic). A running focus
block still shows its countdown over `quiet`.

`[[calendar.away_feeds]]` watches additional calendars (for example a
shared team PTO calendar) strictly for events whose title contains one
of its `match` substrings (any case). Unlike `calendar.away`, it does
not filter on external organizer, because events on a shared calendar
are often created by HR or a teammate. Non-matching events from those
feeds are ignored and never appear in the agenda; matched events are
marked `away` and `own` with UIDs prefixed `away-<index>:` so they never
collide with the primary calendar or open a wrong Google Calendar event
page (clicking opens that day instead). A failed read on an away feed
keeps its previously matched events and reports a warning so a transient
blip does not un-quiet an active vacation, across a restart too. `timetable doctor` checks
each away feed's location without printing its address.

`timetable quiet [on|off|auto|toggle|status] [--for SPAN | --until WHEN]`
sets manual quiet or overrides an active away event. State persists in
`quiet.json` as `{"mode":"on","until":...}` or
`{"mode":"override","until":...}`; `auto` removes the file. Turning
quiet off while an away event runs stores an override until that event
ends or local midnight, whichever comes first; `toggle` takes a running
override back (`auto`) rather than muting with no end. Expired deadlines revert
to `auto`.

In the drawer, the header **Quiet** button (and `q`) toggles an inline
picker (**2 hours**, **Rest of today**, **Until Mon ...**, **Until turned
off**, and **Resume** when quiet). A banner under the header explains
the active quiet or override state with a one-click **Resume today**,
**Resume**, or **Back to away** button. Today's silenced meetings are
dimmed in the strip, timeline, and rows, and stay clickable to open in
Google Calendar.

## Focus blocks

`timetable focus start|stop|toggle` (and the drawer's button and `f`).
`agenda::focus_plan` starts now and ends `focus.lead` (2) minutes before
the next timed event today, or after `focus.minutes` (50) when nothing else
is on today (earlier when a meeting just past midnight would cut into it),
capped at `focus.max` when that is set, and rounded down to a
whole minute. A block shorter than `focus.min` (5) is refused with the
reason.

The block is `{"start":..,"end":..}` in `focus.json`, so a restart keeps it.
A new event read later that starts inside the block (after its first
`lead` minutes) pulls its end in to `lead` minutes before that event. When
the block ends the daemon sends "Focus block over" with the next event (if
one starts within the hour) and deletes the file; a block that ended more
than 2 minutes ago (the machine slept) ends silently.

## Reminders

For every timed occurrence and every `reminders.minutes` value (5 and 1),
a reminder is due from `start - minutes` for 90 seconds. Each wake sends
the due ones not sent yet to `org.freedesktop.Notifications` over D-Bus, at
normal urgency: "Standup in 5 min", "13:00 to 13:15 · Zoom", and a Join
button when the event has a link. `notify-send` is the fallback when that
fails. The text comes from invitations: for `notify-send` it follows `--`,
so a title is never read as an option, and the body is escaped, so it is
never markup. One that nothing could show (no notification service yet) is
tried again every 15 seconds while it is due. More than 5 due at once share one
notification after the fifth. Sent keys (`uid@start#minutes`) go to
`reminded.json` and are pruned a day after the event, so a restart never
repeats one. A reminder missed by more than 90 seconds (the machine slept
or the daemon was down) is skipped, not sent late. Urgency stays normal so
Telegraph's or swaync's do not disturb applies. A meeting already joined gets no more
reminders, and your own time gets none.

## Anchoring and the drawer

As in Tannoy: `timetable toggle` asks bar-anchor where the clock is and
sends the `Anchor` with the request. Gantry says itself which lamp was
clicked, on any compositor. Under waybar Hyprland's IPC socket gives the
cursor, its monitor and the bar's layer surface (`bar.namespace`) while the
cursor is still on the clock. The drawer
covers the monitor with a transparent overlay surface, places the panel
next to the bar centered on the click (`bar_anchor::place`), and unfolds it
out of the click point from the bar's side (`bar_anchor::drawer`, the same
motion in every drawer; nothing is drawn scaled). With neither, or with `--center`, it opens
centered.

`Esc` closes the drawer. So does a click anywhere outside the panel, on any
monitor, and it still lands where it was aimed (`bar_anchor::outside`). The
surface takes the pointer on the panel only; while the drawer is open Hyprland
binds the mouse buttons to a non-consuming event, which reports presses
elsewhere, and closing gives up the keyboard and the pointer before the close
animation. A press on the clock closes the drawer, and the toggle the bar then
sends for that press is dropped unless it asks for the other view (a right
click while the day is open goes to the month). Without Hyprland's Lua config
(0.55), or with a touch screen, the surface takes the pointer everywhere: a
click on its own monitor closes it and is spent.

The panel is `drawer.width` wide: a fraction of the monitor when 1 or
less (0.6 by default), else logical pixels. Long text ellipsizes and
never widens it; the timeline view needs about 900 pixels and takes them.
It is as tall as its content up to `drawer.max_height` of the monitor, and
past that everything between the header and the footer scrolls.

Anything the daemon could not do for a click or a key shows under the
header for 8 seconds once the drawer is open (`bar_anchor::widgets::Notice`),
in the error color. The same line otherwise says the daemon is away, else
what is wrong with the config or the calendar until it is fixed (an error
in the error color, a warning alone in the warning's): one at a time, in
that order. When the daemon goes away the drawer says so, keeps
what it last knew and turns its buttons off. A config change applies at
once (`bar_anchor::boot::watch_files` follows a dot-files link and sees an
editor's save by rename); a config that cannot be read leaves the last good
one in place. A stylesheet edit applies at once too (bar-anchor's `look`
watches both). What
the drawer decides before it draws is in `view.rs` in the core, where it is
tested.

The drawer redraws every second while open, and never while closed. The day runs from `day.start`
to `day.end`, widened to whole hours that fit today's timed events, and is
shown one of two ways; a button beside it and `v` switch, and the choice
is kept in the state directory:

- **Strip** (the default): a band across the drawer with the rest of
  today listed under it: what has not ended and the one that ended last.
  Every local hour is ruled and labeled, the now line
  carries the time, and overlapping events split the band into lanes
  (`agenda::lanes`).
- **Timeline**: the zones, the next meeting and focus in the left column,
  the day top to bottom in the right one at 24 to 48 pixels an hour, with
  each event's start and title wrapped to fit and overlapping events side
  by side.

In both, empty gaps of at least `day.min_gap` minutes from now on are
dashed and say how long they are, the header says how much free time is
left (own time counts), a running focus block highlights its gap, past
events dim, the running one is the accent color and the next one amber.
Own time is soft green and never amber or red; a `maybe` is striped and
an `unanswered` one outlined with a dashed border, both in italics and
otherwise colored as usual.

Every event in the day, each row and the card's title opens the event in
Google Calendar on a click (see Editing in Google Calendar).

`‹` and `›` beside the day (and the arrow keys) step to any day, and
**Today** (and `t`) comes back. Another day lists all of its events, and
the header's all-day line is the day's on show, in both views; tomorrow's
header says how much is free and a past day's does not. A day that is not
read yet never shows as free. The next meeting and focus cards stay about now, and the
drawer opens on today again after it closes.

### The month

**Day | Month** tabs sit in the header beside the chip, in the same place
in both views; `m`, Tab and Shift+Tab flip them, and `1` and `2` pick one. One date is the cursor for both: the day
the day view shows is the day the month outlines (amber), and every way of
moving (the arrows, `‹` `›`, paging, a click) moves that date.

The month view keeps the header and the next meeting card (Join stays one
click away) and puts six weeks in place of the rest, starting on
`calendar.week_start` (Sunday by default). Each day is a cell: its date
(filled in the accent on today), its free time from now on in green (gaps of
`day.min_gap` or more between `day.start` and `day.end`, own time counting
as free; none for days gone by, and none on a weekend with nothing timed),
and a tiny day strip along its foot over the same span, drawn the way the
day strip is: meetings in the accent, own time soft green, a `maybe`
striped, an `unanswered` one outlined, past events faded, the next meeting
amber and a red now tick on today. All-day events run as ribbons across
the days they cover, two lanes per week, squared off where they carry into
the next or the last week. Weekends sit in the well color, days of the next
and last month are faded. A cell's tooltip lists its events. A click (or
`Enter`) opens that day in the day view, in whichever layout was last used;
**Month** goes back.

`«` `‹` `›` `»` page a year or a month (`PgUp` `PgDn`, with `Shift` for a
year), to any month, keeping the day of the month where it can (Jan 31
plus a month is Feb 28). **Today** shows once the cursor leaves today. The
row says how many hours are free on the weekdays left in this month, or on
every weekday of a month ahead.

The timeline layout puts a small month in its left column, under the next
meeting: the cursor's month with a dot for every two meetings on a day (up
to three), today filled and the day on the right outlined. A click on a
date shows it on the right; its own `«` `‹` `›` `»` and **Today** move the
same cursor.

The drawer opens on the day unless `toggle` or `show` asks for the month
(`"view":"month"`, `timetable toggle --month`, the clock's right-click). A
`toggle` naming the other view while the drawer is open switches to it
instead of closing.

Days inside the agenda's window (`calendar.past_days` back to
`calendar.future_days` ahead) come from the snapshot. For the rest the
drawer sends `range` with the six-week span of the month it needs, on a
thread of its own, and draws what it has until the answer comes ("reading"
in the meantime, with no free time, and "Not read yet" in the tooltips). It
keeps the last six answers and drops them, and the spans it asked for, when
the calendar is read again, the config changes or the daemon goes away. A
span pushed out by newer ones is asked for again; a failed request shows as
such and is not repeated until the next read. An event in both is taken
from the snapshot. Children are
placed at fractions of the space they get (`canvas.rs`), so the day fills
any width. Copy link uses the Wayland clipboard, which the copying process
serves: the drawer's process ends after 10 minutes closed, but not while
its link is still what was copied last.

## Theme

The drawer wears the look every drawer in the family shares
(`bar_anchor::look`): its palette as `@ba_` color tokens and a base
stylesheet for the panel, the header, buttons, the notice, the footer and
scrollbars. It no longer follows waybar's colors or font. Text is never under 10.5 px, and with
bar-anchor's larger text the strip, the ribbons and the month's cells grow
with it. Timetable's
`style.css` adds only its own widgets, in those tokens, with state colors by
meaning: free time and focus `go`, a meeting coming or under way `frost`,
one about to start and the next one `caution`, one starting now and the now
line `stop`, all-day events and the local clock `violet`. Layers, lowest
first: the tokens and the base stylesheet, Timetable's `style.css`,
`theme.font`, `~/.config/bar-anchor/style.css` (every drawer), then
`~/.config/timetable/style.css`. bar-anchor watches both stylesheets and
reloads one when it changes, so an edit shows without a restart;
`@define-color ba_accent` in one recolors the accent.

## Windows and macOS

The core, the daemon and the CLI build on all three; the bar and the
drawer stay Linux desktop pieces.

- **Socket.** macOS uses the Unix socket. Windows has no Unix socket in
  `std`, so the daemon listens on `127.0.0.1` on a port the system picks
  and writes `<port> <token>` to `timetable.port` in the runtime
  directory; the token is 64 random hex digits made at start. A client's
  first line must be `AUTH <token>`; the daemon reads it on the client's
  own thread (5 seconds at most) and closes the connection on a mismatch.
  The lock is the lock file opened with no sharing, which Windows releases
  when the daemon dies, as `flock` does.
- **TLS.** ring, under rustls, has C code that cannot be built for macOS
  from Linux, so macOS fetches through native-tls (Security.framework)
  with the system's trusted roots. Linux and Windows keep rustls.
- **Notifications.** macOS runs `osascript -e 'display notification ...'`
  (no app bundle needed); Windows shows a toast through notify-rust.
  Neither has the Join button: `timetable join` takes its place.
- **Join.** No Hyprland, so no workspace switch. macOS runs the opener
  through `sh -c` as Linux does, default `open`. Windows has no `sh` and
  `cmd /C` would read `&` and `%` in a link, so the opener's words run
  directly with the link last; the default is
  `rundll32 url.dll,FileProtocolHandler`, the default browser.
- **`url_command`** runs with `cmd /C` on Windows.
- **Drawer.** `timetable toggle` and `show` fail with a message pointing at
  `timetable agenda`; `doctor` reports the drawer and waybar as not on this
  platform.

## Protocol

Newline-delimited JSON on the socket, one request per line, one reply per
request. Shapes follow Roundhouse's, Switchyard's and Tannoy's.

```json
{"cmd":"ping"}
{"cmd":"snapshot"}
{"cmd":"subscribe","kind":"bar"}
{"cmd":"subscribe","kind":"board"}
{"cmd":"toggle","anchor":{"monitor":"DP-2","edge":"bottom","x":2310,"y":1417,"width":2560,"height":1440,"reserved":[0,0,0,40],"center":false}}
{"cmd":"show","anchor":null}
{"cmd":"hide"}
{"cmd":"board_visible","visible":true}
{"cmd":"board_hidden"}
{"cmd":"join","key":null,"dry_run":false}
{"cmd":"open","key":"<uid>@1794411000","dry_run":false}
{"cmd":"refresh"}
{"cmd":"focus","action":"start"}
{"cmd":"quiet","action":"on","until":1799647200}
{"cmd":"range","from":1796018400,"to":1799647200}
{"cmd":"quit"}
```

A request line is at most 64 KB.

`quit` stops the daemon and the drawer (`timetable restart`, after an
upgrade): the drawer gets a `quit` event and exits. That exit, and one on
SIGTERM or SIGINT, gives Hyprland's mouse binds back first
(`bar_anchor::drawer`).

`toggle` and `show` take an optional `"view":"day"` or `"view":"month"`,
passed on to the drawer in its `show` and `toggle` events.

`board_hidden` says the drawer's surface is gone, after its close motion;
`board_visible` with `false` comes when that starts.

`range` expands the last read of the calendar for `[from, to)`, at most 100
days, and replies with `events` (shaped as in the snapshot, own time
marked). The daemon keeps the parsed feed in memory for this, never on
disk; it copies the feed's handle and the config under the lock and expands
without it. Before the first read (started from the cache) it answers with
what the agenda holds, and with an error for days outside it: those were
not read, which is not the same as empty.

Replies are `{"ok":true}` with optional `snapshot`, `version`, `message`
(what a command did) or `error`. A `board` subscription receives
`{"event":"snapshot","snapshot":{...}}` whenever the snapshot changes
(ignoring its times) and after every read, plus `show`, `toggle`, `hide` and `quit` events. The
drawer keeps its subscription through `bar_anchor::link`: it reconnects
every 800 ms while the daemon is away, skips a line it cannot read (a newer
daemon's event) instead of dropping the link, and on reconnecting sends
`board_visible` again when it is open. A `bar`
subscription receives waybar lines, already formatted, only when they
change. When a toggle arrives and no drawer is subscribed, the daemon
starts `timetable-board` (next to `timetable`, else on `PATH`) and holds
the show until it subscribes. One that cannot start, or stops within 300 ms
(a missing library), is an `error` in the reply.

The snapshot (`timetable status --json`) is `version`, `now`, `source`
(`none`, `url_command`, `url`, `file`), `events` (each `uid`, `title`,
`start`, `end`, `all_day`, `location`, `link`, `kind`, `own`, `away`, `answer`
(`maybe` or `unanswered`), `recur` (an occurrence's original start) and
`recur_day` (that start was a date);
the last five left out when not set), `fetched_at`,
`attempted_at`, `error`, `cached`, `focus`, `quiet` (left out when
`auto`), `joined` (the keys of events
Join opened, left out when empty), `window` (`[from, to)`, what `events`
covers), `revision` (goes up when a read changed something), `reads` and
`unchanged` (whole downloads, and "not modified" answers), `config_error`, `warnings` (left out
when empty), `google`, `fetching_since` (while a read is under way) and
`ticked_at` (the ticker's last wake). `doctor` reads the last two to tell a
daemon that is stuck from one with nothing to do. Times are
Unix seconds. It never contains the address.

## Config keys

| Key | Default | Meaning |
|---|---|---|
| `calendar.url_command` | `""` | Prints the address, run with `sh -c` (`cmd /C` on Windows) |
| `calendar.url` | `""` | The address itself |
| `calendar.file` | `""` | A local `.ics` file; wins over the other two |
| `calendar.owner` | `""` | Your address, for declines; derived when empty |
| `calendar.refresh` | `5` | Minutes between reads; 30 when nothing is near (see Reading the calendar) |
| `calendar.timeout` | `60` | Seconds one read may take |
| `calendar.past_days` | `1` | Days back in the agenda |
| `calendar.future_days` | `14` | Days ahead in the agenda |
| `calendar.own_time` | `[]` | Titles that are your own time even with guests (`["Lunch"]`), any case, anywhere in the title |
| `calendar.away` | `[]` | Titles of events you own that quiet Timetable while running (`["PTO", "OOO", "Vacation"]`), any case, anywhere in the title |
| `calendar.away_feeds` | `[]` | Extra calendars `[{ url_command \| url \| file, match = [...] }]` watched only for matching away events (external organizers allowed); non-matching events stay hidden |
| `calendar.week_start` | `"sunday"` | The month's first column: `sunday` or `monday` |
| `clock.format` | `"%a %b %-d  %H:%M"` | The bar clock, chrono strftime |
| `clock.zone` | `""` | Your IANA zone; empty reads `TZ`, then `/etc/localtime`, and follows it when it changes |
| `clock.zones` | Chicago, EET, GMT | `[{ zone, label }]` for the drawer and tooltip |
| `bar.max_chars` | `24` | Longest event title in the bar |
| `bar.next_minutes` | `60` | `next` within this |
| `bar.soon_minutes` | `10` | `soon` within this; also Join's lookahead |
| `bar.now_minutes` | `5` | `now` for this long after a start |
| `bar.free_until` | `true` | "free until 14:00" while free |
| `bar.separator` | `"  "` | Between the event and the clock |
| `bar.clock_color` | `""` | Pango color for the clock |
| `bar.icon_event` | `"\U000F00ED"` | Before `next` and `soon` text |
| `bar.icon_now` | `"\U000F0567"` | Before `now` text |
| `bar.icon_in` | `"\U000F0849"` | Before `in` text |
| `bar.icon_focus` | `"\U000F051B"` | Before the focus countdown |
| `bar.icon_own` | `"\U000F032A"` | Before `own` text |
| `bar.icon_quiet` | `"\U000F009B"` | Before `quiet` and away text |
| `bar.icon_offline` | `"\U000F0164"` | Dim, before the clock when offline or stale |
| `bar.namespace` | `"waybar"` | Waybar's layer-shell namespace |
| `join.workspace` | `"2"` | Workspace to switch to; empty stays put |
| `join.dispatch` | `"hl.dsp.focus({ workspace = {workspace} })"` | Hyprland dispatch |
| `join.opener` | `"xdg-open"` (`"open"` on macOS, `"rundll32 url.dll,FileProtocolHandler"` on Windows) | Opens the link, its last argument; also opens events in Google Calendar |
| `reminders.minutes` | `[5, 1]` | Minutes before each timed event |
| `focus.minutes` | `50` | Block length on a free day |
| `focus.lead` | `2` | End this long before the next event |
| `focus.max` | `0` | Longest block; 0 is no limit |
| `focus.min` | `5` | Shortest block worth starting |
| `day.start` | `"08:00"` | Day strip and gaps start |
| `day.end` | `"18:00"` | Day strip and gaps end |
| `day.min_gap` | `15` | Shortest gap drawn as free |
| `drawer.width` | `0.6` | Panel width: a fraction of the monitor when 1 or less, else logical pixels |
| `drawer.max_height` | `0.85` | Largest height as a fraction of the monitor |
| `drawer.gap` | `8` | Gap between the bar and the panel |
| `drawer.calendar_hint` | `"right-click the clock for the month"` | The footer's last words |
| `theme.font` | none | The drawer's font family (monospace by default) |

Unknown keys, unknown zones, a `clock.format` chrono does not know, times
that are not `HH:MM`, values out of range and a config that is not UTF-8
are errors. While the daemon runs it keeps the last good config; started
with a broken one it uses the defaults. Either way the bar gets the class
`config-error` and its tooltip, the drawer and `timetable doctor` say what
is wrong, by line and without quoting it: the line may hold the calendar's
address. The daemon rereads the config within 2 seconds of a change, and a
change to `[calendar]` or `clock.zone` reads the calendar again.

## Commands

Every command refuses a flag it does not know, and `--help` anywhere prints
the help and does nothing else. `agenda --days` takes 1 to
`calendar.future_days` + 1, and fails when the calendar was never read; a
day outside what was read says "not read yet" (`"read": false` in `--json`).
`doctor` exits 1 when anything it checks fails: the config, the calendar,
the daemon (its version, its clock, a read that hangs), the agenda,
notifications, the program `join.opener` runs, the bar (Gantry, or the
waybar config), and
whether `timetable-board` starts and is the same version.

## Keyboard

| Key | Action |
|---|---|
| <kbd>j</kbd> | Join the meeting on the card |
| <kbd>g</kbd> | Open Logbook's green room for it, when Logbook is installed |
| <kbd>c</kbd> | Copy its link |
| <kbd>e</kbd> | Open its event in Google Calendar (so does a click on any event) |
| <kbd>f</kbd> | Start or stop a focus block |
| <kbd>q</kbd> | Open or close the quiet preset picker |
| <kbd>r</kbd> | Read the calendar now |
| <kbd>v</kbd> | Switch the day between the strip and the timeline |
| <kbd>m</kbd> | Switch between the day and the month |
| <kbd>Tab</kbd> <kbd>Shift+Tab</kbd> | The other view, as on the Day \| Month tabs |
| <kbd>1</kbd> <kbd>2</kbd> | The day, the month |
| <kbd>←</kbd> <kbd>→</kbd> | The day before, the day after |
| <kbd>↑</kbd> <kbd>↓</kbd> | A week back, a week on |
| <kbd>PgUp</kbd> <kbd>PgDn</kbd> | A month back, a month on (a year with <kbd>Shift</kbd>) |
| <kbd>Enter</kbd> <kbd>Space</kbd> | In the month, open the outlined day |
| <kbd>t</kbd> | Back to today |
| <kbd>Esc</kbd> | Close |

The keys follow the convention every drawer shares (`bar_anchor::keys`):
taken before a focused button sees them, so Tab switches the view instead
of moving the focus; a letter never acts with Ctrl, Alt or Super held (those
chords are GTK's), and holding one acts once.
