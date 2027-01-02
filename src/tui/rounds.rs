//! Compare a request snapshot to the checkout without changing the open review's scope.
use super::render::popup::Popup;
use super::*;
use crate::model::RoundBaseline;
use ratatui::{Frame, style::Style, text::Line, widgets::Paragraph};

enum Item {
    Thread(ThreadId),
    File(usize),
    Symbol {
        file: usize,
        name: String,
        new: bool,
    },
}

struct Report {
    files: Vec<FileDiff>,
    items: Vec<Item>,
    reviewed: Option<usize>,
    new: usize,
}

impl Report {
    fn load(repo: &RepoContext, snap: &RoundSnapshot, threads: Vec<ThreadId>) -> Result<Self> {
        let files = vcs::load_diffs(repo, DiffScope::Interdiff, None, Some(&snap.ref_id))?;
        let revision = vcs::snapshot_revision(repo, &snap.ref_id);
        let mut items: Vec<_> = threads.into_iter().map(Item::Thread).collect();
        let mut reviewed = 0;
        let mut new = 0;
        for (idx, file) in files.iter().enumerate() {
            items.push(Item::File(idx));
            if file.binary || !crate::languages::supports_symbols(&file.path) {
                continue;
            }
            let path = file.old_path.as_deref().unwrap_or(&file.path);
            let before = if matches!(file.status, FileStatus::Added | FileStatus::Untracked) {
                Vec::new()
            } else {
                let bytes = vcs::read_revision(repo, &revision, path)?;
                extract_symbols(path, &String::from_utf8_lossy(&bytes), &[])
            };
            let after = if file.status == FileStatus::Deleted {
                &[][..]
            } else {
                &file.symbols
            };
            let prior: HashSet<_> = before.iter().map(|s| &s.id).collect();
            let current: HashMap<_, _> = after.iter().map(|s| (&s.id, &s.span_hash)).collect();
            if let Some(baseline) = &snap.baseline {
                for sym in &before {
                    if baseline
                        .reviewed_hashes
                        .get(&review_key(path, Some(&sym.id)))
                        == Some(&sym.span_hash)
                        && current.get(&sym.id).copied() != Some(&sym.span_hash)
                    {
                        items.push(Item::Symbol {
                            file: idx,
                            name: sym.id.clone(),
                            new: false,
                        });
                        reviewed += 1;
                    }
                }
            }
            for sym in after {
                if !prior.contains(&sym.id) {
                    items.push(Item::Symbol {
                        file: idx,
                        name: sym.id.clone(),
                        new: true,
                    });
                    new += 1;
                }
            }
        }
        Ok(Self {
            files,
            items,
            reviewed: snap.baseline.as_ref().map(|_| reviewed),
            new,
        })
    }

    fn label(&self, item: &Item, app: &App) -> String {
        match item {
            Item::Thread(id) => app
                .state
                .threads
                .iter()
                .find(|t| &t.id == id)
                .map(|t| {
                    format!(
                        "{id}  {}  {}  {}",
                        t.status.label().replace('_', " "),
                        t.anchor.location(),
                        t.body.lines().next().unwrap_or("")
                    )
                })
                .unwrap_or_else(|| format!("{id}  unavailable")),
            Item::File(i) => {
                let file = &self.files[*i];
                format!("{}  +{} -{}", file.path, file.added, file.deleted)
            }
            Item::Symbol { name, new, .. } => {
                format!("  {}  {name}", if *new { "+ new" } else { "↻ recheck" })
            }
        }
    }

