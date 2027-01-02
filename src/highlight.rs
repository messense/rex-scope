use crate::languages::{LangKind, detect_lang, ts_language};
use std::ops::Range;
use std::path::Path;
use tree_sitter::{Node, Parser};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Plain,
    Keyword,
    Type,
    Function,
    String,
    Comment,
    Number,
    Attribute,
    Operator,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledSpan {
    pub text: String,
    pub kind: TokenKind,
    pub emphasized: bool,
}

// Above 1 MiB, lex only the visible rows. Treat exceptionally long lines
// (for example, embedded notebook images) as plain text in every language.
pub(crate) const MAX_HIGHLIGHT_FILE_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_HIGHLIGHT_LINE_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone)]
pub struct FileHighlights {
    lines: Vec<Vec<(Range<usize>, TokenKind)>>,
}

impl FileHighlights {
    pub fn build(path: &str, source: &str) -> Self {
        // Empty caches use per-line highlighting, including Markdown and
        // recognized languages compiled without a Tree-sitter grammar.
        let empty = Self { lines: Vec::new() };
        let Some(kind) = detect_lang(path) else {
            return empty;
        };
        if source.len() > MAX_HIGHLIGHT_FILE_BYTES {
            return empty;
        }
        let Some(lang) = ts_language(kind) else {
            return empty;
        };
        let mut line_starts = Vec::new();
        let mut offset = 0;
        for line in source.split_inclusive('\n') {
            if line.trim_end_matches('\n').len() > MAX_HIGHLIGHT_LINE_BYTES {
                return empty;
            }
            line_starts.push(offset);
            offset += line.len();
        }
        let mut parser = Parser::new();
        if parser.set_language(&lang).is_err() {
            return empty;
        }
        let Some(tree) = parser.parse(source, None) else {
            return empty;
        };
        let mut lines = vec![Vec::new(); line_starts.len()];
        collect_leaf_tokens(kind, tree.root_node(), source, &line_starts, &mut lines);
        for row in &mut lines {
            row.sort_by_key(|(r, _)| r.start);
        }
        Self { lines }
    }

    pub fn highlight_line(
        &self,
        line_number_1based: Option<u32>,
        text: &str,
        emphasis: Option<Range<usize>>,
        path: &str,
    ) -> Vec<StyledSpan> {
        if let Some(tokens) = line_number_1based
            .and_then(|ln| ln.checked_sub(1))
            .and_then(|idx| self.lines.get(idx as usize))
            .filter(|v| !v.is_empty())
        {
            return materialize_spans(text, tokens, emphasis);
        }
        highlight_standalone_line(path, text, emphasis)
    }
}

pub fn highlight_standalone_line(
    path: &str,
    text: &str,
    emphasis: Option<Range<usize>>,
) -> Vec<StyledSpan> {
    if text.len() > MAX_HIGHLIGHT_LINE_BYTES || !is_recognized_code_path(path) {
        return materialize_spans(text, &[], emphasis);
    }
    materialize_spans(text, &lex_fallback_line(path, text), emphasis)
}

pub(crate) fn highlight_fenced_line(path: &str, text: &str) -> Vec<StyledSpan> {
    // Even an untagged Markdown fence explicitly denotes code.
    materialize_spans(text, &lex_fallback_line(path, text), None)
}

