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
    let lang = detect_lang(path);
    let Some(ParsedFile {
        mut symbols,
        import_ranges: new_imports,
    }) = parse_symbols(path, content)
    else {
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
    let mut old_imports: Option<Vec<(u32, u32)>> = None;
    if let Some(old) = &old {
        let (removed_syms, parsed_old_imports) = old.removed_symbols(path, &symbols, &changes);
        old_imports = parsed_old_imports;
        for sym in removed_syms {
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
    let nodes = build_nodes(path, lang, symbols, &lines, |sym, body_range| {
        let (added, deleted) = changes.overlap(sym.start_line, sym.end_line);
        let change = changes.classify(sym, added, deleted);
        let decl_changed =
            is_declaration_changed(lang, sym, change, body_range, &lines, &changes);
        (change, added, deleted, decl_changed)
    });
    let Some(old) = old.filter(|_| !removed.is_empty()) else {
        return with_loose_changes(
            lang,
            nodes,
            if pure_deletion_diff { &[] } else { hunks },
            &new_imports,
            old_imports.as_deref(),
        );
    };
    let old_lines: Vec<&str> = old.lines.iter().map(|l| l.text).collect();
    let removed = build_nodes(path, lang, removed, &old_lines, |sym, _| {
        (SymbolChange::Removed, 0, old.deleted_in(sym), false)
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
    with_loose_changes(lang, out, hunks, &new_imports, old_imports.as_deref())
}

/// The kind of entry that stands for changed top-level code outside every symbol.
pub const LOOSE_KIND: &str = "top-level";

fn is_comment_line(lang: Option<LangKind>, trimmed: &str) -> bool {
    match lang {
        Some(LangKind::Markdown | LangKind::Json) | None => false,
        Some(LangKind::Lua) => trimmed.starts_with("--"),
        Some(LangKind::Python | LangKind::Ruby | LangKind::Bash | LangKind::Toml | LangKind::Yaml) => {
            trimmed.starts_with('#')
        }
        Some(LangKind::Hcl) => {
            trimmed.starts_with('#')
                || trimmed.starts_with("//")
                || trimmed.starts_with("/*")
                || trimmed.starts_with('*')
                || trimmed.starts_with("*/")
        }
        Some(
            LangKind::Rust
            | LangKind::TypeScript
            | LangKind::Tsx
            | LangKind::JavaScript
            | LangKind::Go
            | LangKind::C
            | LangKind::Cpp
            | LangKind::Cuda
            | LangKind::Java
            | LangKind::CSharp
            | LangKind::Swift
            | LangKind::Kotlin
            | LangKind::Php
            | LangKind::Zig,
        ) => {
            trimmed.starts_with("//")
                || trimmed.starts_with("/*")
                || trimmed.starts_with('*')
                || trimmed.starts_with("*/")
        }
    }
}

fn is_attachable_line_comment(lang: LangKind, trimmed: &str) -> bool {
    match lang {
        LangKind::Rust | LangKind::Zig => {
            trimmed.starts_with("//") && !trimmed.starts_with("//!")
        }
        LangKind::Lua => trimmed.starts_with("--"),
        LangKind::Python | LangKind::Ruby | LangKind::Bash => {
            trimmed.starts_with('#') && !trimmed.starts_with("#!")
        }
        LangKind::TypeScript
        | LangKind::Tsx
        | LangKind::JavaScript
        | LangKind::Go
        | LangKind::C
        | LangKind::Cpp
        | LangKind::Cuda
        | LangKind::Java
        | LangKind::CSharp
        | LangKind::Swift
        | LangKind::Kotlin
        | LangKind::Php => trimmed.starts_with("//"),
        LangKind::Markdown | LangKind::Hcl | LangKind::Toml | LangKind::Yaml | LangKind::Json => {
            false
        }
    }
}

fn supports_c_block_comments(lang: LangKind) -> bool {
    matches!(
        lang,
        LangKind::Rust
            | LangKind::TypeScript
            | LangKind::Tsx
            | LangKind::JavaScript
            | LangKind::Go
            | LangKind::C
            | LangKind::Cpp
            | LangKind::Cuda
            | LangKind::Java
            | LangKind::CSharp
            | LangKind::Swift
            | LangKind::Kotlin
            | LangKind::Php
    )
}

fn is_import_line_heuristic(lang: Option<LangKind>, trimmed: &str) -> bool {
    match lang {
        Some(LangKind::Rust) => {
            trimmed.starts_with("use ")
                || trimmed.starts_with("pub use ")
                || trimmed.starts_with("pub(") && trimmed.contains(") use ")
                || trimmed.starts_with("extern crate ")
        }
        Some(LangKind::TypeScript | LangKind::Tsx | LangKind::JavaScript) => {
            trimmed.starts_with("import ") || trimmed.starts_with("import{")
        }
        Some(LangKind::Python) => {
            trimmed.starts_with("import ") || trimmed.starts_with("from ")
        }
        Some(LangKind::Go | LangKind::Java | LangKind::Swift | LangKind::Kotlin) => {
            trimmed.starts_with("import ")
        }
        Some(LangKind::C | LangKind::Cpp | LangKind::Cuda) => {
            trimmed.starts_with("#include ") || trimmed.starts_with("#include<")
        }
        Some(LangKind::CSharp) => {
            trimmed.starts_with("using ") || trimmed.starts_with("global using ")
        }
        Some(LangKind::Php) => trimmed.starts_with("use "),
        Some(LangKind::Ruby) => {
            trimmed.starts_with("require ")
                || trimmed.starts_with("require(")
                || trimmed.starts_with("require_relative ")
                || trimmed.starts_with("require_relative(")
        }
        _ => false,
    }
}

fn first_non_comment_line(lang: Option<LangKind>, lines: &[&str], start: u32, end: u32) -> u32 {
    let end_idx = (end.saturating_sub(1) as usize).min(lines.len().saturating_sub(1));
    let start_idx = (start.saturating_sub(1) as usize).min(end_idx);
    for (idx, line) in lines.iter().enumerate().take(end_idx + 1).skip(start_idx) {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !is_comment_line(lang, trimmed) {
            return idx as u32 + 1;
        }
    }
    start
}

fn trim_leading_comment_blocks(lang: Option<LangKind>, seg: &mut Vec<(u32, &str)>) {
    while let Some(blank_pos) = seg.iter().position(|(_, t)| t.is_empty()) {
        if blank_pos > 0
            && seg[..blank_pos]
                .iter()
                .all(|(_, t)| t.is_empty() || is_comment_line(lang, t))
        {
            seg.drain(..=blank_pos);
            while seg.first().is_some_and(|(_, t)| t.is_empty()) {
                seg.remove(0);
            }
        } else {
            break;
        }
    }
}

/// Adds one entry per contiguous run of changed top-level code outside every symbol and import
/// block (split at covered symbol/import boundaries so whole-file hunks never span symbols).
fn with_loose_changes(
    lang: Option<LangKind>,
    mut symbols: Vec<SymbolNode>,
    hunks: &[DiffHunk],
    new_imports: &[(u32, u32)],
    old_imports: Option<&[(u32, u32)]>,
) -> Vec<SymbolNode> {
    let covers = |removed: bool, line: u32| {
        symbols
            .iter()
            .any(|s| s.is_removed() == removed && (s.start_line..=s.end_line).contains(&line))
    };
    let is_import = |removed: bool, line: u32, trimmed: &str| {
        if !removed {
            new_imports.iter().any(|&(s, e)| (s..=e).contains(&line))
        } else if let Some(ranges) = old_imports {
            ranges.iter().any(|&(s, e)| (s..=e).contains(&line))
        } else {
            is_import_line_heuristic(lang, trimmed)
        }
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
        .map(|n| {
            if n == 1 {
                "(top-level)".to_owned()
            } else {
                format!("(top-level)#{n}")
            }
        })
        .filter(|id| !symbols.iter().any(|s| s.id == *id));
    let mut loose = Vec::new();

    let mut flush_segment = |hunk_new_start: u32,
                             added: &mut Vec<(u32, &str)>,
                             deleted: &mut Vec<(u32, &str)>| {
        if added.is_empty() && deleted.is_empty() {
            return;
        }
        // Trim leading and trailing blank lines unless blank additions are the only replacement
        // for deleted non-blank lines.
        let keep_blank_replacement = deleted.iter().any(|(_, t)| !t.is_empty())
            && added.iter().all(|(_, t)| t.is_empty());
        if !keep_blank_replacement {
            while added.first().is_some_and(|(_, t)| t.is_empty()) {
                added.remove(0);
            }
            while added.last().is_some_and(|(_, t)| t.is_empty()) {
                added.pop();
            }
            while deleted.first().is_some_and(|(_, t)| t.is_empty()) {
                deleted.remove(0);
            }
            while deleted.last().is_some_and(|(_, t)| t.is_empty()) {
                deleted.pop();
            }
            trim_leading_comment_blocks(lang, added);
            trim_leading_comment_blocks(lang, deleted);
        }

        let shown = if added.is_empty() { &*deleted } else { &*added };
        let Some((_, name)) = shown
            .iter()
            .chain(deleted.iter())
            .find(|(_, text)| !text.is_empty() && !is_comment_line(lang, text))
        else {
            // Pure blank or comment-only loose blocks do not warrant a symbol row.
            added.clear();
            deleted.clear();
            return;
        };

        let change = match (added.is_empty(), deleted.is_empty()) {
            (false, true) => SymbolChange::Added,
            (true, _) => SymbolChange::Removed,
            (false, false) => SymbolChange::Changed,
        };
        let mut hasher = Sha256::new();
        for (_, text) in deleted.iter().chain(added.iter()) {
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
            declaration_changed: false,
            is_test: false,
            body_range: None,
        };
        let insert_at = added.first().map_or(hunk_new_start, |(line, _)| *line);
        loose.push((insert_at, node));
        added.clear();
        deleted.clear();
    };

    for hunk in hunks {
        let (mut added, mut deleted) = (Vec::new(), Vec::new());
        let mut next_new = hunk.new_start;
        for (i, line) in hunk.lines.iter().enumerate() {
            let text = line.text.trim();
            match (line.kind, line.old_line, line.new_line) {
                (DiffLineKind::Add, _, Some(new)) => {
                    if covers(false, new) || is_import(false, new, text) {
                        flush_segment(next_new, &mut added, &mut deleted);
                    } else {
                        added.push((new, text));
                    }
                }
                (DiffLineKind::Delete, Some(old), _) => {
                    let replaced = hunk.lines[i..]
                        .iter()
                        .find(|l| l.kind != DiffLineKind::Delete)
                        .is_some_and(|l| l.kind == DiffLineKind::Add);
                    if covers(true, old)
                        || owns_deletion(next_new, replaced)
                        || is_import(true, old, text)
                    {
                        flush_segment(next_new, &mut added, &mut deleted);
                    } else {
                        deleted.push((old, text));
                    }
                }
                (DiffLineKind::Context, _, Some(new))
                    if covers(false, new) || is_import(false, new, text) =>
                {
                    flush_segment(next_new, &mut added, &mut deleted);
                }
                _ => {}
            }
            if let Some(new) = line.new_line {
                next_new = new + 1;
            }
        }
        flush_segment(hunk.new_start, &mut added, &mut deleted);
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

struct ParsedFile {
    symbols: Vec<RawSymbol>,
    import_ranges: Vec<(u32, u32)>,
}

/// Parses `content` into symbols (whose IDs can still repeat) plus top-level import line ranges,
/// or returns `None` when it is not parsable.
fn parse_symbols(path: &str, content: &str) -> Option<ParsedFile> {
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
        LangKind::Markdown => ParsedFile {
            symbols: extract_markdown_symbols(&lines),
            import_ranges: Vec::new(),
        },
        other => {
            let language = ts_language(other)?;
            let mut parser = Parser::new();
            if parser.set_language(&language).is_err() {
                return None;
            }
            let tree = parser.parse(content, None)?;
            let mut symbols = Vec::new();
            collect_ts_symbols(
                other,
                tree.root_node(),
                content.as_bytes(),
                &lines,
                None,
                0,
                &mut symbols,
            );
            let mut import_ranges = Vec::new();
            collect_import_ranges(other, tree.root_node(), content.as_bytes(), &mut import_ranges);
            attach_leading_comments(other, &lines, &import_ranges, &mut symbols);
            ParsedFile {
                symbols,
                import_ranges,
            }
        }
    })
}

fn attach_leading_comments(
    lang: LangKind,
    lines: &[&str],
    import_ranges: &[(u32, u32)],
    symbols: &mut [RawSymbol],
) {
    if matches!(
        lang,
        LangKind::Markdown | LangKind::Hcl | LangKind::Toml | LangKind::Yaml | LangKind::Json
    ) {
        return;
    }
    for idx in 0..symbols.len() {
        let sym_start = symbols[idx].start_line;
        let sym_end = symbols[idx].end_line;
        if sym_start <= 1 {
            continue;
        }
        let mut floor = 1u32;
        for prev in &symbols[..idx] {
            if prev.end_line < sym_start {
                floor = floor.max(prev.end_line + 1);
            } else if prev.start_line < sym_start && prev.end_line >= sym_end {
                floor = floor.max(prev.start_line + 1);
            }
        }
        for &(_, imp_end) in import_ranges {
            if imp_end < sym_start {
                floor = floor.max(imp_end + 1);
            }
        }
        let mut cur = sym_start - 1;
        let mut new_start = sym_start;
        while cur >= floor {
            let trimmed = lines
                .get(cur.saturating_sub(1) as usize)
                .copied()
                .unwrap_or("")
                .trim();
            if trimmed.is_empty() {
                break;
            }
            if is_attachable_line_comment(lang, trimmed) {
                new_start = cur;
                cur = cur.saturating_sub(1);
                continue;
            }
            if supports_c_block_comments(lang) && trimmed.ends_with("*/") {
                if let Some(open_pos) = trimmed.find("/*") {
                    if trimmed[open_pos..].starts_with("/*!") {
                        break;
                    }
                    new_start = cur;
                    cur = cur.saturating_sub(1);
                    continue;
                }
                let mut open = cur.saturating_sub(1);
                let mut found_open = None;
                while open >= floor {
                    let t = lines
                        .get(open.saturating_sub(1) as usize)
                        .copied()
                        .unwrap_or("")
                        .trim();
                    if let Some(pos) = t.find("/*") {
                        if !t[pos..].starts_with("/*!") && !t[pos + 2..].contains("*/") {
                            found_open = Some(open);
                        }
                        break;
                    }
                    if t.contains("*/") {
                        break;
                    }
                    open = open.saturating_sub(1);
                }
                if let Some(open_line) = found_open {
                    new_start = open_line;
                    cur = open_line.saturating_sub(1);
                    continue;
                }
            }
            break;
        }
        symbols[idx].start_line = new_start;
    }
}

fn collect_import_ranges(
    lang: LangKind,
    node: Node<'_>,
    src: &[u8],
    out: &mut Vec<(u32, u32)>,
) {
    let mut cursor = node.walk();
    let mut pending_attr_start: Option<u32> = None;
    for child in node.children(&mut cursor) {
        let start = child.start_position().row as u32 + 1;
        let end = child.end_position().row as u32 + 1;
        match (lang, child.kind()) {
            (LangKind::Rust, "attribute_item") => {
                pending_attr_start.get_or_insert(start);
            }
            (LangKind::Rust, "line_comment" | "block_comment") => {}
            (LangKind::Rust, "use_declaration" | "extern_crate_declaration") => {
                out.push((pending_attr_start.take().unwrap_or(start), end));
            }
            (LangKind::Rust, _) => {
                pending_attr_start = None;
            }
            (
                LangKind::TypeScript | LangKind::Tsx | LangKind::JavaScript,
                "import_statement" | "import_alias",
            ) => out.push((start, end)),
            (
                LangKind::Python,
                "import_statement" | "import_from_statement" | "future_import_statement",
            ) => out.push((start, end)),
            (LangKind::Go, "import_declaration") => out.push((start, end)),
            (LangKind::C | LangKind::Cpp | LangKind::Cuda, "preproc_include") => {
                out.push((start, end));
            }
            (
                LangKind::C | LangKind::Cpp | LangKind::Cuda,
                "preproc_if"
                | "preproc_ifdef"
                | "preproc_else"
                | "preproc_elif"
                | "linkage_specification",
            ) => collect_import_ranges(lang, child, src, out),
            (LangKind::Java | LangKind::Swift, "import_declaration") => out.push((start, end)),
            (LangKind::CSharp, "using_directive") => out.push((start, end)),
            (
                LangKind::CSharp,
                "namespace_declaration" | "file_scoped_namespace_declaration" | "declaration_list",
            ) => collect_import_ranges(lang, child, src, out),
            (LangKind::Kotlin, "import_header") => out.push((start, end)),
            (LangKind::Kotlin, "import_list") => collect_import_ranges(lang, child, src, out),
            (LangKind::Php, "namespace_use_declaration") => out.push((start, end)),
            (LangKind::Php, "program" | "namespace_definition" | "compound_statement") => {
                collect_import_ranges(lang, child, src, out);
            }
            (LangKind::Ruby, "call") => {
                if child
                    .child_by_field_name("method")
                    .is_some_and(|m| {
                        matches!(node_text(m, src), "require" | "require_relative" | "autoload")
                    })
                {
                    out.push((start, end));
                }
            }
            (LangKind::Lua, "variable_declaration" | "assignment_statement") => {
                let text = node_text(child, src);
                if text.contains("require(") || text.contains("require \"") || text.contains("require '") {
                    out.push((start, end));
                }
            }
            (LangKind::Zig, "variable_declaration")
                if node_text(child, src).contains("@import(") =>
            {
                out.push((start, end));
            }
            _ => {}
        }
    }
}

fn is_function_like(kind: &str) -> bool {
    matches!(
        kind,
        "fn" | "function" | "method" | "constructor" | "def" | "func" | "test" | "macro"
    )
}

fn is_contract_type_kind(kind: &str) -> bool {
    matches!(
        kind,
        "struct" | "enum" | "trait" | "interface" | "type" | "typedef" | "protocol" | "record" | "union"
    )
}

fn compute_body_range(lang: Option<LangKind>, sym: &RawSymbol, lines: &[&str]) -> Option<(u32, u32)> {
    if !is_function_like(&sym.kind) || sym.end_line < sym.start_line.saturating_add(2) {
        return None;
    }
    let start_idx = sym.start_line.saturating_sub(1) as usize;
    let end_idx = (sym.end_line.saturating_sub(1) as usize).min(lines.len().saturating_sub(1));
    if start_idx >= end_idx {
        return None;
    }
    let is_python = lang == Some(LangKind::Python);
    let is_ruby_or_lua = matches!(lang, Some(LangKind::Ruby | LangKind::Lua | LangKind::Bash));
    let mut header_idx = None;
    for (idx, line) in lines.iter().enumerate().take(end_idx).skip(start_idx) {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("#[")
            || trimmed.starts_with('@')
            || is_comment_line(lang, trimmed)
        {
            continue;
        }
        if (is_python && trimmed.ends_with(':')) || is_ruby_or_lua || trimmed.contains('{') {
            header_idx = Some(idx);
            break;
        }
    }
    let header = header_idx?;
    let body_start = header as u32 + 2; // 1-based line after header
    let last_trimmed = lines.get(end_idx).copied().unwrap_or("").trim();
    let end_is_closer = matches!(last_trimmed, "}" | "};" | "}," | "end" | "fi");
    let body_end = if end_is_closer {
        sym.end_line.saturating_sub(1)
    } else {
        sym.end_line
    };
    (body_end >= body_start).then_some((body_start, body_end))
}

fn is_declaration_changed(
    lang: Option<LangKind>,
    sym: &RawSymbol,
    change: SymbolChange,
    body_range: Option<(u32, u32)>,
    lines: &[&str],
    changes: &HunkIndex,
) -> bool {
    if change != SymbolChange::Changed {
        return false;
    }
    if is_contract_type_kind(&sym.kind) {
        return true;
    }
    let decl_start = first_non_comment_line(lang, lines, sym.start_line, sym.end_line);
    let decl_end = body_range
        .map(|(body_start, _)| body_start.saturating_sub(1).max(decl_start))
        .unwrap_or(decl_start);
    let (added, deleted) = changes.overlap(decl_start, decl_end);
    added > 0 || deleted > 0
}

fn is_inline_test_symbol(path: &str, lang: Option<LangKind>, sym: &RawSymbol, lines: &[&str]) -> bool {
    let decl_start = first_non_comment_line(lang, lines, sym.start_line, sym.end_line);
    let start_idx = decl_start.saturating_sub(1) as usize;
    let check_end = (start_idx + 4).min(lines.len());
    let head = &lines[start_idx..check_end];
    if sym.kind == "test" {
        return true;
    }
    match lang {
        Some(LangKind::Rust) => head.iter().any(|l| {
            let t = l.trim();
            t.starts_with("#[test")
                || t.starts_with("#[cfg(test")
                || t.contains("::test]")
                || t.contains("::test(")
                || t.starts_with("#[rstest")
                || t.starts_with("#[test_case")
        }),
        Some(LangKind::Python) => {
            sym.name.starts_with("test_") || (sym.kind == "class" && sym.name.starts_with("Test"))
        }
        Some(LangKind::Go) => {
            path.ends_with("_test.go")
                && (sym.name.starts_with("Test")
                    || sym.name.starts_with("Benchmark")
                    || sym.name.starts_with("Fuzz"))
        }
        Some(LangKind::Java | LangKind::Kotlin | LangKind::Swift) => head
            .iter()
            .any(|l| l.trim().starts_with("@Test") || l.trim().starts_with("@ParameterizedTest")),
        Some(LangKind::CSharp) => head.iter().any(|l| {
            let t = l.trim();
            t.starts_with("[Fact") || t.starts_with("[Theory") || t.starts_with("[Test")
        }),
        _ => false,
    }
}

fn build_nodes(
    path: &str,
    lang: Option<LangKind>,
    symbols: Vec<RawSymbol>,
    lines: &[&str],
    change_of: impl Fn(&RawSymbol, Option<(u32, u32)>) -> (SymbolChange, usize, usize, bool),
) -> Vec<SymbolNode> {
    // Adjacent keys in compact JSON often share a single long line.
    let mut previous_hash: Option<(u32, String)> = None;
    let mut test_ancestor_end: Option<(usize, u32)> = None;
    symbols
        .into_iter()
        .map(|sym| {
            if let Some((depth, end)) = test_ancestor_end
                && (sym.depth <= depth || sym.start_line > end)
            {
                test_ancestor_end = None;
            }
            let body_range = compute_body_range(lang, &sym, lines);
            let is_test = test_ancestor_end.is_some() || is_inline_test_symbol(path, lang, &sym, lines);
            if is_test && test_ancestor_end.is_none() && matches!(sym.kind.as_str(), "mod" | "module" | "class") {
                test_ancestor_end = Some((sym.depth, sym.end_line));
            }
            let (change, added, deleted, declaration_changed) = change_of(&sym, body_range);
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
                declaration_changed,
                is_test,
                body_range,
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

    /// Old symbols whose deletion no symbol in `current` accounts for, plus the old file's
    /// parsed import ranges (if parsable).
    fn removed_symbols(
        &self,
        path: &str,
        current: &[RawSymbol],
        changes: &HunkIndex,
    ) -> (Vec<RawSymbol>, Option<Vec<(u32, u32)>>) {
        let total_bytes: usize = self
            .lines
            .iter()
            .map(|l| l.text.len())
            .sum::<usize>()
            .saturating_add(self.lines.len().saturating_sub(1));
        if total_bytes > crate::highlight::MAX_HIGHLIGHT_FILE_BYTES {
            return (Vec::new(), None);
        }
        let mut text = String::with_capacity(total_bytes);
        for (i, line) in self.lines.iter().enumerate() {
            if i > 0 {
                text.push('\n');
            }
            text.push_str(line.text);
        }
        let Some(ParsedFile {
            symbols: mut old,
            import_ranges: old_imports,
        }) = parse_symbols(path, &text)
        else {
            return (Vec::new(), None);
        };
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
        (old, Some(old_imports))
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
    let idx = start_line.saturating_sub(1) as usize;
    let first = lines.get(idx).copied().unwrap_or("").trim();
    let mut joined = first.to_string();
    // Collapse short multi-line headers like `pub fn ask(\n self,\n ...)` so the symbol
    // list does not terminate abruptly at an open parenthesis.
    if joined.ends_with('(') {
        for next in lines.iter().skip(idx + 1).take(6) {
            let part = next.trim();
            if part.is_empty() {
                break;
            }
            if !joined.ends_with('(') && !part.starts_with(')') {
                joined.push(' ');
            }
            joined.push_str(part);
            if part.contains(')') || part.contains('{') || part.ends_with(';') || joined.len() >= 140 {
                break;
            }
        }
        // Clean trailing comma before `)`: `(a, b,)` -> `(a, b)`
        joined = joined.replace(", )", ")").replace(",)", ")");
    }
    let sig = joined
        .trim_end_matches('{')
        .trim()
        .trim_end_matches('=')
        .trim();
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
    fn imports_are_hidden_and_non_import_top_level_changes_are_listed() {
        let patch = "diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,4 +1,6 @@
-use std::fs;
+use std::env;
+use std::path::Path;
+#![allow(dead_code)]
 
 fn kept() {}
@@ -9,3 +11,4 @@
 fn changed() {
-    old();
+    new();
 }
+
";
        let hunks = crate::vcs::parse_unified_diff(patch).remove(0).hunks;
        let src = "use std::env;\nuse std::path::Path;\n#![allow(dead_code)]\n\nfn kept() {}\n\n\n\n\nfn changed() {\n    new();\n}\n\n";
        let symbols = extract_symbols("a.rs", src, &hunks);
        let listed: Vec<_> = symbols
            .iter()
            .map(|s| (s.kind.as_str(), s.name.as_str(), s.start_line, s.end_line, s.added, s.deleted))
            .collect();
        // Imports and trailing blank lines are omitted; non-import top-level code is labeled `top-level`.
        assert_eq!(
            listed,
            [
                ("top-level", "#![allow(dead_code)]", 3, 3, 1, 0),
                ("fn", "kept", 5, 5, 0, 0),
                ("fn", "changed", 10, 12, 1, 1),
            ]
        );
    }

    #[test]
    fn loose_changes_do_not_collide_with_symbol_and_keep_blank_replacements() {
        let patch = concat!(
            "diff --git a/a.rs b/a.rs\n",
            "--- a/a.rs\n",
            "+++ b/a.rs\n",
            "@@ -1,4 +1,4 @@\n",
            "-#![allow(dead_code)]\n",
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
        assert_eq!(loose.name, "#![allow(dead_code)]");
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
            " # (top-level)\n",
            "-old body\n",
            "+new body\n",
            " # (top-level)#2\n",
            " tail\n",
        );
        let hunks = crate::vcs::parse_unified_diff(patch).remove(0).hunks;
        let src = "new preface\n# (top-level)\nnew body\n# (top-level)#2\ntail\n";
        let symbols = extract_symbols("README.md", src, &hunks);
        let headings: Vec<_> = symbols.iter().filter(|s| s.kind == "h1").map(|s| s.id.as_str()).collect();
        assert_eq!(headings, ["(top-level)", "(top-level)#2"]);
        let loose = symbols.iter().find(|s| s.kind == LOOSE_KIND).unwrap();
        assert!(!headings.contains(&loose.id.as_str()));
    }

    #[test]
    fn whole_file_hunk_hides_imports_attaches_doc_comments_and_keeps_top_level_code() {
        let src = "\
//! Module doc comment
// Extra comment

use std::fmt;
use std::io::{
    Read,
    Write,
};

#![allow(dead_code)]

/// Docs for a.
fn a() -> usize {
    1
}

/// Docs for b.
fn b() -> usize {
    2
}

compile_error!(\"demo\");
";
        let lines: Vec<DiffLine> = src
            .lines()
            .enumerate()
            .map(|(i, text)| DiffLine {
                kind: DiffLineKind::Add,
                old_line: None,
                new_line: Some(i as u32 + 1),
                text: text.into(),
            })
            .collect();
        let hunk = DiffHunk {
            header: "@@ -0,0 +1,22 @@".into(),
            old_start: 0,
            old_count: 0,
            new_start: 1,
            new_count: lines.len() as u32,
            hash: "h".into(),
            lines,
        };
        let symbols = extract_symbols("src/demo.rs", src, &[hunk]);
        let summary: Vec<_> = symbols
            .iter()
            .map(|s| (s.kind.as_str(), s.name.as_str(), s.start_line, s.end_line))
            .collect();
        assert_eq!(
            summary,
            [
                ("top-level", "#![allow(dead_code)]", 10, 10),
                ("fn", "a", 12, 15),
                ("fn", "b", 17, 20),
                ("top-level", "compile_error!(\"demo\");", 22, 22),
            ]
        );
    }

    #[test]
    fn editing_only_doc_comment_marks_symbol_changed_without_declaration_change() {
        let patch = concat!(
            "diff --git a/a.rs b/a.rs\n",
            "--- a/a.rs\n",
            "+++ b/a.rs\n",
            "@@ -1,4 +1,4 @@\n",
            "-/// Old docs.\n",
            "+/// New docs.\n",
            " pub fn run() -> usize {\n",
            "     1\n",
            " }\n",
        );
        let hunks = crate::vcs::parse_unified_diff(patch).remove(0).hunks;
        let src = "/// New docs.\npub fn run() -> usize {\n    1\n}\n";
        let symbols = extract_symbols("a.rs", src, &hunks);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "run");
        assert_eq!(symbols[0].start_line, 1);
        assert_eq!(symbols[0].change, SymbolChange::Changed);
        assert!(!symbols[0].declaration_changed);
    }

    #[test]
    fn multiline_import_edit_does_not_create_top_level_symbol() {
        let patch = concat!(
            "diff --git a/a.rs b/a.rs\n",
            "--- a/a.rs\n",
            "+++ b/a.rs\n",
            "@@ -1,6 +1,7 @@\n",
            " use std::{\n",
            "     fmt,\n",
            "+    io,\n",
            " };\n",
            " \n",
            " fn kept() {}\n",
        );
        let hunks = crate::vcs::parse_unified_diff(patch).remove(0).hunks;
        let src = "use std::{\n    fmt,\n    io,\n};\n\nfn kept() {}\n";
        let symbols = extract_symbols("a.rs", src, &hunks);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "kept");
        assert_eq!(symbols[0].change, SymbolChange::Unchanged);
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
