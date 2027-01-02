//! Inline Mermaid diagram rendering via bundled Pele (`vendor/pele/pele.global.js`)
//! or a user-configured `[markdown] mermaid_command` external converter.

use crate::theme::Theme;
use anyhow::{Context, Result, bail};
use ratatui::style::Color;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::{ErrorKind, Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Maximum wall-clock time allowed for Mermaid-to-SVG rendering before killing the child process.
pub const MERMAID_TIMEOUT: Duration = Duration::from_secs(10);

#[cfg(feature = "svg-preview")]
const PELE_BUNDLE: &[u8] = include_bytes!("../vendor/pele/pele.global.js");

/// Hex color palette derived from the active [`Theme`] for substituting Pele CSS custom properties.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MermaidTheme {
    pub is_light: bool,
    pub bg: String,
    pub fg: String,
    pub muted: String,
    pub line: String,
    pub surface: String,
    pub surface_alt: String,
    pub border: String,
    pub accent: String,
}

impl MermaidTheme {
    /// Derives a crisp light or dark hex palette from the active TUI [`Theme`].
    pub fn from_theme(t: &Theme) -> Self {
        let is_light = t.is_light;
        let default_bg = if is_light { (0xff, 0xff, 0xff) } else { (0x1b, 0x1f, 0x23) };
        let default_fg = if is_light { (0x1f, 0x23, 0x28) } else { (0xe6, 0xed, 0xf3) };
        let default_muted = if is_light { (0x65, 0x6d, 0x76) } else { (0x8b, 0x94, 0x9e) };
        let default_surface = if is_light { (0xf3, 0xf5, 0xf7) } else { (0x24, 0x2a, 0x31) };
        let default_border = if is_light { (0x8c, 0x95, 0x9f) } else { (0x6e, 0x76, 0x81) };
        let default_accent = if is_light { (0x1b, 0x7c, 0x74) } else { (0x66, 0xc2, 0xb5) };

        let surface_rgb = color_to_rgb(t.surface_bg, is_light).unwrap_or(default_surface);
        let bg_rgb = color_to_rgb(t.canvas_bg, is_light).unwrap_or_else(|| {
            if color_to_rgb(t.surface_bg, is_light).is_some() {
                if is_light {
                    mix_rgb(surface_rgb, (0xff, 0xff, 0xff), 0.5)
                } else {
                    mix_rgb(surface_rgb, (0x0d, 0x11, 0x17), 0.35)
                }
            } else {
                default_bg
            }
        });
        let fg_rgb = color_to_rgb(t.text, is_light).unwrap_or(default_fg);
        let muted_rgb = color_to_rgb(t.text_muted, is_light).unwrap_or(default_muted);
        let border_rgb = color_to_rgb(t.border_active, is_light).unwrap_or(default_border);
        let accent_rgb = color_to_rgb(t.accent, is_light).unwrap_or(default_accent);
        let surface_alt_rgb = mix_rgb(surface_rgb, border_rgb, 0.18);

        Self {
            is_light,
            bg: format_hex(bg_rgb),
            fg: format_hex(fg_rgb),
            muted: format_hex(muted_rgb),
            line: format_hex(fg_rgb),
            surface: format_hex(surface_rgb),
            surface_alt: format_hex(surface_alt_rgb),
            border: format_hex(border_rgb),
            accent: format_hex(accent_rgb),
        }
    }

    pub fn cache_hash(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.hash(&mut h);
        h.finish()
    }

    fn resolve_var(&self, name: &str) -> Option<&str> {
        match name {
            "--pele-bg" | "--_bg" => Some(&self.bg),
            "--pele-fg" | "--_fg" => Some(&self.fg),
            "--pele-muted" | "--_m" => Some(&self.muted),
            "--pele-line" | "--_l" => Some(&self.line),
            "--pele-surface" | "--_s" => Some(&self.surface),
            "--pele-surface-alt" | "--_a" => Some(&self.surface_alt),
            "--pele-border" | "--_b" => Some(&self.border),
            "--pele-accent" | "--_c" => Some(&self.accent),
            "--pele-radius" | "--_r" => Some("4px"),
            "--pele-font-mono" | "--_fm" => Some("monospace"),
            "--pele-font" => Some("sans-serif"),
            "--pele-heading-weight" | "--_hw" => Some("bold"),
            _ => None,
        }
    }
}

fn format_hex((r, g, b): (u8, u8, u8)) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn mix_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let blend = |x: u8, y: u8| -> u8 {
        ((f32::from(x) * (1.0 - t) + f32::from(y) * t).round()).clamp(0.0, 255.0) as u8
    };
    (blend(a.0, b.0), blend(a.1, b.1), blend(a.2, b.2))
}

