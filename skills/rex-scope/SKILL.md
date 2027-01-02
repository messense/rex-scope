---
name: rex-scope
description: Inspect and respond to symbol-anchored human code review threads in rex-scope, follow read-only vs edit intents, write structured replies, and publish walkthrough briefs.
---

# Rex Scope Agent Workflow

Use `rex-scope` to read anchored review feedback from the human reviewer and report your progress or answers cleanly back into the review thread.

## 1. Inspect open threads

Run:

```sh
rex-scope agent list
```

If given a specific review ID, pass `--review <ID>` to every agent command, reply and brief. Use `rex-scope review list --json` to find saved reviews and `rex-scope review show <ID> --json` to inspect one. Without an ID, `agent list` selects the latest matching active review and fails if none exists.

Each thread includes:
- **ID** (for example `T1`, `T2`)
- **Intent**: `fix`, `suggestion`, `nit`, `question`, or `explain`
- **Anchor**: file path, symbol path, line range, and code snippet
- **History**: prior human and agent replies

## 2. Respect thread intent

- **Read-only intents (`explain`, `question`)**:
  - **DO NOT edit files.**
  - Answer the question directly and reply with `--status explained` (or `--status needs_human` if a human decision is needed).
- **Actionable intents (`fix`, `suggestion`, `nit`)**:
  - Make the requested code changes.
  - Run the relevant tests or checks to verify your changes.
  - Reply with `--status addressed` (or `--status needs_human` if blocked or ambiguous).

## 3. Reply to every thread

Update each thread as you work and once finished:

```sh
rex-scope agent reply T1 --status addressed -m "Added nil check in parse_header and covered it in unit tests."
rex-scope agent reply T2 --status explained -m "Retry backoff is capped at 30s to keep shutdown within the grace window."
rex-scope agent reply T3 --status needs_human -m "Should invalid tokens return 401 or redirect to /login?"
```

Allowed agent statuses:
- `in_progress` — started work on the thread
- `addressed` — code change implemented and verified
- `explained` — question or explanation answered without editing code
- `needs_human` — blocked on a decision, clarification, or tradeoff

**Never mark a thread `resolved`.** Only the human reviewer resolves threads after inspecting the updated diff.

## 4. Zero-permission sandbox fallback

If your environment cannot execute the `rex-scope` CLI, print one plain line per thread in your final response using this exact prefix so `rex-scope` can harvest it from terminal output:

```text
[T1 addressed] Added nil check in parse_header and ran cargo test.
[T2 explained] Retry backoff is capped at 30s to stay within the shutdown window.
[T3 needs_human] Should invalid tokens return 401 or redirect to /login?
```

## 5. Publish a walkthrough brief for large diffs

Before asking the human to review a large or multi-file change, attach a short walkthrough brief so they know what deserves deep human focus vs mechanical ripple edits (such as caller updates, import adjustments, or repetitive renames):

```sh
rex-scope agent brief \
  --summary "Migrate token validation to constant-time comparison and split middleware." \
  --step "src/auth.rs:verify_token:Core constant-time comparison change" \
  --step "src/middleware.rs:require_auth:Updated error mapping and tests" \
  --focus "src/auth.rs:verify_token:Core security logic — verify constant-time path and edge cases" \
  --focus "src/middleware.rs:Error status mapping changed from 403 to 401" \
  --low "src/routes/admin.rs:Mechanical caller update for new verify_token signature" \
  --low "tests/auth_fixtures.rs:Test fixture ripple only" \
  --risk "Expired tokens now return 401 instead of 403" \
  --check "cargo test --workspace"
```

Salience flags:
- `--focus "file[:symbol]:reason"` — highlight core behavioral, architectural, or risky changes and explain why they need close human review.
- `--low "file:reason"` — soften mechanical refactor ripples (like caller updates or plumbing) so the reviewer can skim them quickly without marking them reviewed automatically.

## 6. Explain a change at its source

For a saved review, get the exact symbol IDs and hunk numbers before writing notes. The outline omits patch bodies.

```sh
rex-scope review outline --review "$id" --json
rex-scope agent note list --review "$id" --json
```

Use the Brief for the overall plan. To guide a reviewer across related files, pass `--walkthrough steps.json` in place of repeated `--step` flags. Each array entry contains `file`, optional `symbol`, optional `group`, and `note`. Order the steps by the path the reviewer should follow. Adjacent steps with the same group share a heading.

Add inline notes sparingly for non-obvious decisions, risks, trade-offs or verification results. Cite the actual check and outcome when describing verification. Use a thread reply for feedback the reviewer already sent.

```sh
rex-scope agent note add --review "$id" --file src/main.rs --symbol main --kind rationale -m "Explain the decision here."
rex-scope agent note import --review "$id" notes.json
```

Batch input is a JSON array of objects with `file`, `message`, optional `kind` (`rationale`, `trade-off`, `risk`, `verification`), and optional `evidence` (`ran`, `traced`, `suspected`). Target one `symbol`, a one-based `hunk`, or a `line` with optional `end_line` within one hunk. Use the new side except for deletion-only hunks. A symbol whose `change` is `removed` reports old-file line numbers, so target it by `symbol`. Omit the target for a whole-file note. Leave dismissals and review marks to the reviewer.

## 7. Review a Markdown plan interactively

Ask the human reviewer to annotate a written plan (comments, removals, replacement proposals, global note, and verdict) before coding:

```sh
rex-scope plan PLAN.md --wait --title "Auth Migration"
```

When run from an agent without a TTY inside Rex, Herdr, or tmux, `rex-scope plan` opens a sibling pane for the human reviewer. Pass `--wait` to block and receive the formatted verdict and numbered block notes on stdout, or omit `--wait` to deliver the review back to your pane with `--reply-to`. Drafts persist across rounds and round 2+ highlights added and modified blocks.

## 8. Propose hunk-to-commit groupings

When a change spans multiple logical commits, read deterministic hunk IDs (`<path>#h<N>`) from `rex-scope review outline --review "$id" --json` and attach a commit proposal:

```sh
rex-scope agent propose --review "$id" <<'EOF'
{
  "groups": [
    {"message": "feat(auth): validate token length", "hunks": ["src/auth.rs#h1"]},
    {"message": "test(auth): cover empty tokens", "hunks": ["src/auth.rs#h2"]}
  ]
}
EOF
rex-scope agent propose list --review "$id" --json
rex-scope agent propose clear --review "$id"
```

The reviewer can inspect proposed groups on the Finish screen, stage a group's hunks non-destructively into the Git index (`Space`), and copy its commit message (`C`).
