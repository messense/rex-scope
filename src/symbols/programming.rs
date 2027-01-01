use super::*;

pub(super) fn collect(
    lang: LangKind,
    node: Node<'_>,
    src: &[u8],
    lines: &[&str],
    parent: Option<&str>,
    depth: usize,
    out: &mut Vec<RawSymbol>,
) {
    // In PHP's semicolon form the namespace owns subsequent siblings.
    let mut namespace = None;
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if lang == LangKind::Php && child.kind() == "namespace_definition" {
            namespace = None;
        }
        let parent = namespace.as_deref().or(parent);
        let depth = depth + usize::from(namespace.is_some());
        let Some((kind, name)) = declaration(lang, child, src) else {
            if matches!(
                child.kind(),
                "declaration_list"
                    | "field_declaration_list"
                    | "template_declaration"
                    | "linkage_specification"
                    | "preproc_if"
                    | "preproc_ifdef"
                    | "preproc_else"
                    | "preproc_elif"
                    | "class_body"
                    | "enum_class_body"
                    | "interface_body"
                    | "enum_body"
                    | "enum_body_declarations"
                    | "protocol_body"
                    | "body_statement"
                    | "declaration"
                    | "variable_declaration"
                    | "assignment_statement"
                    | "expression_list"
                    | "table_constructor"
                    | "compound_statement"
                    | "ERROR"
            ) {
                collect(lang, child, src, lines, parent, depth, out);
            }
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let id = qualified_id(parent, name);
        let start = if node.kind() == "template_declaration" {
            node
        } else {
            child
        };
        let start_line = start.start_position().row as u32 + 1;
        let mut end = child.end_position();
        if lang == LangKind::Php
            && kind == "namespace"
            && child.child_by_field_name("body").is_none()
        {
            namespace = Some(id.clone());
            let mut sibling = child.next_named_sibling();
            while let Some(next) = sibling {
                if next.kind() == "namespace_definition" {
                    break;
                }
                end = next.end_position();
                sibling = next.next_named_sibling();
            }
        }
        out.push(RawSymbol {
            id: id.clone(),
            kind: kind.to_string(),
            name: name.to_string(),
            signature: line_signature(lines, child.start_position().row as u32 + 1),
            start_line,
            end_line: (end.row as u32 + u32::from(end.column != 0)).max(start_line),
            depth,
        });
        if matches!(
            kind,
            "namespace"
                | "module"
                | "class"
                | "interface"
                | "record"
                | "trait"
                | "struct"
                | "union"
                | "enum"
                | "object"
                | "extension"
                | "actor"
                | "protocol"
        ) {
            let body = child.child_by_field_name("value").unwrap_or(child);
            collect(lang, body, src, lines, Some(&id), depth + 1, out);
        }
    }
}

fn declaration<'a>(
    lang: LangKind,
    node: Node<'a>,
    src: &'a [u8],
) -> Option<(&'a str, &'a str)> {
    use LangKind::*;
    let field = |name| node.child_by_field_name(name);
    let text = |n| node_text(n, src);
    let kind = match (lang, node.kind()) {
        (
            C | Cpp | Cuda,
            "function_definition" | "declaration" | "field_declaration" | "type_definition",
        ) => {
            let mut decl = field("declarator")?;
            let mut function = false;
            while let Some(inner) = decl.child_by_field_name("declarator") {
                function |= decl.kind() == "function_declarator";
                decl = inner;
            }
            let kind = if node.kind() == "type_definition" {
                "typedef"
            } else if function && decl.kind() != "parenthesized_declarator" {
                if decl.kind() == "field_identifier" {
                    "method"
                } else {
                    "function"
                }
            } else {
                return None;
            };
            return Some((kind, text(decl)));
        }
        (C | Cpp | Cuda, "preproc_def" | "preproc_function_def") => "macro",
        (
            C | Cpp | Cuda,
            "class_specifier" | "struct_specifier" | "union_specifier" | "enum_specifier",
        ) => {
            field("body")?;
            node.kind().strip_suffix("_specifier")?
        }
        (Cpp | Cuda, "alias_declaration") => "type",
        (Swift, "class_declaration") => field("declaration_kind")?.kind(),
        (Swift, "init_declaration") => return Some(("constructor", "init")),
        (Kotlin, "companion_object") => {
            return Some(("object", field("name").map(text).unwrap_or("Companion")));
        }
        (Kotlin, "property_declaration") => {
            let mut cursor = node.walk();
            let variable = node
                .named_children(&mut cursor)
                .find(|c| c.kind() == "variable_declaration")?;
            return Some(("property", text(variable.named_child(0)?)));
        }
        (Kotlin, "class_declaration")
            if node
                .children(&mut node.walk())
                .any(|c| c.kind() == "interface") =>
        {
            "interface"
        }
        (Lua, "assignment_statement") => {
            let value = node.named_child(1)?.child_by_field_name("value")?;
            if value.kind() != "function_definition" {
                return None;
            }
            return Some((
                "function",
                text(node.named_child(0)?.child_by_field_name("name")?),
            ));
        }
        (Lua, "field") if field("value")?.kind() == "function_definition" => "method",
        (Lua, "function_declaration") if field("name")?.kind() != "identifier" => "method",
        (Zig, "variable_declaration") => match field("value")?.kind() {
            "struct_declaration" => "struct",
            "union_declaration" => "union",
            "enum_declaration" => "enum",
            _ => return None,
        },
        (Zig, "test_declaration") => {
            let n = node.named_child(0)?;
            let name = if n.kind() == "block" {
                "test"
            } else {
                text(n).trim_matches('"')
            };
            return Some(("test", name));
        }
        (
            _,
            "namespace_definition" | "namespace_declaration" | "file_scoped_namespace_declaration",
        ) => "namespace",
        (_, "module") => "module",
        (_, "class" | "class_declaration") => "class",
        (_, "interface_declaration") => "interface",
        (_, "record_declaration") => "record",
        (_, "trait_declaration") => "trait",
        (_, "struct_declaration") => "struct",
        (_, "enum_declaration") => "enum",
        (_, "protocol_declaration") => "protocol",
        (_, "object_declaration") => "object",
        (_, "method" | "singleton_method" | "method_declaration") => "method",
        (_, "constructor_declaration" | "compact_constructor_declaration") => "constructor",
        (_, "property_declaration") => "property",
        (_, "function_definition" | "function_declaration" | "protocol_function_declaration") => {
            "function"
        }
        _ => return None,
    };
    Some((kind, text(field("name")?)))
}

