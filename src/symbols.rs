use crate::languages::{LangKind, detect_lang, ts_language};
use crate::model::{DiffHunk, DiffLineKind, FileImportance, SymbolChange, SymbolNode};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use tree_sitter::{Node, Parser};

mod config;
mod programming;

const LOCKFILES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "uv.lock",
    "poetry.lock",
];

const CORE_DIRS: &[&str] = &["src", "lib", "cmd", "pkg", "app"];
const MUTED_DIRS: &[&str] = &["dist", "build"];

/// Classifies a repository-relative file path into `(FileImportance, muted)`.
pub fn classify_file(path: &str) -> (FileImportance, bool) {
    let normalized = path.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./");
    let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    let filename = segments.last().copied().unwrap_or("");
    let dir_segments = if segments.len() > 1 {
        &segments[..segments.len() - 1]
    } else {
        &[]
    };

    if is_muted(filename, dir_segments) {
        return (FileImportance::Muted, true);
    }
    if is_test_file(filename, dir_segments) {
        return (FileImportance::Tests, false);
    }
    if is_config_file(filename) {
        return (FileImportance::Config, false);
    }
    if dir_segments.iter().any(|seg| CORE_DIRS.contains(seg)) {
        return (FileImportance::Core, false);
    }
    (FileImportance::Source, false)
}

fn is_muted(filename: &str, dir_segments: &[&str]) -> bool {
    if LOCKFILES.contains(&filename) {
        return true;
    }
    if filename.ends_with(".snap")
        || filename.contains(".generated.")
        || filename.ends_with(".pb.go")
        || filename.ends_with(".min.js")
    {
        return true;
    }
    dir_segments.iter().any(|seg| MUTED_DIRS.contains(seg))
}

fn is_test_file(filename: &str, dir_segments: &[&str]) -> bool {
    if dir_segments
        .iter()
        .any(|seg| matches!(*seg, "test" | "tests" | "__tests__"))
    {
        return true;
    }
    if let Some((stem, ext)) = filename.rsplit_once('.')
        && (stem.ends_with("_test") || stem.ends_with(".test") || stem.ends_with(".spec")
            || (ext == "py" && stem.starts_with("test_"))
            || (ext == "rb" && stem.ends_with("_spec")))
    {
        return true;
    }
    false
}

fn is_config_file(filename: &str) -> bool {
    matches!(
        detect_lang(filename),
        Some(LangKind::Hcl | LangKind::Toml | LangKind::Json | LangKind::Yaml | LangKind::Markdown)
    )
}

#[derive(Debug)]
struct RawSymbol {
    id: String,
    kind: String,
    name: String,
    signature: String,
    start_line: u32,
    end_line: u32,
    depth: usize,
}

/// Extracts a Tree-sitter (or Markdown heading) symbol tree from `content` and maps
/// diff `hunks` onto each symbol to compute `change`, `added`, `deleted`, and `span_hash`.
///
/// Symbols that the hunks deleted come back as `Removed`, next to the code that follows them.
pub fn extract_symbols(path: &str, content: &str, hunks: &[DiffHunk]) -> Vec<SymbolNode> {
    let Some(mut symbols) = parse_symbols(path, content) else {
        return Vec::new();
    };
    let current = symbols.len();
    // A deleted file passes its old text as `content`, so its symbols are already here.
    let pure_deletion_diff = !content.is_empty()
        && !hunks.is_empty()
        && hunks.iter().all(|h| h.new_count == 0 && h.old_count > 0);
    let changes = HunkIndex::new(hunks, pure_deletion_diff);

    let old = (!pure_deletion_diff && !changes.deleted.is_empty())
        .then(|| OldFile::restore(content, hunks))
        .flatten();
    let mut insert_at = Vec::new();
    if let Some(old) = &old {
        for sym in old.removed_symbols(path, &symbols, &changes) {
            insert_at.push(old.lines[sym.start_line as usize - 1].next_new);
            symbols.push(sym);
        }
    }
    if symbols.is_empty() {
        return Vec::new();
    }
    disambiguate_ids(&mut symbols);

    let removed = symbols.split_off(current);
    let lines: Vec<&str> = content.lines().collect();
    let nodes = build_nodes(symbols, &lines, |sym| {
        let (added, deleted) = changes.overlap(sym.start_line, sym.end_line);
        (changes.classify(sym, added, deleted), added, deleted)
    });
    let Some(old) = old.filter(|_| !removed.is_empty()) else {
        return with_loose_changes(nodes, if pure_deletion_diff { &[] } else { hunks });
    };
    let old_lines: Vec<&str> = old.lines.iter().map(|l| l.text).collect();
    let removed = build_nodes(removed, &old_lines, |sym| {
        (SymbolChange::Removed, 0, old.deleted_in(sym))
    });

    let mut removed = insert_at.into_iter().zip(removed).peekable();
    let mut out = Vec::with_capacity(nodes.len() + removed.len());
    for node in nodes {
        while let Some((_, gone)) = removed.next_if(|(at, _)| *at <= node.start_line) {
            out.push(gone);
        }
        out.push(node);
    }
    out.extend(removed.map(|(_, gone)| gone));
    with_loose_changes(out, hunks)
}

/// The kind of entry that stands for changed lines outside every symbol, such as imports.
pub const LOOSE_KIND: &str = "lines";

/// Adds one entry per hunk for its changed lines that no symbol covers, so every change is listed
/// and counts toward progress.
fn with_loose_changes(mut symbols: Vec<SymbolNode>, hunks: &[DiffHunk]) -> Vec<SymbolNode> {
    let covers = |removed: bool, line: u32| {
        symbols
            .iter()
            .any(|s| s.is_removed() == removed && (s.start_line..=s.end_line).contains(&line))
    };
    // Same rule as `HunkIndex::overlap`: a deletion right before a symbol is part of it only if
    // the next added line replaces the symbol's first line.
    let owns_deletion = |next_new: u32, replaced: bool| {
        symbols.iter().filter(|s| !s.is_removed()).any(|s| {
            (s.start_line < next_new && next_new <= s.end_line)
                || (replaced && s.start_line == next_new)
        })
    };
    // Parsed names can contain punctuation too. Keep their IDs and skip any they already use.
    let mut loose_ids = (1..)
        .map(|n| if n == 1 { "(lines)".to_owned() } else { format!("(lines)#{n}") })
        .filter(|id| !symbols.iter().any(|s| s.id == *id));
    let mut loose = Vec::new();
    for hunk in hunks {
        let (mut added, mut deleted) = (Vec::new(), Vec::new());
        let mut next_new = hunk.new_start;
        for (i, line) in hunk.lines.iter().enumerate() {
            let text = line.text.trim();
            match (line.kind, line.old_line, line.new_line) {
                (DiffLineKind::Add, _, Some(new)) if !covers(false, new) => added.push((new, text)),
                (DiffLineKind::Delete, Some(old), _) => {
                    let replaced = hunk.lines[i..]
                        .iter()
                        .find(|l| l.kind != DiffLineKind::Delete)
                        .is_some_and(|l| l.kind == DiffLineKind::Add);
                    if !covers(true, old) && !owns_deletion(next_new, replaced) {
                        deleted.push((old, text));
                    }
                }
                _ => {}
            }
            if let Some(new) = line.new_line {
                next_new = new + 1;
            }
        }
        let change = match (added.is_empty(), deleted.is_empty()) {
            (false, true) => SymbolChange::Added,
            (true, _) => SymbolChange::Removed,
            (false, false) => SymbolChange::Changed,
        };
        let shown = if added.is_empty() { &deleted } else { &added };
        let Some((_, name)) = shown
            .iter()
            .chain(deleted.iter())
            .find(|(_, text)| !text.is_empty())
        else {
            continue;
        };
        let mut hasher = Sha256::new();
        for (_, text) in deleted.iter().chain(&added) {
            hasher.update(text.as_bytes());
            hasher.update(b"\n");
        }
        let signature: String = name.chars().take(120).collect();
        let node = SymbolNode {
            id: loose_ids.next().unwrap(),
            kind: LOOSE_KIND.into(),
            name: signature.clone(),
            signature,
            start_line: shown[0].0,
            end_line: shown[shown.len() - 1].0,
            depth: 0,
            change,
            added: added.len(),
            deleted: deleted.len(),
            span_hash: hex::encode(hasher.finalize()),
        };
        loose.push((added.first().map_or(hunk.new_start, |(line, _)| *line), node));
    }
    for (at, node) in loose {
        let place = symbols
            .iter()
            .position(|s| !s.is_removed() && s.start_line > at)
            .unwrap_or(symbols.len());
        symbols.insert(place, node);
    }
    symbols
}

