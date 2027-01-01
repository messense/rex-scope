use std::ops::Range;
use std::path::Path;
use tree_sitter::{Language, Node, Parser};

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

#[derive(Debug, Clone)]
pub struct FileHighlights {
    lines: Vec<Vec<(Range<usize>, TokenKind)>>,
}

impl FileHighlights {
    pub fn build(path: &str, source: &str) -> Self {
        let line_count = source.lines().count().max(1);
        let mut lines = vec![Vec::new(); line_count];

        if let Some(lang) = language_for_path(path) {
            let mut parser = Parser::new();
            if parser.set_language(&lang).is_ok()
                && let Some(tree) = parser.parse(source, None)
            {
                let mut line_starts = Vec::with_capacity(line_count + 1);
                line_starts.push(0usize);
                for (i, b) in source.bytes().enumerate() {
                    if b == b'\n' {
                        line_starts.push(i + 1);
                    }
                }
                collect_leaf_tokens(tree.root_node(), source, &line_starts, &mut lines);
                for row in &mut lines {
                    row.sort_by_key(|(r, _)| r.start);
                }
                return Self { lines };
            }
        }

        // Fast lexical fallback for Lua, TOML, JSON, YAML, Markdown, Shell, etc.
        for (idx, line) in source.lines().enumerate() {
            if idx < lines.len() {
                lines[idx] = lex_fallback_line(path, line);
            }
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
        let tokens = line_number_1based
            .and_then(|ln| ln.checked_sub(1))
            .and_then(|idx| self.lines.get(idx as usize))
            .filter(|v| !v.is_empty())
            .cloned()
            .unwrap_or_else(|| highlight_single_line_fallback(path, text));

        materialize_spans(text, &tokens, emphasis)
    }
}

pub fn highlight_standalone_line(
    path: &str,
    text: &str,
    emphasis: Option<Range<usize>>,
) -> Vec<StyledSpan> {
    let tokens = highlight_single_line_fallback(path, text);
    materialize_spans(text, &tokens, emphasis)
}

/// Computes changed byte ranges `(old_range, new_range)` between a paired deleted and added line
/// using UTF-8 character-safe common prefix/suffix trimming.
pub fn inline_diff_ranges(old: &str, new: &str) -> (Option<Range<usize>>, Option<Range<usize>>) {
    if old == new {
        return (None, None);
    }
    let old_chars: Vec<(usize, char)> = old.char_indices().collect();
    let new_chars: Vec<(usize, char)> = new.char_indices().collect();

    let mut prefix = 0usize;
    while prefix < old_chars.len()
        && prefix < new_chars.len()
        && old_chars[prefix].1 == new_chars[prefix].1
    {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < (old_chars.len() - prefix)
        && suffix < (new_chars.len() - prefix)
        && old_chars[old_chars.len() - 1 - suffix].1 == new_chars[new_chars.len() - 1 - suffix].1
    {
        suffix += 1;
    }

    // Avoid highlighting the entire line when almost nothing matches (reduces visual noise).
    let common = prefix + suffix;
    if common < 3 {
        return (None, None);
    }

    let old_range = if prefix + suffix < old_chars.len() {
        let start = old_chars[prefix].0;
        let end = if suffix == 0 {
            old.len()
        } else {
            old_chars[old_chars.len() - suffix].0
        };
        (start < end).then_some(start..end)
    } else {
        None
    };

    let new_range = if prefix + suffix < new_chars.len() {
        let start = new_chars[prefix].0;
        let end = if suffix == 0 {
            new.len()
        } else {
            new_chars[new_chars.len() - suffix].0
        };
        (start < end).then_some(start..end)
    } else {
        None
    };

    (old_range, new_range)
}

fn language_for_path(path: &str) -> Option<Language> {
    let ext = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some(tree_sitter_rust::LANGUAGE.into()),
        "ts" => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
        "tsx" => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
        "js" | "jsx" | "mjs" | "cjs" => Some(tree_sitter_javascript::LANGUAGE.into()),
        "py" | "pyi" => Some(tree_sitter_python::LANGUAGE.into()),
        "go" => Some(tree_sitter_go::LANGUAGE.into()),
        _ => None,
    }
}

fn classify_ts_node(node: Node<'_>, source: &str) -> TokenKind {
    let kind = node.kind();
    let parent_kind = node.parent().map(|p| p.kind()).unwrap_or("");

    if kind.contains("comment") {
        return TokenKind::Comment;
    }
    if kind.contains("string") || kind == "char_literal" || kind == "raw_string_literal" || kind == "escape_sequence" {
        return TokenKind::String;
    }
    if kind.contains("integer")
        || kind.contains("float")
        || kind.contains("number")
        || kind == "boolean_literal"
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
            | "method_definition"
            | "method_declaration"
            | "call_expression"
            | "macro_invocation"
    ) && matches!(kind, "identifier" | "field_identifier" | "property_identifier")
    {
        return TokenKind::Function;
    }

