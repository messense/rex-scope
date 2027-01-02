# AGENTS.md

Instructions for coding agents working in `rex-scope`.

## TUI changes start in the mockup

Update the TUI mockup before editing Rust rendering code in `src/tui/`.

1. Edit `design/tui/mockup.py`, and `design/tui/scenario.json` when the change needs new review data.
2. Regenerate the reference grids:

	python3 design/tui/mockup.py --write

3. Implement the change in `src/tui/` and, when scenario setup or screens change, in `src/tui/render/reference.rs`.
4. Run `cargo test screens_match_the_mockup` until every screen matches cell for cell. Run `python3 design/tui/mockup.py --diff` to inspect mismatches.

See `design/tui/README.md` for interactive mockup preview commands and color role rules.

## CLI command grouping

Keep top-level `rex-scope` commands focused on human users in `src/main.rs`:

- **Human top-level commands:** `view`, `pr`, `plan`, `review`, `status`, `agent`, `config`, `doctor`, `install`, `uninstall`, `skill`.
- **Agent-invoked workflow commands (`rex-scope agent`):** `list`, `reply`, `brief`, `note`, `propose`, `start`, `turn`, `flush-queued`, `harvest`, `status`.
- **Rex plugin and host plumbing (hidden `rex-scope internal`):** `action`, `pick`, `repos`, `rex-block`, `inbox`.

Place any new agent-only subcommand under `rex-scope agent` and any new plugin/editor/host plumbing under `rex-scope internal` rather than adding top-level commands.

## Verification

Run the checks that CI enforces in `.github/workflows/ci.yml`:

- Mockup reference check: `python3 design/tui/mockup.py --check`
- Rust lint: `cargo clippy --locked --all-targets -- -D warnings`
- Rust tests: `cargo test --locked`
- Feature-gated builds: rerun `clippy` and `test` with `--no-default-features` when editing `kitty-images`, `svg-preview`, or `extra-languages` code
- Lua plugin tests: `lua5.4 tests/actions.lua` when editing `lua/` or `scripts/`

## Layout

- `design/tui/`: Python TUI mockup (`mockup.py`), shared fixture (`scenario.json`), and `reference/` cell grids.
- `src/tui/`: Ratatui state (`mod.rs`), rendering (`render.rs`, `render/`), and mockup parity test (`render/reference.rs`).
- `src/symbols.rs`, `src/vcs.rs`, `src/store.rs`: tree-sitter symbol extraction, Git and Jujutsu diff loading, and saved review state.
- `lua/`, `scripts/`, `tests/actions.lua`: Rex Lua plugin, status watcher, and Lua test suite.
