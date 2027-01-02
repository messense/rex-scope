# Changelog

## 1.3.0

- Review GitHub pull requests without touching your working tree: run `rex-scope pr` to open the grouped PR picker (`This branch`, `Review requested`, `Mine`), `rex-scope pr <number|#number|url>` to fetch into `refs/rex-scope/pull/<n>/{head,base}` and open directly in `pull-request` scope, or `rex-scope pr list [--json]`.
- Add actionable GitHub PR controls behind inline confirmations: approve, comment or request changes, merge, rerun failed checks, tail ANSI-stripped CI job logs inline, and publish promoted `HostDraft` threads (`G` then `Ctrl+G`) with idempotent sync, ETag/304 caching, and rate-limit/idle poll backoff.
- Add multi-round PR re-review (`gR`) with fast-forward/force-push/rebase detection, substantive line counts, invalidated reviewed marks, and 6-tier context-guarded anchor relocation.
- Add interactive Markdown plan review (`rex-scope plan FILE.md`) with numbered block annotations, round-2+ diffs, inline Mermaid rendering, and structured verdicts, plus agent hunk-to-commit proposals (`rex-scope agent propose`) with non-destructive Git index staging on the Finish screen.
- Add in-process Tree-sitter go-to-definition (`gd`), hover docs, and reference lookup (`K`) in `src/nav.rs` for unchecked-out PR refs, historical commits, old-side diff lines, non-LSP languages, and LSP fallback.
- Improve signal-over-noise review ergonomics: `M` (declaration changed) vs `·` (body-only) symbol markers, skimming folds (`gs` / `gS`), intra-hunk Brief step lens (`gl`), budgeted syntax-aware `~` (reformatted) and `»` (moved) diff markers, AST import hiding, leading comment attachment to symbols, `top-level` labeling, and collapsed multi-line signatures.
- Add deterministic Brief `Not covered` accounting and strictly non-linter review guardrails (test erosion, lint/type suppressions, CI weakening, destructive SQL migrations, and manifest dependency changes) across the expanded Brief, Finish screen, and `review outline --json`.
- Add `NoteEvidence` (`ran` / `traced` / `suspected`) badges on Agent Notes, `gp` to promote a note into a Fix thread, `rex-scope doctor [--json]` diagnostics, a thin delegating `SKILL.md` (`rex-scope skill show|status`), and the native Rex 1.1+ Review Inbox block (`lua/rex_scope_inbox.lua`).
- Add Rex 1.1 external block plugin host, sibling-pane `$EDITOR` across Rex/Herdr/tmux, local macOS Rex theme fast-path, Kitty crop-only pan/zoom with synchronized updates, inline Mermaid diagrams, and optional `config.toml` keybinding/layout customization (`rex-scope config path|keys|check`).
- Reorganize CLI commands into human top-level commands (`view`, `pr`, `plan`, `review`, `status`, `agent`, `config`, `doctor`, `install`, `uninstall`, `skill`), agent workflow subcommands under `rex-scope agent` (`list`, `reply`, `brief`, `note`, `propose`, ...), and Rex plugin/host plumbing under hidden `rex-scope internal` (`action`, `pick`, `repos`, `rex-block`, `inbox`). Run `rex-scope install` again to update installed Rex Lua plugins and the thin `SKILL.md`.
- Polish TUI layout and keyboard symmetry: dynamic `Symbols` preview height, symbol-scoped preview headers, rail `+added −deleted` column gap, clean generic `impl` signatures, persistent `step lens` / `skim` header pills, and symmetric `Tab` / `Shift+Tab` (moving scope cycling to `gv` / `gV`).

## 1.2.0