/// Highlights a symbol signature for the Symbols hierarchy list.
///
/// Uses syntax token classification for recognized code file extensions (including Rust lifetimes,
/// primitive & PascalCase types, function names, keywords, and operators) and falls back cleanly
/// to `TokenKind::Plain` for unrecognized file types.
pub fn highlight_symbol_signature(path: &str, sym_kind: &str, sig: &str) -> Vec<StyledSpan> {
    if sig.is_empty() {
        return Vec::new();
    }
    if !is_recognized_code_path(path) {
        return vec![StyledSpan {
            text: sig.to_string(),
            kind: TokenKind::Plain,
            emphasized: false,
        }];
    }

    // Separate trailing ellipsis from narrow truncation so it doesn't corrupt token boundaries.
    let (core, has_ellipsis) = match sig.strip_suffix('…') {
        Some(stripped) => (stripped, true),
        None => (sig, false),
    };

    let mut tokens = lex_fallback_line(path, core);

    // Ensure the leading symbol name stays highlighted even if a narrow terminal truncated
    // the signature before its `(` parameter list.
    let leading_kind = match sym_kind {
        "fn" | "method" | "function" => Some(TokenKind::Function),
        "struct" | "enum" | "trait" | "type" | "class" | "interface" => Some(TokenKind::Type),
        _ => None,
    };
    if let Some(target_kind) = leading_kind {
        let bytes = core.as_bytes();
        let mut start = 0usize;
        while start < bytes.len() && bytes[start].is_ascii_whitespace() {
            start += 1;
        }
        if start < bytes.len() && (bytes[start].is_ascii_alphabetic() || bytes[start] == b'_') {
            let mut end = start;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
            {
                end += 1;
            }
            let range = start..end;
            if let Some(existing) = tokens.iter_mut().find(|(r, _)| *r == range) {
                if existing.1 != TokenKind::Keyword {
                    existing.1 = target_kind;
                }
            } else {
                tokens.push((range, target_kind));
                tokens.sort_by_key(|(r, _)| r.start);
            }
        }
    }

    let mut spans = materialize_spans(core, &tokens, None);
    if has_ellipsis {
        spans.push(StyledSpan {
            text: "…".to_string(),
            kind: TokenKind::Operator,
            emphasized: false,
        });
    }
    spans
}

fn is_recognized_code_path(path: &str) -> bool {
    detect_lang(path).is_some()
}

/// Computes changed byte ranges `(old_range, new_range)` between a paired deleted and added line
/// using UTF-8 character-safe common prefix/suffix trimming.
pub fn inline_diff_ranges(old: &str, new: &str) -> (Option<Range<usize>>, Option<Range<usize>>) {
    if old.len().max(new.len()) > MAX_HIGHLIGHT_LINE_BYTES || old == new {
        return (None, None);
    }

    let mut common = 0;
    let mut start = 0;
    for (a, b) in old.chars().zip(new.chars()) {
        if a != b {
            break;
        }
        start += a.len_utf8();
        common += 1;
    }
    let mut suffix = 0;
    for (a, b) in old[start..].chars().rev().zip(new[start..].chars().rev()) {
        if a != b {
            break;
        }
        suffix += a.len_utf8();
        common += 1;
    }
    // Avoid highlighting the entire line when almost nothing matches.
    if common < 3 {
        return (None, None);
    }
    let changed = |end| (start < end).then_some(start..end);
    (changed(old.len() - suffix), changed(new.len() - suffix))
}

fn classify_ts_node(lang: LangKind, node: Node<'_>, source: &str) -> TokenKind {
    let kind = node.kind();
    let parent_kind = node.parent().map(|p| p.kind()).unwrap_or("");

    if lang == LangKind::Hcl {
        match (parent_kind, kind) {
            ("block", "identifier") => return TokenKind::Keyword,
            ("function_call", "identifier") => return TokenKind::Function,
            ("variable_expr", "identifier") => return TokenKind::Type,
            ("get_attr", "identifier") => return TokenKind::Attribute,
            (_, "numeric_lit" | "bool_lit" | "null_lit") => return TokenKind::Number,
            (
                _,
                "template_literal"
                | "heredoc_identifier"
                | "quoted_template_start"
                | "quoted_template_end",
            ) => {
                return TokenKind::String;
            }
            _ => {}
        }
    }
    if kind.contains("comment") {
        return TokenKind::Comment;
    }
    if matches!(
        kind,
        "bare_key" | "quoted_key" | "block_scalar" | "double_quote_scalar" | "single_quote_scalar"
    ) {
        return TokenKind::String;
    }
    if kind.contains("string")
        || kind == "char_literal"
        || kind == "raw_string_literal"
        || kind == "escape_sequence"
    {
        return TokenKind::String;
    }
    if kind.contains("integer")
        || kind.contains("float")
        || kind.contains("number")
        || matches!(
            kind,
            "boolean_literal" | "boolean" | "boolean_scalar" | "null_scalar" | "null"
        )
        || kind == "true"
        || kind == "false"
        || kind == "none"
        || kind == "nil"
    {
        return TokenKind::Number;
    }
    if kind == "type_identifier"
        || kind == "primitive_type"
        || kind == "predefined_type"
        || kind == "builtin_type"
    {
        return TokenKind::Type;
    }
    if kind == "attribute_item"
        || kind == "inner_attribute_item"
        || kind == "decorator"
        || kind == "lifetime"
        || parent_kind == "attribute"
        || parent_kind == "meta_item"
    {
        return TokenKind::Attribute;
    }
    if matches!(
        parent_kind,
        "function_item"
            | "function_declaration"
            | "function_definition"
            | "function_declarator"
            | "method"
            | "singleton_method"
            | "method_definition"
            | "method_declaration"
            | "call_expression"
            | "macro_invocation"
    ) && matches!(
        kind,
        "identifier"
            | "field_identifier"
            | "property_identifier"
            | "simple_identifier"
            | "name"
            | "word"
    ) {
        return TokenKind::Function;
    }

    if !node.is_named() {
        let text = node.utf8_text(source.as_bytes()).unwrap_or("");
        if text.chars().all(|c| c.is_ascii_alphabetic() || c == '_') && !text.is_empty() {
            return TokenKind::Keyword;
        }
        if matches!(
            text,
            "->" | "=>"
                | "::"
                | "=="
                | "!="
                | "<="
                | ">="
                | "&&"
                | "||"
                | "="
                | "+"
                | "-"
                | "*"
                | "/"
                | "?"
        ) {
            return TokenKind::Operator;
        }
    }

    if matches!(
        kind,
        "mutable_specifier" | "self" | "super" | "crate" | "visibility_modifier" | "this"
    ) {
        return TokenKind::Keyword;
    }

    TokenKind::Plain
}