    fn detail(&self, item: &Item, app: &App, width: usize) -> Vec<Line<'static>> {
        let theme = &app.theme;
        let mut lines = Vec::new();
        let mut add = |text: &str, color| {
            lines.extend(
                render::wrap_display_text(text, width, width)
                    .into_iter()
                    .map(|s| Line::styled(s, Style::default().fg(color))),
            );
        };
        let (file, symbol, range) =
            match item {
                Item::Thread(id) => {
                    let Some(thread) = app.state.threads.iter().find(|t| &t.id == id) else {
                        return vec![Line::raw("Thread no longer available.")];
                    };
                    add(
                        &format!(
                            "{id}  {}  {}",
                            thread.status.label().replace('_', " "),
                            thread.anchor.location()
                        ),
                        theme.thread_fg,
                    );
                    add(&thread.body, theme.text);
                    if let Some(reply) = thread
                        .replies
                        .iter()
                        .rev()
                        .find(|r| r.author == ReplyAuthor::Agent)
                    {
                        add(&format!("Agent  {}", reply.body), theme.accent);
                    }
                    let anchor = &thread.anchor;
                    let Some(file) = self.files.iter().find(|f| {
                        f.path == anchor.file || f.old_path.as_deref() == Some(&anchor.file)
                    }) else {
                        add("No changes in this file since the request.", theme.text_dim);
                        return lines;
                    };
                    (
                        file,
                        anchor.symbol_path.as_deref(),
                        (anchor.kind != AnchorKind::File)
                            .then_some((anchor.start_line, anchor.end_line)),
                    )
                }
                Item::Symbol { file, name, .. } => (&self.files[*file], Some(name.as_str()), None),
                Item::File(i) => (&self.files[*i], None, None),
            };
        if matches!(item, Item::Thread(_)) && width >= 60 {
            add("", theme.text);
        }
        let sym = symbol.and_then(|id| file.symbols.iter().find(|s| s.id == id));
        let mut hunks: Vec<_> = file
            .hunks
            .iter()
            .filter(|h| {
                if let Some(sym) = sym {
                    return hunk_overlaps_symbol(h, sym);
                }
                range.is_none_or(|(start, end)| {
                    h.old_start <= end
                        && h.old_start.saturating_add(h.old_count.max(1) - 1) >= start
                })
            })
            .collect();
        add(
            &format!("{}  +{} -{}", file.path, file.added, file.deleted),
            theme.text_dim,
        );
        if file.binary {
            add("Binary content changed.", theme.changed_fg);
        } else if file.hunks.is_empty() {
            add("No text hunks.", theme.text_dim);
        } else if hunks.is_empty() || (symbol.is_some() && sym.is_none() && range.is_none()) {
            add(
                "No matching hunk · showing all file changes",
                theme.changed_fg,
            );
            hunks = file.hunks.iter().collect();
        }
        for hunk in hunks {
            add(&hunk.header, theme.accent);
            for line in &hunk.lines {
                let (mark, color) = match line.kind {
                    DiffLineKind::Add => ('+', theme.added_fg),
                    DiffLineKind::Delete => ('-', theme.deleted_fg),
                    DiffLineKind::Context => (' ', theme.text),
                };
                add(
                    &format!("{mark} {}", line.text.replace('\t', "    ")),
                    color,
                );
            }
        }
        lines
    }
}

enum State {
    Loading(mpsc::Receiver<Result<Report>>),
    Failed(String),
    Ready(Report),
}

pub(super) struct Panel {
    index: usize,
    number: u32,
    state: State,
    selected: usize,
    detail: Option<(Vec<Line<'static>>, usize)>,
}

impl Panel {
    pub(super) fn has_detail(&self) -> bool {
        self.detail.is_some()
    }
    pub(super) fn loading(&self) -> bool {
        matches!(self.state, State::Loading(_))
    }

    pub(super) fn poll(&mut self) -> bool {
        let State::Loading(rx) = &self.state else {
            return false;
        };
        self.state = match rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(_) => State::Failed("Comparison stopped.".into()),
            Ok(Err(e)) => State::Failed(format!("Cannot compare this snapshot. {e:#}")),
            Ok(Ok(report)) => State::Ready(report),
        };
        true
    }

    fn scroll(&mut self, delta: isize, page: usize) {
        if let Some((rows, offset)) = &mut self.detail {
            *offset = apply_delta(*offset, delta, rows.len().saturating_sub(page) + 1);
        } else if let State::Ready(report) = &self.state {
            self.selected = apply_delta(self.selected, delta, report.items.len());
        }
    }