fn color_to_rgb(color: Color, is_light: bool) -> Option<(u8, u8, u8)> {
    match color {
        Color::Rgb(r, g, b) => Some((r, g, b)),
        Color::Black => Some((0x18, 0x18, 0x18)),
        Color::White => Some((0xf5, 0xf5, 0xf5)),
        Color::Gray => Some(if is_light { (0x90, 0x96, 0x9e) } else { (0xb0, 0xb8, 0xc0) }),
        Color::DarkGray => Some(if is_light { (0x58, 0x60, 0x69) } else { (0x6e, 0x76, 0x81) }),
        Color::Red | Color::LightRed => Some(if is_light { (0xb8, 0x32, 0x32) } else { (0xdd, 0x7a, 0x72) }),
        Color::Green | Color::LightGreen => Some(if is_light { (0x28, 0x7a, 0x4c) } else { (0x7c, 0xbf, 0xa0) }),
        Color::Yellow | Color::LightYellow => Some(if is_light { (0x9a, 0x67, 0x00) } else { (0xd2, 0xb0, 0x71) }),
        Color::Blue | Color::LightBlue => Some(if is_light { (0x1f, 0x5f, 0xa6) } else { (0x72, 0x9f, 0xc0) }),
        Color::Magenta | Color::LightMagenta => Some(if is_light { (0x7b, 0x42, 0x9a) } else { (0xa6, 0x8f, 0xc0) }),
        Color::Cyan | Color::LightCyan => Some(if is_light { (0x1b, 0x7c, 0x74) } else { (0x66, 0xc2, 0xb5) }),
        Color::Reset | Color::Indexed(_) => None,
    }
}

/// Replaces Pele CSS `var(--pele-*, ...)` and internal `var(--_*)` custom properties with concrete
/// hex values from `theme`, resolves `currentColor`, and adds a theme background `<rect>` so
/// `resvg` renders crisp diagrams on both light and dark terminals.
pub fn substitute_pele_css_vars(svg: &str, theme: &MermaidTheme) -> String {
    let mut current = svg.to_string();
    // Iterate up to 3 passes to expand nested var() references if any exist.
    for _ in 0..3 {
        let next = substitute_css_vars_once(&current, theme);
        if next == current {
            break;
        }
        current = next;
    }
    let current = current.replace("currentColor", &theme.fg);
    inject_background_rect(&current, &theme.bg)
}

fn substitute_css_vars_once(input: &str, theme: &MermaidTheme) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pos = 0;
    while let Some(rel) = input[pos..].find("var(") {
        let start = pos + rel;
        out.push_str(&input[pos..start]);
        let arg_start = start + 4;
        let Some(end_rel) = find_matching_paren(&input[arg_start..]) else {
            out.push_str(&input[start..]);
            return out;
        };
        let inner = &input[arg_start..arg_start + end_rel];
        let (var_name, fallback) = match inner.split_once(',') {
            Some((name, fb)) => (name.trim(), Some(fb.trim())),
            None => (inner.trim(), None),
        };
        if let Some(resolved) = theme.resolve_var(var_name) {
            out.push_str(resolved);
        } else if let Some(fb) = fallback {
            out.push_str(fb);
        } else {
            out.push_str(&input[start..=arg_start + end_rel]);
        }
        pos = arg_start + end_rel + 1;
    }
    out.push_str(&input[pos..]);
    out
}

fn find_matching_paren(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                if depth == 0 {
                    return Some(idx);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
}

fn inject_background_rect(svg: &str, bg_hex: &str) -> String {
    let lower = svg.to_ascii_lowercase();
    let Some(svg_start) = lower.find("<svg") else {
        return svg.to_string();
    };
    let Some(tag_end_rel) = svg[svg_start..].find('>') else {
        return svg.to_string();
    };
    let insert_at = svg_start + tag_end_rel + 1;
    let rect = format!(r#"<rect x="0" y="0" width="100%" height="100%" fill="{bg_hex}"/>"#);
    let mut out = String::with_capacity(svg.len() + rect.len());
    out.push_str(&svg[..insert_at]);
    out.push_str(&rect);
    out.push_str(&svg[insert_at..]);
    out
}

/// Runs a subprocess with `stdin_bytes` piped to stdin, capturing stdout/stderr on scoped threads
/// and enforcing `timeout` (killing the child if exceeded).
fn run_with_timeout(
    program: &str,
    args: &[&str],
    stdin_bytes: &[u8],
    timeout: Duration,
) -> std::result::Result<(bool, Vec<u8>, Vec<u8>), RunError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                RunError::NotFound(program.to_string())
            } else {
                RunError::Other(anyhow::anyhow!("failed to spawn `{program}`: {err}"))
            }
        })?;

    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();

    let (status_res, out_bytes, err_bytes) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            if let Some(mut s) = stdin.take() {
                let _ = s.write_all(stdin_bytes);
                let _ = s.flush();
            }
        });
        let out_reader = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut s) = stdout.take() {
                let _ = s.read_to_end(&mut buf);
            }
            buf
        });
        let err_reader = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut s) = stderr.take() {
                let _ = s.read_to_end(&mut buf);
            }
            buf
        });

        let deadline = Instant::now() + timeout;
        let status_res = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status.success()),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        break Err(RunError::Timeout(timeout));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(RunError::Other(anyhow::anyhow!(
                        "failed waiting on `{program}`: {err}"
                    )));
                }
            }
        };

        let _ = writer.join();
        let out_bytes = out_reader.join().unwrap_or_default();
        let err_bytes = err_reader.join().unwrap_or_default();
        (status_res, out_bytes, err_bytes)
    });

    let ok = status_res?;
    Ok((ok, out_bytes, err_bytes))
}

