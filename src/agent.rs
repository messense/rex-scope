use crate::model::{
    DiffLineKind, FileDiff, ReplyAuthor, ReviewState, ReviewThread, ReviewVerdict, ThreadStatus,
};
use anyhow::{Context, Result};
use serde::Serialize;
use std::collections::HashSet;

const AUTO_INLINE_MAX_THREADS: usize = 2;
const AUTO_INLINE_MAX_BODY_CHARS: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchMode {
    Auto,
    Pointer,
    Inline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParsedFallbackReply {
    pub thread_id: String,
    pub status: ThreadStatus,
    pub message: String,
}

pub fn build_dispatch_prompt(
    state: &ReviewState,
    threads: &[&ReviewThread],
    mode: DispatchMode,
) -> String {
    build_dispatch_prompt_with_verdict(state, threads, mode, None)
}

pub fn build_dispatch_prompt_with_verdict(
    state: &ReviewState,
    threads: &[&ReviewThread],
    mode: DispatchMode,
    verdict: Option<ReviewVerdict>,
) -> String {
    let resolved_mode = match mode {
        DispatchMode::Auto => {
            let total_body: usize = threads.iter().map(|t| t.body.chars().count()).sum();
            if !threads.is_empty()
                && threads.len() <= AUTO_INLINE_MAX_THREADS
                && total_body < AUTO_INLINE_MAX_BODY_CHARS
            {
                DispatchMode::Inline
            } else {
                DispatchMode::Pointer
            }
        }
        other => other,
    };

    let (read_only, actionable): (Vec<&ReviewThread>, Vec<&ReviewThread>) =
        threads.iter().copied().partition(|t| t.intent.is_read_only());

    let mut out = String::new();
    if let Some(v) = verdict {
        out.push_str(&format!("{}\n\n", v.sentence()));
    }
    out.push_str(&format!("{}\n\n", format_review_baseline(state)));

    let mut included = HashSet::new();
    for note in threads.iter().filter_map(|t| t.review_note.as_deref()) {
        if included.insert(note) {
            let ids = threads.iter()
                .filter(|t| t.review_note.as_deref() == Some(note))
                .map(|t| t.id.as_str()).collect::<Vec<_>>().join(", ");
            out.push_str(&format!("Review note ({ids}): {note}\n\n"));
        }
    }

    if resolved_mode == DispatchMode::Pointer {
        out.push_str(&format!(
            "Run `rex-scope agent list --review {} --threads {}` to inspect only these threads and their history.\n\n",
            state.id, threads.iter().map(|t| t.id.as_str()).collect::<Vec<_>>().join(",")
        ));

        if !read_only.is_empty() {
            out.push_str("Read-only threads (explain/question — DO NOT edit files for explain/question threads; reply with `--status explained` or `--status needs_human`):\n");
            for t in &read_only {
                out.push_str(&format!(
                    "- {} [{}] {}\n",
                    t.id,
                    t.intent.label(),
                    format_anchor_location(t)
                ));
            }
            out.push('\n');
        }

        if !actionable.is_empty() {
            out.push_str("Actionable threads (fix/suggestion/nit — make the requested changes, verify, and reply with `--status addressed` or `--status needs_human`):\n");
            for t in &actionable {
                out.push_str(&format!(
                    "- {} [{}] {}\n",
                    t.id,
                    t.intent.label(),
                    format_anchor_location(t)
                ));
            }
            out.push('\n');
        }
    } else {
        if !read_only.is_empty() {
            out.push_str("## Read-only threads (DO NOT edit files for explain/question threads; reply with `--status explained` or `--status needs_human`)\n\n");
            for t in &read_only {
                append_inline_thread(&mut out, t);
            }
        }

        if !actionable.is_empty() {
            out.push_str("## Actionable threads (fix/suggestion/nit — edit code, verify, and reply with `--status addressed` or `--status needs_human`)\n\n");
            for t in &actionable {
                append_inline_thread(&mut out, t);
            }
        }
    }

    out.push_str("Rules:\n");
    out.push_str(
        "- DO NOT edit files for explain/question threads; reply with `--status explained` or `--status needs_human`.\n",
    );
    out.push_str("- Never mark a thread `resolved` (only the human reviewer resolves threads).\n");
    out.push_str(&format!(
        "- Report each thread via CLI: `rex-scope agent reply <ID> --review {} --status addressed|needs_human|explained -m \"...\"`\n",
        state.id
    ));
    out.push_str(
        "- Sandbox fallback (if CLI execution is unavailable): print one plain line per thread like `[T1 addressed] <summary>` (or `needs_human`, `explained`, `in_progress`).\n",
    );

    out
}

fn append_inline_thread(out: &mut String, thread: &ReviewThread) {
    out.push_str(&format!(
        "### {} [{}] ({}) — {}\n",
        thread.id,
        thread.intent.label(),
        thread.status.label(),
        format_anchor_location(thread)
    ));
    if let Some(sym) = &thread.anchor.symbol_path {
        out.push_str(&format!("Symbol: `{sym}`\n"));
    }
    out.push_str(&format!("Comment: {}\n", thread.body.trim()));
    if let Some(suggestion) = &thread.suggestion
        && !suggestion.trim().is_empty()
    {
        out.push_str("Suggested change:\n```\n");
        out.push_str(suggestion.trim_end());
        out.push_str("\n```\n");
    }
    if !thread.anchor.snippet.trim().is_empty() {
        out.push_str("Code:\n```\n");
        out.push_str(thread.anchor.snippet.trim_end());
        out.push_str("\n```\n");
    }
    if !thread.replies.is_empty() {
        out.push_str("Prior replies:\n");
        for reply in &thread.replies {
            let who = match reply.author {
                ReplyAuthor::Human => "human",
                ReplyAuthor::Agent => "agent",
            };
            out.push_str(&format!(
                "- [{who}, round {}] {}\n",
                reply.round,
                reply.body.trim()
            ));
        }
    }
    out.push('\n');
}

fn format_review_baseline(state: &ReviewState) -> String {
    let active_ref = state.active_ref();
    let ref_val = active_ref
        .as_deref()
        .or(state.base_ref.as_deref())
        .or(state.commit_ref.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let scope_str = match ref_val {
        Some(r) => format!("{} [ref: {}]", state.scope.label(), r),
        None => state.scope.label().to_string(),
    };
    format!(
        "Review: {} | Repo: {} | Scope: {} | Round: {}",
        state.id, state.repo_root, scope_str, state.round
    )
}

fn format_anchor_location(thread: &ReviewThread) -> String {
    let range = thread.anchor.location();
    match thread
        .anchor
        .symbol_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(sym) => format!("{range} (`{sym}`)"),
        None => range,
    }
}

fn visible_threads(state: &ReviewState, include_resolved: bool) -> Vec<&ReviewThread> {
    state
        .threads
        .iter()
        .filter(|t| {
            if include_resolved {
                true
            } else {
                !matches!(t.status, ThreadStatus::Resolved | ThreadStatus::Draft)
            }
        })
        .collect()
}

pub fn format_agent_list_markdown(
    state: &ReviewState,
    diffs: &[FileDiff],
    include_resolved: bool,
) -> String {
    let threads = visible_threads(state, include_resolved);
    let mut out = String::new();

    out.push_str(&format!("# Rex Scope Review `{}`\n", state.id));
    out.push_str(&format!("{}\n\n", format_review_baseline(state)));

    if let Some(brief) = &state.brief {
        out.push_str(&format!("Brief: {}\n\n", brief.summary.trim()));
    }

    if threads.is_empty() {
        out.push_str("No open review threads.\n");
        return out;
    }

    out.push_str(
        "> Policy: DO NOT edit files for `explain`/`question` threads (reply with `--status explained` or `--status needs_human`). Never mark threads `resolved`.\n\n",
    );

    for thread in threads {
        out.push_str(&format!(
            "## {} [{}] ({}) — {}\n",
            thread.id,
            thread.intent.label(),
            thread.status.label(),
            format_anchor_location(thread)
        ));

        if let Some(note) = &thread.review_note {
            out.push_str(&format!("- **Review note:** {note}\n"));
        }
        if let Some(sym) = &thread.anchor.symbol_path {
            out.push_str(&format!("- **Symbol:** `{sym}`\n"));
        }
        if let Some(drift) = thread.drift {
            out.push_str(&format!("- **Drift:** {}\n", drift.label()));
        }
        if thread.intent.is_read_only() {
            out.push_str(
                "- **Read-only:** DO NOT edit files; answer with `--status explained` or `--status needs_human`.\n",
            );
        }

        out.push('\n');
        out.push_str(thread.body.trim());
        out.push_str("\n\n");

        if let Some(suggestion) = &thread.suggestion
            && !suggestion.trim().is_empty()
        {
            out.push_str("**Suggestion:**\n```\n");
            out.push_str(suggestion.trim_end());
            out.push_str("\n```\n\n");
        }

        let snippet = if thread.anchor.kind == crate::model::AnchorKind::File {
            None
        } else if !thread.anchor.snippet.trim().is_empty() {
            Some(thread.anchor.snippet.trim_end().to_string())
        } else {
            extract_diff_snippet(
                diffs,
                &thread.anchor.file,
                thread.anchor.start_line,
                thread.anchor.end_line,
            )
        };

        if let Some(code) = snippet {
            out.push_str("**Snippet:**\n```\n");
            out.push_str(&code);
            out.push_str("\n```\n\n");
        }

        if !thread.replies.is_empty() {
            out.push_str("**Replies:**\n");
            for reply in &thread.replies {
                let author = match reply.author {
                    ReplyAuthor::Human => "human",
                    ReplyAuthor::Agent => "agent",
                };
                out.push_str(&format!(
                    "- **{}** (round {}): {}\n",
                    author,
                    reply.round,
                    reply.body.trim()
                ));
            }
            out.push('\n');
        }

        let recommended_status = if thread.intent.is_read_only() {
            "explained"
        } else {
            "addressed"
        };
        out.push_str(&format!(
            "Reply: `rex-scope agent reply {} --review {} --status {} -m \"...\"`\n\n",
            thread.id, state.id, recommended_status
        ));
    }

    out
}

fn extract_diff_snippet(
    diffs: &[FileDiff],
    file: &str,
    start_line: u32,
    end_line: u32,
) -> Option<String> {
    let diff = diffs.iter().find(|d| d.path == file)?;
    let mut lines = Vec::new();
    for hunk in &diff.hunks {
        for line in &hunk.lines {
            let line_no = line.new_line.or(line.old_line);
            if let Some(n) = line_no
                && n >= start_line
                && n <= end_line
            {
                let prefix = match line.kind {
                    DiffLineKind::Add => '+',
                    DiffLineKind::Delete => '-',
                    DiffLineKind::Context => ' ',
                };
                lines.push(format!("{prefix}{}", line.text));
            }
        }
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

#[derive(Serialize)]
struct AgentListJson<'a> {
    review_id: &'a str,
    repo_root: &'a str,
    scope: &'a str,
    round: u32,
    threads: Vec<&'a ReviewThread>,
}

pub fn format_agent_list_json(state: &ReviewState, include_resolved: bool) -> Result<String> {
    let payload = AgentListJson {
        review_id: state.id.as_str(),
        repo_root: &state.repo_root,
        scope: state.scope.label(),
        round: state.round,
        threads: visible_threads(state, include_resolved),
    };
    serde_json::to_string_pretty(&payload).context("failed to serialize agent list JSON")
}

pub fn parse_scrollback_replies(captured: &str) -> Vec<ParsedFallbackReply> {
    let mut replies = Vec::new();
    let mut seen: HashSet<(String, &'static str, String)> = HashSet::new();
    let mut in_fence = false;

    for raw_line in captured.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.is_empty() {
            continue;
        }

        // Ignore blockquotes, shell prompts, markdown headings, and quoted/backticked examples.
        if trimmed.starts_with('>')
            || trimmed.starts_with("$ ")
            || trimmed.starts_with("% ")
            || trimmed.starts_with('#')
            || trimmed.starts_with('`')
            || trimmed.starts_with('"')
            || trimmed.starts_with('\'')
        {
            continue;
        }

        // Allow an optional single bullet marker immediately before `[T...`.
        let candidate = strip_optional_bullet(trimmed);
        if !candidate.starts_with("[T") {
            continue;
        }

        let Some(parsed) = parse_reply_line(candidate) else {
            continue;
        };

        let key = (
            parsed.thread_id.clone(),
            parsed.status.label(),
            parsed.message.clone(),
        );
        if seen.insert(key) {
            replies.push(parsed);
        }
    }

    replies
}

fn strip_optional_bullet(line: &str) -> &str {
    for prefix in ["- ", "* ", "• "] {
        if let Some(rest) = line.strip_prefix(prefix) {
            return rest.trim_start();
        }
    }
    line
}

fn parse_reply_line(line: &str) -> Option<ParsedFallbackReply> {
    let rest = line.strip_prefix('[')?;
    let close_idx = rest.find(']')?;
    let header = rest[..close_idx].trim();
    let mut after = rest[close_idx + 1..].trim();

    // Strip optional separator like `:` or `-` after `]`.
    if let Some(stripped) = after.strip_prefix(':') {
        after = stripped.trim();
    } else if let Some(stripped) = after.strip_prefix("- ") {
        after = stripped.trim();
    }

    let mut parts = header.split_whitespace();
    let thread_id = parts.next()?;
    let status_str = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    // Validate thread ID is `T<digits>`.
    let digits = thread_id.strip_prefix('T')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    let status = match status_str {
        "addressed" => ThreadStatus::Addressed,
        "needs_human" => ThreadStatus::NeedsHuman,
        "explained" => ThreadStatus::Explained,
        "in_progress" => ThreadStatus::InProgress,
        _ => return None,
    };

    if is_placeholder_or_quoted_template(after) {
        return None;
    }

    Some(ParsedFallbackReply {
        thread_id: thread_id.to_string(),
        status,
        message: after.to_string(),
    })
}

fn is_placeholder_or_quoted_template(msg: &str) -> bool {
    if msg.is_empty() {
        return true;
    }
    if msg == "..." || msg == "…" {
        return true;
    }
    if (msg.starts_with('<') && msg.ends_with('>'))
        || msg.contains("<summary>")
        || msg.contains("<message>")
        || msg.contains("<explanation>")
        || msg.contains("<reason>")
        || msg.contains("<reply>")
    {
        return true;
    }
    // Reject lines that look like echoed instruction text ending with a closing quote/backtick.
    if msg.ends_with('`') || msg.ends_with('"') || msg.ends_with('\'') {
        let lower = msg.to_ascii_lowercase();
        if lower.contains("summary") || lower.contains("...") || lower.contains("needs_human") {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        DiffHunk, DiffLine, DiffScope, FileImportance, FileStatus, ReviewId, ThreadAnchor,
        ThreadId, ThreadIntent, ThreadReply, VcsKind,
    };
    use std::collections::BTreeMap;

    fn sample_thread(
        id: u32,
        intent: ThreadIntent,
        status: ThreadStatus,
        body: &str,
    ) -> ReviewThread {
        ReviewThread {
            review_note: None,
            id: ThreadId::from_index(id),
            anchor: ThreadAnchor {
                kind: crate::model::AnchorKind::Lines,
                file: "src/auth.rs".into(),
                symbol_path: Some("verify_token".into()),
                start_line: 42,
                end_line: 48,
                hunk_hash: "abc123".into(),
                snippet: "if token.is_empty() { return false; }".into(),
                context_before: Vec::new(),
                context_after: Vec::new(),
                file_sha: None,
            },
            intent,
            status,
            body: body.into(),
            suggestion: None,
            drift: None,
            auto_submit: false,
            visibility: crate::model::ThreadVisibility::Private,
            host_ref: None,
            round: 1,
            created_at: 1_700_000_000,
            replies: vec![],
        }
    }

    fn sample_state(threads: Vec<ReviewThread>) -> ReviewState {
        ReviewState {
            name: None,
            branch: None,
            status: Default::default(),
            id: ReviewId::new("rev-42"),
            vcs: VcsKind::Git,
            repo_root: "/tmp/repo".into(),
            scope: DiffScope::Uncommitted,
            base_ref: None,
            commit_ref: None,
            pr_scope: None,
            round: 2,
            snapshots: vec![],
            turn: None,
            rex: Default::default(),
            threads,
            reviewed_hashes: BTreeMap::new(),
            agent_notes: Vec::new(),
            brief: None,
            commit_proposal: None,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_100,
        }
    }

    #[test]
    fn auto_dispatch_uses_inline_for_small_batch_and_pointer_for_large_batch() {
        let t1 = sample_thread(1, ThreadIntent::Fix, ThreadStatus::Sent, "Check empty input.");
        let t2 = sample_thread(
            2,
            ThreadIntent::Explain,
            ThreadStatus::Sent,
            "Why constant-time here?",
        );
        let state = sample_state(vec![t1.clone(), t2.clone()]);
        let refs = vec![&t1, &t2];

        let inline_prompt = build_dispatch_prompt(&state, &refs, DispatchMode::Auto);
        assert!(inline_prompt.contains("Check empty input."));
        assert!(inline_prompt.contains("Why constant-time here?"));
        assert!(!inline_prompt.contains("rex-scope agent list --review rev-42"));
        assert!(inline_prompt.contains("DO NOT edit files for explain/question threads"));
        assert!(inline_prompt.contains("rex-scope agent reply <ID>"));
        assert!(inline_prompt.contains("[T1 addressed] <summary>"));

        // 3 threads -> Pointer mode even if bodies are short.
        let t3 = sample_thread(3, ThreadIntent::Nit, ThreadStatus::Sent, "Rename var.");
        let refs3 = vec![&t1, &t2, &t3];
        let pointer_by_count = build_dispatch_prompt(&state, &refs3, DispatchMode::Auto);
        assert!(pointer_by_count.contains("rex-scope agent list --review rev-42"));
        assert!(!pointer_by_count.contains("Check empty input."));

        // 1 long thread (>= 400 chars) -> Pointer mode.
        let long_body = "x".repeat(405);
        let t_long = sample_thread(4, ThreadIntent::Fix, ThreadStatus::Sent, &long_body);
        let pointer_by_len = build_dispatch_prompt(&state, &[&t_long], DispatchMode::Auto);
        assert!(pointer_by_len.contains("rex-scope agent list --review rev-42"));
        assert!(!pointer_by_len.contains(&long_body));
    }

    #[test]
    fn dispatch_prompt_separates_read_only_from_actionable_threads() {
        let q = sample_thread(
            1,
            ThreadIntent::Question,
            ThreadStatus::Sent,
            "Does this hold across reconnects?",
        );
        let f = sample_thread(
            2,
            ThreadIntent::Fix,
            ThreadStatus::Sent,
            "Handle EOF cleanly.",
        );
        let state = sample_state(vec![q.clone(), f.clone()]);
        let prompt = build_dispatch_prompt(&state, &[&q, &f], DispatchMode::Inline);

        let ro_pos = prompt.find("Read-only threads").unwrap();
        let act_pos = prompt.find("Actionable threads").unwrap();
        let q_pos = prompt.find("### T1 [question]").unwrap();
        let f_pos = prompt.find("### T2 [fix]").unwrap();

        assert!(ro_pos < q_pos && q_pos < act_pos && act_pos < f_pos);
        assert!(prompt.contains("--status explained"));
        assert!(prompt.contains("--status needs_human"));
    }

    #[test]
    fn markdown_and_json_list_filter_resolved_and_include_anchor_details() {
        let mut t1 = sample_thread(1, ThreadIntent::Fix, ThreadStatus::Reopened, "Still panics.");
        t1.anchor.snippet.clear();
        t1.replies.push(ThreadReply {
            author: ReplyAuthor::Agent,
            body: "Tried adding guard.".into(),
            round: 1,
            created_at: 1_700_000_050,
            file_sha: None,
        });
        let t2 = sample_thread(2, ThreadIntent::Nit, ThreadStatus::Resolved, "Done nit.");
        let state = sample_state(vec![t1, t2]);

        let diffs = vec![FileDiff {
            path: "src/auth.rs".into(),
            old_path: None,
            status: FileStatus::Modified,
            importance: FileImportance::Core,
            muted: false,
            binary: false,
            added: 1,
            deleted: 0,
            file_sha: "deadbeef".into(),
            hunks: vec![DiffHunk {
                header: "@@ -42,1 +42,2 @@".into(),
                old_start: 42,
                old_count: 1,
                new_start: 42,
                new_count: 2,
                hash: "h1".into(),
                lines: vec![DiffLine {
                    kind: DiffLineKind::Add,
                    old_line: None,
                    new_line: Some(43),
                    text: "let token = token.trim();".into(),
                }],
            }],
            symbols: vec![],
        }];

        let md = format_agent_list_markdown(&state, &diffs, false);
        assert!(md.contains("T1 [fix] (reopened)"));
        assert!(md.contains("src/auth.rs:42-48"));
        assert!(md.contains("`verify_token`"));
        assert!(md.contains("+let token = token.trim();"));
        assert!(md.contains("Tried adding guard."));
        assert!(!md.contains("T2 [nit]"));

        let md_all = format_agent_list_markdown(&state, &diffs, true);
        assert!(md_all.contains("T2 [nit] (resolved)"));

        let json_open = format_agent_list_json(&state, false).unwrap();
        assert!(json_open.contains("\"T1\""));
        assert!(!json_open.contains("\"T2\""));
    }

    #[test]
    fn dispatch_and_markdown_include_diff_baseline_and_exact_ranges_with_symbols() {
        let mut t1 = sample_thread(1, ThreadIntent::Fix, ThreadStatus::Sent, "Fix range.");
        t1.anchor.start_line = 42;
        t1.anchor.end_line = 47;
        let mut t2 = sample_thread(2, ThreadIntent::Question, ThreadStatus::Sent, "Single line?");
        t2.anchor.start_line = 12;
        t2.anchor.end_line = 12;
        t2.anchor.symbol_path = None;

        let mut state = sample_state(vec![t1.clone(), t2.clone()]);
        state.scope = DiffScope::Branch;
        state.base_ref = Some("main".into());

        let inline = build_dispatch_prompt(&state, &[&t1, &t2], DispatchMode::Inline);
        assert!(inline.starts_with("Review: rev-42 | Repo: /tmp/repo | Scope: branch [ref: main] | Round: 2\n"));
        assert!(inline.contains("src/auth.rs:42-47 (`verify_token`)"));
        assert!(inline.contains("src/auth.rs:12\n"));

        let pointer = build_dispatch_prompt(&state, &[&t1, &t2], DispatchMode::Pointer);
        assert!(pointer.starts_with("Review: rev-42 | Repo: /tmp/repo | Scope: branch [ref: main] | Round: 2\n"));
        assert!(pointer.contains("- T1 [fix] src/auth.rs:42-47 (`verify_token`)"));
        assert!(pointer.contains("- T2 [question] src/auth.rs:12\n"));

        state.scope = DiffScope::Commit;
        state.commit_ref = Some("abc1234".into());
        let md = format_agent_list_markdown(&state, &[], false);
        assert!(md.contains("Review: rev-42 | Repo: /tmp/repo | Scope: commit [ref: abc1234] | Round: 2"));
        assert!(md.contains("src/auth.rs:42-47 (`verify_token`)"));
        assert!(md.contains("src/auth.rs:12\n"));
    }

    #[test]
    fn dispatch_prompt_with_verdict_prepends_sentence_and_leaves_none_unchanged() {
        let t1 = sample_thread(1, ThreadIntent::Fix, ThreadStatus::Sent, "Check bounds.");
        let state = sample_state(vec![t1.clone()]);
        let plain = build_dispatch_prompt(&state, &[&t1], DispatchMode::Inline);
        let none = build_dispatch_prompt_with_verdict(&state, &[&t1], DispatchMode::Inline, None);
        assert_eq!(plain, none);

        let with_verdict = build_dispatch_prompt_with_verdict(
            &state,
            &[&t1],
            DispatchMode::Inline,
            Some(ReviewVerdict::RequestChanges),
        );
        assert!(with_verdict.starts_with(ReviewVerdict::RequestChanges.sentence()));
        assert!(with_verdict.contains(&plain));
    }

    #[test]
    fn parse_scrollback_replies_handles_valid_lines_and_ignores_examples() {
        let captured = r#"
Some agent prompt echo:
- Sandbox fallback (if CLI execution is unavailable): print one plain line per thread like `[T1 addressed] <summary>` (or `needs_human`, `explained`, `in_progress`).
> [T1 addressed] quoted prompt example
`[T2 explained] backticked template`
Example: [T3 needs_human] inline example
[T1 addressed] <summary>
[T2 explained] ...
```text
[T9 addressed] inside a fenced code block should be ignored
```

[T1 in_progress] Checking verify_token edge cases
[T1 addressed] Added empty check in verify_token and verified with cargo test.
- [T2 explained] Constant-time compare prevents timing leaks across byte prefixes.
[T3 needs_human]: Should expired tokens return 401 or 403?
[T4 resolved] Agents are not allowed to set resolved
[T1 addressed] Added empty check in verify_token and verified with cargo test.
"#;

        let parsed = parse_scrollback_replies(captured);
        assert_eq!(
            parsed,
            vec![
                ParsedFallbackReply {
                    thread_id: "T1".into(),
                    status: ThreadStatus::InProgress,
                    message: "Checking verify_token edge cases".into(),
                },
                ParsedFallbackReply {
                    thread_id: "T1".into(),
                    status: ThreadStatus::Addressed,
                    message: "Added empty check in verify_token and verified with cargo test."
                        .into(),
                },
                ParsedFallbackReply {
                    thread_id: "T2".into(),
                    status: ThreadStatus::Explained,
                    message:
                        "Constant-time compare prevents timing leaks across byte prefixes.".into(),
                },
                ParsedFallbackReply {
                    thread_id: "T3".into(),
                    status: ThreadStatus::NeedsHuman,
                    message: "Should expired tokens return 401 or 403?".into(),
                },
            ]
        );
    }
}