    pub(super) fn draw(&self, frame: &mut Frame<'_>, area: Rect, app: &App) {
        let theme = &app.theme;
        let popup = Popup::new(area, 108);
        let width = popup.capacity().width as usize;
        let title = format!("Round {} → checkout", self.number);
        let hint = if width < 60 {
            "Enter view  t jump  [ ]  r  Esc"
        } else {
            "Enter view  t jump  [ ] round  r refresh  Esc close"
        };
        if let Some((rows, offset)) = &self.detail {
            let inner = popup.draw(
                frame,
                app,
                &title,
                "j/k scroll  t jump  Esc back",
                rows.len(),
            );
            let height = inner.height as usize;
            let start = (*offset).min(rows.len().saturating_sub(height));
            frame.render_widget(
                Paragraph::new(
                    rows.iter()
                        .skip(start)
                        .take(height)
                        .cloned()
                        .collect::<Vec<_>>(),
                ),
                inner,
            );
            return;
        }
        let report = match &self.state {
            State::Loading(_) => {
                let inner = popup.draw(frame, app, &title, "Esc close", 1);
                frame.render_widget(Paragraph::new("Comparing changes…"), inner);
                return;
            }
            State::Failed(error) => {
                let lines = render::wrap_display_text(error, width, width);
                let inner = popup.draw(frame, app, &title, hint, lines.len());
                frame.render_widget(Paragraph::new(lines.join("\n")), inner);
                return;
            }
            State::Ready(report) => report,
        };
        let recheck = report.reviewed.map_or("—".into(), |n| n.to_string());
        let label = if width < 42 { "New" } else { "New symbols" };
        let summary = format!(
            "Files {} · Recheck {recheck} · {label} {}",
            report.files.len(),
            report.new
        );
        let mut rows: Vec<Line> = render::wrap_display_text(&summary, width, width)
            .into_iter()
            .map(|s| Line::styled(s, Style::default().fg(theme.accent)))
            .collect();
        let mut outcomes = BTreeMap::new();
        for item in &report.items {
            let Item::Thread(id) = item else { break };
            if let Some(thread) = app.state.threads.iter().find(|t| t.id == *id) {
                *outcomes.entry(thread.status.label()).or_insert(0) += 1;
            }
        }
        if !outcomes.is_empty() {
            let counts = outcomes
                .into_iter()
                .map(|(name, n)| format!("{n} {}", name.replace('_', " ")))
                .collect::<Vec<_>>()
                .join(" · ");
            rows.push(Line::styled(
                render::truncate_ellipsis(&counts, width),
                Style::default().fg(theme.text_dim),
            ));
        }
        if popup.capacity().height >= 12 {
            rows.push(Line::default());
        }
        if report.items.is_empty() {
            rows.push(Line::raw("No changes since this round."));
        }
        let inner = popup.draw(frame, app, &title, hint, rows.len() + report.items.len());
        let mut map = app.hit_map.borrow_mut();
        let visible = (inner.height as usize).saturating_sub(rows.len());
        let start = render::compute_scroll(self.selected, report.items.len(), visible);
        for (idx, item) in report.items.iter().enumerate().skip(start).take(visible) {
            map.push(
                Rect::new(inner.x, inner.y + rows.len() as u16, inner.width, 1),
                ClickTarget::OverlayItem(idx),
            );
            let selected = idx == self.selected;
            let prefix = if selected { "▸ " } else { "  " };
            let label =
                render::truncate_ellipsis(&report.label(item, app), width.saturating_sub(2));
            rows.push(Line::styled(
                format!("{prefix}{label}"),
                render::list_selection_style(theme, selected, true),
            ));
        }
        frame.render_widget(Paragraph::new(rows), inner);
    }
}

impl App {
    pub(super) fn record_round(&mut self, ref_id: String, ids: &[ThreadId]) {
        self.state.snapshots.push(RoundSnapshot {
            ref_id,
            round: self.state.round,
            created_at: unix_now(),
            baseline: Some(RoundBaseline {
                thread_ids: ids.to_vec(),
                reviewed_hashes: self.state.reviewed_hashes.clone(),
            }),
        });
    }

