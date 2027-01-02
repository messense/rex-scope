use super::*;
use crate::forge::{Forge, GitHub};
use crate::model::ReviewVerdict;
use crate::rex::Delivery;

#[derive(Default)]
pub(super) struct Batch {
    // None follows pending drafts. Once curated, only explicit inclusions can join.
    pub included: Option<HashSet<ThreadId>>,
    pub focus: Option<ThreadId>,
    pub expanded: HashSet<ThreadId>,
    pub picking: bool,
    pub offer: Option<QueueOffer>,
    pub verdict: Option<ReviewVerdict>,
    pub publish_confirm: bool,
    pub publishing: Option<mpsc::Receiver<Result<String>>>,
}

pub(super) struct QueueOffer {
    pub block: String,
    pub submit: bool,
    pub ids: Vec<ThreadId>,
}

impl Batch {
    pub fn includes(&self, id: &ThreadId) -> bool {
        self.included.as_ref().is_none_or(|set| set.contains(id))
    }

    pub fn forget(&mut self, id: &ThreadId) {
        if let Some(set) = &mut self.included {
            set.remove(id);
        }
        self.expanded.remove(id);
        if self.focus.as_ref() == Some(id) {
            self.focus = None;
        }
        self.offer = None;
    }
}

impl App {
    pub(super) fn selected_drafts(&self) -> impl Iterator<Item = &ReviewThread> {
        self.state
            .threads
            .iter()
            .filter(|t| t.status.is_pending_send() && self.batch.includes(&t.id))
    }

    fn pending_ids(&self) -> Vec<ThreadId> {
        self.state
            .threads
            .iter()
            .filter(|t| t.status.is_pending_send())
            .map(|t| t.id.clone())
            .collect()
    }

    pub(super) fn preview_agent(&self) -> Option<String> {
        self.rex.as_ref()?;
        if self.linked_agent_gone {
            return None;
        }
        let id = self.state.rex.agent_block_id.as_deref()?;
        let short = crate::rex::short_block_id(id);
        Some(match &self.linked_agent_label {
            Some(label) => format!("#{short} · {label}"),
            None => format!("#{short}"),
        })
    }

    /// Keeps the script running that follows the linked agent's turns.
    pub(super) fn watch_agent(&self) {
        if self.store.is_some()
            && let (Some(rex), Some(review)) = (&self.rex, self.review_block_id())
            && let Some(block) = &self.state.rex.agent_block_id
        {
            let id = self.state.id.as_str();
            let _ = rex.ensure_watcher_running(block, review, id, &self.state.repo_root);
        }
    }

    pub(super) fn open_preview(&mut self) {
        if self.linked_agent_gone {
            self.refresh_linked_agent_label();
        }
        let ids = self.pending_ids();
        self.batch.offer = None;
        self.batch.publish_confirm = false;
        if ids.is_empty() {
            self.overlay = Overlay::None;
            self.show_status("No pending threads to preview.".into());
            return;
        }
        if self.batch.focus.as_ref().is_none_or(|id| !ids.contains(id)) {
            self.batch.focus = ids.first().cloned();
        }
        self.overlay = Overlay::Preview {
            scroll: usize::MAX,
            edit: None,
        };
    }

    pub(super) fn close_picker(&mut self) {
        self.overlay = Overlay::None;
        if std::mem::take(&mut self.batch.picking) {
            self.open_preview();
        }
    }

    pub(super) fn preview_click(&mut self, id: ThreadId) {
        self.batch.focus = Some(id);
        self.handle_preview_key(
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
            usize::MAX,
            None,
        );
    }

