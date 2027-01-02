# rex-scope

A symbol-first, agent-paired code review TUI and plugin for [Rex](https://www.superlogical.com/rex), written in Rust.

`rex-scope` groups diffs by file importance and Tree-sitter symbol hierarchy, anchors review threads to code, and pairs with coding agents running in adjacent Rex panes.

![rex-scope in Rex: files grouped by the agent’s brief, a diff, and a comment with the agent’s reply under the line it is about](assets/review-demo.png)

## Features

- **Symbol-first diffs.** Browse changed functions, structs, impls, classes, configuration keys, and Markdown headings across 22 Tree-sitter grammars. Switch between Symbol Tree, Symbol Diff, and Unified or Split Full File Diff.
- **Two-way agent review loop.** Pair with coding agents in Rex (`claude`, `codex`, `agy`, `antigravity`, `gemini`, `opencode`, `pi`, `crush`, `vibe`, `copilot`). Curate feedback batches, separate read-only questions from actionable edits, and queue delivery safely while an agent is busy or has an unsent draft.
- **Walkthrough briefs and inline notes.** Render Markdown briefs with grouped review steps, `Start here` and `Skim` priorities, and anchored agent notes.
- **Git, Jujutsu, and GitHub pull requests.** Review `uncommitted`, `branch`, `last-commit`, `commit`, `last-turn`, and `interdiff` scopes without modifying your index or working tree. Switch Git worktrees or submodules in place and inspect GitHub pull requests through `gh`.
- **Search, LSP, and editor handoff.** Open any repository file with `Ctrl+P`, search changed files or the worktree, inspect LSP hover and definitions, sync Rex's read-only file viewer, or jump into `$EDITOR` and external diff tools.
- **Native Rex integration.** Match Rex terminal colors, also when they switch between light and dark, and reopen the review where you left it after Rex restarts. Expose Rex command palette actions, emit OSC 7501 status and OSC 7577 resume metadata, and use keyboard or mouse controls on macOS, Linux, and Windows.

## Installation

Install the `rex-scope` binary, then [connect it to Rex](#connect-to-rex).

### Prebuilt binaries

The release installers download the latest [GitHub release](https://github.com/messense/rex-scope/releases/latest) for your platform into `$CARGO_HOME/bin` (usually `~/.cargo/bin`).

**macOS and Linux**

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/messense/rex-scope/releases/latest/download/rex-scope-installer.sh | sh
```

**Windows PowerShell**

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/messense/rex-scope/releases/latest/download/rex-scope-installer.ps1 | iex"
```

### Build from crates.io or source

With Rust and a C and C++ compiler installed, install the [rex-scope crate](https://crates.io/crates/rex-scope):

```sh
cargo install rex-scope --locked
```

To build from a local checkout, run `cargo install --path . --locked`.

The default build enables `extra-languages` for all 22 Tree-sitter grammars, `kitty-images` for inline raster image diffs and Markdown previews, and `svg-preview` for `.svg` diffs and fenced `svg` blocks. Pass `--no-default-features` to either Cargo command for a smaller build with Rust, JavaScript, TypeScript, TSX, Go, Python, and Markdown heading navigation.

### Connect to Rex

Install the Rex Lua plugin, idle watcher, `init.lua` setup block, and agent skill, then reload Rex:

```sh
rex-scope install
rex config reload
```

`rex-scope install` writes four files into your Rex config directory (`$XDG_CONFIG_HOME/rex`, `%APPDATA%\rex` on Windows, or `~/.config/rex`) and your home skill directory:

- `rex_scope.lua` registers Rex actions, the `scope` key mode, and OS-aware default shortcuts.
- `rex-scope-watch.lua` notes when a linked agent starts a turn. When the agent becomes idle, it flushes queued feedback and harvests fallback replies.
- `init.lua` receives an idempotent `-- BEGIN rex-scope` and `-- END rex-scope` setup block.
- `~/.agents/skills/rex-scope/SKILL.md` provides the review protocol for coding agents.

You can preview changes, update plugin files without touching `init.lua`, customize placement or keybindings, or remove the integration later:

```sh
rex-scope install --dry-run
rex-scope install --plugin-only
rex-scope install --placement tab-viewer --key "ctrl+shift+r"
rex-scope uninstall
```

Supported `--placement` values are `right` (default), `down`, `layer`, `tab`, and `tab-viewer`.

## Quickstart

1. Open a terminal pane inside a Git or Jujutsu repository in Rex.
2. Toggle `rex-scope` beside your pane with `Shift+Cmd+R` on macOS or `Ctrl+Shift+R` on Linux and Windows. You can also run `rex-scope view` directly in a terminal.
3. Move through files and symbols with `j` and `k`, or click them directly. Press `Enter` to expand a symbol in place, `f` or `3` for File diff, and `|` to switch between Unified and Split layouts.
4. Press `c` to start a `fix` thread, `Q` for a read-only `question`, or `x` for Instant Explain. In the editor, press `Tab` to change intent, `Shift+Enter` or `Ctrl+J` for a newline, `Enter` to save a local draft, or `Cmd+Enter` or `Ctrl+Enter` to send immediately. Without a linked agent, sending opens Preview.
5. Press `p` to review pending drafts in Preview. Press `Space` to include or exclude items, then press `Enter` to send them to the linked agent, `s` to only paste them, or `y` to copy the batch to your clipboard.
6. Press `n` to go through the replies, and `a` to resolve a thread. When every change is reviewed, Scope shows what is still open, and `Enter` closes the review.

## Core workflows

### Navigating diffs and tracking progress

- **Turns.** The first row says whose turn it is, such as `Codex replied, 2 to check`, next to your review progress. Click it to open the threads or the send preview it names. 🧑 and 🤖 mark what you and the agent wrote.
- **File rail and grouping.** With a Brief, files appear under `Start here`, `Then`, and `Skim`, in the order the agent suggests. Otherwise they appear in folders, and core source files appear ahead of tests and configuration. Lockfiles, snapshots, and generated assets stay under a muted group (`M` toggles them). Press `gt` to show or hide test files in Changes (saved per repository unless using `--no-persist`). Narrow panes (`< 96` columns) collapse the rail into a clickable `Files` tab.
- **Languages and symbols.** With default features, `rex-scope` parses symbols and syntax for Bash, C, C++, C#, CUDA, Go, Java, JavaScript, Kotlin, Lua, PHP, Python, Ruby, Rust, Swift, TypeScript, TSX, and Zig. Configuration navigation covers HCL (`.hcl`, `.tf`, `.tfvars`, `.tofu`, `.tofuvars`), TOML, YAML, and JSON. Markdown uses heading navigation, and other text files use fallback highlighting. Changed lines outside every symbol, such as imports, are listed as `lines` entries, so they can be reviewed too.
- **Diff scopes.** Press `v` for the scope menu, `B` to compare against a branch, `C` to pick a commit, or `gv` / `gV` to cycle scopes (`uncommitted`, `branch`, `last-commit`, `commit`, `last-turn`, and `interdiff`). `last-turn` shows what changed since the linked agent last started working, and `interdiff` what changed since you last sent comments. In the Git commit picker (`C`), press `Space` on one commit and `Enter` on another (`Ctrl+Space` while filtering) to compare two trees. The CLI also accepts `--commit A..B`.
- **Folding and context.** Press `Z` or click the file header to fold or unfold all visible hunks or symbols. Press `Enter` on a hunk header or click it to toggle that hunk. Press `Left`, `Backspace`, or `Delete` inside a hunk to fold it, and `Right` on its header to expand it. When there is nothing left to fold or expand, `Left` and `Right` switch between the file rail and the main pane. On an unchanged context gap, press `e` to reveal up to 10 lines, `Enter` to expand the full gap, or `E` to toggle all context.
- **Reviewed marks and filtering.** Press `Space` to mark a symbol, file, or folder as reviewed, or `V` to mark the active file. Marks hash file content and invalidate automatically when the code changes. Use `g]` and `g[` to move between unreviewed items, `gA` to auto-advance after marking, and `gU` to hide reviewed files while keeping unresolved threads visible. Type `g/` to filter the Changes rail with space-separated fragments and `!` exclusions (for example, `src/ tests/ !generated`).
- **Paging.** `PageUp` and `PageDown` scroll a page, and `Ctrl+U` and `Ctrl+D` half a page. Clicking a line never scrolls the view, and switching back to a file returns to where you left it.
- **Jump history.** Press `gb` and `gF` (or `Alt+Left`/`Alt+b` and `Alt+Right`/`Alt+f`) to move backward and forward across searches, definitions, notes, and walkthrough steps.

### Exploring the repository, LSP, and external tools

- **All Files and search.** Press `4` to switch between Changes and All Files (when a Brief is expanded, number keys jump to Brief steps first). Press `Ctrl+P` to open any file or symbol in the repository, including PNG, JPEG, WebP, GIF, BMP, and ICO image assets. Press `Ctrl+G` to search worktree text (`Alt+C` toggles case sensitivity), `Ctrl+F` to search the active file, or `/` to search changed files (`Alt+D` limits results to changed lines). Step through matches with `}` and `{`, jump between hunks with `(` and `)`, or type `:42` to jump to line 42.
- **Inline binary image diffs.** Terminals with Kitty Graphics Protocol support (including Rex) render changed raster images inline with aspect-correct scaling. Wide panes show `Before` and `After` side by side, while narrow splits stack them. Press `m` (or click a mode pill) on a modified image to cycle through `Compare`, `Pixel Diff`, `After`, and `Before`. Press `+` or `=` to zoom in up to `800%`, `-` to zoom out, `Alt+Arrows` (or `Alt+b`/`Alt+f`) to pan while zoomed, and `0` to reset. Terminals without Kitty graphics or with `NO_COLOR=1` display image format, pixel dimensions, byte size deltas, and the `o` Rex viewer shortcut.
- **Markdown preview and inline Mermaid diagrams.** Press `m` to preview a Markdown file. Standalone repository-local `![alt](rel/path)` images and fenced `mermaid` and `svg` diagrams render inline in Kitty-capable terminals and fall back to metadata or fenced code elsewhere (including under `NO_COLOR=1` or without a JS runtime). Mermaid diagrams render asynchronously in Markdown preview, expanded Briefs, and pull request descriptions using bundled Pele (`bun` or `node`) or a custom `[markdown] mermaid_command`. Remote `http://` and `https://` images render as clickable `[Image: alt]` links without external fetches. Comments and questions still anchor to the underlying source line, including on rendered Mermaid diagrams. Click or press `Enter` on a link to open it, or press `m` or `Esc` to return to source. In source code, use `Ctrl+click` on a web link.
- **SVG preview.** `.svg` files open as XML diffs first so you can read markup and leave line-anchored comments. Press `m` on an `.svg` file to toggle visual `Compare`, `Pixel Diff`, `After`, and `Before` previews. Press `Tab` to cycle modes, or press `m` or `Esc` to return to the XML diff. Fenced `svg` blocks also render inline in Markdown preview.
- **Worktrees and submodules.** In Git repositories, press `W` to switch to another worktree, an initialized submodule, or its parent repository without changing branches.
- **LSP navigation.** Press `K` for hover documentation and references, `gd` or `F12` for Go to Definition, and `Ctrl+T` or `Alt+Left` to jump back. You can keep reviewing while the language server answers, or press `Esc` to cancel. Built-in LSP support covers `rust-analyzer`, `typescript-language-server`, `gopls`, `basedpyright-langserver`, `pyright-langserver`, `ty`, and `lua-language-server`.
- **Rex file viewer and external editors.** Press `o` to open or sync Rex's read-only `com.superlogical.viewer.file` pane beside `rex-scope`. Press `D` to open an external diff using `$REX_SCOPE_DIFF_EDITOR` or `$EDITOR` (historical scopes use read-only temporary snapshots). Press `Shift+O` to open the working-tree file at the current line in `$EDITOR` (opens in a sibling split pane inside Rex, Herdr, or tmux, or suspends the TUI in plain terminals).

### Reviewing with coding agents

- **Anchoring feedback.** Comment on a single line (`c`), a multi-line range (`Shift+Up`, `Shift+Down`, `J`, or gutter drag), a hunk header (`c`), or the whole file (`gf`, including binaries). When code changes on disk, `rex-scope` re-anchors threads by symbol and snippet.
- **Read-only versus actionable intents.** `explain` and `question` threads instruct the agent to answer without editing code (`--status explained` or `--status needs_human`). `fix`, `suggestion`, and `nit` threads allow code changes (`--status addressed`). Only the human reviewer resolves threads (`a`) or applies suggestions locally (`A`).
- **Editing text.** Comments, notes, search and filters share the same keys: arrows, `Home`, `End`, `Alt+Left` and `Alt+Right` by word, `Ctrl+W` to delete a word, and `Ctrl+U` and `Ctrl+K` to delete to the start or end of the line. `Esc` or `Ctrl+C` cancels a comment, and `U` recovers it.
- **Suggestions.** `A` replaces the selected lines only while they still hold the code the suggestion was written for.
- **Managing drafts and Preview.** Open the Threads drawer with `d`, then press `e` to edit or `D` to delete an unsent draft. Press `U` to recover the last deleted or cancelled draft. An unfinished comment also survives when Scope closes or Rex restarts. Press `p`, `s`, or `S` to open Preview for pending drafts and reopened threads. Inside Preview, press `Space` to toggle inclusion, `A` to select all, `l` to show or hide details, `e` to attach an overall note, `v` to cycle an optional verdict (`Approve`, `Approve with notes`, `Request changes`), `@` to pick a target agent, or `y` to copy the selected batch without sending. `Enter` sends the batch, and without a linked agent it opens the agent picker first.
- **Safe delivery and queuing.** Inside Preview, press `Enter` or `S` to submit the batch to the linked agent pane, or `s` to only paste it. After pasting, press `S` from the review to submit the verified prompt. If the agent is busy or has unsent input in its composer, press `Q` to queue delivery. `rex-scope-watch.lua` flushes queued work once the agent becomes idle, or you can press `f` in the agent picker (`@`) to flush it manually. Large batches include `rex-scope agent list --review <id> --threads ...` so the agent reads only the selected threads.
- **Inline threads and drawer.** Press `t` to hide or show all inline threads in the diff while keeping the drawer (`d`), thread counts, and agent notes available. Resolved threads fold to their header. Press `Enter` on a resolved thread to expand or collapse it, or `R` to reopen it.
- **Re-review after a request.** Press `gR` to compare a request snapshot against the current checkout without changing your active diff scope. Press `[` and `]` to switch rounds and `r` to refresh. Select a thread and press `Enter` to inspect the request, latest reply, and matching diff hunks, then press `t` to jump to the thread in the review.

### Walkthrough briefs and agent notes

Agents can attach a Markdown walkthrough brief and inline annotations to guide your review.

- **Briefs and walkthroughs.** Press `b` to expand or collapse the Brief, scroll it with `Alt+Up` and `Alt+Down`, and jump to steps with `1` through `9` or by clicking. Press `gw` and `gW` to step forward and backward through the full walkthrough, including grouped steps beyond nine. Press `I` to filter the file list to `Start here` items.
- **Agent notes.** A diamond beside a symbol marks an inline note. Notes start hidden and do not change review progress or outgoing threads. Press `ga` to show or hide notes, `gn` and `gN` to jump between them, `gq` to start a question quoting the focused note, and `gx` to dismiss it.

Agents can inspect the patch-free review outline first, then publish a grouped walkthrough or inline notes using the exact review and symbol IDs:

```sh
rex-scope review outline --review "$id" --json
rex-scope agent brief --review "$id" --summary "Review the launch path" --walkthrough steps.json
rex-scope agent note add --review "$id" --file src/main.rs --symbol main --kind rationale -m "Keep command routing in one place."
rex-scope agent note import --review "$id" notes.json
```

Each entry in `steps.json` requires a repo-relative `file` and a `note`, with optional `group` and `symbol` fields:

```json
[
  {"group": "Startup", "file": "src/main.rs", "symbol": "main", "note": "Follow command dispatch."},
  {"group": "Startup", "file": "src/tui/mod.rs", "note": "Check how the review resumes."}
]
```

`note import` reads a JSON array from a file or stdin. Each object takes `file`, `message`, an optional `kind` (`rationale`, `risk`, `trade-off`, or `verification`), and at most one target (`symbol`, a 1-based `hunk`, or `line` with an optional inclusive `end_line` in the same hunk). Omit the target for a file-level note.

### GitHub pull requests

Install [GitHub CLI](https://cli.github.com/) and authenticate with `gh auth login` (or `gh auth login --hostname github.example.com` for GitHub Enterprise Server).

- **Worktree-free PR review.** Run `rex-scope pr` (grouped PR list), `rex-scope pr 42` / `rex-scope pr https://github.com/owner/repo/pull/42`, `rex-scope pr list [--json]`, or `rex-scope review create --pr 42` to fetch a pull request into `refs/rex-scope/pull/42/{head,base}` and open it in `pull-request` scope without touching `HEAD`, the index, or a dirty working tree. Working-tree mutations (`A`, `Shift+O`, commit staging) are guarded while in PR scope.
- **Grouped PR picker.** Press `P` to inspect the current branch's PR, or `L` inside `P` (or `v` → `Pull request…`) to browse PRs grouped into `This branch`, `Review requested`, and `Mine` with live filtering. When the current branch has no PR, `P` opens the picker automatically. Pressing `Enter` opens cached PR refs immediately and refreshes in the background.
- **Multi-round PR re-review.** While reviewing a PR, press `gR` to open "Since your last review" showing fast-forward, force-push, or base-branch rebase detection, substantive changed lines (excluding muted and formatting-only files), open-comment trends, invalidated reviewed marks, and per-comment dispositions. Press `Enter` to jump to an item, or `b` to checkpoint the current PR head.
- **Three-tier thread visibility and idempotent posting.** All new threads start **private** (agent-only) so local questions, explanations, and agent replies never leak to GitHub. In the Threads drawer (`d`) or Send Preview (`p`), press `G` to toggle a draft between `private` and `GH draft`. Inside Send Preview (`p`), press `Ctrl+G` and confirm to post selected `GH draft` threads idempotently to the pull request. Multi-line selections inside one hunk post as inline comments, selections spanning multiple hunks or outside diff hunks fall back cleanly to quoted PR comments, and retries skip already-posted comments.
- **Checks, actions, and rate-limit hygiene.** Inside `P`, press `/` to load another PR by number (`42` or `#42`) or HTTPS URL, `n`/`N` to step through inline comments, `Enter` on a CI check row to inspect its Actions job log inline (with live tailing while pending), `R` to confirm a rerun, `A` to approve, `C` to comment or request changes (`Tab` toggles), or `M` to confirm a merge (`Tab` cycles `Squash`, `Merge`, and `Rebase`). Every GitHub write requires confirmation. Background PR and CI polling uses `ETag` conditional requests, backs off automatically when GitHub rate limits are low, and pauses after 10 minutes of inactivity until your next input.

## Shortcuts

### Rex global shortcuts and actions

| Action | macOS | Linux and Windows | Rex action name |
| --- | --- | --- | --- |
| Toggle Rex Scope | `Shift+Cmd+R` | `Ctrl+Shift+R` | `rex_scope_toggle` |
| Rex Quick Open | `Option+Cmd+O` | `Ctrl+Alt+O` | `rex_scope_quick_open` |
| Choose placement | Command palette | Command palette | `rex_scope_choose_placement` |
| Open Rex viewer | `scope/v` | `scope/v` | `rex_scope_open_viewer` |
| Open Threads | Command palette | Command palette | `rex_scope_open_threads` |
| Toggle Inline Threads | Command palette | Command palette | `rex_scope_toggle_inline_threads` |
| Toggle Agent Notes | Command palette | Command palette | `rex_scope_toggle_agent_notes` |

Toggle closes the focused review, or the one for the current checkout, and leaves reviews of other repositories open. Quick Open sends an open review to the file or symbol you pick and keeps a comment you were writing, which `U` recovers.

The three live actions (`Open Threads`, `Toggle Inline Threads`, and `Toggle Agent Notes`) map to `d`, `t`, and `g a` in the focused local Scope review on macOS and Linux. Finish any open popup, input, or key sequence before invoking them. On remote sessions, use the TUI shortcuts directly.

### TUI shortcuts

Press `?` for the keys that matter on the current row, `?` again for all shortcuts, and `/` to find one by key or description.

| Category | Keys | Action |
| --- | --- | --- |
| Navigation | `j`, `k`, `Up`, `Down`, `PageUp`, `PageDown`, `Ctrl+U`, `Ctrl+D`, `gg`, `G`, `Home`, `End` | Move cursor, scroll a page or half a page, jump to top or bottom |
| Hierarchy and views | `Enter`, `l`, `Right`, `h`, `Left`, `Backspace`, `Delete`, `Tab`, `f`, `1`, `2`, `3`, `F` | Expand, collapse, or switch pane, open file diff, switch view mode |
| Diff display | `\|`, `Z`, `e`, `E`, `u`, `[`, `]`, `z`, `M`, `gt` | Unified or Split, fold file, expand gap or all context, unchanged symbols, previous or next file, toggle rail, muted files, test files |
| Long lines | `w`, `g~`, `H`, `L`, `0`, `<`, `>` | Toggle wrap, reset adaptive wrap, pan horizontally, reset pan, resize file rail |
| Explore | `4`, `Ctrl+G`, `Ctrl+F`, `:`, `(`, `)`, `m`, `W`, `D`, `P` | All Files, worktree search, find in file, go to line, jump hunks, Markdown preview or image view mode, switch checkout, external diff, pull request |
| Review navigation | `g]`, `g[`, `gA`, `gU`, `g/`, `gb`, `gF` | Next or previous unreviewed, auto-advance, hide reviewed, path filter, jump history |
| Guidance | `b`, `1`..`9`, `Alt+Up`, `Alt+Down`, `I`, `gw`, `gW`, `ga`, `gn`, `gN`, `gq`, `gx`, `gR` | Toggle Brief, jump step, scroll Brief, Start here filter, walkthrough steps, toggle or jump notes, ask or dismiss note, re-review |
| Search, scopes, and LSP | `Ctrl+P`, `/`, `}`, `{`, `v`, `B`, `C`, `gv`/`gV`, `K`, `gd`, `F12`, `Ctrl+T` | Quick Open, changed-file search, next or previous match, scope menu, branch, commit, cycle scope, LSP hover, definition, jump back |
| Selection and drafts | `Shift+Up`, `Shift+Down`, `J`, `Esc`, `gf`, `d` then `e` or `D`, `U`, `p`, `y` | Multi-line range, clear range, file comment, edit or delete draft, recover draft, Preview, copy selected |
| Threads and marks | `Space`, `V`, `c`, `Q`, `x`, `n`, `N`, `d`, `t`, `a`, `A`, `R` | Mark reviewed, mark file, comment, question, Explain, next or previous thread, drawer, toggle inline threads, resolve, apply suggestion, reopen |
| Agent and files | `S`, `s`, `@`, `o`, `O`, `r`, `?`, `q` | Preview or submit pasted prompt, Preview, agent picker, Rex viewer, `$EDITOR`, reload, help, quit |

Code wraps between words automatically when the code column is narrower than 100 columns, and shrinking the viewport switches Split diffs to Unified until both sides fit. A manual wrap toggle (`w`) lasts until `g~` or session exit.

Mouse controls support clicking header pills, tabs, file rail items, reviewed marks, Brief steps, inline thread actions, and modal buttons. Click or drag the line-number gutter to anchor a comment, right-click for Instant Explain, drag across code to copy text, drag the rail divider to resize it, or hold `Shift` or `Option` to select native terminal text.

## CLI reference

### Launch the TUI

`view` is the default subcommand when you run `rex-scope` without arguments:

```sh
rex-scope view [--cwd DIR] [--agent-block BLOCK] [--file PATH] [--symbol NAME] [--scope SCOPE] [--pr NUMBER] [--review ID]
rex-scope view --no-persist [--cwd DIR] [--scope SCOPE] [--pr NUMBER]
rex-scope pr [NUMBER|#NUMBER|URL] [--cwd DIR] [--agent-block BLOCK] [--file PATH] [--symbol NAME] [--no-persist]
rex-scope pr list [--cwd DIR] [--json]
```

`view` resumes the most recently updated active review for the current checkout and branch (matching `--scope` if passed), or creates one if none exists. Pass `--no-persist` for an in-memory review that discards marks and drafts on exit. That flag conflicts with `--review` and `--agent-block`. With `--review` and no `--file` or `--symbol`, `view` returns to the line you left and reopens an unfinished comment. Rex runs this command when it restores a session.

### Manage reviews

```sh
rex-scope review create [--cwd DIR] [--name NAME] [--scope SCOPE] [--base REF | --commit REF | --pr NUMBER] [--json]
rex-scope review list [--cwd DIR] [--all-repos] [--json]
rex-scope review outline --review ID [--json]
rex-scope review show ID [--json]
rex-scope review edit ID --name NAME
rex-scope review complete ID
rex-scope review archive ID
rex-scope review reopen ID
rex-scope review delete ID
```

`review create` starts a separate review even when an active one exists. It defaults to `uncommitted`. `--base REF` implies `branch` scope, and `--commit REF` (including Git ranges `A..B`) implies `commit` scope. Completed and archived reviews remain readable by ID and can be made active again with `review reopen`.

### Inspect status and diagnostics

```sh
rex-scope status [--cwd DIR] [--review ID] [--json]
rex-scope doctor [--json]
rex-scope config <path|keys|check>
rex-scope plan [--wait | --print] [--reply-to PANE] [--result PATH] [--title NAME] FILE.md
rex-scope skill <setup|show|status>
```

### Agent commands

All agent-invoked workflow commands live under `rex-scope agent` (documented in `rex-scope skill show`):

```sh
rex-scope agent list [--review ID] [--threads T1,T3] [--all] [--json]
rex-scope agent reply T1 --review ID --status <in_progress|addressed|explained|needs_human> -m "Summary"
rex-scope agent brief --summary "Summary" [--walkthrough steps.json | --step ...] [--focus ...] [--low ...] [--risk ...] [--check ...]
rex-scope agent note <add|import|list|dismiss> --review ID ...
rex-scope agent propose [--review ID] [--file JSON]
rex-scope agent propose <list|clear> [--review ID] [--json]
rex-scope agent start T1 [--review ID]
rex-scope agent turn [--cwd DIR] [--review ID]
rex-scope agent flush-queued [--review ID] [--block BLOCK] [--submit]
rex-scope agent harvest [--review ID] [--block BLOCK]
rex-scope agent status [--review ID] [--json]
```

Rex plugin and block-host plumbing (`action`, `pick`, `repos`, `rex-block`, `inbox`) lives under the hidden `rex-scope internal` namespace.

## Configuration

### User `config.toml`

`rex-scope` reads optional user settings from `$XDG_CONFIG_HOME/rex-scope/config.toml` (falling back to `~/.config/rex-scope/config.toml`, or `%APPDATA%\rex-scope\config.toml` on Windows):

```toml
[diff]
scrolloff = 5

[markdown]
# Optional external Mermaid-to-SVG command (Mermaid source on stdin, SVG on stdout)
# mermaid_command = ["mmdc", "-i", "-", "-o", "-"]

[keys]
next_file = "ctrl+n"
open_editor = ["alt+e", "ctrl+e"]
toggle_muted = [] # unbind

[keys.layout]
"йцукенгшщзхъфывапролджэячсмитьбю" = "qwertyuiop[]asdfghjkl;'zxcvbnm,."
```

Rebound and unbound keys take effect in dispatch, footer hints, and `?` Help. `[keys.layout]` maps non-Latin key presses outside text inputs so shortcuts work without switching OS input sources.

Manage and validate your config from the CLI:

```sh
rex-scope config path   # print the resolved config.toml path
rex-scope config keys   # print a commented [keys] reference for every action
rex-scope config check  # validate syntax, action names, chords, and layouts
```

### Rex `init.lua`

`rex-scope install` adds a managed block to your Rex `init.lua`:

```lua
local rex_scope = require("rex_scope")
rex_scope.setup({
  binary = "rex-scope",
  placement = "right", -- "right", "down", "layer", "tab", or "tab_viewer"
  ratio = 0.5,
  -- key = "shift+cmd+r", -- string, list, per-OS table ({ macos = ..., linux = ..., windows = ... }), or false
  -- quick_open_key = "alt+cmd+o",
  -- resume = false, -- do not reopen reviews when Rex restores a session
})
```

### Environment variables

- **`$EDITOR`.** Required for `Shift+O` and used as the fallback for `D`. Supports quoted paths and arguments (for example `EDITOR="nvim -u NONE"` or `EDITOR="code --wait"`). `rex-scope` ignores `$VISUAL`.
- **`$REX_SCOPE_DIFF_EDITOR`.** Overrides `$EDITOR` for external diffs (`D`), such as `code`, `nvim`, or `vimdiff`.
- **`$XDG_STATE_HOME`.** Stores per-repository review state under `$XDG_STATE_HOME/rex-scope` (default `~/.local/state/rex-scope`). Share a custom value between `rex-scope` and the linked agent to isolate temporary reviews.
- **`$REX_CONFIG`, `$XDG_CONFIG_HOME`, and `%APPDATA%`.** Override the Rex configuration directory used by `rex-scope install` and `rex-scope uninstall`.

## Development

Run the checks that CI enforces:

```sh
python3 design/tui/mockup.py --check
lua5.4 tests/actions.lua
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

TUI layout changes start in `design/tui/mockup.py` before editing Rust rendering code. See [design/tui/README.md](design/tui/README.md) for the mockup workflow.

## License

MIT
