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
    SwitchPanePrev,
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
    CycleSkim,
    CycleSkimPrev,
    ToggleStepLens,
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
    PromoteNote,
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
    CycleScopePrev,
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

impl Command {
    pub(crate) const fn action_name(self) -> &'static str {
        match self {
            Self::MoveDown => "move_down",
            Self::MoveUp => "move_up",
            Self::PageDown => "page_down",
            Self::PageUp => "page_up",
            Self::HalfPageDown => "half_page_down",
            Self::HalfPageUp => "half_page_up",
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::NextHunk => "next_hunk",
            Self::PreviousHunk => "previous_hunk",
            Self::GoToLine => "go_to_line",
            Self::Activate => "activate",
            Self::Collapse => "collapse",
            Self::Expand => "expand",
            Self::SwitchPane => "switch_pane",
            Self::SwitchPanePrev => "switch_pane_prev",
            Self::Leave => "leave",

            Self::NextFile => "next_file",
            Self::PreviousFile => "previous_file",
            Self::AllFiles => "all_files",
            Self::ToggleRail => "toggle_rail",
            Self::NarrowRail => "narrow_rail",
            Self::WidenRail => "widen_rail",
            Self::ToggleMuted => "toggle_muted",
            Self::ToggleTests => "toggle_tests",
            Self::FilterPaths => "filter_paths",
            Self::ToggleFocusFiles => "toggle_focus_files",

            Self::SymbolTree => "symbol_tree",
            Self::SymbolDiff => "symbol_diff",
            Self::FileDiff => "file_diff",
            Self::OpenInFile => "open_in_file",
            Self::ToggleUnchangedSymbols => "toggle_unchanged_symbols",

            Self::ToggleLayout => "toggle_layout",
            Self::FoldFile => "fold_file",
            Self::ExpandGap => "expand_gap",
            Self::ToggleContext => "toggle_context",
            Self::CycleSkim => "cycle_skim",
            Self::CycleSkimPrev => "cycle_skim_prev",
            Self::ToggleStepLens => "toggle_step_lens",
            Self::ToggleWrap => "toggle_wrap",
            Self::ResetLayout => "reset_layout",
            Self::PanLeft => "pan_left",
            Self::PanRight => "pan_right",
            Self::PanReset => "pan_reset",
            Self::Preview => "preview",

            Self::MarkReviewed => "mark_reviewed",
            Self::MarkFileReviewed => "mark_file_reviewed",
            Self::NextUnreviewed => "next_unreviewed",
            Self::PreviousUnreviewed => "previous_unreviewed",
            Self::ToggleAutoAdvance => "toggle_auto_advance",
            Self::ToggleHideReviewed => "toggle_hide_reviewed",

            Self::Comment => "comment",
            Self::Question => "question",
            Self::Explain => "explain",
            Self::CommentFile => "comment_file",
            Self::ExtendDown => "extend_down",
            Self::ExtendUp => "extend_up",
            Self::NextThread => "next_thread",
            Self::PreviousThread => "previous_thread",
            Self::Threads => "threads",
            Self::ToggleThreads => "toggle_threads",
            Self::Resolve => "resolve",
            Self::ApplySuggestion => "apply_suggestion",
            Self::Reopen => "reopen",
            Self::RecoverDraft => "recover_draft",
            Self::PreviewBatch => "preview_batch",
            Self::SendBatch => "send_batch",
            Self::SubmitBatch => "submit_batch",
            Self::CopyBatch => "copy_batch",

            Self::ToggleBrief => "toggle_brief",
            Self::BriefDown => "brief_down",
            Self::BriefUp => "brief_up",
            Self::NextStep => "next_step",
            Self::PreviousStep => "previous_step",
            Self::ToggleNotes => "toggle_notes",
            Self::NextNote => "next_note",
            Self::PreviousNote => "previous_note",
            Self::AskNote => "ask_note",
            Self::PromoteNote => "promote_note",
            Self::DismissNote => "dismiss_note",

            Self::QuickOpen => "quick_open",
            Self::SearchChanges => "search_changes",
            Self::SearchWorktree => "search_worktree",
            Self::FindInFile => "find_in_file",
            Self::NextMatch => "next_match",
            Self::PreviousMatch => "previous_match",
            Self::Hover => "hover",
            Self::Definition => "definition",
            Self::JumpBack => "jump_back",
            Self::JumpForward => "jump_forward",

            Self::ScopeMenu => "scope_menu",
            Self::PickBranch => "pick_branch",
            Self::PickCommit => "pick_commit",
            Self::CycleScope => "cycle_scope",
            Self::CycleScopePrev => "cycle_scope_prev",
            Self::Checkouts => "checkouts",
            Self::PullRequest => "pull_request",
            Self::Rounds => "rounds",

            Self::PickAgent => "pick_agent",
            Self::OpenViewer => "open_viewer",
            Self::OpenEditor => "open_editor",
            Self::ExternalDiff => "external_diff",
            Self::Reload => "reload",
            Self::Help => "help",
            Self::Quit => "quit",
        }
    }
}