enum RunError {
    NotFound(String),
    Timeout(Duration),
    Other(anyhow::Error),
}

impl From<RunError> for anyhow::Error {
    fn from(err: RunError) -> Self {
        match err {
            RunError::NotFound(bin) => anyhow::anyhow!("runtime `{bin}` not found"),
            RunError::Timeout(d) => anyhow::anyhow!("mermaid renderer timed out after {}s", d.as_secs()),
            RunError::Other(e) => e,
        }
    }
}

/// Renders a Mermaid diagram source string to a theme-matched SVG document.
///
/// Uses `custom_command` when configured (Mermaid source on stdin, SVG on stdout, 10 s timeout);
/// otherwise runs bundled `vendor/pele/pele.global.js` via `bun` or `node` when the `svg-preview`
/// feature is enabled.
pub fn render_mermaid_to_svg(
    source: &str,
    theme: &MermaidTheme,
    custom_command: Option<&[String]>,
) -> Result<String> {
    render_mermaid_to_svg_with_timeout(source, theme, custom_command, MERMAID_TIMEOUT)
}

fn render_mermaid_to_svg_with_timeout(
    source: &str,
    theme: &MermaidTheme,
    custom_command: Option<&[String]>,
    timeout: Duration,
) -> Result<String> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        bail!("empty mermaid diagram");
    }

    if let Some(cmd) = custom_command
        && !cmd.is_empty()
    {
        let program = cmd[0].as_str();
        let args: Vec<&str> = cmd[1..].iter().map(String::as_str).collect();
        let (ok, stdout, stderr) = run_with_timeout(program, &args, trimmed.as_bytes(), timeout)?;
        if !ok {
            let err_msg = String::from_utf8_lossy(&stderr).trim().to_string();
            bail!("mermaid command `{program}` failed: {err_msg}");
        }
        let svg = String::from_utf8(stdout).context("mermaid command output was not valid UTF-8")?;
        if !svg.to_ascii_lowercase().contains("<svg") {
            bail!("mermaid command output did not contain an <svg> element");
        }
        return Ok(if svg.contains("--pele-") || svg.contains("var(--_") {
            substitute_pele_css_vars(&svg, theme)
        } else {
            svg
        });
    }

    #[cfg(feature = "svg-preview")]
    {
        let sources_json = serde_json::to_string(&[trimmed])
            .context("failed to serialize mermaid diagram source")?;
        let driver =
            b"\nconst __out = SOURCES.map((s) => pele.render(s).svg); process.stdout.write(JSON.stringify(__out));\n";
        let mut script = Vec::with_capacity(32 + sources_json.len() + PELE_BUNDLE.len() + driver.len());
        script.extend_from_slice(b"const SOURCES = ");
        script.extend_from_slice(sources_json.as_bytes());
        script.extend_from_slice(b";\n");
        script.extend_from_slice(PELE_BUNDLE);
        script.extend_from_slice(driver);

        let mut last_err: Option<anyhow::Error> = None;
        for runtime in ["bun", "node"] {
            match run_with_timeout(runtime, &["-"], &script, timeout) {
                Ok((true, stdout, _stderr)) => {
                    let parsed: Vec<String> = serde_json::from_slice(&stdout)
                        .context("failed to parse Pele JSON output")?;
                    let svg = parsed
                        .into_iter()
                        .next()
                        .filter(|s| s.to_ascii_lowercase().contains("<svg"))
                        .context("Pele produced empty SVG output")?;
                    return Ok(substitute_pele_css_vars(&svg, theme));
                }
                Ok((false, _stdout, stderr)) => {
                    let msg = String::from_utf8_lossy(&stderr).trim().to_string();
                    bail!("mermaid render failed ({runtime}): {msg}");
                }
                Err(RunError::NotFound(_)) => {
                    last_err = Some(anyhow::anyhow!("no JS runtime (bun or node) found"));
                    continue;
                }
                Err(err) => return Err(err.into()),
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no JS runtime (bun or node) available")))
    }

    #[cfg(not(feature = "svg-preview"))]
    {
        let _ = (theme, timeout);
        bail!("svg-preview feature is not enabled")
    }
}

/// Renders a Mermaid diagram source string to a rasterized PNG scaled within `target_max_px`.
pub fn render_mermaid_to_png(
    source: &str,
    theme: &MermaidTheme,
    target_max_px: (u32, u32),
    custom_command: Option<&[String]>,
) -> Result<crate::kitty::PreparedPng> {
    let svg = render_mermaid_to_svg(source, theme, custom_command)?;
    crate::kitty::rasterize_svg_to_png(svg.as_bytes(), target_max_px)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitute_pele_css_vars_replaces_all_pele_and_internal_vars_and_injects_bg() {
        let dark = MermaidTheme::from_theme(&Theme::ansi_fallback_with_light(false));
        let light = MermaidTheme::from_theme(&Theme::ansi_fallback_with_light(true));
        assert!(!dark.is_light);
        assert!(light.is_light);
        assert_ne!(dark.bg, light.bg);
        assert_ne!(dark.fg, light.fg);

        let sample = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50" style="--_bg:var(--pele-bg,#fff);--_fg:var(--pele-fg,#1f1f1f);--_l:var(--pele-line,#1f1f1f);--_s:var(--pele-surface,#f3f3f3);--_b:var(--pele-border,#8a8a8a);--_m:var(--pele-muted,#6e6e6e);--_a:var(--pele-surface-alt,#e6e6e6)" fill="var(--_fg)"><rect fill="var(--_s)" stroke="var(--_b)" stroke-width="1"/><path stroke="var(--_l)" fill="currentColor"/><text fill="var(--pele-unknown,#123456)">Hi</text></svg>"#;

        let resolved = substitute_pele_css_vars(sample, &dark);
        assert!(!resolved.contains("var(--pele-"), "unsubstituted pele var: {resolved}");
        assert!(!resolved.contains("var(--_"), "unsubstituted internal var: {resolved}");
        assert!(!resolved.contains("currentColor"), "unsubstituted currentColor: {resolved}");
        assert!(resolved.contains(&dark.bg), "{resolved}");
        assert!(resolved.contains(&dark.fg), "{resolved}");
        assert!(resolved.contains(&dark.surface), "{resolved}");
        assert!(resolved.contains(&dark.border), "{resolved}");
        assert!(resolved.contains("#123456"), "fallback var should resolve: {resolved}");
        assert!(
            resolved.contains(&format!(
                r#"<rect x="0" y="0" width="100%" height="100%" fill="{}"/>"#,
                dark.bg
            )),
            "missing background rect: {resolved}"
        );
    }

    #[test]
    fn custom_mermaid_command_runs_and_enforces_timeout() {
        let theme = MermaidTheme::from_theme(&Theme::ansi_fallback());
        let ok_cmd = vec![
            "sh".to_string(),
            "-c".to_string(),
            r#"cat >/dev/null; printf '<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40"><rect width="80" height="40" fill="var(--pele-surface,#eee)"/></svg>'"#.to_string(),
        ];
        let svg = render_mermaid_to_svg("flowchart LR\nA-->B", &theme, Some(&ok_cmd)).unwrap();
        assert!(svg.contains("<svg"), "{svg}");
        assert!(svg.contains(&theme.surface), "{svg}");

        let slow_cmd = vec!["sh".to_string(), "-c".to_string(), "sleep 5".to_string()];
        let err = render_mermaid_to_svg_with_timeout(
            "flowchart LR\nA-->B",
            &theme,
            Some(&slow_cmd),
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
    }

    #[cfg(feature = "svg-preview")]
    #[test]
    fn pele_renders_flowchart_and_rasterizes_with_resvg_when_js_runtime_available() {
        let has_runtime = ["bun", "node"].iter().any(|bin| {
            Command::new(bin)
                .arg("--version")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        });
        if !has_runtime {
            return;
        }
        let theme = MermaidTheme::from_theme(&Theme::ansi_fallback_with_light(false));
        let png = render_mermaid_to_png(
            "flowchart LR\n  A[Start] --> B[End]",
            &theme,
            (400, 200),
            None,
        )
        .expect("pele + resvg render");
        assert!(png.encoded_width > 0 && png.encoded_height > 0);
        assert_eq!(
            crate::kitty::probe_image_dimensions(&png.png_bytes),
            Some((png.encoded_width, png.encoded_height))
        );
    }
}