    pub(super) fn show_round(&mut self, index: usize) {
        let Some(snap) = self.state.snapshots.get(index).cloned() else {
            self.show_status("No round snapshot yet. Send a review to capture one.".into());
            return;
        };
        let ids = match &snap.baseline {
            Some(baseline) => baseline.thread_ids.clone(),
            None => self
                .state
                .threads
                .iter()
                .filter(|t| t.round == snap.round && t.status != ThreadStatus::Draft)
                .map(|t| t.id.clone())
                .collect(),
        };
        self.clear_status();
        let (tx, rx) = mpsc::channel();
        self.rounds = Some(Panel {
            index,
            number: snap.round,
            selected: 0,
            detail: None,
            state: State::Loading(rx),
        });
        let repo = self.repo.clone();
        if let Err(e) = std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let _ = tx.send(Report::load(&repo, &snap, ids));
            })
        {
            self.rounds = None;
            self.show_status(format!("Cannot start comparison: {e}"));
        }
    }

    pub(super) fn layout_round_detail(&mut self, width: u16) {
        let Some(panel) = &self.rounds else { return };
        let State::Ready(report) = &panel.state else {
            return;
        };
        let Some(item) = report.items.get(panel.selected) else {
            return;
        };
        let inner_width = Popup::new(Rect::new(0, 0, width, 0), 108).capacity().width;
        let lines = report.detail(item, self, usize::from(inner_width));
        let offset = panel.detail.as_ref().map_or(0, |(_, s)| *s);
        self.rounds.as_mut().unwrap().detail = Some((lines, offset));
    }

    pub(super) fn round_key(&mut self, key: KeyCode) {
        let Some(panel) = &mut self.rounds else {
            return;
        };
        let page = self.hit_map.borrow().popup_height.max(1);
        match key {
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Left | KeyCode::Char('q') => {
                if panel.detail.take().is_none() {
                    self.rounds = None;
                }
            }
            KeyCode::Char('[' | ']' | 'r') if !panel.loading() => {
                let index = match key {
                    KeyCode::Char('[') => panel.index.saturating_sub(1),
                    KeyCode::Char(']') => {
                        (panel.index + 1).min(self.state.snapshots.len().saturating_sub(1))
                    }
                    _ => panel.index,
                };
                self.show_round(index);
            }
            KeyCode::Down | KeyCode::Char('j') => panel.scroll(1, page),
            KeyCode::Up | KeyCode::Char('k') => panel.scroll(-1, page),
            KeyCode::PageDown | KeyCode::Char(' ') => panel.scroll(page as isize, page),
            KeyCode::PageUp => panel.scroll(-(page as isize), page),
            KeyCode::Enter | KeyCode::Right if panel.detail.is_none() => {
                self.layout_round_detail(self.last_width)
            }
            KeyCode::Char('t') => {
                let State::Ready(report) = &panel.state else {
                    return;
                };
                let Some(item) = report.items.get(panel.selected) else {
                    return;
                };
                match item {
                    Item::Thread(id) => {
                        let Some(thread) = self.state.threads.iter().find(|t| t.id == *id).cloned()
                        else {
                            return;
                        };
                        self.rounds = None;
                        self.jump_to_thread(&thread);
                    }
                    Item::File(i) | Item::Symbol { file: i, .. } => {
                        let file = &report.files[*i];
                        let line = match item {
                            Item::Symbol { name, .. } => file
                                .symbols
                                .iter()
                                .find(|s| s.id == *name)
                                .map(|s| s.start_line),
                            _ => file.hunks.first().map(|h| h.new_start.max(1)),
                        };
                        let path = file.path.clone();
                        self.rounds = None;
                        self.push_jump_origin();
                        self.open_repo_file(&path, line);
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn round_mouse(
        &mut self,
        mouse: MouseEvent,
        modal: Option<Rect>,
        hit: Option<ClickTarget>,
    ) {
        match mouse.kind {
            MouseEventKind::ScrollUp => self.round_key(KeyCode::Up),
            MouseEventKind::ScrollDown => self.round_key(KeyCode::Down),
            MouseEventKind::Down(MouseButton::Left) => {
                if modal.is_some_and(|r| !rect_contains(r, mouse.column, mouse.row)) {
                    self.round_key(KeyCode::Esc);
                } else if let Some(ClickTarget::OverlayItem(idx)) = hit
                    && let Some(panel) = self.rounds.as_mut()
                {
                    panel.selected = idx;
                    self.round_key(KeyCode::Enter);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use std::{fs, process::Command};

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        app.on_resize(width);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| render::draw(frame, app)).unwrap();
        let buf = terminal.backend().buffer();
        let mut output = String::new();
        for y in 0..height {
            let mut x = 0;
            while x < width {
                let symbol = buf[(x, y)].symbol();
                output.push_str(symbol);
                x = x.saturating_add(symbol.width().max(1) as u16);
            }
            output.push('\n');
        }
        output
    }

    fn wait_for_report(app: &mut App) {
        let panel = app.rounds.as_mut().expect("rounds open");
        let start = std::time::Instant::now();
        while !panel.poll() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn snapshots_show_current_edits_and_rechecks_without_switching_scope() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        let path = dir.join("demo.rs");
        fs::write(&path, "fn verify() {}\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "initial"]);
        let code = format!(
            "fn verify() {{ before(); }}\n{}fn unrelated() {{}}\n",
            "\n".repeat(12)
        );
        fs::write(&path, &code).unwrap();
        git(&["commit", "-qam", "review"]);
        let repo = vcs::detect_repo(dir).unwrap();
        let mut state = Store::fresh(dir.to_str().unwrap(), repo.vcs, DiffScope::Commit, None);
        state.commit_ref = Some(format!(
            "{}..{}",
            git(&["rev-parse", "HEAD^"]),
            git(&["rev-parse", "HEAD"])
        ));
        let diffs = vcs::load_diffs(&repo, state.scope, state.active_ref(), None).unwrap();
        let sym = &diffs[0].symbols[0];
        state.mark_reviewed(review_key("demo.rs", Some(&sym.id)), sym.span_hash.clone());
        let anchor = ThreadAnchor {
            kind: AnchorKind::Lines,
            start_line: 1,
            end_line: 1,
            symbol_path: Some(sym.id.clone()),
            ..ThreadAnchor::file(&diffs[0])
        };
        let id = store::add_thread(
            &mut state,
            anchor,
            ThreadIntent::Fix,
            "Check me".into(),
            None,
        );
        let mut app = App::new(
            repo,
            Store::with_root(dir.join("state")),
            state,
            diffs,
            None,
            80,
            &LaunchOptions::default(),
        );
        let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        app.handle_key(key('g'));
        app.handle_key(key('R'));
        assert!(app.rounds.is_none());
        assert!(
            app.status_message
                .as_ref()
                .unwrap()
                .contains("No round snapshot")
        );

        let snapshot = vcs::capture_snapshot(&app.repo).unwrap();
        app.record_round(snapshot.clone(), std::slice::from_ref(&id));
        app.state.round += 1;
        app.state.reviewed_hashes.clear();
        store::apply_agent_reply(
            &mut app.state,
            id.as_str(),
            ThreadStatus::Addressed,
            "Fixed verify".into(),
            None,
        )
        .unwrap();
        fs::write(
            &path,
            format!("{}fn another() {{}}\n", code.replace("before", "after")),
        )
        .unwrap();
        let original = app.state.clone();
        app.handle_key(key('g'));
        app.handle_key(key('R'));
        wait_for_report(&mut app);
        for (w, h) in [(40, 10), (60, 18), (80, 24), (120, 30)] {
            let view = screen(&mut app, w, h);
            assert!(
                view.contains("addressed")
                    && view.contains("Recheck 1")
                    && view.contains("another"),
                "{view}"
            );
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let detail = screen(&mut app, 60, 18);
        assert!(
            detail.contains("Check me") && detail.contains("Fixed verify"),
            "{detail}"
        );
        assert!(
            detail.contains("- fn verify() { before(); }")
                && detail.contains("+ fn verify() { after(); }"),
            "{detail}"
        );
        assert!(!detail.contains("another"), "{detail}");
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.rounds.as_ref().is_some_and(|p| !p.has_detail()));
        app.handle_key(key('t'));
        assert!(app.rounds.is_none());
        assert_eq!(app.thread_at_cursor().unwrap().id, id);
        assert_eq!(app.state, original);
        assert!(git(&["diff", "--cached"]).is_empty());
        let legacy: RoundSnapshot =
            serde_json::from_value(serde_json::json!({"ref_id":snapshot,"round":1,"created_at":0}))
                .unwrap();
        assert_eq!(legacy.baseline, None);
        app.state.snapshots.insert(0, legacy);
        app.show_round(0);
        wait_for_report(&mut app);
        assert!(screen(&mut app, 80, 24).contains("Recheck —"));
        app.handle_key(key(']'));
        wait_for_report(&mut app);
        assert!(screen(&mut app, 80, 24).contains("Recheck 1"));
    }
}