    pub(super) fn handle_preview_key(
        &mut self,
        key: KeyEvent,
        scroll: usize,
        edit: Option<TextInput>,
    ) {
        if let Some(mut text) = edit {
            match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter if !input::inserts_newline(key) => {
                    let note = (!text.trim().is_empty()).then(|| text.trim().to_owned());
                    let before = self.state.threads.clone();
                    for thread in &mut self.state.threads {
                        if thread.status.is_pending_send() && self.batch.includes(&thread.id) {
                            thread.review_note.clone_from(&note);
                        }
                    }
                    if let Err(e) = self.save_batch_edits(&before) {
                        self.state.threads = before;
                        self.show_error(format!("Could not save note: {e}"));
                        return;
                    }
                }
                code => {
                    match code {
                        _ if input::inserts_newline(key) => text.insert("\n"),
                        KeyCode::Up | KeyCode::Down => {
                            let width = self.hit_map.borrow().composer_width;
                            text.move_row(code == KeyCode::Down, width, 0);
                        }
                        _ => {
                            text.edit(key);
                        }
                    }
                    self.overlay = Overlay::Preview {
                        scroll,
                        edit: Some(text),
                    };
                    return;
                }
            }
            self.open_preview();
            return;
        }
        let ids = self.pending_ids();
        let index = ids
            .iter()
            .position(|id| Some(id) == self.batch.focus.as_ref())
            .unwrap_or(0);
        let current = ids.get(index).cloned();
        // A page scroll may move the active item off screen. Reveal its
        // heading before a keyboard toggle or destructive action can apply.
        if scroll != usize::MAX && matches!(key.code, KeyCode::Char(' ' | 'D') | KeyCode::Delete)
            && !self.hit_map.borrow().regions.iter().any(|(_,target)| {
                matches!(target, ClickTarget::PreviewItem(id) if Some(id)==current.as_ref())
            })
        {
            self.overlay = Overlay::Preview { scroll: usize::MAX, edit: None };
            return;
        }
        if key.code != KeyCode::Char('Q') {
            self.batch.offer = None;
        }
        if self.batch.publish_confirm {
            match key.code {
                KeyCode::Enter => {
                    self.batch.publish_confirm = false;
                    self.publish_selected_to_pr();
                }
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.batch.publish_confirm = false;
                }
                _ => {}
            }
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('g' | 'G'))
        {
            if self.batch.publishing.is_some() {
                self.show_status("Already publishing to GitHub PR…".into());
            } else if self.selected_drafts().next().is_none() {
                self.show_status("No threads selected.".into());
            } else {
                self.batch.offer = None;
                self.batch.publish_confirm = true;
            }
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'p') => self.overlay = Overlay::None,
            KeyCode::Char('j' | 'k') | KeyCode::Down | KeyCode::Up => {
                let delta = if matches!(key.code, KeyCode::Char('j') | KeyCode::Down) {
                    1
                } else {
                    -1
                };
                self.batch.focus = ids.get(apply_delta(index, delta, ids.len())).cloned();
                self.overlay = Overlay::Preview {
                    scroll: usize::MAX,
                    edit: None,
                };
            }
            KeyCode::PageDown => self.scroll_overlay(6),
            KeyCode::PageUp => self.scroll_overlay(-6),
            KeyCode::Char(' ') => {
                if let Some(id) = current {
                    let set = self
                        .batch
                        .included
                        .get_or_insert_with(|| ids.into_iter().collect());
                    if !set.remove(&id) {
                        set.insert(id);
                    }
                }
            }
            KeyCode::Char('A') => self.batch.included = Some(ids.into_iter().collect()),
            KeyCode::Enter if self.preview_agent().is_some() => self.send_selected(true),
            KeyCode::Enter if self.rex.is_some() => self.open_agent_picker(),
            KeyCode::Enter => self.copy_review(),
            KeyCode::Char('l' | 'h') | KeyCode::Right | KeyCode::Left => {
                if let Some(id) = current {
                    if !self.batch.expanded.remove(&id) {
                        self.batch.expanded.insert(id);
                    }
                    self.overlay = Overlay::Preview {
                        scroll: usize::MAX,
                        edit: None,
                    };
                }
            }
            KeyCode::Delete | KeyCode::Char('D') => {
                if let Some(i) = self
                    .state
                    .threads
                    .iter()
                    .position(|t| Some(&t.id) == current.as_ref())
                {
                    self.change_draft(i, true);
                    if self.pending_send_count() > 0 {
                        self.open_preview();
                    }
                }
            }
            KeyCode::Char('e') if self.selected_drafts().next().is_some() => {
                let note = self
                    .selected_drafts()
                    .find_map(|t| t.review_note.clone())
                    .unwrap_or_default();
                self.overlay = Overlay::Preview {
                    scroll: 0,
                    edit: Some(note.into()),
                };
            }
            KeyCode::Char('y') => self.copy_review(),
            KeyCode::Char('v') => {
                self.batch.verdict = ReviewVerdict::cycle(self.batch.verdict);
            }
            KeyCode::Char('@') if self.rex.is_some() => self.open_agent_picker(),
            KeyCode::Char('Q') => {
                if let Some(offer) = self.batch.offer.take()
                    && self.state.rex.agent_block_id.as_ref() == Some(&offer.block)
                {
                    self.deliver(offer.ids, offer.submit, true);
                }
            }
            KeyCode::Char(c @ ('s' | 'S')) => self.send_selected(c == 'S'),
            _ => {}
        }
    }

    fn send_selected(&mut self, submit: bool) {
        let selected: Vec<_> = self.selected_drafts().map(|t| t.id.clone()).collect();
        if selected.is_empty() {
            self.show_status("No threads selected.".into());
        } else if self.preview_agent().is_none() {
            self.show_status("Choose an agent or use y to copy.".into());
        } else {
            self.dispatch_thread_ids(selected, submit);
        }
    }

    pub(super) fn batch_publishing(&self) -> bool {
        self.batch.publishing.is_some()
    }

    pub(super) fn poll_batch_publish(&mut self) -> bool {
        let Some(rx) = &self.batch.publishing else {
            return false;
        };
        match rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.batch.publishing = None;
                self.show_error("GitHub PR publish stopped unexpectedly.".into());
                true
            }
            Ok(Ok(summary)) => {
                self.batch.publishing = None;
                self.show_status(summary);
                true
            }
            Ok(Err(err)) => {
                self.batch.publishing = None;
                self.show_error(format!("Cannot publish to GitHub PR: {err}"));
                true
            }
        }
    }

    pub(super) fn publish_selected_to_pr(&mut self) {
        let threads: Vec<ReviewThread> = self.selected_drafts().cloned().collect();
        if threads.is_empty() {
            self.show_status("No threads selected.".into());
            return;
        }
        let count = threads.len();
        let root = self.repo.root.clone();
        let (tx, rx) = mpsc::channel();
        self.batch.publishing = Some(rx);
        self.overlay = Overlay::None;
        self.show_status(format!(
            "Publishing {} to GitHub PR…",
            render::plural(count, "thread")
        ));
        std::thread::spawn(move || {
            let result = publish_threads_to_pr(&GitHub::default(), &root, &threads);
            let _ = tx.send(result);
        });
    }

    pub(super) fn save_batch_edits(&self, before: &[ReviewThread]) -> Result<()> {
        if let Some(store) = &self.store {
            store.mutate(self.state.id.as_str(), |st| {
                anyhow::ensure!(
                    same_threads(&st.threads, before),
                    "Drafts changed. Refresh the review."
                );
                st.threads.clone_from(&self.state.threads);
                Ok(())
            })?;
        }
        Ok(())
    }
}

