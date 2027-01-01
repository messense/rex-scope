# Changelog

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