/// Parses `content` into symbols whose IDs can still repeat, or returns `None` when it is not parsable.
fn parse_symbols(path: &str, content: &str) -> Option<Vec<RawSymbol>> {
    if content.len() > crate::highlight::MAX_HIGHLIGHT_FILE_BYTES
        || Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| LOCKFILES.contains(&n))
    {
        return None;
    }
    let lang_kind = detect_lang(path)?;

    let lines: Vec<&str> = content.lines().collect();
    if lines
        .iter()
        .any(|line| line.len() > crate::highlight::MAX_HIGHLIGHT_LINE_BYTES)
    {
        return None;
    }
    Some(match lang_kind {
        LangKind::Markdown => extract_markdown_symbols(&lines),
        other => {
            let language = ts_language(other)?;
            let mut parser = Parser::new();
            if parser.set_language(&language).is_err() {
                return None;
            }
            let tree = parser.parse(content, None)?;
            let mut out = Vec::new();
            collect_ts_symbols(other, tree.root_node(), content.as_bytes(), &lines, None, 0, &mut out);
            out
        }
    })
}

fn build_nodes(
    symbols: Vec<RawSymbol>,
    lines: &[&str],
    change_of: impl Fn(&RawSymbol) -> (SymbolChange, usize, usize),
) -> Vec<SymbolNode> {
    // Adjacent keys in compact JSON often share a single long line.
    let mut previous_hash: Option<(u32, String)> = None;
    symbols
        .into_iter()
        .map(|sym| {
            let (change, added, deleted) = change_of(&sym);
            let span_hash = match &previous_hash {
                Some((row, hash)) if *row == sym.start_line && *row == sym.end_line => hash.clone(),
                _ => {
                    let hash = compute_span_hash(lines, sym.start_line, sym.end_line);
                    if sym.start_line == sym.end_line {
                        previous_hash = Some((sym.start_line, hash.clone()));
                    }
                    hash
                }
            };
            SymbolNode {
                id: sym.id,
                kind: sym.kind,
                name: sym.name,
                signature: sym.signature,
                start_line: sym.start_line,
                end_line: sym.end_line,
                depth: sym.depth,
                change,
                added,
                deleted,
                span_hash,
            }
        })
        .collect()
}

struct OldLine<'a> {
    text: &'a str,
    /// The same line in the new file, when it survived.
    new: Option<u32>,
    /// The new-file line that follows this position.
    next_new: u32,
}

/// The file before the change, rebuilt by reversing the hunks on the new text.
struct OldFile<'a> {
    lines: Vec<OldLine<'a>>,
    next_surviving: Vec<u32>,
    deleted_prefix: Vec<usize>,
    alnum_total_prefix: Vec<usize>,
    alnum_survived_prefix: Vec<usize>,
}

impl<'a> OldFile<'a> {
    /// Returns `None` when `content` is not the text the hunks were made from, such as when the
    /// file changed on disk after the diff ran.
    fn restore(content: &'a str, hunks: &'a [DiffHunk]) -> Option<Self> {
        fn keep<'a>(lines: &mut Vec<OldLine<'a>>, text: &'a str, next: &mut u32) {
            lines.push(OldLine { text, new: Some(*next), next_new: *next });
            *next += 1;
        }
        let new_lines: Vec<&str> = content.lines().collect();
        let mut lines = Vec::with_capacity(new_lines.len());
        let mut next = 1;
        for hunk in hunks {
            let start = if hunk.new_count == 0 { hunk.new_start + 1 } else { hunk.new_start };
            while next < start {
                keep(&mut lines, new_lines.get(next as usize - 1)?, &mut next);
            }
            for line in &hunk.lines {
                if line.kind == DiffLineKind::Delete {
                    lines.push(OldLine { text: &line.text, new: None, next_new: next });
                    continue;
                }
                if *new_lines.get(next as usize - 1)? != line.text {
                    return None;
                }
                if line.kind == DiffLineKind::Add {
                    next += 1;
                } else {
                    keep(&mut lines, &line.text, &mut next);
                }
            }
        }
        while let Some(text) = new_lines.get(next as usize - 1) {
            keep(&mut lines, text, &mut next);
        }

        let n = lines.len();
        let mut next_surviving = vec![u32::MAX; n];
        let mut following = u32::MAX;
        for i in (0..n).rev() {
            if let Some(line_no) = lines[i].new {
                following = line_no;
            }
            next_surviving[i] = following;
        }
        let mut deleted_prefix = Vec::with_capacity(n + 1);
        let mut alnum_total_prefix = Vec::with_capacity(n + 1);
        let mut alnum_survived_prefix = Vec::with_capacity(n + 1);
        deleted_prefix.push(0);
        alnum_total_prefix.push(0);
        alnum_survived_prefix.push(0);
        let (mut del, mut alnum_tot, mut alnum_surv) = (0usize, 0usize, 0usize);
        for l in &lines {
            if l.new.is_none() {
                del += 1;
            }
            if l.text.contains(char::is_alphanumeric) {
                alnum_tot += 1;
                if l.new.is_some() {
                    alnum_surv += 1;
                }
            }
            deleted_prefix.push(del);
            alnum_total_prefix.push(alnum_tot);
            alnum_survived_prefix.push(alnum_surv);
        }