fn same_threads(a: &[ReviewThread], b: &[ReviewThread]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(left, right)| {
            if left.drift == right.drift {
                return left == right;
            }
            let mut normalized = left.clone();
            normalized.drift = right.drift;
            &normalized == right
        })
}

impl App {
    pub(super) fn reconcile_batch(&mut self, disk: &ReviewState) {
        let target_changed = self.state.rex.agent_block_id != disk.rex.agent_block_id;
        if target_changed {
            self.linked_agent_label = None;
            self.linked_agent_gone = false;
            self.pending_paste_submit = None;
        }
        if !target_changed && same_threads(&disk.threads, &self.state.threads) {
            return;
        }
        self.batch.offer = None;
        self.batch.picking = false;
        let old: HashMap<_, _> = self.state.threads.iter().map(|t| (&t.id, t)).collect();
        if self.batch.included.is_some() || matches!(self.overlay, Overlay::Preview { .. }) {
            self.batch.included = Some(
                disk.threads
                    .iter()
                    .filter(|t| {
                        !target_changed
                            && t.status.is_pending_send()
                            && self.batch.includes(&t.id)
                            && old.get(&t.id).is_some_and(|prev| {
                                same_threads(std::slice::from_ref(*prev), std::slice::from_ref(*t))
                            })
                    })
                    .map(|t| t.id.clone())
                    .collect(),
            );
        }
        if matches!(self.overlay, Overlay::Preview { .. }) {
            self.overlay = Overlay::None;
            self.show_status("Drafts or destination changed · p review again".into());
        }
    }

