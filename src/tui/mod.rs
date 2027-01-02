mod batch;
pub mod actions;
mod input;
mod code_intel;
pub(crate) mod keymap;
pub mod plan;
mod pr;
pub mod render;
mod display;
mod browse;
mod checkout;
mod folds;
use folds::Fold;
mod graphics_worker;
mod guidance;
mod history;
mod inline_threads;
mod markdown;
mod repo_search;
mod resume;
mod review_nav;
mod rounds;
mod status;
mod watch;

#[cfg(test)]
use watch::should_ignore_watch_path;
use watch::{WatchKind, start_fs_watcher};
use input::{Edit, TextInput};

use crate::agent::{self, DispatchMode};
use crate::editor::{self, EditorExecOutcome, EditorLaunchRequest, LaunchMode};
use crate::highlight::{self, FileHighlights};
use crate::lsp::{HoverInfo, LspLocation};
use crate::model::{
    AnchorKind, DiffHunk, DiffLineKind, DiffScope, FileDiff, FileStatus, LineDrift, ReplyAuthor,
    ReviewSalience, ReviewState, ReviewThread, RoundSnapshot, SymbolChange, SymbolNode,
    ThreadAnchor, ThreadId, ThreadIntent, ThreadStatus, review_key,
};
use crate::protocol::{
    Osc7501BlockedKind, Osc7501State, ProgramStatusReport, encode_osc7501, encode_osc7577_clear,
    encode_osc7577_resume,
};
use crate::rex::{AgentActivity, AgentPane, PastedPromptCheck, RexClient};
use crate::store::{self, Store};
use crate::symbols::{LOOSE_KIND, classify_file, extract_symbols};
use crate::theme::{self, Theme};
use crate::vcs::{self, BranchInfo, CommitInfo, RepoContext};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use crossterm::cursor::SetCursorStyle;
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
    disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use std::cell::{OnceCell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{self, Write};
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Once, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use unicode_width::UnicodeWidthStr;

pub const NARROW_WIDTH_THRESHOLD: u16 = 96;
pub const SPLIT_MIN_WIDTH: u16 = 100;
/// Rows kept visible around the cursor while moving it with the keyboard.
const SCROLL_MARGIN: usize = 3;
/// Long enough for a remote terminal, whose late answer would read as key presses.
const THEME_PROBE_TIMEOUT: Duration = Duration::from_millis(250);
const SUGGESTION_LABEL: &str = "Replace  ";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewMode {
    SymbolTree,
    SymbolDiff,
    FullFileDiff,
}

impl ViewMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::SymbolTree => "Symbols",
            Self::SymbolDiff => "Symbol diff",
            Self::FullFileDiff => "File diff",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DiffLayout {
    #[default]
    Unified,
    Split,
}

impl DiffLayout {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unified => "Unified",
            Self::Split => "Split",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Unified => Self::Split,
            Self::Split => Self::Unified,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    FileRail,
    Main,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeMenuItem {
    Branch { base_label: String },
    Uncommitted,
    LastCommit,
    LastTurn,
    Interdiff,
    PickBranch,
    PickCommit,
    PickPullRequest,
    RecentCommit(CommitInfo),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    Files,
    Content,
    Find,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileSearchHit {
    ChangedFile {
        file_idx: usize,
        path: String,
        detail: String,
    },
    ChangedSymbol {
        file_idx: usize,
        sym_idx: usize,
        file: String,
        symbol: String,
        line: u32,
        detail: String,
    },
    RepoFile {
        path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentMatch {
    pub file_idx: usize,
    pub file: String,
    pub line: u32,
    pub text: String,
    pub is_changed_line: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickSearchState {
    pub mode: SearchMode,
    pub query: TextInput,
    pub selected: usize,
    pub case_sensitive: bool,
    pub changed_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Overlay {
    Preview { scroll: usize, edit: Option<TextInput> },
    PullRequest,
    None,
    Threads {
        selected: usize,
        scroll: usize,
    },
    /// Everything is reviewed. Replaces the code, not a popup.
    Finish,
    Help {
        /// Every shortcut instead of the ones for the current row.
        all: bool,
        scroll: usize,
        /// Set while finding a shortcut.
        filter: Option<TextInput>,
    },
    ScopeMenu {
        selected: usize,
        commits: Vec<CommitInfo>,
    },
    BranchPicker {
        selected: usize,
        filter: TextInput,
        branches: Vec<BranchInfo>,
    },
    CommitPicker {
        selected: usize,
        endpoint: Option<usize>,
        filter: TextInput,
        commits: Vec<CommitInfo>,
    },
    QuickSearch(QuickSearchState),
    AgentPicker {
        selected: usize,
        panes: Vec<AgentPane>,
    },
    LspHover {
        info: HoverInfo,
        selected_ref: usize,
        scroll: usize,
    },
    LspDefinitions {
        server_name: String,
        symbol_hint: String,
        locations: Vec<LspLocation>,
        selected: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ComposerMode {
    NewThread {
        anchor: ThreadAnchor,
        intent: ThreadIntent,
        line_kind: Option<DiffLineKind>,
    },
    ReopenThread {
        thread_id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ComposerField {
    Body,
    Suggestion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposerState {
    editing: Option<ThreadId>,
    recovered_note: Option<String>,
    /// Set when saving was refused because nothing was written yet.
    needs_text: bool,
    pub mode: ComposerMode,
    pub body: TextInput,
    pub suggestion: TextInput,
    pub active_field: ComposerField,
    /// `None` auto-follows the cursor at the bottom; `Some(y)` pins manual scroll offset.
    pub scroll: Option<usize>,
}

impl ComposerState {
    pub fn new_thread(
        anchor: ThreadAnchor,
        intent: ThreadIntent,
        line_kind: Option<DiffLineKind>,
    ) -> Self {
        Self {
            editing: None,
            recovered_note: None,
            needs_text: false,
            mode: ComposerMode::NewThread {
                anchor,
                intent,
                line_kind,
            },
            body: TextInput::default(),
            suggestion: TextInput::default(),
            active_field: ComposerField::Body,
            scroll: None,
        }
    }

    pub fn reopen(thread_id: String) -> Self {
        Self {
            editing: None,
            recovered_note: None,
            needs_text: false,
            mode: ComposerMode::ReopenThread { thread_id },
            body: TextInput::default(),
            suggestion: TextInput::default(),
            active_field: ComposerField::Body,
            scroll: None,
        }
    }

    pub fn intent(&self) -> Option<ThreadIntent> {
        match &self.mode {
            ComposerMode::NewThread { intent, .. } => Some(*intent),
            ComposerMode::ReopenThread { .. } => None,
        }
    }

    pub fn is_suggestion(&self) -> bool {
        self.intent() == Some(ThreadIntent::Suggestion)
    }

    /// Text drawn in front of the active field's first row.
    fn active_label(&self) -> &'static str {
        match self.active_field {
            ComposerField::Body => "",
            ComposerField::Suggestion => SUGGESTION_LABEL,
        }
    }

    pub fn current_buffer_mut(&mut self) -> &mut TextInput {
        if self.is_suggestion() && self.active_field == ComposerField::Suggestion {
            &mut self.suggestion
        } else {
            &mut self.body
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RailEntry {
    Folder {
        key: String,
        label: String,
        depth: usize,
        collapsed: bool,
        added: usize,
        deleted: usize,
        reviewed_count: usize,
        total_count: usize,
    },
    File {
        file_idx: usize,
        depth: usize,
        name: String,
    },
    MutedHeader(usize),
    /// White space between groups. The cursor skips it.
    Gap,
}

/// Rail groups that follow the agent's brief, by folder key. No path starts with `/`.
const RAIL_GROUPS: [(&str, &str); 3] =
    [("/start", "Start here"), ("/then", "Then"), ("/skim", "Skim")];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SymbolTreeRow {
    SymbolHeader {
        sym_idx: usize,
        expanded: bool,
    },
    CodeLine {
        sym_idx: usize,
        kind: DiffLineKind,
        old_line: Option<u32>,
        new_line: Option<u32>,
        text: String,
        hunk_hash: String,
        emphasis: Vec<Range<usize>>,
    },
    ThreadHeader {
        sym_idx: usize,
        thread_id: String,
    },
    ThreadBody {
        sym_idx: usize,
        thread_id: String,
        text: String,
    },
    ThreadSuggestion {
        sym_idx: usize,
        thread_id: String,
        text: String,
    },
    ThreadReply {
        sym_idx: usize,
        thread_id: String,
        author: ReplyAuthor,
        created_at: u64,
        text: String,
    },
    UnchangedToggle {
        hidden_count: usize,
        showing_all: bool,
    },
}

impl SymbolTreeRow {
    pub fn sym_idx(&self) -> Option<usize> {
        match self {
            Self::SymbolHeader { sym_idx, .. }
            | Self::CodeLine { sym_idx, .. }
            | Self::ThreadHeader { sym_idx, .. }
            | Self::ThreadBody { sym_idx, .. }
            | Self::ThreadSuggestion { sym_idx, .. }
            | Self::ThreadReply { sym_idx, .. } => Some(*sym_idx),
            Self::UnchangedToggle { .. } => None,
        }
    }

    pub fn thread_id(&self) -> Option<&str> {
        match self {
            Self::ThreadHeader { thread_id, .. }
            | Self::ThreadBody { thread_id, .. }
            | Self::ThreadSuggestion { thread_id, .. }
            | Self::ThreadReply { thread_id, .. } => Some(thread_id.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffRow {
    HunkHeader {
        hunk_idx: usize,
        text: String,
    },
    ContextGap {
        gap_id: String,
        new_start: u32,
        old_start: u32,
        line_count: usize,
    },
    Line {
        hunk_idx: Option<usize>,
        hunk_hash: String,
        kind: DiffLineKind,
        old_line: Option<u32>,
        new_line: Option<u32>,
        text: String,
        emphasis: Vec<Range<usize>>,
    },
    ThreadHeader {
        thread_id: String,
    },
    ThreadBody {
        thread_id: String,
        text: String,
    },
    ThreadSuggestion {
        thread_id: String,
        text: String,
    },
    ThreadReply {
        thread_id: String,
        author: ReplyAuthor,
        created_at: u64,
        text: String,
    },
    EmptyNotice(String),
}

impl DiffRow {
    pub fn thread_id(&self) -> Option<&str> {
        match self {
            Self::ThreadHeader { thread_id }
            | Self::ThreadBody { thread_id, .. }
            | Self::ThreadSuggestion { thread_id, .. }
            | Self::ThreadReply { thread_id, .. } => Some(thread_id.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitSide {
    pub kind: DiffLineKind,
    pub line_no: Option<u32>,
    pub text: String,
    pub hunk_hash: String,
    pub emphasis: Vec<Range<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitRow {
    Full(DiffRow),
    Pair {
        left: Option<SplitSide>,
        right: Option<SplitSide>,
    },
}

impl SplitRow {
    pub fn thread_id(&self) -> Option<&str> {
        match self {
            Self::Full(row) => row.thread_id(),
            Self::Pair { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageDiffViewMode {
    Compare,
    PixelDiff,
    After,
    Before,
}

impl ImageDiffViewMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Compare => "Compare",
            Self::PixelDiff => "Pixel Diff",
            Self::After => "After",
            Self::Before => "Before",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Compare => "Cmp",
            Self::PixelDiff => "Diff",
            Self::After => "After",
            Self::Before => "Before",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Compare => Self::PixelDiff,
            Self::PixelDiff => Self::After,
            Self::After => Self::Before,
            Self::Before => Self::Compare,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BinaryImageMeta {
    pub(crate) format: crate::kitty::ImageFormat,
    pub(crate) status: FileStatus,
    pub(crate) transient: bool,
    pub(crate) old_len: Option<usize>,
    pub(crate) new_len: Option<usize>,
    pub(crate) old_dims: Option<(u32, u32)>,
    pub(crate) new_dims: Option<(u32, u32)>,
    pub(crate) load_error: Option<String>,
}

impl BinaryImageMeta {
    pub(crate) const fn has_both(&self) -> bool {
        self.old_len.is_some() && self.new_len.is_some()
    }

    pub(crate) const fn effective_mode(&self, preferred: ImageDiffViewMode) -> ImageDiffViewMode {
        if self.has_both() {
            preferred
        } else if self.new_len.is_some() {
            ImageDiffViewMode::After
        } else if self.old_len.is_some() {
            ImageDiffViewMode::Before
        } else {
            ImageDiffViewMode::After
        }
    }
}

const MAX_FILE_TEXT_CACHE: usize = 64;
const MAX_TRANSIENT_FILES: usize = 32;

struct DerivedViewCache {
    rail_fp: Option<u64>,
    rail_entries: Rc<[RailEntry]>,
    rail_natural_width: u16,
    diff_fp: Option<u64>,
    diff_rows: Rc<[DiffRow]>,
    split_fp: Option<u64>,
    split_rows: Rc<[SplitRow]>,
    symbol_fp: Option<u64>,
    symbol_rows: Rc<[SymbolTreeRow]>,
}

impl Default for DerivedViewCache {
    fn default() -> Self {
        Self {
            rail_fp: None,
            rail_entries: Rc::from([]),
            rail_natural_width: 0,
            diff_fp: None,
            diff_rows: Rc::from([]),
            split_fp: None,
            split_rows: Rc::from([]),
            symbol_fp: None,
            symbol_rows: Rc::from([]),
        }
    }
}

impl DerivedViewCache {
    fn clear(&mut self) {
        self.rail_fp = None;
        self.rail_entries = Rc::from([]);
        self.rail_natural_width = 0;
        self.diff_fp = None;
        self.diff_rows = Rc::from([]);
        self.split_fp = None;
        self.split_rows = Rc::from([]);
        self.symbol_fp = None;
        self.symbol_rows = Rc::from([]);
    }
}

#[derive(Default)]
struct QuickSearchCache {
    file_key: Option<(String, usize, usize, usize)>,
    file_hits: Vec<FileSearchHit>,
    content_key: Option<(SearchMode, String, bool, bool, usize, usize, usize)>,
    content_hits: Vec<ContentMatch>,
}

impl QuickSearchCache {
    fn clear(&mut self) {
        self.file_key = None;
        self.file_hits.clear();
        self.content_key = None;
        self.content_hits.clear();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct BinaryImageCacheKey {
    scope: DiffScope,
    active_ref: Option<String>,
    path: String,
    status: FileStatus,
    file_sha: String,
    transient: bool,
    svg_preview: bool,
}

#[derive(Debug, Clone)]
struct CachedPixelDiff {
    target_max_px: (u32, u32),
    result: std::result::Result<(crate::kitty::PixelDiffSummary, [u8; 32]), String>,
}

#[derive(Debug, Clone)]
struct CachedSvgRaster {
    target_max_px: (u32, u32),
    result: std::result::Result<(crate::kitty::PreparedPng, [u8; 32]), String>,
}

#[derive(Debug, Clone)]
struct ActiveBinaryImage {
    format: crate::kitty::ImageFormat,
    status: FileStatus,
    transient: bool,
    old_bytes: Option<Vec<u8>>,
    new_bytes: Option<Vec<u8>>,
    old_hash: Option<[u8; 32]>,
    new_hash: Option<[u8; 32]>,
    old_dims: Option<(u32, u32)>,
    new_dims: Option<(u32, u32)>,
    load_error: Option<String>,
    pixel_diff: Option<CachedPixelDiff>,
    old_svg_png: Option<CachedSvgRaster>,
    new_svg_png: Option<CachedSvgRaster>,
}

impl ActiveBinaryImage {
    fn meta(&self) -> BinaryImageMeta {
        BinaryImageMeta {
            format: self.format,
            status: self.status,
            transient: self.transient,
            old_len: self.old_bytes.as_ref().map(Vec::len),
            new_len: self.new_bytes.as_ref().map(Vec::len),
            old_dims: self.old_dims,
            new_dims: self.new_dims,
            load_error: self.load_error.clone(),
        }
    }
}

struct BinaryImageCacheEntry {
    key: BinaryImageCacheKey,
    image: Option<ActiveBinaryImage>,
}

const MAX_MARKDOWN_IMAGE_CACHE_ENTRIES: usize = 24;
const MAX_MARKDOWN_IMAGE_CACHE_BYTES: usize = 24 * 1024 * 1024;
const MAX_MARKDOWN_IMAGE_FILE_BYTES: usize = 24 * 1024 * 1024;
const MAX_SVG_FENCE_CACHE_ENTRIES: usize = 16;
const MAX_MERMAID_CACHE_ENTRIES: usize = 16;

type MermaidCacheKey = ([u8; 32], u64, (u32, u32));

enum MermaidCacheState {
    Pending,
    Ready(std::result::Result<(crate::kitty::PreparedPng, [u8; 32]), String>),
}

pub(crate) enum MermaidRenderState {
    Pending,
    Ready {
        width: u32,
        height: u32,
        rows: u16,
        placement: Option<crate::kitty::PreparedPlacement>,
    },
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct MarkdownImageCacheKey {
    scope: DiffScope,
    active_ref: Option<String>,
    rel_path: String,
}

#[derive(Debug, Clone)]
struct CachedMarkdownImage {
    bytes: Option<Vec<u8>>,
    hash: Option<[u8; 32]>,
    format: Option<crate::kitty::ImageFormat>,
    dims: Option<(u32, u32)>,
    byte_len: usize,
    load_error: Option<String>,
    svg_raster: Option<CachedSvgRaster>,
    last_used: u64,
}

type SvgFenceCacheKey = ([u8; 32], (u32, u32));
type SvgFenceCacheEntry = (
    std::result::Result<(crate::kitty::PreparedPng, [u8; 32]), String>,
    u64,
);

#[derive(Default)]
struct MarkdownImageCache {
    entries: HashMap<MarkdownImageCacheKey, CachedMarkdownImage>,
    total_bytes: usize,
    svg_fences: HashMap<SvgFenceCacheKey, SvgFenceCacheEntry>,
    mermaid_diagrams: HashMap<MermaidCacheKey, (MermaidCacheState, u64)>,
    mermaid_generation: u64,
    access_clock: u64,
}

impl MarkdownImageCache {
    fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
        self.svg_fences.clear();
        self.mermaid_diagrams.clear();
        self.mermaid_generation = self.mermaid_generation.wrapping_add(1);
    }

    fn tick(&mut self) -> u64 {
        self.access_clock = self.access_clock.wrapping_add(1);
        self.access_clock
    }

    fn evict_entries_if_needed(&mut self, protect: &MarkdownImageCacheKey) {
        while self.entries.len() > MAX_MARKDOWN_IMAGE_CACHE_ENTRIES
            || (self.total_bytes > MAX_MARKDOWN_IMAGE_CACHE_BYTES && self.entries.len() > 1)
        {
            let victim = self
                .entries
                .iter()
                .filter(|(k, _)| *k != protect)
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            let Some(victim_key) = victim else {
                break;
            };
            if let Some(removed) = self.entries.remove(&victim_key) {
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(removed.bytes.as_ref().map_or(0, Vec::len));
            }
        }
    }

    fn evict_svg_fences_if_needed(&mut self, protect: ([u8; 32], (u32, u32))) {
        while self.svg_fences.len() > MAX_SVG_FENCE_CACHE_ENTRIES {
            let victim = self
                .svg_fences
                .iter()
                .filter(|(k, _)| **k != protect)
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| *k);
            let Some(victim_key) = victim else {
                break;
            };
            self.svg_fences.remove(&victim_key);
        }
    }

    fn evict_mermaid_if_needed(&mut self, protect: MermaidCacheKey) {
        while self.mermaid_diagrams.len() > MAX_MERMAID_CACHE_ENTRIES {
            let victim = self
                .mermaid_diagrams
                .iter()
                .filter(|(k, _)| **k != protect)
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| *k);
            let Some(victim_key) = victim else {
                break;
            };
            self.mermaid_diagrams.remove(&victim_key);
        }
    }
}

pub(crate) enum ResolvedMarkdownImage {
    OutsideRepo,
    Unavailable,
    Loaded {
        rel_path: String,
        dims: Option<(u32, u32)>,
        byte_len: usize,
        kitty_renderable: bool,
        placement: Option<crate::kitty::PreparedPlacement>,
    },
}

pub(crate) fn normalize_repo_rel_path(base_dir: &str, target: &str) -> Option<String> {
    use std::path::{Component, Path};

    let clean = target.split(['#', '?']).next().unwrap_or("").trim();
    if clean.is_empty()
        || clean.starts_with('/')
        || clean.starts_with('\\')
        || clean.contains('\0')
    {
        return None;
    }

    let mut parts: Vec<String> = Vec::new();
    for comp in Path::new(base_dir).components() {
        match comp {
            Component::Normal(s) => parts.push(s.to_str()?.to_owned()),
            Component::CurDir => {}
            _ => return None,
        }
    }
    for comp in Path::new(clean).components() {
        match comp {
            Component::Normal(s) => parts.push(s.to_str()?.to_owned()),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn is_pinned_revision_scope(scope: DiffScope) -> bool {
    matches!(
        scope,
        DiffScope::LastCommit | DiffScope::Commit | DiffScope::PullRequest
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickTarget {
    SetView(ViewMode),
    SetImageDiffMode(ImageDiffViewMode),
    ToggleDiffLayout,
    OpenScopeMenu,
    OpenThreadsOverlay,
    OpenFinish,
    FinishAction(KeyCode),
    SendAllPending,
    OpenAgentPicker,
    ToggleFocusOnly,
    ToggleRail,
    ToggleBrief,
    JumpBriefStep(usize),

    RailFolder {
        entry_idx: usize,
        key: String,
    },
    RailFileToggleReviewed {
        entry_idx: usize,
        file_idx: usize,
    },
    RailFileSelect {
        entry_idx: usize,
        file_idx: usize,
    },
    RailMutedToggle {
        entry_idx: usize,
    },

    SymbolToggleReviewed {
        row_idx: usize,
        sym_idx: usize,
    },
    SymbolToggleExpand {
        row_idx: usize,
        sym_idx: usize,
    },
    SymbolSelectHeader {
        row_idx: usize,
        sym_idx: usize,
    },
    SymbolUnchangedToggle,
    SymbolCodeLineGutter {
        row_idx: usize,
    },
    SymbolCodeLineSelect {
        row_idx: usize,
    },
    SymbolThreadRow {
        row_idx: usize,
    },

    ToggleFileFold,
    ToggleHunkFold { row_idx: usize },
    DiffContextGap {
        row_idx: usize,
        gap_id: String,
    },
    DiffLineGutter {
        row_idx: usize,
        prefer_left: bool,
    },
    DiffLineSelect {
        row_idx: usize,
    },
    DiffThreadRow {
        row_idx: usize,
    },

    DismissThread(String),
    RangeComment,
    RangeExplain,
    RangeQuestion,
    ComposerAddDraft,
    ComposerSendNow,
    PreviewAction(KeyCode),
    PreviewItem(ThreadId),
    QuickSearchSetMode(SearchMode),
    QuickSearchToggleCase,
    QuickSearchToggleChangedOnly,
    AgentPickerFlushQueued,
    AgentNote(String),
    JumpBack,

    OverlayItem(usize),
}

#[derive(Debug, Clone, Default)]
pub struct UiHitMap {
    pub rail_area: Option<Rect>,
    pub main_area: Option<Rect>,
    pub brief_area: Option<Rect>,
    pub brief_max_scroll: usize,
    pub max_code_offset: usize,
    help_max_scroll: usize,
    help_page: usize,
    popup_height: usize,
    hover_max_scroll: usize,
    hover_page: usize,
    thread_page: usize,
    thread_max_scroll: usize,
    pub preview_max_scroll: usize,
    preview_start: usize,
    wrap_extra: usize,
    code_rows: Vec<display::CodeRow>,
    active_note: Option<String>,
    note_outdated: bool,
    note_max_scroll: usize,
    active_rail_entry: Option<RailEntry>,
    active_symbol_row: Option<SymbolTreeRow>,
    pub composer_max_scroll: usize,
    composer_width: usize,
    pub overlay_modal_area: Option<Rect>,
    pub regions: Vec<(Rect, ClickTarget)>,
}

impl UiHitMap {
    pub fn clear(&mut self) {
        self.rail_area = None;
        self.main_area = None;
        self.brief_area = None;
        self.brief_max_scroll = 0;
        self.max_code_offset = 0;
        self.wrap_extra = 0;
        self.code_rows.clear();
        self.active_note = None;
        self.note_outdated = false;
        self.note_max_scroll = 0;
        self.active_rail_entry = None;
        self.active_symbol_row = None;
        self.composer_max_scroll = 0;
        self.composer_width = 0;
        self.overlay_modal_area = None;
        self.regions.clear();
    }

    pub fn clear_for_modal(&mut self) {
        self.regions.clear();
        self.code_rows.clear();
        self.rail_area = None;
        self.main_area = None;
        self.brief_area = None;
    }

    pub fn push(&mut self, rect: Rect, target: ClickTarget) {
        if rect.width > 0 && rect.height > 0 {
            self.regions.push((rect, target));
        }
    }

    pub fn hit_test(&self, col: u16, row: u16) -> Option<&ClickTarget> {
        self.regions
            .iter()
            .rev()
            .find(|(r, _)| rect_contains(*r, col, row))
            .map(|(_, t)| t)
    }
}

pub fn rect_contains(r: Rect, col: u16, row: u16) -> bool {
    col >= r.x
        && col < r.x.saturating_add(r.width)
        && row >= r.y
        && row < r.y.saturating_add(r.height)
}

#[derive(Debug, Clone, Default)]
pub struct LaunchOptions {
    pub file: Option<String>,
    pub symbol: Option<String>,
    pub agent_block: Option<String>,
    pub scope: Option<DiffScope>,
    /// Return to where the reviewer left off.
    pub resume: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPasteSubmit {
    pub block_id: String,
    pub thread_ids: Vec<ThreadId>,
    pub review_id: String,
}

pub struct App {
    pub repo: RepoContext,
    pub store: Option<Store>,
    pub state: ReviewState,
    pub diffs: Vec<FileDiff>,
    pending_hashes: HashSet<String>,
    progress: OnceCell<(usize, usize, u8)>,
    aligned_blocks: highlight::AlignedBlocks,
    pub rex: Option<RexClient>,
    pub linked_agent_label: Option<String>,
    /// The linked pane closed, or came back from a restart without its agent.
    linked_agent_gone: bool,
    pub pending_paste_submit: Option<PendingPasteSubmit>,
    recoverable: Option<ComposerState>,
    /// What `save_resume` wrote last.
    resume: resume::Resume,
    goto_line: Option<TextInput>,
    diff_snapshots: Vec<tempfile::TempDir>,
    pub pending_editor_launch: Option<EditorLaunchRequest>,
    pub theme: Theme,
    theme_refresh_requested: bool,
    pty_caps_probed: bool,
    pub kitty: crate::kitty::KittySession,
    csi16t_cell_px: Option<crate::kitty::CellPixelSize>,
    rex_cell_px: Option<Option<(u16, u16)>>,
    pub image_diff_mode: ImageDiffViewMode,
    pub image_viewport: crate::kitty::ImageViewport,
    pub svg_preview_active: bool,
    active_image_cache: RefCell<Option<BinaryImageCacheEntry>>,
    markdown_image_cache: RefCell<MarkdownImageCache>,
    pub config: crate::config::Config,
    pub keymap: keymap::ResolvedKeymap,
    pub mermaid_command: Option<Vec<String>>,
    graphics: RefCell<graphics_worker::GraphicsWorker>,
    pub raw_mode_active: bool,
    lsp: code_intel::CodeIntel,
    pr: pr::Panel,

    pub view_mode: ViewMode,
    pub diff_layout: DiffLayout,
    pub focus: Focus,
    pub overlay: Overlay,
    pub finish_proposal_selected: usize,
    pub composer: Option<ComposerState>,

    pub active_file_idx: usize,
    pub rail_index: usize,
    pub symbol_index: usize,
    pub symbol_row_cursor: usize,
    pub diff_cursor: usize,
    pub code_offset: usize,
    display: display::DisplayState,
    /// Where the reviewer left each file, by path.
    positions: HashMap<String, history::Position>,
    inline_threads: inline_threads::InlineThreads,

    pub selection_anchor: Option<usize>,
    pub gutter_dragging: bool,
    gutter_drag_start: Option<usize>,
    gutter_drag_prefer_left: bool,

    pub expanded_symbols: BTreeSet<String>,
    folded_hunks: BTreeMap<String, BTreeSet<String>>,
    expanded_gaps: BTreeMap<String, usize>,
    pub expand_all_context: bool,
    pub collapsed_folders: BTreeSet<String>,

    pub file_lines_cache: HashMap<String, Vec<String>>,
    pub file_highlights_cache: HashMap<String, FileHighlights>,
    quick_search_cache: RefCell<QuickSearchCache>,
    derived_cache: RefCell<DerivedViewCache>,
    browse: browse::Browser,
    checkout: Option<checkout::Picker>,
    pending_checkout: Option<std::path::PathBuf>,
    preview: Option<markdown::Preview>,
    repo_search: Option<repo_search::RepoSearch>,
    pub repo_files_cache: Option<Vec<String>>,
    pub transient_paths: BTreeSet<String>,
    pub last_content_matches: Vec<ContentMatch>,
    pub active_match_idx: Option<usize>,
    pub pending_g: bool,
    guidance: guidance::Guidance,
    history: history::History,

    pub show_muted: bool,
    pub show_unchanged_symbols: bool,
    nav: review_nav::ReviewNav,
    batch: batch::Batch,
    pub focus_only: bool,
    pub brief_expanded: bool,
    pub brief_scroll: usize,
    pub rail_override: Option<bool>,
    pub last_width: u16,

    pub hit_map: RefCell<UiHitMap>,

    pub status_message: Option<String>,
    status_severity: status::StatusSeverity,
    status_deadline: Option<Instant>,
    pub(super) last_activity: Instant,
    rounds: Option<rounds::Panel>,
    pub should_quit: bool,
    pub explicit_quit: bool,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl App {
    pub fn new(
        repo: RepoContext,
        store: Store,
        state: ReviewState,
        diffs: Vec<FileDiff>,
        rex: Option<RexClient>,
        initial_width: u16,
        launch: &LaunchOptions,
    ) -> Self {
        Self::from_view(
            repo,
            Some(store),
            state,
            vcs::ViewDiffs {
                files: diffs,
                ..Default::default()
            },
            rex,
            initial_width,
            launch,
        )
    }

    fn from_view(
        repo: RepoContext,
        store: Option<Store>,
        mut state: ReviewState,
        view: vcs::ViewDiffs,
        rex: Option<RexClient>,
        initial_width: u16,
        launch: &LaunchOptions,
    ) -> Self {
        let vcs::ViewDiffs { files: diffs, pending_hashes } = view;
        let is_narrow = initial_width < NARROW_WIDTH_THRESHOLD;
        store::recompute_drift(&mut state, &diffs);

        let mut app = Self {
            repo,
            store,
            state,
            diffs,
            pending_hashes,
            progress: OnceCell::new(),
            aligned_blocks: Default::default(),
            rex,
            linked_agent_label: None,
            linked_agent_gone: false,
            pending_paste_submit: None,
            recoverable: None,
            resume: resume::Resume::default(),
            goto_line: None,
            diff_snapshots: Vec::new(),
            pending_editor_launch: None,
            theme: Theme::ansi_fallback(),
            theme_refresh_requested: false,
            pty_caps_probed: false,
            kitty: crate::kitty::KittySession::disabled(),
            csi16t_cell_px: None,
            rex_cell_px: None,
            image_diff_mode: ImageDiffViewMode::Compare,
            image_viewport: crate::kitty::ImageViewport::default(),
            svg_preview_active: false,
            active_image_cache: RefCell::new(None),
            markdown_image_cache: RefCell::new(MarkdownImageCache::default()),
            config: crate::config::Config::default(),
            keymap: keymap::ResolvedKeymap::default_keymap(),
            mermaid_command: None,
            graphics: RefCell::new(graphics_worker::GraphicsWorker::disabled()),
            raw_mode_active: false,
            lsp: code_intel::CodeIntel::default(),
            pr: pr::Panel::default(),
            view_mode: ViewMode::SymbolTree,
            diff_layout: DiffLayout::Unified,
            focus: if is_narrow {
                Focus::Main
            } else {
                Focus::FileRail
            },
            overlay: Overlay::None,
            finish_proposal_selected: 0,
            composer: None,
            active_file_idx: 0,
            rail_index: 0,
            symbol_index: 0,
            symbol_row_cursor: 0,
            diff_cursor: 0,
            code_offset: 0,
            display: display::DisplayState::default(),
            positions: HashMap::new(),
            inline_threads: inline_threads::InlineThreads::default(),
            selection_anchor: None,
            gutter_dragging: false,
            gutter_drag_start: None,
            gutter_drag_prefer_left: false,
            expanded_symbols: BTreeSet::new(),
            folded_hunks: BTreeMap::new(),
            expanded_gaps: BTreeMap::new(),
            expand_all_context: false,
            collapsed_folders: BTreeSet::new(),
            file_lines_cache: HashMap::new(),
            file_highlights_cache: HashMap::new(),
            quick_search_cache: RefCell::new(QuickSearchCache::default()),
            derived_cache: RefCell::new(DerivedViewCache::default()),
            browse: browse::Browser::default(),
            checkout: None,
            pending_checkout: None,
            preview: None,
            repo_search: None,
            repo_files_cache: None,
            transient_paths: BTreeSet::new(),
            last_content_matches: Vec::new(),
            active_match_idx: None,
            pending_g: false,
            guidance: guidance::Guidance::default(),
            history: history::History::default(),
            show_muted: false,
            show_unchanged_symbols: false,
            nav: review_nav::ReviewNav::default(),
            batch: batch::Batch::default(),
            focus_only: false,
            brief_expanded: false,
            brief_scroll: 0,
            rail_override: None,
            last_width: initial_width,
            hit_map: RefCell::new(UiHitMap::default()),
            status_message: None,
            status_severity: status::StatusSeverity::default(),
            status_deadline: None,
            last_activity: Instant::now(),
            rounds: None,
            should_quit: false,
            explicit_quit: false,
        };

        if let Some(store) = &app.store {
            let prefs = store.display_prefs(&app.state.repo_root);
            app.nav.hide_tests = prefs.hide_tests;
            app.display.set_manual_rail_width(prefs.rail_width);
        }
        app.select_initial_target(launch.file.as_deref(), launch.symbol.as_deref(), is_narrow);
        app.refresh_natural_rail_width();
        app.ensure_active_file_cached();
        app.refresh_linked_agent_label();
        app.restore_resume(launch.resume);
        app
    }

    fn select_initial_target(
        &mut self,
        target_file: Option<&str>,
        target_symbol: Option<&str>,
        is_narrow: bool,
    ) {
        if let Some(file_arg) = target_file {
            if let Some(idx) = self.diffs.iter().position(|d| {
                d.path == file_arg || d.path.ends_with(file_arg) || file_arg.ends_with(&d.path)
            }) {
                if self.diffs[idx].muted {
                    self.show_muted = true;
                }
                self.reveal_test(idx);
                self.active_file_idx = idx;
                self.sync_rail_to_active_file();
            } else {
                self.open_repo_file(file_arg, None);
                if target_symbol.is_none() {
                    return;
                }
            }
        } else if let Some(first_normal) = self.diffs.iter().position(|d| !d.muted && !self.test_hidden(d)) {
            // Open what the brief says to start with.
            let listed: Vec<usize> = (0..self.diffs.len())
                .filter(|&i| !self.diffs[i].muted && !self.test_hidden(&self.diffs[i]))
                .collect();
            let start = self.rail_groups(&listed).and_then(|groups| groups[0].first().copied());
            self.active_file_idx = start.unwrap_or(first_normal);
            self.sync_rail_to_active_file();
        } else if !self.diffs.is_empty() {
            self.show_muted = true;
            self.active_file_idx = 0;
            self.sync_rail_to_active_file();
        }

        let has_symbols = self.active_file().is_some_and(|f| !f.symbols.is_empty());
        let prefers_symbol_tree = self.active_file().is_some_and(file_prefers_symbol_tree);

        if let Some(sym_arg) = target_symbol
            && let Some(file) = self.active_file()
            && let Some(sym_idx) = file.find_symbol(sym_arg)
        {
            self.symbol_index = sym_idx;
            self.sync_symbol_row_cursor_to_symbol();
            self.view_mode = ViewMode::SymbolDiff;
            self.focus = Focus::Main;
            self.diff_cursor = 0;
            return;
        }

        if prefers_symbol_tree {
            self.view_mode = ViewMode::SymbolTree;
            self.select_first_changed_symbol();
        } else {
            if has_symbols {
                self.select_first_changed_symbol();
            }
            self.view_mode = ViewMode::FullFileDiff;
        }

        if is_narrow {
            self.focus = Focus::Main;
        }
    }

    fn resolve_hash(&mut self, idx: usize) {
        if let Some(file) = self.diffs.get_mut(idx)
            && self.pending_hashes.remove(&file.path)
        {
            vcs::ReviewFiles::for_state(&self.repo, &self.state).resolve_hash(file);
        }
    }

    fn read_view_file(&self, path: &str) -> Result<String> {
        if self.transient_paths.contains(path) {
            return vcs::read_working_file(&self.repo, path);
        }
        vcs::ReviewFiles::for_state(&self.repo, &self.state).text(path)
    }

    pub fn ensure_active_file_cached(&mut self) {
        let Some(file) = self.active_file() else { return };
        if file.binary || file.status == FileStatus::Deleted {
            self.resolve_hash(self.active_file_idx);
            return;
        }
        // An untracked plain-text file already has every line in its sole hunk.
        if file.status == FileStatus::Untracked && !crate::languages::supports_symbols(&file.path) {
            return;
        }
        let path = file.path.clone();
        if self.file_lines_cache.contains_key(&path) {
            return;
        }
        if let Ok(content) = self.read_view_file(&path) {
            if self.pending_hashes.remove(&path) {
                self.diffs[self.active_file_idx].file_sha =
                    hex::encode(Sha256::digest(content.as_bytes()));
            }
            if self.file_lines_cache.len() >= MAX_FILE_TEXT_CACHE {
                let keep_preview = self.preview.as_ref().map(|p| p.path().to_owned());
                self.file_lines_cache
                    .retain(|k, _| Some(k.as_str()) == keep_preview.as_deref());
                self.file_highlights_cache
                    .retain(|k, _| Some(k.as_str()) == keep_preview.as_deref());
            }
            let lines: Vec<String> = content.lines().map(str::to_string).collect();
            let highlights = FileHighlights::build(&path, &content);
            self.file_lines_cache.insert(path.clone(), lines);
            self.file_highlights_cache.insert(path, highlights);
        } else {
            self.resolve_hash(self.active_file_idx);
        }
    }

    pub fn apply_config(&mut self, config: crate::config::Config) -> Result<()> {
        config.validate()?;
        let keymap = keymap::ResolvedKeymap::from_config(&config.keys)?;
        self.mermaid_command = config.markdown.mermaid_command.clone();
        self.display.scroll_margin = config.diff.scrolloff;
        self.keymap = keymap;
        self.config = config;
        Ok(())
    }

    pub fn is_rail_visible(&self, width: u16) -> bool {
        match self.rail_override {
            Some(visible) => visible,
            None => width >= NARROW_WIDTH_THRESHOLD,
        }
    }

    pub fn effective_diff_layout(&self, width: u16) -> DiffLayout {
        if self.is_split_degraded(width) {
            DiffLayout::Unified
        } else {
            self.diff_layout
        }
    }

    pub fn is_split_degraded(&self, width: u16) -> bool {
        self.diff_layout == DiffLayout::Split && (width < SPLIT_MIN_WIDTH || self.content_width(width) < 80)
    }

    fn short_commit_ref(&self) -> String {
        self.state.commit_ref.as_deref().unwrap_or("HEAD")
            .split("..")
            .map(|s| s.get(..7).unwrap_or(s))
            .collect::<Vec<_>>()
            .join("..")
    }

    pub fn scope_pill_label(&self) -> String {
        match self.state.scope {
            DiffScope::Branch => {
                let base = self
                    .state
                    .base_ref
                    .as_deref()
                    .or(self.repo.default_branch.as_deref())
                    .unwrap_or("HEAD");
                format!("vs {base}")
            }
            DiffScope::Commit => self.short_commit_ref(),
            DiffScope::Uncommitted => "Uncommitted".into(),
            DiffScope::LastCommit => "Last commit".into(),
            DiffScope::LastTurn => "Last turn".into(),
            DiffScope::Interdiff => "Since last send".into(),
            DiffScope::PullRequest => self
                .state
                .pr_scope
                .as_ref()
                .map(|pr| format!("PR #{}", pr.number))
                .unwrap_or_else(|| "Pull request".into()),
        }
    }

    fn pr_worktree_free_guard_message(&self) -> Option<String> {
        if self.state.scope != DiffScope::PullRequest {
            return None;
        }
        let head_ref = self
            .state
            .pr_scope
            .as_ref()
            .map(|pr| pr.head_ref.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("PR head");
        Some(format!(
            "PR scope is worktree-free — check out branch {head_ref} to edit or apply locally"
        ))
    }

    pub fn has_active_text_input(&self) -> bool {
        self.composer.is_some()
            || self.nav.draft.is_some()
            || self.goto_line.is_some()
            || self.checkout.is_some()
            || self.repo_search.is_some()
            || matches!(
                self.overlay,
                Overlay::QuickSearch(_)
                    | Overlay::BranchPicker { .. }
                    | Overlay::CommitPicker { .. }
                    | Overlay::Preview { edit: Some(_), .. }
                    | Overlay::Help { filter: Some(_), .. }
            )
            || (matches!(self.overlay, Overlay::PullRequest) && self.pr.has_lookup())
    }

    pub fn has_blocking_modal(&self) -> bool {
        self.overlay != Overlay::None || self.checkout.is_some() || self.repo_search.is_some()
    }

    pub fn review_block_id(&self) -> Option<&str> {
        self.rex
            .as_ref()
            .and_then(|r| r.current_block.as_deref())
            .filter(|s| !s.trim().is_empty())
    }

    pub(crate) fn can_open_rex_viewer(&self) -> bool {
        self.rex.is_some()
            && self.review_block_id().is_some()
            && self
                .active_file()
                .is_some_and(|f| f.status != FileStatus::Deleted)
    }

    pub(crate) fn active_file_has_symbols(&self) -> bool {
        self.active_file().is_some_and(|f| !f.symbols.is_empty())
            && self.active_binary_image_meta().is_none()
    }
}

fn rail_grouped(entries: &[RailEntry]) -> bool {
    matches!(entries.first(), Some(RailEntry::Folder { key, .. }) if key.starts_with('/'))
}

/// Cells before the mark of a rail row. Files sit right under their group's title.
fn rail_indent(entries: &[RailEntry], depth: usize) -> usize {
    2 * depth.saturating_sub(rail_grouped(entries).into())
}

fn file_prefers_symbol_tree(file: &FileDiff) -> bool {
    file.symbols
        .iter()
        .any(|s| s.change != SymbolChange::Unchanged && s.kind != LOOSE_KIND)
}

impl App {

    pub fn refresh_linked_agent_label(&mut self) {
        let Some(agent_id) = self.state.rex.agent_block_id.clone() else {
            self.linked_agent_label = None;
            self.linked_agent_gone = false;
            return;
        };
        if let Some(rex) = self.rex.as_ref()
            && let Ok(panes) = rex.list_agent_panes()
        {
            let pane = panes.into_iter().find(|p| p.block_id == agent_id);
            self.linked_agent_gone = pane.is_none();
            if let Some(pane) = pane {
                self.linked_agent_label = Some(pane.display_name());
            }
        }
    }

    /// What the reviewer calls the agent, such as `Codex`.
    pub(super) fn agent_name(&self) -> String {
        let word = self.linked_agent_label.as_deref().and_then(|s| s.split_whitespace().next());
        let mut chars = word.unwrap_or_default().chars();
        match chars.next() {
            Some(first) if first.is_alphabetic() => first.to_uppercase().chain(chars).collect(),
            _ => "Agent".into(),
        }
    }

    pub fn linked_agent_display(&self) -> Option<String> {
        if self.linked_agent_gone {
            return None;
        }
        if let Some(label) = self
            .linked_agent_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(label.to_string());
        }
        self.state
            .rex
            .agent_block_id
            .as_deref()
            .map(|id| format!("#{}", crate::rex::short_block_id(id)))
    }

    /// Asks the terminal for its colors. Call it only when no input is waiting to be read.
    pub fn refresh_theme(&mut self) {
        if theme::no_color_requested() {
            self.theme = Theme::no_color();
            self.kitty.set_supported(false);
            if self.raw_mode_active {
                KITTY_ACTIVE_FOR_PANIC.store(false, Ordering::SeqCst);
            }
            return;
        }
        let light_hint = theme::detect_colorfgbg_light();

        if let Some(rex) = self.rex.as_ref()
            && self.review_block_id().is_some()
            && rex.is_local_rex_session()
            && let Some(local_theme) = theme::load_local_rex_macos_theme()
        {
            self.theme = local_theme;
            if self.raw_mode_active && !self.pty_caps_probed {
                let caps = theme::probe_pty_graphics_capabilities(THEME_PROBE_TIMEOUT);
                if caps.kitty_graphics || !self.kitty.is_supported() {
                    self.kitty.set_supported(caps.kitty_graphics);
                    KITTY_ACTIVE_FOR_PANIC.store(caps.kitty_graphics, Ordering::SeqCst);
                }
                if caps.csi16t_cell_px.is_some() {
                    self.csi16t_cell_px = caps.csi16t_cell_px;
                }
                self.refresh_cell_pixel_size();
                self.pty_caps_probed = true;
            }
            return;
        }

        if self.raw_mode_active {
            let caps = theme::probe_pty_capabilities(THEME_PROBE_TIMEOUT);
            self.pty_caps_probed = true;
            if caps.kitty_graphics || !self.kitty.is_supported() {
                self.kitty.set_supported(caps.kitty_graphics);
                KITTY_ACTIVE_FOR_PANIC.store(caps.kitty_graphics, Ordering::SeqCst);
            }
            if caps.csi16t_cell_px.is_some() {
                self.csi16t_cell_px = caps.csi16t_cell_px;
            }
            self.refresh_cell_pixel_size();

            if let Some(mut pal) = caps.palette {
                if let (Some(rex), Some(block_id)) = (self.rex.as_ref(), self.review_block_id())
                    && let Ok(vt) = rex.query_terminal_palette(block_id)
                {
                    let rex_pal = theme::parse_osc_palette_stream(&vt);
                    for (slot, candidate) in pal.ansi.iter_mut().zip(rex_pal.ansi.iter()) {
                        if slot.is_none() {
                            *slot = *candidate;
                        }
                    }
                }
                self.theme = Theme::from_palette_with_hint(pal, light_hint);
                return;
            }
        }

        if let (Some(rex), Some(block_id)) = (self.rex.as_ref(), self.review_block_id())
            && let Ok(vt) = rex.query_terminal_palette(block_id)
            && let Some(t) = Theme::from_rex_vt_palette(&vt, light_hint)
        {
            self.theme = t;
            return;
        }

        if self.theme.source == theme::ThemeSource::AnsiFallback
            || self.theme.source == theme::ThemeSource::NoColor
        {
            self.theme = Theme::ansi_fallback_with_light(light_hint.unwrap_or(false));
        }
    }

    fn refresh_cell_pixel_size(&mut self) {
        let tioc = crossterm::terminal::window_size()
            .ok()
            .map(|w| (w.columns, w.rows, w.width, w.height));
        let has_tioc_px = tioc
            .and_then(|(c, r, x, y)| crate::kitty::CellPixelSize::from_winsize(c, r, x, y))
            .is_some();
        let rex_px = if !has_tioc_px && self.csi16t_cell_px.is_none() {
            if let Some(cached) = self.rex_cell_px {
                cached
            } else if let (Some(rex), Some(block_id)) =
                (self.rex.as_ref(), self.review_block_id().map(str::to_owned))
            {
                let queried = rex.query_block_size(&block_id).ok().flatten();
                self.rex_cell_px = Some(queried);
                queried
            } else {
                None
            }
        } else {
            None
        };
        let px = crate::kitty::resolve_cell_pixel_size(tioc, self.csi16t_cell_px, rex_px);
        self.kitty.set_cell_pixel_size(px);
    }

    pub(crate) fn is_active_file_svg(&self) -> bool {
        self.active_file().is_some_and(|f| {
            crate::kitty::ImageFormat::from_extension(&f.path) == Some(crate::kitty::ImageFormat::Svg)
        })
    }

    pub(crate) fn toggle_svg_preview(&mut self) {
        if !self.is_active_file_svg() {
            return;
        }
        if !crate::kitty::svg_preview_compiled() {
            self.show_status(
                "SVG preview requires building with --features svg-preview.".into(),
            );
            return;
        }
        if self.svg_preview_active {
            self.exit_svg_preview();
        } else {
            self.svg_preview_active = true;
            self.view_mode = ViewMode::FullFileDiff;
            self.focus = Focus::Main;
            self.image_diff_mode = ImageDiffViewMode::Compare;
            self.image_viewport.reset();
            self.active_image_cache.borrow_mut().take();
            self.clear_selection();
        }
    }

    pub(crate) fn exit_svg_preview(&mut self) {
        if !self.svg_preview_active {
            return;
        }
        self.svg_preview_active = false;
        self.image_viewport.reset();
        self.active_image_cache.borrow_mut().take();
        self.kitty.evict_all();
    }

    fn active_binary_cache_key(&self) -> Option<(&FileDiff, BinaryImageCacheKey)> {
        let file = self.active_file()?;
        let ext_format = crate::kitty::ImageFormat::from_extension(&file.path);
        let is_svg_preview = self.svg_preview_active
            && crate::kitty::svg_preview_compiled()
            && ext_format == Some(crate::kitty::ImageFormat::Svg);
        if !file.binary && !is_svg_preview {
            return None;
        }
        // Skip known non-image binary extensions (e.g. .wasm, .tar.gz, .bin) before reading blobs.
        if file.binary
            && ext_format.is_none()
            && std::path::Path::new(&file.path).extension().is_some()
        {
            return None;
        }
        let key = BinaryImageCacheKey {
            scope: self.state.scope,
            active_ref: self.state.active_ref(),
            path: file.path.clone(),
            status: file.status,
            file_sha: file.file_sha.clone(),
            transient: self.transient_paths.contains(&file.path),
            svg_preview: is_svg_preview,
        };
        Some((file, key))
    }

    fn ensure_active_image_loaded(&self) -> bool {
        let Some((file, key)) = self.active_binary_cache_key() else {
            return false;
        };
        if let Some(entry) = self.active_image_cache.borrow().as_ref()
            && entry.key == key
        {
            return entry.image.is_some();
        }

        let (old_bytes, new_bytes, load_error) = if key.transient {
            let files = vcs::ReviewFiles::for_state(&self.repo, &self.state);
            match files.bytes_capped(&file.path, MAX_MARKDOWN_IMAGE_FILE_BYTES) {
                Ok(Some(bytes)) => (None, (!bytes.is_empty()).then_some(bytes), None),
                Ok(None) => (None, None, Some("image exceeds 24 MiB limit".to_string())),
                Err(_) => match vcs::read_working_file_bytes(&self.repo, &file.path) {
                    Ok(bytes) if bytes.len() <= MAX_MARKDOWN_IMAGE_FILE_BYTES => {
                        (None, (!bytes.is_empty()).then_some(bytes), None)
                    }
                    Ok(_) => (None, None, Some("image exceeds 24 MiB limit".to_string())),
                    Err(err) => (None, None, Some(err.to_string())),
                },
            }
        } else {
            match vcs::diff_sources(&self.repo, &self.state, file) {
                Ok((old, new_opt)) => {
                    let old_too_big = old.len() > MAX_MARKDOWN_IMAGE_FILE_BYTES;
                    let old_bytes = (!old.is_empty() && !old_too_big).then_some(old);
                    let (new_bytes, mut err) = match new_opt {
                        Some(bytes) if bytes.len() > MAX_MARKDOWN_IMAGE_FILE_BYTES => {
                            (None, Some("image exceeds 24 MiB limit".to_string()))
                        }
                        Some(bytes) => ((!bytes.is_empty()).then_some(bytes), None),
                        None => match std::fs::metadata(self.repo.root.join(&file.path)) {
                            Ok(meta) if meta.len() > MAX_MARKDOWN_IMAGE_FILE_BYTES as u64 => {
                                (None, Some("image exceeds 24 MiB limit".to_string()))
                            }
                            _ => match vcs::read_working_file_bytes(&self.repo, &file.path) {
                                Ok(bytes) => ((!bytes.is_empty()).then_some(bytes), None),
                                Err(err) => (None, Some(err.to_string())),
                            },
                        },
                    };
                    if old_too_big && err.is_none() {
                        err = Some("image exceeds 24 MiB limit".to_string());
                    }
                    (old_bytes, new_bytes, err)
                }
                Err(err) => {
                    let worktree = (file.status != FileStatus::Deleted)
                        .then(|| {
                            let meta_ok = std::fs::metadata(self.repo.root.join(&file.path))
                                .is_ok_and(|m| m.len() <= MAX_MARKDOWN_IMAGE_FILE_BYTES as u64);
                            meta_ok
                                .then(|| vcs::read_working_file_bytes(&self.repo, &file.path).ok())
                                .flatten()
                        })
                        .flatten()
                        .filter(|b| !b.is_empty());
                    (None, worktree, Some(err.to_string()))
                }
            }
        };

        let format = new_bytes
            .as_deref()
            .and_then(|b| crate::kitty::detect_image_format(&file.path, b))
            .or_else(|| {
                old_bytes
                    .as_deref()
                    .and_then(|b| crate::kitty::detect_image_format(&file.path, b))
            })
            .or_else(|| crate::kitty::ImageFormat::from_extension(&file.path));

        let image = format
            .filter(|f| f.is_raster() || (key.svg_preview && *f == crate::kitty::ImageFormat::Svg))
            .map(|format| {
                let old_hash = old_bytes.as_deref().map(crate::kitty::hash_bytes);
                let new_hash = new_bytes.as_deref().map(crate::kitty::hash_bytes);
                let old_dims = old_bytes
                    .as_deref()
                    .and_then(crate::kitty::probe_image_dimensions);
                let new_dims = new_bytes
                    .as_deref()
                    .and_then(crate::kitty::probe_image_dimensions);
                ActiveBinaryImage {
                    format,
                    status: file.status,
                    transient: key.transient,
                    old_bytes,
                    new_bytes,
                    old_hash,
                    new_hash,
                    old_dims,
                    new_dims,
                    load_error,
                    pixel_diff: None,
                    old_svg_png: None,
                    new_svg_png: None,
                }
            });

        let has_image = image.is_some();
        *self.active_image_cache.borrow_mut() = Some(BinaryImageCacheEntry { key, image });
        has_image
    }

    pub(crate) fn active_binary_image_meta(&self) -> Option<BinaryImageMeta> {
        if !self.ensure_active_image_loaded() {
            return None;
        }
        self.active_image_cache
            .borrow()
            .as_ref()
            .and_then(|entry| entry.image.as_ref().map(ActiveBinaryImage::meta))
    }

    fn ensure_svg_side_rasterized<'a>(
        slot: &'a mut Option<CachedSvgRaster>,
        svg_bytes: &[u8],
        target_max_px: (u32, u32),
    ) -> std::result::Result<(&'a crate::kitty::PreparedPng, [u8; 32]), String> {
        let needs_raster = slot
            .as_ref()
            .is_none_or(|c| c.target_max_px != target_max_px);
        if needs_raster {
            let result = crate::kitty::rasterize_svg_to_png(svg_bytes, target_max_px)
                .map(|p| {
                    let hash = crate::kitty::hash_bytes(&p.png_bytes);
                    (p, hash)
                })
                .map_err(|e| e.to_string());
            *slot = Some(CachedSvgRaster {
                target_max_px,
                result,
            });
        }
        match slot.as_ref().expect("just rasterized").result.as_ref() {
            Ok((p, hash)) => Ok((p, *hash)),
            Err(err) => Err(err.clone()),
        }
    }

    pub(crate) fn enable_async_graphics(&mut self) {
        *self.graphics.borrow_mut() = graphics_worker::GraphicsWorker::start();
    }

    pub(crate) fn graphics_loading(&self) -> bool {
        self.graphics.borrow().is_loading()
    }

    pub(crate) fn poll_graphics(&mut self) -> bool {
        let responses = self.graphics.borrow_mut().drain_responses();
        if responses.is_empty() {
            return false;
        }
        let mut updated = false;
        let mut mermaid_updated = false;
        for resp in responses {
            if let graphics_worker::GraphicsPayload::MermaidDiagram {
                content_hash,
                theme_hash,
                target_max_px,
                result,
            } = resp.payload
            {
                let mut cache = self.markdown_image_cache.borrow_mut();
                let tick = cache.tick();
                let key = (content_hash, theme_hash, target_max_px);
                cache
                    .mermaid_diagrams
                    .insert(key, (MermaidCacheState::Ready(result), tick));
                cache.mermaid_generation = cache.mermaid_generation.wrapping_add(1);
                cache.evict_mermaid_if_needed(key);
                updated = true;
                mermaid_updated = true;
                continue;
            }
            let Some(resp_key) = resp.key else {
                continue;
            };
            let mut guard = self.active_image_cache.borrow_mut();
            let Some(entry) = guard.as_mut().filter(|e| e.key == resp_key) else {
                continue;
            };
            let Some(img) = entry.image.as_mut() else {
                continue;
            };
            match resp.payload {
                graphics_worker::GraphicsPayload::SvgRaster { after, cached } => {
                    if after {
                        img.new_svg_png = Some(cached);
                    } else {
                        img.old_svg_png = Some(cached);
                    }
                    updated = true;
                }
                graphics_worker::GraphicsPayload::PixelDiff { cached } => {
                    img.pixel_diff = Some(cached);
                    updated = true;
                }
                graphics_worker::GraphicsPayload::RasterResize {
                    hash,
                    cols,
                    rows,
                    result,
                } => {
                    if let Ok(prepared) = result {
                        let _ = self.kitty.prepare_preencoded_png_hashed(
                            &prepared.png_bytes,
                            hash,
                            prepared.source_width,
                            prepared.source_height,
                            cols,
                            rows,
                        );
                    }
                    updated = true;
                }
                graphics_worker::GraphicsPayload::MermaidDiagram { .. } => unreachable!(),
            }
        }
        if mermaid_updated {
            self.resize_pr(self.last_width);
        }
        updated
    }

    pub(crate) fn prepare_active_image_side(
        &self,
        after: bool,
        max_cols: u16,
        max_rows: u16,
    ) -> std::result::Result<Option<crate::kitty::PreparedPlacement>, String> {
        if !self.ensure_active_image_loaded() {
            return Ok(None);
        }
        let cell_px = self.kitty.cell_pixel_size();
        let mut guard = self.active_image_cache.borrow_mut();
        let Some(entry) = guard.as_mut() else {
            return Ok(None);
        };
        let cache_key = entry.key.clone();
        let Some(img) = entry.image.as_mut() else {
            return Ok(None);
        };
        if img.format == crate::kitty::ImageFormat::Svg {
            let target_max_px = (
                u32::from(max_cols.max(1)) * u32::from(cell_px.width_px.max(1)),
                u32::from(max_rows.max(1)) * u32::from(cell_px.height_px.max(1)),
            );
            let slot = if after {
                &mut img.new_svg_png
            } else {
                &mut img.old_svg_png
            };
            let bytes = if after {
                img.new_bytes.as_deref()
            } else {
                img.old_bytes.as_deref()
            };
            let Some(bytes) = bytes else {
                return Ok(None);
            };
            let needs_raster = slot
                .as_ref()
                .is_none_or(|c| c.target_max_px != target_max_px);
            if needs_raster && self.graphics.borrow().is_enabled() {
                let id = graphics_worker::GraphicsJobId::SvgRaster {
                    key: cache_key.clone(),
                    after,
                    target_max_px,
                };
                self.graphics.borrow_mut().enqueue(
                    id.clone(),
                    graphics_worker::GraphicsRequest::SvgRaster {
                        id,
                        key: cache_key,
                        after,
                        target_max_px,
                        svg_bytes: bytes.to_vec(),
                    },
                );
                return Ok(None);
            }
            let (prepared, hash) = Self::ensure_svg_side_rasterized(slot, bytes, target_max_px)?;
            let (cols, rows) = crate::kitty::fit_image_cells(
                prepared.encoded_width,
                prepared.encoded_height,
                max_cols,
                max_rows,
                cell_px,
            );
            return Ok(self.kitty.prepare_preencoded_png_hashed_with_viewport(
                &prepared.png_bytes,
                hash,
                prepared.source_width,
                prepared.source_height,
                cols,
                rows,
                self.image_viewport,
            ));
        }

        let (bytes, hash, dims) = if after {
            (img.new_bytes.as_deref(), img.new_hash, img.new_dims)
        } else {
            (img.old_bytes.as_deref(), img.old_hash, img.old_dims)
        };
        let (Some(bytes), Some(hash)) = (bytes, hash) else {
            return Ok(None);
        };
        if self.graphics.borrow().is_enabled()
            && self.kitty.is_supported()
            && let Some((w, h)) = dims
        {
            let (cols, rows) =
                crate::kitty::fit_image_cells(w, h, max_cols, max_rows, cell_px);
            if cols == 0 || rows == 0 {
                return Ok(None);
            }
            if let Some(hit) =
                self.kitty
                    .lookup_cached_by_hash_with_viewport(hash, cols, rows, self.image_viewport)
            {
                return Ok(Some(hit));
            }
            let id = graphics_worker::GraphicsJobId::RasterResize {
                key: cache_key.clone(),
                hash,
                cols,
                rows,
            };
            self.graphics.borrow_mut().enqueue(
                id.clone(),
                graphics_worker::GraphicsRequest::RasterResize {
                    id,
                    key: cache_key,
                    hash,
                    cols,
                    rows,
                    cell_px,
                    source_bytes: bytes.to_vec(),
                },
            );
            return Ok(None);
        }
        self.kitty
            .prepare_image_hashed_with_viewport(
                bytes,
                hash,
                dims,
                max_cols,
                max_rows,
                self.image_viewport,
            )
            .map_err(|e| e.to_string())
    }

    pub(crate) fn prepare_active_image_pixel_diff(
        &self,
        max_cols: u16,
        max_rows: u16,
    ) -> std::result::Result<Option<(crate::kitty::PreparedPlacement, u64, u64)>, String> {
        if !self.ensure_active_image_loaded() {
            return Ok(None);
        }
        let cell_px = self.kitty.cell_pixel_size();
        let target_max_px = (
            u32::from(max_cols.max(1)) * u32::from(cell_px.width_px.max(1)),
            u32::from(max_rows.max(1)) * u32::from(cell_px.height_px.max(1)),
        );

        let mut guard = self.active_image_cache.borrow_mut();
        let Some(entry) = guard.as_mut() else {
            return Ok(None);
        };
        let cache_key = entry.key.clone();
        let Some(img) = entry.image.as_mut() else {
            return Ok(None);
        };
        if img.old_bytes.is_none() || img.new_bytes.is_none() {
            return Ok(None);
        }

        let needs_compute = img
            .pixel_diff
            .as_ref()
            .is_none_or(|c| c.target_max_px != target_max_px);
        if needs_compute {
            if self.graphics.borrow().is_enabled() {
                let id = graphics_worker::GraphicsJobId::PixelDiff {
                    key: cache_key.clone(),
                    target_max_px,
                };
                self.graphics.borrow_mut().enqueue(
                    id.clone(),
                    graphics_worker::GraphicsRequest::PixelDiff {
                        id,
                        key: cache_key,
                        target_max_px,
                        is_svg: img.format == crate::kitty::ImageFormat::Svg,
                        old_bytes: img.old_bytes.as_ref().unwrap().clone(),
                        new_bytes: img.new_bytes.as_ref().unwrap().clone(),
                    },
                );
                return Ok(None);
            }
            let result = if img.format == crate::kitty::ImageFormat::Svg {
                let old_svg = img.old_bytes.as_deref().unwrap();
                let new_svg = img.new_bytes.as_deref().unwrap();
                match (
                    Self::ensure_svg_side_rasterized(&mut img.old_svg_png, old_svg, target_max_px),
                    Self::ensure_svg_side_rasterized(&mut img.new_svg_png, new_svg, target_max_px),
                ) {
                    (Ok((old_p, _)), Ok((new_p, _))) => crate::kitty::build_pixel_diff_png(
                        &old_p.png_bytes,
                        &new_p.png_bytes,
                        target_max_px,
                    )
                    .map(|s| {
                        let hash = crate::kitty::hash_bytes(&s.png_bytes);
                        (s, hash)
                    })
                    .map_err(|e| e.to_string()),
                    (Err(e), _) | (_, Err(e)) => Err(e),
                }
            } else {
                let old_bytes = img.old_bytes.as_deref().unwrap();
                let new_bytes = img.new_bytes.as_deref().unwrap();
                crate::kitty::build_pixel_diff_png(old_bytes, new_bytes, target_max_px)
                    .map(|s| {
                        let hash = crate::kitty::hash_bytes(&s.png_bytes);
                        (s, hash)
                    })
                    .map_err(|e| e.to_string())
            };
            img.pixel_diff = Some(CachedPixelDiff {
                target_max_px,
                result,
            });
        }

        let (summary, hash) = match img.pixel_diff.as_ref().expect("just computed").result.as_ref() {
            Ok((summary, hash)) => (summary, *hash),
            Err(err) => return Err(err.clone()),
        };

        let (cols, rows) =
            crate::kitty::fit_image_cells(summary.width, summary.height, max_cols, max_rows, cell_px);
        let Some(placement) = self.kitty.prepare_preencoded_png_hashed_with_viewport(
            &summary.png_bytes,
            hash,
            summary.width,
            summary.height,
            cols,
            rows,
            self.image_viewport,
        ) else {
            return Ok(None);
        };
        Ok(Some((placement, summary.changed_pixels, summary.total_pixels)))
    }

    pub(crate) fn resolve_markdown_image(
        &self,
        base_doc_path: Option<&str>,
        target: &str,
        max_cols: u16,
        max_rows: u16,
        allow_kitty: bool,
    ) -> ResolvedMarkdownImage {
        let base_dir = base_doc_path
            .and_then(|p| std::path::Path::new(p).parent())
            .and_then(|p| p.to_str())
            .unwrap_or("");
        let Some(primary) = normalize_repo_rel_path(base_dir, target) else {
            return ResolvedMarkdownImage::OutsideRepo;
        };

        let mut candidates = vec![primary.clone()];
        let clean = target.split(['#', '?']).next().unwrap_or("").trim();
        if !base_dir.is_empty()
            && !clean.starts_with('.')
            && let Some(root_rel) = normalize_repo_rel_path("", clean)
            && root_rel != primary
        {
            candidates.push(root_rel);
        }

        let active_ref = self.state.active_ref();
        let pinned = is_pinned_revision_scope(self.state.scope);

        for rel_path in candidates {
            let key = MarkdownImageCacheKey {
                scope: self.state.scope,
                active_ref: active_ref.clone(),
                rel_path: rel_path.clone(),
            };

            let cached_exists = self.markdown_image_cache.borrow().entries.contains_key(&key);
            if !cached_exists {
                let mut missing = false;
                if !pinned {
                    let abs = self.repo.root.join(&rel_path);
                    if abs.symlink_metadata().is_ok() {
                        let Ok(canon_root) = self.repo.root.canonicalize() else {
                            return ResolvedMarkdownImage::OutsideRepo;
                        };
                        match abs.canonicalize() {
                            Ok(canon_target) => {
                                if !canon_target.starts_with(&canon_root) {
                                    return ResolvedMarkdownImage::OutsideRepo;
                                }
                                if !canon_target.is_file() {
                                    missing = true;
                                }
                            }
                            Err(_) => missing = true,
                        }
                    } else {
                        missing = true;
                    }
                }

                let read_res = if missing {
                    Err(anyhow::anyhow!("missing"))
                } else {
                    vcs::ReviewFiles::for_state(&self.repo, &self.state)
                        .bytes_capped(&rel_path, MAX_MARKDOWN_IMAGE_FILE_BYTES)
                };
                let mut cache = self.markdown_image_cache.borrow_mut();
                let tick = cache.tick();
                match read_res {
                    Ok(Some(bytes)) => {
                        let byte_len = bytes.len();
                        let hash = crate::kitty::hash_bytes(&bytes);
                        let format = crate::kitty::detect_image_format(&rel_path, &bytes);
                        let dims = crate::kitty::probe_image_dimensions(&bytes);
                        cache.total_bytes += byte_len;
                        cache.entries.insert(
                            key.clone(),
                            CachedMarkdownImage {
                                bytes: Some(bytes),
                                hash: Some(hash),
                                format,
                                dims,
                                byte_len,
                                load_error: None,
                                svg_raster: None,
                                last_used: tick,
                            },
                        );
                        cache.evict_entries_if_needed(&key);
                    }
                    Ok(None) => {
                        cache.entries.insert(
                            key.clone(),
                            CachedMarkdownImage {
                                bytes: None,
                                hash: None,
                                format: crate::kitty::ImageFormat::from_extension(&rel_path),
                                dims: None,
                                byte_len: MAX_MARKDOWN_IMAGE_FILE_BYTES + 1,
                                load_error: Some("image exceeds 24 MiB limit".to_string()),
                                svg_raster: None,
                                last_used: tick,
                            },
                        );
                        cache.evict_entries_if_needed(&key);
                    }
                    Err(_) => {
                        // Negatively cache missing paths so broken refs do not re-run git show / stat every frame.
                        cache.entries.insert(
                            key.clone(),
                            CachedMarkdownImage {
                                bytes: None,
                                hash: None,
                                format: None,
                                dims: None,
                                byte_len: 0,
                                load_error: Some("missing".to_string()),
                                svg_raster: None,
                                last_used: tick,
                            },
                        );
                        cache.evict_entries_if_needed(&key);
                        continue;
                    }
                }
            }

            let cell_px = self.kitty.cell_pixel_size();
            let mut cache = self.markdown_image_cache.borrow_mut();
            let tick = cache.tick();
            let Some(entry) = cache.entries.get_mut(&key) else {
                continue;
            };
            entry.last_used = tick;

            if entry.load_error.is_some() {
                if entry.load_error.as_deref() == Some("missing") {
                    continue;
                }
                return ResolvedMarkdownImage::Unavailable;
            }

            let dims = entry.dims;
            let byte_len = entry.byte_len;
            let format = entry.format;
            let hash = entry.hash;
            let kitty_renderable = entry.bytes.is_some()
                && ((format.is_some_and(crate::kitty::ImageFormat::is_raster)
                    && cfg!(feature = "kitty-images"))
                    || (format == Some(crate::kitty::ImageFormat::Svg)
                        && crate::kitty::svg_preview_compiled()));
            let mut placement = None;

            if allow_kitty
                && self.kitty.is_supported()
                && max_cols > 0
                && max_rows > 0
                && let Some(bytes) = entry.bytes.as_deref()
            {
                if format.is_some_and(crate::kitty::ImageFormat::is_raster)
                    && cfg!(feature = "kitty-images")
                    && let Some(hash) = hash
                {
                    if let Ok(p) = self
                        .kitty
                        .prepare_image_hashed(bytes, hash, dims, max_cols, max_rows)
                    {
                        placement = p;
                    }
                } else if format == Some(crate::kitty::ImageFormat::Svg)
                    && crate::kitty::svg_preview_compiled()
                {
                    let target_max_px = (
                        u32::from(max_cols) * u32::from(cell_px.width_px.max(1)),
                        u32::from(max_rows) * u32::from(cell_px.height_px.max(1)),
                    );
                    if let Ok((prepared, png_hash)) = Self::ensure_svg_side_rasterized(
                        &mut entry.svg_raster,
                        bytes,
                        target_max_px,
                    ) {
                        let (cols, rows) = crate::kitty::fit_image_cells(
                            prepared.encoded_width,
                            prepared.encoded_height,
                            max_cols,
                            max_rows,
                            cell_px,
                        );
                        placement = self.kitty.prepare_preencoded_png_hashed(
                            &prepared.png_bytes,
                            png_hash,
                            prepared.source_width,
                            prepared.source_height,
                            cols,
                            rows,
                        );
                    }
                }
            }

            return ResolvedMarkdownImage::Loaded {
                rel_path,
                dims: placement
                    .map(|p| (p.source_width, p.source_height))
                    .or(dims),
                byte_len,
                kitty_renderable,
                placement,
            };
        }

        ResolvedMarkdownImage::Unavailable
    }

    pub(crate) fn prepare_markdown_svg_fence(
        &self,
        svg_source: &str,
        max_cols: u16,
        max_rows: u16,
    ) -> Option<crate::kitty::PreparedPlacement> {
        if !crate::kitty::svg_preview_compiled()
            || !self.kitty.is_supported()
            || max_cols == 0
            || max_rows == 0
        {
            return None;
        }
        let cell_px = self.kitty.cell_pixel_size();
        let target_max_px = (
            u32::from(max_cols) * u32::from(cell_px.width_px.max(1)),
            u32::from(max_rows) * u32::from(cell_px.height_px.max(1)),
        );
        let key = (crate::kitty::hash_bytes(svg_source.as_bytes()), target_max_px);

        let mut cache = self.markdown_image_cache.borrow_mut();
        let tick = cache.tick();
        if let std::collections::hash_map::Entry::Vacant(slot) = cache.svg_fences.entry(key) {
            let res = crate::kitty::rasterize_svg_to_png(svg_source.as_bytes(), target_max_px)
                .map(|p| {
                    let hash = crate::kitty::hash_bytes(&p.png_bytes);
                    (p, hash)
                })
                .map_err(|e| e.to_string());
            slot.insert((res, tick));
            cache.evict_svg_fences_if_needed(key);
        }
        let (res, ts) = cache.svg_fences.get_mut(&key)?;
        *ts = tick;
        let (prepared, png_hash) = res.as_ref().ok()?;

        let (cols, rows) = crate::kitty::fit_image_cells(
            prepared.encoded_width,
            prepared.encoded_height,
            max_cols,
            max_rows,
            cell_px,
        );
        self.kitty.prepare_preencoded_png_hashed(
            &prepared.png_bytes,
            *png_hash,
            prepared.source_width,
            prepared.source_height,
            cols,
            rows,
        )
    }

    pub(crate) fn mermaid_generation(&self) -> u64 {
        self.markdown_image_cache.borrow().mermaid_generation
    }

    pub(crate) fn lookup_or_enqueue_mermaid(
        &self,
        mermaid_source: &str,
        max_cols: u16,
        max_rows: u16,
        stage_now: bool,
    ) -> MermaidRenderState {
        if !crate::kitty::svg_preview_compiled()
            || !self.kitty.is_supported()
            || self.theme.uses_no_color()
            || max_cols == 0
            || max_rows == 0
            || mermaid_source.trim().is_empty()
        {
            return MermaidRenderState::Unavailable;
        }
        let cell_px = self.kitty.cell_pixel_size();
        let target_max_px = (
            u32::from(max_cols) * u32::from(cell_px.width_px.max(1)),
            u32::from(max_rows) * u32::from(cell_px.height_px.max(1)),
        );
        let mermaid_theme = crate::mermaid::MermaidTheme::from_theme(&self.theme);
        let theme_hash = mermaid_theme.cache_hash();
        let content_hash = crate::kitty::hash_bytes(mermaid_source.as_bytes());
        let key = (content_hash, theme_hash, target_max_px);

        let mut cache = self.markdown_image_cache.borrow_mut();
        let tick = cache.tick();
        if let Some((state, ts)) = cache.mermaid_diagrams.get_mut(&key) {
            *ts = tick;
            return match state {
                MermaidCacheState::Pending => MermaidRenderState::Pending,
                MermaidCacheState::Ready(Ok((prepared, png_hash))) => {
                    let (cols, rows) = crate::kitty::fit_image_cells(
                        prepared.encoded_width,
                        prepared.encoded_height,
                        max_cols,
                        max_rows,
                        cell_px,
                    );
                    let placement = if stage_now {
                        self.kitty.prepare_preencoded_png_hashed(
                            &prepared.png_bytes,
                            *png_hash,
                            prepared.source_width,
                            prepared.source_height,
                            cols,
                            rows,
                        )
                    } else {
                        None
                    };
                    MermaidRenderState::Ready {
                        width: prepared.source_width,
                        height: prepared.source_height,
                        rows: rows.max(1),
                        placement,
                    }
                }
                MermaidCacheState::Ready(Err(_)) => MermaidRenderState::Unavailable,
            };
        }

        if !self.graphics.borrow().is_enabled() {
            return MermaidRenderState::Unavailable;
        }

        cache
            .mermaid_diagrams
            .insert(key, (MermaidCacheState::Pending, tick));
        cache.evict_mermaid_if_needed(key);
        drop(cache);

        let id = graphics_worker::GraphicsJobId::MermaidDiagram {
            content_hash,
            theme_hash,
            target_max_px,
        };
        self.graphics.borrow_mut().enqueue(
            id.clone(),
            graphics_worker::GraphicsRequest::MermaidDiagram {
                id,
                content_hash,
                theme_hash,
                target_max_px,
                source: mermaid_source.to_string(),
                theme: mermaid_theme,
                custom_command: self.mermaid_command.clone(),
            },
        );
        MermaidRenderState::Pending
    }

    pub(crate) fn prepare_markdown_mermaid_fence(
        &self,
        mermaid_source: &str,
        max_cols: u16,
        max_rows: u16,
    ) -> Option<crate::kitty::PreparedPlacement> {
        match self.lookup_or_enqueue_mermaid(mermaid_source, max_cols, max_rows, true) {
            MermaidRenderState::Ready { placement, .. } => placement,
            _ => None,
        }
    }

    pub(super) fn svg_preview_thread_rows(&self) -> Vec<DiffRow> {
        let mut rows = vec![DiffRow::EmptyNotice(String::new())];
        let Some(file) = self.active_file() else {
            return rows;
        };
        for thread in self.inline_threads_for(file, None) {
            push_thread_rows(&self.inline_threads, &mut rows, thread);
        }
        rows
    }

    pub fn set_image_diff_mode(&mut self, mode: ImageDiffViewMode) {
        if let Some(meta) = self.active_binary_image_meta() {
            let next = if meta.has_both() {
                mode
            } else {
                meta.effective_mode(mode)
            };
            if self.image_diff_mode != next {
                self.image_diff_mode = next;
                self.image_viewport.reset();
            }
        }
    }

    pub fn cycle_image_diff_mode(&mut self) -> bool {
        let Some(meta) = self.active_binary_image_meta() else {
            return false;
        };
        if meta.has_both() {
            self.image_diff_mode = self.image_diff_mode.next();
            self.image_viewport.reset();
        } else {
            self.show_status(
                "Single image version; Compare and Pixel Diff require both Before and After."
                    .into(),
            );
        }
        true
    }

    fn handle_image_viewport_key(&mut self, key: KeyEvent) -> bool {
        let no_cmd = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
        if no_cmd {
            match key.code {
                KeyCode::Char('+' | '=') => {
                    self.image_viewport.zoom_in();
                    return true;
                }
                KeyCode::Char('-') => {
                    self.image_viewport.zoom_out();
                    return true;
                }
                KeyCode::Char('0') => {
                    self.image_viewport.reset();
                    return true;
                }
                _ => {}
            }
        }
        if self.image_viewport.is_zoomed()
            && key.modifiers.contains(KeyModifiers::ALT)
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
        {
            let step = self.image_viewport.pan_step();
            match key.code {
                KeyCode::Left | KeyCode::Char('b' | 'B') => {
                    self.image_viewport.pan(-step, 0.0);
                    return true;
                }
                KeyCode::Right | KeyCode::Char('f' | 'F') => {
                    self.image_viewport.pan(step, 0.0);
                    return true;
                }
                KeyCode::Up => {
                    self.image_viewport.pan(0.0, -step);
                    return true;
                }
                KeyCode::Down => {
                    self.image_viewport.pan(0.0, step);
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    fn handle_image_viewport_scroll(&mut self, modifiers: KeyModifiers, up: bool) -> bool {
        if self.preview.is_some() || self.active_binary_image_meta().is_none() {
            return false;
        }
        if modifiers.contains(KeyModifiers::ALT) {
            if up {
                self.image_viewport.zoom_in();
            } else {
                self.image_viewport.zoom_out();
            }
            return true;
        }
        if self.image_viewport.is_zoomed() {
            let step = self.image_viewport.pan_step();
            let dir = if up { -step } else { step };
            if modifiers.contains(KeyModifiers::SHIFT) {
                self.image_viewport.pan(dir, 0.0);
            } else {
                self.image_viewport.pan(0.0, dir);
            }
            return true;
        }
        false
    }

    fn outer_scope_descriptor(&self) -> String {
        match self.state.scope {
            DiffScope::Uncommitted => "uncommitted".to_string(),
            DiffScope::Branch => {
                let base = self
                    .state
                    .base_ref
                    .as_deref()
                    .or(self.repo.default_branch.as_deref())
                    .unwrap_or("HEAD");
                format!("branch vs {base}")
            }
            DiffScope::Commit => format!("commit {}", self.short_commit_ref()),
            DiffScope::LastCommit => "last commit".to_string(),
            DiffScope::LastTurn => "last turn".to_string(),
            DiffScope::Interdiff => format!("round {} interdiff", self.state.round),
            DiffScope::PullRequest => self
                .state
                .pr_scope
                .as_ref()
                .map(|pr| format!("PR #{}", pr.number))
                .unwrap_or_else(|| "pull request".to_string()),
        }
    }

    fn repo_basename(&self) -> &str {
        Path::new(&self.state.repo_root)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("repo")
    }

    pub fn build_outer_tab_title(&self) -> String {
        format!(
            "Review: {} ({})",
            self.repo_basename(),
            self.outer_scope_descriptor()
        )
    }

    pub fn build_outer_panel_title(&self) -> String {
        let base = self.build_outer_tab_title();
        if let Some(file_base) = self
            .active_file()
            .and_then(|f| Path::new(&f.path).file_name().and_then(|n| n.to_str()))
            .filter(|s| !s.is_empty())
        {
            format!("{base} · {file_base}")
        } else {
            base
        }
    }

    pub fn pending_send_count(&self) -> usize {
        self.state
            .threads
            .iter()
            .filter(|t| t.status.is_pending_send())
            .count()
    }

    pub fn queued_thread_count(&self) -> usize {
        self.state
            .threads
            .iter()
            .filter(|t| t.status == ThreadStatus::Queued)
            .count()
    }

    pub fn clear_selection(&mut self) {
        self.selection_anchor = None;
        self.gutter_dragging = false;
        self.gutter_drag_start = None;
    }

    pub fn active_selection_range(&self) -> Option<(usize, usize)> {
        let anchor = self.selection_anchor?;
        if self.focus != Focus::Main {
            return None;
        }
        let cursor = match self.view_mode {
            ViewMode::SymbolTree => self.symbol_row_cursor,
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => self.diff_cursor,
        };
        Some((anchor.min(cursor), anchor.max(cursor)))
    }

    pub fn selected_line_span(&self) -> Option<(u32, u32)> {
        let (lo, hi) = self.active_selection_range()?;
        if let Some(hunk) = self.whole_file_hunk() {
            let end = hi.min(hunk.lines.len());
            return (lo.max(1) <= end).then_some((lo.max(1) as u32, end as u32));
        }
        let mut min_ln: Option<u32> = None;
        let mut max_ln: Option<u32> = None;
        let mut push_ln = |ln: u32| {
            min_ln = Some(min_ln.map_or(ln, |m| m.min(ln)));
            max_ln = Some(max_ln.map_or(ln, |m| m.max(ln)));
        };

        match self.view_mode {
            ViewMode::SymbolTree => {
                let rows = self.symbol_tree_rows();
                for row in rows.iter().skip(lo).take(hi.saturating_sub(lo) + 1) {
                    if let SymbolTreeRow::CodeLine {
                        old_line, new_line, ..
                    } = row
                        && let Some(ln) = (*new_line).or(*old_line)
                    {
                        push_ln(ln);
                    }
                }
            }
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
                    let rows = self.split_diff_rows();
                    for row in rows.iter().skip(lo).take(hi.saturating_sub(lo) + 1) {
                        if let SplitRow::Pair { left, right } = row
                            && let Some(ln) = right
                                .as_ref()
                                .and_then(|s| s.line_no)
                                .or_else(|| left.as_ref().and_then(|s| s.line_no))
                        {
                            push_ln(ln);
                        }
                    }
                } else {
                    let rows = self.diff_rows();
                    for row in rows.iter().skip(lo).take(hi.saturating_sub(lo) + 1) {
                        if let DiffRow::Line {
                            old_line, new_line, ..
                        } = row
                            && let Some(ln) = (*new_line).or(*old_line)
                        {
                            push_ln(ln);
                        }
                    }
                }
            }
        }

        Some((min_ln?, max_ln?))
    }

    pub fn has_focus_items(&self) -> bool {
        self.state.brief.as_ref().is_some_and(|b| {
            !b.steps.is_empty()
                || b.annotations
                    .iter()
                    .any(|a| a.priority == ReviewSalience::Focus)
        })
    }

    pub fn file_salience(&self, file_path: &str) -> Option<(ReviewSalience, &str)> {
        let brief = self.state.brief.as_ref()?;
        if let Some(res) = brief.salience_for(file_path, None) {
            return Some(res);
        }
        if let Some(ann) = brief
            .annotations
            .iter()
            .find(|a| a.file == file_path && a.priority == ReviewSalience::Focus)
        {
            return Some((ReviewSalience::Focus, ann.reason.as_str()));
        }
        None
    }

    pub fn symbol_salience(&self, file_path: &str, sym_id: &str) -> Option<(ReviewSalience, &str)> {
        self.state
            .brief
            .as_ref()
            .and_then(|b| b.salience_for(file_path, Some(sym_id)))
    }

    pub fn active_salience_banner(&self) -> Option<(ReviewSalience, String)> {
        let file = self.active_file()?;
        let sym_id = if matches!(self.view_mode, ViewMode::SymbolTree | ViewMode::SymbolDiff) {
            self.active_symbol().map(|s| s.id.as_str())
        } else {
            None
        };
        let (prio, reason) = self
            .state
            .brief
            .as_ref()
            .and_then(|b| b.salience_for(&file.path, sym_id))
            .or_else(|| self.file_salience(&file.path))?;
        if prio == ReviewSalience::Normal {
            return None;
        }
        let reason_text = if reason.trim().is_empty() {
            match prio {
                ReviewSalience::Focus => "Highlighted for focused review".to_string(),
                ReviewSalience::Low => "Low-salience change".to_string(),
                ReviewSalience::Normal => return None,
            }
        } else {
            reason.trim().to_string()
        };
        Some((prio, reason_text))
    }

    pub fn jump_to_brief_step(&mut self, step_idx: usize) {
        let Some(step) = self
            .state
            .brief
            .as_ref()
            .and_then(|b| b.steps.get(step_idx))
            .cloned()
        else {
            return;
        };
        self.clear_selection();

        self.guidance.step = Some(step_idx);
        let count = self.state.brief.as_ref().map_or(0, |brief| brief.steps.len());
        let group = step.group.as_deref().unwrap_or("Brief step");
        if self.brief_expanded {
            self.brief_scroll = render::step_scroll(self, step_idx);
        }
        self.push_jump_origin();
        if let Some(idx) = self.diffs.iter().position(|d| d.path == step.file) {
            if self.diffs[idx].muted {
                self.show_muted = true;
            }
            self.select_file_by_idx(idx);
            self.sync_rail_to_active_file();
        } else {
            self.open_repo_file(&step.file, None);
        }

        if self.active_file().is_none_or(|file| file.path != step.file) {
            self.show_status(format!("Walkthrough file unavailable: {}", step.file));
            return;
        }
        if let Some(sym_name) = step.symbol.as_deref()
            && let Some(file) = self.active_file()
            && let Some(sym_idx) = file.find_symbol(sym_name)
        {
            let key = format!("{}::{}", file.path, file.symbols[sym_idx].id);
            if file.symbols[sym_idx].change == SymbolChange::Unchanged {
                self.show_unchanged_symbols = true;
            }
            self.symbol_index = sym_idx;
            self.expanded_symbols.insert(key);
            self.view_mode = ViewMode::SymbolTree;
            self.sync_symbol_row_cursor_to_symbol();
        } else if let Some(symbol) = step.symbol {
            self.show_status(format!("Walkthrough symbol unavailable: {}::{symbol}", step.file));
            return;
        }
        self.focus = Focus::Main;
        let mut progress = format!("{group} {}/{count}", step_idx + 1);
        if !self.brief_expanded && self.active_salience_banner().is_none_or(|(_, reason)| reason != step.note) {
            progress.push_str(&format!(" · {}", step.note));
        }
        self.show_status(progress);
    }

    pub(super) fn note_activity(&mut self) {
        let now = Instant::now();
        self.last_activity = now;
        if self.overlay == Overlay::PullRequest {
            self.pr.resume_from_idle(now);
        }
    }

    pub fn on_resize(&mut self, width: u16) {
        self.note_activity();
        self.display.wrap_offset = 0;
        let reflow = self.view_mode != ViewMode::SymbolTree
            && self.effective_diff_layout(self.last_width) != self.effective_diff_layout(width);
        let line = reflow.then(|| self.current_diff_cursor_line()).flatten();
        let header = if reflow && line.is_none() {
            self.header_at_cursor()
        } else {
            None
        };
        if reflow {
            self.clear_selection();
        }
        self.last_width = width;
        if self.raw_mode_active {
            self.refresh_cell_pixel_size();
        }
        if self.kitty.is_supported() {
            self.kitty.invalidate_uploads();
        }
        if self.wraps_code() { self.code_offset = 0; }
        if let Some(line) = line {
            self.position_diff_cursor_at_line(line);
        } else if let Some(idx) = header {
            self.focus_hunk(idx);
        }
        if self.rounds.as_ref().is_some_and(|p| p.has_detail()) {
            self.layout_round_detail(width);
        }
        self.resize_pr(width);
        if !self.is_rail_visible(width) && self.focus == Focus::FileRail {
            self.focus = Focus::Main;
        }
        self.clamp_diff_cursor();
    }

    pub fn toggle_rail(&mut self) {
        let current = self.is_rail_visible(self.last_width);
        let next = !current;
        self.change_rail_visibility(next);
        if !next && self.focus == Focus::FileRail {
            self.focus = Focus::Main;
        }
    }

    pub fn active_file(&self) -> Option<&FileDiff> {
        self.diffs.get(self.active_file_idx).filter(|file| !self.test_hidden(file))
    }

    pub fn active_symbol(&self) -> Option<&SymbolNode> {
        let file = self.active_file()?;
        let idx = if self.view_mode == ViewMode::SymbolTree {
            self.symbol_tree_rows()
                .get(self.symbol_row_cursor)
                .and_then(SymbolTreeRow::sym_idx)
                .unwrap_or(self.symbol_index)
        } else {
            self.symbol_index
        };
        file.symbols.get(idx)
    }

    pub fn is_symbol_expanded(&self, file_path: &str, sym_id: &str) -> bool {
        self.expanded_symbols
            .contains(&format!("{file_path}::{sym_id}"))
    }

    pub fn is_active_symbol_expanded(&self) -> bool {
        let Some(file) = self.active_file() else {
            return false;
        };
        let Some(sym) = self.active_symbol() else {
            return false;
        };
        self.is_symbol_expanded(&file.path, &sym.id)
    }

    pub fn visible_symbol_indices(&self) -> Vec<usize> {
        let Some(file) = self.active_file() else {
            return Vec::new();
        };
        if self.show_unchanged_symbols {
            return (0..file.symbols.len()).collect();
        }
        let changed: Vec<usize> = file
            .symbols
            .iter()
            .enumerate()
            .filter_map(|(i, s)| (s.change != SymbolChange::Unchanged).then_some(i))
            .collect();
        if changed.is_empty() {
            (0..file.symbols.len()).collect()
        } else {
            changed
        }
    }

    pub fn hidden_unchanged_symbol_count(&self) -> usize {
        if self.show_unchanged_symbols {
            return 0;
        }
        let Some(file) = self.active_file() else {
            return 0;
        };
        let changed_count = file
            .symbols
            .iter()
            .filter(|s| s.change != SymbolChange::Unchanged)
            .count();
        if changed_count == 0 {
            0
        } else {
            file.symbols.len().saturating_sub(changed_count)
        }
    }

    fn hash_file_threads(&self, path: &str, h: &mut DefaultHasher) {
        self.inline_threads.hash_into(h);
        for t in &self.state.threads {
            if t.anchor.file == path {
                t.id.hash(h);
                std::mem::discriminant(&t.status).hash(h);
                std::mem::discriminant(&t.intent).hash(h);
                std::mem::discriminant(&t.anchor.kind).hash(h);
                t.anchor.hunk_hash.hash(h);
                t.anchor.symbol_path.hash(h);
                t.anchor.start_line.hash(h);
                t.anchor.end_line.hash(h);
                t.body.hash(h);
                t.suggestion.hash(h);
                t.drift.map(|d| std::mem::discriminant(&d)).hash(h);
                t.replies.len().hash(h);
                for r in &t.replies {
                    r.created_at.hash(h);
                    r.body.hash(h);
                }
            }
        }
    }

    fn symbol_tree_fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.active_file_idx.hash(&mut h);
        self.show_unchanged_symbols.hash(&mut h);
        if let Some(file) = self.active_file() {
            file.path.hash(&mut h);
            std::mem::discriminant(&file.status).hash(&mut h);
            file.file_sha.hash(&mut h);
            file.hunks.len().hash(&mut h);
            for hunk in &file.hunks {
                hunk.hash.hash(&mut h);
                hunk.lines.len().hash(&mut h);
            }
            file.symbols.len().hash(&mut h);
            for sym in &file.symbols {
                sym.id.hash(&mut h);
                sym.start_line.hash(&mut h);
                sym.end_line.hash(&mut h);
                std::mem::discriminant(&sym.change).hash(&mut h);
                sym.added.hash(&mut h);
                sym.deleted.hash(&mut h);
                sym.span_hash.hash(&mut h);
            }
            let prefix = format!("{}::", file.path);
            for key in self.expanded_symbols.range(prefix.clone()..) {
                if !key.starts_with(&prefix) {
                    break;
                }
                key.hash(&mut h);
            }
            self.file_lines_cache
                .get(&file.path)
                .map(|lines| {
                    (
                        lines.len(),
                        lines.first().map(String::len),
                        lines.last().map(String::len),
                    )
                })
                .hash(&mut h);
            self.hash_file_threads(&file.path, &mut h);
        }
        h.finish()
    }

    fn diff_rows_fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.active_file_idx.hash(&mut h);
        std::mem::discriminant(&self.view_mode).hash(&mut h);
        self.symbol_index.hash(&mut h);
        self.expand_all_context.hash(&mut h);
        std::mem::discriminant(&self.state.scope).hash(&mut h);
        self.state.base_ref.hash(&mut h);
        self.state.commit_ref.hash(&mut h);
        if let Some(file) = self.active_file() {
            file.path.hash(&mut h);
            std::mem::discriminant(&file.status).hash(&mut h);
            file.binary.hash(&mut h);
            file.file_sha.hash(&mut h);
            file.hunks.len().hash(&mut h);
            for hunk in &file.hunks {
                hunk.hash.hash(&mut h);
                hunk.old_start.hash(&mut h);
                hunk.old_count.hash(&mut h);
                hunk.new_start.hash(&mut h);
                hunk.new_count.hash(&mut h);
                hunk.lines.len().hash(&mut h);
            }
            if self.view_mode == ViewMode::SymbolDiff
                && let Some(sym) = file.symbols.get(self.symbol_index)
            {
                sym.id.hash(&mut h);
                sym.start_line.hash(&mut h);
                sym.end_line.hash(&mut h);
                std::mem::discriminant(&sym.change).hash(&mut h);
                sym.span_hash.hash(&mut h);
            }
            if let Some(folded) = self.folded_hunks.get(&file.path) {
                folded.len().hash(&mut h);
                for f in folded {
                    f.hash(&mut h);
                }
            }
            let gap_prefix = format!("{}::", file.path);
            for (k, v) in self.expanded_gaps.range(gap_prefix.clone()..) {
                if !k.starts_with(&gap_prefix) {
                    break;
                }
                k.hash(&mut h);
                v.hash(&mut h);
            }
            self.file_lines_cache
                .get(&file.path)
                .map(|lines| {
                    (
                        lines.len(),
                        lines.first().map(String::len),
                        lines.last().map(String::len),
                    )
                })
                .hash(&mut h);
            self.hash_file_threads(&file.path, &mut h);
        }
        h.finish()
    }

    fn rail_entries_fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.diffs.len().hash(&mut h);
        for d in &self.diffs {
            d.path.hash(&mut h);
            std::mem::discriminant(&d.status).hash(&mut h);
            d.added.hash(&mut h);
            d.deleted.hash(&mut h);
            d.muted.hash(&mut h);
            d.file_sha.hash(&mut h);
            d.symbols.len().hash(&mut h);
        }
        self.show_muted.hash(&mut h);
        self.focus_only.hash(&mut h);
        self.nav.hash_into(&mut h);
        self.collapsed_folders.len().hash(&mut h);
        for k in &self.collapsed_folders {
            k.hash(&mut h);
        }
        self.transient_paths.len().hash(&mut h);
        let mut txor = 0u64;
        for p in &self.transient_paths {
            let mut item = DefaultHasher::new();
            p.hash(&mut item);
            txor ^= item.finish();
        }
        txor.hash(&mut h);
        self.state.reviewed_hashes.len().hash(&mut h);
        for (k, v) in &self.state.reviewed_hashes {
            k.hash(&mut h);
            v.hash(&mut h);
        }
        self.state.threads.len().hash(&mut h);
        for t in &self.state.threads {
            t.anchor.file.hash(&mut h);
            std::mem::discriminant(&t.status).hash(&mut h);
        }
        if let Some(brief) = &self.state.brief {
            brief.annotations.len().hash(&mut h);
            for ann in &brief.annotations {
                ann.file.hash(&mut h);
                std::mem::discriminant(&ann.priority).hash(&mut h);
            }
            for step in &brief.steps {
                step.file.hash(&mut h);
            }
        }
        h.finish()
    }

    pub fn symbol_tree_rows(&self) -> Rc<[SymbolTreeRow]> {
        let fp = self.symbol_tree_fingerprint();
        {
            let cache = self.derived_cache.borrow();
            if cache.symbol_fp == Some(fp) {
                return Rc::clone(&cache.symbol_rows);
            }
        }
        let rows: Rc<[SymbolTreeRow]> = self.build_symbol_tree_rows().into();
        let mut cache = self.derived_cache.borrow_mut();
        cache.symbol_fp = Some(fp);
        cache.symbol_rows = Rc::clone(&rows);
        rows
    }

    fn build_symbol_tree_rows(&self) -> Vec<SymbolTreeRow> {
        let Some(file) = self.active_file() else {
            return Vec::new();
        };
        if file.symbols.is_empty() {
            return Vec::new();
        }

        let visible_indices = self.visible_symbol_indices();
        let hidden_count = self.hidden_unchanged_symbol_count();
        let cached_lines = self.file_lines_cache.get(&file.path).map(Vec::as_slice);
        let mut rows = Vec::new();

        for sym_idx in visible_indices {
            let sym = &file.symbols[sym_idx];
            let expanded = self.is_symbol_expanded(&file.path, &sym.id);
            rows.push(SymbolTreeRow::SymbolHeader { sym_idx, expanded });

            if expanded {
                let code_lines = build_expanded_symbol_lines(&self.aligned_blocks, file, sym, cached_lines);
                let sym_threads = self.inline_threads_for(file, Some(sym));
                let mut placed_threads: Vec<&str> = Vec::new();
                let new_lines_present: BTreeSet<u32> =
                    code_lines.iter().filter_map(|cl| cl.new_line).collect();

                for cl in code_lines {
                    let match_ln = match cl.new_line {
                        _ if sym.is_removed() => cl.old_line,
                        Some(n) => Some(n),
                        None => cl.old_line.filter(|o| !new_lines_present.contains(o)),
                    };
                    rows.push(SymbolTreeRow::CodeLine {
                        sym_idx,
                        kind: cl.kind,
                        old_line: cl.old_line,
                        new_line: cl.new_line,
                        text: cl.text,
                        hunk_hash: cl.hunk_hash,
                        emphasis: cl.emphasis,
                    });
                    if let Some(ln) = match_ln {
                        for thread in &sym_threads {
                            if !placed_threads.contains(&thread.id.as_str())
                                && thread.anchor.kind == AnchorKind::Lines
                            && thread.anchor.end_line == ln
                            {
                                placed_threads.push(thread.id.as_str());
                                push_symbol_thread_rows(&self.inline_threads, &mut rows, sym_idx, thread);
                            }
                        }
                    }
                }

                for thread in &sym_threads {
                    if !placed_threads.contains(&thread.id.as_str()) {
                        placed_threads.push(thread.id.as_str());
                        push_symbol_thread_rows(&self.inline_threads, &mut rows, sym_idx, thread);
                    }
                }
            }
        }

        if hidden_count > 0 {
            rows.push(SymbolTreeRow::UnchangedToggle {
                hidden_count,
                showing_all: false,
            });
        } else if self.show_unchanged_symbols
            && file
                .symbols
                .iter()
                .any(|s| s.change == SymbolChange::Unchanged)
            && file
                .symbols
                .iter()
                .any(|s| s.change != SymbolChange::Unchanged)
        {
            rows.push(SymbolTreeRow::UnchangedToggle {
                hidden_count: 0,
                showing_all: true,
            });
        }

        rows
    }

    pub fn preview_diff_rows_for_active_symbol(&self) -> Vec<DiffRow> {
        let Some(file) = self.active_file() else {
            return Vec::new();
        };
        let Some(sym) = self.active_symbol() else {
            return Vec::new();
        };
        self.build_diff_rows_for(file, Some(sym), true)
    }

    pub fn rail_entries(&self) -> Rc<[RailEntry]> {
        self.cached_rail_entries_and_width().0
    }

    pub(super) fn cached_rail_entries_and_width(&self) -> (Rc<[RailEntry]>, u16) {
        let fp = self.rail_entries_fingerprint();
        {
            let cache = self.derived_cache.borrow();
            if cache.rail_fp == Some(fp) {
                return (Rc::clone(&cache.rail_entries), cache.rail_natural_width);
            }
        }
        let built = self.build_rail_entries(false);
        let natural = self.natural_rail_width_for_entries(&built);
        let entries: Rc<[RailEntry]> = built.into();
        let mut cache = self.derived_cache.borrow_mut();
        cache.rail_fp = Some(fp);
        cache.rail_entries = Rc::clone(&entries);
        cache.rail_natural_width = natural;
        (entries, natural)
    }

    pub(super) fn has_multiple_visible_files(&self) -> bool {
        let mut count = 0usize;
        for diff in &self.diffs {
            if !self.passes_filters(diff) {
                continue;
            }
            if diff.muted && !self.show_muted {
                continue;
            }
            count += 1;
            if count >= 2 {
                return true;
            }
        }
        false
    }

    pub(super) fn natural_rail_width_for_entries(&self, entries: &[RailEntry]) -> u16 {
        let mut count_w = 4;
        let mut icon_w = 0;
        for entry in entries {
            if let RailEntry::File { file_idx, .. } = entry {
                let file = &self.diffs[*file_idx];
                count_w = count_w.max(render::counts_width(file.added, file.deleted));
                if self.state.threads.iter().any(|t| {
                    t.anchor.file == file.path && t.status != ThreadStatus::Resolved
                }) {
                    icon_w = 3;
                }
            }
        }
        // Margin, mark and a space before the name, then the divider after the last column.
        let widest = entries.iter().filter_map(|entry| match entry {
            RailEntry::File { depth, name, .. } => {
                Some(rail_indent(entries, *depth) + name.width() + 1 + icon_w + 2 * count_w)
            }
            RailEntry::Folder { label, depth, .. } => {
                Some(rail_indent(entries, *depth) + label.width())
            }
            // It has no mark before it, and one blank cell after it.
            RailEntry::MutedHeader(count) => {
                Some(render::muted_label(*count, false).width().saturating_sub(3))
            }
            RailEntry::Gap => None,
        });
        widest.max().map_or(0, |w| (w + 6).min(u16::MAX as usize) as u16)
    }

    pub(super) fn refresh_natural_rail_width(&self) {
        let w = if let Some(tree) = &self.browse.tree {
            tree.natural_width()
        } else {
            self.cached_rail_entries_and_width().1
        };
        self.display.set_natural_width(w);
    }

    /// Files where the brief says to start, in its order, then the rest, then what it says to skim.
    fn rail_groups(&self, files: &[usize]) -> Option<[Vec<usize>; 3]> {
        let brief = self.state.brief.as_ref()?;
        let mut groups = [Vec::new(), Vec::new(), Vec::new()];
        for &idx in files {
            let salience = self.file_salience(&self.diffs[idx].path).map(|(p, _)| p);
            groups[match salience {
                Some(ReviewSalience::Focus) => 0,
                Some(ReviewSalience::Low) => 2,
                _ => 1,
            }]
            .push(idx);
        }
        let step = |idx: &usize| {
            let path = &self.diffs[*idx].path;
            brief.steps.iter().position(|s| s.file == *path).unwrap_or(usize::MAX)
        };
        groups[0].sort_by_key(step);
        (!groups[0].is_empty() || !groups[2].is_empty()).then_some(groups)
    }

    fn build_rail_entries(&self, include_hidden: bool) -> Vec<RailEntry> {
        let (muted, files): (Vec<usize>, Vec<usize>) = (0..self.diffs.len())
            .filter(|&idx| include_hidden || self.passes_filters(&self.diffs[idx]))
            .partition(|&idx| self.diffs[idx].muted);

        let mut entries = Vec::new();
        if let Some(groups) = self.rail_groups(&files) {
            for ((key, label), files) in RAIL_GROUPS.into_iter().zip(groups) {
                if files.is_empty() {
                    continue;
                }
                if !entries.is_empty() {
                    entries.push(RailEntry::Gap);
                }
                let collapsed = self.collapsed_folders.contains(key);
                let sum = |count: fn(&FileDiff) -> usize| {
                    files.iter().map(|&idx| count(&self.diffs[idx])).sum()
                };
                entries.push(RailEntry::Folder {
                    key: key.into(),
                    label: label.into(),
                    depth: 0,
                    collapsed,
                    added: sum(|f| f.added),
                    deleted: sum(|f| f.deleted),
                    reviewed_count: files
                        .iter()
                        .filter(|&&idx| self.is_file_reviewed(&self.diffs[idx]))
                        .count(),
                    total_count: files.len(),
                });
                if include_hidden || !collapsed {
                    entries.extend(files.into_iter().map(|idx| {
                        let path = &self.diffs[idx].path;
                        let parent = path.rmatch_indices('/').nth(1).map_or(0, |(i, _)| i + 1);
                        RailEntry::File { file_idx: idx, depth: 1, name: path[parent..].into() }
                    }));
                }
            }
        } else {
            let mut root = DirNode::default();
            for idx in files {
                let mut cur = &mut root;
                let mut parts = self.diffs[idx].path.split('/').peekable();
                while let Some(part) = parts.next() {
                    if parts.peek().is_some() {
                        cur = cur.subdirs.entry(part.to_string()).or_default();
                    } else {
                        cur.files.push((idx, part.to_string()));
                    }
                }
            }
            self.emit_dir_children(&root, "", 0, include_hidden, &mut entries);
        }

        if !muted.is_empty() {
            if !entries.is_empty() {
                entries.push(RailEntry::Gap);
            }
            entries.push(RailEntry::MutedHeader(muted.len()));
            if include_hidden || self.show_muted {
                entries.extend(muted.into_iter().map(|idx| RailEntry::File {
                    file_idx: idx,
                    depth: 1,
                    name: self.diffs[idx].path.clone(),
                }));
            }
        }

        entries
    }

    /// Keeps the rail cursor on a row after rows came or went.
    pub(super) fn clamp_rail_index(&mut self) {
        let entries = self.rail_entries();
        self.rail_index = self.rail_index.min(entries.len().saturating_sub(1));
        if matches!(entries.get(self.rail_index), Some(RailEntry::Gap)) {
            self.rail_index += 1;
        }
    }

    fn emit_dir_children(
        &self,
        node: &DirNode,
        prefix: &str,
        depth: usize,
        include_hidden: bool,
        out: &mut Vec<RailEntry>,
    ) -> (usize, usize, usize, usize) {
        let (mut total_added, mut total_deleted, mut total_reviewed, mut total_files) =
            (0usize, 0usize, 0usize, 0usize);
        for (dir_name, child) in &node.subdirs {
            let mut label = dir_name.clone();
            let mut key = if prefix.is_empty() {
                dir_name.clone()
            } else {
                format!("{prefix}/{dir_name}")
            };
            let mut cur = child;

            // Compact single-child directory chains (e.g. `src/tui/` as one folder row).
            while cur.files.is_empty() && cur.subdirs.len() == 1 {
                if let Some((next_name, next_node)) = cur.subdirs.iter().next() {
                    label = format!("{label}/{next_name}");
                    key = format!("{key}/{next_name}");
                    cur = next_node;
                } else {
                    break;
                }
            }

            let collapsed = self.collapsed_folders.contains(&key);
            let folder_idx = out.len();
            out.push(RailEntry::Folder {
                key: key.clone(),
                label: format!("{label}/"),
                depth,
                collapsed,
                added: 0,
                deleted: 0,
                reviewed_count: 0,
                total_count: 0,
            });

            let (a, d, r, t) = if include_hidden || !collapsed {
                self.emit_dir_children(cur, &key, depth + 1, include_hidden, out)
            } else {
                self.aggregate_dir_stats(cur)
            };
            if let RailEntry::Folder {
                added,
                deleted,
                reviewed_count,
                total_count,
                ..
            } = &mut out[folder_idx]
            {
                *added = a;
                *deleted = d;
                *reviewed_count = r;
                *total_count = t;
            }
            total_added += a;
            total_deleted += d;
            total_reviewed += r;
            total_files += t;
        }

        for (file_idx, name) in &node.files {
            if let Some(file) = self.diffs.get(*file_idx) {
                total_added += file.added;
                total_deleted += file.deleted;
                total_files += 1;
                if self.is_file_reviewed(file) {
                    total_reviewed += 1;
                }
            }
            out.push(RailEntry::File {
                file_idx: *file_idx,
                depth,
                name: name.clone(),
            });
        }
        (total_added, total_deleted, total_reviewed, total_files)
    }

    fn aggregate_dir_stats(&self, node: &DirNode) -> (usize, usize, usize, usize) {
        let mut added = 0usize;
        let mut deleted = 0usize;
        let mut reviewed = 0usize;
        let mut total = 0usize;
        for (idx, _) in &node.files {
            if let Some(file) = self.diffs.get(*idx) {
                added += file.added;
                deleted += file.deleted;
                total += 1;
                if self.is_file_reviewed(file) {
                    reviewed += 1;
                }
            }
        }
        for child in node.subdirs.values() {
            let (a, d, r, t) = self.aggregate_dir_stats(child);
            added += a;
            deleted += d;
            reviewed += r;
            total += t;
        }
        (added, deleted, reviewed, total)
    }

    fn uncollapse_ancestors_of_file(&mut self, path: &str) {
        let mut to_remove = Vec::new();
        let group = self
            .collapsed_folders
            .iter()
            .any(|key| key.starts_with('/'))
            .then(|| {
                let entries = self.build_rail_entries(true);
                let file = entries.iter().position(|e| {
                    matches!(e, RailEntry::File { file_idx, .. } if self.diffs[*file_idx].path == path)
                })?;
                entries[..file]
                    .iter()
                    .rev()
                    .take_while(|e| !matches!(e, RailEntry::MutedHeader { .. }))
                    .find_map(|e| match e {
                        RailEntry::Folder { key, .. } => Some(key.clone()),
                        _ => None,
                    })
            })
            .flatten();
        for key in &self.collapsed_folders {
            let prefix = format!("{key}/");
            if path.starts_with(&prefix) || (key.starts_with('/') && group.as_ref() == Some(key)) {
                to_remove.push(key.clone());
            }
        }
        for k in to_remove {
            self.collapsed_folders.remove(&k);
        }
    }

    fn sync_rail_to_active_file(&mut self) {
        if let Some(path) = self.active_file().map(|f| f.path.clone()) {
            self.uncollapse_ancestors_of_file(&path);
        }
        let entries = self.rail_entries();
        if let Some(pos) = entries
            .iter()
            .position(|e| matches!(e, RailEntry::File { file_idx, .. } if *file_idx == self.active_file_idx))
        {
            self.rail_index = pos;
        } else {
            self.rail_index = 0;
        }
    }

    fn select_first_changed_symbol(&mut self) {
        if let Some(file) = self.active_file() {
            if let Some(pos) = file
                .symbols
                .iter()
                .position(|s| s.change != SymbolChange::Unchanged)
            {
                self.symbol_index = pos;
            } else {
                self.symbol_index = 0;
            }
        } else {
            self.symbol_index = 0;
        }
        self.sync_symbol_row_cursor_to_symbol();
    }

    fn sync_symbol_row_cursor_to_symbol(&mut self) {
        let rows = self.symbol_tree_rows();
        if let Some(pos) = rows.iter().position(|r| {
            matches!(r, SymbolTreeRow::SymbolHeader { sym_idx, .. } if *sym_idx == self.symbol_index)
        }) {
            self.symbol_row_cursor = pos;
        } else {
            self.symbol_row_cursor = 0;
            if let Some(sym_idx) = rows.first().and_then(SymbolTreeRow::sym_idx) {
                self.symbol_index = sym_idx;
            }
        }
    }

    fn set_symbol_row_cursor(&mut self, row_idx: usize) {
        let rows = self.symbol_tree_rows();
        if rows.is_empty() {
            self.symbol_row_cursor = 0;
            return;
        }
        self.symbol_row_cursor = row_idx.min(rows.len() - 1);
        if let Some(sym_idx) = rows[self.symbol_row_cursor].sym_idx() {
            self.symbol_index = sym_idx;
        }
    }

    pub fn threads_for_file(&self, path: &str) -> Vec<&ReviewThread> {
        self.state
            .threads
            .iter()
            .filter(|t| t.anchor.file == path)
            .collect()
    }

    pub fn threads_for_symbol(&self, file: &FileDiff, sym: &SymbolNode) -> Vec<&ReviewThread> {
        let has_removed =
            file.status != FileStatus::Deleted && file.symbols.iter().any(SymbolNode::is_removed);
        // Old and new line numbers only compare with their own side.
        let same_side = |t: &ReviewThread| {
            file.status == FileStatus::Deleted
                || sym.is_removed()
                    == (has_removed
                        && t.anchor.symbol_path.as_ref().is_some_and(|id| {
                            file.symbols.iter().any(|s| s.is_removed() && s.id == *id)
                        }))
        };
        self.state
            .threads
            .iter()
            .filter(|t| {
                t.anchor.file == file.path
                    && (t.anchor.symbol_path.as_deref() == Some(sym.id.as_str())
                        || (t.anchor.start_line >= sym.start_line
                            && t.anchor.start_line <= sym.end_line
                            && same_side(t)))
            })
            .collect()
    }

    pub fn review_progress(&self) -> (usize, usize, u8) {
        *self.progress.get_or_init(|| {
            let mut total = 0usize;
            let mut reviewed = 0usize;
            for file in &self.diffs {
                if file.muted || self.transient_paths.contains(&file.path) {
                    continue;
                }
                let mut changed = false;
                for sym in &file.symbols {
                    if sym.change != SymbolChange::Unchanged {
                        changed = true;
                        total += 1;
                        reviewed += usize::from(self.item_reviewed(file, Some(sym)));
                    }
                }
                if !changed {
                    total += 1;
                    reviewed += usize::from(self.item_reviewed(file, None));
                }
            }
            let pct = (reviewed * 100).checked_div(total).unwrap_or(100) as u8;
            (reviewed, total, pct)
        })
    }

    fn item_reviewed(&self, file: &FileDiff, symbol: Option<&SymbolNode>) -> bool {
        if self.state.reviewed_hashes.is_empty() {
            return false;
        }
        let key = review_key(&file.path, symbol.map(|s| s.id.as_str()));
        self.state
            .is_reviewed(&key, symbol.map_or(&file.file_sha, |s| &s.span_hash))
    }

    pub fn is_file_reviewed(&self, file: &FileDiff) -> bool {
        let mut changed = file
            .symbols
            .iter()
            .filter(|s| s.change != SymbolChange::Unchanged)
            .peekable();
        if changed.peek().is_none() {
            self.item_reviewed(file, None)
        } else {
            changed.all(|sym| self.item_reviewed(file, Some(sym)))
        }
    }

    pub fn diff_rows(&self) -> Rc<[DiffRow]> {
        let fp = self.diff_rows_fingerprint();
        {
            let cache = self.derived_cache.borrow();
            if cache.diff_fp == Some(fp) {
                return Rc::clone(&cache.diff_rows);
            }
        }
        let rows: Rc<[DiffRow]> = self.diff_rows_inner(true).into();
        let mut cache = self.derived_cache.borrow_mut();
        cache.diff_fp = Some(fp);
        cache.diff_rows = Rc::clone(&rows);
        rows
    }

    pub(super) fn diff_rows_without_emphasis(&self) -> Vec<DiffRow> {
        self.diff_rows_inner(false)
    }

    fn diff_rows_inner(&self, compute_emphasis: bool) -> Vec<DiffRow> {
        let Some(file) = self.active_file() else {
            return vec![DiffRow::EmptyNotice(format!(
                "No changed files in `{}` scope. Press v for scope menu.",
                self.scope_pill_label()
            ))];
        };

        let symbol_filter = if self.view_mode == ViewMode::SymbolDiff {
            self.active_symbol()
        } else {
            None
        };
        self.build_diff_rows_for(file, symbol_filter, compute_emphasis)
    }

    pub fn split_diff_rows(&self) -> Rc<[SplitRow]> {
        let fp = self.diff_rows_fingerprint();
        {
            let cache = self.derived_cache.borrow();
            if cache.split_fp == Some(fp) {
                return Rc::clone(&cache.split_rows);
            }
        }
        let unified = self.diff_rows_without_emphasis();
        let rows: Rc<[SplitRow]> = build_split_rows(&self.aligned_blocks, &unified).into();
        let mut cache = self.derived_cache.borrow_mut();
        cache.split_fp = Some(fp);
        cache.split_rows = Rc::clone(&rows);
        rows
    }

    // A whole-file addition or deletion has one header followed by one row
    // per line in either layout. Threads and gaps require the normal layout.
    fn whole_file_hunk(&self) -> Option<&DiffHunk> {
        let file = self.active_file()?;
        if self.view_mode != ViewMode::FullFileDiff
            || self.hunk_folded(0)
            || file.binary
            || self
                .state
                .threads
                .iter()
                .any(|t| t.anchor.file == file.path)
        {
            return None;
        }
        let [hunk] = file.hunks.as_slice() else { return None };
        let added = hunk.old_count == 0 && hunk.new_start == 1
            && hunk.new_count as usize == hunk.lines.len()
            && self
                .file_lines_cache
                .get(&file.path)
                .is_none_or(|lines| lines.len() <= hunk.lines.len());
        let deleted = file.status == FileStatus::Deleted
            && hunk.new_count == 0
            && hunk.old_start == 1
            && hunk.old_count as usize == hunk.lines.len();
        (added || deleted).then_some(hunk)
    }

    pub fn active_diff_row_count(&self) -> usize {
        if let Some(hunk) = self.whole_file_hunk() {
            return hunk.lines.len() + 1;
        }
        if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
            self.split_diff_rows().len()
        } else {
            self.diff_rows().len()
        }
    }

    fn clamp_diff_cursor(&mut self) {
        let len = self.active_diff_row_count();
        if len == 0 {
            self.diff_cursor = 0;
        } else if self.diff_cursor >= len {
            self.diff_cursor = len - 1;
        }
    }

    fn build_diff_rows_for(
        &self,
        file: &FileDiff,
        symbol_filter: Option<&SymbolNode>,
        compute_emphasis: bool,
    ) -> Vec<DiffRow> {
        let matching_threads = self.inline_threads_for(file, symbol_filter);
        if file.binary {
            let mut rows = vec![DiffRow::EmptyNotice(format!(
                "Binary file `{}` ({}).",
                file.path,
                file.status.code()
            ))];
            for thread in matching_threads {
                push_thread_rows(&self.inline_threads, &mut rows, thread);
            }
            return rows;
        }

        let cached_lines = if file.status == FileStatus::Deleted {
            None
        } else {
            self.file_lines_cache.get(&file.path).map(Vec::as_slice)
        };

        let mut placed_thread_ids: Vec<&str> = Vec::new();
        let mut rows = Vec::new();

        let mut cursor_new: u32 = 1;
        let mut cursor_old: u32 = 1;
        let mut prev_sym_new_end: Option<u32> = None;
        let mut prev_sym_old_end: Option<u32> = None;

        for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
            if let Some(sym) = symbol_filter
                && !hunk_overlaps_symbol(hunk, sym)
            {
                continue;
            }

            if symbol_filter.is_none() {
                if let Some(file_lines) = cached_lines {
                    let h_new_start = if hunk.new_count == 0 {
                        hunk.new_start.saturating_add(1)
                    } else {
                        hunk.new_start.max(1)
                    };
                    let h_old_start = if hunk.old_count == 0 {
                        hunk.old_start.saturating_add(1)
                    } else {
                        hunk.old_start.max(1)
                    };

                    if h_new_start > cursor_new {
                        let gap_count = (h_new_start - cursor_new) as usize;
                        let gap_id = format!("before-hunk-{hunk_idx}");
                        self.emit_context_gap_or_lines(
                            file,
                            file_lines,
                            &gap_id,
                            cursor_new,
                            cursor_old,
                            gap_count,
                            &matching_threads,
                            &mut placed_thread_ids,
                            &mut rows,
                        );
                    }
                    let _ = h_old_start;
                }
            } else if let (Some(sym), Some(file_lines), Some(prev_new), Some(prev_old)) = (
                symbol_filter,
                cached_lines,
                prev_sym_new_end,
                prev_sym_old_end,
            ) {
                let first_new = hunk
                    .lines
                    .iter()
                    .filter_map(|l| l.new_line)
                    .find(|&n| n >= sym.start_line.saturating_sub(2) && n <= sym.end_line.saturating_add(2));
                if let Some(next_new) = first_new
                    && !sym.is_removed()
                    && next_new > prev_new + 1
                {
                    let gap_count = (next_new - prev_new - 1) as usize;
                    let gap_id = format!("sym-{}-before-hunk-{hunk_idx}", sym.id);
                    self.emit_context_gap_or_lines(
                        file,
                        file_lines,
                        &gap_id,
                        prev_new + 1,
                        prev_old + 1,
                        gap_count,
                        &matching_threads,
                        &mut placed_thread_ids,
                        &mut rows,
                    );
                }
            }

            rows.push(DiffRow::HunkHeader {
                hunk_idx,
                text: hunk.header.clone(),
            });

            for thread in &matching_threads {
                if thread.anchor.kind == AnchorKind::Hunk && thread.anchor.hunk_hash == hunk.hash {
                    placed_thread_ids.push(thread.id.as_str());
                    push_thread_rows(&self.inline_threads, &mut rows, thread);
                }
            }

            if symbol_filter.is_none() {
                cursor_new = if hunk.new_count == 0 {
                    hunk.new_start.saturating_add(1)
                } else {
                    hunk.new_start.saturating_add(hunk.new_count)
                };
                cursor_old = if hunk.old_count == 0 {
                    hunk.old_start.saturating_add(1)
                } else {
                    hunk.old_start.saturating_add(hunk.old_count)
                };
            }

            if self.view_mode != ViewMode::SymbolTree && self.hunk_folded(hunk_idx) {
                // Keep conversations reachable while the patch itself is hidden.
                for thread in &matching_threads {
                    if thread.anchor.kind == AnchorKind::Lines
                        && !placed_thread_ids.contains(&thread.id.as_str())
                        && hunk.lines.iter().any(|line| {
                            line.new_line.or(line.old_line) == Some(thread.anchor.end_line)
                        })
                    {
                        placed_thread_ids.push(thread.id.as_str());
                        push_thread_rows(&self.inline_threads, &mut rows, thread);
                    }
                }
                if symbol_filter.is_some() {
                    prev_sym_new_end = hunk.lines.iter().rev().find_map(|l| l.new_line);
                    prev_sym_old_end = hunk.lines.iter().rev().find_map(|l| l.old_line);
                }
                continue;
            }

            // Compute intra-line emphasis on hunk lines before filtering / interleaving threads.
            let hunk_emphases = compute_emphasis.then(|| {
                line_emphasis(
                    &self.aligned_blocks,
                    hunk.lines.iter().map(|l| (l.kind, l.text.as_str())),
                )
            });
            let hunk_new_lines: BTreeSet<u32> = if matching_threads.is_empty() {
                BTreeSet::new()
            } else {
                hunk.lines.iter().filter_map(|l| l.new_line).collect()
            };

            let mut next_new = hunk_initial_new_line(hunk);
            for (line_idx, line) in hunk.lines.iter().enumerate() {
                let sym_line = symbol_filter.and_then(|sym| {
                    if sym.is_removed() {
                        line.old_line
                    } else {
                        Some(line.new_line.unwrap_or(next_new))
                    }
                });
                if let Some(n) = line.new_line {
                    next_new = n + 1;
                }
                if let Some(sym) = symbol_filter {
                    let margin = 2u32;
                    let lo = sym.start_line.saturating_sub(margin);
                    let hi = sym.end_line.saturating_add(margin);
                    if !sym_line.is_some_and(|n| (lo..=hi).contains(&n)) {
                        continue;
                    }
                    if let Some(n) = line.new_line {
                        prev_sym_new_end = Some(n);
                    }
                    if let Some(o) = line.old_line {
                        prev_sym_old_end = Some(o);
                    }
                }

                let match_ln = match line.new_line {
                    _ if symbol_filter.is_some_and(SymbolNode::is_removed) => line.old_line,
                    Some(n) => Some(n),
                    None => line.old_line.filter(|o| !hunk_new_lines.contains(o)),
                };
                rows.push(DiffRow::Line {
                    hunk_idx: Some(hunk_idx),
                    hunk_hash: hunk.hash.clone(),
                    kind: line.kind,
                    old_line: line.old_line,
                    new_line: line.new_line,
                    text: line.text.clone(),
                    emphasis: hunk_emphases
                        .as_ref()
                        .map_or_else(Vec::new, |e| e[line_idx].clone()),
                });

                if let Some(ln) = match_ln {
                    for thread in &matching_threads {
                        if !placed_thread_ids.contains(&thread.id.as_str())
                            && thread.anchor.kind == AnchorKind::Lines
                            && thread.anchor.end_line == ln
                        {
                            placed_thread_ids.push(thread.id.as_str());
                            push_thread_rows(&self.inline_threads, &mut rows, thread);
                        }
                    }
                }
            }
        }

        // Trailing unchanged context gap after the last hunk in FullFileDiff.
        if symbol_filter.is_none()
            && !file.hunks.is_empty()
            && let Some(file_lines) = cached_lines
        {
            let total_lines = file_lines.len() as u32;
            if cursor_new <= total_lines {
                let gap_count = (total_lines - cursor_new + 1) as usize;
                self.emit_context_gap_or_lines(
                    file,
                    file_lines,
                    "after-last-hunk",
                    cursor_new,
                    cursor_old,
                    gap_count,
                    &matching_threads,
                    &mut placed_thread_ids,
                    &mut rows,
                );
            }
        }

        if rows.is_empty() {
            if symbol_filter.is_none()
                && file.hunks.is_empty()
                && let Some(file_lines) = cached_lines
                && !file_lines.is_empty()
            {
                for (idx, line_text) in file_lines.iter().enumerate() {
                    let ln = (idx + 1) as u32;
                    rows.push(DiffRow::Line {
                        hunk_idx: None,
                        hunk_hash: file.file_sha.clone(),
                        kind: DiffLineKind::Context,
                        old_line: Some(ln),
                        new_line: Some(ln),
                        text: line_text.clone(),
                        emphasis: Vec::new(),
                    });
                    for thread in &matching_threads {
                        if !placed_thread_ids.contains(&thread.id.as_str())
                            && thread.anchor.kind == AnchorKind::Lines
                            && thread.anchor.end_line == ln
                        {
                            placed_thread_ids.push(thread.id.as_str());
                            push_thread_rows(&self.inline_threads, &mut rows, thread);
                        }
                    }
                }
            } else if let Some(sym) = symbol_filter {
                rows.push(DiffRow::EmptyNotice(format!(
                    "No changes inside `{}`, lines {}–{}. Esc goes back to the symbols, 3 opens the file diff.",
                    sym.id, sym.start_line, sym.end_line
                )));
            } else {
                rows.push(DiffRow::EmptyNotice(format!(
                    "No diff hunks in `{}`.",
                    file.path
                )));
            }
        }

        let mut file_threads = Vec::new();
        for thread in &matching_threads {
            if thread.anchor.kind == AnchorKind::File {
                push_thread_rows(&self.inline_threads, &mut file_threads, thread);
            } else if !placed_thread_ids.contains(&thread.id.as_str()) {
                placed_thread_ids.push(thread.id.as_str());
                push_thread_rows(&self.inline_threads, &mut rows, thread);
            }
        }

        rows.splice(..0, file_threads);
        rows
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_context_gap_or_lines<'a>(
        &self,
        file: &FileDiff,
        file_lines: &[String],
        gap_id: &str,
        new_start: u32,
        old_start: u32,
        line_count: usize,
        matching_threads: &[&'a ReviewThread],
        placed_thread_ids: &mut Vec<&'a str>,
        rows: &mut Vec<DiffRow>,
    ) {
        if line_count == 0 {
            return;
        }
        let full_key = format!("{}::{gap_id}", file.path);
        let visible = if self.expand_all_context {
            line_count
        } else {
            self.expanded_gaps.get(&full_key).copied().unwrap_or(0).min(line_count)
        };
        let remaining = line_count - visible;
        // Reveal leading context upwards from the first patch, other gaps downwards.
        let leading = gap_id == "before-hunk-0";
        let start = if leading { remaining } else { 0 };
        let gap = |offset: usize| DiffRow::ContextGap {
            gap_id: gap_id.to_owned(),
            new_start: new_start + offset as u32,
            old_start: old_start + offset as u32,
            line_count: remaining,
        };
        if leading && remaining > 0 {
            rows.push(gap(0));
        }
        let is_new_file = matches!(file.status, FileStatus::Added | FileStatus::Untracked);
        for offset in start..start + visible {
            let new_ln = new_start + offset as u32;
            let old_ln = if is_new_file {
                None
            } else {
                Some(old_start + offset as u32)
            };
            let text = file_lines
                .get((new_ln.saturating_sub(1)) as usize)
                .cloned()
                .unwrap_or_default();
            rows.push(DiffRow::Line {
                hunk_idx: None,
                hunk_hash: file.file_sha.clone(),
                kind: DiffLineKind::Context,
                old_line: old_ln,
                new_line: Some(new_ln),
                text,
                emphasis: Vec::new(),
            });
            for thread in matching_threads {
                if !placed_thread_ids.contains(&thread.id.as_str())
                    && thread.anchor.kind == AnchorKind::Lines
                        && thread.anchor.end_line == new_ln
                {
                    placed_thread_ids.push(thread.id.as_str());
                    push_thread_rows(&self.inline_threads, rows, thread);
                }
            }
        }
        if !leading && remaining > 0 {
            rows.push(gap(visible));
        }
    }

    pub fn scope_menu_items(&self, commits: &[CommitInfo]) -> Vec<ScopeMenuItem> {
        let base_label = self
            .state
            .base_ref
            .as_deref()
            .or(self.repo.default_branch.as_deref())
            .unwrap_or("main")
            .to_string();
        let mut items = vec![
            ScopeMenuItem::Branch { base_label },
            ScopeMenuItem::Uncommitted,
            ScopeMenuItem::LastCommit,
            ScopeMenuItem::LastTurn,
        ];
        if self.state.latest_snapshot().is_some() {
            items.push(ScopeMenuItem::Interdiff);
        }
        items.push(ScopeMenuItem::PickBranch);
        items.push(ScopeMenuItem::PickCommit);
        items.push(ScopeMenuItem::PickPullRequest);
        for c in commits.iter().take(8) {
            items.push(ScopeMenuItem::RecentCommit(c.clone()));
        }
        items
    }

    pub fn filtered_branches<'a>(branches: &'a [BranchInfo], filter: &str) -> Vec<&'a BranchInfo> {
        let needle = filter.to_ascii_lowercase();
        branches
            .iter()
            .filter(|b| {
                needle.is_empty()
                    || b.name.to_ascii_lowercase().contains(&needle)
                    || b.subject.to_ascii_lowercase().contains(&needle)
            })
            .collect()
    }

    fn filtered_commits<'a>(
        commits: &'a [CommitInfo],
        filter: &str,
    ) -> Vec<(usize, &'a CommitInfo)> {
        let needle = filter.to_ascii_lowercase();
        commits
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                needle.is_empty()
                    || c.short_sha.to_ascii_lowercase().contains(&needle)
                    || c.sha.to_ascii_lowercase().contains(&needle)
                    || c.subject.to_ascii_lowercase().contains(&needle)
                    || c.author.to_ascii_lowercase().contains(&needle)
            })
            .collect()
    }

    pub fn build_osc7501_report(&self) -> ProgramStatusReport {
        let (reviewed, total, progress) = self.review_progress();
        let needs_human = self
            .state
            .threads
            .iter()
            .filter(|t| t.status == ThreadStatus::NeedsHuman)
            .count();
        let replied = self
            .state
            .threads
            .iter()
            .filter(|t| t.status.is_waiting_on_human())
            .count();
        let waiting_agent = self
            .state
            .threads
            .iter()
            .filter(|t| {
                matches!(
                    t.status,
                    ThreadStatus::Sent | ThreadStatus::InProgress | ThreadStatus::Queued
                )
            })
            .count();
        let open_threads = self
            .state
            .threads
            .iter()
            .filter(|t| t.status != ThreadStatus::Resolved)
            .count();

        let agent = self.agent_name();
        let (state, kind, msg) = if needs_human > 0 {
            (
                Osc7501State::Blocked,
                Some(Osc7501BlockedKind::Question),
                format!("{agent} needs your decision on {}", render::plural(needs_human, "comment")),
            )
        } else if waiting_agent > 0 {
            (
                Osc7501State::Working,
                None,
                format!("{agent} has {} to work on", render::plural(waiting_agent, "comment")),
            )
        } else if replied > 0 {
            (Osc7501State::Done, None, format!("{agent} replied, {replied} to check"))
        } else if total > 0 && reviewed == total && open_threads == 0 {
            (
                Osc7501State::Done,
                None,
                format!("Review complete ({reviewed}/{total})"),
            )
        } else {
            // Nothing runs while the reviewer reads.
            (Osc7501State::Idle, None, format!("{reviewed} of {total} reviewed"))
        };

        let (state, kind, msg) = if self.overlay == Overlay::PullRequest
            && matches!(state, Osc7501State::Idle | Osc7501State::Done)
            && let Some((pr_number, ci)) = self.pr.loaded_pr_ci()
        {
            match ci {
                pr::CiState::Pending { count } => (
                    Osc7501State::Working,
                    None,
                    format!("PR #{pr_number}: {} running", render::plural(count, "check")),
                ),
                pr::CiState::Failed { count } => (
                    Osc7501State::Error,
                    None,
                    format!("PR #{pr_number}: {} failed", render::plural(count, "check")),
                ),
                pr::CiState::Passed { count } => (
                    Osc7501State::Done,
                    None,
                    format!("PR #{pr_number}: {} passed", render::plural(count, "check")),
                ),
            }
        } else {
            (state, kind, msg)
        };

        let title = self
            .active_file()
            .map(|f| format!("Rex Scope · {}", f.path))
            .unwrap_or_else(|| "Rex Scope".to_string());

        ProgramStatusReport {
            state,
            id: Some(self.state.id.as_str().to_string()),
            kind,
            progress: Some(progress),
            app: Some("rex-scope".to_string()),
            title: Some(title),
            msg: Some(msg),
        }
    }

    pub fn build_osc7577_argv(&self) -> Vec<String> {
        vec![
            "rex-scope".to_string(),
            "view".to_string(),
            "--review".to_string(),
            self.state.id.as_str().to_string(),
        ]
    }

    fn handle_paste(&mut self, text: String) {
        self.note_activity();
        if let Some(comp) = self.composer.as_mut() {
            comp.current_buffer_mut()
                .insert(&input::clean_paste(&text, true));
            comp.scroll = None;
        } else if let Some(input_text) = &mut self.nav.draft {
            input_text.insert(&input::clean_paste(&text, false));
        } else if self.overlay == Overlay::PullRequest {
            self.pr.paste(&text);
        } else if let Overlay::Preview {
            edit: Some(note), ..
        } = &mut self.overlay
        {
            note.insert(&input::clean_paste(&text, true));
        } else {
            let line = input::clean_paste(&text, false);
            if let Some(search) = &mut self.repo_search {
                search.paste(&line, self.repo.clone());
            } else if let Some(picker) = &mut self.checkout {
                picker.paste(&line);
            } else if let Some(input_text) = &mut self.goto_line {
                if line.bytes().all(|c| c.is_ascii_digit()) && input_text.len() + line.len() <= 10 {
                    input_text.insert(&line);
                }
            } else {
                match &mut self.overlay {
                    Overlay::Help {
                        filter: Some(filter),
                        scroll,
                        ..
                    } => {
                        filter.insert(&line);
                        *scroll = 0;
                    }
                    Overlay::QuickSearch(qs) => {
                        qs.query.insert(&line);
                        qs.selected = 0;
                    }
                    Overlay::BranchPicker {
                        filter, selected, ..
                    }
                    | Overlay::CommitPicker {
                        filter, selected, ..
                    } => {
                        filter.insert(&line);
                        *selected = 0;
                    }
                    _ => {}
                }
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        self.note_activity();

        let key = if self.has_active_text_input() {
            key
        } else {
            self.keymap.translate_key(key)
        };

        self.display.drag = None;
        self.display.scroll_margin = if self.config.diff.scrolloff > 0 {
            self.config.diff.scrolloff
        } else {
            SCROLL_MARGIN
        };
        if !matches!(key.code, KeyCode::Char('H' | 'L')) {
            self.display.wrap_offset = 0;
        }

        // Ctrl+C leaves text being written recoverable first, then quits
        // (non-explicit quit -> does NOT clear OSC 7577 resume).
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            if self.composer.is_some()
                || matches!(self.overlay, Overlay::Preview { edit: Some(_), .. })
            {
                self.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                return;
            }
            self.should_quit = true;
            return;
        }

        if self.composer.is_some() {
            self.handle_composer_key(key);
            return;
        }

        if self.rounds.is_some() {
            self.round_key(key.code);
            return;
        }

        if self.checkout.is_some() {
            self.checkout_key(key);
            return;
        }

        if self.repo_search.is_some() {
            self.repo_search_key(key);
            return;
        }

        if matches!(self.overlay, Overlay::CommitPicker { .. }) {
            self.handle_commit_picker_key(key);
            return;
        }
        if matches!(self.overlay, Overlay::BranchPicker { .. }) {
            if let Overlay::BranchPicker {
                selected,
                filter,
                branches,
            } = std::mem::replace(&mut self.overlay, Overlay::None)
            {
                self.handle_branch_picker_key(key, selected, filter, branches);
            }
            return;
        }

        match self.overlay.clone() {
            Overlay::Preview { scroll, edit } => {
                self.handle_preview_key(key, scroll, edit);
                return;
            }
            Overlay::PullRequest => {
                self.pr_key(key);
                return;
            }
            Overlay::Finish => {
                if self.handle_finish_key(key) {
                    return;
                }
            }
            Overlay::Help { all, scroll, filter } => {
                self.handle_help_key(key, all, scroll, filter);
                return;
            }
            Overlay::Threads { selected, scroll } => {
                self.handle_threads_overlay_key(key, selected, scroll);
                return;
            }
            Overlay::ScopeMenu { selected, commits } => {
                self.handle_scope_menu_key(key, selected, commits);
                return;
            }
            Overlay::BranchPicker {
                selected,
                filter,
                branches,
            } => {
                self.handle_branch_picker_key(key, selected, filter, branches);
                return;
            }
            Overlay::CommitPicker { .. } => {
                self.handle_commit_picker_key(key);
                return;
            }
            Overlay::QuickSearch(qs) => {
                self.handle_quick_search_key(key, qs);
                return;
            }
            Overlay::AgentPicker { selected, panes } => {
                self.handle_agent_picker_key(key, selected, panes);
                return;
            }
            Overlay::LspHover { info, selected_ref, scroll } => {
                self.handle_lsp_hover_key(key, info, selected_ref, scroll);
                return;
            }
            Overlay::LspDefinitions {
                server_name,
                symbol_hint,
                locations,
                selected,
            } => {
                self.handle_lsp_definitions_key(key, server_name, symbol_hint, locations, selected);
                return;
            }
            Overlay::None => {}
        }

        if self.nav.draft.is_some() {
            self.edit_filter(key);
            return;
        }
        if let Some(mut input_text) = self.goto_line.take() {
            match key.code {
                KeyCode::Esc => { self.clear_status(); return; }
                KeyCode::Enter => {
                    if let Ok(line @ 1..) = input_text.parse::<u32>() {
                        self.push_jump_origin();
                        self.open_in_full_file_at(line);
                        if self.current_diff_cursor_line() != Some(line) {
                            self.show_status(format!("Line {line} is outside this file."));
                        }
                    } else {
                        self.show_status("Enter a positive line number.".into());
                    }
                    return;
                }
                _ => {
                    if input::accepts_text_char(key)
                        .is_none_or(|c| c.is_ascii_digit() && input_text.len() < 10)
                    {
                        input_text.edit(key);
                    }
                }
            }
            self.goto_line = Some(input_text);
            return;
        }

        let after_g = std::mem::take(&mut self.pending_g);
        if after_g {
            self.clear_status();
        }

        if !after_g
            && self.preview.is_none()
            && self.active_binary_image_meta().is_some()
            && self.handle_image_viewport_key(key)
        {
            return;
        }

        let after_g_command = after_g.then(|| self.keymap.lookup(key, true)).flatten();
        let command = after_g_command.or_else(|| self.keymap.lookup(key, false));
        // An unbound Ctrl or Alt combination must not act as the plain letter.
        if command.is_none() && keymap::has_command_modifier(key) {
            return;
        }

        if key.code == KeyCode::Esc && self.cancel_lsp() {
            return;
        }

        if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
            && self.hit_map.borrow().note_max_scroll > 0
        {
            let hits = self.hit_map.borrow();
            if self.guidance.selected != hits.active_note {
                self.guidance.selected.clone_from(&hits.active_note);
                self.guidance.scroll = 0;
            }
            self.guidance.scroll = if key.code == KeyCode::PageDown {
                (self.guidance.scroll + 1).min(hits.note_max_scroll)
            } else {
                self.guidance.scroll.saturating_sub(1)
            };
            return;
        }

        if self.preview.is_none() && self.svg_preview_active && self.is_active_file_svg() {
            if matches!(command, Some(keymap::Command::Preview | keymap::Command::Leave)) {
                self.exit_svg_preview();
                return;
            }
            if command == Some(keymap::Command::SwitchPane) {
                self.cycle_image_diff_mode();
                return;
            }
        }

        if self.preview.is_none() && command == Some(keymap::Command::Preview) {
            if self.is_active_file_svg() {
                self.toggle_svg_preview();
                return;
            }
            if self.cycle_image_diff_mode() {
                return;
            }
        }

        if self.markdown_key(key) {
            return;
        }

        if let Some(command) = after_g_command {
            self.run(command);
            return;
        }
        if after_g && key.code == KeyCode::Esc {
            return;
        }

        // Brief step jumps: 1..9 when the Agent Review Brief is expanded.
        if self.brief_expanded
            && self.state.brief.is_some()
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
            && let KeyCode::Char(ch @ '1'..='9') = key.code
        {
            let idx = (ch as u8 - b'1') as usize;
            if self
                .state
                .brief
                .as_ref()
                .is_some_and(|b| idx < b.steps.len())
            {
                self.jump_to_brief_step(idx);
                return;
            }
        }

        if !keymap::has_command_modifier(key) && self.browse_key(key) {
            return;
        }

        if let Some(command) = command {
            self.run(command);
        } else if key.code == KeyCode::Char('g') {
            self.pending_g = true;
            self.clear_status();
        }
    }

    fn handle_help_key(
        &mut self,
        key: KeyEvent,
        mut all: bool,
        scroll: usize,
        mut filter: Option<TextInput>,
    ) {
        if !all {
            match key.code {
                KeyCode::Char('?' | '/') => all = true,
                _ => {
                    self.overlay = Overlay::None;
                    return;
                }
            }
            filter = (key.code == KeyCode::Char('/')).then(TextInput::default);
            self.overlay = Overlay::Help { all, scroll: 0, filter };
            return;
        }
        let (max, page) = {
            let map = self.hit_map.borrow();
            (map.help_max_scroll, map.help_page)
        };
        let mut scroll = scroll.min(max);
        match (key.code, &mut filter) {
            (KeyCode::Down, _) | (KeyCode::Char('j'), None) => scroll = (scroll + 1).min(max),
            (KeyCode::Up, _) | (KeyCode::Char('k'), None) => scroll = scroll.saturating_sub(1),
            (KeyCode::PageDown, _) | (KeyCode::Char(' '), None) => scroll = (scroll + page).min(max),
            (KeyCode::PageUp, _) => scroll = scroll.saturating_sub(page),
            (KeyCode::Esc, Some(_)) => {
                filter = None;
                scroll = 0;
            }
            (_, Some(text)) => {
                if text.edit(key) == Edit::Changed {
                    scroll = 0;
                }
            }
            (KeyCode::Esc | KeyCode::Char('?' | 'q'), None) => {
                self.overlay = Overlay::None;
                return;
            }
            (KeyCode::Char('/'), None) => {
                filter = Some(TextInput::default());
                scroll = 0;
            }
            (KeyCode::Char('g') | KeyCode::Home, None) => scroll = 0,
            (KeyCode::Char('G') | KeyCode::End, None) => scroll = max,
            _ => {}
        }
        self.overlay = Overlay::Help { all, scroll, filter };
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        self.note_activity();
        if self.nav.draft.is_some() || self.goto_line.is_some() {
            return;
        }
        let col = mouse.column;
        let row = mouse.row;
        // A clicked row stays under the pointer, even next to an edge.
        self.display.scroll_margin = 0;
        let (rail_area, main_area, brief_area, modal_area, hit) = {
            let map = self.hit_map.borrow();
            (
                map.rail_area,
                map.main_area,
                map.brief_area,
                map.overlay_modal_area,
                map.hit_test(col, row).cloned(),
            )
        };

        if self.composer.is_some() {
            match mouse.kind {
                MouseEventKind::ScrollUp => self.scroll_composer(-2),
                MouseEventKind::ScrollDown => self.scroll_composer(2),
                MouseEventKind::Down(MouseButton::Left) => match hit {
                    Some(ClickTarget::ComposerAddDraft) => {
                        self.submit_composer(false);
                    }
                    Some(ClickTarget::ComposerSendNow) => {
                        self.submit_composer(true);
                    }
                    _ if modal_area.is_some_and(|r| !rect_contains(r, col, row)) => {
                        self.handle_composer_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                    }
                    _ => {}
                },
                _ => {}
            }
            return;
        }

        if self.rounds.is_some() {
            self.round_mouse(mouse, modal_area, hit);
            return;
        }

        if self.checkout.is_some() {
            self.checkout_mouse(mouse, modal_area, hit);
            return;
        }

        if self.repo_search.is_some() {
            self.repo_search_mouse(mouse, modal_area, hit);
            return;
        }

        if self.overlay == Overlay::Finish && mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            // The header and the rail stay usable next to the finish screen.
            match hit {
                Some(ClickTarget::FinishAction(key)) => {
                    self.handle_finish_key(KeyEvent::new(key, KeyModifiers::NONE));
                }
                Some(target) => {
                    self.overlay = Overlay::None;
                    self.dispatch_click_target(target);
                }
                None => {}
            }
            return;
        }

        if self.overlay != Overlay::None {
            match mouse.kind {
                MouseEventKind::ScrollUp => self.scroll_overlay(-1),
                MouseEventKind::ScrollDown => self.scroll_overlay(1),
                MouseEventKind::Down(MouseButton::Left) => {
                    let in_modal = modal_area.is_some_and(|r| rect_contains(r, col, row));
                    if !in_modal {
                        if modal_area.is_some() {
                            if matches!(self.overlay, Overlay::AgentPicker { .. }) {
                                self.close_picker();
                            } else {
                                self.overlay = Overlay::None;
                            }
                        }
                        return;
                    }
                    match hit {
                        Some(ClickTarget::PreviewItem(id))
                            if matches!(self.overlay, Overlay::Preview { edit: None, .. }) =>
                        {
                            self.preview_click(id);
                        }
                        Some(ClickTarget::PreviewAction(code))
                            if matches!(self.overlay, Overlay::Preview { .. }) =>
                        {
                            self.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
                        }
                        Some(ClickTarget::OverlayItem(idx))
                            if matches!(
                                self.overlay,
                                Overlay::PullRequest
                                    | Overlay::Threads { .. }
                                    | Overlay::ScopeMenu { .. }
                                    | Overlay::BranchPicker { .. }
                                    | Overlay::CommitPicker { .. }
                                    | Overlay::QuickSearch(_)
                                    | Overlay::AgentPicker { .. }
                                    | Overlay::LspHover { .. }
                                    | Overlay::LspDefinitions { .. }
                            ) =>
                        {
                            self.activate_overlay_item(idx);
                        }
                        Some(ClickTarget::SendAllPending)
                            if matches!(self.overlay, Overlay::Threads { .. }) =>
                        {
                            self.overlay = Overlay::None;
                            self.preview_or_submit_paste();
                        }
                        Some(ClickTarget::QuickSearchSetMode(mode))
                            if matches!(self.overlay, Overlay::QuickSearch(_)) =>
                        {
                            if let Overlay::QuickSearch(mut qs) = self.overlay.clone() {
                                if mode == SearchMode::Files {
                                    self.ensure_repo_files_cached();
                                }
                                qs.mode = mode;
                                qs.selected = 0;
                                self.overlay = Overlay::QuickSearch(qs);
                            }
                        }
                        Some(ClickTarget::QuickSearchToggleCase)
                            if matches!(self.overlay, Overlay::QuickSearch(_)) =>
                        {
                            if let Overlay::QuickSearch(mut qs) = self.overlay.clone() {
                                qs.case_sensitive = !qs.case_sensitive;
                                qs.selected = 0;
                                self.overlay = Overlay::QuickSearch(qs);
                            }
                        }
                        Some(ClickTarget::QuickSearchToggleChangedOnly)
                            if matches!(self.overlay, Overlay::QuickSearch(_)) =>
                        {
                            if let Overlay::QuickSearch(mut qs) = self.overlay.clone() {
                                qs.changed_only = !qs.changed_only;
                                qs.selected = 0;
                                self.overlay = Overlay::QuickSearch(qs);
                            }
                        }
                        Some(ClickTarget::AgentPickerFlushQueued)
                            if matches!(self.overlay, Overlay::AgentPicker { .. }) =>
                        {
                            self.flush_queued_threads();
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            return;
        }

        if self.handle_display_mouse(mouse, rail_area) || self.markdown_mouse(mouse) || self.browse_mouse(mouse, rail_area) {
            return;
        }

        match mouse.kind {
            MouseEventKind::ScrollUp => {
                if self.brief_expanded && brief_area.is_some_and(|r| rect_contains(r, col, row)) {
                    self.scroll_brief(-2);
                } else if rail_area.is_some_and(|r| rect_contains(r, col, row)) {
                    self.scroll_rail(-1);
                } else if main_area.is_some_and(|r| rect_contains(r, col, row))
                    && !self.handle_image_viewport_scroll(mouse.modifiers, true)
                {
                    self.scroll_viewport(-3);
                }
            }
            MouseEventKind::ScrollDown => {
                if self.brief_expanded && brief_area.is_some_and(|r| rect_contains(r, col, row)) {
                    self.scroll_brief(2);
                } else if rail_area.is_some_and(|r| rect_contains(r, col, row)) {
                    self.scroll_rail(1);
                } else if main_area.is_some_and(|r| rect_contains(r, col, row))
                    && !self.handle_image_viewport_scroll(mouse.modifiers, false)
                {
                    self.scroll_viewport(3);
                }
            }
            MouseEventKind::Down(MouseButton::Right) => match hit {
                Some(
                    ClickTarget::SymbolCodeLineSelect { row_idx }
                    | ClickTarget::SymbolCodeLineGutter { row_idx },
                ) => {
                    self.focus = Focus::Main;
                    self.clear_selection();
                    self.set_symbol_row_cursor(row_idx);
                    self.instant_explain(false);
                }
                Some(
                    ClickTarget::DiffLineSelect { row_idx }
                    | ClickTarget::DiffLineGutter { row_idx, .. },
                ) => {
                    self.focus = Focus::Main;
                    self.clear_selection();
                    self.diff_cursor = row_idx;
                    self.clamp_diff_cursor();
                    self.instant_explain(false);
                }
                _ => {}
            },
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.gutter_dragging {
                    let dragged_row = match hit {
                        Some(
                            ClickTarget::SymbolCodeLineGutter { row_idx }
                            | ClickTarget::SymbolCodeLineSelect { row_idx },
                        ) if self.view_mode == ViewMode::SymbolTree => Some(row_idx),
                        Some(
                            ClickTarget::DiffLineGutter { row_idx, .. }
                            | ClickTarget::DiffLineSelect { row_idx },
                        ) if matches!(
                            self.view_mode,
                            ViewMode::SymbolDiff | ViewMode::FullFileDiff
                        ) =>
                        {
                            Some(row_idx)
                        }
                        _ => None,
                    };
                    if let Some(target_row) = dragged_row
                        && Some(target_row) != self.gutter_drag_start
                    {
                        if self.selection_anchor.is_none() {
                            self.selection_anchor = self.gutter_drag_start;
                        }
                        match self.view_mode {
                            ViewMode::SymbolTree => self.set_symbol_row_cursor(target_row),
                            ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                                self.diff_cursor = target_row;
                                self.clamp_diff_cursor();
                            }
                        }
                    }
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if self.gutter_dragging {
                    self.gutter_dragging = false;
                    let prefer_left = self.gutter_drag_prefer_left;
                    self.gutter_drag_start = None;
                    if self.selection_anchor.is_none() {
                        // Single click in gutter (no drag) -> open comment composer immediately.
                        self.open_new_composer_with_side(ThreadIntent::Fix, prefer_left);
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(target) = hit else {
                    self.clear_selection();
                    if rail_area.is_some_and(|r| rect_contains(r, col, row)) {
                        self.focus = Focus::FileRail;
                    } else if main_area.is_some_and(|r| rect_contains(r, col, row)) {
                        self.focus = Focus::Main;
                    }
                    return;
                };
                self.dispatch_click_target(target);
            }
            _ => {}
        }
    }

    fn dispatch_click_target(&mut self, target: ClickTarget) {
        match target {
            ClickTarget::SetView(mode) => match mode {
                ViewMode::SymbolTree => {
                    if self.active_file().is_some_and(|f| !f.symbols.is_empty()) {
                        self.view_mode = ViewMode::SymbolTree;
                        self.focus = Focus::Main;
                        self.sync_symbol_row_cursor_to_symbol();
                    }
                }
                ViewMode::SymbolDiff => {
                    if self.active_symbol().is_some() {
                        self.view_mode = ViewMode::SymbolDiff;
                        self.diff_cursor = 0;
                        self.focus = Focus::Main;
                    }
                }
                ViewMode::FullFileDiff => {
                    self.view_mode = ViewMode::FullFileDiff;
                    self.diff_cursor = 0;
                    self.focus = Focus::Main;
                }
            },
            ClickTarget::ToggleDiffLayout => self.toggle_diff_layout(),
            ClickTarget::OpenScopeMenu => self.open_scope_menu(),
            ClickTarget::OpenThreadsOverlay => {
                self.open_threads();
            }
            ClickTarget::FinishAction(key) => {
                self.handle_finish_key(KeyEvent::new(key, KeyModifiers::NONE));
            }
            ClickTarget::OpenFinish => self.overlay = Overlay::Finish,
            ClickTarget::SendAllPending => self.preview_or_submit_paste(),
            ClickTarget::OpenAgentPicker => {
                self.open_agent_picker();
            }
            ClickTarget::ToggleFocusOnly => {
                self.toggle_focus_only();
            }
            ClickTarget::ToggleRail => {
                self.toggle_rail();
            }
            ClickTarget::ToggleBrief => {
                if self.state.brief.is_some() {
                    let was_expanded = self.brief_expanded;
                    self.brief_expanded = !self.brief_expanded;
                    self.brief_scroll = 0;
                    if was_expanded {
                        self.kitty.evict_all();
                    }
                }
            }
            ClickTarget::JumpBriefStep(idx) => {
                self.jump_to_brief_step(idx);
            }
            ClickTarget::RailFolder { entry_idx, key } => {
                self.focus = Focus::FileRail;
                self.rail_index = entry_idx;
                self.toggle_folder_collapsed(&key);
            }
            ClickTarget::RailFileToggleReviewed {
                entry_idx,
                file_idx,
            } => {
                self.focus = Focus::FileRail;
                self.rail_index = entry_idx;
                self.select_file_by_idx(file_idx);
                self.toggle_file_reviewed_and_save(file_idx);
            }
            ClickTarget::RailFileSelect {
                entry_idx,
                file_idx,
            } => {
                self.rail_index = entry_idx;
                self.select_file_by_idx(file_idx);
                self.focus = Focus::Main;
            }
            ClickTarget::RailMutedToggle { entry_idx } => {
                self.focus = Focus::FileRail;
                self.rail_index = entry_idx;
                self.show_muted = !self.show_muted;
                self.refresh_natural_rail_width();
            }
            ClickTarget::SymbolToggleReviewed { row_idx, sym_idx } => {
                self.focus = Focus::Main;
                self.symbol_row_cursor = row_idx;
                self.symbol_index = sym_idx;
                self.toggle_reviewed();
            }
            ClickTarget::SymbolToggleExpand { row_idx, sym_idx } => {
                self.focus = Focus::Main;
                self.symbol_row_cursor = row_idx;
                self.symbol_index = sym_idx;
                self.toggle_symbol_expanded(sym_idx);
            }
            ClickTarget::SymbolSelectHeader { row_idx, sym_idx } => {
                let already_selected =
                    self.focus == Focus::Main && self.symbol_row_cursor == row_idx;
                self.focus = Focus::Main;
                self.symbol_row_cursor = row_idx;
                self.symbol_index = sym_idx;
                if already_selected {
                    self.toggle_symbol_expanded(sym_idx);
                }
            }
            ClickTarget::SymbolUnchangedToggle => {
                self.focus = Focus::Main;
                self.toggle_unchanged_symbols();
            }
            ClickTarget::SymbolCodeLineSelect { row_idx } => {
                self.focus = Focus::Main;
                self.clear_selection();
                self.set_symbol_row_cursor(row_idx);
            }
            ClickTarget::SymbolCodeLineGutter { row_idx } => {
                self.focus = Focus::Main;
                self.selection_anchor = None;
                self.gutter_dragging = true;
                self.gutter_drag_start = Some(row_idx);
                self.gutter_drag_prefer_left = false;
                self.set_symbol_row_cursor(row_idx);
            }
            ClickTarget::SymbolThreadRow { row_idx } => {
                self.focus = Focus::Main;
                self.clear_selection();
                self.set_symbol_row_cursor(row_idx);
            }
            ClickTarget::ToggleFileFold => self.toggle_file_fold(),
            ClickTarget::ToggleHunkFold { row_idx } => {
                self.clear_selection();
                self.focus = Focus::Main;
                self.diff_cursor = row_idx;
                self.fold_at_cursor(Fold::Toggle);
            }
            ClickTarget::DiffContextGap { row_idx, gap_id } => {
                self.focus = Focus::Main;
                self.clear_selection();
                self.diff_cursor = row_idx;
                self.expand_gap(&gap_id, usize::MAX);
            }
            ClickTarget::DiffLineSelect { row_idx } => {
                self.focus = Focus::Main;
                self.clear_selection();
                self.diff_cursor = row_idx;
                self.clamp_diff_cursor();
            }
            ClickTarget::DiffLineGutter {
                row_idx,
                prefer_left,
            } => {
                self.focus = Focus::Main;
                self.selection_anchor = None;
                self.gutter_dragging = true;
                self.gutter_drag_start = Some(row_idx);
                self.gutter_drag_prefer_left = prefer_left;
                self.diff_cursor = row_idx;
                self.clamp_diff_cursor();
            }
            ClickTarget::DiffThreadRow { row_idx } => {
                self.focus = Focus::Main;
                self.clear_selection();
                self.diff_cursor = row_idx;
                self.clamp_diff_cursor();
            }
            ClickTarget::DismissThread(tid) => self.resolve_inline_thread(&tid),
            ClickTarget::RangeComment => {
                self.open_new_composer(ThreadIntent::Fix);
            }
            ClickTarget::RangeExplain => {
                self.instant_explain(false);
            }
            ClickTarget::RangeQuestion => {
                self.open_new_composer(ThreadIntent::Question);
            }
            ClickTarget::ComposerAddDraft => {
                self.submit_composer(false);
            }
            ClickTarget::ComposerSendNow => {
                self.submit_composer(true);
            }
            ClickTarget::PreviewItem(_) | ClickTarget::PreviewAction(_)
            | ClickTarget::QuickSearchSetMode(_)
            | ClickTarget::QuickSearchToggleCase
            | ClickTarget::QuickSearchToggleChangedOnly
            | ClickTarget::AgentPickerFlushQueued => {}
            ClickTarget::AgentNote(id) => self.focus_note(&id),
            ClickTarget::SetImageDiffMode(mode) => self.set_image_diff_mode(mode),
            ClickTarget::JumpBack => {
                self.jump_back();
            }
            ClickTarget::OverlayItem(idx) => {
                self.activate_overlay_item(idx);
            }
        }
    }

    fn scroll_rail(&mut self, delta: isize) {
        if let Some(tree) = &mut self.browse.tree {
            tree.shift(delta);
            return;
        }
        let entries = self.rail_entries();
        if entries.is_empty() {
            return;
        }
        self.rail_index = apply_delta(self.rail_index, delta, entries.len());
        if matches!(entries.get(self.rail_index), Some(RailEntry::Gap)) {
            self.rail_index = self.rail_index.saturating_add_signed(delta.signum());
        }
        if let Some(RailEntry::File { file_idx, .. }) = entries.get(self.rail_index) {
            self.select_file_by_idx(*file_idx);
        }
    }

    /// Moves the rows under the cursor, so the cursor keeps its place on screen.
    fn scroll_viewport(&mut self, delta: isize) {
        let top = &self.display.viewport.top;
        top.set(top.get().saturating_add_signed(delta));
        self.scroll_main(delta);
    }

    fn scroll_page(&mut self, direction: isize, divisor: usize) {
        self.clear_selection();
        let rows = match self.focus {
            Focus::FileRail => self.hit_map.borrow().rail_area.map_or(0, |r| r.height.into()),
            Focus::Main => self.display.viewport.height.get(),
        };
        // Keep a little overlap so a full page never skips a line.
        let rows = direction * (rows.saturating_sub(2) / divisor).max(1) as isize;
        match self.focus {
            Focus::FileRail => self.scroll_rail(rows),
            Focus::Main => self.scroll_viewport(rows),
        }
    }

    fn scroll_main(&mut self, delta: isize) {
        if self.scroll_wrapped_line(delta) {
            return;
        }
        self.display.wrap_offset = 0;
        match self.view_mode {
            ViewMode::SymbolTree => {
                let len = self.symbol_tree_rows().len();
                if len > 0 {
                    let next = apply_delta(self.symbol_row_cursor, delta, len);
                    self.set_symbol_row_cursor(next);
                }
            }
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                let len = self.active_diff_row_count();
                if len > 0 {
                    self.diff_cursor = apply_delta(self.diff_cursor, delta, len);
                }
            }
        }
    }

    fn scroll_overlay(&mut self, delta: isize) {
        match self.overlay.clone() {
            Overlay::Preview { edit, .. } => {
                let map = self.hit_map.borrow();
                self.overlay = Overlay::Preview {
                    scroll: map.preview_start.saturating_add_signed(delta).min(map.preview_max_scroll),
                    edit,
                };
            }
            Overlay::PullRequest => self.pr.scroll(delta),
            Overlay::Threads { selected, .. } => {
                let len = self.state.threads.len();
                if len > 0 {
                    self.overlay = Overlay::Threads {
                        selected: apply_delta(selected, delta, len),
                        scroll: 0,
                    };
                }
            }
            Overlay::ScopeMenu { selected, commits } => {
                let len = self.scope_menu_items(&commits).len();
                if len > 0 {
                    self.overlay = Overlay::ScopeMenu {
                        selected: apply_delta(selected, delta, len),
                        commits,
                    };
                }
            }
            Overlay::BranchPicker {
                selected,
                filter,
                branches,
            } => {
                let len = Self::filtered_branches(&branches, &filter).len();
                if len > 0 {
                    self.overlay = Overlay::BranchPicker {
                        selected: apply_delta(selected, delta, len),
                        filter,
                        branches,
                    };
                }
            }
            Overlay::CommitPicker {
                selected,
                endpoint,
                filter,
                commits,
            } => {
                let len = Self::filtered_commits(&commits, &filter).len();
                if len > 0 {
                    self.overlay = Overlay::CommitPicker {
                        selected: apply_delta(selected, delta, len),
                        endpoint,
                        filter,
                        commits,
                    };
                }
            }
            Overlay::QuickSearch(mut qs) => {
                let len = match qs.mode {
                    SearchMode::Files => self.quick_file_hits(&qs.query).len(),
                    SearchMode::Find | SearchMode::Content => self
                        .content_search_matches(&qs)
                        .len(),
                };
                if len > 0 {
                    qs.selected = apply_delta(qs.selected, delta, len);
                    self.overlay = Overlay::QuickSearch(qs);
                }
            }
            Overlay::AgentPicker { selected, panes } => {
                if !panes.is_empty() {
                    self.overlay = Overlay::AgentPicker {
                        selected: apply_delta(selected, delta, panes.len()),
                        panes,
                    };
                }
            }
            Overlay::LspHover { info, selected_ref, scroll } => {
                if !info.references.is_empty() {
                    let next = apply_delta(selected_ref, delta, info.references.len());
                    self.overlay = Overlay::LspHover {
                        info,
                        selected_ref: next,
                        scroll,
                    };
                }
            }
            Overlay::LspDefinitions {
                server_name,
                symbol_hint,
                locations,
                selected,
            } => {
                if !locations.is_empty() {
                    let next = apply_delta(selected, delta, locations.len());
                    self.overlay = Overlay::LspDefinitions {
                        server_name,
                        symbol_hint,
                        locations,
                        selected: next,
                    };
                }
            }
            Overlay::Help { all, scroll, filter } => {
                let next = if delta > 0 {
                    scroll.saturating_add(delta as usize).min(self.hit_map.borrow().help_max_scroll)
                } else {
                    scroll.saturating_sub(delta.unsigned_abs())
                };
                self.overlay = Overlay::Help { all, scroll: next, filter };
            }
            Overlay::Finish | Overlay::None => {}
        }
    }

    fn activate_overlay_item(&mut self, idx: usize) {
        match self.overlay.clone() {
            Overlay::PullRequest => self.pr_jump(idx),
            Overlay::Threads { .. } => {
                if let Some(thread) = self.state.threads.get(idx).cloned() {
                    self.overlay = Overlay::None;
                    self.jump_to_thread(&thread);
                }
            }
            Overlay::ScopeMenu { commits, .. } => {
                let items = self.scope_menu_items(&commits);
                if let Some(item) = items.get(idx).cloned() {
                    self.apply_scope_menu_item(item);
                }
            }
            Overlay::BranchPicker {
                filter, branches, ..
            } => {
                let filtered = Self::filtered_branches(&branches, &filter);
                if let Some(branch) = filtered.get(idx) {
                    let name = branch.name.clone();
                    self.select_branch_base(name);
                }
            }
            Overlay::CommitPicker {
                filter, commits, endpoint, ..
            } => {
                let filtered = Self::filtered_commits(&commits, &filter);
                if let Some(&(current, commit)) = filtered.get(idx) {
                    if let Some(first) = endpoint.filter(|&i| i != current) {
                        let base = &commits[first.max(current)];
                        let head = &commits[first.min(current)];
                        self.select_commit_scope(head, Some(base));
                    } else {
                        self.select_commit_scope(commit, None);
                    }
                }
            }
            Overlay::QuickSearch(qs) => {
                self.activate_quick_search_item(&qs, idx);
            }
            Overlay::AgentPicker { panes, .. } => {
                if let Some(pane) = panes.get(idx) {
                    self.link_agent_pane(pane.clone());
                }
            }
            Overlay::LspHover { info, .. } => {
                if let Some(loc) = info.references.get(idx).cloned() {
                    self.overlay = Overlay::None;
                    self.push_jump_origin();
                    self.open_repo_file(&loc.file, Some(loc.line));
                    self.show_status(format!(
                        "Jumped to LSP reference {}:{} (Ctrl+T to go back).",
                        loc.file, loc.line
                    ));
                }
            }
            Overlay::LspDefinitions { locations, .. } => {
                if let Some(loc) = locations.get(idx).cloned() {
                    self.overlay = Overlay::None;
                    self.push_jump_origin();
                    self.open_repo_file(&loc.file, Some(loc.line));
                    self.show_status(format!(
                        "Jumped to definition {}:{} (Ctrl+T to go back).",
                        loc.file, loc.line
                    ));
                }
            }
            Overlay::Help { .. } | Overlay::Preview { .. } | Overlay::Finish | Overlay::None => {}
        }
    }

    fn extend_range_selection(&mut self, delta: isize) {
        match self.view_mode {
            ViewMode::SymbolTree => {
                let len = self.symbol_tree_rows().len();
                if len == 0 {
                    return;
                }
                if self.selection_anchor.is_none() {
                    self.selection_anchor = Some(self.symbol_row_cursor);
                }
                let next = apply_delta(self.symbol_row_cursor, delta, len);
                self.set_symbol_row_cursor(next);
            }
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                let len = self.active_diff_row_count();
                if len == 0 {
                    return;
                }
                if self.selection_anchor.is_none() {
                    self.selection_anchor = Some(self.diff_cursor);
                }
                self.diff_cursor = apply_delta(self.diff_cursor, delta, len);
            }
        }
    }

    fn toggle_focus_only(&mut self) {
        if !self.focus_only && !self.has_focus_items() {
            self.show_status(
                "No focus annotations in brief (`rex-scope brief --focus file:reason`).".into(),
            );
            return;
        }
        self.focus_only = !self.focus_only;
        self.clamp_rail_index();
        let entries = self.rail_entries();
        self.display
            .set_natural_width(self.natural_rail_width_for_entries(&entries));
    }

    fn ensure_repo_files_cached(&mut self) {
        if self.repo_files_cache.is_none() {
            self.repo_files_cache = Some(vcs::list_repo_files(&self.repo).unwrap_or_default());
        }
    }

    pub fn open_quick_search(&mut self, mode: SearchMode) {
        if mode == SearchMode::Files {
            self.ensure_repo_files_cached();
        }
        self.quick_search_cache.borrow_mut().clear();
        self.overlay = Overlay::QuickSearch(QuickSearchState {
            mode,
            query: TextInput::default(),
            selected: 0,
            case_sensitive: false,
            changed_only: false,
        });
    }

    pub fn quick_file_hits(&self, query: &str) -> Vec<FileSearchHit> {
        let cache_key = (
            query.to_owned(),
            self.diffs.len(),
            self.repo_files_cache.as_ref().map_or(0, Vec::len),
            self.transient_paths.len(),
        );
        if let Some(cached) = self
            .quick_search_cache
            .borrow()
            .file_key
            .as_ref()
            .filter(|k| **k == cache_key)
        {
            let _ = cached;
            return self.quick_search_cache.borrow().file_hits.clone();
        }

        use std::cmp::Reverse;

        // Stable ties follow traversal order. Only materialize the best hits.
        const LIMIT: usize = 120;
        enum Hit<'a> {
            File(usize),
            Symbol(usize, usize),
            Repo(&'a str),
        }
        let q = query.trim().to_ascii_lowercase();
        let mut best = BTreeMap::new();
        let mut order = 0usize;
        let mut offer = |score: i32, hit| {
            order += 1;
            let key = (Reverse(score), order);
            if best.len() == LIMIT {
                if best
                    .last_key_value()
                    .is_some_and(|(worst, _)| *worst <= key)
                {
                    return;
                }
                best.pop_last();
            }
            best.insert(key, hit);
        };
        let mut hay = String::new();
        let diff_paths: BTreeSet<&str> = self
            .diffs
            .iter()
            .filter(|d| !self.transient_paths.contains(&d.path))
            .map(|d| d.path.as_str())
            .collect();

        for (file_idx, diff) in self.diffs.iter().enumerate() {
            if self.transient_paths.contains(&diff.path) {
                continue;
            }
            hay.clear();
            hay.push_str(&diff.path);
            hay.make_ascii_lowercase();
            if let Some(score) = fuzzy_score(&hay, &q) {
                offer(score + 200, Hit::File(file_idx));
            }
            if q.is_empty() && diff_paths.len() >= LIMIT {
                continue;
            }
            for (sym_idx, sym) in diff.symbols.iter().enumerate() {
                if sym.change == SymbolChange::Unchanged {
                    continue;
                }
                hay.clear();
                hay.push_str(&sym.name);
                hay.push(' ');
                hay.push_str(&sym.id);
                hay.push(' ');
                hay.push_str(&diff.path);
                hay.make_ascii_lowercase();
                if let Some(score) = fuzzy_score(&hay, &q) {
                    offer(score + 180, Hit::Symbol(file_idx, sym_idx));
                }
            }
        }

        if let Some(repo_files) = &self.repo_files_cache {
            for path in repo_files {
                if !diff_paths.contains(path.as_str()) {
                    hay.clear();
                    hay.push_str(path);
                    hay.make_ascii_lowercase();
                    if let Some(score) = fuzzy_score(&hay, &q) {
                        offer(score, Hit::Repo(path));
                    }
                }
            }
        }

        let hits: Vec<FileSearchHit> = best.into_values().map(|hit| match hit {
            Hit::File(file_idx) => {
                let diff = &self.diffs[file_idx];
                FileSearchHit::ChangedFile {
                    file_idx,
                    path: diff.path.clone(),
                    detail: format!("{} +{} -{}", diff.status.marker(), diff.added, diff.deleted),
                }
            }
            Hit::Symbol(file_idx, sym_idx) => {
                let diff = &self.diffs[file_idx];
                let sym = &diff.symbols[sym_idx];
                FileSearchHit::ChangedSymbol {
                    file_idx,
                    sym_idx,
                    file: diff.path.clone(),
                    symbol: sym.id.clone(),
                    line: sym.start_line,
                    detail: format!("{} {} +{} -{}", sym.kind, sym.change.code(), sym.added, sym.deleted),
                }
            }
            Hit::Repo(path) => FileSearchHit::RepoFile { path: path.to_string() },
        }).collect();

        let mut cache = self.quick_search_cache.borrow_mut();
        cache.file_key = Some(cache_key);
        cache.file_hits = hits.clone();
        hits
    }

    pub fn content_search_matches(
        &self,
        qs: &QuickSearchState,
    ) -> Vec<ContentMatch> {
        let needle = qs.query.trim();
        if needle.is_empty() {
            return Vec::new();
        }
        let cache_key = (
            qs.mode,
            qs.query.to_string(),
            qs.case_sensitive,
            qs.changed_only,
            self.active_file_idx,
            self.diffs.len(),
            self.transient_paths.len(),
        );
        if self
            .quick_search_cache
            .borrow()
            .content_key
            .as_ref()
            .is_some_and(|k| *k == cache_key)
        {
            return self.quick_search_cache.borrow().content_hits.clone();
        }

        let out = self.compute_content_search_matches(qs);
        let mut cache = self.quick_search_cache.borrow_mut();
        cache.content_key = Some(cache_key);
        cache.content_hits = out.clone();
        out
    }

    fn compute_content_search_matches(
        &self,
        qs: &QuickSearchState,
    ) -> Vec<ContentMatch> {
        let case_sensitive = qs.case_sensitive;
        let needle = qs.query.trim();
        if needle.is_empty() {
            return Vec::new();
        }
        let needle_lower = if case_sensitive {
            String::new()
        } else {
            needle.to_ascii_lowercase()
        };
        let line_matches = |text: &str| -> bool {
            if case_sensitive {
                text.contains(needle)
            } else {
                text.to_ascii_lowercase().contains(&needle_lower)
            }
        };

        let files = vcs::ReviewFiles::for_state(&self.repo, &self.state);
        let mut out = Vec::new();
        for (file_idx, file) in self.diffs.iter().enumerate() {
            let excluded = match qs.mode {
                SearchMode::Find => file_idx != self.active_file_idx,
                _ => self.transient_paths.contains(&file.path),
            };
            if file.binary || excluded {
                continue;
            }
            if qs.changed_only {
                for hunk in &file.hunks {
                    for line in &hunk.lines {
                        if !matches!(line.kind, DiffLineKind::Add | DiffLineKind::Delete) {
                            continue;
                        }
                        if line_matches(&line.text) {
                            let ln = line.new_line.or(line.old_line).unwrap_or(1);
                            out.push(ContentMatch {
                                file_idx,
                                file: file.path.clone(),
                                line: ln,
                                text: line.text.clone(),
                                is_changed_line: true,
                            });
                            if out.len() >= 300 {
                                return out;
                            }
                        }
                    }
                }
            } else {
                // Search one file at a time. Opening the overlay or finding the
                // first 300 matches need not populate every file's line cache.
                let cached = self.file_lines_cache.get(&file.path);
                let source = if cached.is_none() && file.status != FileStatus::Deleted {
                    files.text(&file.path).ok()
                } else {
                    None
                };
                if cached.is_some() || source.is_some() {
                    let lines = cached
                        .into_iter()
                        .flatten()
                        .map(String::as_str)
                        .chain(source.iter().flat_map(|s| s.lines()));
                    let mut changes = file
                        .hunks
                        .iter()
                        .flat_map(|h| &h.lines)
                        .filter(|l| l.kind == DiffLineKind::Add)
                        .filter_map(|l| l.new_line)
                        .peekable();
                    for (idx, text) in lines.enumerate() {
                        if line_matches(text) {
                            let ln = (idx + 1) as u32;
                            while changes.next_if(|n| *n < ln).is_some() {}
                            out.push(ContentMatch {
                                file_idx,
                                file: file.path.clone(),
                                line: ln,
                                text: text.to_owned(),
                                is_changed_line: changes.peek() == Some(&ln),
                            });
                            if out.len() >= 300 {
                                return out;
                            }
                        }
                    }
                } else {
                    for hunk in &file.hunks {
                        for line in &hunk.lines {
                            if line_matches(&line.text) {
                                let ln = line.new_line.or(line.old_line).unwrap_or(1);
                                out.push(ContentMatch {
                                    file_idx,
                                    file: file.path.clone(),
                                    line: ln,
                                    text: line.text.clone(),
                                    is_changed_line: matches!(
                                        line.kind,
                                        DiffLineKind::Add | DiffLineKind::Delete
                                    ),
                                });
                                if out.len() >= 300 {
                                    return out;
                                }
                            }
                        }
                    }
                }
            }
        }
        out
    }

    pub fn open_repo_file(&mut self, rel_path: &str, target_line: Option<u32>) {
        self.clear_selection();
        if let Some(idx) = self.diffs.iter().position(|d| d.path == rel_path) {
            if self.diffs[idx].muted {
                self.show_muted = true;
            }
            self.select_file_by_idx(idx);
            self.sync_rail_to_active_file();
            if let Some(ln) = target_line
                && !self.diffs[idx].binary
            {
                self.open_in_full_file_at(ln);
            } else {
                self.focus = Focus::Main;
            }
            return;
        }

        let bytes = if self.state.scope == DiffScope::PullRequest {
            vcs::read_review_file_bytes(&self.repo, &self.state, rel_path)
        } else {
            vcs::read_review_file_bytes(&self.repo, &self.state, rel_path)
                .or_else(|_| vcs::read_working_file_bytes(&self.repo, rel_path))
        };
        let bytes = match bytes {
            Ok(b) => b,
            Err(e) => {
                self.show_error(format!("Cannot open `{rel_path}`: {e}"));
                return;
            }
        };

        let (importance, _muted) = classify_file(rel_path);
        let file_sha = hex::encode(Sha256::digest(&bytes));
        let raster_fmt = crate::kitty::detect_image_format(rel_path, &bytes)
            .filter(|fmt| fmt.is_raster());

        if raster_fmt.is_some() || bytes.contains(&0) {
            self.insert_transient_binary_file(rel_path, importance, file_sha, bytes, raster_fmt);
            return;
        }

        let content = match String::from_utf8(bytes) {
            Ok(c) => c,
            Err(err) => {
                self.insert_transient_binary_file(
                    rel_path,
                    importance,
                    file_sha,
                    err.into_bytes(),
                    None,
                );
                return;
            }
        };

        let symbols = extract_symbols(rel_path, &content, &[]);
        let lines: Vec<String> = content.lines().map(str::to_string).collect();
        let highlights = FileHighlights::build(rel_path, &content);

        if self.kitty.cached_slot_count() > 0 {
            self.kitty.evict_all();
        }
        self.svg_preview_active = false;
        self.active_image_cache.borrow_mut().take();
        self.image_diff_mode = ImageDiffViewMode::Compare;
        self.image_viewport.reset();

        self.file_lines_cache.insert(rel_path.to_string(), lines);
        self.file_highlights_cache
            .insert(rel_path.to_string(), highlights);
        self.transient_paths.insert(rel_path.to_string());

        self.remember_position();
        let new_idx = self.diffs.len();
        self.diffs.push(FileDiff {
            path: rel_path.to_string(),
            old_path: None,
            status: FileStatus::Modified,
            importance,
            muted: false,
            binary: false,
            added: 0,
            deleted: 0,
            file_sha,
            hunks: Vec::new(),
            symbols,
        });

        self.active_file_idx = new_idx;
        self.sync_rail_to_active_file();
        if let Some(ln) = target_line {
            self.open_in_full_file_at(ln);
        } else {
            // Unchanged repo files have no diff hunks; open directly in FullFileDiff so
            // the full syntax-highlighted file is immediately readable (press 1 for Symbols).
            self.view_mode = ViewMode::FullFileDiff;
            self.diff_cursor = 0;
            self.focus = Focus::Main;
        }
        self.show_status(format!("Opened repo file `{rel_path}` (read-only view)."));
    }

    fn insert_transient_binary_file(
        &mut self,
        rel_path: &str,
        importance: crate::model::FileImportance,
        file_sha: String,
        bytes: Vec<u8>,
        raster_fmt: Option<crate::kitty::ImageFormat>,
    ) {
        if self.kitty.cached_slot_count() > 0 {
            self.kitty.evict_all();
        }
        self.svg_preview_active = false;
        self.active_image_cache.borrow_mut().take();
        self.image_diff_mode = ImageDiffViewMode::Compare;
        self.image_viewport.reset();
        self.transient_paths.insert(rel_path.to_string());

        let new_idx = self.diffs.len();
        self.diffs.push(FileDiff {
            path: rel_path.to_string(),
            old_path: None,
            status: FileStatus::Modified,
            importance,
            muted: false,
            binary: true,
            added: 0,
            deleted: 0,
            file_sha: file_sha.clone(),
            hunks: Vec::new(),
            symbols: Vec::new(),
        });

        let key = BinaryImageCacheKey {
            scope: self.state.scope,
            active_ref: self.state.active_ref(),
            path: rel_path.to_string(),
            status: FileStatus::Modified,
            file_sha,
            transient: true,
            svg_preview: false,
        };
        let image = raster_fmt.map(|format| {
            let new_bytes = (!bytes.is_empty()).then_some(bytes);
            let new_hash = new_bytes.as_deref().map(crate::kitty::hash_bytes);
            let new_dims = new_bytes
                .as_deref()
                .and_then(crate::kitty::probe_image_dimensions);
            ActiveBinaryImage {
                format,
                status: FileStatus::Modified,
                transient: true,
                old_bytes: None,
                new_bytes,
                old_hash: None,
                new_hash,
                old_dims: None,
                new_dims,
                load_error: None,
                pixel_diff: None,
                old_svg_png: None,
                new_svg_png: None,
            }
        });
        *self.active_image_cache.borrow_mut() = Some(BinaryImageCacheEntry { key, image });

        self.active_file_idx = new_idx;
        self.sync_rail_to_active_file();
        self.view_mode = ViewMode::FullFileDiff;
        self.diff_cursor = 0;
        self.focus = Focus::Main;
        let kind = if raster_fmt.is_some() {
            "repo image"
        } else {
            "binary file"
        };
        self.show_status(format!("Opened {kind} `{rel_path}` (read-only view)."));
    }

    fn activate_quick_search_item(&mut self, qs: &QuickSearchState, idx: usize) {
        match qs.mode {
            SearchMode::Files => {
                let hits = self.quick_file_hits(&qs.query);
                let Some(hit) = hits.get(idx).cloned() else {
                    self.overlay = Overlay::None;
                    return;
                };
                self.overlay = Overlay::None;
                self.push_jump_origin();
                match hit {
                    FileSearchHit::ChangedFile { file_idx, path, .. } => {
                        if self.diffs.get(file_idx).is_some_and(|d| d.muted) {
                            self.show_muted = true;
                        }
                        self.select_file_by_idx(file_idx);
                        self.sync_rail_to_active_file();
                        self.focus = Focus::Main;
                        self.show_status(format!("Opened {path}"));
                    }
                    FileSearchHit::ChangedSymbol {
                        file_idx,
                        sym_idx,
                        file,
                        symbol,
                        ..
                    } => {
                        if self.diffs.get(file_idx).is_some_and(|d| d.muted) {
                            self.show_muted = true;
                        }
                        self.select_file_by_idx(file_idx);
                        self.sync_rail_to_active_file();
                        self.symbol_index = sym_idx;
                        self.view_mode = ViewMode::SymbolDiff;
                        self.diff_cursor = 0;
                        self.focus = Focus::Main;
                        self.show_status(format!("Jumped to {file}::{symbol}"));
                    }
                    FileSearchHit::RepoFile { path } => {
                        self.open_repo_file(&path, None);
                    }
                }
            }
            SearchMode::Find | SearchMode::Content => {
                let matches =
                    self.content_search_matches(qs);
                let Some(chosen) = matches.get(idx).cloned() else {
                    self.overlay = Overlay::None;
                    return;
                };
                self.overlay = Overlay::None;
                self.last_content_matches = matches;
                self.active_match_idx = Some(idx);
                self.jump_to_content_match(&chosen, idx + 1, self.last_content_matches.len());
            }
        }
    }

    fn jump_to_content_match(&mut self, m: &ContentMatch, one_based_idx: usize, total: usize) {
        self.clear_selection();
        self.push_jump_origin();
        if let Some(file_idx) = self.diffs.iter().position(|d| d.path == m.file) {
            if self.diffs[file_idx].muted {
                self.show_muted = true;
            }
            self.select_file_by_idx(file_idx);
            self.sync_rail_to_active_file();
            self.open_in_full_file_at(m.line);
            self.show_status(format!(
                "Match {one_based_idx}/{total} · {}:{}",
                m.file, m.line
            ));
        }
    }

    pub fn step_content_match(&mut self, forward: bool) {
        if self.last_content_matches.is_empty() {
            self.show_status("No active search matches (press `/` to search changed files).".into());
            return;
        }
        let len = self.last_content_matches.len();
        let next_idx = match self.active_match_idx {
            Some(cur) => {
                if forward {
                    (cur + 1) % len
                } else if cur == 0 {
                    len - 1
                } else {
                    cur - 1
                }
            }
            None => 0,
        };
        self.active_match_idx = Some(next_idx);
        let chosen = self.last_content_matches[next_idx].clone();
        self.jump_to_content_match(&chosen, next_idx + 1, len);
    }

    fn handle_quick_search_key(&mut self, key: KeyEvent, mut qs: QuickSearchState) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        if (ctrl && matches!(key.code, KeyCode::Char('r') | KeyCode::Char('R')))
            || (alt && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')))
        {
            qs.case_sensitive = !qs.case_sensitive;
            qs.selected = 0;
            self.overlay = Overlay::QuickSearch(qs);
            return;
        }
        if (ctrl || alt) && matches!(key.code, KeyCode::Char('d') | KeyCode::Char('D')) {
            qs.changed_only = !qs.changed_only;
            qs.selected = 0;
            self.overlay = Overlay::QuickSearch(qs);
            return;
        }

        if qs.mode == SearchMode::Files {
            self.ensure_repo_files_cached();
        }
        let result_len = || match qs.mode {
            SearchMode::Files => self.quick_file_hits(&qs.query).len(),
            SearchMode::Find | SearchMode::Content => self
                .content_search_matches(&qs)
                .len(),
        };

        match key.code {
            KeyCode::Esc => {
                self.overlay = Overlay::None;
            }
            KeyCode::Tab => {
                qs.mode = match qs.mode {
                    SearchMode::Files => SearchMode::Content,
                    SearchMode::Find | SearchMode::Content => {
                        self.ensure_repo_files_cached();
                        SearchMode::Files
                    }
                };
                qs.selected = 0;
                self.overlay = Overlay::QuickSearch(qs);
            }
            KeyCode::Down => {
                let result_len = result_len();
                if result_len > 0 {
                    qs.selected = (qs.selected + 1).min(result_len - 1);
                }
                self.overlay = Overlay::QuickSearch(qs);
            }
            KeyCode::Up => {
                qs.selected = qs.selected.saturating_sub(1);
                self.overlay = Overlay::QuickSearch(qs);
            }
            KeyCode::Char('n') | KeyCode::Char('j') if ctrl => {
                let result_len = result_len();
                if result_len > 0 {
                    qs.selected = (qs.selected + 1).min(result_len - 1);
                }
                self.overlay = Overlay::QuickSearch(qs);
            }
            KeyCode::Char('p') | KeyCode::Char('k') if ctrl => {
                qs.selected = qs.selected.saturating_sub(1);
                self.overlay = Overlay::QuickSearch(qs);
            }
            KeyCode::Enter => {
                let idx = qs.selected.min(result_len().saturating_sub(1));
                self.activate_quick_search_item(&qs, idx);
            }
            _ => {
                if qs.query.edit(key) == Edit::Changed {
                    qs.selected = 0;
                }
                self.overlay = Overlay::QuickSearch(qs);
            }
        }
    }

    fn save_review(&self) -> Result<()> {
        if let Some(store) = &self.store {
            store.save(&self.state)?;
        }
        Ok(())
    }

    fn agent_disabled(&mut self) -> bool {
        if self.store.is_some() {
            return false;
        }
        self.show_status("Agent actions are disabled with --no-persist.".into());
        true
    }

    pub fn open_agent_picker(&mut self) {
        if self.agent_disabled() {
            return;
        }
        let self_block = self.review_block_id().map(str::to_string);
        let panes: Vec<AgentPane> = self
            .rex
            .as_ref()
            .and_then(|r| r.list_agent_panes().ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|p| self_block.as_deref() != Some(p.block_id.as_str()))
            .collect();
        let selected = self
            .state
            .rex
            .agent_block_id
            .as_deref()
            .and_then(|linked| panes.iter().position(|p| p.block_id == linked))
            .unwrap_or(0);
        self.batch.picking = matches!(self.overlay, Overlay::Preview { .. });
        self.overlay = Overlay::AgentPicker { selected, panes };
    }

    fn link_agent_pane(&mut self, pane: AgentPane) {
        if let Some(store) = &self.store
            && let Err(err) = store.mutate(self.state.id.as_str(), |disk| {
                anyhow::ensure!(disk.rex.agent_block_id == self.state.rex.agent_block_id
                    && !disk.threads.iter().any(|t| t.status == ThreadStatus::Queued),
                    "Agent changed or feedback queued. Refresh first.");
                disk.rex.agent_block_id = Some(pane.block_id.clone());
                Ok(())
            })
        {
            self.show_error(format!("Cannot link agent: {err}"));
            return;
        }
        let display = pane.display_name();
        if self
            .pending_paste_submit
            .as_ref()
            .is_some_and(|p| p.block_id != pane.block_id)
        {
            self.pending_paste_submit = None;
        }
        self.state.rex.agent_block_id = Some(pane.block_id.clone());
        self.linked_agent_label = Some(display.clone());
        self.linked_agent_gone = false;
        self.watch_agent();
        self.close_picker();
        self.show_status(format!(
            "Linked agent {} ({}).",
            display,
            pane.status.label()
        ));
    }

    pub fn flush_queued_threads(&mut self) {
        let submit = self.state.threads.iter().any(|t| t.status == ThreadStatus::Queued && t.wants_auto_submit());
        let queued_ids: Vec<ThreadId> = self
            .state
            .threads
            .iter()
            .filter(|t| t.status == ThreadStatus::Queued && t.wants_auto_submit() == submit)
            .map(|t| t.id.clone())
            .collect();
        if queued_ids.is_empty() {
            self.show_status("No queued threads to flush.".into());
            return;
        }
        self.overlay = Overlay::None;
        self.batch.picking = false;
        self.dispatch_thread_ids(queued_ids, submit);
    }

    fn handle_agent_picker_key(&mut self, key: KeyEvent, selected: usize, panes: Vec<AgentPane>) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('@') | KeyCode::Char('q') => {
                self.close_picker();
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if !panes.is_empty() {
                    self.overlay = Overlay::AgentPicker {
                        selected: (selected + 1).min(panes.len() - 1),
                        panes,
                    };
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.overlay = Overlay::AgentPicker {
                    selected: selected.saturating_sub(1),
                    panes,
                };
            }
            KeyCode::Char('f') => {
                self.flush_queued_threads();
            }
            KeyCode::Enter => {
                if let Some(pane) = panes.get(selected).cloned() {
                    self.link_agent_pane(pane);
                } else {
                    self.close_picker();
                }
            }
            _ => {}
        }
    }

    fn current_cursor_line_and_text(&self, file: &FileDiff) -> Option<(u32, String)> {
        match self.view_mode {
            ViewMode::SymbolTree => {
                let rows = self.symbol_tree_rows();
                match rows.get(self.symbol_row_cursor)? {
                    SymbolTreeRow::SymbolHeader { sym_idx, .. } => {
                        let sym = file.symbols.get(*sym_idx).filter(|s| !s.is_removed())?;
                        let line_text = self
                            .file_lines_cache
                            .get(&file.path)
                            .and_then(|lines| lines.get(sym.start_line.saturating_sub(1) as usize))
                            .cloned()
                            .unwrap_or_else(|| sym.signature.clone());
                        Some((sym.start_line, line_text))
                    }
                    SymbolTreeRow::CodeLine {
                        old_line,
                        new_line,
                        text,
                        ..
                    } => {
                        let ln = (*new_line).or(*old_line)?;
                        Some((ln, text.clone()))
                    }
                    _ => self.active_symbol().filter(|s| !s.is_removed()).map(|s| (s.start_line, s.signature.clone())),
                }
            }
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
                    let rows = self.split_diff_rows();
                    if let Some(SplitRow::Pair { left, right }) = rows.get(self.diff_cursor)
                        && let Some(side) = right.as_ref().or(left.as_ref())
                        && let Some(ln) = side.line_no
                    {
                        return Some((ln, side.text.clone()));
                    }
                } else {
                    let rows = self.diff_rows();
                    if let Some(DiffRow::Line {
                        old_line,
                        new_line,
                        text,
                        ..
                    }) = rows.get(self.diff_cursor)
                        && let Some(ln) = (*new_line).or(*old_line)
                    {
                        return Some((ln, text.clone()));
                    }
                }
                self.active_symbol().filter(|s| !s.is_removed()).map(|s| (s.start_line, s.signature.clone()))
            }
        }
    }

    fn lsp_definition_candidates(&self, file: &FileDiff) -> Option<(u32, Vec<(String, u32)>)> {
        let (line, line_text) = self.current_cursor_line_and_text(file)?;
        let mut candidates = extract_line_identifier_candidates(&line_text);
        if candidates.is_empty() {
            // Fall back to the first non-whitespace column so LSP can still inspect operators/macros.
            let col = line_text
                .char_indices()
                .find(|(_, ch)| !ch.is_whitespace())
                .map(|(idx, _)| line_text[..idx].encode_utf16().count() as u32)
                .unwrap_or(0);
            candidates.push((String::new(), col));
        }
        Some((line, candidates))
    }

    fn lsp_cursor_position(&self, file: &FileDiff) -> Option<(u32, u32)> {
        if self.view_mode == ViewMode::SymbolTree {
            let rows = self.symbol_tree_rows();
            if let Some(SymbolTreeRow::SymbolHeader { sym_idx, .. }) =
                rows.get(self.symbol_row_cursor)
                && let Some(sym) = file.symbols.get(*sym_idx).filter(|s| !s.is_removed())
            {
                let line_text = self
                    .file_lines_cache
                    .get(&file.path)
                    .and_then(|lines| lines.get(sym.start_line.saturating_sub(1) as usize))
                    .map(String::as_str)
                    .unwrap_or(sym.signature.as_str());
                if !sym.name.is_empty()
                    && let Some(pos) = line_text.find(&sym.name)
                {
                    let col = line_text[..pos].encode_utf16().count() as u32;
                    return Some((sym.start_line, col));
                }
            }
        }

        let (line, line_text) = self.current_cursor_line_and_text(file)?;
        if let Some((_, col)) = extract_line_identifier_candidates(&line_text).into_iter().next() {
            return Some((line, col));
        }
        let col = line_text
            .char_indices()
            .find(|(_, ch)| ch.is_ascii_alphabetic() || *ch == '_')
            .map(|(idx, _)| line_text[..idx].encode_utf16().count() as u32)
            .unwrap_or(0);
        Some((line, col))
    }

    fn handle_lsp_hover_key(&mut self, key: KeyEvent, info: HoverInfo, selected_ref: usize, scroll: usize) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('K') => {
                self.overlay = Overlay::None;
            }
            KeyCode::Char('d') => {
                self.overlay = Overlay::None;
                self.trigger_lsp_definition();
            }
            KeyCode::Char('j') | KeyCode::Down => self.scroll_overlay(1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll_overlay(-1),
            KeyCode::PageDown | KeyCode::PageUp => {
                let map = self.hit_map.borrow();
                let offset = scroll.min(map.hover_max_scroll);
                let scroll = if key.code == KeyCode::PageDown {
                    (offset + map.hover_page).min(map.hover_max_scroll)
                } else { offset.saturating_sub(map.hover_page) };
                self.overlay = Overlay::LspHover { info, selected_ref, scroll };
            }
            KeyCode::Enter => {
                if let Some(loc) = info.references.get(selected_ref).cloned() {
                    self.overlay = Overlay::None;
                    self.push_jump_origin();
                    self.open_repo_file(&loc.file, Some(loc.line));
                    self.show_status(format!(
                        "Jumped to LSP reference {}:{} (Ctrl+T to go back).",
                        loc.file, loc.line
                    ));
                } else {
                    self.overlay = Overlay::None;
                }
            }
            _ => {}
        }
    }

    fn handle_lsp_definitions_key(
        &mut self,
        key: KeyEvent,
        server_name: String,
        symbol_hint: String,
        locations: Vec<LspLocation>,
        selected: usize,
    ) {
        let count = locations.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.overlay = Overlay::None;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if count > 0 {
                    self.overlay = Overlay::LspDefinitions {
                        server_name,
                        symbol_hint,
                        locations,
                        selected: (selected + 1).min(count - 1),
                    };
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.overlay = Overlay::LspDefinitions {
                    server_name,
                    symbol_hint,
                    locations,
                    selected: selected.saturating_sub(1),
                };
            }
            KeyCode::Enter => {
                if let Some(loc) = locations.get(selected).cloned() {
                    self.overlay = Overlay::None;
                    self.push_jump_origin();
                    self.open_repo_file(&loc.file, Some(loc.line));
                    self.show_status(format!(
                        "Definition {}:{} (Ctrl+T to go back).",
                        loc.file, loc.line
                    ));
                } else {
                    self.overlay = Overlay::None;
                }
            }
            _ => {}
        }
    }

    fn open_scope_menu(&mut self) {
        let commits = vcs::list_recent_commits(&self.repo, 8).unwrap_or_default();
        let items = self.scope_menu_items(&commits);
        let selected = items
            .iter()
            .position(|item| match (item, self.state.scope) {
                (ScopeMenuItem::Branch { .. }, DiffScope::Branch) => true,
                (ScopeMenuItem::Uncommitted, DiffScope::Uncommitted) => true,
                (ScopeMenuItem::LastCommit, DiffScope::LastCommit) => true,
                (ScopeMenuItem::LastTurn, DiffScope::LastTurn) => true,
                (ScopeMenuItem::Interdiff, DiffScope::Interdiff) => true,
                (ScopeMenuItem::PickPullRequest, DiffScope::PullRequest) => true,
                (ScopeMenuItem::RecentCommit(c), DiffScope::Commit) => {
                    self.state.commit_ref.as_deref() == Some(c.sha.as_str())
                }
                _ => false,
            })
            .unwrap_or(0);
        self.overlay = Overlay::ScopeMenu { selected, commits };
    }

    fn open_branch_picker(&mut self) {
        let branches = vcs::list_branches(&self.repo).unwrap_or_default();
        self.overlay = Overlay::BranchPicker {
            selected: 0,
            filter: TextInput::default(),
            branches,
        };
    }

    fn open_commit_picker(&mut self) {
        let commits = vcs::list_recent_commits(&self.repo, 40).unwrap_or_default();
        self.overlay = Overlay::CommitPicker {
            selected: 0,
            endpoint: None,
            filter: TextInput::default(),
            commits,
        };
    }

    fn handle_scope_menu_key(&mut self, key: KeyEvent, selected: usize, commits: Vec<CommitInfo>) {
        let items = self.scope_menu_items(&commits);
        let count = items.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('v') | KeyCode::Char('q') => {
                self.overlay = Overlay::None;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if count > 0 {
                    self.overlay = Overlay::ScopeMenu {
                        selected: (selected + 1).min(count - 1),
                        commits,
                    };
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.overlay = Overlay::ScopeMenu {
                    selected: selected.saturating_sub(1),
                    commits,
                };
            }
            KeyCode::Enter => {
                if let Some(item) = items.get(selected).cloned() {
                    self.apply_scope_menu_item(item);
                }
            }
            _ => {}
        }
    }

    fn apply_scope_menu_item(&mut self, item: ScopeMenuItem) {
        match item {
            ScopeMenuItem::Branch { .. } => {
                self.overlay = Overlay::None;
                self.state.scope = DiffScope::Branch;
                let _ = self.save_review();
                self.reload_all(false);
                self.show_status(format!("Diff scope: {}", self.scope_pill_label()));
            }
            ScopeMenuItem::Uncommitted => {
                self.overlay = Overlay::None;
                self.state.scope = DiffScope::Uncommitted;
                let _ = self.save_review();
                self.reload_all(false);
                self.show_status("Diff scope: uncommitted".into());
            }
            ScopeMenuItem::LastCommit => {
                self.overlay = Overlay::None;
                self.state.scope = DiffScope::LastCommit;
                let _ = self.save_review();
                self.reload_all(false);
                self.show_status("Diff scope: last-commit".into());
            }
            ScopeMenuItem::LastTurn => {
                self.overlay = Overlay::None;
                self.state.scope = DiffScope::LastTurn;
                let _ = self.save_review();
                self.reload_all(false);
                self.show_status("Diff scope: last-turn".into());
            }
            ScopeMenuItem::Interdiff => {
                self.overlay = Overlay::None;
                self.state.scope = DiffScope::Interdiff;
                let _ = self.save_review();
                self.reload_all(false);
                self.show_status("Diff scope: interdiff".into());
            }
            ScopeMenuItem::PickBranch => {
                self.open_branch_picker();
            }
            ScopeMenuItem::PickCommit => {
                self.open_commit_picker();
            }
            ScopeMenuItem::PickPullRequest => {
                self.open_pr_picker();
            }
            ScopeMenuItem::RecentCommit(commit) => {
                self.select_commit_scope(&commit, None);
            }
        }
    }

    fn select_branch_base(&mut self, branch_name: String) {
        self.overlay = Overlay::None;
        self.state.base_ref = Some(branch_name.clone());
        self.state.scope = DiffScope::Branch;
        let _ = self.save_review();
        self.reload_all(false);
        self.show_status(format!("Comparing branch against `{branch_name}`."));
    }

    fn select_commit_scope(&mut self, head: &CommitInfo, base: Option<&CommitInfo>) {
        self.overlay = Overlay::None;
        self.state.commit_ref = Some(match base {
            Some(base) => format!("{}..{}", base.sha, head.sha),
            None => head.sha.clone(),
        });
        self.state.scope = DiffScope::Commit;
        let _ = self.save_review();
        self.reload_all(false);
        self.show_status(match base {
            Some(_) => format!("Comparing Git trees {}", self.short_commit_ref()),
            None => format!("Inspecting commit {} — {}", head.short_sha, head.subject),
        });
    }

    fn handle_branch_picker_key(
        &mut self,
        key: KeyEvent,
        selected: usize,
        mut filter: TextInput,
        branches: Vec<BranchInfo>,
    ) {
        let filtered_len = Self::filtered_branches(&branches, &filter).len();
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        match key.code {
            KeyCode::Esc => {
                self.overlay = Overlay::None;
            }
            KeyCode::Char('q') if filter.is_empty() && !ctrl => {
                self.overlay = Overlay::None;
            }
            KeyCode::Down => {
                let next = if filtered_len > 0 {
                    (selected + 1).min(filtered_len - 1)
                } else {
                    0
                };
                self.overlay = Overlay::BranchPicker {
                    selected: next,
                    filter,
                    branches,
                };
            }
            KeyCode::Up => {
                self.overlay = Overlay::BranchPicker {
                    selected: selected.saturating_sub(1),
                    filter,
                    branches,
                };
            }
            KeyCode::Char('j') if filter.is_empty() || ctrl => {
                let next = if filtered_len > 0 {
                    (selected + 1).min(filtered_len - 1)
                } else {
                    0
                };
                self.overlay = Overlay::BranchPicker {
                    selected: next,
                    filter,
                    branches,
                };
            }
            KeyCode::Char('k') if filter.is_empty() || ctrl => {
                self.overlay = Overlay::BranchPicker {
                    selected: selected.saturating_sub(1),
                    filter,
                    branches,
                };
            }
            KeyCode::Enter => {
                let filtered = Self::filtered_branches(&branches, &filter);
                if let Some(branch) = filtered.get(selected) {
                    let name = branch.name.clone();
                    self.select_branch_base(name);
                } else {
                    self.overlay = Overlay::None;
                }
            }
            _ => {
                let changed = filter.edit(key) == Edit::Changed;
                self.overlay = Overlay::BranchPicker {
                    selected: if changed { 0 } else { selected },
                    filter,
                    branches,
                };
            }
        }
    }

    fn handle_commit_picker_key(&mut self, key: KeyEvent) {
        let Overlay::CommitPicker { selected, filter, commits, endpoint } = &mut self.overlay else {
            return;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let filtered = Self::filtered_commits(commits, filter);
        let code = match key.code {
            KeyCode::Char('j') if filter.is_empty() || ctrl => KeyCode::Down,
            KeyCode::Char('k') if filter.is_empty() || ctrl => KeyCode::Up,
            other => other,
        };
        match code {
            KeyCode::Esc => self.overlay = Overlay::None,
            KeyCode::Char('q') if filter.is_empty() && !ctrl => self.overlay = Overlay::None,
            KeyCode::Down => {
                *selected = (*selected + 1).min(filtered.len().saturating_sub(1));
            }
            KeyCode::Up => {
                *selected = selected.saturating_sub(1);
            }
            KeyCode::Char(' ') if self.repo.vcs == crate::model::VcsKind::Git
                && (filter.is_empty() || ctrl) =>
            {
                if let Some(&(index, _)) = filtered.get(*selected) {
                    *endpoint = (*endpoint != Some(index)).then_some(index);
                }
            }
            KeyCode::Enter => {
                let idx = *selected;
                self.activate_overlay_item(idx);
            }
            _ => {
                if filter.edit(key) == Edit::Changed {
                    *selected = 0;
                }
            }
        }
    }

    fn toggle_unchanged_symbols(&mut self) {
        self.show_unchanged_symbols = !self.show_unchanged_symbols;
        let vis = self.visible_symbol_indices();
        if !vis.contains(&self.symbol_index)
            && let Some(&first) = vis.first()
        {
            self.symbol_index = first;
        }
        self.sync_symbol_row_cursor_to_symbol();
    }

    fn toggle_diff_layout(&mut self) {
        let cur_line = self.current_diff_cursor_line();
        let header = if cur_line.is_none() && self.view_mode != ViewMode::SymbolTree {
            self.header_at_cursor()
        } else {
            None
        };
        self.clear_selection();
        self.diff_layout = self.diff_layout.toggle();
        if let Some(target_ln) = cur_line {
            self.position_diff_cursor_at_line(target_ln);
        } else if let Some(idx) = header {
            self.focus_hunk(idx);
        } else {
            self.clamp_diff_cursor();
        }
    }

    fn current_diff_cursor_line(&self) -> Option<u32> {
        if let Some(hunk) = self.whole_file_hunk() {
            return (1..=hunk.lines.len())
                .contains(&self.diff_cursor)
                .then_some(self.diff_cursor as u32);
        }
        if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
            let rows = self.split_diff_rows();
            match rows.get(self.diff_cursor)? {
                SplitRow::Pair { left, right } => right
                    .as_ref()
                    .and_then(|s| s.line_no)
                    .or_else(|| left.as_ref().and_then(|s| s.line_no)),
                SplitRow::Full(_) => None,
            }
        } else {
            let rows = self.diff_rows();
            match rows.get(self.diff_cursor)? {
                DiffRow::Line {
                    old_line, new_line, ..
                } => (*new_line).or(*old_line),
                _ => None,
            }
        }
    }

    fn position_diff_cursor_at_line(&mut self, target_line: u32) {
        if let Some(hunk) = self.whole_file_hunk() {
            self.diff_cursor = if target_line as usize <= hunk.lines.len() {
                target_line as usize
            } else {
                0
            };
            return;
        }
        if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
            let rows = self.split_diff_rows();
            if let Some(idx) = rows
                .iter()
                .position(|r| matches!(r, SplitRow::Pair { right: Some(s), .. } if s.line_no == Some(target_line)))
                .or_else(|| {
                    rows.iter().position(|r| {
                        matches!(r, SplitRow::Pair { left: Some(s), .. } if s.line_no == Some(target_line))
                    })
                })
            {
                self.diff_cursor = idx;
                return;
            }
            self.diff_cursor = 0;
        } else {
            let rows = self.diff_rows();
            if let Some(idx) = rows
                .iter()
                .position(|r| matches!(r, DiffRow::Line { new_line, .. } if *new_line == Some(target_line)))
                .or_else(|| {
                    rows.iter().position(|r| {
                        matches!(r, DiffRow::Line { old_line, .. } if *old_line == Some(target_line))
                    })
                })
            {
                self.diff_cursor = idx;
                return;
            }
            self.diff_cursor = 0;
        }
    }

    pub fn open_in_full_file_at(&mut self, target_line: u32) {
        self.clear_selection();
        self.ensure_active_file_cached();
        let Some(file_path) = self.active_file().map(|f| f.path.clone()) else {
            return;
        };
        self.view_mode = ViewMode::FullFileDiff;
        self.focus = Focus::Main;

        self.reveal_line(target_line);
        // If the target line lives inside a collapsed context gap, auto-expand that gap.
        if self.whole_file_hunk().is_none()
            && let Some(gap_id) = self.diff_rows().iter().find_map(|r| match r {
                DiffRow::ContextGap { gap_id, new_start, line_count, .. }
                    if target_line >= *new_start
                        && target_line < new_start.saturating_add(*line_count as u32) => Some(gap_id.clone()),
                _ => None,
            })
        {
            self.expanded_gaps.insert(format!("{file_path}::{gap_id}"), usize::MAX);
        }

        self.position_diff_cursor_at_line(target_line);
        self.show_status(format!("Opened {file_path}:{target_line} in the file diff."));
    }

    /// Opens a deleted line, which only has an old line number, in the file diff.
    fn open_deleted_line_in_full_file(&mut self, target: u32) {
        self.clear_selection();
        self.ensure_active_file_cached();
        self.view_mode = ViewMode::FullFileDiff;
        self.focus = Focus::Main;
        let hunk = self.active_file().and_then(|file| {
            file.hunks.iter().position(|h| {
                h.lines.iter().any(|l| l.kind == DiffLineKind::Delete && l.old_line == Some(target))
            })
        });
        if let Some(idx) = hunk {
            self.set_hunk_fold(idx, false);
        }
        let row = if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
            self.split_diff_rows().iter().position(|r| matches!(r,
                SplitRow::Pair { left: Some(s), .. } if s.line_no == Some(target)))
        } else {
            self.diff_rows().iter().position(|r| matches!(r,
                DiffRow::Line { old_line, .. } if *old_line == Some(target)))
        };
        self.diff_cursor = row.unwrap_or(0);
    }

    fn handle_open_in_file(&mut self) {
        let Some(file) = self.active_file() else {
            return;
        };
        if self.view_mode != ViewMode::FullFileDiff
            && file.status != FileStatus::Deleted
            && let Some(sym) = self.active_symbol().filter(|s| s.is_removed())
        {
            let line = match self.symbol_tree_rows().get(self.symbol_row_cursor) {
                Some(SymbolTreeRow::CodeLine { old_line: Some(line), .. })
                    if self.view_mode == ViewMode::SymbolTree => *line,
                _ => sym.start_line,
            };
            self.open_deleted_line_in_full_file(line);
            return;
        }
        match self.view_mode {
            ViewMode::SymbolTree => {
                let rows = self.symbol_tree_rows();
                match rows.get(self.symbol_row_cursor) {
                    Some(SymbolTreeRow::CodeLine {
                        new_line, old_line, ..
                    }) => {
                        let ln = (*new_line).or(*old_line).unwrap_or(1);
                        self.open_in_full_file_at(ln);
                    }
                    Some(SymbolTreeRow::SymbolHeader { sym_idx, .. }) => {
                        if let Some(sym) = file.symbols.get(*sym_idx) {
                            self.open_in_full_file_at(sym.start_line);
                        }
                    }
                    _ => {
                        if let Some(sym) = self.active_symbol() {
                            self.open_in_full_file_at(sym.start_line);
                        } else {
                            self.view_mode = ViewMode::FullFileDiff;
                            self.focus = Focus::Main;
                            self.diff_cursor = 0;
                        }
                    }
                }
            }
            ViewMode::SymbolDiff => {
                let ln = self
                    .current_diff_cursor_line()
                    .or_else(|| self.active_symbol().map(|s| s.start_line))
                    .unwrap_or(1);
                self.open_in_full_file_at(ln);
            }
            ViewMode::FullFileDiff => {}
        }
    }

    fn expand_gap(&mut self, gap_id: &str, amount: usize) {
        let Some(file_path) = self.active_file().map(|f| f.path.clone()) else {
            return;
        };
        let key = format!("{file_path}::{gap_id}");
        let visible = self.expanded_gaps.entry(key).or_default();
        *visible = visible.saturating_add(amount);
        if amount != usize::MAX && gap_id != "before-hunk-0" {
            let remaining = if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
                self.split_diff_rows().iter().position(|row| matches!(row,
                    SplitRow::Full(DiffRow::ContextGap { gap_id: id, .. }) if id == gap_id))
            } else {
                self.diff_rows().iter().position(|row| matches!(row,
                    DiffRow::ContextGap { gap_id: id, .. } if id == gap_id))
            };
            if let Some(row) = remaining {
                self.diff_cursor = row;
            }
        }
        self.clear_selection();
        self.clamp_diff_cursor();
    }

    fn expand_gap_at_cursor(&mut self, amount: usize) {
        if !matches!(self.view_mode, ViewMode::SymbolDiff | ViewMode::FullFileDiff) {
            return;
        }
        let gap_id = if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
            match self.split_diff_rows().get(self.diff_cursor) {
                Some(SplitRow::Full(DiffRow::ContextGap { gap_id, .. })) => Some(gap_id.clone()),
                _ => None,
            }
        } else {
            match self.diff_rows().get(self.diff_cursor) {
                Some(DiffRow::ContextGap { gap_id, .. }) => Some(gap_id.clone()),
                _ => None,
            }
        };
        if let Some(id) = gap_id {
            self.expand_gap(&id, amount);
            self.show_status("Expanded unchanged context lines.".into());
        }
    }

    fn toggle_symbol_expanded(&mut self, sym_idx: usize) {
        self.ensure_active_file_cached();
        let Some(file) = self.active_file() else {
            return;
        };
        let Some(sym) = file.symbols.get(sym_idx) else {
            return;
        };
        let key = format!("{}::{}", file.path, sym.id);
        if !self.expanded_symbols.remove(&key) {
            self.expanded_symbols.insert(key);
        }
        self.symbol_index = sym_idx;
        self.sync_symbol_row_cursor_to_symbol();
    }

    fn collapse_symbol_and_focus_header(&mut self, sym_idx: usize) {
        let Some(file) = self.active_file() else {
            return;
        };
        let Some(sym) = file.symbols.get(sym_idx) else {
            return;
        };
        let key = format!("{}::{}", file.path, sym.id);
        self.expanded_symbols.remove(&key);
        self.symbol_index = sym_idx;
        self.sync_symbol_row_cursor_to_symbol();
    }

    fn toggle_folder_collapsed(&mut self, key: &str) {
        if !self.collapsed_folders.remove(key) {
            self.collapsed_folders.insert(key.to_string());
        }
        self.clamp_rail_index();
        let entries = self.rail_entries();
        self.display
            .set_natural_width(self.natural_rail_width_for_entries(&entries));
    }

    fn handle_left(&mut self) {
        match self.focus {
            Focus::FileRail => {
                let entries = self.rail_entries();
                match entries.get(self.rail_index).cloned() {
                    Some(RailEntry::Folder {
                        key,
                        collapsed: false,
                        ..
                    }) => {
                        self.collapsed_folders.insert(key);
                    }
                    Some(RailEntry::Folder {
                        depth,
                        collapsed: true,
                        ..
                    }) => {
                        if depth > 0
                            && let Some(parent_idx) = entries[..self.rail_index]
                                .iter()
                                .rposition(|e| matches!(e, RailEntry::Folder { depth: d, .. } if *d < depth))
                        {
                            self.rail_index = parent_idx;
                        }
                    }
                    Some(RailEntry::File { depth, .. }) => {
                        if depth > 0
                            && let Some(parent_idx) = entries[..self.rail_index].iter().rposition(|e| {
                                matches!(e, RailEntry::Folder { depth: d, .. } if *d < depth)
                                    || matches!(e, RailEntry::MutedHeader(_))
                            })
                        {
                            self.rail_index = parent_idx;
                        }
                    }
                    Some(RailEntry::MutedHeader(_)) => {
                        self.show_muted = false;
                    }
                    Some(RailEntry::Gap) | None => {}
                }
            }
            Focus::Main if self.view_mode != ViewMode::SymbolTree => {
                if !self.fold_at_cursor(Fold::Collapse) && self.is_rail_visible(self.last_width) {
                    self.focus = Focus::FileRail;
                }
            }
            Focus::Main => {
                let rows = self.symbol_tree_rows();
                match rows.get(self.symbol_row_cursor) {
                    Some(SymbolTreeRow::SymbolHeader {
                        sym_idx,
                        expanded: true,
                    }) => {
                        let idx = *sym_idx;
                        self.collapse_symbol_and_focus_header(idx);
                    }
                    Some(
                        SymbolTreeRow::CodeLine { sym_idx, .. }
                        | SymbolTreeRow::ThreadHeader { sym_idx, .. }
                        | SymbolTreeRow::ThreadBody { sym_idx, .. }
                        | SymbolTreeRow::ThreadSuggestion { sym_idx, .. }
                        | SymbolTreeRow::ThreadReply { sym_idx, .. },
                    ) => {
                        let idx = *sym_idx;
                        self.collapse_symbol_and_focus_header(idx);
                    }
                    _ => {
                        if self.is_rail_visible(self.last_width) {
                            self.focus = Focus::FileRail;
                        }
                    }
                }
            }
        }
    }

    fn handle_right(&mut self) {
        match self.focus {
            Focus::FileRail => {
                let entries = self.rail_entries();
                match entries.get(self.rail_index).cloned() {
                    Some(RailEntry::Folder {
                        key,
                        collapsed: true,
                        ..
                    }) => {
                        self.toggle_folder_collapsed(&key);
                    }
                    Some(RailEntry::Folder {
                        collapsed: false, ..
                    }) => {
                        self.focus = Focus::Main;
                    }
                    Some(RailEntry::MutedHeader(_)) => {
                        if !self.show_muted {
                            self.show_muted = true;
                        } else {
                            self.focus = Focus::Main;
                        }
                    }
                    Some(RailEntry::File { file_idx, .. }) => {
                        self.select_file_by_idx(file_idx);
                        self.focus = Focus::Main;
                    }
                    Some(RailEntry::Gap) | None => {}
                }
            }
            Focus::Main if self.view_mode != ViewMode::SymbolTree => {
                self.fold_at_cursor(Fold::Expand);
            }
            Focus::Main => {
                let rows = self.symbol_tree_rows();
                match rows.get(self.symbol_row_cursor) {
                    Some(SymbolTreeRow::SymbolHeader {
                        sym_idx,
                        expanded: false,
                    }) => {
                        let idx = *sym_idx;
                        self.toggle_symbol_expanded(idx);
                    }
                    Some(SymbolTreeRow::UnchangedToggle { .. }) => {
                        self.toggle_unchanged_symbols();
                    }
                    _ => {}
                }
            }
        }
    }

    fn jump_hunk(&mut self, forward: bool) {
        let from_diff = self.view_mode == ViewMode::FullFileDiff;
        self.clear_selection();
        self.view_mode = ViewMode::FullFileDiff;
        self.focus = Focus::Main;
        let positions: Vec<_> = self.hunk_headers().into_iter().map(|(row, _)| row).collect();
        if positions.is_empty() {
            self.show_status("No hunks in this file.".into());
            return;
        }
        self.diff_cursor = if from_diff {
            next_wrapping_pos(&positions, self.diff_cursor, forward)
        } else if forward {
            positions[0]
        } else {
            positions[positions.len() - 1]
        };
    }

    fn jump_thread(&mut self, forward: bool) {
        if self.inline_threads.hidden {
            self.show_status("Inline threads hidden".into());
            return;
        }
        match self.view_mode {
            ViewMode::SymbolTree => {
                let rows = self.symbol_tree_rows();
                let header_positions: Vec<usize> = rows
                    .iter()
                    .enumerate()
                    .filter_map(|(i, r)| matches!(r, SymbolTreeRow::ThreadHeader { .. }).then_some(i))
                    .collect();

                if !header_positions.is_empty() {
                    let next = next_wrapping_pos(&header_positions, self.symbol_row_cursor, forward);
                    self.set_symbol_row_cursor(next);
                    self.focus = Focus::Main;
                    return;
                }

                // Fallback: jump to symbols that own threads even if currently collapsed.
                let Some(file) = self.active_file() else {
                    return;
                };
                let sym_positions: Vec<usize> = rows
                    .iter()
                    .enumerate()
                    .filter_map(|(i, r)| {
                        if let SymbolTreeRow::SymbolHeader { sym_idx, .. } = r
                            && let Some(sym) = file.symbols.get(*sym_idx)
                            && !self.threads_for_symbol(file, sym).is_empty()
                        {
                            Some(i)
                        } else {
                            None
                        }
                    })
                    .collect();
                if !sym_positions.is_empty() {
                    let next = next_wrapping_pos(&sym_positions, self.symbol_row_cursor, forward);
                    self.set_symbol_row_cursor(next);
                    self.focus = Focus::Main;
                    self.show_status("Jumped to symbol with thread (Enter/l to expand).".into());
                } else {
                    self.show_status("No threads in current view.".into());
                }
            }
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                let positions: Vec<usize> =
                    if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
                        self.split_diff_rows()
                            .iter()
                            .enumerate()
                            .filter_map(|(i, r)| {
                                matches!(r, SplitRow::Full(DiffRow::ThreadHeader { .. }))
                                    .then_some(i)
                            })
                            .collect()
                    } else {
                        self.diff_rows()
                            .iter()
                            .enumerate()
                            .filter_map(|(i, r)| {
                                matches!(r, DiffRow::ThreadHeader { .. }).then_some(i)
                            })
                            .collect()
                    };

                if positions.is_empty() {
                    self.show_status("No threads in current view.".into());
                } else {
                    self.diff_cursor = next_wrapping_pos(&positions, self.diff_cursor, forward);
                    self.focus = Focus::Main;
                }
            }
        }
    }

    fn toggle_narrow_view(&mut self) {
        let has_symbols = self.active_file().is_some_and(|f| !f.symbols.is_empty());
        self.view_mode = match self.view_mode {
            ViewMode::SymbolTree => ViewMode::FullFileDiff,
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                if has_symbols {
                    ViewMode::SymbolTree
                } else {
                    ViewMode::FullFileDiff
                }
            }
        };
        self.diff_cursor = 0;
    }

    fn scroll_brief(&mut self, delta: isize) {
        let max_scroll = self.hit_map.borrow().brief_max_scroll;
        if max_scroll == 0 {
            self.brief_scroll = 0;
            return;
        }
        let next = if delta >= 0 {
            self.brief_scroll.saturating_add(delta as usize).min(max_scroll)
        } else {
            self.brief_scroll.saturating_sub(delta.unsigned_abs())
        };
        self.brief_scroll = next;
    }

    fn scroll_composer(&mut self, delta: isize) {
        let max_scroll = self.hit_map.borrow().composer_max_scroll;
        let Some(comp) = self.composer.as_mut() else {
            return;
        };
        if max_scroll == 0 {
            comp.scroll = None;
            return;
        }
        let cur = comp.scroll.unwrap_or(max_scroll).min(max_scroll);
        let next = if delta >= 0 {
            cur.saturating_add(delta as usize).min(max_scroll)
        } else {
            cur.saturating_sub(delta.unsigned_abs())
        };
        if next >= max_scroll {
            comp.scroll = None;
        } else {
            comp.scroll = Some(next);
        }
    }

    fn handle_composer_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                if self.keep_composer() {
                    self.show_status("Cancelled comment · U to recover".into());
                }
            }
            KeyCode::Tab => {
                if let Some(comp) = self.composer.as_mut()
                    && let ComposerMode::NewThread { intent, .. } = &mut comp.mode
                {
                    *intent = intent.cycle();
                    if *intent != ThreadIntent::Suggestion {
                        comp.active_field = ComposerField::Body;
                    }
                    comp.scroll = None;
                }
            }
            KeyCode::Down | KeyCode::Up => {
                let down = key.code == KeyCode::Down;
                let width = self.hit_map.borrow().composer_width;
                if let Some(comp) = self.composer.as_mut() {
                    let label = comp.active_label().width();
                    let moved = comp.current_buffer_mut().move_row(down, width, label);
                    if !moved && comp.is_suggestion() {
                        comp.active_field = if down {
                            ComposerField::Suggestion
                        } else {
                            ComposerField::Body
                        };
                    }
                    comp.scroll = None;
                }
            }
            KeyCode::PageDown => {
                self.scroll_composer(4);
            }
            KeyCode::PageUp => {
                self.scroll_composer(-4);
            }
            _ if input::inserts_newline(key) => {
                if let Some(comp) = &mut self.composer {
                    comp.current_buffer_mut().insert("\n");
                    comp.scroll = None;
                }
            }
            KeyCode::Char('s' | 'S') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.submit_composer(true);
            }
            KeyCode::Enter => {
                let send_now = key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
                self.submit_composer(send_now);
            }
            _ => {
                if let Some(comp) = self.composer.as_mut()
                    && comp.current_buffer_mut().edit(key) != Edit::Ignored
                {
                    comp.scroll = None;
                }
            }
        }
    }

    fn submit_composer(&mut self, send_now: bool) {
        let Some(comp) = self.composer.take() else {
            return;
        };
        let mut body = comp.body.trim().to_string();
        if body.is_empty() {
            if comp.is_suggestion() && !comp.suggestion.trim().is_empty() {
                body = DEFAULT_SUGGESTION_COMMENT.to_string();
            } else {
                self.composer = Some(ComposerState {
                    needs_text: true,
                    ..comp
                });
                return;
            }
        }

        match comp.mode {
            ComposerMode::NewThread { anchor, intent, .. } => {
                let suggestion = if intent == ThreadIntent::Suggestion
                    && !comp.suggestion.trim().is_empty()
                {
                    Some(comp.suggestion.to_string())
                } else {
                    None
                };
                let tid = if let Some(id) = &comp.editing {
                    let Some(thread) = self.state.threads.iter_mut()
                        .find(|t| t.id == *id && t.status == ThreadStatus::Draft)
                    else {
                        self.show_status("Draft no longer available.".into());
                        return;
                    };
                    thread.body = body;
                    thread.intent = intent;
                    thread.suggestion = suggestion;
                    id.clone()
                } else {
                    let note = comp.recovered_note.or_else(|| if self.batch.included.is_none() { self.state.pending_note() } else { None });
                    let id = store::add_thread(&mut self.state, anchor, intent, body, suggestion);
                    self.state.threads.last_mut().unwrap().review_note = note;
                    id
                };
                self.clear_selection();
                match self.save_review() {
                    Ok(()) => {
                        if self.store.is_none() {
                            self.show_status(format!("Draft {tid} kept in memory only. Agent disabled."));
                        } else if send_now {
                            self.dispatch_thread_ids(vec![tid], true);
                        } else {
                            self.show_status(format!(
                                "Saved draft {tid} [{}] · p preview",
                                intent.label()
                            ));
                        }
                    }
                    Err(e) => {
                        self.show_error(format!("Failed to save thread: {e}"));
                    }
                }
            }
            ComposerMode::ReopenThread { thread_id } => {
                match store::reopen_thread(&mut self.state, &thread_id, body) {
                    Ok(()) => match self.save_review() {
                        Ok(()) => {
                            if self.store.is_none() {
                                self.show_status(format!(
                                    "Reopened {thread_id} in memory only. Agent disabled."
                                ));
                            } else if send_now {
                                self.dispatch_thread_ids(vec![ThreadId(thread_id)], true);
                            } else {
                                self.show_status(format!(
                                    "Reopened {thread_id} · p preview"
                                ));
                            }
                        }
                        Err(e) => {
                            self.show_error(format!("Failed to save reopen: {e}"));
                        }
                    },
                    Err(e) => {
                        self.show_error(format!("Cannot reopen {thread_id}: {e}"));
                    }
                }
            }
        }
    }

    fn change_draft(&mut self, selected: usize, delete: bool) {
        let Some(thread) = self.state.threads.get(selected) else { return };
        if thread.status != ThreadStatus::Draft {
            self.show_status("Only unsent drafts can be edited or deleted.".into());
            return;
        }
        let mut comp = ComposerState::new_thread(thread.anchor.clone(), thread.intent, None);
        comp.body = thread.body.as_str().into();
        comp.suggestion = thread.suggestion.clone().unwrap_or_default().into();
        self.overlay = Overlay::None;
        if delete {
            comp.recovered_note.clone_from(&thread.review_note);
            let before = self.state.threads.clone();
            let removed = self.state.threads.remove(selected);
            if let Err(err) = self.save_batch_edits(&before) {
                self.state.threads.insert(selected, removed);
                self.show_error(format!("Could not delete draft: {err}"));
                return;
            }
            self.batch.forget(&removed.id);
            self.recoverable = Some(comp);
            self.show_status(format!("Deleted draft {} · U to recover", removed.id));
        } else {
            comp.editing = Some(thread.id.clone());
            self.jump_to_thread(&thread.clone());
            self.composer = Some(comp);
        }
    }

    fn copy_review(&mut self) {
        let drafts: Vec<_> = self.selected_drafts().collect();
        if drafts.is_empty() {
            self.show_status("No pending threads to copy.".into());
            return;
        }
        let prompt = agent::build_dispatch_prompt_with_verdict(
            &self.state,
            &drafts,
            DispatchMode::Inline,
            self.batch.verdict,
        );
        let count = drafts.len();
        match RexClient::copy_to_clipboard(&prompt) {
            Ok(()) => self.show_status(format!("Copied {} · drafts kept", render::plural(count, "comment"))),
            Err(err) => self.show_error(format!("Could not copy review: {err}")),
        }
    }

    fn handle_threads_overlay_key(&mut self, key: KeyEvent, selected: usize, scroll: usize) {
        match key.code {
            KeyCode::Char('e') => self.change_draft(selected, false),
            KeyCode::Delete | KeyCode::Char('D') => self.change_draft(selected, true),
            KeyCode::Char('G') => self.toggle_thread_visibility(selected),
            KeyCode::Char('p') => self.open_preview(),
            KeyCode::Char('y') => self.copy_review(),
            KeyCode::Esc | KeyCode::Char('d') | KeyCode::Char('q') => {
                self.overlay = Overlay::None;
            }
            KeyCode::Char('s') => {
                self.overlay = Overlay::None;
                self.dispatch_pending_threads(false);
            }
            KeyCode::Char('S') => {
                self.overlay = Overlay::None;
                self.dispatch_pending_threads(true);
            }
            KeyCode::Char('j') | KeyCode::Down => self.scroll_overlay(1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll_overlay(-1),
            KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End => {
                let map = self.hit_map.borrow();
                let max = map.thread_max_scroll;
                let offset = scroll.min(max);
                let scroll = match key.code {
                    KeyCode::PageUp => offset.saturating_sub(map.thread_page),
                    KeyCode::PageDown => (offset + map.thread_page).min(max),
                    KeyCode::Home => 0,
                    _ => max,
                };
                self.overlay = Overlay::Threads { selected, scroll };
            }
            KeyCode::Enter => {
                if let Some(thread) = self.state.threads.get(selected).cloned() {
                    self.overlay = Overlay::None;
                    self.jump_to_thread(&thread);
                }
            }
            KeyCode::Char('a') => {
                if let Some(tid) = self
                    .state
                    .threads
                    .get(selected)
                    .map(|t| t.id.as_str().to_string())
                {
                    self.resolve_inline_thread(&tid);
                }
            }
            KeyCode::Char('R') => {
                if let Some(tid) = self
                    .state
                    .threads
                    .get(selected)
                    .map(|t| t.id.as_str().to_string())
                {
                    self.overlay = Overlay::None;
                    self.jump_to_thread(&self.state.threads[selected].clone());
                    self.composer = Some(ComposerState::reopen(tid));
                }
            }
            _ => {}
        }
    }

    pub fn jump_to_thread(&mut self, thread: &ReviewThread) {
        self.push_jump_origin();
        if let Some(idx) = self.diffs.iter().position(|d| d.path == thread.anchor.file) {
            if self.diffs[idx].muted {
                self.show_muted = true;
            }
            self.reveal_test(idx);
            self.remember_position();
            self.active_file_idx = idx;
            self.sync_rail_to_active_file();
            self.ensure_active_file_cached();

            self.reveal_line(thread.anchor.end_line);
            if let Some(sym_path) = thread.anchor.symbol_path.as_deref()
                && let Some(sym_idx) = self.diffs[idx]
                    .symbols
                    .iter()
                    .position(|s| s.id == sym_path)
            {
                self.symbol_index = sym_idx;
                self.view_mode = ViewMode::SymbolDiff;
            } else {
                self.view_mode = ViewMode::FullFileDiff;
            }

            if self.inline_threads.hidden {
                if thread.anchor.kind == AnchorKind::Hunk
                    && let Some(i) = self.diffs[idx].hunks.iter().position(|h| h.hash == thread.anchor.hunk_hash)
                {
                    self.focus_hunk(i);
                } else {
                    self.position_diff_cursor_at_line(thread.anchor.end_line);
                }
            } else if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
                let rows = self.split_diff_rows();
                self.diff_cursor = rows
                    .iter()
                    .position(|r| r.thread_id() == Some(thread.id.as_str()))
                    .unwrap_or(0);
            } else {
                let rows = self.diff_rows();
                self.diff_cursor = rows
                    .iter()
                    .position(|r| r.thread_id() == Some(thread.id.as_str()))
                    .unwrap_or(0);
            }
            self.focus = Focus::Main;
            self.show_status(format!(
                "Jumped to {} ({})",
                thread.id, thread.anchor.location()
            ));
        } else {
            self.show_status(format!(
                "File `{}` not in current diff scope.",
                thread.anchor.file
            ));
        }
    }

    fn move_cursor(&mut self, delta: isize) {
        match self.focus {
            Focus::FileRail => self.scroll_rail(delta),
            Focus::Main => self.scroll_main(delta),
        }
    }

    fn move_cursor_top(&mut self) {
        match self.focus {
            Focus::FileRail => {
                self.rail_index = 0;
                if let Some(RailEntry::File { file_idx, .. }) = self.rail_entries().first() {
                    self.select_file_by_idx(*file_idx);
                }
            }
            Focus::Main => match self.view_mode {
                ViewMode::SymbolTree => self.set_symbol_row_cursor(0),
                ViewMode::SymbolDiff | ViewMode::FullFileDiff => self.diff_cursor = 0,
            },
        }
    }

    fn move_cursor_bottom(&mut self) {
        match self.focus {
            Focus::FileRail => {
                let entries = self.rail_entries();
                if !entries.is_empty() {
                    self.rail_index = entries.len() - 1;
                    if let Some(RailEntry::File { file_idx, .. }) = entries.get(self.rail_index) {
                        self.select_file_by_idx(*file_idx);
                    }
                }
            }
            Focus::Main => match self.view_mode {
                ViewMode::SymbolTree => {
                    let len = self.symbol_tree_rows().len();
                    if len > 0 {
                        self.set_symbol_row_cursor(len - 1);
                    }
                }
                ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                    let len = self.active_diff_row_count();
                    self.diff_cursor = len.saturating_sub(1);
                }
            },
        }
    }

    fn step_active_file(&mut self, delta: isize) {
        let file_index = |entry: &RailEntry| match entry {
            RailEntry::File { file_idx, .. } => Some(*file_idx),
            _ => None,
        };
        let visible: Vec<_> = self
            .rail_entries()
            .iter()
            .filter_map(file_index)
            .collect();
        if visible.is_empty() {
            return;
        }

        let next = if let Some(pos) = visible.iter().position(|&idx| idx == self.active_file_idx) {
            visible.get(apply_delta(pos, delta, visible.len())).copied()
        } else {
            // The active file can remain open when its folder is collapsed or
            // a filter hides it. Use its unfiltered position as the anchor.
            let ordered: Vec<_> = self
                .build_rail_entries(true)
                .iter()
                .filter_map(file_index)
                .collect();
            let Some(pos) = ordered.iter().position(|&idx| idx == self.active_file_idx) else {
                return;
            };
            let visible: BTreeSet<_> = visible.into_iter().collect();
            if delta < 0 {
                ordered[..pos]
                    .iter()
                    .rfind(|idx| visible.contains(idx))
                    .copied()
            } else {
                ordered[pos + 1..]
                    .iter()
                    .find(|idx| visible.contains(idx))
                    .copied()
            }
        };

        if let Some(next) = next.filter(|&idx| idx != self.active_file_idx) {
            self.select_file_by_idx(next);
            self.sync_rail_to_active_file();
        }
    }

    fn select_file_by_idx(&mut self, file_idx: usize) {
        self.reveal_test(file_idx);
        if self.active_file_idx == file_idx {
            self.ensure_active_file_cached();
            return;
        }
        if self.kitty.cached_slot_count() > 0 {
            self.kitty.evict_all();
        }
        self.remember_position();
        self.svg_preview_active = false;
        self.active_image_cache.borrow_mut().take();
        self.image_diff_mode = ImageDiffViewMode::Compare;
        self.image_viewport.reset();
        self.active_file_idx = file_idx;
        self.code_offset = 0;
        self.diff_cursor = 0;
        self.ensure_active_file_cached();

        let has_symbols = self.active_file().is_some_and(|f| !f.symbols.is_empty());
        let prefers_symbol_tree = self.active_file().is_some_and(file_prefers_symbol_tree);
        if prefers_symbol_tree {
            self.select_first_changed_symbol();
            if self.view_mode == ViewMode::SymbolDiff {
                self.view_mode = ViewMode::SymbolTree;
            }
        } else {
            if has_symbols {
                self.select_first_changed_symbol();
            } else {
                self.symbol_index = 0;
                self.symbol_row_cursor = 0;
            }
            self.view_mode = ViewMode::FullFileDiff;
        }
        self.restore_position();
    }

    fn handle_enter(&mut self) {
        if self.focus == Focus::Main && self.toggle_resolved_thread() {
            return;
        }
        match self.focus {
            Focus::FileRail => {
                let entries = self.rail_entries();
                match entries.get(self.rail_index).cloned() {
                    Some(RailEntry::Folder { key, .. }) => {
                        self.toggle_folder_collapsed(&key);
                    }
                    Some(RailEntry::MutedHeader(_)) => {
                        self.show_muted = !self.show_muted;
                    }
                    Some(RailEntry::File { file_idx, .. }) => {
                        self.select_file_by_idx(file_idx);
                        self.focus = Focus::Main;
                    }
                    Some(RailEntry::Gap) | None => {}
                }
            }
            Focus::Main => match self.view_mode {
                ViewMode::SymbolTree => {
                    let rows = self.symbol_tree_rows();
                    match rows.get(self.symbol_row_cursor) {
                        Some(SymbolTreeRow::SymbolHeader { sym_idx, .. }) => {
                            let idx = *sym_idx;
                            self.toggle_symbol_expanded(idx);
                        }
                        Some(SymbolTreeRow::CodeLine {
                            new_line, old_line, ..
                        }) => {
                            let ln = (*new_line).or(*old_line).unwrap_or(1);
                            self.open_in_full_file_at(ln);
                        }
                        Some(SymbolTreeRow::UnchangedToggle { .. }) => {
                            self.toggle_unchanged_symbols();
                        }
                        _ => {}
                    }
                }
                ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                    if !self.fold_at_cursor(Fold::Toggle) {
                        self.expand_gap_at_cursor(usize::MAX);
                    }
                }
            },
        }
    }

    fn set_file_reviewed_state(&mut self, file_idx: usize, mark: bool) {
        self.resolve_hash(file_idx);
        self.progress.take();
        let file = &self.diffs[file_idx];
        let file_key = review_key(&file.path, None);
        if mark {
            self.state.mark_reviewed(file_key, file.file_sha.clone());
            for sym in file
                .symbols
                .iter()
                .filter(|s| s.change != SymbolChange::Unchanged)
            {
                let key = review_key(&file.path, Some(&sym.id));
                self.state.mark_reviewed(key, sym.span_hash.clone());
            }
        } else {
            self.state.unmark_reviewed(&file_key);
            for sym in file
                .symbols
                .iter()
                .filter(|s| s.change != SymbolChange::Unchanged)
            {
                let key = review_key(&file.path, Some(&sym.id));
                self.state.unmark_reviewed(&key);
            }
        }
    }

    fn toggle_file_reviewed_and_save(&mut self, file_idx: usize) {
        let Some(file) = self.diffs.get(file_idx) else {
            return;
        };
        if self.test_hidden(file) { return; }
        let now_reviewed = !self.is_file_reviewed(file);
        self.set_file_reviewed_state(file_idx, now_reviewed);
        let file = &self.diffs[file_idx];
        match self.save_review() {
            Ok(()) => {
                self.show_status(if now_reviewed {
                    format!("Marked `{}` reviewed.", file.path)
                } else {
                    format!("Unmarked `{}`.", file.path)
                });
                self.after_mark(now_reviewed);
            }
            Err(e) => {
                self.show_error(format!("Failed to persist review mark: {e}"));
            }
        }
    }

    fn toggle_folder_reviewed_and_save(&mut self, folder_key: &str) {
        let group = RAIL_GROUPS.iter().position(|(key, _)| *key == folder_key);
        let prefix = format!("{folder_key}/");
        let visible: Vec<usize> = (0..self.diffs.len())
            .filter(|&idx| !self.diffs[idx].muted && self.passes_filters(&self.diffs[idx]))
            .collect();
        let (files, name) = match group {
            Some(i) => (
                self.rail_groups(&visible).map_or_else(Vec::new, |mut groups| groups[i].split_off(0)),
                RAIL_GROUPS[i].1.to_owned(),
            ),
            None => (
                visible.into_iter().filter(|&i| self.diffs[i].path.starts_with(&prefix)).collect(),
                prefix,
            ),
        };
        if files.is_empty() {
            return;
        }
        let mark = !files
            .iter()
            .all(|&idx| self.is_file_reviewed(&self.diffs[idx]));
        for &idx in &files {
            self.set_file_reviewed_state(idx, mark);
        }
        match self.save_review() {
            Ok(()) => {
                self.show_status(if mark {
                    format!("Marked `{name}` ({} files) reviewed.", files.len())
                } else {
                    format!("Unmarked `{name}` ({} files).", files.len())
                });
                self.after_mark(mark);
            }
            Err(e) => {
                self.show_error(format!("Failed to persist review mark: {e}"));
            }
        }
    }

    fn toggle_reviewed(&mut self) {
        if self.focus == Focus::FileRail {
            let entries = self.rail_entries();
            match entries.get(self.rail_index).cloned() {
                Some(RailEntry::File { file_idx, .. }) => {
                    self.toggle_file_reviewed_and_save(file_idx);
                }
                Some(RailEntry::Folder { key, .. }) => {
                    self.toggle_folder_reviewed_and_save(&key);
                }
                Some(RailEntry::MutedHeader(_) | RailEntry::Gap) | None => {}
            }
            return;
        }

        let Some(file) = self.active_file() else {
            return;
        };

        if self.view_mode == ViewMode::FullFileDiff {
            self.toggle_file_reviewed_and_save(self.active_file_idx);
            return;
        }

        let (key, hash, label) = if let Some(sym) = file.symbols.get(self.symbol_index) {
            (
                review_key(&file.path, Some(&sym.id)),
                sym.span_hash.clone(),
                sym.id.clone(),
            )
        } else {
            (
                review_key(&file.path, None),
                file.file_sha.clone(),
                file.path.clone(),
            )
        };

        self.progress.take();
        let now_reviewed = if self.state.is_reviewed(&key, &hash) {
            self.state.unmark_reviewed(&key);
            false
        } else {
            self.state.mark_reviewed(key, hash);
            true
        };

        match self.save_review() {
            Ok(()) => {
                self.show_status(if now_reviewed {
                    format!("Marked `{label}` reviewed.")
                } else {
                    format!("Unmarked `{label}`.")
                });
                self.after_mark(now_reviewed);
            }
            Err(e) => {
                self.show_error(format!("Failed to persist review mark: {e}"));
            }
        }
    }

    fn populate_anchor_context(&self, anchor: &mut ThreadAnchor) {
        if anchor.kind != AnchorKind::Lines || anchor.start_line == 0 || anchor.end_line < anchor.start_line {
            return;
        }
        let owned_lines: Option<Vec<String>>;
        let file_lines: Option<&[String]> = if let Some(cached) = self.file_lines_cache.get(&anchor.file) {
            Some(cached.as_slice())
        } else if let Ok(content) = self.read_view_file(&anchor.file) {
            owned_lines = Some(content.lines().map(str::to_owned).collect());
            owned_lines.as_deref()
        } else {
            None
        };
        if let Some(lines) = file_lines {
            let start_idx = (anchor.start_line - 1) as usize;
            let end_idx = (anchor.end_line as usize).min(lines.len());
            if start_idx <= lines.len() {
                let before_lo = start_idx.saturating_sub(2);
                anchor.context_before = lines[before_lo..start_idx].to_vec();
            }
            if end_idx < lines.len() {
                let after_hi = (end_idx + 2).min(lines.len());
                anchor.context_after = lines[end_idx..after_hi].to_vec();
            }
            return;
        }
        // Fallback: extract up to 2 neighboring lines from the active file's diff hunks.
        if let Some(file) = self.diffs.iter().find(|d| d.path == anchor.file) {
            let mut by_line: BTreeMap<u32, &str> = BTreeMap::new();
            for hunk in &file.hunks {
                for l in &hunk.lines {
                    if let Some(nl) = l.new_line {
                        by_line.insert(nl, l.text.as_str());
                    }
                }
            }
            anchor.context_before = (anchor.start_line.saturating_sub(2)..anchor.start_line)
                .filter_map(|ln| by_line.get(&ln).map(|s| (*s).to_owned()))
                .collect();
            anchor.context_after = (anchor.end_line.saturating_add(1)..=anchor.end_line.saturating_add(2))
                .filter_map(|ln| by_line.get(&ln).map(|s| (*s).to_owned()))
                .collect();
        }
    }

    fn build_anchor_at_cursor(
        &self,
        prefer_left_in_split: bool,
    ) -> Option<(ThreadAnchor, Option<DiffLineKind>)> {
        let (mut anchor, kind) = self.anchor_at_cursor(prefer_left_in_split)?;
        // Loose changes are numbered by position, so their ID cannot find them again.
        anchor.symbol_path.take_if(|id| {
            self.active_file().is_some_and(|file| {
                file.symbols.iter().any(|symbol| symbol.id == *id && symbol.kind == LOOSE_KIND)
            })
        });
        self.populate_anchor_context(&mut anchor);
        Some((anchor, kind))
    }

    fn anchor_at_cursor(
        &self,
        prefer_left_in_split: bool,
    ) -> Option<(ThreadAnchor, Option<DiffLineKind>)> {
        let file = self.active_file()?;

        if let Some((lo, hi)) = self.active_selection_range()
            && lo != hi
            && let Some(range_anchor) =
                self.build_range_anchor(file, lo, hi, prefer_left_in_split)
        {
            return Some(range_anchor);
        }

        match self.view_mode {
            ViewMode::SymbolTree => {
                let rows = self.symbol_tree_rows();
                if let Some(SymbolTreeRow::CodeLine {
                    sym_idx,
                    kind,
                    old_line,
                    new_line,
                    text,
                    hunk_hash,
                    ..
                }) = rows.get(self.symbol_row_cursor)
                {
                    let ln = (*new_line).or(*old_line).unwrap_or(1);
                    let sym_path = file.symbols.get(*sym_idx).map(|s| s.id.clone());
                    return Some((
                        ThreadAnchor {
                            kind: AnchorKind::Lines,
                            file: file.path.clone(),
                            symbol_path: sym_path,
                            start_line: ln,
                            end_line: ln,
                            hunk_hash: hunk_hash.clone(),
                            snippet: text.clone(),
                            context_before: Vec::new(),
                            context_after: Vec::new(),
                            file_sha: Some(file.file_sha.clone()),
                        },
                        Some(*kind),
                    ));
                }

                if let Some(sym) = self.active_symbol() {
                    let hunk_hash = file
                        .hunks
                        .iter()
                        .find(|h| hunk_overlaps_symbol(h, sym))
                        .map(|h| h.hash.clone())
                        .unwrap_or_else(|| sym.span_hash.clone());
                    Some((
                        ThreadAnchor {
                            kind: AnchorKind::Lines,
                            file: file.path.clone(),
                            symbol_path: Some(sym.id.clone()),
                            start_line: sym.start_line,
                            end_line: sym.end_line,
                            hunk_hash,
                            snippet: sym.signature.clone(),
                            context_before: Vec::new(),
                            context_after: Vec::new(),
                            file_sha: Some(file.file_sha.clone()),
                        },
                        None,
                    ))
                } else {
                    Some((
                        ThreadAnchor::file(file),
                        None,
                    ))
                }
            }
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
                    let rows = self.split_diff_rows();
                    if let Some(SplitRow::Full(DiffRow::HunkHeader { hunk_idx, .. })) = rows.get(self.diff_cursor) {
                        return Some((ThreadAnchor::hunk(file, file.hunks.get(*hunk_idx)?), None));
                    }
                    if let Some(SplitRow::Pair { left, right }) = rows.get(self.diff_cursor) {
                        let chosen = if prefer_left_in_split {
                            left.as_ref().or(right.as_ref())
                        } else {
                            right.as_ref().or(left.as_ref())
                        };
                        if let Some(side) = chosen {
                            let ln = side.line_no.unwrap_or(1);
                            let sym_path = if self.view_mode == ViewMode::SymbolDiff {
                                self.active_symbol().map(|s| s.id.clone())
                            } else {
                                find_containing_symbol(file, ln, side.kind).map(|s| s.id.clone())
                            };
                            return Some((
                                ThreadAnchor {
                                    kind: AnchorKind::Lines,
                                    file: file.path.clone(),
                                    symbol_path: sym_path,
                                    start_line: ln,
                                    end_line: ln,
                                    hunk_hash: side.hunk_hash.clone(),
                                    snippet: side.text.clone(),
                                    context_before: Vec::new(),
                                    context_after: Vec::new(),
                                    file_sha: Some(file.file_sha.clone()),
                                },
                                Some(side.kind),
                            ));
                        }
                    }
                } else {
                    let rows = self.diff_rows();
                    if let Some(DiffRow::HunkHeader { hunk_idx, .. }) = rows.get(self.diff_cursor) {
                        return Some((ThreadAnchor::hunk(file, file.hunks.get(*hunk_idx)?), None));
                    }
                    if let Some(DiffRow::Line {
                        hunk_hash,
                        kind,
                        old_line,
                        new_line,
                        text,
                        ..
                    }) = rows.get(self.diff_cursor)
                    {
                        let ln = (*new_line).or(*old_line).unwrap_or(1);
                        let sym_path = if self.view_mode == ViewMode::SymbolDiff {
                            self.active_symbol().map(|s| s.id.clone())
                        } else {
                            find_containing_symbol(file, ln, *kind).map(|s| s.id.clone())
                        };
                        return Some((
                            ThreadAnchor {
                                kind: AnchorKind::Lines,
                                file: file.path.clone(),
                                symbol_path: sym_path,
                                start_line: ln,
                                end_line: ln,
                                hunk_hash: hunk_hash.clone(),
                                snippet: text.clone(),
                                context_before: Vec::new(),
                                context_after: Vec::new(),
                                file_sha: Some(file.file_sha.clone()),
                            },
                            Some(*kind),
                        ));
                    }
                }

                if let Some(sym) = self.active_symbol() {
                    Some((
                        ThreadAnchor {
                            kind: AnchorKind::Lines,
                            file: file.path.clone(),
                            symbol_path: Some(sym.id.clone()),
                            start_line: sym.start_line,
                            end_line: sym.end_line,
                            hunk_hash: sym.span_hash.clone(),
                            snippet: sym.signature.clone(),
                            context_before: Vec::new(),
                            context_after: Vec::new(),
                            file_sha: Some(file.file_sha.clone()),
                        },
                        None,
                    ))
                } else {
                    Some((
                        ThreadAnchor::file(file),
                        None,
                    ))
                }
            }
        }
    }

    fn build_range_anchor(
        &self,
        file: &FileDiff,
        lo: usize,
        hi: usize,
        prefer_left_in_split: bool,
    ) -> Option<(ThreadAnchor, Option<DiffLineKind>)> {
        let mut min_line: Option<u32> = None;
        let mut max_line: Option<u32> = None;
        let mut snippet_lines: Vec<String> = Vec::new();
        let mut first_hash: Option<String> = None;
        let mut first_kind: Option<DiffLineKind> = None;
        let mut first_sym_path: Option<String> = None;

        let mut push_code = |ln: u32,
                             text: &str,
                             hash: &str,
                             kind: DiffLineKind,
                             sym_path: Option<String>| {
            min_line = Some(min_line.map_or(ln, |m| m.min(ln)));
            max_line = Some(max_line.map_or(ln, |m| m.max(ln)));
            if snippet_lines.len() < 12 {
                snippet_lines.push(text.to_string());
            }
            if first_hash.is_none() {
                first_hash = Some(hash.to_string());
            }
            if first_kind.is_none() {
                first_kind = Some(kind);
            }
            if first_sym_path.is_none() {
                first_sym_path = sym_path;
            }
        };

        match self.view_mode {
            ViewMode::SymbolTree => {
                let rows = self.symbol_tree_rows();
                for row in rows.iter().skip(lo).take(hi.saturating_sub(lo) + 1) {
                    if let SymbolTreeRow::CodeLine {
                        sym_idx,
                        kind,
                        old_line,
                        new_line,
                        text,
                        hunk_hash,
                        ..
                    } = row
                        && let Some(ln) = (*new_line).or(*old_line)
                    {
                        let sym_path = file.symbols.get(*sym_idx).map(|s| s.id.clone());
                        push_code(ln, text, hunk_hash, *kind, sym_path);
                    }
                }
            }
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
                    let rows = self.split_diff_rows();
                    for row in rows.iter().skip(lo).take(hi.saturating_sub(lo) + 1) {
                        if let SplitRow::Pair { left, right } = row {
                            let chosen = if prefer_left_in_split {
                                left.as_ref().or(right.as_ref())
                            } else {
                                right.as_ref().or(left.as_ref())
                            };
                            if let Some(side) = chosen
                                && let Some(ln) = side.line_no
                            {
                                let sym_path = if self.view_mode == ViewMode::SymbolDiff {
                                    self.active_symbol().map(|s| s.id.clone())
                                } else {
                                    find_containing_symbol(file, ln, side.kind).map(|s| s.id.clone())
                                };
                                push_code(ln, &side.text, &side.hunk_hash, side.kind, sym_path);
                            }
                        }
                    }
                } else {
                    let rows = self.diff_rows();
                    for row in rows.iter().skip(lo).take(hi.saturating_sub(lo) + 1) {
                        if let DiffRow::Line {
                            hunk_hash,
                            kind,
                            old_line,
                            new_line,
                            text,
                            ..
                        } = row
                            && let Some(ln) = (*new_line).or(*old_line)
                        {
                            let sym_path = if self.view_mode == ViewMode::SymbolDiff {
                                self.active_symbol().map(|s| s.id.clone())
                            } else {
                                find_containing_symbol(file, ln, *kind).map(|s| s.id.clone())
                            };
                            push_code(ln, text, hunk_hash, *kind, sym_path);
                        }
                    }
                }
            }
        }

        let start_line = min_line?;
        let end_line = max_line.unwrap_or(start_line);
        let sym_path =
            first_sym_path.or_else(|| find_containing_symbol(file, start_line, first_kind?).map(|s| s.id.clone()));

        Some((
            ThreadAnchor {
                kind: AnchorKind::Lines,
                file: file.path.clone(),
                symbol_path: sym_path,
                start_line,
                end_line,
                hunk_hash: first_hash.unwrap_or_else(|| file.file_sha.clone()),
                snippet: snippet_lines.join("\n"),
                context_before: Vec::new(),
                context_after: Vec::new(),
                file_sha: Some(file.file_sha.clone()),
            },
            first_kind,
        ))
    }

    fn open_new_composer(&mut self, intent: ThreadIntent) {
        self.open_new_composer_with_side(intent, false);
    }

    fn open_new_composer_with_side(&mut self, intent: ThreadIntent, prefer_left: bool) {
        let Some((anchor, line_kind)) = self.build_anchor_at_cursor(prefer_left) else {
            self.show_status("No file selected to comment on.".into());
            return;
        };
        // Keep the input below the last row even when the selection was made upwards.
        if let Some((lo, hi)) = self.active_selection_range()
            && self.selection_anchor == Some(hi) && hi != lo
        {
            self.selection_anchor = Some(lo);
            match self.view_mode {
                ViewMode::SymbolTree => self.set_symbol_row_cursor(hi),
                _ => self.diff_cursor = hi,
            }
        }
        self.composer = Some(ComposerState::new_thread(anchor, intent, line_kind));
    }

    pub fn instant_explain(&mut self, prefer_left: bool) {
        if self.agent_disabled() {
            return;
        }
        let Some((anchor, _line_kind)) = self.build_anchor_at_cursor(prefer_left) else {
            self.show_status("No file selected to explain.".into());
            return;
        };
        let tid = store::add_thread(
            &mut self.state,
            anchor,
            ThreadIntent::Explain,
            "Explain this code concisely without editing files.".to_string(),
            None,
        );
        self.clear_selection();
        if let Err(e) = self.save_review() {
            self.show_error(format!("Failed to save explain thread: {e}"));
            return;
        }
        self.dispatch_thread_ids(vec![tid], true);
    }

    /// The thread whose own row the cursor is on.
    fn thread_under_cursor(&self) -> Option<&ReviewThread> {
        let id = match self.view_mode {
            ViewMode::SymbolTree => {
                self.symbol_tree_rows().get(self.symbol_row_cursor)?.thread_id()?.to_owned()
            }
            _ if self.whole_file_hunk().is_some() => return None,
            _ if self.effective_diff_layout(self.last_width) == DiffLayout::Split => {
                self.split_diff_rows().get(self.diff_cursor)?.thread_id()?.to_owned()
            }
            _ => self.diff_rows().get(self.diff_cursor)?.thread_id()?.to_owned(),
        };
        self.state.threads.iter().find(|t| t.id.as_str() == id)
    }

    /// Returns false for a key that is not about finishing, which goes back to the review and
    /// does what it always does there.
    fn handle_finish_key(&mut self, key: KeyEvent) -> bool {
        let modified = key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let proposal_len = self
            .state
            .commit_proposal
            .as_ref()
            .map_or(0, |p| p.groups.len());
        if proposal_len > 0 && !modified {
            match key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    self.finish_proposal_selected =
                        (self.finish_proposal_selected + 1) % proposal_len;
                    return true;
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.finish_proposal_selected = if self.finish_proposal_selected == 0 {
                        proposal_len - 1
                    } else {
                        self.finish_proposal_selected - 1
                    };
                    return true;
                }
                KeyCode::Char(' ') => {
                    let idx = self.finish_proposal_selected.min(proposal_len - 1);
                    let group = self
                        .state
                        .commit_proposal
                        .as_ref()
                        .and_then(|p| p.groups.get(idx))
                        .cloned();
                    if let Some(group) = group {
                        if let Some(msg) = self.pr_worktree_free_guard_message() {
                            self.show_status(msg);
                            return true;
                        }
                        if self.repo.vcs != crate::model::VcsKind::Git {
                            self.show_error(
                                "Staging commit proposals is only supported in Git repositories."
                                    .into(),
                            );
                            return true;
                        }
                        match crate::propose::stage_commit_group(&self.repo.root, &self.diffs, &group)
                        {
                            Ok(count) => {
                                if let Some(proposal) = &mut self.state.commit_proposal
                                    && let Some(slot) = proposal.groups.get_mut(idx)
                                {
                                    slot.staged = true;
                                }
                                if let Some(store) = &self.store {
                                    let group_id = group.id.clone();
                                    let _ = store.mutate(self.state.id.as_str(), |disk| {
                                        if let Some(p) = &mut disk.commit_proposal
                                            && let Some(slot) =
                                                p.groups.iter_mut().find(|g| g.id == group_id)
                                        {
                                            slot.staged = true;
                                        }
                                        Ok(())
                                    });
                                }
                                self.show_status(format!(
                                    "Staged {} ({}) for commit.",
                                    group.id,
                                    render::plural(count, "hunk")
                                ));
                            }
                            Err(err) => {
                                self.show_error(format!("Could not stage {}: {err}", group.id));
                            }
                        }
                    }
                    return true;
                }
                KeyCode::Char('C') => {
                    let idx = self.finish_proposal_selected.min(proposal_len - 1);
                    if let Some(group) = self
                        .state
                        .commit_proposal
                        .as_ref()
                        .and_then(|p| p.groups.get(idx))
                    {
                        match RexClient::copy_to_clipboard(&group.message) {
                            Ok(()) => self
                                .show_status(format!("Copied commit message for {}.", group.id)),
                            Err(err) => self
                                .show_error(format!("Could not copy commit message: {err}")),
                        }
                    }
                    return true;
                }
                _ => {}
            }
        }
        match key.code {
            KeyCode::Enter if !modified && !key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.explicit_quit = true;
                self.should_quit = true;
            }
            KeyCode::Char('y') if !modified => match RexClient::copy_to_clipboard(&render::finish_summary(self)) {
                Ok(()) => self.show_status("Copied the summary.".into()),
                Err(err) => self.show_error(format!("Could not copy the summary: {err}")),
            },
            KeyCode::Char('p') if !modified => {
                self.overlay = Overlay::None;
                self.open_preview();
            }
            KeyCode::Char('d') if !modified => self.open_threads(),
            _ => {
                self.overlay = Overlay::None;
                return key.code == KeyCode::Esc && !modified;
            }
        }
        true
    }

    fn thread_at_cursor(&self) -> Option<&ReviewThread> {
        let file = self.active_file()?;
        match self.view_mode {
            ViewMode::SymbolTree => {
                let rows = self.symbol_tree_rows();
                if let Some(row) = rows.get(self.symbol_row_cursor) {
                    if let Some(tid) = row.thread_id() {
                        return self.state.threads.iter().find(|t| t.id.as_str() == tid);
                    }
                    if let SymbolTreeRow::CodeLine {
                        old_line, new_line, ..
                    } = row
                        && let Some(ln) = (*new_line).or(*old_line)
                        && let Some(t) = self.state.threads.iter().find(|t| {
                            t.anchor.file == file.path
                                && ln >= t.anchor.start_line
                                && ln <= t.anchor.end_line
                        })
                    {
                        return Some(t);
                    }
                }
                if let Some(sym) = self.active_symbol() {
                    self.threads_for_symbol(file, sym)
                        .into_iter()
                        .find(|t| t.status != ThreadStatus::Resolved)
                        .or_else(|| self.threads_for_symbol(file, sym).into_iter().next())
                } else {
                    self.threads_for_file(&file.path).into_iter().next()
                }
            }
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
                    let rows = self.split_diff_rows();
                    if let Some(row) = rows.get(self.diff_cursor) {
                        if let Some(tid) = row.thread_id() {
                            return self.state.threads.iter().find(|t| t.id.as_str() == tid);
                        }
                        if let SplitRow::Pair { left, right } = row
                            && let Some(ln) = right
                                .as_ref()
                                .and_then(|s| s.line_no)
                                .or_else(|| left.as_ref().and_then(|s| s.line_no))
                            && let Some(t) = self.state.threads.iter().find(|t| {
                                t.anchor.file == file.path
                                    && ln >= t.anchor.start_line
                                    && ln <= t.anchor.end_line
                            })
                        {
                            return Some(t);
                        }
                    }
                } else {
                    let rows = self.diff_rows();
                    if let Some(row) = rows.get(self.diff_cursor) {
                        if let Some(tid) = row.thread_id() {
                            return self.state.threads.iter().find(|t| t.id.as_str() == tid);
                        }
                        if let DiffRow::Line {
                            old_line, new_line, ..
                        } = row
                            && let Some(ln) = (*new_line).or(*old_line)
                            && let Some(t) = self.state.threads.iter().find(|t| {
                                t.anchor.file == file.path
                                    && ln >= t.anchor.start_line
                                    && ln <= t.anchor.end_line
                            })
                        {
                            return Some(t);
                        }
                    }
                }

                if self.view_mode == ViewMode::SymbolDiff
                    && let Some(sym) = self.active_symbol()
                {
                    return self
                        .threads_for_symbol(file, sym)
                        .into_iter()
                        .find(|t| t.status != ThreadStatus::Resolved)
                        .or_else(|| self.threads_for_symbol(file, sym).into_iter().next());
                }
                self.threads_for_file(&file.path)
                    .into_iter()
                    .find(|t| t.status != ThreadStatus::Resolved)
            }
        }
    }

    fn resolve_active_thread(&mut self) {
        let Some(tid) = self.thread_at_cursor().map(|t| t.id.as_str().to_string()) else {
            self.show_status("No thread at cursor to resolve.".into());
            return;
        };
        self.resolve_inline_thread(&tid);
    }

    fn apply_active_suggestion(&mut self) {
        if let Some(msg) = self.pr_worktree_free_guard_message() {
            self.show_status(msg);
            return;
        }
        let Some(thread) = self.thread_at_cursor().cloned() else {
            self.show_status("No thread at cursor.".into());
            return;
        };
        if thread.intent != ThreadIntent::Suggestion || thread.suggestion.is_none() {
            self.show_status(format!(
                "Thread {} has no local suggestion replacement to apply.",
                thread.id
            ));
            return;
        }
        // A removed symbol's lines count in the old file, so they point at other code now.
        if self.diffs.iter().any(|file| {
            file.path == thread.anchor.file
                && file.symbols.iter().any(|s| {
                    s.is_removed() && thread.anchor.symbol_path.as_ref() == Some(&s.id)
                })
        }) {
            self.show_status(format!(
                "Thread {} is on removed code, so there are no lines to replace.",
                thread.id
            ));
            return;
        }
        if let Err(e) = store::apply_suggestion_to_file(&self.repo.root, &thread) {
            self.show_error(format!("Failed to apply suggestion {}: {e}", thread.id));
            return;
        }
        if let Some(t) = self.state.threads.iter_mut().find(|t| t.id == thread.id) {
            t.status = ThreadStatus::Resolved;
            t.drift = Some(LineDrift::AppliedLocally);
        }
        if let Err(e) = self.save_review() {
            self.show_error(format!("Applied file change, but failed saving state: {e}"));
            return;
        }
        self.reload_all(false);
        self.show_status(format!(
            "Applied suggestion {} locally and marked resolved.",
            thread.id
        ));
    }

    fn open_reopen_composer(&mut self) {
        let Some(thread) = self.thread_at_cursor() else {
            self.show_status("No thread at cursor to reopen.".into());
            return;
        };
        if !matches!(
            thread.status,
            ThreadStatus::Addressed
                | ThreadStatus::Explained
                | ThreadStatus::NeedsHuman
                | ThreadStatus::Resolved
        ) {
            self.show_status(format!(
                "Thread {} is `{}` — only addressed/explained/needs_human threads can be reopened.",
                thread.id,
                thread.status.label()
            ));
            return;
        }
        self.composer = Some(ComposerState::reopen(thread.id.as_str().to_string()));
    }

    fn preview_or_submit_paste(&mut self) {
        if self.pending_send_count() > 0 {
            self.open_preview();
        } else if let Some(pending) = self.pending_paste_submit.clone() {
            self.submit_pending_paste(pending);
        }
    }

    fn dispatch_pending_threads(&mut self, submit: bool) {
        if let Some(pending) = self.pending_paste_submit.clone()
            && (self.pending_send_count() == 0 || (submit && self.selected_drafts().next().is_none()))
        {
            if submit {
                self.submit_pending_paste(pending);
            } else {
                self.show_status(format!("Already pasted {} to {} · Shift+S to submit",
                    render::plural(pending.thread_ids.len(), "comment"), self.agent_name()));
            }
            return;
        }
        self.open_preview();
    }

    fn submit_pending_paste(&mut self, pending: PendingPasteSubmit) {
        let Some(rex) = self.rex.as_ref() else {
            self.pending_paste_submit = None;
            self.show_status("No Rex connection to submit pasted prompt.".into());
            return;
        };

        if self.state.rex.agent_block_id.as_ref() != Some(&pending.block_id)
            || !matches!(rex.agent_status(&pending.block_id), Ok(AgentActivity::Idle | AgentActivity::Done)) {
            self.pending_paste_submit = None;
            self.show_error(format!(
                "Cannot verify idle agent ({}). Pasted prompt was not re-submitted.",
                pending.block_id
            ));
            return;
        }

        let id_strs: Vec<&str> = pending.thread_ids.iter().map(ThreadId::as_str).collect();
        match rex.inspect_pasted_prompt(&pending.block_id, &pending.review_id, &id_strs) {
            PastedPromptCheck::EmptyOrSubmitted => {
                self.pending_paste_submit = None;
                self.show_status(format!(
                    "Pasted prompt was already submitted or cleared in agent ({}).",
                    pending.block_id
                ));
            }
            PastedPromptCheck::DifferentDraftPresent => {
                self.pending_paste_submit = None;
                self.show_warning(format!(
                    "Agent ({}) input box changed; kept unsent draft without auto-submitting.",
                    pending.block_id
                ));
            }
            PastedPromptCheck::Unavailable => {
                self.show_error(format!(
                    "Could not verify agent ({}) input box; press Enter in agent pane to submit.",
                    pending.block_id
                ));
            }
            PastedPromptCheck::MatchesPastedPrompt => {
                match rex.submit_block_input(&pending.block_id) {
                    Ok(()) => {
                        self.pending_paste_submit = None;
                        self.show_status(format!(
                            "Submitted {} to {}.",
                            render::plural(pending.thread_ids.len(), "pasted comment"),
                            self.agent_name()
                        ));
                    }
                    Err(e) => {
                        self.show_error(format!(
                            "Failed to submit pasted prompt in agent ({}): {e}",
                            pending.block_id
                        ));
                    }
                }
            }
        }
    }

    fn sync_viewer_active_file(&mut self) {
        let Some(file) = self.active_file() else {
            self.show_status("No active file to open in Rex viewer.".into());
            return;
        };
        let file_path = file.path.clone();
        let abs = self.repo.root.join(&file_path);
        let abs_str = abs.to_string_lossy().into_owned();

        let Some(rex) = self.rex.as_ref() else {
            self.show_status("Rex CLI not detected — cannot open Rex file viewer.".into());
            return;
        };

        if let Some(review_block) = self.review_block_id().map(str::to_string) {
            match rex.find_or_open_viewer(
                &review_block,
                self.state.rex.viewer_block_id.as_deref(),
                &abs_str,
            ) {
                Ok(viewer_id) => {
                    self.state.rex.viewer_block_id = Some(viewer_id);
                    let _ = self.save_review();
                    self.show_status(format!("Synced `{file_path}` to Rex viewer (auto-sync active)."));
                }
                Err(e) => {
                    self.show_error(format!("Failed opening/syncing Rex viewer: {e}"));
                }
            }
        } else if let Some(viewer_id) = self.state.rex.viewer_block_id.as_deref() {
            match rex.sync_viewer(viewer_id, &abs_str) {
                Ok(()) => {
                    self.show_status(format!("Synced `{file_path}` to Rex viewer."));
                }
                Err(e) => {
                    self.show_error(format!("Failed syncing Rex viewer: {e}"));
                }
            }
        } else {
            self.show_error(
                "No Rex review block detected (REX_BLOCK unset) — cannot create viewer split."
                    .into(),
            );
        }
    }

    fn auto_sync_viewer_if_linked(&self) {
        let Some(rex) = self.rex.as_ref() else {
            return;
        };
        let Some(viewer_id) = self.state.rex.viewer_block_id.as_deref() else {
            return;
        };
        let Some(file) = self.active_file() else {
            return;
        };
        let abs = self.repo.root.join(&file.path);
        let _ = rex.sync_viewer(viewer_id, &abs.to_string_lossy());
    }

    fn open_external_diff(&mut self) {
        let Some(file) = self.active_file() else { return };
        let result = std::env::var("REX_SCOPE_DIFF_EDITOR")
            .or_else(|_| editor::read_editor_env())
            .and_then(|command| editor::diff::prepare(&self.repo, &self.state, file, &command));
        match result {
            Ok((request, files)) => {
                self.diff_snapshots.push(files);
                self.pending_editor_launch = Some(request);
            }
            Err(err) => self.show_error(format!("Cannot open diff: {err}")),
        }
    }

    pub fn request_open_in_editor(&mut self) {
        self.request_open_in_editor_with_env(None);
    }

    pub fn request_open_in_editor_with_env(&mut self, editor_override: Option<&str>) {
        if let Some(msg) = self.pr_worktree_free_guard_message() {
            self.show_status(msg);
            return;
        }
        if self.focus == Focus::FileRail
            && matches!(
                self.rail_entries().get(self.rail_index),
                Some(RailEntry::Folder { .. })
            )
        {
            self.show_status("Folder selected — move to a file to open in $EDITOR.".into());
            return;
        }

        let Some(file) = self.active_file().cloned() else {
            self.show_status("No file selected to open in $EDITOR.".into());
            return;
        };

        let line = self.editor_cursor_line(&file);
        let scope_label = self.scope_pill_label();
        match editor::prepare_editor_launch(
            &self.repo.root,
            &file,
            line,
            self.state.scope,
            &scope_label,
            editor_override,
        ) {
            Ok(req) => {
                self.pending_editor_launch = Some(req);
            }
            Err(err) => {
                self.show_error(err.to_string());
            }
        }
    }

    fn editor_cursor_line(&self, file: &FileDiff) -> Option<u32> {
        if self.focus == Focus::FileRail {
            return Some(1);
        }
        if let Some(hunk) = self.whole_file_hunk() {
            return Some(if hunk.new_count == 0 {
                1
            } else {
                (self.diff_cursor as u32).max(1)
            });
        }
        match self.view_mode {
            ViewMode::SymbolTree => {
                let rows = self.symbol_tree_rows();
                match rows.get(self.symbol_row_cursor) {
                    Some(SymbolTreeRow::SymbolHeader { sym_idx, .. }) => {
                        file.symbols.get(*sym_idx).map(|s| file.working_line(s))
                    }
                    Some(SymbolTreeRow::CodeLine {
                        new_line, sym_idx, ..
                    }) => {
                        if let Some(ln) = *new_line {
                            return Some(ln);
                        }
                        for dist in 1..rows.len() {
                            for candidate in [
                                self.symbol_row_cursor.checked_add(dist),
                                self.symbol_row_cursor.checked_sub(dist),
                            ] {
                                if let Some(idx) = candidate
                                    && let Some(SymbolTreeRow::CodeLine {
                                        new_line: Some(ln),
                                        sym_idx: s_idx,
                                        ..
                                    }) = rows.get(idx)
                                    && s_idx == sym_idx
                                {
                                    return Some(*ln);
                                }
                            }
                        }
                        file.symbols.get(*sym_idx).map(|s| file.working_line(s))
                    }
                    _ => self.active_symbol().map(|s| file.working_line(s)).or(Some(1)),
                }
            }
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
                    let rows = self.split_diff_rows();
                    if let Some(SplitRow::Pair {
                        right: Some(side), ..
                    }) = rows.get(self.diff_cursor)
                        && let Some(ln) = side.line_no
                    {
                        return Some(ln);
                    }
                    let is_hunk_boundary = |row: &SplitRow| {
                        matches!(
                            row,
                            SplitRow::Full(
                                DiffRow::HunkHeader { .. } | DiffRow::ContextGap { .. }
                            )
                        )
                    };
                    let mut hunk_start = self.diff_cursor;
                    while hunk_start > 0 && !is_hunk_boundary(&rows[hunk_start - 1]) {
                        hunk_start -= 1;
                    }
                    let mut hunk_end = self.diff_cursor.saturating_add(1).min(rows.len());
                    while hunk_end < rows.len() && !is_hunk_boundary(&rows[hunk_end]) {
                        hunk_end += 1;
                    }
                    for dist in 1..rows.len() {
                        for candidate in [
                            self.diff_cursor.checked_add(dist),
                            self.diff_cursor.checked_sub(dist),
                        ] {
                            if let Some(idx) = candidate
                                && (hunk_start..hunk_end).contains(&idx)
                                && let Some(SplitRow::Pair {
                                    right: Some(side), ..
                                }) = rows.get(idx)
                                && let Some(ln) = side.line_no
                            {
                                return Some(ln);
                            }
                        }
                    }
                    for dist in 1..rows.len() {
                        for candidate in [
                            self.diff_cursor.checked_add(dist),
                            self.diff_cursor.checked_sub(dist),
                        ] {
                            if let Some(idx) = candidate
                                && let Some(SplitRow::Pair {
                                    right: Some(side), ..
                                }) = rows.get(idx)
                                && let Some(ln) = side.line_no
                            {
                                return Some(ln);
                            }
                        }
                    }
                    self.active_symbol().map(|s| file.working_line(s)).or(Some(1))
                } else {
                    let rows = self.diff_rows();
                    if let Some(DiffRow::Line {
                        new_line: Some(ln), ..
                    }) = rows.get(self.diff_cursor)
                    {
                        return Some(*ln);
                    }
                    let cursor_hunk = match rows.get(self.diff_cursor) {
                        Some(DiffRow::Line { hunk_idx, .. }) => *hunk_idx,
                        Some(DiffRow::HunkHeader { hunk_idx, .. }) => Some(*hunk_idx),
                        _ => None,
                    };
                    if let Some(target_hunk) = cursor_hunk {
                        for dist in 1..rows.len() {
                            for candidate in [
                                self.diff_cursor.checked_add(dist),
                                self.diff_cursor.checked_sub(dist),
                            ] {
                                if let Some(idx) = candidate
                                    && let Some(DiffRow::Line {
                                        hunk_idx: Some(h),
                                        new_line: Some(ln),
                                        ..
                                    }) = rows.get(idx)
                                    && *h == target_hunk
                                {
                                    return Some(*ln);
                                }
                            }
                        }
                    }
                    for dist in 1..rows.len() {
                        for candidate in [
                            self.diff_cursor.checked_add(dist),
                            self.diff_cursor.checked_sub(dist),
                        ] {
                            if let Some(idx) = candidate
                                && let Some(DiffRow::Line {
                                    new_line: Some(ln), ..
                                }) = rows.get(idx)
                            {
                                return Some(*ln);
                            }
                        }
                    }
                    self.active_symbol().map(|s| file.working_line(s)).or(Some(1))
                }
            }
        }
    }

    fn restore_diff_cursor_near_line(&mut self, target_line: u32) {
        if let Some(hunk) = self.whole_file_hunk()
            && hunk.new_count > 0
        {
            self.diff_cursor = target_line.clamp(1, hunk.new_count) as usize;
            return;
        }
        if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
            let rows = self.split_diff_rows();
            let mut best: Option<(u32, usize)> = None;
            for (idx, row) in rows.iter().enumerate() {
                if let SplitRow::Pair {
                    right: Some(side), ..
                } = row
                    && let Some(ln) = side.line_no
                {
                    let dist = ln.abs_diff(target_line);
                    if best.is_none_or(|(b_dist, _)| dist < b_dist) {
                        best = Some((dist, idx));
                        if dist == 0 {
                            break;
                        }
                    }
                }
            }
            if let Some((_, idx)) = best {
                self.diff_cursor = idx;
            }
        } else {
            let rows = self.diff_rows();
            let mut best: Option<(u32, usize)> = None;
            for (idx, row) in rows.iter().enumerate() {
                if let DiffRow::Line {
                    new_line: Some(ln), ..
                } = row
                {
                    let dist = ln.abs_diff(target_line);
                    if best.is_none_or(|(b_dist, _)| dist < b_dist) {
                        best = Some((dist, idx));
                        if dist == 0 {
                            break;
                        }
                    }
                }
            }
            if let Some((_, idx)) = best {
                self.diff_cursor = idx;
            }
        }
    }

    fn cycle_scope(&mut self) {
        let has_interdiff = self.state.latest_snapshot().is_some();
        self.state.scope = self.state.scope.next(has_interdiff);
        let _ = self.save_review();
        self.reload_all(false);
        self.show_status(format!("Diff scope: {}", self.scope_pill_label()));
    }

    pub fn disk_shared_state_differs(&self) -> bool {
        let Some(store) = &self.store else {
            return false;
        };
        let Ok(disk) = store.load_by_id(self.state.id.as_str()) else {
            return false;
        };
        disk.status != self.state.status
            || disk.name != self.state.name
            || disk.threads != self.state.threads
            || disk.reviewed_hashes != self.state.reviewed_hashes
            || disk.agent_notes != self.state.agent_notes
            || disk.brief != self.state.brief
            || disk.round != self.state.round
            || disk.snapshots != self.state.snapshots
            || disk.turn != self.state.turn
            || disk.pr_scope != self.state.pr_scope
            || disk.rex.agent_block_id != self.state.rex.agent_block_id
            || disk.rex.viewer_block_id != self.state.rex.viewer_block_id
    }

    fn merge_shared_state(&mut self, fresh_state: ReviewState) {
        self.reconcile_batch(&fresh_state);
        self.state.name = fresh_state.name;
        self.state.status = fresh_state.status;
        self.state.threads = fresh_state.threads;
        self.state.reviewed_hashes = fresh_state.reviewed_hashes;
        self.state.agent_notes = fresh_state.agent_notes;
        if self.state.brief != fresh_state.brief {
            self.guidance.step = None;
        }
        self.state.brief = fresh_state.brief;
        self.state.round = fresh_state.round;
        self.state.snapshots = fresh_state.snapshots;
        self.state.turn = fresh_state.turn;
        self.state.pr_scope = fresh_state.pr_scope;
        self.state.updated_at = fresh_state.updated_at;
        self.state.rex.agent_block_id = fresh_state.rex.agent_block_id;
        if fresh_state.rex.viewer_block_id.is_some() {
            self.state.rex.viewer_block_id = fresh_state.rex.viewer_block_id;
        }
        if let Some(ref pending) = self.pending_paste_submit {
            let any_progressed = pending.thread_ids.iter().any(|tid| {
                self.state
                    .threads
                    .iter()
                    .find(|t| &t.id == tid)
                    .is_none_or(|t| t.status != ThreadStatus::Sent)
            });
            if any_progressed {
                self.pending_paste_submit = None;
            }
        }
    }

    /// The file under the rail's cursor.
    fn rail_file(&self) -> Option<usize> {
        match self.rail_entries().get(self.rail_index) {
            Some(RailEntry::File { file_idx, .. }) => Some(*file_idx),
            _ => None,
        }
    }

    pub fn reload_state_only(&mut self) {
        let Some(fresh_state) = self
            .store
            .as_ref()
            .and_then(|s| s.load_by_id(self.state.id.as_str()).ok())
        else {
            return;
        };
        // Snapshot-scoped diffs depend on `snapshots`; fall back to full reload when they change.
        if matches!(self.state.scope, DiffScope::LastTurn | DiffScope::Interdiff)
            && (fresh_state.snapshots != self.state.snapshots || fresh_state.turn != self.state.turn)
        {
            let prev_preview = self.preview.take();
            let prev_preview_lines = prev_preview
                .as_ref()
                .and_then(|p| self.file_lines_cache.get(p.path()).cloned());
            self.reload_all(false);
            if let Some(preview) = prev_preview
                && self.active_file().is_some_and(|f| f.path == preview.path())
                && self.file_lines_cache.get(preview.path()) == prev_preview_lines.as_ref()
            {
                self.preview = Some(preview);
            }
            return;
        }

        self.progress.take();
        let rail_file = self.rail_file();
        self.merge_shared_state(fresh_state);
        if let Some(preview_path) = self.preview.as_ref().map(|p| p.path().to_owned()) {
            let current_lines = self
                .read_view_file(&preview_path)
                .ok()
                .map(|text| text.lines().map(str::to_string).collect::<Vec<_>>());
            if current_lines.as_ref() != self.file_lines_cache.get(&preview_path) {
                self.preview = None;
                if let Some(lines) = current_lines {
                    self.file_lines_cache.insert(preview_path, lines);
                } else {
                    self.file_lines_cache.remove(&preview_path);
                }
            }
        }
        let threads_before = self.state.threads.clone();
        self.recompute_thread_drift();
        if self.state.threads != threads_before {
            let _ = self.save_review();
        }
        // A new brief regroups the files.
        if rail_file != self.rail_file() {
            let same = |e: &RailEntry| matches!(e, RailEntry::File { file_idx, .. } if Some(*file_idx) == rail_file);
            if let Some(row) = self.rail_entries().iter().position(same) {
                self.rail_index = row;
            }
        }
        self.clamp_rail_index();
        self.refresh_natural_rail_width();
        self.clamp_diff_cursor();
        let sym_rows_len = self.symbol_tree_rows().len();
        if sym_rows_len == 0 {
            self.symbol_row_cursor = 0;
        } else if self.symbol_row_cursor >= sym_rows_len {
            self.symbol_row_cursor = sym_rows_len - 1;
        }
    }

    fn recompute_thread_drift(&mut self) {
        if self.state.threads.is_empty() {
            return;
        }
        let mut files: HashMap<String, Vec<String>> = HashMap::new();
        for thread in &self.state.threads {
            let path = &thread.anchor.file;
            if files.contains_key(path) {
                continue;
            }
            let needs_file = self.diffs.iter().any(|d| {
                (d.path == *path || d.old_path.as_deref() == Some(path.as_str()))
                    && thread.anchor.file_sha.as_deref() != Some(d.file_sha.as_str())
            });
            if !needs_file {
                continue;
            }
            if let Some(cached) = self.file_lines_cache.get(path) {
                files.insert(path.clone(), cached.clone());
            } else if let Ok(content) = self.read_view_file(path) {
                files.insert(
                    path.clone(),
                    content.lines().map(str::to_owned).collect(),
                );
            }
        }
        store::recompute_drift_with_files(
            &mut self.state,
            &self.diffs,
            (!files.is_empty()).then_some(&files),
        );
    }

    pub fn reload_all(&mut self, harvest_replies: bool) {
        self.display.wrap_offset = 0;
        self.progress.take();
        let prev_path = self.active_file().map(|f| f.path.clone());
        let prev_symbol_id = self.active_symbol().map(|s| s.id.clone());
        let prev_cursor_line = self
            .active_file()
            .and_then(|f| self.editor_cursor_line(f));
        let prev_file_sig = self.active_file().map(|f| {
            (
                f.path.clone(),
                f.file_sha.clone(),
                f.hunks
                    .iter()
                    .map(|h| h.hash.clone())
                    .collect::<Vec<String>>(),
            )
        });
        let prev_transient: Vec<String> = self.transient_paths.iter().cloned().collect();
        let quick_files_open = matches!(
            self.overlay,
            Overlay::QuickSearch(QuickSearchState {
                mode: SearchMode::Files,
                ..
            })
        );

        // Merge only shared review collaboration data from disk so a second rex-scope
        // instance on the same repo never clobbers this pane's active scope or block ID.
        if let Some(store) = &self.store
            && let Ok(fresh_state) = store.load_by_id(self.state.id.as_str())
        {
            self.merge_shared_state(fresh_state);
        }
        if let Some(cur) = self
            .rex
            .as_ref()
            .and_then(|r| r.current_block.as_deref())
            .filter(|s| !s.trim().is_empty())
        {
            self.state.rex.review_block_id = Some(cur.to_string());
        }

        if harvest_replies {
            if self.raw_mode_active {
                self.theme_refresh_requested = true;
            } else {
                self.refresh_theme();
            }
            self.refresh_linked_agent_label();
        }

        if self.browse.tree.is_some() {
            self.refresh_tree(None);
        } else if quick_files_open {
            // Refresh repo file list in place so Quick Open never drops `[repo]` hits mid-search.
            self.repo_files_cache = Some(vcs::list_repo_files(&self.repo).unwrap_or_default());
        } else {
            self.repo_files_cache = None;
        }

        match vcs::load_view_diffs(&self.repo, &self.state, self.state.scope, &mut self.diffs) {
            Ok(view) => {
                self.aligned_blocks.clear();
                self.diffs = view.files;
                self.pending_hashes = view.pending_hashes;
            }
            Err(e) => {
                self.show_error(format!("Diff reload error: {e}"));
                return;
            }
        }

        self.preview = None;
        self.file_lines_cache.clear();
        self.file_highlights_cache.clear();
        self.quick_search_cache.borrow_mut().clear();
        self.derived_cache.borrow_mut().clear();
        self.active_image_cache.borrow_mut().take();
        self.markdown_image_cache.borrow_mut().clear();
        self.transient_paths.clear();

        // Preserve open unchanged repo files across background refreshes (capped, reusing one batch
        // reader and deferring Tree-sitter highlight builds until a file becomes active).
        let review_files = vcs::ReviewFiles::for_state(&self.repo, &self.state);
        for rel_path in prev_transient.into_iter().take(MAX_TRANSIENT_FILES) {
            if self.diffs.iter().any(|d| d.path == rel_path) {
                continue;
            }
            if let Ok(bytes) = review_files
                .bytes(&rel_path)
                .or_else(|_| vcs::read_working_file_bytes(&self.repo, &rel_path))
            {
                let (importance, _muted) = classify_file(&rel_path);
                let file_sha = hex::encode(Sha256::digest(&bytes));
                let is_raster = crate::kitty::detect_image_format(&rel_path, &bytes)
                    .is_some_and(crate::kitty::ImageFormat::is_raster);
                if is_raster || bytes.contains(&0) {
                    self.transient_paths.insert(rel_path.clone());
                    self.diffs.push(FileDiff {
                        path: rel_path,
                        old_path: None,
                        status: FileStatus::Modified,
                        importance,
                        muted: false,
                        binary: true,
                        added: 0,
                        deleted: 0,
                        file_sha,
                        hunks: Vec::new(),
                        symbols: Vec::new(),
                    });
                } else if let Ok(content) = String::from_utf8(bytes) {
                    let symbols = extract_symbols(&rel_path, &content, &[]);
                    self.transient_paths.insert(rel_path.clone());
                    self.diffs.push(FileDiff {
                        path: rel_path,
                        old_path: None,
                        status: FileStatus::Modified,
                        importance,
                        muted: false,
                        binary: false,
                        added: 0,
                        deleted: 0,
                        file_sha,
                        hunks: Vec::new(),
                        symbols,
                    });
                } else {
                    self.transient_paths.insert(rel_path.clone());
                    self.diffs.push(FileDiff {
                        path: rel_path,
                        old_path: None,
                        status: FileStatus::Modified,
                        importance,
                        muted: false,
                        binary: true,
                        added: 0,
                        deleted: 0,
                        file_sha,
                        hunks: Vec::new(),
                        symbols: Vec::new(),
                    });
                }
            }
        }

        let threads_before = self.state.threads.clone();
        self.recompute_thread_drift();

        let mut harvested = 0usize;
        if harvest_replies
            && let (Some(rex), Some(block_id)) = (
                self.rex.as_ref(),
                self.state.rex.agent_block_id.clone(),
            )
            && let Ok(captured) = rex.capture_block(&block_id, 250)
        {
            harvested = apply_harvested_replies(&mut self.state, &self.diffs, &captured);
        }

        // Only persist back to disk when drift recomputation or reply harvesting actually
        // changed review state, preventing a self-triggering fs-watcher loop.
        if harvested > 0 || self.state.threads != threads_before {
            let _ = self.save_review();
        }

        if let Some(prev) = prev_path
            && let Some(idx) = self.diffs.iter().position(|d| d.path == prev)
        {
            self.active_file_idx = idx;
        } else if self.active_file_idx >= self.diffs.len() {
            self.active_file_idx = 0;
        }
        if self.nav.hide_tests && self.active_file().is_none()
            && let Some(idx) = self.diffs.iter().position(|f| !f.muted && self.passes_filters(f))
        {
            self.active_file_idx = idx;
            self.nav.revealed_test = None;
        }
        self.sync_rail_to_active_file();
        self.refresh_natural_rail_width();
        self.ensure_active_file_cached();

        let new_file_sig = self.active_file().map(|f| {
            (
                f.path.clone(),
                f.file_sha.clone(),
                f.hunks
                    .iter()
                    .map(|h| h.hash.clone())
                    .collect::<Vec<String>>(),
            )
        });
        let same_active_file_content = prev_file_sig.is_some() && prev_file_sig == new_file_sig;
        if !same_active_file_content || !self.is_active_file_svg() {
            self.svg_preview_active = false;
        }
        if !same_active_file_content {
            self.image_viewport.reset();
            if self.kitty.cached_slot_count() > 0 {
                self.kitty.evict_all();
            }
        }

        let sym_len = self.active_file().map_or(0, |f| f.symbols.len());
        if sym_len == 0 {
            self.symbol_index = 0;
            self.symbol_row_cursor = 0;
            if self.view_mode != ViewMode::FullFileDiff {
                self.view_mode = ViewMode::FullFileDiff;
            }
        } else {
            if !same_active_file_content {
                if self.view_mode == ViewMode::SymbolTree
                    && !self.active_file().is_some_and(file_prefers_symbol_tree)
                {
                    self.view_mode = ViewMode::FullFileDiff;
                }
                if let Some(ref sym_id) = prev_symbol_id
                    && let Some(new_idx) = self
                        .active_file()
                        .and_then(|f| f.symbols.iter().position(|s| &s.id == sym_id))
                {
                    self.symbol_index = new_idx;
                    if self.view_mode == ViewMode::SymbolTree {
                        self.sync_symbol_row_cursor_to_symbol();
                    }
                } else {
                    self.select_first_changed_symbol();
                }
            }
            if self.symbol_index >= sym_len {
                self.symbol_index = sym_len - 1;
            }
            let tree_len = self.symbol_tree_rows().len();
            if tree_len > 0 && self.symbol_row_cursor >= tree_len {
                self.symbol_row_cursor = tree_len - 1;
            }
        }

        if !same_active_file_content
            && matches!(self.view_mode, ViewMode::SymbolDiff | ViewMode::FullFileDiff)
            && let Some(target_line) = prev_cursor_line
        {
            self.restore_diff_cursor_near_line(target_line);
        }

        self.clamp_diff_cursor();

        // Keep multi-line selection intact across refreshes when the active file did not change.
        if !same_active_file_content {
            self.clear_selection();
        } else if let Some(anchor) = self.selection_anchor {
            let max_rows = match self.view_mode {
                ViewMode::SymbolTree => self.symbol_tree_rows().len(),
                ViewMode::SymbolDiff | ViewMode::FullFileDiff => self.active_diff_row_count(),
            };
            if max_rows == 0 || anchor >= max_rows {
                self.clear_selection();
            }
        }

        if harvested > 0 {
            self.show_status(format!(
                "Reloaded diffs & harvested {harvested} fallback reply(ies)."
            ));
        } else if harvest_replies {
            self.show_status("Reloaded diffs and review state.".into());
        }
    }
}

#[derive(Default)]
struct DirNode {
    subdirs: BTreeMap<String, DirNode>,
    files: Vec<(usize, String)>,
}

struct BuiltCodeLine {
    kind: DiffLineKind,
    old_line: Option<u32>,
    new_line: Option<u32>,
    text: String,
    hunk_hash: String,
    emphasis: Vec<Range<usize>>,
}

fn emphasize_built_lines(blocks: &highlight::AlignedBlocks, lines: &mut [BuiltCodeLine]) {
    let emphasis = line_emphasis(blocks, lines.iter().map(|l| (l.kind, l.text.as_str())));
    for (line, emphasis) in lines.iter_mut().zip(emphasis) {
        line.emphasis = emphasis;
    }
}

fn build_expanded_symbol_lines(
    blocks: &highlight::AlignedBlocks,
    file: &FileDiff,
    sym: &SymbolNode,
    cached_lines: Option<&[String]>,
) -> Vec<BuiltCodeLine> {
    let mut out: Vec<BuiltCodeLine> = Vec::new();

    if sym.is_removed() || cached_lines.is_none() {
        for hunk in &file.hunks {
            if !hunk_overlaps_symbol(hunk, sym) {
                continue;
            }
            let mut next_new = hunk_initial_new_line(hunk);
            for line in &hunk.lines {
                let sym_line = if sym.is_removed() {
                    line.old_line
                } else {
                    Some(line.new_line.unwrap_or(next_new))
                };
                if let Some(n) = line.new_line {
                    next_new = n + 1;
                }
                if !sym_line.is_some_and(|n| (sym.start_line..=sym.end_line).contains(&n)) {
                    continue;
                }
                out.push(BuiltCodeLine {
                    kind: line.kind,
                    old_line: line.old_line,
                    new_line: line.new_line,
                    text: line.text.clone(),
                    hunk_hash: hunk.hash.clone(),
                    emphasis: Vec::new(),
                });
            }
        }
        emphasize_built_lines(blocks, &mut out);
        return out;
    }

    let file_lines = cached_lines.unwrap_or(&[]);
    let mut hunk_new_lines: BTreeMap<u32, (DiffLineKind, Option<u32>, String, String)> =
        BTreeMap::new();
    let mut deletes_before_new: BTreeMap<u32, Vec<(Option<u32>, String, String)>> = BTreeMap::new();

    for hunk in &file.hunks {
        if !hunk_overlaps_symbol(hunk, sym) {
            continue;
        }
        let mut next_new = hunk.new_start.max(1);
        let mut pending_dels: Vec<(Option<u32>, String, String)> = Vec::new();
        let mut last_line_in_sym_edited = false;

        for line in &hunk.lines {
            match line.kind {
                DiffLineKind::Delete => {
                    pending_dels.push((line.old_line, line.text.clone(), hunk.hash.clone()));
                }
                DiffLineKind::Add | DiffLineKind::Context => {
                    let new_ln = line.new_line.unwrap_or(next_new);
                    if !pending_dels.is_empty() {
                        let include = if new_ln > sym.start_line && new_ln <= sym.end_line {
                            true
                        } else if new_ln == sym.start_line {
                            line.kind == DiffLineKind::Add || sym.start_line == sym.end_line
                        } else if new_ln == sym.end_line + 1 {
                            last_line_in_sym_edited
                        } else {
                            false
                        };
                        if include {
                            deletes_before_new
                                .entry(new_ln)
                                .or_default()
                                .append(&mut pending_dels);
                        } else {
                            pending_dels.clear();
                        }
                    }

                    if new_ln >= sym.start_line && new_ln <= sym.end_line {
                        hunk_new_lines.insert(
                            new_ln,
                            (line.kind, line.old_line, line.text.clone(), hunk.hash.clone()),
                        );
                        last_line_in_sym_edited =
                            new_ln == sym.end_line && line.kind != DiffLineKind::Context;
                    } else {
                        last_line_in_sym_edited = false;
                    }
                    next_new = new_ln + 1;
                }
            }
        }

        if !pending_dels.is_empty()
            && ((next_new > sym.start_line && next_new <= sym.end_line)
                || (next_new == sym.end_line + 1 && last_line_in_sym_edited))
        {
            deletes_before_new
                .entry(next_new)
                .or_default()
                .append(&mut pending_dels);
        }
    }

    for ln in sym.start_line..=sym.end_line {
        if let Some(dels) = deletes_before_new.remove(&ln) {
            for (old_line, text, hunk_hash) in dels {
                out.push(BuiltCodeLine {
                    kind: DiffLineKind::Delete,
                    old_line,
                    new_line: None,
                    text,
                    hunk_hash,
                    emphasis: Vec::new(),
                });
            }
        }

        if let Some((kind, old_line, text, hunk_hash)) = hunk_new_lines.remove(&ln) {
            out.push(BuiltCodeLine {
                kind,
                old_line,
                new_line: Some(ln),
                text,
                hunk_hash,
                emphasis: Vec::new(),
            });
        } else if let Some(src_line) = file_lines.get((ln.saturating_sub(1)) as usize) {
            out.push(BuiltCodeLine {
                kind: DiffLineKind::Context,
                old_line: estimate_old_line(file, ln),
                new_line: Some(ln),
                text: src_line.clone(),
                hunk_hash: sym.span_hash.clone(),
                emphasis: Vec::new(),
            });
        }
    }

    if let Some(dels) = deletes_before_new.remove(&(sym.end_line + 1)) {
        for (old_line, text, hunk_hash) in dels {
            out.push(BuiltCodeLine {
                kind: DiffLineKind::Delete,
                old_line,
                new_line: None,
                text,
                hunk_hash,
                emphasis: Vec::new(),
            });
        }
    }

    emphasize_built_lines(blocks, &mut out);
    out
}

fn estimate_old_line(file: &FileDiff, new_line: u32) -> Option<u32> {
    if matches!(file.status, FileStatus::Added | FileStatus::Untracked) {
        return None;
    }
    let mut offset: isize = 0;
    for h in &file.hunks {
        let h_new_end = if h.new_count == 0 {
            h.new_start
        } else {
            h.new_start + h.new_count - 1
        };
        if h_new_end < new_line {
            offset += h.old_count as isize - h.new_count as isize;
        }
    }
    let candidate = new_line as isize + offset;
    u32::try_from(candidate).ok().filter(|&v| v > 0)
}

/// Word-level emphasis for each line, comparing every block of deletions with the additions after it.
fn line_emphasis<'a>(
    blocks: &highlight::AlignedBlocks,
    lines: impl Iterator<Item = (DiffLineKind, &'a str)>,
) -> Vec<Vec<Range<usize>>> {
    let lines: Vec<_> = lines.collect();
    let mut out = vec![Vec::new(); lines.len()];
    let run_end = |start: usize, kind| {
        start + lines[start..].iter().take_while(|(k, _)| *k == kind).count()
    };
    let mut i = 0;
    while i < lines.len() {
        let adds = run_end(i, DiffLineKind::Delete);
        let end = run_end(adds, DiffLineKind::Add);
        if adds == i || end == adds {
            i = end.max(i + 1);
            continue;
        }
        let text = |range: Range<usize>| lines[range].iter().map(|(_, t)| *t).collect::<Vec<_>>();
        for pair in blocks.align(&text(i..adds), &text(adds..end)).iter() {
            if let Some(old) = pair.old {
                out[i + old] = pair.old_changes.clone();
            }
            if let Some(new) = pair.new {
                out[adds + new] = pair.new_changes.clone();
            }
        }
        i = end;
    }
    out
}

fn is_thread_diff_row(row: &DiffRow) -> bool {
    matches!(
        row,
        DiffRow::ThreadHeader { .. }
            | DiffRow::ThreadBody { .. }
            | DiffRow::ThreadSuggestion { .. }
            | DiffRow::ThreadReply { .. }
    )
}

fn build_split_rows(blocks: &highlight::AlignedBlocks, unified: &[DiffRow]) -> Vec<SplitRow> {
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < unified.len() {
        match &unified[i] {
            DiffRow::Line {
                kind: DiffLineKind::Context,
                old_line,
                new_line,
                text,
                hunk_hash,
                ..
            } => {
                out.push(SplitRow::Pair {
                    left: Some(SplitSide {
                        kind: DiffLineKind::Context,
                        line_no: *old_line,
                        text: text.clone(),
                        hunk_hash: hunk_hash.clone(),
                        emphasis: Vec::new(),
                    }),
                    right: Some(SplitSide {
                        kind: DiffLineKind::Context,
                        line_no: *new_line,
                        text: text.clone(),
                        hunk_hash: hunk_hash.clone(),
                        emphasis: Vec::new(),
                    }),
                });
                i += 1;
            }
            DiffRow::Line {
                kind: DiffLineKind::Delete | DiffLineKind::Add,
                ..
            } => {
                // Collect contiguous Delete run (with any attached thread rows) followed by Add run.
                let mut dels: Vec<(SplitSide, Vec<DiffRow>)> = Vec::new();
                while i < unified.len() {
                    if let DiffRow::Line {
                        kind: DiffLineKind::Delete,
                        old_line,
                        text,
                        hunk_hash,
                        ..
                    } = &unified[i]
                    {
                        let side = SplitSide {
                            kind: DiffLineKind::Delete,
                            line_no: *old_line,
                            text: text.clone(),
                            hunk_hash: hunk_hash.clone(),
                            emphasis: Vec::new(),
                        };
                        i += 1;
                        let mut attached = Vec::new();
                        while i < unified.len() && is_thread_diff_row(&unified[i]) {
                            attached.push(unified[i].clone());
                            i += 1;
                        }
                        dels.push((side, attached));
                    } else {
                        break;
                    }
                }

                let mut adds: Vec<(SplitSide, Vec<DiffRow>)> = Vec::new();
                while i < unified.len() {
                    if let DiffRow::Line {
                        kind: DiffLineKind::Add,
                        new_line,
                        text,
                        hunk_hash,
                        ..
                    } = &unified[i]
                    {
                        let side = SplitSide {
                            kind: DiffLineKind::Add,
                            line_no: *new_line,
                            text: text.clone(),
                            hunk_hash: hunk_hash.clone(),
                            emphasis: Vec::new(),
                        };
                        i += 1;
                        let mut attached = Vec::new();
                        while i < unified.len() && is_thread_diff_row(&unified[i]) {
                            attached.push(unified[i].clone());
                            i += 1;
                        }
                        adds.push((side, attached));
                    } else {
                        break;
                    }
                }

                fn texts(sides: &[(SplitSide, Vec<DiffRow>)]) -> Vec<&str> {
                    sides.iter().map(|(side, _)| side.text.as_str()).collect()
                }
                for pair in blocks.align(&texts(&dels), &texts(&adds)).iter() {
                    let old = pair.old.map(|i| &dels[i]);
                    let new = pair.new.map(|i| &adds[i]);
                    let side = |from: Option<&(SplitSide, Vec<DiffRow>)>, changes: &[Range<usize>]| {
                        from.map(|(side, _)| SplitSide { emphasis: changes.to_vec(), ..side.clone() })
                    };
                    let left = side(old, &pair.old_changes);
                    let right = side(new, &pair.new_changes);
                    out.push(SplitRow::Pair { left, right });
                    for (_, threads) in old.into_iter().chain(new) {
                        out.extend(threads.iter().cloned().map(SplitRow::Full));
                    }
                }
            }
            other => {
                out.push(SplitRow::Full(other.clone()));
                i += 1;
            }
        }
    }

    out
}

pub fn apply_harvested_replies(
    state: &mut ReviewState,
    diffs: &[FileDiff],
    captured: &str,
) -> usize {
    let parsed = agent::parse_scrollback_replies(captured);
    let mut applied = 0usize;
    for reply in parsed {
        let Some(thread) = state
            .threads
            .iter()
            .find(|t| t.id.as_str() == reply.thread_id)
        else {
            continue;
        };
        if thread.status == ThreadStatus::Resolved {
            continue;
        }
        let already_recorded = thread
            .replies
            .iter()
            .any(|r| r.author == ReplyAuthor::Agent && r.body.trim() == reply.message.trim());
        if already_recorded {
            continue;
        }
        let file_sha = diffs
            .iter()
            .find(|d| d.path == thread.anchor.file)
            .map(|d| d.file_sha.clone());
        if store::apply_agent_reply(
            state,
            &reply.thread_id,
            reply.status,
            reply.message,
            file_sha,
        )
        .is_ok()
        {
            applied += 1;
        }
    }
    applied
}

fn hunk_initial_new_line(hunk: &DiffHunk) -> u32 {
    if hunk.new_count == 0 {
        hunk.new_start.saturating_add(1)
    } else {
        hunk.new_start.max(1)
    }
}

fn hunk_overlaps_symbol(hunk: &DiffHunk, sym: &SymbolNode) -> bool {
    if sym.is_removed() {
        if hunk.lines.is_empty() {
            let old_end = hunk
                .old_start
                .saturating_add(hunk.old_count.saturating_sub(1));
            return hunk.old_count > 0
                && hunk.old_start <= sym.end_line
                && old_end >= sym.start_line;
        }
        return hunk.lines.iter().any(|line| {
            line.kind == DiffLineKind::Delete
                && line
                    .old_line
                    .is_some_and(|o| (sym.start_line..=sym.end_line).contains(&o))
        });
    }

    if hunk.lines.is_empty() {
        let new_end = hunk
            .new_start
            .saturating_add(hunk.new_count.saturating_sub(1));
        return hunk.new_count > 0
            && hunk.new_start <= sym.end_line
            && new_end >= sym.start_line;
    }

    let mut next_new = hunk_initial_new_line(hunk);
    for line in &hunk.lines {
        match line.kind {
            DiffLineKind::Add => {
                let new_ln = line.new_line.unwrap_or(next_new);
                if (sym.start_line..=sym.end_line).contains(&new_ln) {
                    return true;
                }
                next_new = new_ln + 1;
            }
            DiffLineKind::Delete => {
                if sym.start_line < next_new && next_new <= sym.end_line {
                    return true;
                }
            }
            DiffLineKind::Context => {
                if let Some(new_ln) = line.new_line {
                    next_new = new_ln + 1;
                }
            }
        }
    }
    false
}

fn find_containing_symbol(file: &FileDiff, line: u32, kind: DiffLineKind) -> Option<&SymbolNode> {
    file.symbols
        .iter()
        .filter(|s| !s.is_removed() || kind == DiffLineKind::Delete)
        .filter(|s| line >= s.start_line && line <= s.end_line)
        .max_by_key(|s| (s.is_removed(), s.depth))
}

const DEFAULT_SUGGESTION_COMMENT: &str = "Use this replacement.";
const INSTANT_EXPLAIN_PROMPT: &str = "Explain this code concisely without editing files.";

fn push_symbol_thread_rows(inline: &inline_threads::InlineThreads, rows: &mut Vec<SymbolTreeRow>, sym_idx: usize, thread: &ReviewThread) {
    rows.push(SymbolTreeRow::ThreadHeader {
        sym_idx,
        thread_id: thread.id.as_str().to_string(),
    });
    if inline.folded(thread) { return; }
    let is_instant_explain =
        thread.intent == ThreadIntent::Explain && thread.body.trim() == INSTANT_EXPLAIN_PROMPT;
    if is_instant_explain && thread.replies.is_empty() {
        let thinking = if thread.status == ThreadStatus::Queued {
            "Thinking… (queued — waiting for agent explanation)"
        } else {
            "Thinking… (waiting for agent explanation)"
        };
        rows.push(SymbolTreeRow::ThreadBody {
            sym_idx,
            thread_id: thread.id.as_str().to_string(),
            text: thinking.to_string(),
        });
    } else if !is_instant_explain {
        for line in thread.body.lines() {
            rows.push(SymbolTreeRow::ThreadBody {
                sym_idx,
                thread_id: thread.id.as_str().to_string(),
                text: line.to_string(),
            });
        }
    }
    if let Some(suggestion) = &thread.suggestion
        && !suggestion.trim().is_empty()
    {
        for line in suggestion.lines() {
            rows.push(SymbolTreeRow::ThreadSuggestion {
                sym_idx,
                thread_id: thread.id.as_str().to_string(),
                text: line.to_string(),
            });
        }
    }
    for reply in &thread.replies {
        rows.push(SymbolTreeRow::ThreadReply {
            sym_idx,
            thread_id: thread.id.as_str().to_string(),
            author: reply.author,
            created_at: reply.created_at,
            text: reply.body.clone(),
        });
    }
}

fn push_thread_rows(inline: &inline_threads::InlineThreads, rows: &mut Vec<DiffRow>, thread: &ReviewThread) {
    rows.push(DiffRow::ThreadHeader {
        thread_id: thread.id.as_str().to_string(),
    });
    if inline.folded(thread) { return; }
    let is_instant_explain =
        thread.intent == ThreadIntent::Explain && thread.body.trim() == INSTANT_EXPLAIN_PROMPT;
    if is_instant_explain && thread.replies.is_empty() {
        let thinking = if thread.status == ThreadStatus::Queued {
            "Thinking… (queued — waiting for agent explanation)"
        } else {
            "Thinking… (waiting for agent explanation)"
        };
        rows.push(DiffRow::ThreadBody {
            thread_id: thread.id.as_str().to_string(),
            text: thinking.to_string(),
        });
    } else if !is_instant_explain {
        for line in thread.body.lines() {
            rows.push(DiffRow::ThreadBody {
                thread_id: thread.id.as_str().to_string(),
                text: line.to_string(),
            });
        }
    }
    if let Some(suggestion) = &thread.suggestion
        && !suggestion.trim().is_empty()
    {
        for line in suggestion.lines() {
            rows.push(DiffRow::ThreadSuggestion {
                thread_id: thread.id.as_str().to_string(),
                text: line.to_string(),
            });
        }
    }
    for reply in &thread.replies {
        rows.push(DiffRow::ThreadReply {
            thread_id: thread.id.as_str().to_string(),
            author: reply.author,
            created_at: reply.created_at,
            text: reply.body.clone(),
        });
    }
}

fn next_wrapping_pos(positions: &[usize], current: usize, forward: bool) -> usize {
    if forward {
        positions
            .iter()
            .copied()
            .find(|&p| p > current)
            .unwrap_or(positions[0])
    } else {
        positions
            .iter()
            .copied()
            .rev()
            .find(|&p| p < current)
            .unwrap_or(*positions.last().unwrap_or(&0))
    }
}

fn apply_delta(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let next = current as isize + delta;
    next.clamp(0, (len - 1) as isize) as usize
}

/// Extracts candidate symbol identifiers and their 0-based UTF-16 column offsets on a code line,
/// skipping comments, string literals, and common language keywords. Ordered with the highest
/// likelihood reference target first (calls, path/member targets, PascalCase types).
pub fn extract_line_identifier_candidates(line_text: &str) -> Vec<(String, u32)> {
    const KEYWORDS: &[&str] = &[
        "as", "async", "await", "break", "case", "catch", "class", "const", "continue", "crate",
        "def", "default", "do", "dyn", "elif", "else", "end", "enum", "export", "extern", "false",
        "finally", "fn", "for", "from", "func", "function", "go", "if", "impl", "import", "in",
        "interface", "is", "let", "local", "loop", "match", "mod", "move", "mut", "new", "nil",
        "not", "null", "or", "package", "pass", "private", "protected", "pub", "public", "range",
        "ref", "return", "self", "Self", "static", "struct", "super", "switch", "then", "this",
        "throw", "trait", "true", "try", "type", "typeof", "undefined", "unsafe", "use", "var",
        "void", "where", "while", "with", "yield", "and",
    ];

    let bytes = line_text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut in_string: Option<u8> = None;
    let mut tokens: Vec<(String, usize, usize, u32)> = Vec::new();

    while i < len {
        let b = bytes[i];
        if let Some(quote) = in_string {
            if b == b'\\' && i + 1 < len {
                i += 2;
                continue;
            }
            if b == quote {
                in_string = None;
            }
            i += 1;
            continue;
        }

        // Stop at line comments (`//`, `--`, `#` when not Rust attribute `#[`).
        if (b == b'/' && i + 1 < len && bytes[i + 1] == b'/')
            || (b == b'-' && i + 1 < len && bytes[i + 1] == b'-')
            || (b == b'#' && !(i + 1 < len && (bytes[i + 1] == b'[' || bytes[i + 1] == b'!')))
        {
            break;
        }

        if b == b'"' || b == b'`' {
            in_string = Some(b);
            i += 1;
            continue;
        }

        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let end = i;
            let ident = &line_text[start..end];
            if !KEYWORDS.contains(&ident) {
                let col_utf16 = line_text[..start].encode_utf16().count() as u32;
                tokens.push((ident.to_string(), start, end, col_utf16));
            }
            continue;
        }

        i += 1;
    }

    let trimmed = line_text.trim_start();
    let is_import_line = trimmed.starts_with("use ")
        || trimmed.starts_with("pub use ")
        || trimmed.starts_with("import ")
        || trimmed.starts_with("from ");

    let mut ranked: Vec<(i32, usize, String, u32)> = tokens
        .into_iter()
        .enumerate()
        .map(|(ord, (ident, start, end, col))| {
            let before = &line_text[..start];
            let after = line_text[end..].trim_start();
            let mut score = 0i32;

            let is_call = after.starts_with('(') || after.starts_with("::<");
            let after_path = before.ends_with("::") || before.ends_with('.');
            let before_path = after.starts_with("::");
            let is_pascal = ident.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && ident.chars().any(|c| c.is_ascii_lowercase());
            let is_lhs_binding = (before.trim_end().ends_with("let")
                || before.trim_end().ends_with("let mut"))
                && (after.starts_with('=') || after.starts_with(':'));

            if is_import_line {
                if !before_path {
                    score += 90;
                }
                if is_pascal {
                    score += 20;
                }
            }
            if is_call {
                score += 80;
            }
            if after_path {
                score += 65;
            }
            if is_pascal {
                score += 45;
            }
            if before_path && !is_pascal {
                score -= 20;
            }
            if is_lhs_binding {
                score -= 50;
            }
            if ident.len() == 1 {
                score -= 30;
            }

            (score, ord, ident, col)
        })
        .collect();

    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (_, _, ident, col) in ranked {
        if seen.insert((ident.clone(), col)) {
            out.push((ident, col));
        }
    }
    out
}

fn fuzzy_score(hay: &str, q: &str) -> Option<i32> {
    if q.is_empty() {
        return Some(0);
    }
    if hay == q {
        return Some(1000);
    }
    if hay.starts_with(q) {
        return Some(750 - hay.len() as i32);
    }
    if let Some(pos) = hay.find(q) {
        let boundary_bonus = if pos == 0
            || matches!(
                hay.as_bytes()[pos - 1],
                b'/' | b'_' | b'-' | b'.' | b':' | b' '
            ) {
            120
        } else {
            0
        };
        return Some(500 + boundary_bonus - pos as i32);
    }

    let mut qi = q.chars().peekable();
    let mut score = 100i32;
    let mut consecutive = 0i32;
    for ch in hay.chars() {
        if qi.peek().copied() == Some(ch) {
            qi.next();
            consecutive += 1;
            score += 10 + consecutive * 4;
        } else {
            consecutive = 0;
            score -= 1;
        }
    }
    if qi.peek().is_none() {
        Some(score)
    } else {
        None
    }
}

pub fn encode_osc2_title(title: &str) -> String {
    let sanitized: String = title.chars().filter(|c| !c.is_control()).collect();
    format!("\x1b]2;{sanitized}\x1b\\")
}

fn emit_raw_osc(seq: &str) {
    let mut stdout = io::stdout();
    let _ = stdout.write_all(seq.as_bytes());
    let _ = stdout.flush();
}

static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);
static KITTY_ACTIVE_FOR_PANIC: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK_INSTALLED: Once = Once::new();

struct TerminalPanicGuard;

impl TerminalPanicGuard {
    fn enter() -> Self {
        PANIC_HOOK_INSTALLED.call_once(|| {
            let prev = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
                    let mut stdout = io::stdout();
                    if KITTY_ACTIVE_FOR_PANIC.swap(false, Ordering::SeqCst) {
                        let _ = stdout.write_all(input::KITTY_CLEAR_ALL_SEQ.as_bytes());
                    }
                    let _ = stdout.write_all(input::PANIC_RESTORE_SEQ.as_bytes());
                    let _ = stdout.flush();
                    let _ = disable_raw_mode();
                }
                prev(info);
            }));
        });
        TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
        Self
    }
}

impl Drop for TerminalPanicGuard {
    fn drop(&mut self) {
        TERMINAL_ACTIVE.store(false, Ordering::SeqCst);
        KITTY_ACTIVE_FOR_PANIC.store(false, Ordering::SeqCst);
    }
}

fn enter_alt_terminal(stdout: &mut io::Stdout) -> Result<()> {
    execute!(stdout, EnterAlternateScreen).context("failed to enter alternate screen")?;
    if let Err(err) = input::enable_input_modes(stdout)
        .and_then(|()| execute!(stdout, EnableBracketedPaste))
        .and_then(|()| stdout.flush())
    {
        let _ = leave_alt_terminal(stdout);
        return Err(err).context("failed to enable terminal input modes");
    }
    Ok(())
}

fn leave_alt_terminal(writer: &mut impl Write) -> io::Result<()> {
    let _ = execute!(writer, DisableBracketedPaste);
    let _ = input::disable_input_modes(writer);
    let _ = execute!(writer, SetCursorStyle::DefaultUserShape, LeaveAlternateScreen);
    writer.flush()
}

pub(crate) fn leave_alt_terminal_with_kitty(
    writer: &mut impl Write,
    kitty: Option<&crate::kitty::KittySession>,
) -> io::Result<()> {
    if let Some(session) = kitty {
        let _ = session.suspend_cleanup(writer);
    }
    leave_alt_terminal(writer)
}

fn teardown_terminal(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    kitty: Option<&crate::kitty::KittySession>,
) {
    let _ = leave_alt_terminal_with_kitty(terminal.backend_mut(), kitty);
    let _ = terminal.show_cursor();
    let _ = io::stdout().flush();
    let _ = disable_raw_mode();
}

/// RAII guard that cleanly hands off the terminal to a blocking external `$EDITOR`
/// and guarantees full TUI restoration even on spawn failure or early return.
struct TerminalSuspendGuard<'a> {
    terminal: &'a mut Terminal<CrosstermBackend<io::Stdout>>,
    raw_mode_active: &'a mut bool,
    kitty_active: bool,
}

impl<'a> TerminalSuspendGuard<'a> {
    fn enter(
        terminal: &'a mut Terminal<CrosstermBackend<io::Stdout>>,
        raw_mode_active: &'a mut bool,
        kitty: &crate::kitty::KittySession,
    ) -> Self {
        let kitty_active = kitty.is_supported();
        TERMINAL_ACTIVE.store(false, Ordering::SeqCst);
        KITTY_ACTIVE_FOR_PANIC.store(false, Ordering::SeqCst);
        *raw_mode_active = false;
        teardown_terminal(terminal, Some(kitty));
        Self {
            terminal,
            raw_mode_active,
            kitty_active,
        }
    }
}

impl Drop for TerminalSuspendGuard<'_> {
    fn drop(&mut self) {
        let _ = enable_raw_mode();
        TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
        KITTY_ACTIVE_FOR_PANIC.store(self.kitty_active, Ordering::SeqCst);
        *self.raw_mode_active = true;
        let _ = execute!(self.terminal.backend_mut(), EnterAlternateScreen);
        let _ = input::enable_input_modes(self.terminal.backend_mut());
        let _ = execute!(self.terminal.backend_mut(), EnableBracketedPaste);
        let _ = self.terminal.hide_cursor();
        let _ = self.terminal.clear();
        let _ = io::stdout().flush();
    }
}

#[derive(Default)]
struct LoopSyncState {
    last_osc7501: String,
    active_input_cursor: bool,
    last_resume: Option<Vec<String>>,
    last_outer_title: String,
    last_tab_title: String,
    last_viewer_file: Option<String>,
}

impl LoopSyncState {
    fn invalidate_titles(&mut self) {
        self.last_outer_title.clear();
        self.last_tab_title.clear();
        self.last_osc7501.clear();
    }
}

fn run_editor_request(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    req: EditorLaunchRequest,
    watcher_rx: Option<&mpsc::Receiver<WatchKind>>,
    sync: &mut LoopSyncState,
) {
    match req.launch_mode {
        LaunchMode::DetachedGui => {
            let outcome = editor::execute_editor_launch(&req);
            app.show_editor_outcome(&req, &outcome);
        }
        LaunchMode::BlockingTerminal => {
            let label = Path::new(&req.display_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&req.display_path);
            let rex_anchor = app
                .rex
                .as_ref()
                .and_then(|_| app.review_block_id().map(str::to_owned));
            let active_host = if rex_anchor.is_some() {
                Some(crate::host::Host::Rex)
            } else {
                crate::host::Host::detect()
            };
            if let Some(host) = active_host {
                let Some(resolved) = editor::resolve_program_in_path(
                    &req.program,
                    std::env::var_os("PATH").as_deref(),
                ) else {
                    let outcome = EditorExecOutcome::SpawnFailed {
                        message: format!("Editor binary `{}` not found in PATH.", req.program),
                    };
                    app.show_editor_outcome(&req, &outcome);
                    return;
                };
                let split_result = if let (Some(rex), Some(anchor_block)) =
                    (app.rex.as_ref(), rex_anchor.as_deref())
                {
                    rex.open_editor_split(anchor_block, &req.cwd, label, &resolved, &req.args)
                } else {
                    let mut argv = Vec::with_capacity(1 + req.args.len());
                    argv.push(resolved.to_string_lossy().into_owned());
                    argv.extend(req.args.iter().cloned());
                    let beside = host.own_pane();
                    host.split_beside(beside.as_deref(), &req.cwd, label, &argv)
                };
                if let Ok(block_id) = split_result {
                    let outcome = EditorExecOutcome::OpenedInPane { block_id };
                    app.show_editor_outcome(&req, &outcome);
                    return;
                }
            }
            let outcome = {
                let _guard = TerminalSuspendGuard::enter(
                    terminal,
                    &mut app.raw_mode_active,
                    &app.kitty,
                );
                editor::execute_editor_launch(&req)
            };
            while event::poll(Duration::ZERO).unwrap_or(false) {
                let _ = event::read();
            }
            let _ = execute!(terminal.backend_mut(), SetCursorStyle::DefaultUserShape);
            sync.active_input_cursor = false;
            if let Ok((cols, _)) = crossterm::terminal::size() {
                app.on_resize(cols);
            }
            sync.invalidate_titles();
            if let Some(rx) = watcher_rx {
                while rx.try_recv().is_ok() {}
            }
            app.reload_all(false);
            app.show_editor_outcome(&req, &outcome);
        }
    }
}

fn prepare_app(
    repo: RepoContext,
    store: Option<Store>,
    mut state: ReviewState,
    launch: LaunchOptions,
) -> Result<App> {
    let rex = store.as_ref().and_then(|_| crate::rex::detect());

    let mut state_dirty = false;
    if let Some(scope) = launch.scope {
        state.scope = scope;
        state_dirty = true;
    }
    if let Some(agent_block) = launch.agent_block.clone() {
        anyhow::ensure!(state.rex.agent_block_id.as_ref() == Some(&agent_block)
            || !state.threads.iter().any(|t| t.status == ThreadStatus::Queued),
            "Queued feedback belongs to another agent. Reopen without --agent-block.");
        state.rex.agent_block_id = Some(agent_block);
        state_dirty = true;
    }
    if let Some(ref rex_client) = rex
        && let Some(ref cur) = rex_client.current_block
        && state.rex.review_block_id.as_deref() != Some(cur.as_str())
    {
        state.rex.review_block_id = Some(cur.clone());
        state_dirty = true;
    }
    if state_dirty && let Some(store) = &store {
        store.save(&state)?;
    }

    let mut diffs = vcs::load_view_diffs(&repo, &state, state.scope, &mut [])?;
    let mut fallback_notice: Option<String> = None;

    if launch.scope.is_none() && state.scope == DiffScope::Uncommitted && diffs.files.is_empty() {
        let branch_diffs = vcs::load_view_diffs(&repo, &state, DiffScope::Branch, &mut [])?;
        if !branch_diffs.files.is_empty() {
            state.scope = DiffScope::Branch;
            diffs = branch_diffs;
            fallback_notice = Some(
                "Working tree clean — showing branch diff (press v to switch scope)".to_string(),
            );
        } else {
            let commit_diffs = vcs::load_view_diffs(&repo, &state, DiffScope::LastCommit, &mut [])?;
            if !commit_diffs.files.is_empty() {
                state.scope = DiffScope::LastCommit;
                diffs = commit_diffs;
                fallback_notice = Some(
                    "Working tree clean — showing last commit (press v to switch scope)".to_string(),
                );
            }
        }
    }

    let (init_cols, _) = crossterm::terminal::size().unwrap_or((100, 30));
    let mut app = App::from_view(repo, store, state, diffs, rex, init_cols, &launch);
    match crate::config::Config::load() {
        Ok(cfg) => {
            if let Err(err) = app.apply_config(cfg) {
                app.show_warning(format!("config.toml ignored: {err}"));
            }
        }
        Err(err) => {
            app.show_warning(format!("config.toml ignored: {err}"));
        }
    }
    if let Some(msg) = fallback_notice
        && app.status_message.is_none()
    {
        app.show_status(msg);
    }

    Ok(app)
}

pub fn run_tui(
    repo: RepoContext,
    store: Option<Store>,
    state: ReviewState,
    launch: LaunchOptions,
) -> Result<()> {
    let mut app = prepare_app(repo, store, state, launch)?;
    let mut memory = HashMap::new();
    let osc7577_token = app
        .store
        .as_ref()
        .and_then(|_| std::env::var("OSC7577_TOKEN").ok())
        .filter(|s| !s.is_empty());

    let state_dir = app.store.as_ref().and_then(|_| Store::default_dir().ok());
    let mut watcher = start_fs_watcher(&app.repo, state_dir.as_deref());

    enable_raw_mode().context("failed to enable raw terminal mode")?;
    let panic_guard = TerminalPanicGuard::enter();
    app.raw_mode_active = true;
    app.refresh_theme();
    app.watch_agent();
    let theme_rx = app
        .rex
        .as_ref()
        .zip(app.review_block_id())
        .map(|(rex, block)| watch::start_theme_watcher(rex.clone(), block.to_owned()));
    let mut theme_changed = false;
    crate::kitty::warm_svg_fonts_async();
    app.enable_async_graphics();

    let mut stdout = io::stdout();
    if let Err(err) = enter_alt_terminal(&mut stdout) {
        app.raw_mode_active = false;
        drop(panic_guard);
        let _ = disable_raw_mode();
        return Err(err);
    }
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = match Terminal::new(backend) {
        Ok(t) => t,
        Err(err) => {
            let mut out = io::stdout();
            let _ = leave_alt_terminal(&mut out);
            app.raw_mode_active = false;
            drop(panic_guard);
            let _ = disable_raw_mode();
            return Err(err).context("failed to initialize ratatui terminal");
        }
    };

    #[cfg(unix)]
    let actions = actions::Listener::start();
    #[cfg(not(unix))]
    let listening = false;
    #[cfg(unix)]
    let listening = actions.is_some();

    let mut sync = LoopSyncState::default();

    let run_result = (|| -> Result<()> {
        loop {
            let osc7501 = encode_osc7501(&app.build_osc7501_report());
            if osc7501 != sync.last_osc7501 {
                emit_raw_osc(&osc7501);
                sync.last_osc7501 = osc7501;
            }

            let panel_title = app.build_outer_panel_title();
            if panel_title != sync.last_outer_title {
                emit_raw_osc(&encode_osc2_title(&panel_title));
                if let (Some(rex), Some(review_block)) = (app.rex.as_ref(), app.review_block_id()) {
                    let _ = rex.set_block_label(review_block, &panel_title);
                }
                sync.last_outer_title = panel_title;
            }

            let tab_title = app.build_outer_tab_title();
            if tab_title != sync.last_tab_title {
                if let (Some(rex), Some(review_block)) = (app.rex.as_ref(), app.review_block_id()) {
                    let _ = rex.set_dedicated_window_label(review_block, &tab_title);
                }
                sync.last_tab_title = tab_title;
            }

            let cur_file = app.active_file().map(|f| f.path.clone());
            if cur_file != sync.last_viewer_file {
                if app.state.rex.viewer_block_id.is_some() {
                    app.auto_sync_viewer_if_linked();
                }
                sync.last_viewer_file = cur_file;
            }

            let argv = app.build_osc7577_argv();
            if Some(&argv) != sync.last_resume.as_ref()
                && let Some(ref token) = osc7577_token
            {
                if let Ok(seq) = encode_osc7577_resume(
                    std::process::id(),
                    unix_now(),
                    &argv,
                    Some(&app.state.repo_root),
                    token,
                ) {
                    emit_raw_osc(&seq);
                }
                sync.last_resume = Some(argv);
            }

            let active_input = app.has_active_text_input();
            if active_input != sync.active_input_cursor {
                sync.active_input_cursor = active_input;
                let style = if sync.active_input_cursor {
                    SetCursorStyle::BlinkingBar
                } else {
                    SetCursorStyle::DefaultUserShape
                };
                execute!(terminal.backend_mut(), style)?;
            }
            let sync_kitty = app.raw_mode_active && app.kitty.is_supported();
            if sync_kitty {
                let _ = execute!(terminal.backend_mut(), BeginSynchronizedUpdate);
            }
            let draw_result = terminal
                .draw(|frame| {
                    render::draw(frame, &app);
                    if app.raw_mode_active {
                        let _ = app.kitty.flush_to(&mut io::stdout());
                    }
                })
                .map(|_| ());
            if sync_kitty {
                let _ = execute!(terminal.backend_mut(), EndSynchronizedUpdate);
            }
            draw_result?;

            if app.should_quit {
                break;
            }

            let watcher_rx = watcher.as_ref().map(|(_, rx)| rx);
            loop {
                if let Some(rx) = watcher_rx {
                    let mut saw_repo = false;
                    let mut saw_state = false;
                    while let Ok(kind) = rx.try_recv() {
                        match kind {
                            WatchKind::Repo => saw_repo = true,
                            WatchKind::State => saw_state = true,
                        }
                    }
                    if saw_repo {
                        app.reload_all(false);
                        break;
                    } else if saw_state && app.disk_shared_state_differs() {
                        app.reload_state_only();
                        break;
                    }
                }

                theme_changed |= std::mem::take(&mut app.theme_refresh_requested)
                    || theme_rx.as_ref().is_some_and(|rx| rx.try_iter().count() > 0);
                // The colors come back through the same input that carries key presses.
                if theme_changed && !event::poll(Duration::ZERO)? {
                    theme_changed = false;
                    app.refresh_theme();
                    break;
                }

                if app.rounds.as_mut().is_some_and(rounds::Panel::poll) {
                    break;
                }
                if app.poll_repo_search()
                    || app.poll_pr()
                    || app.poll_batch_publish()
                    || app.poll_lsp()
                    || app.poll_graphics()
                {
                    break;
                }
                #[cfg(unix)]
                if actions.as_ref().is_some_and(|listener| listener.poll(&mut app)) {
                    break;
                }
                let now = Instant::now();
                if app.kitty.reap_lingering(now) > 0 && app.raw_mode_active {
                    let _ = app.kitty.flush_to(&mut io::stdout());
                }
                if app.expire_status(now) {
                    break;
                }
                let polling = listening || watcher_rx.is_some() || theme_rx.is_some()
                    || app.repo_search_running()
                    || app.lsp.waiting() || app.pr.loading() || app.pr.is_refreshing()
                    || app.batch_publishing()
                    || app.graphics_loading()
                    || app.rounds.as_ref().is_some_and(rounds::Panel::loading);
                let pr_deadline = (app.overlay == Overlay::PullRequest)
                    .then(|| app.pr.poll_deadline())
                    .flatten();
                let next_deadline = [
                    app.status_deadline,
                    pr_deadline,
                    app.kitty.next_linger_deadline(),
                ]
                .into_iter()
                .flatten()
                .min();
                let timeout = next_deadline.map(|deadline| deadline.saturating_duration_since(now));
                let wait = if polling {
                    let interval = Duration::from_millis(120);
                    Some(timeout.map_or(interval, |t| t.min(interval)))
                } else {
                    timeout
                };
                if let Some(wait) = wait && !event::poll(wait)? {
                    app.save_resume();
                    continue;
                }
                match event::read()? {
                    Event::Paste(text) => app.handle_paste(text),
                    Event::Key(key) if key.kind == KeyEventKind::Press => app.handle_key(key),
                    Event::Mouse(mouse) if mouse.kind != MouseEventKind::Moved => {
                        app.handle_mouse(mouse)
                    }
                    Event::Resize(cols, _rows) => app.on_resize(cols),
                    _ => continue,
                }
                break;
            }

            if let Some(path) = app.pending_checkout.take() {
                app.save_resume();
                let kitty_supported = app.kitty.is_supported();
                let kitty_cell_px = app.kitty.cell_pixel_size();
                let csi16t_cell_px = app.csi16t_cell_px;
                match app.switch_checkout(&path, &mut memory) {
                    Ok(()) => {
                        app.kitty =
                            crate::kitty::KittySession::new(kitty_supported, kitty_cell_px);
                        app.csi16t_cell_px = csi16t_cell_px;
                        if kitty_supported {
                            app.kitty.evict_all();
                        }
                        if app.raw_mode_active {
                            app.refresh_cell_pixel_size();
                        }
                        KITTY_ACTIVE_FOR_PANIC
                            .store(app.kitty.is_supported(), Ordering::SeqCst);
                        watcher = start_fs_watcher(&app.repo, state_dir.as_deref());
                        app.watch_agent();
                        sync.invalidate_titles();
                        sync.last_viewer_file = None;
                    }
                    Err(err) => app.show_error(format!("Cannot switch checkout: {err}")),
                }
                continue;
            }
            if let Some(req) = app.pending_editor_launch.take() {
                run_editor_request(
                    &mut terminal,
                    &mut app,
                    req,
                    watcher_rx,
                    &mut sync,
                );
            }
        }
        Ok(())
    })();

    app.save_resume();
    app.raw_mode_active = false;
    drop(panic_guard);
    teardown_terminal(&mut terminal, Some(&app.kitty));

    if app.explicit_quit {
        if let Some(ref token) = osc7577_token {
            let clear_seq = encode_osc7577_clear(std::process::id(), unix_now(), token);
            emit_raw_osc(&clear_seq);
        }
        let clear_status = encode_osc7501(&ProgramStatusReport {
            state: Osc7501State::Clear,
            ..Default::default()
        });
        emit_raw_osc(&clear_status);
    }

    run_result
}

pub(crate) fn probe_standalone_theme() -> Theme {
    if theme::no_color_requested() {
        return Theme::no_color();
    }
    let light_hint = theme::detect_colorfgbg_light();
    let rex = crate::rex::detect();
    let block_id = rex
        .as_ref()
        .and_then(|r| r.current_block.as_deref())
        .filter(|s| !s.trim().is_empty());

    if let Some(rex) = rex.as_ref()
        && block_id.is_some()
        && rex.is_local_rex_session()
        && let Some(local_theme) = theme::load_local_rex_macos_theme()
    {
        return local_theme;
    }

    if let Some(mut pal) = theme::probe_pty_capabilities(THEME_PROBE_TIMEOUT).palette {
        if let (Some(rex), Some(block_id)) = (rex.as_ref(), block_id)
            && let Ok(vt) = rex.query_terminal_palette(block_id)
        {
            let rex_pal = theme::parse_osc_palette_stream(&vt);
            for (slot, candidate) in pal.ansi.iter_mut().zip(rex_pal.ansi.iter()) {
                if slot.is_none() {
                    *slot = *candidate;
                }
            }
        }
        return Theme::from_palette_with_hint(pal, light_hint);
    }

    if let (Some(rex), Some(block_id)) = (rex.as_ref(), block_id)
        && let Ok(vt) = rex.query_terminal_palette(block_id)
        && let Some(t) = Theme::from_rex_vt_palette(&vt, light_hint)
    {
        return t;
    }

    Theme::ansi_fallback_with_light(light_hint.unwrap_or(false))
}

fn draw_repo_picker_frame(
    frame: &mut ratatui::Frame<'_>,
    base_dir: &Path,
    filtered: &[&crate::vcs::DiscoveredRepo],
    filter: &TextInput,
    selected: usize,
    theme: &Theme,
) -> (Rect, usize) {
    use ratatui::style::Style;
    use ratatui::widgets::{List, Paragraph, Wrap};

    let area = frame.area();
    if area.width < 40 || area.height < 10 {
        frame.render_widget(
            Paragraph::new("Terminal too small. Resize to 40×10.").wrap(Wrap { trim: true }),
            area,
        );
        return (Rect::default(), 0);
    }

    let title = format!("Pick repository · {}", base_dir.display());
    let (_, inner) = render::popup::Popup::picker(area, 96).draw_themed(
        frame,
        theme,
        &title,
        "↑↓ select   Enter open   Esc quit",
        2 + filtered.len().max(1),
    );
    let query_row = Rect {
        height: inner.height.min(1),
        ..inner
    };
    render::popup::render_query_with_chip(
        frame,
        query_row,
        theme,
        "Repos",
        filter,
        "Filter repositories",
    );

    let status_row = Rect {
        y: inner.y.saturating_add(1),
        height: inner.height.saturating_sub(1).min(1),
        ..inner
    };
    if status_row.height > 0 {
        let summary = format!("{} repositories", filtered.len());
        frame.render_widget(
            List::new(vec![render::popup::section_header(
                &render::truncate_ellipsis(&summary, status_row.width.saturating_sub(1) as usize),
                theme,
            )]),
            status_row,
        );
    }

    let list_area = Rect {
        y: inner.y.saturating_add(2),
        height: inner.height.saturating_sub(2),
        ..inner
    };
    if list_area.height == 0 {
        return (list_area, 0);
    }
    if filtered.is_empty() {
        frame.render_widget(
            Paragraph::new(" No matching repositories.").style(Style::default().fg(theme.text_muted)),
            list_area,
        );
        return (list_area, 0);
    }

    let visible_height = list_area.height as usize;
    let clamped = selected.min(filtered.len().saturating_sub(1));
    let scroll = render::compute_scroll(clamped, filtered.len(), visible_height);

    let mut items = Vec::new();
    for (idx, repo) in filtered
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_height)
    {
        let vcs_tag = format!("[{}]", repo.vcs);
        let status_text = if repo.dirty_count > 0 {
            format!("{} changed", repo.dirty_count)
        } else {
            "clean".to_string()
        };
        items.push(render::popup::picker_row(
            &vcs_tag,
            &repo.rel_path,
            &status_text,
            false,
            list_area.width,
            theme,
            idx == clamped,
        ));
    }

    frame.render_widget(List::new(items), list_area);
    (list_area, scroll)
}

/// Interactive fallback repository picker used when `rex-scope view` is started in a
/// workspace directory above repositories (for example `~/Projects`).
pub fn run_repo_picker(
    base_dir: &Path,
    repos: Vec<crate::vcs::DiscoveredRepo>,
) -> Result<Option<std::path::PathBuf>> {
    let mut filter = TextInput::default();
    let mut selected: usize = 0;
    let mut list_inner_area = Rect::default();
    let mut list_offset: usize = 0;

    enable_raw_mode().context("failed to enable raw terminal mode")?;
    let panic_guard = TerminalPanicGuard::enter();
    let theme = probe_standalone_theme();

    let mut stdout = io::stdout();
    if let Err(err) = enter_alt_terminal(&mut stdout) {
        drop(panic_guard);
        let _ = disable_raw_mode();
        return Err(err);
    }
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = match Terminal::new(backend) {
        Ok(t) => t,
        Err(err) => {
            let mut out = io::stdout();
            let _ = leave_alt_terminal(&mut out);
            drop(panic_guard);
            let _ = disable_raw_mode();
            return Err(err).context("failed to initialize ratatui terminal");
        }
    };

    let pick_result = (|| -> Result<Option<std::path::PathBuf>> {
        let mut dirty = true;
        let mut cursor_bar = false;
        loop {
            let needle = filter.to_lowercase();
            let filtered: Vec<&crate::vcs::DiscoveredRepo> = repos
                .iter()
                .filter(|r| {
                    needle.is_empty()
                        || r.rel_path.to_lowercase().contains(&needle)
                        || r.name.to_lowercase().contains(&needle)
                })
                .collect();

            if selected >= filtered.len() {
                selected = filtered.len().saturating_sub(1);
            }

            if dirty {
                if !cursor_bar {
                    execute!(terminal.backend_mut(), SetCursorStyle::BlinkingBar)?;
                    cursor_bar = true;
                }
                terminal.draw(|frame| {
                    (list_inner_area, list_offset) =
                        draw_repo_picker_frame(frame, base_dir, &filtered, &filter, selected, &theme);
                })?;
                dirty = false;
            }

            match event::read()? {
                Event::Paste(text) => {
                    let cleaned = input::clean_paste(&text, false);
                    if !cleaned.is_empty() {
                        filter.insert(&cleaned);
                        selected = 0;
                        dirty = true;
                    }
                }
                Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                    KeyCode::Esc => return Ok(None),
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Ok(None);
                    }
                    KeyCode::Char('q') if filter.is_empty() && key.modifiers.is_empty() => {
                        return Ok(None);
                    }
                    KeyCode::Down => {
                        if !filtered.is_empty() {
                            selected = (selected + 1).min(filtered.len() - 1);
                            dirty = true;
                        }
                    }
                    KeyCode::Up => {
                        selected = selected.saturating_sub(1);
                        dirty = true;
                    }
                    KeyCode::Char('j') if filter.is_empty() && key.modifiers.is_empty() => {
                        if !filtered.is_empty() {
                            selected = (selected + 1).min(filtered.len() - 1);
                            dirty = true;
                        }
                    }
                    KeyCode::Char('k') if filter.is_empty() && key.modifiers.is_empty() => {
                        selected = selected.saturating_sub(1);
                        dirty = true;
                    }
                    KeyCode::Enter => {
                        if let Some(repo) = filtered.get(selected) {
                            return Ok(Some(std::path::PathBuf::from(&repo.path)));
                        }
                    }
                    _ => match filter.edit(key) {
                        Edit::Changed => {
                            selected = 0;
                            dirty = true;
                        }
                        Edit::Moved => dirty = true,
                        Edit::Ignored => {}
                    },
                },
                Event::Mouse(mouse) if mouse.kind != MouseEventKind::Moved => match mouse.kind {
                    MouseEventKind::ScrollUp => {
                        selected = selected.saturating_sub(1);
                        dirty = true;
                    }
                    MouseEventKind::ScrollDown => {
                        if !filtered.is_empty() {
                            selected = (selected + 1).min(filtered.len() - 1);
                            dirty = true;
                        }
                    }
                    MouseEventKind::Down(MouseButton::Left)
                        if rect_contains(list_inner_area, mouse.column, mouse.row) =>
                    {
                        let idx = list_offset + (mouse.row - list_inner_area.y) as usize;
                        if let Some(repo) = filtered.get(idx) {
                            if idx == selected {
                                return Ok(Some(std::path::PathBuf::from(&repo.path)));
                            }
                            selected = idx;
                            dirty = true;
                        }
                    }
                    _ => {}
                },
                Event::Resize(_, _) => {
                    dirty = true;
                }
                _ => {}
            }
        }
    })();

    drop(panic_guard);
    teardown_terminal(&mut terminal, None);
    pick_result
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use crate::model::{DiffLine, FileImportance, VcsKind};

    #[test]
    fn editor_cursor_line_prefers_nearest_surviving_line_in_same_hunk_then_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = FileDiff {
            path: "src/lib.rs".into(),
            old_path: None,
            status: FileStatus::Modified,
            importance: FileImportance::Core,
            muted: false,
            binary: false,
            added: 2,
            deleted: 3,
            file_sha: "sha".into(),
            hunks: vec![
                DiffHunk {
                    header: "@@ -1,2 +1,2 @@".into(),
                    old_start: 1,
                    old_count: 2,
                    new_start: 1,
                    new_count: 2,
                    hash: "h1".into(),
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Context,
                            old_line: Some(1),
                            new_line: Some(1),
                            text: "fn a() {}".into(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Add,
                            old_line: None,
                            new_line: Some(2),
                            text: "fn b() {}".into(),
                        },
                    ],
                },
                DiffHunk {
                    header: "@@ -20,3 +20,2 @@".into(),
                    old_start: 20,
                    old_count: 3,
                    new_start: 20,
                    new_count: 2,
                    hash: "h2".into(),
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Delete,
                            old_line: Some(20),
                            new_line: None,
                            text: "let old_one = 1;".into(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Delete,
                            old_line: Some(21),
                            new_line: None,
                            text: "let old_two = 2;".into(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Context,
                            old_line: Some(22),
                            new_line: Some(20),
                            text: "let kept = 3;".into(),
                        },
                    ],
                },
                DiffHunk {
                    header: "@@ -40,1 +39,0 @@".into(),
                    old_start: 40,
                    old_count: 1,
                    new_start: 39,
                    new_count: 0,
                    hash: "h3".into(),
                    lines: vec![DiffLine {
                        kind: DiffLineKind::Delete,
                        old_line: Some(40),
                        new_line: None,
                        text: "fn removed_only() {}".into(),
                    }],
                },
            ],
            symbols: vec![],
        };

        let repo = RepoContext {
            root: tmp.path().to_path_buf(),
            vcs: VcsKind::Git,
            default_branch: Some("main".into()),
        };
        let state = Store::fresh(
            &tmp.path().to_string_lossy(),
            VcsKind::Git,
            DiffScope::Uncommitted,
            Some("main".into()),
        );
        let view = vcs::ViewDiffs {
            files: vec![file.clone()],
            ..Default::default()
        };
        let mut app = App::from_view(repo, None, state, view, None, 120, &LaunchOptions::default());
        app.focus = Focus::Main;
        app.view_mode = ViewMode::FullFileDiff;

        // Unified: on the first deleted line of hunk 2 (`let old_one = 1;`),
        // hunk 1's line 2 is closer in raw row distance (2 rows away across hunk header),
        // but same-hunk surviving line 20 (2 rows down) MUST win.
        app.diff_layout = DiffLayout::Unified;
        let unified_rows = app.diff_rows();
        let hunk2_del1 = unified_rows
            .iter()
            .position(|r| matches!(r, DiffRow::Line { text, .. } if text == "let old_one = 1;"))
            .unwrap();
        app.diff_cursor = hunk2_del1;
        assert_eq!(app.editor_cursor_line(&file), Some(20));

        // Pure-deletion hunk 3 has no surviving lines; falls back to nearest surviving line in file (line 20).
        let hunk3_del = unified_rows
            .iter()
            .position(|r| matches!(r, DiffRow::Line { text, .. } if text == "fn removed_only() {}"))
            .unwrap();
        app.diff_cursor = hunk3_del;
        assert_eq!(app.editor_cursor_line(&file), Some(20));

        // Split: same-hunk surviving line 20 wins over hunk 1's line 2.
        app.diff_layout = DiffLayout::Split;
        let split_rows = app.split_diff_rows();
        let split_hunk2_del1 = split_rows
            .iter()
            .position(|r| {
                matches!(
                    r,
                    SplitRow::Pair { left: Some(s), .. } if s.text == "let old_one = 1;"
                )
            })
            .unwrap();
        app.diff_cursor = split_hunk2_del1;
        assert_eq!(app.editor_cursor_line(&file), Some(20));

        // Split pure-deletion hunk falls back to nearest surviving line in file (line 20).
        let split_hunk3_del = split_rows
            .iter()
            .position(|r| {
                matches!(
                    r,
                    SplitRow::Pair { left: Some(s), .. } if s.text == "fn removed_only() {}"
                )
            })
            .unwrap();
        app.diff_cursor = split_hunk3_del;
        assert_eq!(app.editor_cursor_line(&file), Some(20));
    }

    #[test]
    fn pr_ci_state_polling_and_osc7501_report() {
        use crate::forge::{Check, PullRequest, PullRequestTarget};

        assert_eq!(pr::classify_ci_state(&[]), None);
        assert_eq!(
            pr::classify_ci_state(&[
                Check { name: "build".into(), status: "SUCCESS".into(), ..Default::default() },
                Check { name: "lint".into(), status: "SKIPPED".into(), ..Default::default() },
            ]),
            Some(pr::CiState::Passed { count: 2 })
        );
        assert_eq!(
            pr::classify_ci_state(&[
                Check { name: "build".into(), status: "SUCCESS".into(), ..Default::default() },
                Check { name: "test".into(), status: "FAILURE".into(), ..Default::default() },
            ]),
            Some(pr::CiState::Failed { count: 1 })
        );
        assert_eq!(
            pr::classify_ci_state(&[
                Check { name: "build".into(), status: "FAILURE".into(), ..Default::default() },
                Check { name: "e2e".into(), status: "IN_PROGRESS".into(), ..Default::default() },
                Check { name: "lint".into(), status: "QUEUED".into(), ..Default::default() },
            ]),
            Some(pr::CiState::Pending { count: 2 })
        );

        let make_pr = |checks: Vec<Check>| PullRequest {
            allow_local_jumps: true,
            number: 42,
            title: "Improve Rex integration".into(),
            url: "https://github.com/org/repo/pull/42".into(),
            author: "dev".into(),
            source: "feat".into(),
            target: "main".into(),
            head_sha: Some("deadbeef".into()),
            state: "OPEN".into(),
            body: "Line 1\n\nLine 2\n\nLine 3\n\nLine 4".into(),
            checks,
            discussion: vec![],
            warnings: vec![],
        };

        let tmp = tempfile::tempdir().unwrap();
        let repo = RepoContext {
            root: tmp.path().to_path_buf(),
            vcs: VcsKind::Git,
            default_branch: Some("main".into()),
        };
        let state = Store::fresh(
            &tmp.path().to_string_lossy(),
            VcsKind::Git,
            DiffScope::Uncommitted,
            Some("main".into()),
        );
        let mut app = App::from_view(
            repo,
            None,
            state,
            vcs::ViewDiffs::default(),
            None,
            100,
            &LaunchOptions::default(),
        );
        app.overlay = Overlay::PullRequest;

        // 1. Initial load with pending checks schedules 10s poll and reports OSC 7501 Working.
        let (tx, rx) = mpsc::channel();
        app.pr = pr::Panel::receiving(PullRequestTarget::Current, rx);
        tx.send(Ok(make_pr(vec![
            Check { name: "ci".into(), status: "IN_PROGRESS".into(), ..Default::default() },
            Check { name: "lint".into(), status: "SUCCESS".into(), ..Default::default() },
        ])))
        .unwrap();
        assert!(app.poll_pr());
        assert_eq!(app.pr.ci_state(), Some(pr::CiState::Pending { count: 1 }));
        assert!(app.pr.poll_deadline().is_some());

        let rep = app.build_osc7501_report();
        assert_eq!(rep.state, Osc7501State::Working);
        assert_eq!(rep.msg.as_deref(), Some("PR #42: 1 check running"));

        // 2. Active agent Blocked or Working state MUST NOT be overridden by PR CI status.
        app.state.threads.push(ReviewThread {
            review_note: None,
            id: ThreadId::from_index(1),
            anchor: ThreadAnchor {
                kind: AnchorKind::File,
                file: "src/lib.rs".into(),
                symbol_path: None,
                start_line: 1,
                end_line: 1,
                hunk_hash: String::new(),
                file_sha: None,
                snippet: String::new(),
                context_before: Vec::new(),
                context_after: Vec::new(),
            },
            intent: ThreadIntent::Question,
            status: ThreadStatus::NeedsHuman,
            body: "decide".into(),
            suggestion: None,
            drift: None,
            auto_submit: false,
            visibility: crate::model::ThreadVisibility::Private,
            host_ref: None,
            round: 1,
            created_at: 0,
            replies: vec![],
        });
        assert_eq!(app.build_osc7501_report().state, Osc7501State::Blocked);

        app.state.threads[0].status = ThreadStatus::Sent;
        assert_eq!(app.build_osc7501_report().state, Osc7501State::Working);
        assert!(
            app.build_osc7501_report()
                .msg
                .as_deref()
                .unwrap_or_default()
                .contains("comment")
        );

        // Once agent is Done/Idle, PR CI status is emitted again.
        app.state.threads[0].status = ThreadStatus::Resolved;

        // 3. Silent background refresh preserves cursor and stops polling when checks settle to Failed.
        app.pr.scroll(4);
        let saved_cursor = app.pr.cursor_for_test().unwrap();
        assert!(saved_cursor > 0);
        let (tx2, rx2) = mpsc::channel();
        app.pr.set_silent_refresh_for_test(rx2);
        tx2.send(Ok(make_pr(vec![
            Check { name: "ci".into(), status: "FAILURE".into(), ..Default::default() },
            Check { name: "lint".into(), status: "SUCCESS".into(), ..Default::default() },
        ])))
        .unwrap();
        assert!(app.poll_pr());
        assert_eq!(app.pr.cursor_for_test(), Some(saved_cursor));
        assert_eq!(app.pr.ci_state(), Some(pr::CiState::Failed { count: 1 }));
        assert!(app.pr.poll_deadline().is_none());
        let rep_fail = app.build_osc7501_report();
        assert_eq!(rep_fail.state, Osc7501State::Error);
        assert_eq!(rep_fail.msg.as_deref(), Some("PR #42: 1 check failed"));

        // 4. Passed checks emit Done and no polling.
        let (tx3, rx3) = mpsc::channel();
        app.pr.set_silent_refresh_for_test(rx3);
        tx3.send(Ok(make_pr(vec![
            Check { name: "ci".into(), status: "SUCCESS".into(), ..Default::default() },
            Check { name: "lint".into(), status: "SUCCESS".into(), ..Default::default() },
        ])))
        .unwrap();
        assert!(app.poll_pr());
        assert_eq!(app.pr.ci_state(), Some(pr::CiState::Passed { count: 2 }));
        assert!(app.pr.poll_deadline().is_none());
        let rep_pass = app.build_osc7501_report();
        assert_eq!(rep_pass.state, Osc7501State::Done);
        assert_eq!(rep_pass.msg.as_deref(), Some("PR #42: 2 checks passed"));

        // 5. Closing PR overlay stops reporting PR CI status.
        app.overlay = Overlay::None;
        assert_eq!(app.build_osc7501_report().state, Osc7501State::Idle);
    }

    #[test]
    fn pr_polling_pauses_after_idle_and_resumes_on_user_event() {
        use crate::forge::{Check, PullRequest, PullRequestTarget};

        let tmp = tempfile::tempdir().unwrap();
        let store = Store::with_root(tmp.path().join("state"));
        let state = store
            .load_or_create(
                tmp.path().to_str().unwrap(),
                crate::model::VcsKind::Git,
                None,
                Some(DiffScope::Uncommitted),
            )
            .unwrap();
        let repo = RepoContext {
            root: tmp.path().to_path_buf(),
            vcs: crate::model::VcsKind::Git,
            default_branch: None,
        };
        let mut app = App::new(repo, store, state, Vec::new(), None, 120, &LaunchOptions::default());
        app.overlay = Overlay::PullRequest;
        let (tx, rx) = mpsc::channel();
        app.pr = pr::Panel::receiving(PullRequestTarget::Current, rx);
        tx.send(Ok(PullRequest {
            number: 42,
            title: "Idle test".into(),
            url: "https://github.com/org/repo/pull/42".into(),
            author: "dev".into(),
            state: "OPEN".into(),
            source: "feat".into(),
            target: "main".into(),
            head_sha: Some("abc".into()),
            body: String::new(),
            checks: vec![Check {
                name: "ci".into(),
                status: "IN_PROGRESS".into(),
                ..Default::default()
            }],
            discussion: Vec::new(),
            warnings: Vec::new(),
            allow_local_jumps: true,
        }))
        .unwrap();
        assert!(app.poll_pr());
        assert!(!app.pr.is_idle_paused_for_test());
        assert!(app.pr.poll_deadline().is_some());

        // Advance time past PR_IDLE_PAUSE: polling pauses and no refresh is started.
        let future = app.last_activity + pr::PR_IDLE_PAUSE + Duration::from_secs(1);
        assert!(app.poll_pr_at(future));
        assert!(app.pr.is_idle_paused_for_test());
        assert!(app.pr.poll_deadline().is_none());
        assert!(!app.pr.is_refreshing());

        // User event immediately resumes polling.
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert!(!app.pr.is_idle_paused_for_test());
        assert!(app.pr.poll_deadline().is_some());
    }
}