fn collect_leaf_tokens(
    lang: LangKind,
    node: Node<'_>,
    source: &str,
    line_starts: &[usize],
    lines: &mut [Vec<(Range<usize>, TokenKind)>],
) {
    let mut cursor = node.walk();
    loop {
        let node = cursor.node();
        let kind_name = node.kind();
        let is_atomic = node.child_count() == 0
            || kind_name.contains("comment")
            || matches!(
                kind_name,
                "string_lit"
                    | "quoted_key"
                    | "block_scalar"
                    | "double_quote_scalar"
                    | "single_quote_scalar"
                    | "line_string_literal"
                    | "multi_line_string_literal"
                    | "encapsed_string"
                    | "raw_string"
            )
            || kind_name == "string_literal"
            || kind_name == "raw_string_literal"
            || kind_name == "string"
            || kind_name == "interpreted_string_literal";

        if !is_atomic && cursor.goto_first_child() {
            continue;
        }
        let tok = classify_ts_node(lang, node, source);
        if tok != TokenKind::Plain {
            let start_row = node.start_position().row;
            let end_row = node.end_position().row;
            let start_byte = node.start_byte();
            let end_byte = node.end_byte();

            for row in start_row..=end_row {
                if row >= lines.len() || row >= line_starts.len() {
                    break;
                }
                let row_start = line_starts[row];
                let row_end = if row + 1 < line_starts.len() {
                    line_starts[row + 1].saturating_sub(1)
                } else {
                    source.len()
                };
                let s = start_byte.max(row_start).saturating_sub(row_start);
                let e = end_byte.min(row_end).saturating_sub(row_start);
                if s < e {
                    lines[row].push((s..e, tok));
                }
            }
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}

fn lex_fallback_line(path: &str, line: &str) -> Vec<(Range<usize>, TokenKind)> {
    let lang = detect_lang(path);
    if lang == Some(LangKind::Markdown) {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            return vec![(0..line.len(), TokenKind::Function)];
        }
        if trimmed.starts_with("```") {
            return vec![(0..line.len(), TokenKind::Comment)];
        }
    }

    let hash_comments = matches!(
        lang,
        Some(
            LangKind::Hcl
                | LangKind::Python
                | LangKind::Ruby
                | LangKind::Php
                | LangKind::Toml
                | LangKind::Yaml
                | LangKind::Bash
        )
    ) || Path::new(path).extension().is_none();
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        // Line comments
        if (b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/')
            || (b == b'-' && bytes.get(i + 1) == Some(&b'-') && lang == Some(LangKind::Lua))
            || (b == b'#' && hash_comments)
        {
            out.push((i..bytes.len(), TokenKind::Comment));
            break;
        }
        // Rust lifetimes (`'static`, `'a`, `'_`) must not be misparsed as unclosed char strings.
        if b == b'\'' && lang == Some(LangKind::Rust) {
            let start = i;
            if i + 1 < bytes.len() && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_') {
                let mut end = i + 2;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    end += 1;
                }
                // Char literal like `'a'` has an immediate closing quote right after 1 char.
                if end == i + 2 && end < bytes.len() && bytes[end] == b'\'' {
                    i = end + 1;
                    out.push((start..i, TokenKind::String));
                } else {
                    i = end;
                    out.push((start..i, TokenKind::Attribute));
                }
                continue;
            }
        }
        // Quoted strings
        if b == b'"' || b == b'\'' {
            let quote = b;
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push((start..i, TokenKind::String));
            continue;
        }
        // Two-char and single-char code operators (`->`, `=>`, `::`, `&`, `*`)
        if i + 1 < bytes.len()
            && matches!(
                (b, bytes[i + 1]),
                (b'-', b'>') | (b'=', b'>') | (b':', b':')
            )
        {
            out.push((i..i + 2, TokenKind::Operator));
            i += 2;
            continue;
        }
        if matches!(b, b'&' | b'*') {
            out.push((i..i + 1, TokenKind::Operator));
            i += 1;
            continue;
        }
        // Numbers
        if b.is_ascii_digit()
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_hexdigit()
                    || matches!(bytes[i], b'.' | b'_' | b'x' | b'X'))
            {
                i += 1;
            }
            out.push((start..i, TokenKind::Number));
            continue;
        }
        // Identifiers / keywords / primitive & named types / function calls
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            if is_common_keyword(word)
                || (lang == Some(LangKind::Cuda)
                    && matches!(
                        word,
                        "__host__"
                            | "__device__"
                            | "__global__"
                            | "__shared__"
                            | "__constant__"
                            | "__managed__"
                            | "__grid_constant__"
                            | "__local__"
                            | "__tile__"
                            | "__tile_global__"
                            | "__forceinline__"
                            | "__noinline__"
                            | "__launch_bounds__"
                    ))
                || (lang == Some(LangKind::Hcl)
                    && matches!(
                        word,
                        "terraform"
                            | "provider"
                            | "resource"
                            | "data"
                            | "variable"
                            | "output"
                            | "locals"
                    ))
            {
                out.push((start..i, TokenKind::Keyword));
            } else if is_primitive_type(word) {
                out.push((start..i, TokenKind::Type));
            } else if i < bytes.len() && bytes[i] == b'(' {
                out.push((start..i, TokenKind::Function));
            } else if word.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                out.push((start..i, TokenKind::Type));
            }
            continue;
        }
        i += 1;
    }

    out
}

