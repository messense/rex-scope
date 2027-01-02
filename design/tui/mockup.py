#!/usr/bin/env python3
"""Mockup of Scope's screens. Change a screen here first, then in `src/tui/render`.

  mockup.py review                 draw a screen at the size of this terminal
  mockup.py review --light
  mockup.py --html mockup.html     every screen in one page, to share or review
  mockup.py --write                update design/tui/reference after a design change
  mockup.py --check                fail when design/tui/reference is out of date
  mockup.py --diff                 compare with the screens `cargo test screens_match` drew

Screens: review, symbols, compose, send, finish, help. README.md describes the workflow.
"""
import argparse, difflib, html, itertools, json, re, shutil, sys, textwrap, time, unicodedata
from pathlib import Path

HERE = Path(__file__).resolve().parent
REFERENCE = HERE / "reference"
ACTUAL = HERE.parent.parent / "target/tui-reference"
SCENARIO = json.loads((HERE / "scenario.json").read_text())
SIZES = {"wide": (118, 35), "narrow": (58, 47)}

# What each color is for, and its letter in the reference files. `src/theme.rs` derives the real
# colors from the terminal's palette; these stand in for them.
#           letter  dark      light
ROLES = {
    "text": ("t", "e6edf3", "1f2328"),
    "dim": ("d", "a6b0bb", "57606a"),
    "muted": ("m", "8b949e", "6e7781"),
    "rule": ("r", "363d47", "cfd6de"),
    "agent": ("a", "5ad4dd", "0b5f68"),
    "you": ("y", "cbaaff", "6639ba"),
    "warn": ("w", "f0b849", "744700"),
    "added": ("g", "56d364", "116329"),
    "deleted": ("x", "ff8e86", "a40e26"),
    "button": ("b", "0d1117", "ffffff"),
    "code": ("~", "e6edf3", "1f2328"),
    # Fills.
    "canvas": (".", "0d1117", "ffffff"),
    "card": ("c", "181e26", "f4f6f8"),
    "selected": ("s", "1f3f6b", "cfe3ff"),
    "unfocused": ("u", "252b34", "e4e8ec"),
    "added line": ("+", "10291c", "e0f8e6"),
    "added word": ("p", "1f5a35", "a9e8b8"),
    "deleted line": ("-", "331a1e", "ffe9e7"),
    "deleted word": ("q", "6b2a30", "ffc4bf"),
}
YOU, AGENT = "🧑", "🤖"
NAME = SCENARIO["agent"].split(" · ")[0].capitalize()
GUTTER = 9  # line number, two spaces, sign, space


def cells(text):
    return sum(2 if unicodedata.east_asian_width(c) in "WF" else 1 for c in text)


class Screen:
    """A grid of cells. Each cell is (character, ink, fill, bold)."""

    def __init__(self, width, height):
        self.w, self.h = width, height
        self.rows = [[(" ", "text", "canvas", False)] * width for _ in range(height)]
        self.bottom = height  # rows from here on are not drawn

    def fill(self, x, y, width, fill, height=1):
        for row in self.rows[y : min(y + height, self.bottom)]:
            row[x : x + width] = [(" ", "text", fill, False)] * width

    def put(self, x, y, text, ink="text", bold=False, fill=None, end=None):
        """Writes `text` and returns the column after it. The fill below shows through."""
        for char in text:
            width = cells(char)
            if y >= self.bottom or x + width > (end or self.w):
                break
            below = fill or self.rows[y][x][2]
            self.rows[y][x] = (char, ink, below, bold)
            if width == 2:
                self.rows[y][x + 1] = ("", ink, below, bold)
            x += width
        return x

    def spans(self, x, y, *spans, end=None):
        """Each span is (text, ink), or (text, ink, bold)."""
        for span in spans:
            x = self.put(x, y, *span, end=end)
        return x

    def right(self, end, y, *spans):
        self.spans(end - sum(cells(s[0]) for s in spans), y, *spans)

    def rule(self, x, y, end):
        self.put(x, y, "─" * (end - x), "rule")


def keys(pairs):
    """Key hints: the key stands out, what it does stays quiet."""
    spans = []
    for i, (key, label) in enumerate(pairs):
        spans += [(("   " if i else "") + key, "text", True), (f" {label}", "dim")]
    return spans


def button(s, x, y, text, color):
    return s.put(x, y, f" {text} ", "button", True, color)


