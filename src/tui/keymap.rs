//! Shortcuts of the main review. Dispatch, Help and the footer all read `BINDINGS`, so a new
//! shortcut needs one row here and one arm in `App::run`.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Command {
    MoveDown,
    MoveUp,
    PageDown,
    PageUp,
    HalfPageDown,
    HalfPageUp,
    Top,
    Bottom,
    NextHunk,
    PreviousHunk,
    GoToLine,
    Activate,
    Collapse,
    Expand,
    SwitchPane,
    Leave,

    NextFile,
    PreviousFile,
    AllFiles,
    ToggleRail,
    NarrowRail,
    WidenRail,
    ToggleMuted,
    ToggleTests,
    FilterPaths,
    ToggleFocusFiles,

    SymbolTree,
    SymbolDiff,
    FileDiff,
    OpenInFile,
    ToggleUnchangedSymbols,

    ToggleLayout,
    FoldFile,
    ExpandGap,
    ToggleContext,
    ToggleWrap,
    ResetLayout,
    PanLeft,
    PanRight,
    PanReset,
    Preview,

    MarkReviewed,
    MarkFileReviewed,
    NextUnreviewed,
    PreviousUnreviewed,
    ToggleAutoAdvance,
    ToggleHideReviewed,

    Comment,
    Question,
    Explain,
    CommentFile,
    ExtendDown,
    ExtendUp,
    NextThread,
    PreviousThread,
    Threads,
    ToggleThreads,
    Resolve,
    ApplySuggestion,
    Reopen,
    RecoverDraft,
    PreviewBatch,
    SendBatch,
    SubmitBatch,
    CopyBatch,

    ToggleBrief,
    BriefDown,
    BriefUp,
    NextStep,
    PreviousStep,
    ToggleNotes,
    NextNote,
    PreviousNote,
    AskNote,
    DismissNote,

    QuickOpen,
    SearchChanges,
    SearchWorktree,
    FindInFile,
    NextMatch,
    PreviousMatch,
    Hover,
    Definition,
    JumpBack,
    JumpForward,

    ScopeMenu,
    PickBranch,
    PickCommit,
    CycleScope,
    Checkouts,
    PullRequest,
    Rounds,

    PickAgent,
    OpenViewer,
    OpenEditor,
    ExternalDiff,
    Reload,
    Help,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Group {
    Move,
    Files,
    Symbols,
    Diff,
    Progress,
    Comments,
    Guidance,
    Search,
    Scope,
    Session,
}

impl Group {
    pub(super) const ALL: [Self; 10] = [
        Self::Move,
        Self::Files,
        Self::Symbols,
        Self::Diff,
        Self::Progress,
        Self::Comments,
        Self::Guidance,
        Self::Search,
        Self::Scope,
        Self::Session,
    ];

    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Move => "Move",
            Self::Files => "Files",
            Self::Symbols => "Symbols",
            Self::Diff => "Diff",
            Self::Progress => "Review progress",
            Self::Comments => "Comments and threads",
            Self::Guidance => "Brief and agent notes",
            Self::Search => "Search and code navigation",
            Self::Scope => "Scope and checkout",
            Self::Session => "Agent, editor and session",
        }
    }
}

pub(super) struct Binding {
    pub(super) command: Command,
    /// Names `chord` produces. The first one is shown in the footer.
    pub(super) keys: &'static [&'static str],
    pub(super) group: Group,
    /// Neighbours with the same label share a Help row, such as `j` and `k`.
    pub(super) label: &'static str,
}

const fn bind(
    group: Group,
    command: Command,
    keys: &'static [&'static str],
    label: &'static str,
) -> Binding {
    Binding {
        command,
        keys,
        group,
        label,
    }
}

