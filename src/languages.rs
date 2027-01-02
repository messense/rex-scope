use std::path::Path;
use tree_sitter::Language;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LangKind {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Go,
    Markdown,
    Lua,
    C,
    Cpp,
    Cuda,
    Java,
    CSharp,
    Swift,
    Kotlin,
    Ruby,
    Php,
    Bash,
    Zig,
    Hcl,
    Toml,
    Yaml,
    Json,
}

pub(crate) fn detect_lang(path: &str) -> Option<LangKind> {
    use LangKind::*;
    let path = Path::new(path);
    match path.file_name()?.to_str()? {
        "Gemfile" | "Rakefile" | "Brewfile" => return Some(Ruby),
        ".bashrc" | ".bash_profile" | ".bash_logout" => return Some(Bash),
        _ => {}
    }
    let ext = path.extension()?.to_str()?;
    if matches!(ext, "C" | "H") {
        return Some(Cpp);
    }
    Some(match ext.to_ascii_lowercase().as_str() {
        "rs" => Rust,
        "ts" | "mts" | "cts" => TypeScript,
        "tsx" => Tsx,
        "js" | "jsx" | "mjs" | "cjs" => JavaScript,
        "py" | "pyi" => Python,
        "go" => Go,
        "md" | "markdown" => Markdown,
        "lua" => Lua,
        "c" | "h" => C,
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "ipp" | "tpp" | "cppm" => Cpp,
        "cu" | "cuh" => Cuda,
        "java" => Java,
        "cs" | "csx" => CSharp,
        "swift" => Swift,
        "kt" | "kts" => Kotlin,
        "rb" | "rake" | "gemspec" | "ru" => Ruby,
        "php" | "phtml" => Php,
        "sh" | "bash" | "zsh" => Bash,
        "zig" => Zig,
        "hcl" | "tf" | "tfvars" | "tofu" | "tofuvars" => Hcl,
        "toml" => Toml,
        "yaml" | "yml" => Yaml,
        "json" => Json,
        _ => return None,
    })
}

pub(crate) fn supports_symbols(path: &str) -> bool {
    detect_lang(path).is_some_and(|kind| kind == LangKind::Markdown || ts_language(kind).is_some())
}

pub(crate) fn ts_language(kind: LangKind) -> Option<Language> {
    use LangKind::*;
    Some(
        match kind {
            Rust => tree_sitter_rust::LANGUAGE,
            TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
            Tsx => tree_sitter_typescript::LANGUAGE_TSX,
            JavaScript => tree_sitter_javascript::LANGUAGE,
            Python => tree_sitter_python::LANGUAGE,
            Go => tree_sitter_go::LANGUAGE,
            Markdown => return None,
            #[cfg(not(feature = "extra-languages"))]
            _ => return None,
            #[cfg(feature = "extra-languages")]
            Lua => tree_sitter_lua::LANGUAGE,
            #[cfg(feature = "extra-languages")]
            C => tree_sitter_c::LANGUAGE,
            #[cfg(feature = "extra-languages")]
            Cpp => tree_sitter_cpp::LANGUAGE,
            #[cfg(feature = "extra-languages")]
            Cuda => tree_sitter_cuda::LANGUAGE,
            #[cfg(feature = "extra-languages")]
            Java => tree_sitter_java::LANGUAGE,
            #[cfg(feature = "extra-languages")]
            CSharp => tree_sitter_c_sharp::LANGUAGE,
            #[cfg(feature = "extra-languages")]
            Swift => tree_sitter_swift::LANGUAGE,
            #[cfg(feature = "extra-languages")]
            Kotlin => tree_sitter_kotlin_ng::LANGUAGE,
            #[cfg(feature = "extra-languages")]
            Ruby => tree_sitter_ruby::LANGUAGE,
            #[cfg(feature = "extra-languages")]
            Php => tree_sitter_php::LANGUAGE_PHP,
            #[cfg(feature = "extra-languages")]
            Bash => tree_sitter_bash::LANGUAGE,
            #[cfg(feature = "extra-languages")]
            Zig => tree_sitter_zig::LANGUAGE,
            #[cfg(feature = "extra-languages")]
            Hcl => tree_sitter_hcl::LANGUAGE,
            #[cfg(feature = "extra-languages")]
            Toml => tree_sitter_toml_ng::LANGUAGE,
            #[cfg(feature = "extra-languages")]
            Yaml => tree_sitter_yaml::LANGUAGE,
            #[cfg(feature = "extra-languages")]
            Json => tree_sitter_json::LANGUAGE,
        }
        .into(),
    )
}

pub(crate) fn fence_path(info: &str) -> String {
    let tag = info
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let ext = match tag.as_str() {
        "rust" => "rs",
        "typescript" => "ts",
        "javascript" => "js",
        "python" => "py",
        "golang" => "go",
        "c++" => "cpp",
        "cuda" => "cu",
        "csharp" | "c#" => "cs",
        "kotlin" => "kt",
        "ruby" => "rb",
        "shell" | "zsh" => "sh",
        "terraform" | "opentofu" => "hcl",
        other => other,
    };
    format!("snippet.{ext}")
}