fn is_primitive_type(word: &str) -> bool {
    matches!(
        word,
        "str"
            | "bool"
            | "char"
            | "usize"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "f32"
            | "f64"
            | "string"
            | "number"
            | "boolean"
            | "void"
            | "any"
            | "unknown"
            | "never"
            | "int"
            | "float"
            | "bytes"
            | "error"
            | "rune"
            | "byte"
    )
}

fn is_common_keyword(word: &str) -> bool {
    matches!(
        word,
        "fn" | "pub"
            | "struct"
            | "enum"
            | "impl"
            | "trait"
            | "mod"
            | "use"
            | "let"
            | "mut"
            | "const"
            | "static"
            | "match"
            | "if"
            | "else"
            | "for"
            | "while"
            | "loop"
            | "return"
            | "async"
            | "await"
            | "where"
            | "type"
            | "self"
            | "Self"
            | "local"
            | "function"
            | "then"
            | "end"
            | "elseif"
            | "do"
            | "def"
            | "class"
            | "import"
            | "from"
            | "func"
            | "package"
            | "interface"
            | "namespace"
            | "public"
            | "private"
            | "protected"
            | "record"
            | "protocol"
            | "extension"
            | "fun"
            | "val"
            | "var"
            | "object"
            | "module"
            | "typedef"
            | "template"
            | "export"
            | "default"
            | "true"
            | "false"
            | "nil"
            | "null"
            | "None"
    )
}

