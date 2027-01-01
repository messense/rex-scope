# rex-scope

A symbol-first, agent-paired code review TUI and plugin for [Rex](https://www.superlogical.com/rex), written in Rust.

`rex-scope` organizes diffs by file importance and Tree-sitter symbol hierarchy, anchors review threads to exact code lines, and pairs with coding agents running in adjacent Rex panes.

![rex-scope review interface showing file tree, Agent Review Brief, symbol hierarchy, and inline diff preview](assets/review-demo.png)

## Highlights

- **Symbol-first navigation.** Inspect changed functions, structs, impls, classes, and Markdown headings in place, expand symbols inline, or switch between Symbol Tree, Symbol Diff, and Full File Diff (`Unified` and `Split`).
- **Two-way agent review loop.** Pair with coding agents in Rex (`claude`, `codex`, `agy`, `gemini`, `opencode`, `pi`, `crush`, `vibe`, `copilot`), accumulate drafts or send immediately, run read-only Instant Explain, and read wrapped multi-line replies inline.
- **Safe delivery and draft protection.** Check agent activity via `program_status`, offer explicit queuing when the agent is busy or has an unsent draft in its composer, flush queued threads once idle through `rex-scope-watch.lua`, and submit pasted batches without duplicate sends.
- **Agent Review Brief and salience.** Render Markdown briefs with headings, lists, links, and syntax-highlighted fenced code blocks, jump to recommended steps with `1` through `9`, and separate `Focus` and `Low` priority signals from manual reviewed marks.
- **Search, LSP, and file handoff.** Open any repository file with `Ctrl+P`, search changed files with `/`, inspect LSP hover and references (`K`) or go to definition (`gd` or `F12`), sync Rex's built-in read-only file viewer (`o`), or edit the working-tree file in `$EDITOR` (`O`).
- **Git and Jujutsu support.** Review `uncommitted`, `branch`, `last-commit`, specific `commit`, `last-turn`, and `interdiff` scopes using private Git index snapshots or `jj` operations without modifying your index or working tree.
- **GitHub pull requests.** Press `P` for the current branch’s PR, checks, reviews and inline comments. Jump from a comment to local code. GitHub CLI selects GitHub.com or GitHub Enterprise Server from your checkout.
- **Native Rex integration.** Follow Rex terminal colors automatically, update panel and tab titles with live review context, emit OSC 7501 status and OSC 7577 resume metadata, and support both keyboard and mouse controls across macOS, Linux, and Windows.

## Installation

Choose one way to install the CLI, then [connect it to Rex](#connect-to-rex).

### Prebuilt binaries via cargo-dist

The installers download the latest [GitHub release](https://github.com/messense/rex-scope/releases/latest) for your platform and place `rex-scope` in `$CARGO_HOME/bin` (usually `~/.cargo/bin`).

**macOS and Linux**

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/messense/rex-scope/releases/latest/download/rex-scope-installer.sh | sh
```

**Windows PowerShell**

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/messense/rex-scope/releases/latest/download/rex-scope-installer.ps1 | iex"
```

### Build from crates.io

With Rust and a C/C++ compiler installed, build the latest [rex-scope crate](https://crates.io/crates/rex-scope).

```sh
cargo install rex-scope --locked
```

To build from a local checkout, run `cargo install --path . --locked`. The default build includes all 22 Tree-sitter grammars. Add `--no-default-features` to either Cargo command for a smaller build with Rust, JavaScript, TypeScript, TSX, Go, Python, and Markdown heading navigation.

### Connect to Rex

Install the Rex Lua plugin, idle watcher, `init.lua` wiring, and agent skill, then reload Rex:

```sh
rex-scope install
rex config reload
```

`rex-scope install` writes four files using your platform config path (`$XDG_CONFIG_HOME/rex`, `%APPDATA%\rex` on Windows, or `~/.config/rex`):

- `rex_scope.lua` (Rex actions, `scope` key mode, and OS-aware default shortcuts)
- `rex-scope-watch.lua` (auto-flush and scrollback reply harvester on agent idle)
- `init.lua` (idempotent `-- BEGIN rex-scope` / `-- END rex-scope` block)
- `~/.agents/skills/rex-scope/SKILL.md` (agent protocol instructions)

Preview changes without writing files, customize default placement, or uninstall later:

```sh
rex-scope install --dry-run
rex-scope install --placement tab-viewer --key "ctrl+shift+r"
rex-scope uninstall
```

Supported `--placement` values are `right` (default), `down`, `layer`, `tab`, and `tab-viewer`.

## Quickstart

1. Open a terminal pane inside a Git or Jujutsu repository in Rex.
2. Toggle `rex-scope` beside your current pane with `Shift+Cmd+R` on macOS or `Ctrl+Shift+R` on Linux and Windows. You can also start it directly from a shell:

   ```sh
   rex-scope view
   ```

3. Move through files and symbols with `j` and `k` (or click directly). Press `Enter` to expand a symbol in place, `f` or `3` for Full File Diff, and `|` to toggle Unified and Split layouts.
4. Press `c` to add a `fix` thread, `Q` for a read-only `question`, or `x` for Instant Explain. The editor opens directly below the selected code. Use `Tab` to change intent, `Shift+Enter` for a newline, `Enter` to save a local draft, or `Cmd+Enter` / `Ctrl+Enter` to send to the linked agent. Without a linked agent, the draft opens in Preview.
5. Press `p` to preview pending feedback. Check the destination, use `Space` to change what’s included, then press `s` to paste or `S` to submit. Use `y` to copy instead.

## Workflows

### Review views and diff scopes

- **Folding.** Press `Z` or click the file title to fold or unfold all visible hunks in a diff, or all visible symbols in the tree. Click a hunk header or press `Enter` on it to toggle just that hunk. Use `←` or `Backspace` inside a hunk to fold it and `→` on its header to expand it. Comments stay visible. Folds are local to the pane and leave review marks unchanged.
- **File rail and importance grouping.** Core source files appear ahead of tests and configuration, while lockfiles, snapshots, and generated assets stay under a muted group (`M` toggles visibility). Narrow desktop panes (`< 96` columns) collapse the file rail into a clickable `[Files z]` toggle.
- **Tree-sitter symbols and highlighting.** Browse declarations in Bash, C, C++, C#, CUDA (`.cu`, `.cuh`), Go, Java, JavaScript, Kotlin, Lua, PHP, Python, Ruby, Rust, Swift, TypeScript, TSX, and Zig. For configuration files, navigate HCL blocks and attributes (`.hcl`, `.tf`, `.tfvars`, `.tofu`, `.tofuvars`), TOML tables and arrays of tables, YAML mapping keys, and JSON object keys. Markdown uses heading navigation. Other text files use fallback highlighting.
- **Diff scopes.** Press `v` to open the scope menu, `B` to compare with a branch, `C` to pick a commit, or `Shift+Tab` to cycle scopes (`uncommitted`, `branch`, `last-commit`, `commit`, `last-turn`, and `interdiff`).
- **Reviewed progress.** Press `Space` to toggle content-based review marks on a symbol, file, or folder, or `V` to toggle the active file. Changed content invalidates its mark.
- **Review navigation.** Use `g]` and `g[` to move between unreviewed symbols and files with no changed symbols. Press `gA` to toggle automatic advance after marking an item. `gU` hides reviewed files while keeping unresolved discussions accessible. Progress always counts the whole review.
- **Path filters.** Type `g/` and enter space-separated, case-sensitive path fragments. For example, `src/ tests/ !generated` keeps paths containing either positive term and excludes generated paths. `Enter` applies, `Esc` cancels and `Ctrl+U` clears the input. Filters apply to the Changes rail and file navigation. Quick Open still reaches the whole repository.
- **Context.** On an unchanged gap, `e` reveals up to ten more lines. `Enter` or a click expands the whole gap. `E` toggles all context.
- **Jump history.** Use `gb` / `gF` or `Alt+Left` / `Alt+Right` to revisit locations across searches, definitions, notes and walkthroughs. History remembers the view, layout, symbol, cursor position and horizontal offset.

### Explore the checkout

- Press `4` to switch between Changes and All Files. Use `Enter` to open a file or fold a directory. When a Brief is expanded, its numbered steps take priority.
- Press `Ctrl+G` to search worktree text, including untracked, non-ignored files. `Alt+C` switches case sensitivity. Results stop at 500 matching lines. Search skips symlinks, binary files, non-UTF-8 text and files larger than 8 MiB.
- Use `Ctrl+F` for the current file, `/` for changed files, and `{` or `}` to step through those matches. Type `:42` and press `Enter` to open line 42. Use `(` and `)` to move between hunks in the active file.
- Press `m` to preview a worktree Markdown file up to 512 KiB. Comments and questions use the corresponding source line. Click a web link or press `Enter` on it. In source code, use `Ctrl+click`. Press `m` or `Esc` to return to source.
- In Git, press `W` to switch to another worktree, an initialized submodule or its parent. This changes the review location without checking out a different branch. With `--no-persist`, each checkout keeps its own drafts until you quit.
- In the Git commit picker (`C`), press `Space` on one commit and `Enter` on another to compare the older tree with the newer one. Use `Ctrl+Space` while filtering. The CLI accepts `--commit A..B` and preserves the given direction.

### Review a pull request

Install [GitHub CLI](https://cli.github.com/) and authenticate with `gh auth login` or `gh auth login --hostname github.example.com`. Press `P` to load the current branch’s PR. The lookup runs on demand. It uses the checkout’s authenticated remotes and ignores `GH_REPO`. Inline comments come from the PR’s base repository, including when the branch lives in a fork.

Inside `P`, press `/` to enter a PR number, `#42` or an HTTPS pull request URL. Press `Enter` with an empty input to return to the current branch. URL lookup supports GitHub.com and the checkout’s verified Enterprise host. Cross-repository links are readable with local jumps disabled. Refresh keeps the selected PR.

Use `n` and `N` to select an inline comment, then `Enter` to jump to its location in the current review. Old or outdated lines may have moved. Press `Ctrl+T` to go back, `r` to refresh the PR, `o` to open it in your browser or `Esc` to close the panel. The panel is read-only. Sending local drafts targets your agent.

### Agent collaboration

- **File and hunk comments.** Type `gf` to comment on the whole active file, including a binary. Press `c` on a hunk header to attach the patch. Local suggestion application requires a line or range.
- **Manage drafts.** Press `d` for the thread drawer, then `e` to edit or `D` to delete the selected unsent draft. Press `U` to recover the last cancelled or deleted draft during this session.
- **Choose a batch.** From the review or Threads, `p`, `s`, and `S` open Preview for pending drafts and reopened threads. Move with `j/k`, toggle inclusion with `Space` or a click, and use `A` for all. After you curate a batch, new drafts start excluded. Selection lasts for this session. `Enter` expands the anchor, snippet, suggestions and history. Page through long content with `PgUp/PgDn`. `D` deletes an unsent draft. `Esc` closes Preview without sending.
- **Overall note.** Use `e` and `Enter` to save a note on the selected threads. Save an empty note to clear it. Excluded threads keep their existing notes.
- **Check the destination.** Preview shows the linked agent or local copy mode. Use `@` to choose an agent explicitly. `y` copies selected feedback and keeps the drafts. No clipboard fallback runs on send. GitHub PRs remain read-only.
- **Deliver.** Inside Preview, `s` pastes the selection and `S` submits it. After a paste, press `S` in the review to submit the verified prompt or press Enter in the agent pane. If the agent is busy or its input is occupied, press `Q` to authorize deferred delivery with the same paste or submit choice. Otherwise the drafts stay local. The watcher retries authorized work when idle. In the agent picker, `f` flushes the linked agent’s queue.
- **Large batches.** The generated prompt includes `rex-scope agent list --review <id> --threads T1,T3` with the selected thread IDs. Run matching CLI versions in the review and agent panes.
- **Threads drawer.** Press `d` and select a conversation with `j` / `k` or the mouse wheel. Use `PgUp` / `PgDn` to read longer conversations and `Home` / `End` to reach either end. Click a list row or press `Enter` to jump to the code.
- **Inline threads.** Press `t` to hide or restore all inline threads for this session. The drawer (`d`), thread counts and agent notes (`ga`) stay available. Resolving a thread folds it to its header. Press `Enter` there to expand or collapse it without changing its status. Use `R` to reopen the discussion. Dismissed explanations remain in the drawer.
- **Read-only vs. actionable threads.** `explain` and `question` threads instruct the agent to answer without editing files (`--status explained` or `--status needs_human`). `fix`, `suggestion`, and `nit` threads allow code changes (`--status addressed`). Only the human reviewer resolves threads (`a`) or applies suggestions locally (`A`).
- **Multi-line anchors and re-anchoring.** Hold `Shift+Up`/`Shift+Down` (or `J`), or click and drag the line-number gutter, to anchor a thread to a line range. When the file changes on disk, `rex-scope` recomputes drift and re-anchors threads by symbol and snippet.
- **Agent Review Brief.** Agents can attach a Markdown walkthrough using `rex-scope brief`. Toggle the expanded Brief with `b`, scroll with `Alt+Up`/`Alt+Down` or the mouse wheel, and jump to steps with `1` through `9` or by clicking. Filter the file list to `Focus` items with `I`.

### Follow an agent walkthrough

Use `gw` and `gW` to follow Brief steps forward and backward, including steps past nine. Press `b` to see the full list. A walkthrough can group several files and symbols under one topic. You can explore another location and return with `gb`.

An agent can read the review outline and publish a walkthrough. Use the review ID from `review list` and the exact symbol IDs from the outline.

```sh
rex-scope review outline --review "$id" --json
rex-scope brief --review "$id" --summary "Review the launch path" --walkthrough steps.json
```

Each entry in `steps.json` needs a repo-relative file and a note. Group and symbol are optional.

```json
[
  {"group":"Startup","file":"src/main.rs","symbol":"main","note":"Follow command dispatch."},
  {"group":"Startup","file":"src/tui/mod.rs","note":"Check how the review resumes."}
]
```

### Read agent notes

A diamond beside a symbol indicates an annotation. Press `ga` to show or hide inline notes, or use `gn` / `gN` to jump directly between them. Click a note to focus it. On the anchored row, use `PgUp` / `PgDn` to scroll longer text, `gq` to start a question quoting the note, or `gx` to dismiss the note. Outdated notes appear at the top of the file. Select current code before asking about it. Notes are hidden initially and do not affect review progress, pending threads or the outgoing review.

```sh
rex-scope note add --review "$id" --file src/main.rs --symbol main --kind rationale -m "Keep command routing in one place."
rex-scope note list --review "$id" --json
rex-scope note import --review "$id" notes.json
```

Import accepts a JSON array or reads stdin when the file is omitted. Each object has `file`, `message`, an optional `kind` (`rationale`, `risk`, `trade-off` or `verification`), and one optional target. Choose `symbol`, a one-based `hunk`, or `line` with an optional inclusive `end_line` in the same hunk. Use new-side lines except for deletion-only hunks. Omit the target for a file note. A batch is validated before saving. Repeating the same note preserves its dismissal.

### Re-review changes after a request

Press `gR` to compare a request snapshot with the **current checkout** while keeping the active diff scope intact. This includes changes made by anyone since the snapshot. Press `[` / `]` to switch rounds and `r` to refresh. The panel lists thread outcomes, changed files, previously reviewed symbols that changed or disappeared, and new symbols. Older snapshots without saved review marks show an unavailable recheck count.

Select a thread and press `Enter` to see the request, latest agent reply and matching changes. If no hunk matches, the panel labels the fallback to the whole file. Use `t` to jump to the thread or source in the review. `Esc` or `Backspace` returns to the list, then closes the panel.

### Search, LSP, Rex viewer, and `$EDITOR`

- **Quick Open and content search.** Press `Ctrl+P` (or `Ctrl+O`) to open any changed or unchanged repository file or symbol. Press `/` to search content across changed files with case sensitivity (`Alt+C`) and changed-lines-only (`Alt+D`) filters, and step through matches with `}` and `{`.
- **LSP navigation.** Press `K` for hover documentation and references, `gd` or `F12` for Go to Definition, and `Ctrl+T` or `Alt+Left` to jump back. Built-in server mappings cover `rust-analyzer` (`.rs`), `typescript-language-server` (`.ts`, `.tsx`, `.mts`, `.cts`, `.js`, `.jsx`, `.mjs`, `.cjs`), `gopls` (`.go`), `basedpyright-langserver` / `pyright-langserver` / `ty` (`.py`, `.pyi`), and `lua-language-server` (`.lua`).
- **Read-only Rex viewer (`o`).** Press `o` to open or sync Rex's native `com.superlogical.viewer.file` block beside the review pane. Switching files in `rex-scope` keeps the viewer synced automatically.
- **External diff (`D`).** Set `REX_SCOPE_DIFF_EDITOR` or use `$EDITOR`. For example, use `code`, `nvim` or `vimdiff`. The editor receives the old and new paths. The right side is the working file for local edits. Historical comparisons use read-only temporary snapshots, cleaned up when you leave the checkout or quit.
- **External editor (`O`).** Press `Shift+O` to open the active working-tree file in `$EDITOR`. `rex-scope` reads `$EDITOR` strictly (never `$VISUAL` and never a hardcoded fallback), parses quoted paths and arguments without invoking a shell, passes safe line-jump arguments for recognized editors, suspends and restores the terminal for blocking editors, refreshes automatically on async GUI saves, and refuses deleted or binary files.

## Shortcuts

### Rex global shortcuts

| Action | macOS | Linux and Windows | Rex action name |
| --- | --- | --- | --- |
| Toggle Rex Scope | `Shift+Cmd+R` | `Ctrl+Shift+R` | `rex_scope_toggle` |
| Rex Quick Open | `Option+Cmd+O` | `Ctrl+Alt+O` | `rex_scope_quick_open` |
| Choose placement | Command palette | Command palette | `rex_scope_choose_placement` |
| Open Rex viewer | `scope/v` | `scope/v` | `rex_scope_open_viewer` |
| Open Threads | Command palette | Command palette | `rex_scope_open_threads` |
| Toggle Inline Threads | Command palette | Command palette | `rex_scope_toggle_inline_threads` |
| Toggle Agent Notes | Command palette | Command palette | `rex_scope_toggle_agent_notes` |

Focus a live Scope review and search the Rex command palette for **Rex Scope**.
The three live actions match `d`, `t`, and `g a`. Threads opens the full TUI drawer.
Finish any open input, popup, preview, or pending key sequence first.
Quick Open keeps its native file and symbol picker.

Live actions require the updated Lua plugin and binary in a local macOS or Linux session
with a shared home directory. Restart older review panes to enable them. The plugin calls
`rex-scope action --block <block-id> <threads|toggle-threads|toggle-notes>`.
Only a single live instance in that exact block can accept the request over a private
Unix socket under `~/.rex-scope-ipc`. The bridge exchanges operation names and status
only. If the block is missing, ambiguous, remote, or busy, use the TUI shortcuts.

### TUI shortcuts

| Category | Keys | Action |
| --- | --- | --- |
| Navigation | `j` / `k`, `Up` / `Down`, `gg`, `G` | Move cursor, jump to top or bottom |
| Hierarchy and views | `Enter` / `l`, `h` / `←` / `Backspace`, `f`, `1`, `2`, `3` | Expand or collapse, open file diff, switch view mode |
| Diff display | `\|`, `e`, `E`, `u`, `[` / `]`, `z`, `M` | Unified or Split, expand gap or all context, unchanged symbols, previous or next visible file in rail order, toggle rail, toggle muted files |
| Long lines | `w`, `g~`, `H` / `L`, `0` | Toggle wrap, restore adaptive wrapping, pan or scroll within a tall line, reset |
| Explore | `4`, `Ctrl+G`, `Ctrl+F`, `:`, `(` / `)`, `m`, `W`, `D`, `P` | All Files, worktree search, find in file, go to line, jump hunks, Markdown, checkouts, diff editor, PR |
| Test files | `gt` | Show or hide tests in Changes. Saved per repository unless using `--no-persist`. Direct jumps temporarily reveal hidden tests. Progress includes all tests. |
| Review navigation | `g]` / `g[`, `gA`, `gU`, `g/`, `gb` / `gF` | Unreviewed items, auto-advance, hide reviewed, filter paths, history |
| Guidance | `gw` / `gW`, `ga`, `gn` / `gN`, `gq`, `gx`, `gR` | Walkthrough, show notes, navigate notes, ask, dismiss, re-review |
| Drafts | `gf`, `d` then `e` or `D`, `U`, `p`, `y` | File comment, edit or delete draft, recover, preview, copy |
| Selection | `Shift+Up` / `Shift+Down`, `J`, `Esc` | Extend or clear multi-line range |
| Search and scopes | `Ctrl+P`, `/`, `}` / `{`, `v`, `B`, `C`, `Shift+Tab` | Quick Open, content search, next or previous match, scope menu, branch, commit, cycle scope |
| Brief and LSP | `b`, `1`..`9`, `Alt+Up`/`Down`, `I`, `K`, `gd` / `F12`, `Ctrl+T` | Toggle Brief, jump step, scroll Brief, Focus filter, LSP Hover, Go to Definition, jump back |
| Review and threads | `Space`, `V`, `c`, `Q`, `x`, `n` / `N`, `d`, `t`, `a`, `A`, `R` | Mark reviewed, mark file, comment, question, Explain, next or previous thread, drawer, toggle inline threads, resolve, apply suggestion, reopen |
| Agent and files | `S`, `s`, `@`, `o`, `O`, `r`, `?`, `q` | Preview drafts or submit a pasted prompt, preview drafts, agent picker, Rex viewer, `$EDITOR`, reload, help, quit |

Code wraps automatically in narrow panes. Resizing the rail can switch a split diff to unified until both sides fit again. A manual wrapping choice lasts until `g~` or the session ends.

Mouse support covers clicking header pills, tabs, file rail folders and reviewed marks, Brief steps, inline thread actions, modal buttons, and clicking or dragging the diff line-number gutter. Drag across code to copy visible text. Drag the file rail divider or use `<` and `>` to resize it. Hold `Shift` or `Option` to select native terminal text.

## CLI reference

Run the interactive TUI (default subcommand):

```sh
rex-scope view [--cwd DIR] [--agent-block BLOCK] [--file PATH] [--symbol NAME] [--scope SCOPE] [--review ID]
rex-scope view --no-persist [--cwd DIR] [--scope SCOPE]
```

### Manage reviews

`view` resumes the most recently updated active review for the current checkout and branch. If you specify `--scope`, the scope must also match. Reviews saved before branch tracking count as active and serve as a fallback. If nothing matches, `view` creates a review. Use `review create` to start a separate review even when one already matches.

Git uses the branch name or the commit ID for a detached HEAD. Jujutsu uses local bookmarks on the working copy or its change ID.

```sh
rex-scope review create --name "Auth refactor" --scope branch --base main
rex-scope review create --scope commit --commit HEAD --json
rex-scope review create --scope commit --commit HEAD~3..HEAD
rex-scope review list [--cwd DIR] [--json]
rex-scope review list --all-repos [--json]
rex-scope review show ID [--json]
rex-scope view --review ID
rex-scope review edit ID --name "Auth follow-up"
rex-scope review complete ID
rex-scope review archive ID
rex-scope review reopen ID
rex-scope review delete ID
```

Replace `ID` with the review ID from `review list`. The list includes completed and archived reviews. Both stay available by ID. Use `reopen` to make a review active again. Changing the review status leaves thread statuses and reviewed marks intact. Deletion permanently removes the saved review.

`review create` defaults to uncommitted changes. `--base REF` selects branch scope, and `--commit REF` pins a specific commit. Use `--cwd DIR` to create a review in another checkout.

`review show --json` prints the saved record, including threads and reviewed hashes. `status` calculates progress against the current diff. Without an explicit ID, `status`, `agent list` and `agent status` report an error when no active review matches. These queries never create a review.

Use `view --no-persist` for a fresh, in-memory session. Quitting discards its marks and comments. Agent integration requires a saved review, so this flag conflicts with `--agent-block` and `--review`.

### Inspect reviews and repositories

```sh
rex-scope status [--cwd DIR] [--review ID] [--json]
rex-scope pick [--cwd DIR] [--json]
rex-scope repos [--cwd DIR] [--depth N] [--json]
```

Agent workflow commands (also documented in the installed `rex-scope` skill):

```sh
rex-scope agent list [--review ID] [--json] [--all]
rex-scope agent start T1 [--review ID]
rex-scope reply T1 --review rev_12345678 --status addressed -m "Added bounds check and test"
rex-scope reply T2 --review rev_12345678 --status explained -m "Trims whitespace before length check"
rex-scope brief --summary "Auth token validation" \
  --step "src/auth.rs:verify_token:Core length and trim check" \
  --focus "src/auth.rs:Security boundary change" \
  --low "tests/fixtures.rs:Mechanical fixture update" \
  --risk "Whitespace-only tokens now fail validation" \
  --check "Run cargo test auth"
rex-scope agent flush-queued --block <AGENT_BLOCK> [--submit]
rex-scope agent harvest --block <AGENT_BLOCK>
rex-scope agent status [--json]
rex-scope skill setup
```

Valid `--status` values for `rex-scope reply` are `in_progress`, `addressed`, `explained`, and `needs_human`.

## Configuration

### Rex `init.lua`

`rex-scope install` adds a managed setup block to your Rex `init.lua`:

```lua
local rex_scope = require("rex_scope")
rex_scope.setup({
  binary = "rex-scope",
  placement = "right", -- "right", "down", "layer", "tab", or "tab_viewer"
  ratio = 0.5,
  -- key = "shift+cmd+r", -- string, list, per-OS table ({ macos = ..., linux = ..., windows = ... }), or false
  -- quick_open_key = "alt+cmd+o",
})
```

### Environment variables and state

- **`$EDITOR`.** Required for `Shift+O`. Supports arguments and quoted paths (for example `EDITOR="nvim -u NONE"` or `EDITOR="code --wait"`). `rex-scope` ignores `$VISUAL`.
- **`$XDG_STATE_HOME`.** Stores per-repository review JSON under `$XDG_STATE_HOME/rex-scope` (default `~/.local/state/rex-scope`). Setting `XDG_STATE_HOME` isolates temporary reviews when both `rex-scope` and the linked agent share the same value.
- **`$XDG_CONFIG_HOME` and `%APPDATA%`.** Override the Rex config directory used by `rex-scope install` and `rex-scope uninstall`.

## Development

Run the test suite and linter:

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

## License

MIT
