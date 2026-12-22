#!/usr/bin/env python3
"""Writes docs/assets/hero.svg: the README's animated hero.

A 17 second loop on the suite's desk, the same Tuesday afternoon every
Lamproom hero shows, under the real waybar. The clock names the next
meeting, Standup in 28m, then ticks to 27m. A click opens the
Timetable drawer out of it: Chicago, EET and GMT side by side, Standup next
with Join on workspace 2, the day strip with its free gaps and the now line,
the rest of today and a focus block sized to the gap. The arrow beside the
day steps to tomorrow (an all-day release freeze, an unanswered invite, a
maybe); the Month tab shows six weeks with the cursor on tomorrow, and a
click on today opens its day again. Starting the focus block turns the
clock into a countdown. Once the drawer is closed the clock goes amber at
Standup in 2m, then red with Join at 15:00.

The bar, the drawer's look and the desk come from dot-files' herokit
(docs/bar/herokit, beside this checkout; DOT_FILES=<dir> points elsewhere):
the bar is drawn from the real waybar config, the drawer's sizes and colors
from bar-anchor's look.css and palette.rs and from this repo's
crates/timetable-board/src/style.css. The drawer below is built widget for
widget the way crates/timetable-board/src/drawer.rs builds it (the strip
view, `drawer.width` 0.6 of the 1920 px desk), so the hero and the drawer
change together. dot-files' desktop tour runs the part above the panel mark
to show this drawer in its own hero.

Every event, name and time is made up.

Pure CSS animation inside the SVG, so GitHub plays it in an <img>. With
reduced motion it is a still of the open drawer on today.

    python3 docs/assets/hero.py
"""

import datetime as dt
import math
import os
import sys
from dataclasses import dataclass, replace
from pathlib import Path

sys.dont_write_bytecode = True  # leave no __pycache__ in dot-files
if "herokit" not in sys.modules:  # dot-files' build.py has it loaded already
    sys.path[:0] = [p for p in [os.environ.get("HEROKIT") or os.path.expanduser("~/Sites/herokit"), os.path.join(os.environ.get("DOT_FILES", os.path.expanduser("~/Sites/dot-files")), "docs/bar")] if os.path.isdir(p)]
import herokit as kit  # noqa: E402
from herokit.ui import Box, Label, Widget, decorate, text_width  # noqa: E402

APP = Path(__file__).resolve().parents[2]

# ---------------------------------------------------------------- the calendar
# Times are seconds from Tue Nov 10's local midnight (Chicago, CST).

LOOK = kit.Look(app_css=APP / "crates/timetable-board/src/style.css")
DRAWER_W = 1152  # drawer.width 0.6 of the 1920 px desk
DAY = 86400
TODAY = dt.date(2026, 11, 10)
ZONES = [("CHICAGO", "CST", 0, True), ("EET", "+8h", 8, False), ("GMT", "+6h", 6, False)]
WORKSPACE, LEAD, MIN_GAP, FOCUS_MIN, FOCUS_DEFAULT = "2", 2, 15, 5, 50
SPAN = (8, 18)  # day.start, day.end
LINK = {"zoom": "Zoom", "meet": "Google Meet"}


def hm(h, m=0):
    return (h * 60 + m) * 60


@dataclass(frozen=True)
class Ev:
    title: str
    start: int
    end: int
    kind: str | None = None  # the meeting link's kind
    own: bool = False  # your own time: never calls for you, counts as free
    answer: str | None = None  # "maybe" or "not answered"
    all_day: bool = False
    uid: str = ""

    def running(self, now):
        return self.start <= now < self.end

    @property
    def meeting(self):
        return not self.own and not self.all_day

    @property
    def key(self):
        return f"{self.uid or self.title}@{self.start}"


def _calendar() -> list[Ev]:
    """The weeks the month shows: a standup and lunch every weekday,
    Monday planning, Thursday design review, a retro every other Friday,
    today's and tomorrow's own meetings, and two all-day ribbons."""
    out = []
    for d in range(-9, 33):  # Sun Nov 1 to Sat Dec 12
        day = TODAY + dt.timedelta(d)
        wd = day.weekday()  # Monday is 0
        b = d * DAY

        def ev(a, z, title, kind=None, **kw):
            out.append(Ev(title, b + a, b + z, kind, uid=title, **kw))
        if wd < 5:
            ev(hm(12), hm(13), "Lunch", own=True)
            ev(hm(15), hm(15, 15), "Standup", "zoom")
        if wd == 0:
            ev(hm(10), hm(11), "Planning", "meet")
        if wd == 3:
            ev(hm(11), hm(12), "Design review", "meet")
        if wd == 4 and (day - dt.date(2026, 11, 6)).days % 14 == 0:
            ev(hm(14), hm(15), "Retro", "zoom")
        if d == 0:
            ev(hm(9, 30), hm(10), "Planning", "meet")
            ev(hm(11), hm(12), "Design sync", "zoom")
            ev(hm(13), hm(13, 30), "Code review", "meet")
            ev(hm(16), hm(17), "Sprint review", "meet")
        if d == 1:
            ev(hm(10), hm(11), "Roadmap review", "meet", answer="not answered")
            ev(hm(16), hm(16, 45), "Vendor demo", "zoom", answer="maybe")
    out.append(Ev("Release freeze", DAY, 2 * DAY, all_day=True))
    out.append(Ev("Thanksgiving", 16 * DAY, 18 * DAY, all_day=True))
    return sorted(out, key=lambda e: (e.start, e.end))