    pub(super) fn dispatch_thread_ids(&mut self, ids: Vec<ThreadId>, submit: bool) {
        if self.preview_agent().is_none() && !ids.is_empty() {
            self.batch.focus = ids.first().cloned();
            self.batch.included = Some(ids.into_iter().collect());
            self.open_preview();
            self.show_status("Choose an agent with @ or copy with y.".into());
            return;
        }
        self.deliver(ids, submit, false);
    }

    fn deliver(&mut self, ids: Vec<ThreadId>, submit: bool, queue: bool) {
        if let Err(err) = self.try_deliver(ids, submit, queue) {
            self.show_error(format!("Cannot deliver: {err}"));
        }
    }

    fn try_deliver(&mut self, ids: Vec<ThreadId>, submit: bool, queue: bool) -> Result<()> {
        use anyhow::ensure;
        let block = self
            .state
            .rex
            .agent_block_id
            .clone()
            .context("Choose an agent first")?;
        let store = self.store.clone().context("Agent disabled")?;
        let rex = self.rex.clone().context("No Rex connection")?;
        ensure!(
            Some(block.as_str()) != self.review_block_id(),
            "Invalid agent block"
        );
        let selected: HashSet<_> = ids.iter().collect();
        let originals: Vec<_> = self
            .state
            .threads
            .iter()
            .filter(|t| selected.contains(&t.id))
            .cloned()
            .collect();
        let flushing = originals.iter().all(|t| t.status == ThreadStatus::Queued);
        ensure!(
            !ids.is_empty()
                && originals.len() == ids.len()
                && (flushing || originals.iter().all(|t| t.status.is_pending_send())),
            "Batch changed"
        );
        let busy = match rex.agent_status(&block)? {
            AgentActivity::Idle | AgentActivity::Done => {
                crate::rex::pane_has_unsent_draft(&rex.capture_block(&block, 60)?)
            }
            AgentActivity::Working | AgentActivity::Blocked => true,
            _ => anyhow::bail!("Check the linked agent with @"),
        };
        if busy && !queue {
            ensure!(!flushing, "Agent busy or composer occupied. Kept queued.");
            if !matches!(self.overlay, Overlay::Preview { .. }) {
                self.batch.included = Some(ids.iter().cloned().collect());
                self.open_preview();
            }
            self.batch.offer = Some(QueueOffer { block, submit, ids });
            self.show_warning("Agent busy or composer occupied · Q queue · Esc keep drafts".into());
            return Ok(());
        }
        // A busy check or preview must never create a round or touch the index.
        let round = self.state.round;
        let snapshot_count = self.state.snapshots.len();
        let turn = self.state.turn.clone();
        if !flushing {
            if let Ok(snapshot) = vcs::capture_snapshot(&self.repo) {
                self.record_round(snapshot, &ids);
                // The agent's turn starts when this request is sent, not while queued mid-turn.
                if !queue {
                    self.state.turn = None;
                }
            }
            self.state.round += 1;
        }
        let claim = store.mutate(self.state.id.as_str(), |disk| {
            ensure!(
                disk.rex.agent_block_id.as_ref() == Some(&block)
                    && disk.round == round
                    && same_threads(&disk.threads, &self.state.threads),
                "Drafts or agent changed. Refresh first."
            );
            disk.round = self.state.round;
            disk.snapshots.clone_from(&self.state.snapshots);
            disk.turn.clone_from(&self.state.turn);
            for t in &mut disk.threads {
                if selected.contains(&t.id) {
                    t.status = if queue {
                        ThreadStatus::Queued
                    } else {
                        ThreadStatus::Sent
                    };
                    t.auto_submit = queue && submit;
                }
            }
            Ok(())
        });
        if let Err(e) = claim {
            self.state.round = round;
            self.state.snapshots.truncate(snapshot_count);
            self.state.turn = turn;
            return Err(e);
        }
        let count = ids.len();
        let mut submitted = false;
        if !queue {
            let refs = originals.iter().collect::<Vec<_>>();
            let prompt = agent::build_dispatch_prompt_with_verdict(
                &self.state,
                &refs,
                DispatchMode::Auto,
                self.batch.verdict,
            );
            let delivery = rex.send_to_block(&block, &prompt, submit);
            submitted = matches!(delivery, Ok(Delivery::Submitted));
            if let Err(error) = delivery {
                let claimed_round = self.state.round;
                self.state.round = round;
                self.state.snapshots.truncate(snapshot_count);
                self.state.turn.clone_from(&turn);
                store.mutate(self.state.id.as_str(), |disk| {
                    ensure!(
                        disk.round == claimed_round,
                        "Delivery failed. Check review before retrying."
                    );
                    let by_id: HashMap<_, _> = originals.iter().map(|t| (&t.id, t)).collect();
                    for t in &mut disk.threads {
                        if let Some(original) = by_id.get(&t.id) {
                            ensure!(
                                t.status == ThreadStatus::Sent,
                                "Thread changed after delivery failure"
                            );
                            t.status = original.status;
                            t.auto_submit = original.auto_submit;
                        }
                    }
                    disk.round = round;
                    disk.snapshots.truncate(snapshot_count);
                    disk.turn = turn;
                    Ok(())
                })?;
                return Err(error);
            }
            self.pending_paste_submit = (!submitted).then(|| PendingPasteSubmit {
                block_id: block.clone(),
                thread_ids: ids.clone(),
                review_id: self.state.id.to_string(),
            });
        }
        for t in &mut self.state.threads {
            if selected.contains(&t.id) {
                t.status = if queue {
                    ThreadStatus::Queued
                } else {
                    ThreadStatus::Sent
                };
                t.auto_submit = queue && submit;
                self.batch.forget(&t.id);
            }
        }
        if self.pending_send_count() == 0 {
            let publishing = self.batch.publishing.take();
            self.batch = Batch {
                publishing,
                ..Batch::default()
            };
        }
        self.overlay = Overlay::None;
        self.batch.picking = false;
        let comments = render::plural(count, "comment");
        if queue {
            self.show_warning(format!(
                "Queued {count} for {} when idle",
                if submit { "submission" } else { "paste only" }
            ));
        } else if submitted {
            self.show_status(format!("Sent {comments} to {}.", self.agent_name()));
        } else if submit {
            self.show_warning(format!(
                "Pasted {comments}, but could not confirm the prompt · Shift+S to submit"
            ));
        } else {
            self.show_status(format!(
                "Pasted {comments} to {} · Shift+S to submit",
                self.agent_name()
            ));
        }
        self.watch_agent();
        Ok(())
    }
}