    if !node.is_named() {
        let text = node.utf8_text(source.as_bytes()).unwrap_or("");
        if text.chars().all(|c| c.is_ascii_alphabetic() || c == '_') && !text.is_empty() {
            return TokenKind::Keyword;
        }
        if matches!(
            text,
            "->" | "=>" | "::" | "==" | "!=" | "<=" | ">=" | "&&" | "||" | "=" | "+" | "-" | "*"
                | "/" | "?"
        ) {
            return TokenKind::Operator;
        }
    }

    if matches!(
        kind,
        "mutable_specifier"
            | "self"
            | "super"
            | "crate"
            | "visibility_modifier"
            | "this"
    ) {
        return TokenKind::Keyword;
    }

    TokenKind::Plain
}

fn collect_leaf_tokens(
    node: Node<'_>,
    source: &str,
    line_starts: &[usize],
    lines: &mut [Vec<(Range<usize>, TokenKind)>],
) {
    let kind_name = node.kind();
    let is_atomic = node.child_count() == 0
        || kind_name.contains("comment")
        || kind_name == "string_literal"
        || kind_name == "raw_string_literal"
        || kind_name == "string"
        || kind_name == "interpreted_string_literal";

    if is_atomic {
        let tok = classify_ts_node(node, source);
        if tok == TokenKind::Plain {
            return;
        }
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
        return;
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_leaf_tokens(child, source, line_starts, lines);
    }
}

fn highlight_single_line_fallback(path: &str, line: &str) -> Vec<(Range<usize>, TokenKind)> {
    lex_fallback_line(path, line)
}

fn lex_fallback_line(path: &str, line: &str) -> Vec<(Range<usize>, TokenKind)> {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if ext == "md" {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            return vec![(0..line.len(), TokenKind::Function)];
        }
        if trimmed.starts_with("```") {
            return vec![(0..line.len(), TokenKind::Comment)];
        }
    }

    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        // Line comments
        if (b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/')
            || (b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' && ext == "lua")
            || (b == b'#'
                && matches!(
                    ext.as_str(),
                    "py" | "toml" | "yaml" | "yml" | "sh" | "bash" | "zsh" | ""
                ))
        {
            out.push((i..bytes.len(), TokenKind::Comment));
            break;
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
        // Identifiers / keywords
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            if is_common_keyword(word) {
                out.push((start..i, TokenKind::Keyword));
            } else if word.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                out.push((start..i, TokenKind::Type));
            } else if i < bytes.len() && bytes[i] == b'(' {
                out.push((start..i, TokenKind::Function));
            }
            continue;
        }
        i += 1;
    }

    out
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
    for pair in cuts.windows(2) {
        let s = pair[0];
        let e = pair[1];
        if s >= e {
            continue;
        }
        let kind = tokens
            .iter()
            .find(|(r, _)| r.start <= s && e <= r.end)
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
    fn lua_fallback_highlights_keywords_and_comments() {
        let hl = FileHighlights::build("lua/rex_scope.lua", "local x = 1 -- note\n");
        let spans = hl.highlight_line(Some(1), "local x = 1 -- note", None, "lua/rex_scope.lua");
        assert!(spans.iter().any(|s| s.text == "local" && s.kind == TokenKind::Keyword));
        assert!(spans.iter().any(|s| s.text == "-- note" && s.kind == TokenKind::Comment));
    }
}