#[cfg(all(test, feature = "extra-languages"))]
mod tests {
    use super::*;

    #[test]
    fn symbol_paths_and_scopes() {
        let cases: &[(&str, &str, &[&str])] = &[
            (
                "init.lua",
                "local function init() end\nfunction M:run() end\nM.stop = function() end",
                &["init", "M:run", "M.stop"],
            ),
            (
                "demo.c",
                "#define MAX 12\ntypedef int Count;\nstruct X { int n; };\nenum E { A };\nint *run(void) { return 0; }",
                &["MAX", "Count", "X", "E", "run"],
            ),
            (
                "demo.cpp",
                "namespace N {\ntemplate<typename T>\nclass Box { public: T get() { return x; } void set(T); };\n}",
                &["N", "N::Box", "N::Box::get", "N::Box::set"],
            ),
            (
                "demo.cu",
                "__global__ void add(int *x) { x[threadIdx.x]++; }\nvoid run(int *x) { add<<<1, 32>>>(x); }",
                &["add", "run"],
            ),
            (
                "demo.cuh",
                "namespace gpu { using Index = int; __device__ Index offset(); }",
                &["gpu", "gpu::Index", "gpu::offset"],
            ),
            (
                "Demo.java",
                "interface Api { void run(); } record Item(int age) {} class Foo { Foo() {} }",
                &["Api", "Api::run", "Item", "Foo", "Foo::Foo"],
            ),
            (
                "Demo.cs",
                "namespace Demo; record Item(int Age); class Foo { public int Age { get; set; } void Run() {} }",
                &[
                    "Demo",
                    "Demo::Item",
                    "Demo::Foo",
                    "Demo::Foo::Age",
                    "Demo::Foo::Run",
                ],
            ),
            (
                "demo.swift",
                "struct Item {}\nextension Item { func run() {} }\nprotocol Api { func send() }",
                &["Item", "Item#2", "Item::run", "Api", "Api::send"],
            ),
            (
                "demo.kt",
                "object A {\n val x = 1\n fun foo() {}\n}\nclass B {\n fun bar() {}\n}",
                &["A", "A::x", "A::foo", "B", "B::bar"],
            ),
            (
                "demo.rb",
                "module A\n class B\n def self.foo; end\n def bar; end\n end\nend",
                &["A", "A::B", "A::B::foo", "A::B::bar"],
            ),
            (
                "demo.php",
                "<?php namespace A; trait T { function f() {} } class Foo { public function bar() {} } namespace B; function baz() {}",
                &[
                    "A",
                    "A::T",
                    "A::T::f",
                    "A::Foo",
                    "A::Foo::bar",
                    "B",
                    "B::baz",
                ],
            ),
            (
                "demo.sh",
                "run() { echo foo; }\nfunction foo { :; }",
                &["run", "foo"],
            ),
            (
                "demo.zig",
                "const X = struct { pub fn run() void {} };\nconst Y = union(enum) { a: i32 };\ntest \"sample\" {}",
                &["X", "X::run", "Y", "sample"],
            ),
        ];
        for &(path, source, expected) in cases {
            let symbols = extract_symbols(path, source, &[]);
            assert_eq!(
                symbols.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
                expected,
                "{path}"
            );
            for symbol in symbols {
                assert_eq!(symbol.depth, symbol.id.matches("::").count(), "{path}");
            }
        }
    }

    #[test]
    fn macro_ends_before_next_line_and_template_includes_parameter_line() {
        let source = "#define VALUE 1\ntemplate<typename T>\nT get(T x) {\n return x;\n}\n";
        let symbols = extract_symbols("value.hpp", source, &[]);
        assert_eq!(symbols[1].signature, "T get(T x)");
        assert_eq!(
            symbols
                .iter()
                .map(|s| (s.name.as_str(), s.start_line, s.end_line))
                .collect::<Vec<_>>(),
            [("VALUE", 1, 1), ("get", 2, 5)]
        );
    }
}