        Some(Self {
            lines,
            next_surviving,
            deleted_prefix,
            alnum_total_prefix,
            alnum_survived_prefix,
        })
    }

    fn bounds(&self, sym: &RawSymbol) -> (usize, usize) {
        let end = (sym.end_line as usize).min(self.lines.len());
        let start = (sym.start_line as usize).saturating_sub(1).min(end);
        (start, end)
    }

    fn span(&self, sym: &RawSymbol) -> &[OldLine<'a>] {
        let (start, end) = self.bounds(sym);
        &self.lines[start..end]
    }

    fn deleted_in(&self, sym: &RawSymbol) -> usize {
        let (start, end) = self.bounds(sym);
        self.deleted_prefix[end] - self.deleted_prefix[start]
    }

    /// The new lines added in place of `sym`'s first line, empty when that line survived.
    fn replaced_by(&self, sym: &RawSymbol) -> Range<u32> {
        let idx = sym.start_line as usize - 1;
        match self.lines.get(idx) {
            Some(first) if first.new.is_none() => first.next_new..self.next_surviving[idx],
            _ => 0..0,
        }
    }

    /// Old symbols whose deletion no symbol in `current` accounts for.
    fn removed_symbols(
        &self,
        path: &str,
        current: &[RawSymbol],
        changes: &HunkIndex,
    ) -> Vec<RawSymbol> {
        let total_bytes: usize = self
            .lines
            .iter()
            .map(|l| l.text.len())
            .sum::<usize>()
            .saturating_add(self.lines.len().saturating_sub(1));
        if total_bytes > crate::highlight::MAX_HIGHLIGHT_FILE_BYTES {
            return Vec::new();
        }
        let mut text = String::with_capacity(total_bytes);
        for (i, line) in self.lines.iter().enumerate() {
            if i > 0 {
                text.push('\n');
            }
            text.push_str(line.text);
        }
        let mut old = parse_symbols(path, &text).unwrap_or_default();
        let first_line = |sym: &RawSymbol| self.span(sym).first().and_then(|l| l.new);

        // Symbols whose first line survived are still there. IDs can repeat, so pair those first.
        let mut starts: HashMap<u32, HashSet<&str>> = HashMap::new();
        for sym in current {
            starts.entry(sym.start_line).or_default().insert(sym.id.as_str());
        }
        let mut kept: HashMap<u32, HashSet<&str>> = HashMap::new();
        for sym in &old {
            if let Some(line) = first_line(sym)
                && let Some(id) = starts.get(&line).and_then(|ids| ids.get(sym.id.as_str())).copied()
            {
                kept.entry(line).or_default().insert(id);
            }
        }
        let is_kept = |line: u32, id: &str| kept.get(&line).is_some_and(|ids| ids.contains(id));

        // The other same-named symbols can each stand in for one old symbol. An added one does not
        // show the deletion, so it only counts where it replaced the old lines in place.
        #[derive(Default)]
        struct RewrittenBucket {
            non_added: usize,
            added: BTreeMap<u32, usize>,
        }
        let mut rewritten: HashMap<&str, RewrittenBucket> = HashMap::new();
        for sym in current {
            if !is_kept(sym.start_line, &sym.id) {
                let (added, deleted) = changes.overlap(sym.start_line, sym.end_line);
                let is_added = changes.classify(sym, added, deleted) == SymbolChange::Added;
                let bucket = rewritten.entry(&sym.id).or_default();
                if is_added {
                    *bucket.added.entry(sym.start_line).or_insert(0) += 1;
                } else {
                    bucket.non_added += 1;
                }
            }
        }

        old.retain(|sym| {
            if self.deleted_in(sym) == 0
                || first_line(sym).is_some_and(|line| is_kept(line, &sym.id))
            {
                return false;
            }
            let replacement = self.replaced_by(sym);
            if let Some(bucket) = rewritten.get_mut(sym.id.as_str()) {
                if !replacement.is_empty()
                    && let Some((&line, _)) = bucket.added.range(replacement).next()
                {
                    if let Some(count) = bucket.added.get_mut(&line) {
                        *count -= 1;
                        if *count == 0 {
                            bucket.added.remove(&line);
                        }
                    }
                    return false;
                }
                if bucket.non_added > 0 {
                    bucket.non_added -= 1;
                    return false;
                }
            }
            // A rename keeps most of the body.
            let (start, end) = self.bounds(sym);
            let body_start = (start + 1).min(end);
            let total = self.alnum_total_prefix[end] - self.alnum_total_prefix[body_start];
            let survived = self.alnum_survived_prefix[end] - self.alnum_survived_prefix[body_start];
            survived * 2 <= total
        });
        old
    }
}

fn disambiguate_ids(symbols: &mut [RawSymbol]) {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for sym in symbols.iter_mut() {
        let count = counts.entry(sym.id.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            sym.id = format!("{}#{}", sym.id, *count);
        }
    }
}

fn compute_span_hash(lines: &[&str], start_line: u32, end_line: u32) -> String {
    let start_idx = start_line.saturating_sub(1) as usize;
    let end_idx = (end_line as usize).min(lines.len());
    let mut hasher = Sha256::new();
    if start_idx < end_idx {
        for (i, line) in lines[start_idx..end_idx].iter().enumerate() {
            if i > 0 {
                hasher.update(b"\n");
            }
            hasher.update(line.as_bytes());
        }
    }
    hex::encode(hasher.finalize())
}

#[derive(Default)]
struct HunkIndex {
    pure_deletion: bool,
    added: Vec<u32>,
    deleted: Vec<u32>,
    replacements: Vec<(u32, u32)>,
}

impl HunkIndex {
    fn new(hunks: &[DiffHunk], pure_deletion: bool) -> Self {
        let mut index = Self {
            pure_deletion,
            ..Self::default()
        };
        for hunk in hunks {
            let mut cursor = hunk.new_start;
            let mut pending = 0;
            for line in &hunk.lines {
                if pure_deletion {
                    if line.kind == DiffLineKind::Delete {
                        index.deleted.extend(line.old_line);
                    }
                    continue;
                }
                if line.kind == DiffLineKind::Delete {
                    index.deleted.push(cursor);
                    pending += 1;
                    continue;
                }
                if let Some(row) = line.new_line {
                    if line.kind == DiffLineKind::Add {
                        index.added.push(row);
                        index
                            .replacements
                            .extend(std::iter::repeat_n((cursor, row), pending));
                    }
                    cursor = row + 1;
                }
                pending = 0;
            }
        }
        index.added.sort_unstable();
        index.deleted.sort_unstable();
        index.replacements.sort_unstable();
        index
    }

    fn classify(&self, sym: &RawSymbol, added: usize, deleted: usize) -> SymbolChange {
        let span_len = sym.end_line.saturating_sub(sym.start_line) as usize + 1;
        if added == 0 && deleted == 0 {
            SymbolChange::Unchanged
        } else if self.pure_deletion && deleted >= span_len && added == 0 {
            SymbolChange::Removed
        } else if added >= span_len && deleted == 0 {
            SymbolChange::Added
        } else {
            SymbolChange::Changed
        }
    }