pub(super) const BINDINGS: &[Binding] = {
    use Command::*;
    use Group::*;
    &[
        bind(Move, MoveDown, &["j", "Down"], "Move the cursor"),
        bind(Move, MoveUp, &["k", "Up"], "Move the cursor"),
        bind(Move, PageDown, &["PageDown"], "Scroll one page"),
        bind(Move, PageUp, &["PageUp"], "Scroll one page"),
        bind(Move, HalfPageDown, &["Ctrl+D"], "Scroll half a page"),
        bind(Move, HalfPageUp, &["Ctrl+U"], "Scroll half a page"),
        bind(Move, Top, &["gg", "Home"], "Top or bottom"),
        bind(Move, Bottom, &["G", "End"], "Top or bottom"),
        bind(Move, Activate, &["Enter"], "Open, or expand and collapse"),
        bind(Move, Collapse, &["h", "Left", "Backspace", "Delete"], "Collapse, expand, or switch pane"),
        bind(Move, Expand, &["l", "Right"], "Collapse, expand, or switch pane"),
        bind(Move, SwitchPane, &["Tab"], "Switch pane, or view when the rail is hidden"),
        bind(Move, Leave, &["Esc"], "Clear the selection or go back"),
        bind(Files, PreviousFile, &["["], "Previous or next file"),
        bind(Files, NextFile, &["]"], "Previous or next file"),
        bind(Files, AllFiles, &["4"], "All Files or Changes"),
        bind(Files, ToggleRail, &["z"], "Show or hide the file rail"),
        bind(Files, NarrowRail, &["<"], "Resize the file rail"),
        bind(Files, WidenRail, &[">"], "Resize the file rail"),
        bind(Files, FilterPaths, &["g/"], "Filter paths, !exclude"),
        bind(Files, ToggleFocusFiles, &["I"], "Only files to start with"),
        bind(Files, ToggleMuted, &["M"], "Show or hide generated files"),
        bind(Files, ToggleTests, &["gt"], "Show or hide tests, saved per repository"),
        bind(Symbols, SymbolTree, &["1"], "Symbol tree"),
        bind(Symbols, SymbolDiff, &["2"], "Diff of the selected symbol"),
        bind(Symbols, OpenInFile, &["f"], "Open the selection in the file diff"),
        bind(Symbols, ToggleUnchangedSymbols, &["u"], "Show or hide unchanged symbols"),
        bind(Diff, FileDiff, &["3", "F"], "Full file diff"),
        bind(Diff, PreviousHunk, &["("], "Previous or next hunk"),
        bind(Diff, NextHunk, &[")"], "Previous or next hunk"),
        bind(Diff, GoToLine, &[":"], "Go to line"),
        bind(Diff, ExpandGap, &["e"], "Reveal 10 more context lines"),
        bind(Diff, ToggleContext, &["E"], "Show or hide all context"),
        bind(Diff, FoldFile, &["Z"], "Fold or unfold the file"),
        bind(Diff, ToggleLayout, &["|"], "Unified or split"),
        bind(Diff, Preview, &["m"], "Markdown preview or image view"),
        bind(Diff, ToggleWrap, &["w"], "Wrap long lines"),
        bind(Diff, PanLeft, &["H"], "Pan long lines"),
        bind(Diff, PanRight, &["L"], "Pan long lines"),
        bind(Diff, PanReset, &["0"], "Reset panning"),
        bind(Diff, ResetLayout, &["g~"], "Restore automatic wrap and rail width"),
        bind(Progress, MarkReviewed, &["Space"], "Mark the symbol, file or folder reviewed"),
        bind(Progress, MarkFileReviewed, &["V"], "Mark the open file reviewed"),
        bind(Progress, PreviousUnreviewed, &["g["], "Previous or next unreviewed"),
        bind(Progress, NextUnreviewed, &["g]"], "Previous or next unreviewed"),
        bind(Progress, ToggleAutoAdvance, &["gA"], "Advance after marking"),
        bind(Progress, ToggleHideReviewed, &["gU"], "Hide reviewed files"),
        bind(Comments, Comment, &["c"], "Comment on the line, range or hunk"),
        bind(Comments, Question, &["Q"], "Ask a read-only question"),
        bind(Comments, Explain, &["x"], "Explain this code"),
        bind(Comments, CommentFile, &["gf"], "Comment on the whole file"),
        bind(Comments, ExtendDown, &["Shift+Down", "J"], "Select a range"),
        bind(Comments, ExtendUp, &["Shift+Up"], "Select a range"),
        bind(Comments, NextThread, &["n"], "Next or previous thread"),
        bind(Comments, PreviousThread, &["N"], "Next or previous thread"),
        bind(Comments, Threads, &["d"], "All threads"),
        bind(Comments, ToggleThreads, &["t"], "Show or hide inline threads"),
        bind(Comments, Resolve, &["a"], "Resolve the thread"),
        bind(Comments, ApplySuggestion, &["A"], "Apply the suggestion"),
        bind(Comments, Reopen, &["R"], "Reopen or follow up"),
        bind(Comments, RecoverDraft, &["U"], "Recover a cancelled or deleted draft"),
        bind(Comments, PreviewBatch, &["p"], "Preview drafts before sending"),
        bind(Comments, SendBatch, &["s"], "Preview drafts before sending"),
        bind(Comments, SubmitBatch, &["S"], "Preview, or submit a pasted prompt"),
        bind(Comments, CopyBatch, &["y"], "Copy selected drafts"),
        bind(Guidance, ToggleBrief, &["b"], "Expand or collapse the Brief"),
        bind(Guidance, BriefDown, &["Alt+Down", "Ctrl+Down", "Ctrl+J"], "Scroll the expanded Brief"),
        bind(Guidance, BriefUp, &["Alt+Up", "Ctrl+Up", "Ctrl+K"], "Scroll the expanded Brief"),
        bind(Guidance, NextStep, &["gw"], "Next or previous Brief step"),
        bind(Guidance, PreviousStep, &["gW"], "Next or previous Brief step"),
        bind(Guidance, ToggleNotes, &["ga"], "Show or hide agent notes"),
        bind(Guidance, NextNote, &["gn"], "Next or previous agent note"),
        bind(Guidance, PreviousNote, &["gN"], "Next or previous agent note"),
        bind(Guidance, AskNote, &["gq"], "Ask about the agent note"),
        bind(Guidance, DismissNote, &["gx"], "Dismiss the agent note"),
        bind(Search, QuickOpen, &["Ctrl+P", "Ctrl+O"], "Open any file or symbol"),
        bind(Search, SearchChanges, &["/"], "Search changed files"),
        bind(Search, FindInFile, &["Ctrl+F"], "Find in this file"),
        bind(Search, SearchWorktree, &["Ctrl+G"], "Search the worktree"),
        bind(Search, PreviousMatch, &["{"], "Previous or next match"),
        bind(Search, NextMatch, &["}"], "Previous or next match"),
        bind(Search, Hover, &["K"], "Documentation and references"),
        bind(Search, Definition, &["gd", "F12"], "Go to definition"),
        bind(Search, JumpBack, &["gb", "Ctrl+T", "Alt+Left"], "Jump back or forward"),
        bind(Search, JumpForward, &["gF", "Alt+Right"], "Jump back or forward"),
        bind(Scope, ScopeMenu, &["v"], "Choose what to review"),
        bind(Scope, CycleScope, &["Shift+Tab"], "Next scope"),
        bind(Scope, PickBranch, &["B"], "Compare with a branch"),
        bind(Scope, PickCommit, &["C"], "Review a commit or a range"),
        bind(Scope, Rounds, &["gR"], "Changes since a request"),
        bind(Scope, Checkouts, &["W"], "Switch worktree or submodule"),
        bind(Scope, PullRequest, &["P"], "GitHub pull request"),
        bind(Session, PickAgent, &["@"], "Link an agent"),
        bind(Session, OpenViewer, &["o"], "Open in the Rex viewer"),
        bind(Session, OpenEditor, &["O"], "Open in $EDITOR"),
        bind(Session, ExternalDiff, &["D"], "Open an external diff"),
        bind(Session, Reload, &["r"], "Reload"),
        bind(Session, Help, &["?"], "Help"),
        bind(Session, Quit, &["q"], "Quit"),
    ]
};

