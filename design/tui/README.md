# TUI mockup

`mockup.py` draws Scope's main screens without Rust. Try a layout there first, agree on it, and then build it in `src/tui/render`. It needs only Python 3.10.

```sh
python3 design/tui/mockup.py review            # draw a screen in this terminal
python3 design/tui/mockup.py review --light
python3 design/tui/mockup.py --html mockup.html  # every screen on one page, to share
```

The screens are `review`, `symbols`, `compose`, `send`, `finish`, and `help`. The mockup and the Rust test both read the review they show from `scenario.json`.

## Change the design

1. Edit `mockup.py` and look at the screen in a wide and a narrow terminal, dark and light.
2. Run `python3 design/tui/mockup.py --write` to update `reference/`. Its diff shows the design change in text.
3. Change `src/tui/render` until `cargo test screens_match` passes.

When the test fails, compare the two row by row:

```sh
python3 design/tui/mockup.py --diff
```

CI runs `cargo test`, and `mockup.py --check`, which fails when `reference/` no longer matches the mockup.

## What the test compares

`src/tui/render/reference.rs` opens the scenario in the real app, presses the keys a person would press, and writes each screen to `target/tui-reference`. Each file holds three grids with one character per cell:

- `text` is what the cell shows.
- `ink` is the role of its color, such as `a` for the agent or `y` for you. Uppercase is bold, and `~` is code, whose colors belong to the highlighter.
- `fill` is the role of its background, such as `c` for a card or `+` for an added line. `.` is the terminal's own background.

`ROLES` in `mockup.py` lists every letter. The test compares roles and not exact colors, because Scope takes its colors from the terminal. Look at a color change in a real terminal.

To add a screen, write a function for it in `mockup.py` and add it to `SCREENS` there and in `reference.rs`.
