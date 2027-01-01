use super::*;

pub(super) fn collect(
    lang: LangKind,
    node: Node<'_>,
    src: &[u8],
    parent: Option<&str>,
    depth: usize,
    out: &mut Vec<RawSymbol>,
) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        let (kind, key) = match (lang, child.kind()) {
            (LangKind::Toml, "table" | "table_array_element") => ("table", child.named_child(0)),
            (LangKind::Toml, "pair") => ("key", child.named_child(0)),
            (LangKind::Json, "pair") | (LangKind::Yaml, "block_mapping_pair" | "flow_pair") => {
                ("key", child.child_by_field_name("key"))
            }
            (
                _,
                "document" | "object" | "block_node" | "flow_node" | "block_mapping"
                | "flow_mapping",
            ) => {
                collect(lang, child, src, parent, depth, out);
                continue;
            }
            _ => continue,
        };
        let Some(key) = key else { continue };
        let raw = node_text(key, src);
        if raw.is_empty() || raw.contains('\n') {
            continue;
        }
        let name = if lang == LangKind::Json {
            raw.strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(raw)
        } else {
            raw
        };
        let id = qualified_id(parent, name);
        let start_line = child.start_position().row as u32 + 1;
        let end = child.end_position();
        let end_line = end.row as u32 + u32::from(end.column != 0);
        out.push(RawSymbol {
            id: id.clone(),
            kind: kind.to_owned(),
            signature: raw.chars().take(120).collect(),
            name: name.to_owned(),
            start_line,
            end_line: end_line.max(start_line),
            depth,
        });
        // Bound the size of qualified paths in deeply nested documents.
        if depth < 32
            && let Some(value) = child.child_by_field_name("value")
        {
            collect(lang, value, src, Some(&id), depth + 1, out);
        }
    }
}

#[cfg(all(test, feature = "extra-languages"))]
mod tests {
    use super::*;

    #[test]
    fn compact_json_keys_share_line_hashes_and_lockfiles_stay_muted() {
        let src = r#"{"a":1,"b":2}"#;
        let keys = extract_symbols("config.json", src, &[]);
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].span_hash, keys[1].span_hash);
        assert!(extract_symbols("web/package-lock.json", src, &[]).is_empty());
        assert!(extract_symbols("pnpm-lock.yaml", "version: 1", &[]).is_empty());
    }

    #[test]
    fn config_symbols_cover_their_own_lines() {
        for (path, text, expected) in [
            (
                "Cargo.toml",
                "[package]\nname = 'app'\n[[bin]]\nname = 'run'\n[[bin]]\nname = 'test'\n",
                vec![("package", 1, 2), ("bin", 3, 4), ("bin#2", 5, 6)],
            ),
            (
                "ci.yml",
                "jobs:\n  build:\n    steps:\n      - run: make\n  test: true\n",
                vec![
                    ("jobs", 1, 5),
                    ("jobs::build", 2, 4),
                    ("jobs::build::steps", 3, 4),
                    ("jobs::test", 5, 5),
                ],
            ),
            (
                "app.json",
                "{\n  \"app\": {\n    \"title\": \"你好\"\n  },\n  \"ids\": [1, 2]\n}",
                vec![("app", 2, 4), ("app::title", 3, 3), ("ids", 5, 5)],
            ),
        ] {
            let symbols = extract_symbols(path, text, &[]);
            let actual: Vec<_> = symbols
                .iter()
                .map(|s| (s.id.as_str(), s.start_line, s.end_line))
                .collect();
            assert_eq!(actual, expected, "{path}");
        }
    }
}