/// Keys handled outside `App::run`, listed for Help only.
pub(super) const OTHER_KEYS: &[(&str, &[(&str, &str)])] = &[
    (
        "While writing a comment",
        &[
            ("Enter", "Save the draft"),
            ("Ctrl+Enter Ctrl+S", "Send now"),
            ("Shift+Enter Ctrl+J", "New line"),
            ("Tab", "Change the intent"),
            ("Alt+Left Alt+Right", "Move by word"),
            ("Ctrl+A Ctrl+E", "Start or end of line"),
            ("Ctrl+W Ctrl+U Ctrl+K", "Delete word, to start, to end"),
            ("Esc Ctrl+C", "Cancel, U recovers the text"),
        ],
    ),
    (
        "In the draft preview",
        &[
            ("Space A", "Include or exclude, select all"),
            ("Enter", "Send, or choose an agent first"),
            ("l D", "Details, delete draft"),
            ("e @", "Note for the batch, choose agent"),
            ("s Q", "Paste without submitting, queue if busy"),
            ("y", "Copy without sending"),
        ],
    ),
    (
        "In other panels",
        &[
            ("1 to 9", "Jump to a step of the expanded Brief"),
            ("e D", "Edit or delete a draft in Threads"),
            ("Space", "Pin one end of a commit range"),
            ("/", "Open a pull request by number or URL"),
            ("n N o", "Pull request comments, open in browser"),
        ],
    ),
    (
        "In Rex",
        &[(
            if cfg!(target_os = "macos") {
                "Shift+Cmd+R"
            } else {
                "Ctrl+Shift+R"
            },
            "Toggle Rex Scope",
        )],
    ),
    (
        "Mouse",
        &[
            ("Gutter", "Click or drag to comment"),
            ("Right-click", "Explain the line"),
            ("Drag code", "Copy text"),
            ("Drag divider", "Resize the file rail"),
            ("Ctrl+click", "Open a web link in code"),
            ("Shift+drag", "Select native terminal text, or Option+drag"),
        ],
    ),
];

