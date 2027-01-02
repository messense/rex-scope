use super::*;
use crate::forge::{Forge, GitHub, PostedCommentRef, PublishCheck, validate_pr_anchor};
use crate::model::{HostThreadRef, ReviewVerdict, ThreadVisibility};
use crate::rex::Delivery;

pub(super) enum PublishUpdate {
    Posted {
        thread_id: ThreadId,
        pr_number: u64,
        posted: PostedCommentRef,
    },
    Failed {
        thread_id: ThreadId,
        error: String,
    },
    Finished {
        pr_number: u64,
        posted: usize,
        skipped: usize,
        failed: usize,
    },
    Fatal(String),
}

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
    pub publishing: Option<mpsc::Receiver<PublishUpdate>>,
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

    pub(super) fn selected_host_drafts(&self) -> impl Iterator<Item = &ReviewThread> {
        self.selected_drafts().filter(|t| {
            t.is_host_draft()
                && t.host_ref
                    .as_ref()
                    .and_then(|r| r.comment_id.as_ref())
                    .is_none()
        })
    }

    pub(super) fn toggle_thread_visibility(&mut self, selected: usize) {
        let Some(thread) = self.state.threads.get(selected) else {
            return;
        };
        if thread.is_host_posted() {
            self.show_status("Already posted to GitHub PR; cannot demote to private.".into());
            return;
        }
        if !thread.status.is_pending_send() {
            self.show_status("Only pending draft threads can toggle GitHub visibility.".into());
            return;
        }
        let before = self.state.threads.clone();
        let (id, promoted) = {
            let tr = &mut self.state.threads[selected];
            let promoted = if tr.is_private() {
                tr.promote_to_host_draft()
            } else {
                !tr.demote_to_private()
            };
            (tr.id.clone(), promoted)
        };
        if let Err(err) = self.save_batch_edits(&before) {
            self.state.threads = before;
            self.show_error(format!("Could not update visibility: {err}"));
            return;
        }
        if promoted {
            self.show_status(format!("Promoted {id} to GH draft · Ctrl+G in Send to post"));
        } else {
            self.show_status(format!("Demoted {id} to private (agent-only)"));
        }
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
            } else if self.selected_host_drafts().next().is_none() {
                self.show_status(
                    "No GH drafts selected · press G to promote drafts (private question/explain threads stay local)"
                        .into(),
                );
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
            KeyCode::Char('G') => {
                if let Some(i) = self
                    .state
                    .threads
                    .iter()
                    .position(|t| Some(&t.id) == current.as_ref())
                {
                    self.toggle_thread_visibility(i);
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
            KeyCode::Char('V') => {
                self.batch.verdict = ReviewVerdict::cycle_prev(self.batch.verdict);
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
        let mut updates = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.batch.publishing {
            loop {
                match rx.try_recv() {
                    Ok(update) => updates.push(update),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        } else {
            return false;
        }
        if updates.is_empty() && !disconnected {
            return false;
        }
        let mut first_error: Option<(ThreadId, String)> = None;
        let mut finished = false;
        for update in updates {
            match update {
                PublishUpdate::Posted {
                    thread_id,
                    pr_number,
                    posted,
                } => {
                    self.record_host_posted(&thread_id, pr_number, posted);
                }
                PublishUpdate::Failed { thread_id, error } => {
                    if first_error.is_none() {
                        first_error = Some((thread_id, error));
                    }
                }
                PublishUpdate::Finished {
                    pr_number,
                    posted,
                    skipped,
                    failed,
                } => {
                    finished = true;
                    self.batch.publishing = None;
                    if failed == 0 {
                        let skip_note = if skipped > 0 {
                            format!(" ({skipped} already posted)")
                        } else {
                            String::new()
                        };
                        self.show_status(format!(
                            "Posted {} to PR #{pr_number}{skip_note}",
                            render::plural(posted, "comment")
                        ));
                    } else {
                        let detail = first_error
                            .as_ref()
                            .map(|(id, err)| format!(" · {id}: {err}"))
                            .unwrap_or_default();
                        self.show_error(format!(
                            "Posted {posted}, failed {failed} on PR #{pr_number} (retrying skips posted){detail}"
                        ));
                    }
                }
                PublishUpdate::Fatal(err) => {
                    finished = true;
                    self.batch.publishing = None;
                    self.show_error(format!("Cannot publish to GitHub PR: {err}"));
                }
            }
        }
        if disconnected && !finished {
            self.batch.publishing = None;
            self.show_error("GitHub PR publish stopped unexpectedly.".into());
        }
        true
    }

    fn record_host_posted(
        &mut self,
        thread_id: &ThreadId,
        pr_number: u64,
        posted: PostedCommentRef,
    ) {
        if let Some(thread) = self.state.threads.iter_mut().find(|t| &t.id == thread_id) {
            thread.visibility = ThreadVisibility::HostPosted;
            thread.host_ref = Some(HostThreadRef {
                pr_number,
                comment_id: Some(posted.comment_id),
                thread_node_id: posted.thread_node_id,
                host_resolved: false,
                deleted_on_host: false,
                posted_at: Some(unix_now()),
            });
            if let Some(store) = &self.store {
                let _ = store.save(&self.state);
            }
        }
    }

    pub(super) fn publish_selected_to_pr(&mut self) {
        let threads: Vec<ReviewThread> = self.selected_host_drafts().cloned().collect();
        if threads.is_empty() {
            self.show_status(
                "No GH drafts selected · press G to promote drafts (private question/explain threads stay local)"
                    .into(),
            );
            return;
        }
        let count = threads.len();
        let root = self.repo.root.clone();
        let diffs = self.diffs.clone();
        let (tx, rx) = mpsc::channel();
        self.batch.publishing = Some(rx);
        self.overlay = Overlay::None;
        self.show_status(format!(
            "Publishing {} to GitHub PR…",
            render::plural(count, "GH draft")
        ));
        std::thread::spawn(move || {
            let res = publish_threads_to_pr_stream(
                &GitHub::default(),
                &root,
                &threads,
                &diffs,
                |update| {
                    let _ = tx.send(update);
                },
            );
            if let Err(err) = res {
                let _ = tx.send(PublishUpdate::Fatal(err.to_string()));
            }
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

fn format_fallback_body(thread: &ReviewThread, body: &str) -> String {
    let mut parts = vec![format!("**{}**", thread.anchor.location())];
    if !thread.anchor.snippet.trim().is_empty() {
        let quoted: String = thread
            .anchor
            .snippet
            .lines()
            .take(12)
            .map(|l| format!("> {l}"))
            .collect::<Vec<_>>()
            .join("\n");
        parts.push(quoted);
    }
    parts.push(body.to_owned());
    parts.join("\n\n")
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct PublishReport {
    pub pr_number: u64,
    pub posted: Vec<(ThreadId, PostedCommentRef)>,
    pub skipped: usize,
    pub failed: Vec<(ThreadId, String)>,
}

pub(super) fn publish_threads_to_pr_stream<F: Forge>(
    forge: &F,
    root: &Path,
    threads: &[ReviewThread],
    diffs: &[FileDiff],
    mut emit: impl FnMut(PublishUpdate),
) -> Result<PublishReport> {
    let mut skipped = 0usize;
    let mut eligible = Vec::new();
    for thread in threads {
        if thread.is_host_posted()
            || thread
                .host_ref
                .as_ref()
                .and_then(|r| r.comment_id.as_ref())
                .is_some()
        {
            skipped += 1;
            continue;
        }
        if thread.is_host_draft() {
            eligible.push(thread);
        }
    }
    anyhow::ensure!(
        !eligible.is_empty(),
        "No unposted GH drafts selected; press G to promote drafts first"
    );
    let pr = forge.current_pull_request(root)?;
    let mut report = PublishReport {
        pr_number: pr.number,
        posted: Vec::new(),
        skipped,
        failed: Vec::new(),
    };
    for thread in eligible {
        let body = format_thread_for_pr(thread);
        let check = validate_pr_anchor(&thread.anchor, diffs);
        let post_result = match check {
            PublishCheck::InlineSingleLine { line, old_side } if pr.head_sha.is_some() => {
                match forge.post_inline_comment(
                    root,
                    &pr,
                    &thread.anchor.file,
                    None,
                    line,
                    old_side,
                    &body,
                ) {
                    Ok(posted_ref) => Ok(posted_ref),
                    Err(err) if err.to_string().contains("422") => {
                        let fallback = format_fallback_body(thread, &body);
                        forge.post_issue_comment(root, &pr, &fallback)
                    }
                    Err(err) => Err(err),
                }
            }
            PublishCheck::InlineMultiLine {
                start_line,
                line,
                old_side,
            } if pr.head_sha.is_some() => {
                match forge.post_inline_comment(
                    root,
                    &pr,
                    &thread.anchor.file,
                    Some(start_line),
                    line,
                    old_side,
                    &body,
                ) {
                    Ok(posted_ref) => Ok(posted_ref),
                    Err(err) if err.to_string().contains("422") => {
                        let fallback = format_fallback_body(thread, &body);
                        forge.post_issue_comment(root, &pr, &fallback)
                    }
                    Err(err) => Err(err),
                }
            }
            PublishCheck::FileFallback { .. }
            | PublishCheck::InlineSingleLine { .. }
            | PublishCheck::InlineMultiLine { .. } => {
                let fallback = format_fallback_body(thread, &body);
                forge.post_issue_comment(root, &pr, &fallback)
            }
        };
        match post_result {
            Ok(posted) => {
                emit(PublishUpdate::Posted {
                    thread_id: thread.id.clone(),
                    pr_number: pr.number,
                    posted: posted.clone(),
                });
                report.posted.push((thread.id.clone(), posted));
            }
            Err(err) => {
                let msg = err.to_string();
                emit(PublishUpdate::Failed {
                    thread_id: thread.id.clone(),
                    error: msg.clone(),
                });
                report.failed.push((thread.id.clone(), msg));
            }
        }
    }
    emit(PublishUpdate::Finished {
        pr_number: pr.number,
        posted: report.posted.len(),
        skipped: report.skipped,
        failed: report.failed.len(),
    });
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::{PullRequest, PullRequestTarget};
    use crate::model::{DiffHunk, DiffLine, FileImportance};
    use std::cell::RefCell;

    type InlineCall = (String, Option<u32>, u32, bool, String);

    struct FakeForge {
        pr: PullRequest,
        fail_inline_on: Option<String>,
        fail_once_on: RefCell<Option<String>>,
        next_id: RefCell<u64>,
        inline_calls: RefCell<Vec<InlineCall>>,
        issue_calls: RefCell<Vec<String>>,
    }

    impl FakeForge {
        fn new(pr: PullRequest) -> Self {
            Self {
                pr,
                fail_inline_on: None,
                fail_once_on: RefCell::new(None),
                next_id: RefCell::new(100),
                inline_calls: RefCell::new(Vec::new()),
                issue_calls: RefCell::new(Vec::new()),
            }
        }

        fn next_ref(&self) -> PostedCommentRef {
            let mut id = self.next_id.borrow_mut();
            *id += 1;
            PostedCommentRef {
                comment_id: id.to_string(),
                thread_node_id: Some(format!("PRRC_{}", *id)),
            }
        }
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
            start_line: Option<u32>,
            line: u32,
            old_side: bool,
            body: &str,
        ) -> Result<PostedCommentRef> {
            if self.fail_once_on.borrow().as_deref() == Some(path) {
                *self.fail_once_on.borrow_mut() = None;
                anyhow::bail!("503 transient outage");
            }
            if self.fail_inline_on.as_deref() == Some(path) {
                anyhow::bail!("422 line not in diff");
            }
            self.inline_calls.borrow_mut().push((
                path.to_owned(),
                start_line,
                line,
                old_side,
                body.to_owned(),
            ));
            Ok(self.next_ref())
        }

        fn post_issue_comment(
            &self,
            _root: &Path,
            _pr: &PullRequest,
            body: &str,
        ) -> Result<PostedCommentRef> {
            self.issue_calls.borrow_mut().push(body.to_owned());
            Ok(self.next_ref())
        }
    }

    fn demo_pr() -> PullRequest {
        PullRequest {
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
        }
    }

    fn demo_diffs() -> Vec<FileDiff> {
        vec![FileDiff {
            path: "src/lib.rs".into(),
            old_path: None,
            status: FileStatus::Modified,
            importance: FileImportance::Core,
            muted: false,
            binary: false,
            added: 3,
            deleted: 0,
            file_sha: "sha1".into(),
            hunks: vec![DiffHunk {
                header: "@@ -10,1 +10,4 @@".into(),
                old_start: 10,
                old_count: 1,
                new_start: 10,
                new_count: 4,
                hash: "h1".into(),
                lines: vec![
                    DiffLine { kind: DiffLineKind::Context, old_line: Some(10), new_line: Some(10), text: "fn a() {".into() },
                    DiffLine { kind: DiffLineKind::Add, old_line: None, new_line: Some(11), text: "    let x = 1;".into() },
                    DiffLine { kind: DiffLineKind::Add, old_line: None, new_line: Some(12), text: "    let y = 2;".into() },
                    DiffLine { kind: DiffLineKind::Add, old_line: None, new_line: Some(13), text: "}".into() },
                ],
            }],
            symbols: Vec::new(),
        }]
    }

    #[test]
    fn publish_threads_posts_inline_multiline_and_falls_back_cleanly() {
        let forge = FakeForge::new(demo_pr());
        let diffs = demo_diffs();
        let make_thread = |id: u32, kind: AnchorKind, file: &str, start: u32, end: u32, body: &str| {
            ReviewThread {
                id: ThreadId::from_index(id),
                anchor: ThreadAnchor {
                    kind,
                    file: file.into(),
                    symbol_path: None,
                    start_line: start,
                    end_line: end,
                    hunk_hash: String::new(),
                    file_sha: None,
                    snippet: "let x = 1;".into(),
                    context_before: Vec::new(),
                    context_after: Vec::new(),
                },
                intent: ThreadIntent::Fix,
                status: ThreadStatus::Draft,
                body: body.into(),
                suggestion: None,
                drift: None,
                auto_submit: false,
                visibility: ThreadVisibility::HostDraft,
                host_ref: None,
                round: 1,
                created_at: 0,
                replies: Vec::new(),
                review_note: None,
            }
        };
        let threads = vec![
            make_thread(1, AnchorKind::Lines, "src/lib.rs", 11, 12, "Check bounds"),
            make_thread(2, AnchorKind::File, "Cargo.toml", 1, 1, "Bump MSRV"),
            make_thread(3, AnchorKind::Lines, "src/lib.rs", 99, 99, "Out of hunk"),
        ];
        let report =
            publish_threads_to_pr_stream(&forge, Path::new("."), &threads, &diffs, |_| {}).unwrap();
        assert_eq!(report.posted.len(), 3);
        assert!(report.failed.is_empty());
        assert_eq!(forge.inline_calls.borrow().len(), 1);
        assert_eq!(forge.inline_calls.borrow()[0].0, "src/lib.rs");
        assert_eq!(forge.inline_calls.borrow()[0].1, Some(11));
        assert_eq!(forge.inline_calls.borrow()[0].2, 12);
        assert_eq!(forge.issue_calls.borrow().len(), 2);
        assert!(forge.issue_calls.borrow()[0].contains("Cargo.toml"));
        assert!(forge.issue_calls.borrow()[1].contains("src/lib.rs:99"));
        assert!(forge.issue_calls.borrow()[1].contains("> let x = 1;"));
    }

    #[test]
    fn publish_threads_never_posts_private_threads() {
        let forge = FakeForge::new(demo_pr());
        let diffs = demo_diffs();
        let private_q = ReviewThread {
            id: ThreadId::from_index(1),
            anchor: ThreadAnchor {
                kind: AnchorKind::Lines,
                file: "src/lib.rs".into(),
                symbol_path: None,
                start_line: 11,
                end_line: 11,
                hunk_hash: String::new(),
                file_sha: None,
                snippet: String::new(),
                context_before: Vec::new(),
                context_after: Vec::new(),
            },
            intent: ThreadIntent::Question,
            status: ThreadStatus::Draft,
            body: "Private agent question".into(),
            suggestion: None,
            drift: None,
            auto_submit: false,
            visibility: ThreadVisibility::Private,
            host_ref: None,
            round: 1,
            created_at: 0,
            replies: Vec::new(),
            review_note: None,
        };
        assert!(
            publish_threads_to_pr_stream(&forge, Path::new("."), &[private_q], &diffs, |_| {})
                .is_err()
        );
        assert!(forge.inline_calls.borrow().is_empty());
        assert!(forge.issue_calls.borrow().is_empty());
    }

    #[test]
    fn idempotent_retry_skips_already_posted_threads_after_partial_failure() {
        let forge = FakeForge::new(demo_pr());
        *forge.fail_once_on.borrow_mut() = Some("src/second.rs".into());
        let mut diffs = demo_diffs();
        diffs.push(FileDiff {
            path: "src/second.rs".into(),
            old_path: None,
            status: FileStatus::Modified,
            importance: FileImportance::Core,
            muted: false,
            binary: false,
            added: 1,
            deleted: 0,
            file_sha: "sha2".into(),
            hunks: vec![DiffHunk {
                header: "@@ -1,1 +1,1 @@".into(),
                old_start: 1,
                old_count: 1,
                new_start: 1,
                new_count: 1,
                hash: "h2".into(),
                lines: vec![DiffLine {
                    kind: DiffLineKind::Add,
                    old_line: None,
                    new_line: Some(1),
                    text: "let z = 3;".into(),
                }],
            }],
            symbols: Vec::new(),
        });

        let mut threads = vec![
            ReviewThread {
                id: ThreadId::from_index(1),
                anchor: ThreadAnchor {
                    kind: AnchorKind::Lines,
                    file: "src/lib.rs".into(),
                    symbol_path: None,
                    start_line: 11,
                    end_line: 11,
                    hunk_hash: String::new(),
                    file_sha: None,
                    snippet: String::new(),
                    context_before: Vec::new(),
                    context_after: Vec::new(),
                },
                intent: ThreadIntent::Fix,
                status: ThreadStatus::Draft,
                body: "First comment".into(),
                suggestion: None,
                drift: None,
                auto_submit: false,
                visibility: ThreadVisibility::HostDraft,
                host_ref: None,
                round: 1,
                created_at: 0,
                replies: Vec::new(),
                review_note: None,
            },
            ReviewThread {
                id: ThreadId::from_index(2),
                anchor: ThreadAnchor {
                    kind: AnchorKind::Lines,
                    file: "src/second.rs".into(),
                    symbol_path: None,
                    start_line: 1,
                    end_line: 1,
                    hunk_hash: String::new(),
                    file_sha: None,
                    snippet: String::new(),
                    context_before: Vec::new(),
                    context_after: Vec::new(),
                },
                intent: ThreadIntent::Fix,
                status: ThreadStatus::Draft,
                body: "Second comment".into(),
                suggestion: None,
                drift: None,
                auto_submit: false,
                visibility: ThreadVisibility::HostDraft,
                host_ref: None,
                round: 1,
                created_at: 0,
                replies: Vec::new(),
                review_note: None,
            },
        ];

        // First attempt: T1 succeeds, T2 fails transiently.
        let snapshot1 = threads.clone();
        let report1 = publish_threads_to_pr_stream(&forge, Path::new("."), &snapshot1, &diffs, |u| {
            if let PublishUpdate::Posted {
                thread_id,
                pr_number,
                posted,
            } = u
                && let Some(tr) = threads.iter_mut().find(|t| t.id == thread_id)
            {
                tr.visibility = ThreadVisibility::HostPosted;
                tr.host_ref = Some(HostThreadRef {
                    pr_number,
                    comment_id: Some(posted.comment_id),
                    thread_node_id: posted.thread_node_id,
                    host_resolved: false,
                    deleted_on_host: false,
                    posted_at: Some(1),
                });
            }
        })
        .unwrap();
        assert_eq!(report1.posted.len(), 1);
        assert_eq!(report1.failed.len(), 1);
        assert!(threads[0].is_host_posted());
        assert!(threads[1].is_host_draft());

        // Second attempt (retry): T1 is skipped, T2 succeeds, total inline calls = 2 (no duplicate!).
        let report2 =
            publish_threads_to_pr_stream(&forge, Path::new("."), &threads, &diffs, |_| {}).unwrap();
        assert_eq!(report2.skipped, 1);
        assert_eq!(report2.posted.len(), 1);
        assert!(report2.failed.is_empty());
        assert_eq!(forge.inline_calls.borrow().len(), 2);
    }
}