- Redesign the TUI with fewer backgrounds and more space. Threads show who speaks with 🧑 and 🤖, a name, and a colored bar. Rules and blank rows separate the brief, hunks, and files, and only code changes, threads, and popups keep a fill.
- Say whose turn it is in the header, such as `Codex replied, 2 to check`, next to a progress bar. Click it to open what it names.
- Group files under `Start here`, `Then`, and `Skim` when the agent attached a brief.
- Flag a thread when the agent says it fixed something but the lines did not change.
- Show a finish screen once everything is reviewed, with open threads, checks the agent reported, and a summary to copy. `Enter` closes the review, and other keys go on with it.
- Send the selected drafts with `Enter` in Preview. `l` shows the details that `Enter` used to show, and `s` still only pastes.
- List changed lines outside every symbol, such as imports, in the Symbols view and count them toward progress. Rust constants, statics, and macros are symbols now.
- Name each hunk after the symbol it changes (including removed symbols for pure deletions) instead of the one Git finds above it, and omit repeated symbol names on consecutive visible hunks of the same symbol.
- Fix adjacent-hunk filtering so old-file lines from a shifted neighbor hunk do not leak into the previous symbol.
- Indent nested symbols under their parent in the Symbols view, tighten `+added −deleted` stat column spacing, and right-align footer status updates so action hints stay anchored on the left.
- Show the keys for the current row with `?`, and all shortcuts with a second `?`.
- Wrap code between words, and up to a width of 100 columns by default.
- Follow Rex when it switches between light and dark.
- Reopen the review at the same line after Rex restarts, with the comment you were writing. Pass `resume = false` to `setup` to turn it off.
- Close only the focused review or the one for the current checkout with Toggle, so reviews of other repositories stay open.
- Go to the file or symbol picked in Rex Quick Open without restarting the open review on macOS and Linux (Windows restarts the review).
- Tell Rex when the agent replied or needs a decision, instead of showing the review as working until every thread is resolved.
- Start the Last Turn scope when the linked agent starts working, so it no longer merges turns since the last send. Run `rex-scope install` again to update the Rex plugin and watcher for resume, Toggle, Quick Open, and Last Turn.
- Remove the `[c:Comment] [x:Explain]` buttons on the selected line. Click the line number to comment, or right-click for an explanation.
- Gate `MAX_PIXEL_DIFF_PIXELS` behind `kitty-images` so `--no-default-features` builds cleanly without warnings.

## 1.1.3

- Highlight each changed word instead of one span per line, keeping grapheme clusters intact, and pair deleted and added lines by similarity so an inserted line no longer shifts the ones after it.
- List functions and other symbols deleted from a file that still exists, marked `D` where they used to be. They count toward review progress and appear in `review outline` as `removed`.
- Read Git diffs the same way whatever `diff.external`, `diff.mnemonicPrefix`, or `diff.noprefix` is set to, and show file names with non-ASCII characters correctly.
- Right-align diff stats, line spans, and five-digit line-number gutters across the Files rail, Symbols list, and diff views.
- Attach preceding Rust outer attributes (`#[derive]`, `#[cfg]`, `#[serde]`, `#[test]`) to the following item so attribute-only edits mark that symbol changed, and open files with zero changed symbols directly in Full Diff instead of an empty symbol preview.
- Treat `Delete` the same as `Backspace` while navigating, and let `Left` and `Right` switch between the Files rail and the diff view.
- Improve responsiveness on large repositories by removing quadratic symbol and note paths, caching diff and rail rows across frames, streaming `git grep`, staging Markdown Kitty graphics lazily for the visible viewport, and rendering image and SVG previews on a background worker.

## 1.1.2

- Send directly to an agent on stable Rex, which has no `rex send --submit` yet. Scope pastes the prompt, waits until the agent shows it, then presses `Enter`.
- Refuse to apply a suggestion when its lines changed after you wrote it. Save suggestions that have no comment, keep the editor open when it is empty, and make `Ctrl+C` cancel a comment before it quits.
- Scroll with `PageUp`, `PageDown`, `Ctrl+U`, `Ctrl+D`, `Home`, and `End`. Clicking a line no longer moves the view, and each file reopens where you left it. Unbound `Ctrl` and `Alt` combinations no longer act as the plain letter.
- Edit comments, notes, searches, and filters with a movable cursor, word movement, and line deletion. `Ctrl+J` inserts a newline in every terminal, and `Shift+Enter` and `Ctrl+Enter` now work in Rex and other terminals with the Kitty keyboard protocol.
- Keep the TUI responsive while a language server starts or answers, and cancel the request with `Esc`.
- Show an `A`, `M`, or `D` marker next to the line counts of files, symbols, and hunks. Untracked files count as added.
- Find shortcuts with `/` in Help, which now opens on the current pane, uses the full screen height, and shows two columns on wide screens. Narrow headers keep drafts and the linked agent visible, view tabs show their names, and muted text meets a 4.5 contrast ratio.
- Show feedback as an error only when something failed, so file names such as `error.rs` no longer turn it red.