/// The first key bound to `command`, for hints.
pub(super) fn key_for(command: Command) -> &'static str {
    BINDINGS
        .iter()
        .find(|b| b.command == command)
        .map_or("", |b| b.keys[0])
}

pub(super) fn has_command_modifier(key: KeyEvent) -> bool {
    key.modifiers.intersects(
        KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER | KeyModifiers::META,
    )
}

fn chord(key: KeyEvent) -> Option<String> {
    let mut name = match key.code {
        KeyCode::Char(' ') => "Space".to_string(),
        KeyCode::Char(c) if has_command_modifier(key) => c.to_uppercase().collect(),
        KeyCode::Char(c) => c.to_string(),
        KeyCode::BackTab => return Some("Shift+Tab".into()),
        KeyCode::F(n) => format!("F{n}"),
        KeyCode::Enter
        | KeyCode::Tab
        | KeyCode::Esc
        | KeyCode::Backspace
        | KeyCode::Delete
        | KeyCode::Left
        | KeyCode::Right
        | KeyCode::Up
        | KeyCode::Down
        | KeyCode::Home
        | KeyCode::End
        | KeyCode::PageUp
        | KeyCode::PageDown => format!("{:?}", key.code),
        _ => return None,
    };
    if key.modifiers.contains(KeyModifiers::SHIFT) && !matches!(key.code, KeyCode::Char(_)) {
        name.insert_str(0, "Shift+");
    }
    for (modifier, prefix) in [
        (KeyModifiers::ALT, "Alt+"),
        (KeyModifiers::CONTROL, "Ctrl+"),
        (KeyModifiers::SUPER | KeyModifiers::META, "Cmd+"),
    ] {
        if key.modifiers.intersects(modifier) {
            name.insert_str(0, prefix);
        }
    }
    Some(name)
}

pub(super) fn lookup(key: KeyEvent, after_g: bool) -> Option<Command> {
    let name = chord(key)?;
    let find = |name: &str| {
        BINDINGS
            .iter()
            .find(|b| b.keys.contains(&name))
            .map(|b| b.command)
    };
    if after_g {
        return find(&format!("g{name}"));
    }
    find(&name).or_else(|| find(name.strip_prefix("Shift+")?))
}