fn materialize_spans(
    text: &str,
    tokens: &[(Range<usize>, TokenKind)],
    emphasis: Option<Range<usize>>,
) -> Vec<StyledSpan> {
    if text.is_empty() {
        return Vec::new();
    }

    if tokens.is_empty() && emphasis.is_none() {
        return vec![StyledSpan {
            text: text.to_string(),
            kind: TokenKind::Plain,
            emphasized: false,
        }];
    }

    // Collect sorted valid UTF-8 boundary cut points.
    let mut cuts = vec![0usize, text.len()];
    for (r, _) in tokens {
        let s = r.start.min(text.len());
        let e = r.end.min(text.len());
        if s < e && text.is_char_boundary(s) && text.is_char_boundary(e) {
            cuts.push(s);
            cuts.push(e);
        }
    }
    if let Some(ref em) = emphasis {
        let s = em.start.min(text.len());
        let e = em.end.min(text.len());
        if s < e && text.is_char_boundary(s) && text.is_char_boundary(e) {
            cuts.push(s);
            cuts.push(e);
        }
    }
    cuts.sort_unstable();
    cuts.dedup();

    let mut spans: Vec<StyledSpan> = Vec::with_capacity(cuts.len());
    let mut remaining = tokens;
    for pair in cuts.windows(2) {
        let s = pair[0];
        let e = pair[1];
        if s >= e {
            continue;
        }
        while remaining.first().is_some_and(|(r, _)| r.end <= s) {
            remaining = &remaining[1..];
        }
        let kind = remaining
            .first()
            .filter(|(r, _)| r.start <= s && e <= r.end)
            .map(|(_, k)| *k)
            .unwrap_or(TokenKind::Plain);
        let emphasized = emphasis
            .as_ref()
            .is_some_and(|em| em.start <= s && e <= em.end);
        let slice = &text[s..e];
        if let Some(last) = spans.last_mut()
            && last.kind == kind
            && last.emphasized == emphasized
        {
            last.text.push_str(slice);
        } else {
            spans.push(StyledSpan {
                text: slice.to_string(),
                kind,
                emphasized,
            });
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notebook_content_is_plain_but_preserves_inline_edits() {
        let text = "fn example(123)";
        let hl = FileHighlights::build("demo.ipynb", text);
        assert!(hl.lines.is_empty());
        let spans = hl.highlight_line(Some(1), text, Some(3..10), "demo.ipynb");
        assert!(spans.iter().all(|span| span.kind == TokenKind::Plain));
        assert_eq!(spans[1].text, "example");
        assert!(spans[1].emphasized);
        let deleted = highlight_standalone_line("demo.ipynb", text, None);
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].text, text);
        assert_eq!(deleted[0].kind, TokenKind::Plain);
    }

    #[test]
    fn lexical_fallback_preserves_markdown_shell_and_untagged_fences() {
        for (path, text, expected) in [
            ("doc.md", "# Summary", TokenKind::Function),
            ("run.zsh", "# comment", TokenKind::Comment),
        ] {
            let hl = FileHighlights::build(path, text);
            let spans = hl.highlight_line(Some(1), text, None, path);
            assert_eq!(spans[0].kind, expected);
        }
        let path = crate::languages::fence_path("");
        let spans = highlight_fenced_line(&path, "fn test() {}");
        assert_eq!(spans[0].kind, TokenKind::Keyword);
    }

    #[test]
    fn large_sources_only_lex_short_visible_lines() {
        let line = "fn demo() {}";
        let source = format!("{line}\n{}", "// hi\n".repeat(180_000));
        let hl = FileHighlights::build("test.rs", &source);
        assert!(hl.lines.is_empty());
        let spans = hl.highlight_line(Some(1), line, None, "test.rs");
        assert_eq!(spans[0].kind, TokenKind::Keyword);
        let long = "123 ".repeat(5000);
        let hl = FileHighlights::build("test.rs", &long);
        assert!(hl.lines.is_empty());
        let spans = hl.highlight_line(Some(1), &long, None, "test.rs");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].kind, TokenKind::Plain);
        assert_eq!(spans[0].text, long);
        assert_eq!(inline_diff_ranges(&long, "123 4"), (None, None));
    }

    #[test]
    fn inline_ranges_use_utf8_boundaries_and_non_overlapping_character_counts() {
        assert_eq!(inline_diff_ranges("甲乙丙", "甲☀乙丙"), (None, Some(3..6)));
        assert_eq!(inline_diff_ranges("😃ab", "👋ab"), (None, None));
        assert_eq!(inline_diff_ranges("aaaa", "aaa"), (Some(3..4), None));
        assert_eq!(
            inline_diff_ranges("a甲bc", "a😊bc"),
            (Some(1..4), Some(1..5))
        );
    }

    #[cfg(feature = "extra-languages")]
    #[test]
    fn hcl_highlights_blocks_attributes_expressions_and_comments() {
        let source = "resource \"aws_instance\" \"web\" {\n  count = max(var.size, 2) # note\n}";
        let hl = FileHighlights::build("main.tf", source);
        let mut spans = Vec::new();
        for (idx, line) in source.lines().enumerate() {
            spans.extend(hl.highlight_line(Some(idx as u32 + 1), line, None, "main.tf"));
        }
        for (text, kind) in [
            ("resource", TokenKind::Keyword),
            ("\"web\"", TokenKind::String),
            ("count", TokenKind::Attribute),
            ("max", TokenKind::Function),
            ("size", TokenKind::Attribute),
            ("2", TokenKind::Number),
            ("# note", TokenKind::Comment),
        ] {
            assert!(
                spans.iter().any(|s| s.text == text && s.kind == kind),
                "{text}: {spans:?}"
            );
        }
    }

    #[test]
    fn cuda_fence_highlights_kernel_qualifier_without_a_parser() {
        let path = crate::languages::fence_path("cuda");
        let sig = "__global__ void add()";
        let spans = highlight_standalone_line(&path, sig, None);
        assert_eq!(spans.first().unwrap().kind, TokenKind::Keyword);
        let spans = highlight_symbol_signature(&path, "function", sig);
        assert_eq!(spans.first().unwrap().kind, TokenKind::Keyword);
    }

    #[test]
    fn terraform_fence_supports_hcl_comments_without_a_parser() {
        let path = crate::languages::fence_path("terraform");
        let spans = highlight_standalone_line(&path, "resource \"x\" \"y\" { # note", None);
        assert_eq!(spans.first().unwrap().kind, TokenKind::Keyword);
        assert_eq!(spans.last().unwrap().kind, TokenKind::Comment);
    }

    #[cfg(feature = "extra-languages")]
    #[test]
    fn language_highlights_preserve_source_and_classify_declarations_and_config() {
        use TokenKind::*;
        for (path, source, token, expected) in [
            ("init.lua", "local function run() end", "run", Function),
            ("test.h", "void run(void);", "run", Function),
            ("test.hpp", "struct Test { void run(); };", "run", Function),
            (
                "test.cu",
                "void run() { add<<<1, 32>>>(); }",
                "add",
                Function,
            ),
            ("test.cuh", "__device__ void add();", "__device__", Keyword),
            ("Test.java", "class Test { void run() {} }", "run", Function),
            ("Test.cs", "class Test { void run() {} }", "run", Function),
            ("Test.swift", "func run() {}", "run", Function),
            ("Test.kts", "fun run() {}", "run", Function),
            ("test.rb", "def run; end", "run", Function),
            ("test.php", "<?php function run() {}", "run", Function),
            (".bashrc", "run() { echo hi; }", "run", Function),
            ("test.zig", "fn run() void {}", "run", Function),
            ("app.toml", "title = '你好'", "'你好'", String),
            ("app.yaml", "title: 你好", "你好", String),
            ("app.json", r#"{"title": "你好"}"#, "\"你好\"", String),
        ] {
            let hl = FileHighlights::build(path, source);
            let spans = hl.highlight_line(Some(1), source, None, path);
            assert_eq!(
                spans
                    .iter()
                    .map(|s| s.text.as_str())
                    .collect::<std::string::String>(),
                source
            );
            assert!(
                spans.iter().any(|s| s.text == token && s.kind == expected),
                "{path}: {spans:?}"
            );
        }
    }

    #[test]
    fn tree_sitter_highlights_rust_keywords_types_and_strings() {
        let src = "pub fn verify(tok: &str) -> bool {\n    // check\n    tok == \"ok\"\n}\n";
        let hl = FileHighlights::build("src/auth.rs", src);
        let line1 = hl.highlight_line(Some(1), "pub fn verify(tok: &str) -> bool {", None, "src/auth.rs");
        assert!(line1.iter().any(|s| s.text == "fn" && s.kind == TokenKind::Keyword));
        assert!(line1.iter().any(|s| s.text == "verify" && s.kind == TokenKind::Function));

        let line3 = hl.highlight_line(Some(3), "    tok == \"ok\"", None, "src/auth.rs");
        assert!(line3.iter().any(|s| s.text == "\"ok\"" && s.kind == TokenKind::String));
    }

    #[test]
    fn inline_diff_ranges_isolates_changed_middle_span() {
        let old = "    if self.ttl_secs <= 0 {";
        let new = "    if self.is_expired(now) {";
        let (old_r, new_r) = inline_diff_ranges(old, new);
        assert_eq!(old_r.map(|r| &old[r]), Some("ttl_secs <= 0"));
        assert_eq!(new_r.map(|r| &new[r]), Some("is_expired(now)"));
    }

    #[test]
    fn lua_highlights_keywords_and_comments() {
        let hl = FileHighlights::build("lua/rex_scope.lua", "local x = 1 -- note\n");
        let spans = hl.highlight_line(Some(1), "local x = 1 -- note", None, "lua/rex_scope.lua");
        assert!(spans.iter().any(|s| s.text == "local" && s.kind == TokenKind::Keyword));
        assert!(spans.iter().any(|s| s.text == "-- note" && s.kind == TokenKind::Comment));
    }

    #[test]
    fn symbol_signature_highlights_rust_fn_lifetimes_types_and_falls_back_for_unknown() {
        let spans = highlight_symbol_signature(
            "src/tui/mod.rs",
            "fn",
            "review_block_id(&self, tag: &'static str) -> Option<&str>",
        );
        assert!(spans
            .iter()
            .any(|s| s.text == "review_block_id" && s.kind == TokenKind::Function));
        assert!(spans
            .iter()
            .any(|s| s.text == "self" && s.kind == TokenKind::Keyword));
        assert!(spans
            .iter()
            .any(|s| s.text == "'static" && s.kind == TokenKind::Attribute));
        assert!(spans
            .iter()
            .any(|s| s.text == "Option" && s.kind == TokenKind::Type));
        assert!(spans
            .iter()
            .any(|s| s.text == "str" && s.kind == TokenKind::Type));
        assert!(spans
            .iter()
            .any(|s| s.text == "->" && s.kind == TokenKind::Operator));

        // Truncated narrow signature still highlights the leading function name.
        let narrow = highlight_symbol_signature("src/main.rs", "fn", "parse_brief_ann…");
        assert!(narrow
            .iter()
            .any(|s| s.text == "parse_brief_ann" && s.kind == TokenKind::Function));

        // Unknown file extension safely falls back to plain text.
        let unknown = highlight_symbol_signature("notes.unknownext", "fn", "foo(&self) -> Bar");
        assert_eq!(unknown.len(), 1);
        assert_eq!(unknown[0].kind, TokenKind::Plain);
        assert_eq!(unknown[0].text, "foo(&self) -> Bar");
    }

    #[test]
    fn zsh_highlights_comments_and_functions_via_centralized_language_detection() {
        let source = "# setup\nrun_job() {\n  echo ok\n}\n";
        let hl = FileHighlights::build("scripts/deploy.zsh", source);
        let comment = hl.highlight_line(Some(1), "# setup", None, "scripts/deploy.zsh");
        assert_eq!(comment[0].kind, TokenKind::Comment);

        let standalone = highlight_standalone_line("scripts/deploy.zsh", "# inline note", None);
        assert_eq!(standalone[0].kind, TokenKind::Comment);

        #[cfg(feature = "extra-languages")]
        {
            let fn_line = hl.highlight_line(Some(2), "run_job() {", None, "scripts/deploy.zsh");
            assert!(
                fn_line
                    .iter()
                    .any(|s| s.text == "run_job" && s.kind == TokenKind::Function),
                "{fn_line:?}"
            );
        }
    }
}