def counts(added, deleted, gap=" "):
    spans = [(f"+{added}", "added")] if added else []
    if deleted:
        spans.append(((gap if added else "") + f"−{deleted}", "deleted"))
    return spans


# Parts that every screen shares.


def header(s, who, state, tab, right, done=None, file_index=0):
    wide = s.w >= 96
    icon, name, ink = who
    s.spans(2, 0, (icon + " ", ink), (name, ink, True), (state, "text"))
    # A file counts once for each changed symbol, or once when it has none.
    rest = [f for f in SCENARIO["files"] if not f.get("muted")][1:]
    total = len(SCENARIO["open"]["symbols"]) + sum(f.get("changes", 1) for f in rest)
    done = total if done == "all" else sum(f.get("reviewed", False) for f in SCENARIO["files"])
    bar = 12 if wide else 6
    full = (done * bar + total // 2) // total
    if full == 0 and done > 0:
        full = 1
    elif full == bar and done < total:
        full = bar - 1
    s.right(
        s.w - 2, 0,
        (f"round {SCENARIO['round']}   " if wide else "", "dim"),
        ("━" * full, "added"), ("─" * (bar - full), "rule"), (f"  {done} of {total}", "text"),
    )
    s.rule(0, 2, s.w)
    files = len(SCENARIO["files"])
    tabs = ["Symbols", "Symbol diff", "File diff"] if wide else [f"Files {file_index + 1}/{files}", "Symbols", "Diff"]
    x = 2
    for name in tabs:
        open_ = name == (tab if wide else tab.replace("File diff", "Diff"))
        end = s.put(x, 1, name, "text" if open_ else "dim", open_)
        if open_:
            s.put(x, 2, "━" * (end - x), "text")
        x = end + 3
    s.right(s.w - 2, 1, *[(r + "   ", "dim") for r in right], ("Uncommitted ▾", "text"))


def footer(s, hints, more=True, status=None):
    right_w = (cells(status[0]) + 3) if status else 0
    room = s.w - 4 - right_w - (9 if more else 0)
    shown = []
    for key, label in hints:
        size = (3 if shown else 0) + cells(key) + 1 + len(label)
        if size <= room:
            shown.append((key, label))
            room -= size
    s.bottom = s.h
    s.spans(2, s.h - 1, *keys(shown + ([("?", "more")] if more else [])))
    if status:
        s.right(s.w - 2, s.h - 1, status)


def rail(s, icons=False, done=False, file_index=0):
    """The file list. Returns the column where the review starts."""
    s.bottom = s.h - 1
    if s.w < 96:
        return 2
    files = {f["path"]: f for f in SCENARIO["files"] if not f.get("muted")}
    first = [step["file"] for step in SCENARIO["brief"]["steps"]]
    skim = [a["file"] for a in SCENARIO["brief"]["annotations"] if a["priority"] == "low"]
    groups = {
        "Start here": first,
        "Then": [p for p in files if p not in first + skim],
        "Skim": skim,
    }
    short = {p: "/".join(p.split("/")[-2:]) for p in files}
    line = 4 + max(map(len, short.values())) + (3 if icons else 0) + 10
    if s.rows[2][line][0] == "━":
        s.put(line, 2, "┯", "text")
    else:
        s.put(line, 2, "┬", "rule")
    for y in range(3, s.h - 1):
        s.put(line, y, "│", "rule")
    y = 4
    for title, paths in groups.items():
        s.put(2, y, title, "dim", True)
        for path in paths:
            y += 1
            f = files[path]
            opened = path == SCENARIO["files"][file_index]["path"]
            seen = done or f.get("reviewed")
            if opened:
                s.fill(0, y, line, "unfocused")
            s.put(2, y, *(("✓", "added") if seen else ("·", "dim")))
            folder, name = short[path].rpartition("/")[::2]
            folder = folder and folder + "/"
            end = s.spans(4, y, (folder, "dim"), (name, "dim" if seen else "text", opened and not seen))
            if opened and icons:
                s.put(end, y, f" {AGENT}")
            s.right(line - 5, y, *counts(f["added"], 0))
            s.right(line - 1, y, *counts(0, f["deleted"]))
        y += 2
    hidden = sum(f.get("muted", False) for f in SCENARIO["files"])
    s.put(2, y, f"{hidden} generated file hidden", "dim")
    return line + 2


def brief(s, x, file_index=0):
    """What the agent says it did, then the open file. Returns the next row."""
    text, steps = SCENARIO["brief"]["summary"], SCENARIO["brief"]["steps"]
    s.spans(x, 4, (AGENT + " ", "agent"), (f"{NAME}’s brief", "agent", True))
    s.right(s.w - 2, 4, (f"step {file_index + 1} of {len(steps)}  b open", "dim"))
    y = 5
    for line in textwrap.wrap(text, s.w - 2 - x - 5):
        s.put(x + 3, y, line)
        y += 1
    opened = SCENARIO["files"][file_index]
    folder, name = opened["path"].rsplit("/", 1)
    s.spans(x, y + 1, (folder + "/", "dim"), (name, "text", True), ("  ", "text"),
            *counts(opened["added"], opened["deleted"]))
    s.spans(x, y + 2, ("Start here", "agent", True), ("  " + steps[file_index]["note"], "dim"))
    return y + 4


def wrap_code(text, width):
    """Start of each row. Words move down whole, and later rows start two columns in."""
    starts, room, col = [0], width, 0
    for word in re.finditer(r"\S*\s?", text):
        size = len(word[0].rstrip())
        if col and col + size > room and size <= width - 2:
            starts.append(word.start())
            col, room = 0, width - 2
        col += len(word[0])
    return starts


def code_line(s, x, y, number, line, selected=False):
    line, *words = [line] if isinstance(line, str) else line
    sign, text = line[0], line[1:]
    kind = {"+": "added", "-": "deleted"}.get(sign)
    fill = "selected" if selected else f"{kind} line" if kind else "canvas"
    end, width = s.w - 2, s.w - 2 - x - GUTTER
    changed = [(m.start(), m.end()) for w in words for m in re.finditer(re.escape(w), text)]
    starts = wrap_code(text, width)
    for i, start in enumerate(starts):
        s.fill(x, y, end - x, fill)
        if i == 0:
            s.put(x, y, f"{number:>5}", "text" if selected else "dim", selected)
            s.put(x + 7, y, sign.replace("-", "−"), kind or "dim", True)
        at = x + GUTTER + (2 if i else 0)
        for j in range(start, (starts + [len(text)])[i + 1]):
            word = any(a <= j < b for a, b in changed)
            at = s.put(at, y, text[j], "code", fill=f"{kind} word" if word else None, end=end)
        y += 1
    return y


def hunk_header(s, x, y, hunk, name=None, show_name=True):
    label = (hunk_name(hunk) if name is None else name) if show_name else ""
    start = int(re.search(r"\+(\d+)", hunk["header"])[1])
    signs = [(l if isinstance(l, str) else l[0])[0] for l in hunk["lines"]]
    right = counts(signs.count("+"), signs.count("-")) + [(f"  line {start}", "dim")]
    size = sum(cells(r[0]) for r in right)
    if label:
        end = s.put(x, y, label, "text", True)
        s.rule(end + 1, y, s.w - 3 - size)
    else:
        s.rule(x, y, s.w - 3 - size)
    s.right(s.w - 2, y, *right)


def hunk_name(hunk):
    found = re.search(r"(const|fn) (\w+)", hunk["header"])
    return f"{found[1]} {found[2]}"


def bar(s, x, y, height, ink):
    """A card: a quiet fill behind a bar in the speaker's color."""
    s.fill(x, y, s.w - 2 - x, "card", height)
    for row in range(y, y + height):
        s.put(x, row, "▎", ink)


def says(s, x, y, who, right, text):
    icon, name, ink = who
    lines = textwrap.wrap(text, s.w - 5 - x - 5)
    bar(s, x, y, 1 + len(lines), ink)
    s.spans(x + 2, y, (icon + " ", ink), (name, ink, True))
    s.right(s.w - 4, y, (right, "dim"))
    for i, line in enumerate(lines, 1):
        s.put(x + 5, y + i, line)
    return y + 1 + len(lines)


YOU_SAY, AGENT_SAYS = (YOU, "You", "you"), (AGENT, NAME, "agent")


def thread(s, x, y, number, draft):
    t = SCENARIO["threads"][number - 1]
    x += GUTTER
    y = says(s, x, y, YOU_SAY, f"{'draft  ' if draft else ''}{t['intent']}  T{number}", t["body"])
    if not draft:
        y = says(s, x, y, AGENT_SAYS, "just now", t["reply"])
        if t["intent"] == "fix":
            bar(s, x, y, 1, "warn")
            s.put(x + 2, y, "!  Says fixed, but nothing changed here", "warn", True)
            y += 1
    return y + 1


def composer(s, x, y):
    x, wide = x + GUTTER, s.w >= 96
    bar(s, x, y, 8, "you")
    at = s.spans(x + 2, y, (YOU + " ", "you"), ("You", "you", True))
    for kind in ["Fix", "Question", "Explain", "Suggestion", "Nit"] if wide else ["Question"]:
        chosen = kind == "Question"
        at = s.put(at + 3, y, ("● " if chosen else "") + kind, "you" if chosen else "dim", chosen)
    s.right(s.w - 4, y, ("line 198", "dim"))
    s.put(x + 5, y + 2, SCENARIO["threads"][0]["body"])
    at = button(s, x + 5, y + 6, "Enter  Save draft", "you")
    s.spans(at + 3, y + 6, ("Ctrl+Enter", "text", True),
            (f" send to {AGENT} {NAME}" if wide else " send", "dim"))
    return y + 8


def diff(s, x, y, after):
    """The open file. `after` draws what belongs below a line, and returns the next row."""
    hunks, last, prev_name = SCENARIO["open"]["hunks"], 0, None
    s.bottom = s.h - 2
    for hunk in hunks:
        old, new = map(int, re.findall(r"[-+](\d+),", hunk["header"]))
        s.put(x + GUTTER, y, f"⋯  {new - last - 1} unchanged lines", "dim")
        name = hunk_name(hunk)
        hunk_header(s, x, y + 2, hunk, name=name, show_name=name != prev_name)
        prev_name = name or None
        y += 3
        for line in hunk["lines"]:
            sign = (line if isinstance(line, str) else line[0])[0]
            number = old if sign == "-" else new
            selected = sign == "+" and new == 198
            y = code_line(s, x, y, number, line, selected)
            if sign != "-":
                y = after(y, new)
            old, new = old + (sign != "+"), new + (sign != "-")
        last = new - 1
    left = SCENARIO["open"]["line_count"] - last
    s.put(x + GUTTER, y, f"⋯  {left} unchanged lines", "dim")


# The screens.


def review(s, draft=False):
    threads = [f"{len(SCENARIO['threads'])} threads"] if s.w >= 96 else []
    if draft:
        header(s, YOU_SAY, ", 2 drafts ready", "File diff", threads + ["unified"])
    else:
        state = ", 2 to check" if s.w >= 96 else ", 2 new"
        header(s, (AGENT, f"{NAME} replied", "agent"), state, "File diff", threads + ["unified"])
    x = rail(s, icons=True)
    lines = [t["line"] for t in SCENARIO["threads"]]

    def after(y, line):
        return thread(s, x, y, lines.index(line) + 1, draft) if line in lines else y

    diff(s, x, brief(s, x), after)
    hints = [("p", "send")] if draft else []
    hints += [("c", "comment")] + ([] if draft else [("n", "next reply")])
    hints += [("( / )", "hunk"), ("Esc", "symbols"), ("[ / ]", "file")]
    footer(s, hints[:5])


def symbols(s):
    wide = s.w >= 96
    data = SCENARIO["symbols_open"]
    file_index = data["file_index"]
    header(s, (YOU, "Your turn", "you"), f", {NAME} is linked", "Symbols", [], file_index=file_index)
    x = rail(s, file_index=file_index)
    y = brief(s, x, file_index=file_index)
    syms = data["symbols"]
    selected = data["selected_symbol"]
    kind_by_depth = {}
    for sym in syms:
        d = sym.get("depth", 0)
        kind_by_depth[d] = max(kind_by_depth.get(d, 0), len(sym["kind"]) + 1)
    add_w = max((len(f"+{sym['added']}") for sym in syms if sym["added"]), default=0)
    del_w = max((len(f"−{sym['deleted']}") for sym in syms if sym["deleted"]), default=0)
    del_slot = del_w + (1 if add_w and del_w else 0)
    span_w = max(len(f"{sym['start_line']}–{sym['end_line']}") for sym in syms)
    for i, symbol in enumerate(syms):
        if i == selected:
            s.fill(x, y, s.w - 2 - x, "selected")
        span = f"{symbol['start_line']}–{symbol['end_line']}"
        place = f"  {span:>{span_w}}" if wide else ""
        end = s.w - 2 - len(place)
        s.put(end, y, place, "dim")
        if del_slot:
            s.right(end, y, *counts(0, symbol["deleted"]))
        if add_w:
            s.right(end - del_slot, y, *counts(symbol["added"], 0))
        depth = symbol.get("depth", 0)
        indent = "  " * depth
        kind_w = kind_by_depth[depth]
        right_w = 1 + add_w + del_slot + len(place)
        room = (s.w - 2 - x) - (2 + len(indent) + kind_w + right_w)
        name = symbol["name"]
        rest = symbol["signature"].split(name, 1)[1]
        cut = len(name + rest) > room
        at = s.spans(x, y, ("· ", "dim"), (indent, "text"), (symbol["kind"].ljust(kind_w), "text"), (name, "text", True))
        for piece in re.findall(r"->|&|\b(?:mut|self)\b|[A-Za-z_]\w*|[^&\w-]+|.", rest[: room - len(name) - 1] if cut else rest):
            if piece in ("&", "->"):
                at = s.put(at, y, piece, "dim")
            elif piece in ("mut", "self"):
                at = s.put(at, y, piece, "text", True)
            else:
                at = s.put(at, y, piece, "text")
        if cut:
            s.put(at, y, "…", "muted")
        y += 1
    s.put(x + 2, y, f"{data['unchanged_symbols']} unchanged symbols", "dim")
    if wide:
        sym = syms[selected]
        label = f"{sym['kind']} {sym['name']}"
        y += 2
        s.bottom = s.h - 2
        prev_name, prev_end = None, None
        for hunk in data["hunks"]:
            old, new = map(int, re.findall(r"[-+](\d+),", hunk["header"]))
            if not (sym["start_line"] <= new <= sym["end_line"]):
                continue
            if prev_end is not None and new > prev_end + 1:
                s.put(x + GUTTER, y, f"⋯  {new - prev_end - 1} unchanged lines", "dim")
                y += 1
            hunk_header(s, x, y, hunk, name=label, show_name=label != prev_name)
            prev_name = label
            y += 1
            for line in hunk["lines"]:
                sign = (line if isinstance(line, str) else line[0])[0]
                y = code_line(s, x, y, old if sign == "-" else new, line)
                if sign != "-":
                    prev_end = new
                old, new = old + (sign != "+"), new + (sign != "-")
    footer(s, [("Enter", "expand"), ("Space", "reviewed"), ("Z", "fold file"), ("f", "diff"), ("z", "files")])


def compose(s):
    header(s, YOU_SAY, ", writing a comment", "File diff", ["unified"])
    x = rail(s)
    diff(s, x, brief(s, x), lambda y, line: composer(s, x, y) if line == 198 else y)
    footer(s, [("Enter", "save draft"), ("Ctrl+Enter", "send now"), ("Tab", "change type"),
               ("Esc", "cancel"), ("Shift+Enter", "new line")], more=False)


def popup(s, width, rows, title, hint, note=""):
    """Takes the color out of the screen, and returns where the popup's content goes."""
    for row in s.rows:
        for x, (char, *_) in enumerate(row):
            char = " " if char in (YOU, AGENT, "") else char
            row[x] = (char, "rule" if char in "─━│┬┯▎" else "dim", "canvas", False)
    width = min(width, s.w - (6 if s.w >= 64 else 2))
    pad = 3 if width >= 64 else 2
    x, y, height = (s.w - width) // 2, s.h // 6, rows + 4
    s.fill(x, y, width, "card", height)
    for row in range(y, y + height):
        s.put(x, row, "│", "rule")
        s.put(x + width - 1, row, "│", "rule")
    s.put(x, y, "╭" + "─" * (width - 2) + "╮", "rule")
    s.put(x, y + height - 1, "╰" + "─" * (width - 2) + "╯", "rule")
    s.put(x + 1, y + height - 1, f" {hint} ", "dim")
    s.put(x + pad, y + 1, title, "text", True)
    s.right(x + width - pad, y + 1, (note, "dim"))
    s.rule(x + pad, y + 2, x + width - pad)
    return x + pad, y + 3, x + width - pad


def send(s):
    review(s, draft=True)
    wide, threads = s.w >= 96, SCENARIO["threads"]
    hint = "j/k move   l details   A all   D delete   Esc close" if wide else "l details   Esc close"
    x, y, end = popup(s, 96, 8 if wide else 9, f"Send to {NAME}", hint, "2 of 2 selected")
    about = SCENARIO["agent"].split(" · ")[1]
    s.spans(x, y, ("To  ", "dim"), (AGENT + " ", "agent"), (NAME, "agent", True), (f"  {about}", "dim"))
    y += 2
    s.fill(x, y, end - x, "selected")
    for t in threads:
        s.spans(x, y, ("✓  ", "added"), (t["intent"].ljust(12), "you", True), (t["body"], "text"))
        if wide:
            s.right(end, y, (f"keymap.rs:{t['line']}", "dim"))
        y += 1
    s.put(x + 3, y + 1, "e adds a note for the batch", "dim")
    at = button(s, x, y + 3, f"Enter  Send {len(threads)}", "agent") + 3
    actions = [("Space", "include"), ("e", "note"), ("y", "copy"), ("@", "agent"), ("s", "paste only")]
    for key, label in actions:
        if at + len(key + label) + 1 > end:
            at, y = x, y + 1
        at = s.spans(at, y + 3, (key, "text", True), (f" {label}", "dim")) + 3


def finish(s):
    header(s, ("✓", "All reviewed", "added"), "", "File diff", ["unified"], "all")
    x = rail(s, done=True)
    threads = SCENARIO["threads"]
    s.put(x, 4, "That’s everything.", "text", True)
    rest = [f for f in SCENARIO["files"] if not f.get("muted")][1:]
    total = len(SCENARIO["open"]["symbols"]) + sum(f.get("changes", 1) for f in rest)
    s.put(x, 5, f"{total} changes in {len(rest) + 1} files", "dim")
    s.spans(x, 7, (YOU + " ", "you"), ("You".ljust(7), "you", True),
            (f"left {len(threads)} comments, both resolved", "text"))
    s.spans(x, 8, (AGENT + " ", "agent"), (NAME.ljust(7), "agent", True),
            (f"replied {len(threads)} times in {SCENARIO['round']} rounds", "text"))
    s.put(x, 10, f"!  Not checked here: {', '.join(SCENARIO['brief']['checks_run'])}", "warn", True)
    s.put(x + 3, 11, f"{NAME} reported it. Run it yourself to be sure.", "dim")
    at = button(s, x, 13, "Enter  Close review", "agent")
    for key, label in [("y", "copy summary"), ("Esc", "keep looking")]:
        if at + 3 + len(key + label) + 1 > s.w - 2:
            break
        at = s.spans(at + 3, 13, (key, "text", True), (f" {label}", "dim"))
    footer(s, [("Enter", "close review"), ("y", "copy summary"), ("Esc", "keep looking")], more=False)


def help_(s):
    review(s)
    wide = s.w >= 96
    x, y, end = popup(s, 80, 7 if wide else 15, "Keys for this line",
                      "? all keys   / find   Esc close")
    act = [("c", "comment"), ("Q", "ask a question"), ("x", f"ask {NAME} to explain"),
           ("Space", "mark reviewed"), ("e", "show more lines"), ("K", "docs and references")]
    move = [("n N", "next, previous thread"), ("( )", "previous, next change"),
            ("[ ]", "previous, next file"), ("g[ g]", "not yet reviewed"),
            ("Ctrl+P", "open any file"), ("v", "choose what to review")]
    for title, pairs, dx, dy in [("Act", act, 0, 0), ("Move", move, *(((end - x) // 2, 0) if wide else (0, 8)))]:
        s.put(x + dx, y + dy, title, "agent", True)
        for i, (key, label) in enumerate(pairs):
            s.spans(x + dx, y + dy + 1 + i, (key.ljust(8), "text", True), (label, "dim"))


SCREENS = {"review": review, "symbols": symbols, "compose": compose,
           "send": send, "finish": finish, "help": help_}


def draw(name, width, height):
    s = Screen(width, height)
    SCREENS[name](s)
    return s


# Output.


def dump(s):
    """Three grids: the characters, and the letter of each cell's ink and fill."""
    def grid(title, cell):
        return f"# {title}\n" + "".join("".join(map(cell, row)).rstrip(" ") + "\n" for row in s.rows)

    def ink(row):
        letters = []
        for char, role, _, bold in row:
            letter = ROLES[role][0]
            letters.append(letters[-1] if char == "" else " " if char == " " else
                           letter.upper() if bold else letter)
        return "".join(letters)

    inks = "".join(ink(row).rstrip(" ") + "\n" for row in s.rows)
    return grid("text", lambda c: c[0]) + f"# ink\n{inks}" + grid("fill", lambda c: ROLES[c[2]][0])


def references():
    return {f"{name}-{size}.txt": dump(draw(name, *wh)) for name in SCREENS for size, wh in SIZES.items()}


def runs(row):
    out = []
    for char, *style in row:
        if out and out[-1][1] == style:
            out[-1][0] += char
        else:
            out.append([char, style])
    return out


def show(name, light):
    size, column = shutil.get_terminal_size(), 2 if light else 1
    rgb = lambda role: ";".join(str(int(ROLES[role][column][i : i + 2], 16)) for i in (0, 2, 4))
    rows = ["".join(f"\x1b[0;{'1;' if bold else ''}38;2;{rgb(ink)};48;2;{rgb(fill)}m{text}"
                    for text, (ink, fill, bold) in runs(row))
            for row in draw(name, size.columns, size.lines).rows]
    sys.stdout.write("\x1b[?1049h\x1b[?25l\x1b[H" + "\r\n".join(rows))
    sys.stdout.flush()
    try:
        while True:
            time.sleep(60)
    except KeyboardInterrupt:
        sys.stdout.write("\x1b[0m\x1b[?25h\x1b[?1049l")


def page():
    slug = lambda role: role.replace(" ", "-")
    colors = lambda i: "".join(f"--{slug(r)}:#{v[i]};" for r, v in ROLES.items())
    def cell(text, style):
        ink, fill, bold = style
        css = f"color:var(--{slug(ink)})" + (f";background:var(--{slug(fill)})" if fill != "canvas" else "")
        # Emoji come from another font, so their width is fixed here.
        body = re.sub(f"[{YOU}{AGENT}]", lambda m: f"<u>{m[0]}</u>", html.escape(text))
        return f'<span style="{css}{";font-weight:700" if bold else ""}">{body}</span>'
    screens = "".join(
        f"<h2>{name}, {size}</h2><pre>"
        + "\n".join("".join(cell(*run) for run in runs(row)) for row in draw(name, *wh).rows)
        + "</pre>"
        for name in SCREENS for size, wh in SIZES.items())
    return f"""<!doctype html><meta charset=utf-8><title>Scope mockup</title><style>
body{{{colors(1)}background:var(--canvas);color:var(--text);font:14px system-ui;margin:24px}}
@media(prefers-color-scheme:light){{body{{{colors(2)}}}}}
pre{{font:13px/1.35 ui-monospace,Menlo,"DejaVu Sans Mono",monospace;overflow:auto;border:1px solid var(--rule);width:max-content;max-width:100%}}
pre span{{display:inline-block;height:1.35em;vertical-align:top}}
u{{display:inline-block;width:2ch;text-decoration:none;overflow:hidden;vertical-align:top}}</style>{screens}"""


def changes(folder, wanted):
    """Prints how the files in `folder` differ from the mockup, one grid row at a time."""
    found = False
    for name, want in wanted.items():
        path = folder / name
        have = path.read_text() if path.exists() else ""
        if have == want:
            continue
        found = True
        print(f"\n{name}")
        part, row = "", 0
        for a, b in itertools.zip_longest(want.splitlines(), have.splitlines(), fillvalue=""):
            if a.startswith("# "):
                part, row = a[2:], 0
                continue
            row += 1
            if a != b:
                print(f"  {part} row {row}\n    mockup  {a}\n    {folder.name:<7.7} {b}")
    return found


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("screen", nargs="?", choices=SCREENS)
    parser.add_argument("--light", action="store_true")
    for flag in ("--write", "--check", "--diff"):
        parser.add_argument(flag, action="store_true")
    parser.add_argument("--html", metavar="FILE")
    args = parser.parse_args()
    if args.html:
        Path(args.html).write_text(page())
    elif args.write:
        REFERENCE.mkdir(exist_ok=True)
        for name, text in references().items():
            (REFERENCE / name).write_text(text)
    elif args.check:
        if changes(REFERENCE, references()):
            sys.exit("\nRun `python3 design/tui/mockup.py --write` and commit the result.")
    elif args.diff:
        if not ACTUAL.exists():
            sys.exit("Run `cargo test screens_match` first.")
        sys.exit(1 if changes(ACTUAL, references()) else 0)
    elif args.screen:
        show(args.screen, args.light)
    else:
        parser.print_help()


if __name__ == "__main__":
    main()
