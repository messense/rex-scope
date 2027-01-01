# rex-scope

Symbol-first, agent-paired code review plugin for [Rex](https://www.superlogical.com/rex).

`rex-scope` focuses review one file and one symbol at a time, pairs with coding agents running in adjacent Rex panes (Claude Code, Codex, Antigravity, Pi, OpenCode, Crush, Vibe, Copilot), and uses Rex's native capabilities: `rex.ui.pick` quick open, exclusive key modes, `com.superlogical.viewer.file` context sync, floating layers, OSC 7501 status reporting, and OSC 7577 resume.

## Features

- **Tree-sitter changed-symbol tree:** drills into changed functions, structs, impls, classes, and Markdown headings while muting unchanged symbols. Defaults to Symbol Tree view on narrow panes (`< 72` columns, such as Rex for iOS).
- **Importance-sorted files:** sorts core source ahead of tests and config, and collapses lockfiles, snapshots, and generated files under a muted group.
- **Typed two-way review threads:** anchor `fix`, `question`, `explain`, `suggestion`, and `nit` threads to symbols and hunks. Read-only `explain` and `question` threads instruct agents to answer without editing files.
- **Safe agent dispatch:** checks `com.superlogical.terminal.program_status` before sending, queues comments when the agent is busy, uses atomic `rex send` input, and supports both CLI (`rex-scope reply`) and zero-permission scrollback fallback (`[T1 addressed] ...`).
- **Hunk-hashed reviewed marks and round interdiffs:** supports Git (private temporary index `git write-tree` snapshots) and Jujutsu (`jj` operation IDs) without touching your index or working tree.
- **Native Rex protocols:** emits OSC 7501 (`app=rex-scope`) for live tab/sidebar progress and blocked notifications, and OSC 7577 for restart-safe resume.

## Install

Build and install the binary:

```sh
cargo install --path .
```

Install the Rex Lua module (`~/.config/rex/rex_scope.lua`), watcher (`~/.config/rex/rex-scope-watch.lua`), `init.lua` wiring, and agent skill (`~/.agents/skills/rex-scope/SKILL.md`):

```sh
rex-scope install
rex config reload
```

## Shortcuts and CLI

- `Shift+Cmd+R`: toggle `rex-scope` beside the focused pane (`rex_scope_toggle`)
- `Option+Cmd+O`: open Rex's native `rex.ui.pick` palette across changed files and symbols (`rex_scope_quick_open`)
- Inside `rex-scope`: `j`/`k` move, `Enter` drill into symbol diff, `Esc` step back, `Space` toggle hunk-hashed reviewed mark, `c` comment, `x` ask read-only explain, `A` apply suggestion locally, `a` resolve, `R` reopen, `s`/`S` send/submit to agent, `d` threads drawer, `b` toggle Agent Review Brief, `o` sync native Rex file viewer, `Shift+Tab` cycle diff scopes, `?` help, `q` quit.

Agent commands:

```sh
rex-scope agent list
rex-scope reply T1 --status addressed -m "Replaced unwrap with ? and added test"
rex-scope brief --summary "Token expiry checks" --step "src/auth.rs:is_expired:Core overflow guard"
```

## License

MIT
