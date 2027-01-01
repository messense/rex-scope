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
            (LangKind::Hcl, "block" | "attribute") => (child.kind(), child.named_child(0)),
            (LangKind::Toml, "table" | "table_array_element") => ("table", child.named_child(0)),
            (LangKind::Toml, "pair") => ("key", child.named_child(0)),
            (LangKind::Json, "pair") | (LangKind::Yaml, "block_mapping_pair" | "flow_pair") => {
                ("key", child.child_by_field_name("key"))
            }
            (LangKind::Hcl, "body")
            | (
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
        let (kind, name, id, signature, value) = if kind == "block" {
            let mut labels = Vec::new();
            let mut signature = raw.to_owned();
            let mut body = None;
            let mut fields = child.walk();
            for field in child.named_children(&mut fields).skip(1) {
                match field.kind() {
                    "identifier" | "string_lit" => {
                        let label = node_text(field, src);
                        labels.push(label.trim_matches('"'));
                        signature.push(' ');
                        signature.push_str(label);
                    }
                    "body" => body = Some(field),
                    _ => {}
                }
            }
            if labels.is_empty() {
                (
                    "block",
                    raw.to_owned(),
                    qualified_id(parent, raw),
                    signature,
                    body,
                )
            } else {
                let name = labels.join(".");
                let id = qualified_id(parent, &format!("{raw}.{name}"));
                (raw, name, id, signature, body)
            }
        } else {
            let name = if lang == LangKind::Json {
                raw.strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(raw)
            } else {
                raw
            };
            (
                kind,
                name.to_owned(),
                qualified_id(parent, name),
                raw.chars().take(120).collect(),
                child.child_by_field_name("value"),
            )
        };
        let start_line = child.start_position().row as u32 + 1;
        let end = child.end_position();
        let end_line = end.row as u32 + u32::from(end.column != 0);
        out.push(RawSymbol {
            id: id.clone(),
            kind: kind.to_owned(),
            signature,
            name,
            start_line,
            end_line: end_line.max(start_line),
            depth,
        });
        // Bound the size of qualified paths in deeply nested documents.
        if depth < 32
            && let Some(value) = value
        {
            collect(lang, value, src, Some(&id), depth + 1, out);
        }
    }
}

#[cfg(all(test, feature = "extra-languages"))]
mod tests {
    use super::*;

    #[test]
    fn hcl_preserves_block_labels_and_nested_attribute_spans() {
        let src = r#"resource "aws_instance" "web" {
  lifecycle {
    prevent_destroy = true
  }
}
module "vpc" {}
variable "zone" {}
locals {
  settings = {
    enabled = true
  }
}
"#;
        let symbols = extract_symbols("main.tf", src, &[]);
        let actual: Vec<_> = symbols
            .iter()
            .map(|s| (s.id.as_str(), s.depth, s.start_line, s.end_line))
            .collect();
        assert_eq!(
            actual,
            [
                ("resource.aws_instance.web", 0, 1, 5),
                ("resource.aws_instance.web::lifecycle", 1, 2, 4),
                (
                    "resource.aws_instance.web::lifecycle::prevent_destroy",
                    2,
                    3,
                    3
                ),
                ("module.vpc", 0, 6, 6),
                ("variable.zone", 0, 7, 7),
                ("locals", 0, 8, 12),
                ("locals::settings", 1, 9, 11),
            ]
        );
        assert_eq!(symbols[0].kind, "resource");
        assert_eq!(symbols[0].name, "aws_instance.web");
        assert_eq!(symbols[0].signature, r#"resource "aws_instance" "web""#);
        assert_eq!(symbols[2].kind, "attribute");
        assert_eq!(symbols[2].signature, "prevent_destroy");
    }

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