/// Public metadata for one bindable TUI action, derived directly from [`BINDINGS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionSpec {
    pub name: &'static str,
    pub group_title: &'static str,
    pub default_keys: &'static [&'static str],
    pub label: &'static str,
}

/// Returns every bindable action in display order from the canonical [`BINDINGS`] table.
pub fn action_specs() -> Vec<ActionSpec> {
    BINDINGS
        .iter()
        .map(|b| ActionSpec {
            name: b.command.action_name(),
            group_title: b.group.title(),
            default_keys: b.keys,
            label: b.label,
        })
        .collect()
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
        bind(Move, SwitchPane, &["Tab"], "Switch pane, or cycle view when the rail is hidden"),
        bind(Move, SwitchPanePrev, &["Shift+Tab"], "Switch pane, or cycle view when the rail is hidden"),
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
        bind(Diff, CycleSkim, &["gs"], "Skim inline tests or new bodies"),
        bind(Diff, CycleSkimPrev, &["gS"], "Skim inline tests or new bodies"),
        bind(Diff, ToggleStepLens, &["gl"], "Focus only the active Brief step"),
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
        bind(Guidance, PromoteNote, &["gp"], "Promote agent note to a fix thread"),
        bind(Guidance, DismissNote, &["gx"], "Dismiss the agent note"),
        bind(Search, QuickOpen, &["Ctrl+P", "Ctrl+O"], "Open any file or symbol"),
        bind(Search, SearchChanges, &["/"], "Search changed files"),
        bind(Search, FindInFile, &["Ctrl+F"], "Find in this file"),
        bind(Search, SearchWorktree, &["Ctrl+G"], "Search the worktree"),
        bind(Search, PreviousMatch, &["{"], "Previous or next match"),
        bind(Search, NextMatch, &["}"], "Previous or next match"),
        bind(Search, Hover, &["K"], "Documentation and references"),
        bind(Search, Definition, &["gd", "F12"], "Go to definition"),
        bind(Search, JumpBack, &["gb", "Ctrl+T", "Alt+Left", "Alt+B"], "Jump back or forward"),
        bind(Search, JumpForward, &["gF", "Alt+Right", "Alt+F"], "Jump back or forward"),
        bind(Scope, ScopeMenu, &["v"], "Choose what to review"),
        bind(Scope, CycleScope, &["gv"], "Next or previous scope"),
        bind(Scope, CycleScopePrev, &["gV"], "Next or previous scope"),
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
            ("Tab Shift+Tab", "Change the intent"),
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
            ("Ctrl+G", "Post selected drafts to GitHub PR"),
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
            ("Enter R", "Inspect CI job log, rerun check"),
            ("A C M", "Approve, review, or merge pull request"),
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

/// Runtime keymap combining default [`BINDINGS`] with user `[keys]` overrides and
/// `[keys.layout]` non-Latin character translation.
#[derive(Debug, Clone)]
pub struct ResolvedKeymap {
    bindings: Vec<Vec<String>>,
    layout: HashMap<char, char>,
}

impl Default for ResolvedKeymap {
    fn default() -> Self {
        Self::default_keymap()
    }
}

impl ResolvedKeymap {
    pub fn default_keymap() -> Self {
        Self {
            bindings: BINDINGS
                .iter()
                .map(|b| b.keys.iter().map(|&k| k.to_string()).collect())
                .collect(),
            layout: HashMap::new(),
        }
    }

    pub fn from_config(keys: &crate::config::KeysConfig) -> Result<Self> {
        let layout = keys.layout_map()?;
        let mut resolved = Self::default_keymap();
        resolved.layout = layout;

        let mut overridden_indices = HashSet::new();
        let mut claimed_chords = HashSet::new();

        for (action, spec) in &keys.overrides {
            let Some(idx) = BINDINGS
                .iter()
                .position(|b| b.command.action_name() == action.as_str())
            else {
                anyhow::bail!("unknown key action `{action}`");
            };
            let mut normalized = Vec::new();
            for raw in spec.chords() {
                let chord = crate::config::parse_and_normalize_chord(raw)?;
                claimed_chords.insert(chord.clone());
                if !normalized.contains(&chord) {
                    normalized.push(chord);
                }
            }
            resolved.bindings[idx] = normalized;
            overridden_indices.insert(idx);
        }

        // Remove chords explicitly claimed by user overrides from untouched default bindings so
        // rebound keys are never shadowed by defaults.
        for (idx, chords) in resolved.bindings.iter_mut().enumerate() {
            if !overridden_indices.contains(&idx) {
                chords.retain(|c| !claimed_chords.contains(c));
            }
        }

        Ok(resolved)
    }

    /// Translates a non-Latin character event through `[keys.layout]` (used outside text inputs).
    pub fn translate_key(&self, mut key: KeyEvent) -> KeyEvent {
        if self.layout.is_empty() {
            return key;
        }
        if let KeyCode::Char(ch) = key.code
            && let Some(&mapped) = self.layout.get(&ch)
        {
            key.code = KeyCode::Char(mapped);
        }
        key
    }

    pub(super) fn lookup(&self, key: KeyEvent, after_g: bool) -> Option<Command> {
        let name = chord(key)?;
        let find = |needle: &str| {
            BINDINGS
                .iter()
                .zip(&self.bindings)
                .find(|(_, chords)| chords.iter().any(|c| c == needle))
                .map(|(b, _)| b.command)
        };
        if after_g {
            return find(&format!("g{name}"));
        }
        find(&name).or_else(|| find(name.strip_prefix("Shift+")?))
    }

    pub(super) fn keys_for(&self, command: Command) -> &[String] {
        BINDINGS
            .iter()
            .position(|b| b.command == command)
            .map_or(&[], |i| self.bindings[i].as_slice())
    }

    pub(super) fn primary_key(&self, command: Command) -> &str {
        self.keys_for(command)
            .first()
            .map(String::as_str)
            .unwrap_or("")
    }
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

#[cfg(test)]
pub(super) fn lookup(key: KeyEvent, after_g: bool) -> Option<Command> {
    ResolvedKeymap::default_keymap().lookup(key, after_g)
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
                        "No agent brief attached yet (`rex-scope agent brief --summary ...`).".into(),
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
                self.folds.expand_all_context = !self.folds.expand_all_context;
                self.clamp_diff_cursor();
            }
            Command::CycleSkim | Command::CycleSkimPrev => {
                let level = if matches!(command, Command::CycleSkim) {
                    self.folds.cycle_skim_level()
                } else {
                    self.folds.cycle_skim_level_prev()
                };
                if level != SkimLevel::Everything && self.view_mode == ViewMode::SymbolTree {
                    self.view_mode = ViewMode::FullFileDiff;
                    self.focus = Focus::Main;
                }
                self.clamp_diff_cursor();
                self.show_status(format!("Skim: {}.", level.label()));
            }
            Command::ToggleStepLens => {
                let Some(steps_len) = self
                    .state
                    .brief
                    .as_ref()
                    .map(|b| b.steps.len())
                    .filter(|&n| n > 0)
                else {
                    self.show_status("No walkthrough steps in this review.".into());
                    return;
                };
                let on = self.folds.toggle_step_lens();
                if on {
                    if self.guidance.step.is_none() {
                        let active_path = self.active_file().map(|f| f.path.as_str());
                        let step_idx = self
                            .state
                            .brief
                            .as_ref()
                            .and_then(|b| {
                                active_path.and_then(|p| {
                                    b.steps.iter().position(|s| s.file == p)
                                })
                            })
                            .unwrap_or(0)
                            .min(steps_len - 1);
                        self.guidance.step = Some(step_idx);
                    }
                    if self.view_mode == ViewMode::SymbolTree {
                        self.view_mode = ViewMode::FullFileDiff;
                        self.focus = Focus::Main;
                    }
                    if let Some(target_line) = self
                        .active_file()
                        .and_then(|f| self.active_step_symbol_for(f))
                        .map(|s| s.start_line)
                    {
                        self.open_in_full_file_at(target_line);
                    }
                }
                self.clamp_diff_cursor();
                self.show_status(if on {
                    "Brief step lens on (code outside active step folded).".into()
                } else {
                    "Brief step lens off.".into()
                });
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
            Command::SwitchPane | Command::SwitchPanePrev => {
                let forward = matches!(command, Command::SwitchPane);
                self.clear_selection();
                if self.is_rail_visible(self.last_width) {
                    self.focus = match self.focus {
                        Focus::FileRail => Focus::Main,
                        Focus::Main => Focus::FileRail,
                    };
                } else {
                    self.step_view_mode(forward);
                }
            }
            Command::CycleScope | Command::CycleScopePrev => {
                let forward = matches!(command, Command::CycleScope);
                self.clear_selection();
                self.cycle_scope_dir(forward);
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
            Command::AskNote => self.act_on_note(guidance::NoteAction::Ask),
            Command::PromoteNote => self.act_on_note(guidance::NoteAction::Promote),
            Command::DismissNote => self.act_on_note(guidance::NoteAction::Dismiss),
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
        assert_eq!(press(KeyCode::BackTab, KeyModifiers::SHIFT), Some(Command::SwitchPanePrev));
        assert_eq!(lookup(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE), true), Some(Command::CycleScope));
        assert_eq!(lookup(KeyEvent::new(KeyCode::Char('V'), KeyModifiers::SHIFT), true), Some(Command::CycleScopePrev));
        assert_eq!(lookup(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT), true), Some(Command::CycleSkimPrev));
        assert_eq!(press(KeyCode::Down, KeyModifiers::SHIFT), Some(Command::ExtendDown));
        assert_eq!(press(KeyCode::PageDown, KeyModifiers::SHIFT), Some(Command::PageDown));
        assert_eq!(press(KeyCode::Char('d'), KeyModifiers::CONTROL), Some(Command::HalfPageDown));
        assert_eq!(press(KeyCode::Char('x'), KeyModifiers::CONTROL), None);
        assert_eq!(press(KeyCode::Char('b'), KeyModifiers::ALT), Some(Command::JumpBack));
        assert_eq!(press(KeyCode::Char('f'), KeyModifiers::ALT), Some(Command::JumpForward));
    }

    #[test]
    fn action_names_are_unique_and_resolved_keymap_supports_rebind_unbind_and_layout() {
        let mut names = HashSet::new();
        for spec in action_specs() {
            assert!(names.insert(spec.name), "duplicate action name {}", spec.name);
        }

        let cfg = crate::config::Config::parse_toml(
            r#"
[keys]
next_file = "j"
toggle_muted = []
open_editor = ["alt+e", "ctrl+e"]

[keys.layout]
"йцукенгшщзхъфывапролджэячсмитьбю" = "qwertyuiop[]asdfghjkl;'zxcvbnm,."
"#,
        )
        .unwrap();
        let km = ResolvedKeymap::from_config(&cfg.keys).unwrap();

        // Rebinding `j` to `next_file` strips `j` from `move_down` without losing `Down`.
        assert_eq!(
            km.lookup(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), false),
            Some(Command::NextFile)
        );
        assert_eq!(
            km.lookup(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), false),
            Some(Command::MoveDown)
        );
        assert_eq!(km.primary_key(Command::NextFile), "j");
        assert_eq!(km.primary_key(Command::MoveDown), "Down");

        // Unbinding clears all chords.
        assert_eq!(km.primary_key(Command::ToggleMuted), "");
        assert_eq!(
            km.lookup(KeyEvent::new(KeyCode::Char('M'), KeyModifiers::SHIFT), false),
            None
        );

        // Multi-chord override.
        assert_eq!(
            km.lookup(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::ALT), false),
            Some(Command::OpenEditor)
        );
        assert_eq!(
            km.lookup(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL), false),
            Some(Command::OpenEditor)
        );

        // Non-Latin Cyrillic `й` translates to `q` (Quit).
        let translated = km.translate_key(KeyEvent::new(KeyCode::Char('й'), KeyModifiers::NONE));
        assert_eq!(translated.code, KeyCode::Char('q'));
        assert_eq!(km.lookup(translated, false), Some(Command::Quit));
    }
}