fn format_thread_for_pr(thread: &ReviewThread) -> String {
    let mut parts = vec![format!("[{}] {}", thread.intent.label(), thread.body.trim())];
    if let Some(suggestion) = &thread.suggestion
        && !suggestion.trim().is_empty()
    {
        parts.push(format!("```suggestion\n{suggestion}\n```"));
    }
    if let Some(note) = &thread.review_note
        && !note.trim().is_empty()
    {
        parts.push(note.trim().to_owned());
    }
    parts.join("\n\n")
}

pub(super) fn publish_threads_to_pr<F: Forge>(
    forge: &F,
    root: &Path,
    threads: &[ReviewThread],
) -> Result<String> {
    let pr = forge.current_pull_request(root)?;
    let mut posted = 0usize;
    for thread in threads {
        let body = format_thread_for_pr(thread);
        let can_inline = thread.anchor.kind != crate::model::AnchorKind::File
            && thread.anchor.start_line > 0
            && pr.head_sha.is_some();
        if can_inline
            && forge
                .post_inline_comment(
                    root,
                    &pr,
                    &thread.anchor.file,
                    thread.anchor.start_line,
                    false,
                    &body,
                )
                .is_ok()
        {
            posted += 1;
            continue;
        }
        let fallback_body = format!("**{}**\n\n{body}", thread.anchor.location());
        forge.post_issue_comment(root, &pr, &fallback_body)?;
        posted += 1;
    }
    Ok(format!(
        "Posted {} to PR #{}",
        render::plural(posted, "comment"),
        pr.number
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::{PullRequest, PullRequestTarget};
    use std::cell::RefCell;

    struct FakeForge {
        pr: PullRequest,
        fail_inline_on: Option<String>,
        inline_calls: RefCell<Vec<(String, u32, String)>>,
        issue_calls: RefCell<Vec<String>>,
    }

    impl Forge for FakeForge {
        fn pull_request(&self, _root: &Path, _target: &PullRequestTarget) -> Result<PullRequest> {
            Ok(self.pr.clone())
        }

        fn post_inline_comment(
            &self,
            _root: &Path,
            _pr: &PullRequest,
            path: &str,
            line: u32,
            _old_side: bool,
            body: &str,
        ) -> Result<()> {
            if self.fail_inline_on.as_deref() == Some(path) {
                anyhow::bail!("422 line not in diff");
            }
            self.inline_calls
                .borrow_mut()
                .push((path.to_owned(), line, body.to_owned()));
            Ok(())
        }

        fn post_issue_comment(&self, _root: &Path, _pr: &PullRequest, body: &str) -> Result<()> {
            self.issue_calls.borrow_mut().push(body.to_owned());
            Ok(())
        }
    }

    #[test]
    fn publish_threads_posts_inline_and_falls_back_for_file_or_unanchored_threads() {
        let forge = FakeForge {
            pr: PullRequest {
                number: 42,
                title: "Demo".into(),
                url: "https://github.com/org/repo/pull/42".into(),
                author: "dev".into(),
                state: "OPEN".into(),
                source: "feat".into(),
                target: "main".into(),
                head_sha: Some("deadbeef".into()),
                body: String::new(),
                checks: Vec::new(),
                discussion: Vec::new(),
                warnings: Vec::new(),
                allow_local_jumps: true,
            },
            fail_inline_on: Some("src/outside.rs".into()),
            inline_calls: RefCell::new(Vec::new()),
            issue_calls: RefCell::new(Vec::new()),
        };
        let make_thread = |id: u32, kind: AnchorKind, file: &str, line: u32, body: &str| {
            ReviewThread {
                id: ThreadId::from_index(id),
                anchor: ThreadAnchor {
                    kind,
                    file: file.into(),
                    symbol_path: None,
                    start_line: line,
                    end_line: line,
                    hunk_hash: String::new(),
                    file_sha: None,
                    snippet: String::new(),
                },
                intent: ThreadIntent::Fix,
                status: ThreadStatus::Draft,
                body: body.into(),
                suggestion: None,
                drift: None,
                auto_submit: false,
                round: 1,
                created_at: 0,
                replies: Vec::new(),
                review_note: None,
            }
        };
        let threads = vec![
            make_thread(1, AnchorKind::Lines, "src/lib.rs", 12, "Check bounds"),
            make_thread(2, AnchorKind::File, "Cargo.toml", 1, "Bump MSRV"),
            make_thread(3, AnchorKind::Lines, "src/outside.rs", 99, "Out of hunk"),
        ];
        let summary = publish_threads_to_pr(&forge, Path::new("."), &threads).unwrap();
        assert_eq!(summary, "Posted 3 comments to PR #42");
        assert_eq!(forge.inline_calls.borrow().len(), 1);
        assert_eq!(forge.inline_calls.borrow()[0].0, "src/lib.rs");
        assert_eq!(forge.inline_calls.borrow()[0].1, 12);
        assert_eq!(forge.issue_calls.borrow().len(), 2);
        assert!(forge.issue_calls.borrow()[0].contains("Cargo.toml"));
        assert!(forge.issue_calls.borrow()[1].contains("src/outside.rs:99"));
    }
}