EVENTS = _calendar()

# ---------------------------------------------------------------- timetable-core
# The agenda logic the drawer draws with (agenda.rs, view.rs, text.rs).


def hhmm(t):
    t %= DAY
    return f"{t // 3600:02d}:{t % 3600 // 60:02d}"


def minutes(m):
    m = max(m, 0)
    return f"{m // 60}h {m % 60:02d}m" if m >= 60 else f"{m}m"


def short_minutes(m):
    h, r = divmod(m, 60)
    return f"{r}m" if not h else f"{h}h" if not r else f"{h}h {r}m"


def minutes_until(t, now):
    return (max(t - now, 0) + 59) // 60


def countdown(secs):
    s = max(secs, 0)
    return f"{s // 60:02d}:{s % 60:02d}"


def date_of(t):
    return TODAY + dt.timedelta(t // DAY)


def on_day(d: dt.date):
    a = (d - TODAY).days * DAY
    return [e for e in EVENTS if e.start < a + DAY and max(e.end, e.start + 1) > a]


def upcoming(now):
    return min((e for e in EVENTS if e.meeting and e.start > now), key=lambda e: e.start, default=None)


def day_span(d: dt.date):
    a = (d - TODAY).days * DAY
    return a + hm(SPAN[0]), a + hm(SPAN[1])


def busy(span, counts):
    v = sorted((max(e.start, span[0]), min(e.end, span[1])) for e in EVENTS
               if counts(e) and not e.all_day and e.end > span[0] and e.start < span[1])
    out = []
    for s, z in v:
        if out and s <= out[-1][1]:
            out[-1] = (out[-1][0], max(out[-1][1], z))
        else:
            out.append((s, z))
    return out


def gaps_in(b, span, min_gap=MIN_GAP):
    out, at = [], span[0]
    for s, z in b:
        if s - at >= min_gap * 60:
            out.append((at, s))
        at = max(at, z)
    if span[1] - at >= min_gap * 60:
        out.append((at, span[1]))
    return out


def gaps(span, min_gap=MIN_GAP):
    """Free time: your own time counts as free."""
    return gaps_in(busy(span, lambda e: e.meeting), span, min_gap)


def empty_gaps(span):
    """Where the strip draws nothing: own time counts as taken."""
    return gaps_in(busy(span, lambda e: True), span)


def free_minutes(span, now):
    span = (max(span[0], now), max(span[1], now))
    return sum((z - a) // 60 for a, z in gaps(span))


def focus_plan(now):
    up = (now + FOCUS_DEFAULT * 60 + 59) // 60 * 60
    nxt = upcoming(now)
    nxt = nxt if nxt and (date_of(nxt.start) == date_of(now) or (nxt.start - LEAD * 60) // 60 * 60 < up) else None
    end = (nxt.start - LEAD * 60) // 60 * 60 if nxt else up
    if end - now < FOCUS_MIN * 60:
        return None, nxt, end
    return (end - now) // 60, nxt, end


@dataclass(frozen=True)
class Board:
    """What the drawer shows. `now` is seconds from Tue Nov 10's midnight;
    `focus` a running block's (start, end); `offset` the cursor, in days from
    today; `month` the Month tab instead of the Day."""
    now: int
    focus: tuple[int, int] | None = None
    offset: int = 0
    month: bool = False


def state(b: Board):
    """agenda::status: the state, its event, and the chip."""
    now, nxt = b.now, upcoming(b.now)
    cur = [e for e in EVENTS if e.meeting and e.running(now)]
    if b.focus and b.focus[0] <= now < b.focus[1]:
        return "focus", None, "focus"
    if nxt and nxt.start - now <= 10 * 60:
        return "soon", nxt, f"next {minutes(minutes_until(nxt.start, now))}"
    if cur:
        return "in", cur[0], "in a meeting"
    if nxt and nxt.start - now <= 60 * 60:
        return "next", nxt, f"next {minutes(minutes_until(nxt.start, now))}"
    return "free", nxt, "free"


STATUS = {"free": "go", "focus": "go", "own": "go", "next": "frost", "in": "frost", "soon": "caution", "now": "stop"}

# ---------------------------------------------------------------- widgets
# Timetable's own pieces the kit has no name for: drawer.rs's Canvas (a
# box whose children sit at fractions of it), a GTK overlay, a box whose
# spacer takes the spare height, and the dashed, striped and italic looks
# style.css gives invitations and free gaps.

MAYBE = "tt-maybe"
DEFS = (f'<defs><pattern id="{MAYBE}" width="8" height="8" patternUnits="userSpaceOnUse" patternTransform="rotate(45)">'
        f'<rect width="4" height="8" {LOOK.token("well").with_alpha(0.38).paint()}/></pattern>'
        f'<pattern id="{MAYBE}-mini" width="4" height="4" patternUnits="userSpaceOnUse" patternTransform="rotate(45)">'
        f'<rect width="2" height="4" {LOOK.token("well").with_alpha(0.55).paint()}/></pattern></defs>')


def rnd(v):
    return math.floor(v + 0.5)


def span(a, b, inset=(0.0, 0.0)):
    return ("span", a, b, inset if isinstance(inset, tuple) else (inset, inset))


def centered(at):
    return ("at", at, 0.0, 0.5)


def px(pos, size):
    return ("px", pos, size)


def resolve(axis, length, nat):
    """canvas.rs Axis::resolve."""
    if axis[0] == "span":
        _, a, b, (i0, i1) = axis
        return a * length + i0, max((b - a) * length - i0 - i1, 0.0)
    if axis[0] == "at":
        _, at, off, align = axis
        return min(max(at * length + off - align * nat, 0.0), max(length - nat, 0.0)), nat
    return axis[1], axis[2]


class Canvas(Widget):
    """canvas.rs: children placed by (x axis, y axis), its height from a
    size request."""
    node = "widget"

    def __init__(self, cls, height, kids, **kw):
        super().__init__(cls, size=(-1, height), **kw)
        self.kids = kids

    def draw_content(self, ctx, path, x, y, w, h):
        for c, ax, ay in self.kids:
            cx, cw = resolve(ax, w, c.nat_w(ctx, path))
            cw = rnd(cw)
            cy, ch = resolve(ay, h, c.height(ctx, path, cw))
            c.draw(ctx, path, x + rnd(cx), y + rnd(cy), cw, rnd(ch))


class Overlay(Widget):
    """gtk::Overlay: `over` covers the main child."""
    node = "overlay"

    def __init__(self, child, over, **kw):
        super().__init__(**kw)
        self.child, self.over = child, over

    def content_nat(self, ctx, path):
        return self.child.nat_w(ctx, path)

    def content_h(self, ctx, path, w):
        return self.child.height(ctx, path, w)

    def draw_content(self, ctx, path, x, y, w, h):
        self.child.draw(ctx, path, x, y, w, h)
        self.over.draw(ctx, path, x, y, w, h)


class Fill(Box):
    """A vertical box whose child marked `vexpand` takes the spare height."""

    def __init__(self, children, cls=(), **kw):
        super().__init__("v", children, 0, cls, **kw)

    def draw_content(self, ctx, path, x, y, w, h):
        kids = self.shown()
        hs = [c.height(ctx, path, w) for c in kids]
        spare = h - sum(hs)
        cy = y
        for c, ch in zip(kids, hs):
            if getattr(c, "vexpand", False):
                ch += spare
            c.draw(ctx, path, x, cy, w, ch)
            cy += ch


class Rule(Widget):
    """drawer.rs rule(): a box with a class, sized by its request."""
    node = "box"

    def __init__(self, cls, w=-1, h=-1):
        super().__init__(cls, size=(w, h))


class Painted(Widget):
    """A widget drawn with what kit's decorate leaves out: a dashed border
    and the maybe stripes."""
    dashed = False
    stripes = None

    def draw(self, ctx, path, x, y, w, h):
        st = self.style(ctx, path)
        if st.opacity < 1:
            ctx.out.append(f'<g opacity="{st.opacity:g}">')
        bw, bc = st.border
        if self.dashed and bw and bc:
            rx = min(st.radius, h / 2, w / 2)
            plain = replace(st, props={**st.props, "border": "none"})
            decorate(ctx, plain, x, y, w, h)
            ctx.out.append(f'<rect x="{x + bw / 2:.1f}" y="{y + bw / 2:.1f}" width="{w - bw:.1f}" '
                           f'height="{h - bw:.1f}" rx="{max(0, rx - bw / 2):g}" fill="none" {bc.paint("stroke")} '
                           f'stroke-width="{bw:g}" stroke-dasharray="3 2"/>')
        else:
            decorate(ctx, st, x, y, w, h)
        if self.stripes:
            rx = min(st.radius, h / 2, w / 2)
            ctx.out.append(f'<rect x="{x:.1f}" y="{y:.1f}" width="{w:.1f}" height="{h:.1f}" rx="{rx:g}" '
                           f'fill="url(#{self.stripes})"/>')
        t, r, b, l = self.frame(st)
        self.draw_content(ctx, path + (self.css(),), x + l, y + t, w - l - r, h - t - b)
        if self.spot:
            ctx.spots[self.spot] = (x, y, w, h)
        if st.opacity < 1:
            ctx.out.append("</g>")


class PLabel(Painted, Label):
    pass


class PBox(Painted, Box):
    pass


class PRule(Painted, Rule):
    pass


def paint(w, cls):
    """Marks a widget dashed (unanswered), striped (maybe) or italic, the
    way style.css styles those classes."""
    block = "ev" in cls or "blk" in cls  # a row's title is only italic
    w.dashed = "gap" in cls or block and "unanswered" in cls
    w.stripes = (MAYBE + ("-mini" if isinstance(w, Rule) else "")) if block and "maybe" in cls else None
    if isinstance(w, Label) and ("maybe" in cls or "unanswered" in cls):
        w.italic = [True] * len(w.spans)
    return w


def label(text, cls=(), **kw):
    cls = cls.split() if isinstance(cls, str) else list(cls)
    return paint(PLabel(text, cls, **kw), cls)


def actions(buttons, spacing=4, view=True):
    """A row of buttons in `.actions` (`.view` for the day's small ones)."""
    return kit.HBox(buttons, spacing, ["actions"] + (["view"] if view else []))


# ---------------------------------------------------------------- the drawer

TAG_H, LANE_H, TICK_H = 15, 24, 14  # the strip: now tag, lanes, hour ticks
CELL_H, RIB_Y, RIB_H, MINI_H = 70, 25, 15, 12  # a day in the month


def header(b: Board, st, chip) -> Box:
    """Header::new with Day | Month inserted after the name."""
    timed = [e for e in on_day(TODAY) if not e.all_day]
    who = kit.VBox([Label("TIMETABLE", "brand"),
                    Label(f"Tue Nov 10 \u00b7 {len(timed)} events \u00b7 refreshed 2 min ago", "sub", ellipsize=True)],
                   0, hexpand=True, valign="center")
    tabs = kit.tabs(["Day", "Month"], "Month" if b.month else "Day")
    tabs.valign = "center"
    status = STATUS[st]
    return kit.HBox([kit.lamp(status), who, tabs, Label(chip, ["chip", status], valign="center")], 10, "header")


def zones(now) -> Box:
    tiles = []
    for name, meta, ahead, local in ZONES:
        top = kit.HBox([Label(name, "t-label", hexpand=True, ellipsize=True), Label(meta, "t-label")], 4)
        cls = ["card", "zone"] + (["local"] if local else [])
        tiles.append(kit.VBox([top, Label(hhmm(now + ahead * 3600), "big")], 2, cls))
    return kit.HBox(tiles, 6, homogeneous=True)


def next_card(b: Board, st, sev) -> Box:
    now = b.now
    head, e = ("NOW", sev) if st in ("now", "in", "own") else ("NEXT", upcoming(now))
    tone = {"soon": "caution", "now": "stop", "own": "own"}.get(st)
    kind = LINK[e.kind].upper() if e.kind else "OWN TIME" if e.own else "NO LINK"
    rng = f"{hhmm(e.start)} to {hhmm(e.end)}"
    when = f"{rng} \u00b7 {minutes(minutes_until(e.end, now))} left" if e.running(now) else \
        f"{rng} \u00b7 in {minutes(minutes_until(e.start, now))}"
    join = kit.Button(f"Join on workspace {WORKSPACE}", "primary" if st in ("soon", "now") else (), spot="join")
    return kit.VBox([
        kit.HBox([Label(head, ["t-label"] + ([tone] if tone else []), hexpand=True), Label(kind, "t-label")], 6),
        Label(e.title, "event-title editable", ellipsize=True, spot="title"),
        Label(when, "when", ellipsize=True),
        kit.HBox([join, kit.Button("Copy link", spot="copy")], 6, "actions"),
    ], 5, ["card"] + ([tone] if tone else []))


def ev_classes(e: Ev, now, nxt) -> list[str]:
    cls = ["ev", "editable"]
    if e.running(now):
        cls.append("current")
    elif e.end <= now:
        cls.append("past")
    elif nxt and nxt.key == e.key:
        cls.append("next")
    if e.own:
        cls.append("own")
    if e.answer == "maybe":
        cls.append("maybe")
    if e.answer == "not answered":
        cls.append("unanswered")
    return cls


def strip(b: Board, d: dt.date, timed, s0, s1, ahead) -> Canvas:
    """render_strip: the hours ruled, the free gaps dashed, the events, the
    now line with its time."""
    now = b.now
    band = LANE_H  # no event here overlaps another: one lane

    def f(t):
        return min(max((t - s0) / (s1 - s0), 0.0), 1.0)
    kids = []
    for t in range(s0 + (-s0) % 3600, s1 + 1, 3600):
        kids.append((Rule("grid", 1), centered(f(t)), px(TAG_H - 2, band + 4)))
        kids.append((Label(str(t % DAY // 3600), "tick"), centered(f(t)), px(TAG_H + band + 3, TICK_H)))
    run = b.focus if b.focus and b.focus[0] <= now < b.focus[1] else None
    for a, z in empty_gaps(ahead):
        cls = ["gap"] + (["focus"] if run and run[0] < z and run[1] > a else [])
        g = paint(PBox("h", [Label(f"{minutes((z - a) // 60)} free", ellipsize=True, hexpand=True)], 0, cls), cls)
        kids.append((g, span(f(a), f(z), 1.0), px(TAG_H, band)))
    nxt = upcoming(now)
    for e in timed:
        a, z = max(e.start, s0), min(e.end, s1)
        if z > a:
            kids.append((label(e.title, ev_classes(e, now, nxt), ellipsize=True, spot=f"ev:{e.title}"),
                         span(f(a), f(z), (0.0, 1.0)), px(TAG_H, band)))
    if s0 < now < s1 and d == TODAY:
        kids.append((Rule("nowline", 2), centered(f(now)), px(TAG_H - 3, band + 6)))
        kids.append((Label(hhmm(now), "nowtag"), centered(f(now)), px(0, TAG_H - 2)))
    return Canvas("daystrip", TAG_H + band + 4 + TICK_H, kids)


def today(b: Board) -> Box:
    """render_day in the strip view: the row with the arrows, the strip,
    and the rows under it."""
    # The day redraws when the minute turns (its signature holds the
    # minute), not with every second of a focus block.
    b = replace(b, now=b.now // 60 * 60)
    now, d = b.now, TODAY + dt.timedelta(b.offset)
    events = on_day(d)
    timed = sorted((e for e in events if not e.all_day), key=lambda e: (e.start, e.end))
    s0, s1 = day_span(d)  # nothing here runs outside 08:00 to 18:00
    ahead = (max(now, s0), max(s1, now))
    free = sum((z - a) // 60 for a, z in gaps(ahead))
    rng = f"{hhmm(s0)} TO {hhmm(s1)}"
    aside = {0: f"{rng} \u00b7 {minutes(free).upper()} FREE LEFT", 1: f"{rng} \u00b7 {minutes(free).upper()} FREE"}.get(
        b.offset, rng)
    name = {0: "TODAY", 1: "TOMORROW", -1: "YESTERDAY"}.get(b.offset, d.strftime("%a %b %-d").upper())
    row = kit.HBox([
        actions([kit.Button("\u2039", spot="prev"), kit.Button("\u203a", spot="next_day")]),
        Label(name, "t-label day-name", hexpand=True, valign="center"),
        actions([kit.Button("Today", spot="today")], 0) if b.offset else None,
        Label(aside, "t-label", valign="center"),
        actions([kit.Button("Timeline", spot="view")], 0),
    ], 6)
    listed = timed if b.offset else [e for e in timed if e.end > now or e is max(
        (x for x in timed if x.end <= now), key=lambda x: (x.end, x.start), default=None)]
    rows = []
    for e in listed:
        past = e.end <= now
        title = ["past"] if past else ["current"] if e.running(now) else []
        title += [c for c, on in (("own", e.own), ("maybe", e.answer == "maybe"),
                                  ("unanswered", e.answer == "not answered")) if on]
        kind = LINK.get(e.kind, "")
        note = "own time" if e.own else f"{e.answer} \u00b7 {kind}" if e.answer else kind
        rows.append(kit.HBox([
            Label(f"{hhmm(e.start)} to {hhmm(e.end)}", ["time"] + (["past"] if past else [])),
            label(e.title, title, hexpand=True, ellipsize=True, spot=f"row:{e.title}"),
            Label(note, "kind"),
        ], 10, "editable"))
    return kit.VBox([row, strip(b, d, timed, s0, s1, ahead), kit.VBox(rows, 2, "rows")], 6)


def focus_card(b: Board) -> Box:
    now = b.now
    run = b.focus if b.focus and b.focus[0] <= now < b.focus[1] else None
    if run:
        nxt = upcoming(run[1] - 1)
        text = f"Started at {hhmm(run[0])}."
        if nxt and nxt.start - run[1] <= LEAD * 60 + 60:
            text = f"Started at {hhmm(run[0])}. Ends {(nxt.start - run[1]) // 60} min before {nxt.title}."
        return kit.VBox([
            kit.HBox([Label("FOCUS", "t-label head", hexpand=True), Label(f"UNTIL {hhmm(run[1])}", "t-label")], 6),
            Label(countdown(run[1] - now), "countdown"),
            Label(text, wrap=True),
            kit.HBox([kit.Button("Stop", "danger", spot="focus")], 6, "actions"),
        ], 6, "card focus-on")
    mins, nxt, end = focus_plan(now)
    # The hero's focus block is the 25 min before Standup: no "next long
    # gap" (that follows a block under 25 min).
    text = f"Free until {hhmm(nxt.start)}: {mins} min of focus, warned at {hhmm(end)}."
    return kit.VBox([
        kit.HBox([Label("FOCUS", "t-label head", hexpand=True), Label(f"{mins} MIN", "t-label")], 6),
        Label(text, wrap=True),
        kit.HBox([kit.Button("Start focus block", spot="focus")], 6, "actions"),
    ], 6, "card")


def month(b: Board) -> Box:
    """render_month: the month's row, the days of the week, six weeks of
    days, each a tiny strip, all-day events as ribbons across them."""
    now, cur = b.now, TODAY + dt.timedelta(b.offset)
    first = cur.replace(day=1)
    start = first - dt.timedelta((first.weekday() + 1) % 7)  # weeks start on Sunday
    days = [start + dt.timedelta(i) for i in range(42)]
    nxt = upcoming(now)
    free = sum(free_minutes(day_span(d), now) for d in days
               if d.month == cur.month and d >= TODAY and d.weekday() < 5)
    row = kit.HBox([
        actions([kit.Button(g) for g in ("\u00ab", "\u2039", "\u203a", "\u00bb")]),
        Label(cur.strftime("%B %Y").upper(), "t-label month-name", valign="center"),
        actions([kit.Button("Today", spot="month_today")]) if cur != TODAY else None,
        Label(f"{free // 60}H FREE LEFT ON WEEKDAYS", "t-label free-left", hexpand=True, xalign=1.0, valign="center"),
    ], 6)
    dow = kit.HBox([Label(d.strftime("%a").upper(), ["dow"] + (["we"] if d.weekday() >= 5 else [])) for d in days[:7]],
                   0, homogeneous=True)
    weeks = []
    for w in range(6):
        week = days[w * 7:w * 7 + 7]
        cells = [cell(d, cur, now, nxt) for d in week]
        weeks.append(Overlay(kit.HBox(cells, 0, homogeneous=True), ribbons(week)))
    return kit.VBox([row, dow, kit.VBox(weeks, 0)], 6, "month")


def cell(d: dt.date, cur, now, nxt) -> Box:
    we = d.weekday() >= 5
    cls = ["cell"] + [c for c, on in (("we", we), ("out", d.month != cur.month), ("past", d < TODAY),
                                      ("today", d == TODAY), ("sel", d == cur)) if on]
    timed = [e for e in on_day(d) if not e.all_day]
    s0, s1 = day_span(d)
    free = short_minutes(free_minutes((s0, s1), now)) if d >= TODAY and (not we or timed) else ""
    top = kit.HBox([Label(str(d.day), "num", valign="start"), Label(free, "free", hexpand=True, xalign=1.0)], 4)

    def f(t):
        return min(max((t - s0) / (s1 - s0), 0.0), 1.0)
    kids = []
    for e in timed:
        a, z = max(e.start, s0), min(e.end, s1)
        if z <= a:
            continue
        c = ["blk"] + [c for c, on in (("own", e.own), ("maybe", e.answer == "maybe"),
                                       ("unanswered", e.answer == "not answered"), ("past", e.end <= now),
                                       ("next", nxt and nxt.key == e.key)) if on]
        kids.append((paint(PRule(c), c), span(f(a), f(z), (0.0, 1.0)), px(2, MINI_H - 4)))
    if d == TODAY and s0 < now < s1:
        kids.append((Rule("nowline", 2), centered(f(now)), span(0, 1)))
    spacer = Box("v", [], 0)
    spacer.vexpand = True
    return Fill([top, spacer, Canvas("mini", MINI_H, kids)], cls, size=(-1, CELL_H), spot=f"cell:{d.month}-{d.day}")


def ribbons(week) -> Canvas:
    """All-day events across a week row, two lanes, squared off where they
    carry on."""
    lanes, kids = [], []
    for e in (e for e in EVENTS if e.all_day):
        a, z = date_of(e.start), date_of(max(e.end, e.start + 1) - 1)
        if z < week[0] or a > week[-1]:
            continue
        fr, to = max(a, week[0]), min(z, week[-1])
        lane = next((i for i, end in enumerate(lanes) if end < fr), None)
        if lane is None:
            lanes.append(to)
            lane = len(lanes) - 1
        else:
            lanes[lane] = to
        if lane >= 2:
            continue
        cl, cr = a < week[0], z > week[-1]
        col = (fr - week[0]).days / 7
        kids.append((Label(e.title, ["rib"] + (["cont-l"] if cl else []) + (["cont-r"] if cr else []), ellipsize=True),
                     span(col, (to - week[0]).days / 7 + 1 / 7, (2.0 if cl else 5.0, 2.0 if cr else 5.0)),
                     px(RIB_Y + lane * RIB_H, RIB_H - 1)))
    return Canvas([], 0, kids)


DAY_HINTS = [("Esc", "close"), ("j", "join"), ("e", "edit"), ("f", "focus"), ("v", "view"), ("m", "month"),
             ("\u2190 \u2192", "days"), ("r", "refresh"), ("right-click", "the clock for the month")]
MONTH_HINTS = [("Esc", "close"), ("arrows", "move"), ("Enter", "opens the day"), ("PgUp PgDn", "months"),
               ("Shift+PgUp PgDn", "years"), ("t", "today"), ("m", "the day")]


def panel(b: Board) -> kit.Drawn:
    st, sev, chip = state(b)
    d = TODAY + dt.timedelta(b.offset)
    if b.month:
        body, allday, hints = [next_card(b, st, sev), month(b)], [], MONTH_HINTS
    else:
        body, hints = [zones(b.now), next_card(b, st, sev), today(b), focus_card(b)], DAY_HINTS
        allday = [e.title for e in on_day(d) if e.all_day]
    when = {0: "", 1: " tomorrow"}.get(b.offset, d.strftime(" on %A"))
    children = [header(b, st, chip),
                Label(f"All day{when}: {' · '.join(allday)}", "allday", wrap=True, lines=2) if allday else None,
                kit.VBox([kit.VBox(body, 12)], 0),
                kit.footer(hints)]
    p = kit.Panel(LOOK, "timetable", DRAWER_W, children, spacing=12).draw()
    p.svg = DEFS + p.svg
    return p


# The story's looks, at 14:33 with Standup at 15:00 and a 25 minute block
# before it. The words, the order and the sizes are what timetable-board
# drew for a scratch calendar holding these events, its clock held at
# 14:33 (dot-files' docs/bar/README.md, "Checking a hero against its
# drawer").
NOW = hm(14, 33)
BLOCK = (NOW, hm(14, 58))
NEXT = Board(NOW)
TOMORROW = Board(NOW, offset=1)
MONTH = Board(NOW, offset=1, month=True)
FOCUS = Board(NOW, BLOCK)

# Each look by name, for `preview.py --panel timetable next` in dot-files.
PANELS = {"next": lambda: panel(NEXT), "tomorrow": lambda: panel(TOMORROW), "month": lambda: panel(MONTH),
          "focus": lambda: panel(FOCUS)}

# What dot-files' apps.py calls: the drawer for a Board, in its own pixels.
DRAWER_DEFS = ""


def drawer(b: Board) -> str:
    return panel(b).svg


def drawer_size(b: Board) -> tuple[float, float]:
    p = panel(b)
    return p.w, p.h


def drawer_spots(b: Board) -> dict:
    """Where a click lands, as (x, y) centers in the drawer's own pixels:
    join, copy, title, prev, next_day, today (away from today), view, focus
    (start or stop), tab:day, tab:month, cell:<month>-<day> (the month),
    ev:<title> and row:<title> (the day's events)."""
    p = panel(b)
    return {k: p.center(k) for k in p.spots}


# ---- end of the panel ----
# dot-files' bar hero (docs/bar/apps.py) runs everything above this line
# to draw the panel in its own tour, so keep the panel's code above it and
# the story below it.

from svgkit import DIM, FG, FROST, VIOLET, Svg  # noqa: E402

T = 17.0  # loop seconds
NAMES = 1.0  # 14:33: the clock names Standup
CLICK_CLOCK, OPEN = 2.0, 2.08
CLICK_DAY = 3.7  # the arrow: tomorrow
CLICK_MONTH = 5.3  # the Month tab, the cursor still on tomorrow
CLICK_CELL = 7.2  # today in the month: its day again
CLICK_FOCUS = 8.7
CLICK_OUT = 12.2
SOON, STARTS = 13.2, 14.6  # 14:58, then 15:00
RESET = 16.3
LAG = 0.1  # a click reaches the daemon and comes back
STILL = 3.0  # reduced motion: the drawer open on today

# The README's alt text says the same.
ALT = (
    "A dark desktop under a floating Gantry bar of frosted pills, whose purple clock and day-strip ribbon name the next meeting, Standup "
    "in 28m, then ticks to 27m. A click opens the wide Timetable drawer out of the clock, with Day and Month "
    "tabs: Chicago, EET and GMT side by side, Standup next with Join on workspace 2 and Copy link, the day strip "
    "with every hour ruled, its events, dashed free gaps that say how long they are and a red now line tagged "
    "14:33, the rest of today under it, and a focus block sized to the 25 minutes before Standup. The arrow beside "
    "the day steps to tomorrow: an all-day release freeze, an unanswered invite outlined and a maybe striped. The "
    "Month tab shows six weeks of days, each a tiny strip with its free time, the release freeze and "
    "Thanksgiving as ribbons, today filled and tomorrow outlined; a click on today opens its day again. Starting "
    "the focus block turns the clock green, counting down from 25:00, and tints its gap on the strip. With the "
    "drawer closed the clock goes amber at Standup in 2m, then red with Standup and Join at 15:00."
)

hero = kit.Hero(T, STILL, ALT, changes={
    "custom/tannoy": [(0.0, "stopped")],
    "custom/timetable": [(NAMES, "next"), (CLICK_FOCUS + LAG, "focus"), (SOON, "soon"), (STARTS, "now"),
                         (RESET, "upcoming")],
})
# The camera: the drawer is 1152 px wide, so the view is the bar's right
# 1200 px, cut in the gap left of the media pill. The month is taller than
# the view: the camera rises to show all of it while it is open.
BASE = kit.View(720, 1080 - 1200 * kit.CANVAS_H / kit.CANVAS_W, 1200)
hero.view(BASE)

# Neovide on ~/Sites/ledger, the window the bar names: the desk's
# focused window, behind the drawer.
WX, WY, WW, WH = 790, 440, 1070, 560
hero.window(WX, WY, WW, WH, "neovide \u00b7 ~/Sites/ledger")
svg: Svg = hero.svg
CODE = [
    [("pub fn ", VIOLET), ("balance", FROST), ("(entries: &[Entry]) -> Cents {", FG)],
    [("    entries", FG), (".iter()", FROST)],
    [("        .filter", FROST), ("(|e| !e.void)", FG)],
    [("        .map", FROST), ("(|e| e.amount)", FG)],
    [("        .sum", FROST), ("()", FG)],
    [("}", FG)],
    [("", FG)],
    [("// A month closes once every entry in it is reconciled.", DIM)],
    [("pub fn ", VIOLET), ("can_close", FROST), ("(month: &Month) -> bool {", FG)],
    [("    month.entries", FG), (".iter()", FROST), (".all", FROST), ("(|e| e.reconciled)", FG)],
    [("}", FG)],
]
for i, parts in enumerate(CODE):
    y = WY + 76 + i * 24
    svg.text(WX + 24, y, f"{i + 41:>3}", 14, "#4c566a")
    x = WX + 70
    for s, c in parts:
        if s:
            svg.text(x, y, s, 14, c)
        x += text_width(s, 14)

# The drawer: today, tomorrow, the month, today again, then the block
# counting down a second at a time while it stays open.
looks = [(0.0, panel(NEXT)), (CLICK_DAY + LAG, panel(TOMORROW)), (CLICK_MONTH + LAG, panel(MONTH)),
         (CLICK_CELL + LAG, panel(NEXT))]
for k in range(4):
    looks.append((CLICK_FOCUS + LAG + k, panel(Board(NOW + k, BLOCK))))
drawer = hero.panel("custom/timetable", looks, OPEN, CLICK_OUT + 0.05)
# The month (684 px) is taller than the view (675): the camera rises until
# the last week shows, leaving the footer's keys below it.
_, wy, _, wh = drawer.box("cell:12-12", CLICK_MONTH + LAG + 0.01)  # Sat Dec 12, the last week
hero.view(replace(BASE, y=wy + wh + 14 - BASE.h), CLICK_MONTH + LAG)
hero.view(BASE, CLICK_CELL + LAG)

hero.click(CLICK_CLOCK, "custom/timetable")
CLICKS = [(CLICK_DAY, "next_day"), (CLICK_MONTH, "tab:month"), (CLICK_CELL, "cell:11-10"), (CLICK_FOCUS, "focus")]
for t, spot in CLICKS:
    hero.click(t, drawer.point(spot, t))
    if not spot.startswith("cell:"):
        hero.press(drawer, spot, t)
hero.click(CLICK_OUT, (1180, 422))  # the wallpaper, above Neovide
hero.rest = hero.to_canvas((1240, 760), 0)

out = hero.render()
Path(__file__).with_name("hero.svg").write_text(out, encoding="utf-8")
heights = ", ".join(f"{d.h:.0f}" for _, d in looks[:4])
print(f"wrote hero.svg ({len(out) // 1024} KB); drawer {DRAWER_W} wide, {heights} tall, at x {drawer.x:.0f}")