impl App {
    pub(super) fn run(&mut self, command: Command) {
        match command {
            Command::ToggleWrap => {
                self.display.wrap_override = Some(!self.wraps_code());
                self.code_offset = 0;
            }
            Command::NarrowRail => self.resize_rail(-4),
            Command::WidenRail => self.resize_rail(4),
            Command::PanLeft | Command::PanRight if self.wraps_code() => {
                self.scroll_wrapped_line(if command == Command::PanLeft { -8 } else { 8 });
            }
            Command::PanLeft => {
                self.code_offset = self.code_offset.saturating_sub(8);
            }
            Command::PanRight => {
                let limit = self.hit_map.borrow().max_code_offset;
                if self.code_offset < limit {
                    self.code_offset = (self.code_offset + 8).min(limit);
                }
            }
            Command::PanReset => {
                self.code_offset = 0;
            }
            Command::Quit => {
                self.explicit_quit = true;
                self.should_quit = true;
            }
            Command::PullRequest => self.open_pr(),
            Command::Help => {
                self.overlay = Overlay::Help {
                    all: false,
                    scroll: 0,
                    filter: None,
                };
            }
            Command::GoToLine => {
                self.goto_line = Some(TextInput::default());
                self.clear_status();
            }
            Command::FindInFile => {
                self.open_quick_search(SearchMode::Find);
            }
            Command::NextHunk => self.jump_hunk(true),
            Command::PreviousHunk => self.jump_hunk(false),
            Command::SearchChanges => {
                self.open_quick_search(SearchMode::Content);
            }
            Command::NextMatch => {
                self.step_content_match(true);
            }
            Command::PreviousMatch => {
                self.step_content_match(false);
            }
            Command::PickAgent => {
                self.open_agent_picker();
            }
            Command::ToggleFocusFiles => {
                self.toggle_focus_only();
            }
            // K also extends a selection upwards once one exists.
            Command::Hover if self.selection_anchor.is_some() && self.focus == Focus::Main => {
                self.extend_range_selection(-1);
            }
            Command::Hover => {
                self.trigger_lsp_hover();
            }
            Command::Threads => {
                self.open_threads();
            }
            Command::ScopeMenu => {
                self.open_scope_menu();
            }
            Command::Checkouts => self.show_checkouts(),
            Command::PickBranch => {
                self.open_branch_picker();
            }
            Command::PickCommit => {
                self.open_commit_picker();
            }
            Command::ToggleBrief => {
                if self.state.brief.is_some() {
                    let was_expanded = self.brief_expanded;
                    self.brief_expanded = !self.brief_expanded;
                    self.brief_scroll = 0;
                    if was_expanded {
                        self.kitty.evict_all();
                    }
                } else {
                    self.show_status(
                        "No agent brief attached yet (`rex-scope brief --summary ...`).".into(),
                    );
                }
            }
            Command::FoldFile => self.toggle_file_fold(),
            Command::ToggleRail => {
                self.toggle_rail();
            }
            Command::ToggleMuted => {
                self.show_muted = !self.show_muted;
                self.clamp_rail_index();
                self.refresh_natural_rail_width();
            }
            Command::ToggleUnchangedSymbols => {
                self.toggle_unchanged_symbols();
            }
            Command::ToggleLayout => {
                self.toggle_diff_layout();
            }
            Command::ExpandGap => {
                self.expand_gap_at_cursor(10);
            }
            Command::ToggleContext => {
                self.expand_all_context = !self.expand_all_context;
                self.clamp_diff_cursor();
            }
            Command::SymbolTree => {
                self.exit_svg_preview();
                self.clear_selection();
                if self.active_file().is_some_and(|f| !f.symbols.is_empty()) {
                    self.view_mode = ViewMode::SymbolTree;
                    self.focus = Focus::Main;
                    self.sync_symbol_row_cursor_to_symbol();
                } else {
                    self.show_status("No symbols extracted for this file.".into());
                }
            }
            Command::SymbolDiff => {
                self.exit_svg_preview();
                self.clear_selection();
                if self.active_symbol().is_some() {
                    self.view_mode = ViewMode::SymbolDiff;
                    self.diff_cursor = 0;
                    self.focus = Focus::Main;
                } else {
                    self.show_status("No symbol selected to diff.".into());
                }
            }
            Command::FileDiff => {
                self.clear_selection();
                self.view_mode = ViewMode::FullFileDiff;
                self.diff_cursor = 0;
                self.focus = Focus::Main;
            }
            Command::OpenInFile => {
                self.clear_selection();
                self.handle_open_in_file();
            }
            Command::SwitchPane => {
                self.clear_selection();
                if self.is_rail_visible(self.last_width) {
                    self.focus = match self.focus {
                        Focus::FileRail => Focus::Main,
                        Focus::Main => Focus::FileRail,
                    };
                } else {
                    self.toggle_narrow_view();
                }
            }
            Command::CycleScope => {
                self.clear_selection();
                self.cycle_scope();
            }
            Command::PreviousFile => {
                self.clear_selection();
                self.step_active_file(-1);
            }
            Command::NextFile => {
                self.clear_selection();
                self.step_active_file(1);
            }
            Command::MoveDown => {
                self.clear_selection();
                self.move_cursor(1);
            }
            Command::MoveUp => {
                self.clear_selection();
                self.move_cursor(-1);
            }
            Command::Collapse => {
                self.clear_selection();
                self.handle_left();
            }
            Command::Expand => {
                self.clear_selection();
                self.handle_right();
            }
            Command::Bottom => {
                self.clear_selection();
                self.move_cursor_bottom();
            }
            Command::NextThread => {
                self.clear_selection();
                self.jump_thread(true);
            }
            Command::PreviousThread => {
                self.clear_selection();
                self.jump_thread(false);
            }
            Command::Activate => {
                self.clear_selection();
                self.handle_enter();
            }
            Command::Leave => {
                if self.selection_anchor.is_some() {
                    self.clear_selection();
                } else if matches!(self.view_mode, ViewMode::SymbolDiff | ViewMode::FullFileDiff)
                    && self.active_file().is_some_and(|f| !f.symbols.is_empty())
                {
                    self.view_mode = ViewMode::SymbolTree;
                    self.sync_symbol_row_cursor_to_symbol();
                } else if self.focus == Focus::Main && self.is_rail_visible(self.last_width) {
                    self.focus = Focus::FileRail;
                }
            }
            Command::MarkReviewed => self.toggle_reviewed(),
            Command::MarkFileReviewed => {
                let idx = self.active_file_idx;
                self.toggle_file_reviewed_and_save(idx);
            }
            Command::Comment => self.open_new_composer(ThreadIntent::Fix),
            Command::RecoverDraft => {
                let Some(comp) = self.recoverable.take() else {
                    self.show_status("No cancelled or deleted draft.".into());
                    return;
                };
                match &comp.mode {
                    ComposerMode::NewThread { anchor, .. } => {
                        if self.build_anchor_at_cursor(false).is_none_or(|(here, _)| here != *anchor)
                            && self.diffs.iter().any(|file| file.path == anchor.file)
                        {
                            self.open_repo_file(&anchor.file, Some(anchor.end_line));
                        }
                    }
                    ComposerMode::ReopenThread { thread_id } => {
                        if let Some(thread) = self.state.threads.iter()
                            .find(|t| t.id.as_str() == thread_id).cloned()
                        {
                            self.jump_to_thread(&thread);
                        }
                    }
                }
                self.composer = Some(comp);
            }
            Command::PreviewBatch => self.open_preview(),
            Command::CopyBatch => self.copy_review(),
            Command::Question => self.open_new_composer(ThreadIntent::Question),
            Command::Explain => self.instant_explain(false),
            Command::ToggleThreads => self.toggle_inline_threads(),
            Command::Resolve => self.resolve_active_thread(),
            Command::ApplySuggestion => self.apply_active_suggestion(),
            Command::Reopen => self.open_reopen_composer(),
            Command::SendBatch => self.dispatch_pending_threads(false),
            Command::SubmitBatch => self.dispatch_pending_threads(true),
            Command::OpenViewer => self.sync_viewer_active_file(),
            Command::ExternalDiff => self.open_external_diff(),
            Command::OpenEditor => self.request_open_in_editor(),
            Command::Reload => self.reload_all(true),
            Command::PageDown => self.scroll_page(1, 1),
            Command::PageUp => self.scroll_page(-1, 1),
            Command::HalfPageDown => self.scroll_page(1, 2),
            Command::HalfPageUp => self.scroll_page(-1, 2),
            Command::Top => {
                self.clear_selection();
                self.move_cursor_top();
            }
            Command::ExtendDown if self.focus == Focus::Main => self.extend_range_selection(1),
            Command::ExtendUp if self.focus == Focus::Main => self.extend_range_selection(-1),
            Command::ExtendDown => self.move_cursor(1),
            Command::ExtendUp => self.move_cursor(-1),
            Command::BriefDown | Command::BriefUp => {
                let step = if command == Command::BriefDown { 1 } else { -1 };
                if self.brief_expanded && self.state.brief.is_some() {
                    self.scroll_brief(2 * step);
                } else {
                    self.clear_selection();
                    self.move_cursor(step);
                }
            }
            Command::ResetLayout => {
                self.display.wrap_override = None;
                self.code_offset = 0;
                self.change_rail(self.rail_override, None);
                self.persist_rail_width(None);
                self.show_status("Automatic layout restored.".into());
            }
            Command::CommentFile => {
                if let Some(file) = self.active_file() {
                    self.composer = Some(ComposerState::new_thread(
                        ThreadAnchor::file(file),
                        ThreadIntent::Fix,
                        None,
                    ));
                }
            }
            Command::QuickOpen => self.open_quick_search(SearchMode::Files),
            Command::SearchWorktree => {
                self.repo_search = Some(repo_search::RepoSearch::default());
            }
            Command::Definition => self.trigger_lsp_definition(),
            Command::JumpBack => self.jump_back(),
            Command::JumpForward => self.history_step(true),
            Command::Rounds => self.show_round(self.state.snapshots.len().saturating_sub(1)),
            Command::AllFiles => self.toggle_all_files(),
            Command::Preview => self.show_markdown(),
            Command::ToggleNotes => {
                self.toggle_agent_notes();
            }
            Command::NextNote => self.step_note(true),
            Command::PreviousNote => self.step_note(false),
            Command::AskNote => self.act_on_note(true),
            Command::DismissNote => self.act_on_note(false),
            Command::NextStep => self.step_walkthrough(true),
            Command::PreviousStep => self.step_walkthrough(false),
            Command::FilterPaths => self.edit_path_filter(),
            Command::ToggleTests => self.toggle_tests(),
            Command::ToggleHideReviewed => self.toggle_hide_reviewed(),
            Command::ToggleAutoAdvance => self.nav.advance = !self.nav.advance,
            Command::NextUnreviewed => self.next_unreviewed(true),
            Command::PreviousUnreviewed => self.next_unreviewed(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_runs_one_command_and_is_reachable() {
        let mut seen = HashSet::new();
        for binding in BINDINGS {
            for key in binding.keys {
                assert!(seen.insert(*key), "{key} is bound twice");
            }
        }
        // A plain `g` starts a sequence, so it cannot be a command itself.
        assert!(!seen.contains("g"));
        let press = |code, modifiers| lookup(KeyEvent::new(code, modifiers), false);
        assert_eq!(press(KeyCode::Char('D'), KeyModifiers::SHIFT), Some(Command::ExternalDiff));
        assert_eq!(press(KeyCode::BackTab, KeyModifiers::SHIFT), Some(Command::CycleScope));
        assert_eq!(press(KeyCode::Down, KeyModifiers::SHIFT), Some(Command::ExtendDown));
        assert_eq!(press(KeyCode::PageDown, KeyModifiers::SHIFT), Some(Command::PageDown));
        assert_eq!(press(KeyCode::Char('d'), KeyModifiers::CONTROL), Some(Command::HalfPageDown));
        assert_eq!(press(KeyCode::Char('x'), KeyModifiers::CONTROL), None);
    }
}