## 1.1.1

- Render inline `Compare`, `Pixel Diff`, `After`, and `Before` image previews in Kitty-capable terminals. Browse PNG, JPEG, WebP, GIF, BMP, and ICO assets directly from All Files and Quick Open.
- Preview `.svg` files visually with `m` by default. Markdown preview and Walkthrough Briefs render repository-local images and fenced `svg` blocks inline. Remote Markdown images appear as clickable links without network fetches.
- Fit the Files rail to visible filenames on narrow splits and drop diff counts before truncating names. Manual rail widths now persist per repository, and Symbol Tree keeps its inline preview synced with the cursor.
- Show footer hints, header view tabs, and prompt shortcuts only when the active row and review state support them.
- Use a blinking hardware cursor across all text inputs, block background clicks behind popups, and anchor interactive panels near the top of the viewport. Mouse capture no longer requests `1003` motion events, and themes honor `NO_COLOR` and `COLORFGBG`.
- Honor `$REX_CONFIG` during `install` and `uninstall`, read historical Jujutsu files from the selected revision, and handle broken stdout pipes cleanly. Symbol parsing skips files over 1 MiB, and `$EDITOR` rejects symlinks that resolve outside the repository.

## 1.1.0

- Curate draft batches in Preview, scope `rex-scope agent list --threads` to selected threads, and validate queued delivery.
- Expose thread and agent note controls in Rex Actions (`Open Threads`, `Toggle Inline Threads`, `Toggle Agent Notes`), add `gt` to toggle test files in Changes, and adapt wrapping and split layouts to narrow panes.
- Add inline agent notes, a patch-free review outline, and grouped walkthroughs.
- Compare request snapshots with the checkout and inspect changes alongside thread replies.
- Navigate unreviewed symbols, hide reviewed files, filter paths, expand context incrementally, and revisit jumps.
- Look up GitHub pull requests by number or URL. Read historical Git symbols and context from the selected revision.
- Fold individual hunks with `Enter` or click their headers. Use `Z` or click the file title to fold or expand the file.
- Write comments inline below the selected code. Use `Backspace` or `Left` to go back while navigating.
- Explore All Files, search the worktree, preview Markdown, and switch Git worktrees or initialized submodules.
- Compare Git commit ranges, open an external diff, wrap code, resize the rail, and jump to lines or hunks.
- Comment on files and hunks, manage drafts, preview a batch, add a note, and copy a review.
- Read the current branch's GitHub.com or Enterprise Server PR through `gh`, including checks and comments.
- Manage named reviews with `rex-scope review`. Create, list, inspect, rename, complete, archive, reopen, or delete a review by ID.
- Resume active reviews by branch and scope, or use `view --no-persist` for an in-memory review.
- Run `status`, `agent list`, and `agent status` without creating a review. These commands now fail when no review matches.
- Keep unit tests off the system clipboard. Treat bracketed pastes as text and require an actual drag to copy code.

## 1.0.2

- Navigate symbols and highlight CUDA code in `.cu` and `.cuh` files.
- Open large reviews faster across all diff scopes. The viewer processes files in parallel, reuses unchanged symbols on refresh, and defers reading files without symbol support when possible.
- Reduce idle CPU usage by redrawing only on events. Reading files and writing Git-ignored build outputs no longer trigger full reloads.
- Use less memory when scrolling through large additions and deletions, reviewing notebooks with embedded output, and searching with Quick Open.

## 1.0.1

- Navigate symbols and highlight code in 15 more languages, including HCL, C, C++, Java, C#, Swift, Kotlin, Lua, PHP, Ruby, Bash, Zig, TOML, YAML, and JSON.
- Find nested Terraform and OpenTofu blocks and attributes in Quick Open. Python stub files now support symbol navigation.
- Install prebuilt binaries with the shell or PowerShell installer. Cargo users can disable the extra grammars with `--no-default-features`.