    fn overlap(&self, start: u32, end: u32) -> (usize, usize) {
        let added = self.added.partition_point(|&row| row <= end)
            - self.added.partition_point(|&row| row < start);
        let through_end = self.deleted.partition_point(|&row| row <= end);
        if self.pure_deletion {
            return (
                added,
                through_end - self.deleted.partition_point(|&row| row < start),
            );
        }

        // A deletion immediately before a symbol belongs to it only if the
        // following addition replaces its first line.
        let inside = through_end - self.deleted.partition_point(|&row| row <= start);
        let at_start = self.replacements.partition_point(|&r| r <= (start, end))
            - self.replacements.partition_point(|&r| r < (start, start));
        (added, inside + at_start)
    }
}

fn node_text<'a>(node: Node<'a>, src: &'a [u8]) -> &'a str {
    node.utf8_text(src).unwrap_or("").trim()
}

fn line_signature(lines: &[&str], start_line: u32) -> String {
    let raw = lines
        .get(start_line.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("")
        .trim();
    let sig = raw.trim_end_matches('{').trim();
    if sig.chars().count() > 120 {
        sig.chars().take(120).collect()
    } else {
        sig.to_string()
    }
}

fn qualified_id(parent: Option<&str>, name: &str) -> String {
    match parent {
        Some(p) if !p.is_empty() => format!("{p}::{name}"),
        _ => name.to_string(),
    }
}

fn collect_ts_symbols(
    lang: LangKind,
    node: Node<'_>,
    src: &[u8],
    lines: &[&str],
    parent: Option<&str>,
    depth: usize,
    out: &mut Vec<RawSymbol>,
) {
    match lang {
        LangKind::Rust => collect_rust(node, src, lines, parent, depth, out),
        LangKind::TypeScript | LangKind::Tsx | LangKind::JavaScript => {
            collect_js_ts(node, src, lines, parent, depth, out);
        }
        LangKind::Python => collect_python(node, src, lines, parent, depth, out),
        LangKind::Go => collect_go(node, src, lines, parent, depth, out),
        LangKind::Hcl | LangKind::Toml | LangKind::Yaml | LangKind::Json => {
            config::collect(lang, node, src, parent, depth, out);
        }
        LangKind::Markdown => {}
        _ => programming::collect(lang, node, src, lines, parent, depth, out),
    }
}

fn collect_rust(
    node: Node<'_>,
    src: &[u8],
    lines: &[&str],
    parent: Option<&str>,
    depth: usize,
    out: &mut Vec<RawSymbol>,
) {
    let mut cursor = node.walk();
    let mut pending_attr_start: Option<u32> = None;
    for child in node.children(&mut cursor) {
        let decl_line = child.start_position().row as u32 + 1;
        let end_line = child.end_position().row as u32 + 1;
        match child.kind() {
            "attribute_item" => {
                pending_attr_start.get_or_insert(decl_line);
            }
            "line_comment" | "block_comment" => {}
            "struct_item" | "enum_item" | "trait_item" | "type_item" | "const_item" | "static_item"
            | "macro_definition" => {
                let start_line = pending_attr_start.take().unwrap_or(decl_line);
                let kind = match child.kind() {
                    "struct_item" => "struct",
                    "enum_item" => "enum",
                    "trait_item" => "trait",
                    "type_item" => "type",
                    "const_item" => "const",
                    "static_item" => "static",
                    "macro_definition" => "macro",
                    _ => unreachable!(),
                };
                if let Some(name_node) = child.child_by_field_name("name") {
                    let name = node_text(name_node, src).to_string();
                    let id = qualified_id(parent, &name);
                    out.push(RawSymbol {
                        id: id.clone(),
                        kind: kind.to_string(),
                        name,
                        signature: line_signature(lines, decl_line),
                        start_line,
                        end_line,
                        depth,
                    });
                    if child.kind() == "trait_item"
                        && let Some(body) = child.child_by_field_name("body")
                    {
                        collect_rust(body, src, lines, Some(&id), depth + 1, out);
                    }
                }
            }
            "impl_item" => {
                let start_line = pending_attr_start.take().unwrap_or(decl_line);
                let ty_name = child
                    .child_by_field_name("type")
                    .map(|n| node_text(n, src))
                    .unwrap_or("unknown");
                let name = if let Some(trait_node) = child.child_by_field_name("trait") {
                    format!("{} for {}", node_text(trait_node, src), ty_name)
                } else {
                    ty_name.to_string()
                };
                let impl_label = format!("impl {name}");
                let id = qualified_id(parent, &impl_label);
                out.push(RawSymbol {
                    id: id.clone(),
                    kind: "impl".to_string(),
                    name,
                    signature: line_signature(lines, decl_line),
                    start_line,
                    end_line,
                    depth,
                });
                if let Some(body) = child.child_by_field_name("body") {
                    collect_rust(body, src, lines, Some(&id), depth + 1, out);
                }
            }
            "function_item" | "function_signature_item" => {
                let start_line = pending_attr_start.take().unwrap_or(decl_line);
                if let Some(name_node) = child.child_by_field_name("name") {
                    let name = node_text(name_node, src).to_string();
                    let id = qualified_id(parent, &name);
                    out.push(RawSymbol {
                        id,
                        kind: "fn".to_string(),
                        name,
                        signature: line_signature(lines, decl_line),
                        start_line,
                        end_line,
                        depth,
                    });
                }
            }
            "mod_item" => {
                let start_line = pending_attr_start.take().unwrap_or(decl_line);
                if let Some(name_node) = child.child_by_field_name("name") {
                    let name = node_text(name_node, src).to_string();
                    let id = qualified_id(parent, &name);
                    out.push(RawSymbol {
                        id: id.clone(),
                        kind: "mod".to_string(),
                        name,
                        signature: line_signature(lines, decl_line),
                        start_line,
                        end_line,
                        depth,
                    });
                    if let Some(body) = child.child_by_field_name("body") {
                        collect_rust(body, src, lines, Some(&id), depth + 1, out);
                    }
                }
            }
            _ => {
                pending_attr_start = None;
            }
        }
    }
}

fn collect_js_ts(
    node: Node<'_>,
    src: &[u8],
    lines: &[&str],
    parent: Option<&str>,
    depth: usize,
    out: &mut Vec<RawSymbol>,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        let start_line = child.start_position().row as u32 + 1;
        let end_line = child.end_position().row as u32 + 1;
        match child.kind() {
            "export_statement" => {
                collect_js_ts(child, src, lines, parent, depth, out);
            }
            "class_declaration" | "abstract_class_declaration" => {
                let name = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, src).to_string())
                    .unwrap_or_else(|| "<anonymous>".to_string());
                let id = qualified_id(parent, &name);
                out.push(RawSymbol {
                    id: id.clone(),
                    kind: "class".to_string(),
                    name,
                    signature: line_signature(lines, start_line),
                    start_line,
                    end_line,
                    depth,
                });
                if let Some(body) = child.child_by_field_name("body") {
                    collect_js_ts(body, src, lines, Some(&id), depth + 1, out);
                }
            }
            "interface_declaration" => {
                if let Some(name_node) = child.child_by_field_name("name") {
                    let name = node_text(name_node, src).to_string();
                    let id = qualified_id(parent, &name);
                    out.push(RawSymbol {
                        id,
                        kind: "interface".to_string(),
                        name,
                        signature: line_signature(lines, start_line),
                        start_line,
                        end_line,
                        depth,
                    });
                }
            }
            "type_alias_declaration" => {
                if let Some(name_node) = child.child_by_field_name("name") {
                    let name = node_text(name_node, src).to_string();
                    let id = qualified_id(parent, &name);
                    out.push(RawSymbol {
                        id,
                        kind: "type_alias".to_string(),
                        name,
                        signature: line_signature(lines, start_line),
                        start_line,
                        end_line,
                        depth,
                    });
                }
            }
            "function_declaration" | "generator_function_declaration" => {
                if let Some(name_node) = child.child_by_field_name("name") {
                    let name = node_text(name_node, src).to_string();
                    let id = qualified_id(parent, &name);
                    out.push(RawSymbol {
                        id,
                        kind: "function".to_string(),
                        name,
                        signature: line_signature(lines, start_line),
                        start_line,
                        end_line,
                        depth,
                    });
                }
            }
            "method_definition" | "method_signature" => {
                if let Some(name_node) = child.child_by_field_name("name") {
                    let name = node_text(name_node, src).to_string();
                    let id = qualified_id(parent, &name);
                    out.push(RawSymbol {
                        id,
                        kind: "method".to_string(),
                        name,
                        signature: line_signature(lines, start_line),
                        start_line,
                        end_line,
                        depth,
                    });
                }
            }
            "lexical_declaration" | "variable_declaration" => {
                let mut decl_cursor = child.walk();
                for decl in child.children(&mut decl_cursor) {
                    if decl.kind() == "variable_declarator"
                        && let Some(value) = decl.child_by_field_name("value")
                        && matches!(
                            value.kind(),
                            "arrow_function" | "function_expression" | "function"
                        )
                        && let Some(name_node) = decl.child_by_field_name("name")
                    {
                        let name = node_text(name_node, src).to_string();
                        let id = qualified_id(parent, &name);
                        let decl_start = child.start_position().row as u32 + 1;
                        let decl_end = decl.end_position().row as u32 + 1;
                        out.push(RawSymbol {
                            id,
                            kind: "function".to_string(),
                            name,
                            signature: line_signature(lines, decl_start),
                            start_line: decl_start,
                            end_line: decl_end,
                            depth,
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

fn collect_python(
    node: Node<'_>,
    src: &[u8],
    lines: &[&str],
    parent: Option<&str>,
    depth: usize,
    out: &mut Vec<RawSymbol>,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        let (target, start_line, end_line) = if child.kind() == "decorated_definition" {
            let Some(def) = child.child_by_field_name("definition") else {
                continue;
            };
            (
                def,
                child.start_position().row as u32 + 1,
                child.end_position().row as u32 + 1,
            )
        } else {
            (
                child,
                child.start_position().row as u32 + 1,
                child.end_position().row as u32 + 1,
            )
        };

        match target.kind() {
            "class_definition" => {
                if let Some(name_node) = target.child_by_field_name("name") {
                    let name = node_text(name_node, src).to_string();
                    let id = qualified_id(parent, &name);
                    let sig_line = target.start_position().row as u32 + 1;
                    out.push(RawSymbol {
                        id: id.clone(),
                        kind: "class".to_string(),
                        name,
                        signature: line_signature(lines, sig_line),
                        start_line,
                        end_line,
                        depth,
                    });
                    if let Some(body) = target.child_by_field_name("body") {
                        collect_python(body, src, lines, Some(&id), depth + 1, out);
                    }
                }
            }
            "function_definition" => {
                if let Some(name_node) = target.child_by_field_name("name") {
                    let name = node_text(name_node, src).to_string();
                    let id = qualified_id(parent, &name);
                    let sig_line = target.start_position().row as u32 + 1;
                    out.push(RawSymbol {
                        id: id.clone(),
                        kind: "def".to_string(),
                        name,
                        signature: line_signature(lines, sig_line),
                        start_line,
                        end_line,
                        depth,
                    });
                    if let Some(body) = target.child_by_field_name("body") {
                        collect_python(body, src, lines, Some(&id), depth + 1, out);
                    }
                }
            }
            _ => {}
        }
    }
}

fn go_receiver_type(method_node: Node<'_>, src: &[u8]) -> Option<String> {
    let params = method_node.child_by_field_name("receiver")?;
    let mut cursor = params.walk();
    for child in params.children(&mut cursor) {
        if child.kind() == "parameter_declaration"
            && let Some(ty) = child.child_by_field_name("type")
        {
            let raw = node_text(ty, src);
            let stripped = raw.trim_start_matches('*').trim();
            if !stripped.is_empty() {
                return Some(stripped.to_string());
            }
        }
    }
    None
}

fn collect_go(
    node: Node<'_>,
    src: &[u8],
    lines: &[&str],
    parent: Option<&str>,
    depth: usize,
    out: &mut Vec<RawSymbol>,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        let start_line = child.start_position().row as u32 + 1;
        let end_line = child.end_position().row as u32 + 1;
        match child.kind() {
            "type_declaration" => {
                let mut spec_cursor = child.walk();
                for spec in child.children(&mut spec_cursor) {
                    if matches!(spec.kind(), "type_spec" | "type_alias")
                        && let Some(name_node) = spec.child_by_field_name("name")
                    {
                        let name = node_text(name_node, src).to_string();
                        let id = qualified_id(parent, &name);
                        let spec_start = spec.start_position().row as u32 + 1;
                        let spec_end = spec.end_position().row as u32 + 1;
                        out.push(RawSymbol {
                            id,
                            kind: "type".to_string(),
                            name,
                            signature: line_signature(lines, spec_start),
                            start_line: spec_start,
                            end_line: spec_end,
                            depth,
                        });
                    }
                }
            }
            "function_declaration" => {
                if let Some(name_node) = child.child_by_field_name("name") {
                    let name = node_text(name_node, src).to_string();
                    let id = qualified_id(parent, &name);
                    out.push(RawSymbol {
                        id,
                        kind: "func".to_string(),
                        name,
                        signature: line_signature(lines, start_line),
                        start_line,
                        end_line,
                        depth,
                    });
                }
            }
            "method_declaration" => {
                if let Some(name_node) = child.child_by_field_name("name") {
                    let name = node_text(name_node, src).to_string();
                    let recv = go_receiver_type(child, src);
                    let id = match (&recv, parent) {
                        (Some(r), Some(p)) => format!("{p}::{r}::{name}"),
                        (Some(r), None) => format!("{r}::{name}"),
                        (None, p) => qualified_id(p, &name),
                    };
                    out.push(RawSymbol {
                        id,
                        kind: "method".to_string(),
                        name,
                        signature: line_signature(lines, start_line),
                        start_line,
                        end_line,
                        depth,
                    });
                }
            }
            _ => {}
        }
    }
}

fn extract_markdown_symbols(lines: &[&str]) -> Vec<RawSymbol> {
    let mut out: Vec<RawSymbol> = Vec::new();
    // Stack of (heading_level, index_in_out, heading_name)
    let mut stack: Vec<(usize, usize, String)> = Vec::new();
    let mut in_fence: Option<char> = None;

    for (idx, line) in lines.iter().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = line.trim_start();

        if let Some(fence_ch) = in_fence {
            if trimmed.starts_with(&fence_ch.to_string().repeat(3)) {
                in_fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            in_fence = Some('`');
            continue;
        }
        if trimmed.starts_with("~~~") {
            in_fence = Some('~');
            continue;
        }

        let leading_spaces = line.len() - trimmed.len();
        if leading_spaces > 3 || !trimmed.starts_with('#') {
            continue;
        }
        let hashes = trimmed.bytes().take_while(|b| *b == b'#').count();
        if !(1..=6).contains(&hashes) {
            continue;
        }
        let after_hashes = &trimmed[hashes..];
        if !after_hashes.is_empty() && !after_hashes.starts_with(' ') && !after_hashes.starts_with('\t') {
            continue;
        }
        let name = after_hashes
            .trim()
            .trim_end_matches('#')
            .trim()
            .to_string();
        if name.is_empty() {
            continue;
        }

        while let Some(&(prev_level, prev_idx, _)) = stack.last() {
            if prev_level >= hashes {
                out[prev_idx].end_line = line_no.saturating_sub(1).max(out[prev_idx].start_line);
                stack.pop();
            } else {
                break;
            }
        }

        let parent_id = stack.last().map(|(_, prev_idx, _)| out[*prev_idx].id.as_str());
        let id = qualified_id(parent_id, &name);
        let depth = hashes.saturating_sub(1);

        let sym_idx = out.len();
        out.push(RawSymbol {
            id,
            kind: format!("h{hashes}"),
            name: name.clone(),
            signature: trimmed.to_string(),
            start_line: line_no,
            end_line: lines.len() as u32,
            depth,
        });
        stack.push((hashes, sym_idx, name));
    }

    let total_lines = lines.len() as u32;
    for (_, idx, _) in stack {
        out[idx].end_line = total_lines.max(out[idx].start_line);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DiffLine;

    fn make_hunk(new_start: u32, new_count: u32, lines: Vec<DiffLine>) -> DiffHunk {
        DiffHunk {
            header: format!("@@ -1,1 +{new_start},{new_count} @@"),
            old_start: 1,
            old_count: 1,
            new_start,
            new_count,
            hash: "h".into(),
            lines,
        }
    }

    #[test]
    fn changes_outside_every_symbol_are_listed_once_per_hunk() {
        let patch = "diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,3 +1,4 @@
-use std::fs;
+use std::env;
+use std::path::Path;
 
 fn kept() {}
@@ -8,3 +9,4 @@
 fn changed() {
-    old();
+    new();
 }
+
";
        let hunks = crate::vcs::parse_unified_diff(patch).remove(0).hunks;
        let src = "use std::env;\nuse std::path::Path;\n\nfn kept() {}\n\n\n\n\nfn changed() {\n    new();\n}\n\n";
        let symbols = extract_symbols("a.rs", src, &hunks);
        let listed: Vec<_> = symbols
            .iter()
            .map(|s| (s.name.as_str(), s.start_line, s.end_line, s.added, s.deleted))
            .collect();
        // The added blank line at the end is not worth an entry.
        assert_eq!(
            listed,
            [
                ("use std::env;", 1, 2, 2, 1),
                ("kept", 4, 4, 0, 0),
                ("changed", 9, 11, 1, 1),
            ]
        );
    }

    #[test]
    fn loose_changes_do_not_collide_with_lines_symbol_and_keep_blank_replacements() {
        let patch = concat!(
            "diff --git a/a.rs b/a.rs\n",
            "--- a/a.rs\n",
            "+++ b/a.rs\n",
            "@@ -1,4 +1,4 @@\n",
            "-use std::fs;\n",
            "+\n",
            " \n",
            "-pub fn lines() -> usize { 1 }\n",
            "+pub fn lines() -> usize { 2 }\n",
        );
        let hunks = crate::vcs::parse_unified_diff(patch).remove(0).hunks;
        let src = "\n\npub fn lines() -> usize { 2 }\n";
        let symbols = extract_symbols("a.rs", src, &hunks);
        let loose = symbols.iter().find(|s| s.kind == LOOSE_KIND).unwrap();
        let func = symbols.iter().find(|s| s.kind == "fn").unwrap();
        assert_ne!(loose.id, func.id);
        assert_eq!(loose.name, "use std::fs;");
        assert_eq!((loose.added, loose.deleted), (1, 1));
    }

    #[test]
    fn loose_changes_skip_ids_used_by_markdown_headings() {
        let patch = concat!(
            "diff --git a/README.md b/README.md\n",
            "--- a/README.md\n",
            "+++ b/README.md\n",
            "@@ -1,5 +1,5 @@\n",
            "-old preface\n",
            "+new preface\n",
            " # (lines)\n",
            "-old body\n",
            "+new body\n",
            " # (lines)#2\n",
            " tail\n",
        );
        let hunks = crate::vcs::parse_unified_diff(patch).remove(0).hunks;
        let src = "new preface\n# (lines)\nnew body\n# (lines)#2\ntail\n";
        let symbols = extract_symbols("README.md", src, &hunks);
        let headings: Vec<_> = symbols.iter().filter(|s| s.kind == "h1").map(|s| s.id.as_str()).collect();
        assert_eq!(headings, ["(lines)", "(lines)#2"]);
        let loose = symbols.iter().find(|s| s.kind == LOOSE_KIND).unwrap();
        assert!(!headings.contains(&loose.id.as_str()));
    }

    #[test]
    fn rust_const_static_and_macro_are_extracted_as_symbols() {
        let src = "const LIMIT: usize = 10;\nstatic NAME: &str = \"x\";\nmacro_rules! greet { () => {}; }\n";
        let symbols = extract_symbols("a.rs", src, &[]);
        let items: Vec<_> = symbols.iter().map(|s| (s.kind.as_str(), s.name.as_str())).collect();
        assert_eq!(items, [("const", "LIMIT"), ("static", "NAME"), ("macro", "greet")]);
    }

    #[test]
    fn symbol_overlap_distinguishes_replacements_from_preceding_deletions() {
        let patch = "diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,6 +1,3 @@
-fn old() {}
-fn old2() {}
+fn first() {}
-fn gone() {}
 fn second() {}
-fn gone2() {}
 fn third() {}
";
        let diffs = crate::vcs::parse_unified_diff(patch);
        let changes = HunkIndex::new(&diffs[0].hunks, false);
        assert_eq!(changes.overlap(1, 3), (1, 4));
        assert_eq!(changes.overlap(2, 3), (0, 1));
        let src = "fn first() {}\nfn second() {}\nfn third() {}\n";
        let symbols = extract_symbols("a.rs", src, &diffs[0].hunks);
        let counts: Vec<_> = symbols.iter().map(|s| (s.name.as_str(), s.added, s.deleted)).collect();
        assert_eq!(
            counts,
            [
                ("old", 0, 1),
                ("old2", 0, 1),
                ("first", 1, 2),
                ("gone", 0, 1),
                ("second", 0, 0),
                ("gone2", 0, 1),
                ("third", 0, 0),
            ]
        );
    }

    #[test]
    fn classify_file_categories() {
        assert_eq!(classify_file("Cargo.lock"), (FileImportance::Muted, true));
        assert_eq!(classify_file("package-lock.json"), (FileImportance::Muted, true));
        assert_eq!(classify_file("pnpm-lock.yaml"), (FileImportance::Muted, true));
        assert_eq!(classify_file("yarn.lock"), (FileImportance::Muted, true));
        assert_eq!(classify_file("uv.lock"), (FileImportance::Muted, true));
        assert_eq!(classify_file("poetry.lock"), (FileImportance::Muted, true));
        assert_eq!(classify_file("tests/snap/foo.snap"), (FileImportance::Muted, true));
        assert_eq!(classify_file("src/api.generated.ts"), (FileImportance::Muted, true));
        assert_eq!(classify_file("proto/service.pb.go"), (FileImportance::Muted, true));
        assert_eq!(classify_file("dist/app.js"), (FileImportance::Muted, true));
        assert_eq!(classify_file("build/output.rs"), (FileImportance::Muted, true));
        assert_eq!(classify_file("assets/vendor.min.js"), (FileImportance::Muted, true));

        for path in ["test/example.js", "src/test_login.py", "spec/login_spec.rb"] {
            assert_eq!(classify_file(path), (FileImportance::Tests, false));
        }
        for path in ["src/test_helpers.rs", "src/specification.py", "src/foo_spec.go"] {
            assert_ne!(classify_file(path).0, FileImportance::Tests);
        }
        assert_eq!(classify_file("tests/integration.rs"), (FileImportance::Tests, false));
        assert_eq!(classify_file("src/parser_test.go"), (FileImportance::Tests, false));
        assert_eq!(classify_file("src/app.test.tsx"), (FileImportance::Tests, false));
        assert_eq!(classify_file("web/button.spec.ts"), (FileImportance::Tests, false));

        for path in ["main.tf", "dev.tfvars", "terragrunt.hcl", "app.tofu", "dev.tofuvars"] {
            assert_eq!(classify_file(path), (FileImportance::Config, false));
        }
        assert_eq!(classify_file("Cargo.toml"), (FileImportance::Config, false));
        assert_eq!(classify_file("tsconfig.json"), (FileImportance::Config, false));
        assert_eq!(classify_file(".github/ci.yaml"), (FileImportance::Config, false));
        assert_eq!(classify_file("README.md"), (FileImportance::Config, false));

        assert_eq!(classify_file("src/store.rs"), (FileImportance::Core, false));
        assert_eq!(classify_file("crates/core/src/lib.rs"), (FileImportance::Core, false));
        assert_eq!(classify_file("cmd/server/main.go"), (FileImportance::Core, false));
        assert_eq!(classify_file("pkg/auth/jwt.go"), (FileImportance::Core, false));
        assert_eq!(classify_file("app/page.tsx"), (FileImportance::Core, false));

        assert_eq!(classify_file("scripts/release.py"), (FileImportance::Source, false));
        assert_eq!(classify_file("main.rs"), (FileImportance::Source, false));
    }

    #[test]
    fn extract_rust_symbols_with_nesting_and_hunk_mapping() {
        let src = r#"pub struct Engine {
    count: usize,
}

impl Engine {
    pub fn new() -> Self {
        Self { count: 0 }
    }

    pub fn tick(&mut self) {
        self.count += 1;
    }
}

pub fn helper() -> usize {
    42
}
"#;
        // Line 11 is `self.count += 1;` (changed), lines 15..=17 are `helper` (added)
        let hunks = vec![
            make_hunk(
                10,
                3,
                vec![
                    DiffLine {
                        kind: DiffLineKind::Context,
                        old_line: Some(10),
                        new_line: Some(10),
                        text: "    pub fn tick(&mut self) {".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Delete,
                        old_line: Some(11),
                        new_line: None,
                        text: "        self.count += 2;".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Add,
                        old_line: None,
                        new_line: Some(11),
                        text: "        self.count += 1;".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Context,
                        old_line: Some(12),
                        new_line: Some(12),
                        text: "    }".into(),
                    },
                ],
            ),
            make_hunk(
                15,
                3,
                vec![
                    DiffLine {
                        kind: DiffLineKind::Add,
                        old_line: None,
                        new_line: Some(15),
                        text: "pub fn helper() -> usize {".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Add,
                        old_line: None,
                        new_line: Some(16),
                        text: "    42".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Add,
                        old_line: None,
                        new_line: Some(17),
                        text: "}".into(),
                    },
                ],
            ),
        ];

        let syms = extract_symbols("src/engine.rs", src, &hunks);
        assert_eq!(syms.len(), 5);

        assert_eq!(syms[0].kind, "struct");
        assert_eq!(syms[0].name, "Engine");
        assert_eq!(syms[0].depth, 0);
        assert_eq!(syms[0].change, SymbolChange::Unchanged);

        assert_eq!(syms[1].kind, "impl");
        assert_eq!(syms[1].name, "Engine");
        assert_eq!(syms[1].depth, 0);
        assert_eq!(syms[1].change, SymbolChange::Changed);

        assert_eq!(syms[2].kind, "fn");
        assert_eq!(syms[2].name, "new");
        assert_eq!(syms[2].depth, 1);
        assert_eq!(syms[2].id, "impl Engine::new");
        assert_eq!(syms[2].change, SymbolChange::Unchanged);

        assert_eq!(syms[3].kind, "fn");
        assert_eq!(syms[3].name, "tick");
        assert_eq!(syms[3].depth, 1);
        assert_eq!(syms[3].change, SymbolChange::Changed);
        assert_eq!(syms[3].added, 1);
        assert_eq!(syms[3].deleted, 1);
        assert_eq!(syms[3].span_hash.len(), 64);

        assert_eq!(syms[4].kind, "fn");
        assert_eq!(syms[4].name, "helper");
        assert_eq!(syms[4].depth, 0);
        assert_eq!(syms[4].change, SymbolChange::Added);
        assert_eq!(syms[4].added, 3);
    }

    #[test]
    fn extract_typescript_symbols() {
        let src = r#"export interface Config {
  port: number;
}

export type Mode = "fast" | "safe";

export class Server {
  start(): void {
    console.log("hi");
  }
}

export const formatUrl = (host: string) => {
  return `https://${host}`;
};

function boot() {
  return new Server();
}
"#;
        let syms = extract_symbols("src/server.ts", src, &[]);
        let summary: Vec<(&str, &str, usize)> = syms
            .iter()
            .map(|s| (s.kind.as_str(), s.name.as_str(), s.depth))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("interface", "Config", 0),
                ("type_alias", "Mode", 0),
                ("class", "Server", 0),
                ("method", "start", 1),
                ("function", "formatUrl", 0),
                ("function", "boot", 0),
            ]
        );
        assert_eq!(syms[3].id, "Server::start");
    }

    #[test]
    fn python_stub_symbols_use_the_python_grammar() {
        let symbols = extract_symbols("api.pyi", "def run(x: int) -> int: ...", &[]);
        assert_eq!(symbols[0].id, "run");
    }

    #[test]
    fn extract_python_symbols() {
        let src = r#"class Worker:
    def run(self):
        return 1

def top_level(x):
    return x + 1
"#;
        let syms = extract_symbols("worker.py", src, &[]);
        let summary: Vec<(&str, &str, usize)> = syms
            .iter()
            .map(|s| (s.kind.as_str(), s.name.as_str(), s.depth))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("class", "Worker", 0),
                ("def", "run", 1),
                ("def", "top_level", 0),
            ]
        );
        assert_eq!(syms[1].id, "Worker::run");
    }

    #[test]
    fn extract_go_symbols() {
        let src = r#"package server

type Server struct {
	Addr string
}

func New(addr string) *Server {
	return &Server{Addr: addr}
}

func (s *Server) Start() error {
	return nil
}
"#;
        let syms = extract_symbols("cmd/server.go", src, &[]);
        let summary: Vec<(&str, &str, &str)> = syms
            .iter()
            .map(|s| (s.kind.as_str(), s.name.as_str(), s.id.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("type", "Server", "Server"),
                ("func", "New", "New"),
                ("method", "Start", "Server::Start"),
            ]
        );
    }

    #[test]
    fn extract_markdown_headings_ignores_fences() {
        let src = r#"# Architecture

Intro text.

## Core Engine

```bash
# not a heading
```

### Symbols

Details here.

## UI Layer

Done.
"#;
        let syms = extract_symbols("DESIGN.md", src, &[]);
        let summary: Vec<(&str, &str, usize, u32, u32)> = syms
            .iter()
            .map(|s| (s.kind.as_str(), s.name.as_str(), s.depth, s.start_line, s.end_line))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("h1", "Architecture", 0, 1, 17),
                ("h2", "Core Engine", 1, 5, 14),
                ("h3", "Symbols", 2, 11, 14),
                ("h2", "UI Layer", 1, 15, 17),
            ]
        );
        assert_eq!(syms[2].id, "Architecture::Core Engine::Symbols");
    }

    #[test]
    fn extract_rust_enum_trait_mod_type_and_removed_symbol() {
        let src = r#"pub type Alias = u64;

pub enum State {
    Ready,
}

pub trait Runner {
    fn run(&self);
}

mod inner {
    pub fn nested() {}
}
"#;
        let hunks = vec![DiffHunk {
            header: "@@ -1,13 +0,0 @@".into(),
            old_start: 1,
            old_count: 13,
            new_start: 0,
            new_count: 0,
            hash: "del".into(),
            lines: src
                .lines()
                .enumerate()
                .map(|(i, t)| DiffLine {
                    kind: DiffLineKind::Delete,
                    old_line: Some(i as u32 + 1),
                    new_line: None,
                    text: t.to_string(),
                })
                .collect(),
        }];

        let syms = extract_symbols("src/types.rs", src, &hunks);
        let summary: Vec<(&str, &str, usize, SymbolChange)> = syms
            .iter()
            .map(|s| (s.kind.as_str(), s.name.as_str(), s.depth, s.change))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("type", "Alias", 0, SymbolChange::Removed),
                ("enum", "State", 0, SymbolChange::Removed),
                ("trait", "Runner", 0, SymbolChange::Removed),
                ("fn", "run", 1, SymbolChange::Removed),
                ("mod", "inner", 0, SymbolChange::Removed),
                ("fn", "nested", 1, SymbolChange::Removed),
            ]
        );
    }

    #[test]
    fn skips_oversized_files_and_long_lines_immediately() {
        let large_rs = "pub fn generated() {}\n".repeat(60_000);
        assert!(large_rs.len() > crate::highlight::MAX_HIGHLIGHT_FILE_BYTES);
        let start = std::time::Instant::now();
        assert!(extract_symbols("src/generated.rs", &large_rs, &[]).is_empty());
        assert!(
            start.elapsed() < std::time::Duration::from_millis(5),
            "oversized .rs guard took {:?}",
            start.elapsed()
        );

        let large_json = format!(
            "{{\n{}\"tail\": 1\n}}\n",
            "  \"key\": \"value\",\n".repeat(70_000)
        );
        assert!(large_json.len() > crate::highlight::MAX_HIGHLIGHT_FILE_BYTES);
        let start = std::time::Instant::now();
        assert!(extract_symbols("data/large.json", &large_json, &[]).is_empty());
        assert!(
            start.elapsed() < std::time::Duration::from_millis(5),
            "oversized .json guard took {:?}",
            start.elapsed()
        );

        let long_line_rs = format!("pub fn ok() {{ let s = \"{}\"; }}\n", "a".repeat(20_000));
        assert!(extract_symbols("src/minified.rs", &long_line_rs, &[]).is_empty());

        let long_line_json = format!("{{\"blob\":\"{}\"}}", "x".repeat(20_000));
        assert!(extract_symbols("data/minified.json", &long_line_json, &[]).is_empty());
    }

    #[test]
    fn rust_outer_attributes_attach_to_items_and_keep_declaration_signature() {
        let src = r#"#![allow(dead_code)]

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
/// Status of a file in the diff.
pub enum FileStatus {
    Added,
    Modified,
}

#[cfg(test)]
mod tests {
    #[test]
    fn checks_status() {}
}
"#;
        let hunks = vec![make_hunk(
            6,
            3,
            vec![
                DiffLine {
                    kind: DiffLineKind::Delete,
                    old_line: Some(6),
                    new_line: None,
                    text: "#[derive(Debug, Clone, Copy, PartialEq, Eq)]".into(),
                },
                DiffLine {
                    kind: DiffLineKind::Add,
                    old_line: None,
                    new_line: Some(6),
                    text: "#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]".into(),
                },
                DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(7),
                    new_line: Some(7),
                    text: "#[serde(rename_all = \"snake_case\")]".into(),
                },
            ],
        )];

        let syms = extract_symbols("src/model.rs", src, &hunks);
        assert_eq!(syms.len(), 3, "unexpected symbols: {syms:?}");

        assert_eq!(syms[0].id, "FileStatus");
        assert_eq!(syms[0].start_line, 6);
        assert_eq!(syms[0].end_line, 12);
        assert_eq!(syms[0].signature, "pub enum FileStatus");
        assert_eq!(syms[0].change, SymbolChange::Changed);
        assert_eq!((syms[0].added, syms[0].deleted), (1, 1));

        assert_eq!(syms[1].id, "tests");
        assert_eq!(syms[1].start_line, 14);
        assert_eq!(syms[1].signature, "mod tests");
        assert_eq!(syms[1].change, SymbolChange::Unchanged);

        assert_eq!(syms[2].id, "tests::checks_status");
        assert_eq!(syms[2].start_line, 16);
        assert_eq!(syms[2].signature, "fn checks_status() {}");
        assert_eq!(syms[2].change, SymbolChange::Unchanged);
    }

    #[cfg(feature = "extra-languages")]
    #[test]
    fn extracts_symbols_from_zsh_scripts() {
        let src = "deploy() {\n  echo ok\n}\n\ncleanup() {\n  return 0\n}\n";
        let syms = extract_symbols("scripts/release.zsh", src, &[]);
        let ids: Vec<&str> = syms.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["deploy", "cleanup"]);
    }
}
