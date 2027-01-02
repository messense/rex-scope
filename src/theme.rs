use crate::highlight::TokenKind;
use crate::kitty::CellPixelSize;
use crate::protocol::{
    Rgb, blend, is_light_bg, parse_csi_16t_cell_size, parse_kitty_graphics_ok,
    parse_osc_color_reply,
};
use ratatui::style::{Color, Modifier, Style};
use std::env;
use std::io::IsTerminal;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeSource {
    TerminalOsc,
    RexPalette,
    AnsiFallback,
    NoColor,
}

/// Returns `true` when the `NO_COLOR` environment variable is set to a non-empty value.
pub fn no_color_requested() -> bool {
    is_no_color_env(env::var_os("NO_COLOR").as_deref())
}

fn is_no_color_env(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| !v.is_empty())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalPalette {
    pub fg: Option<Rgb>,
    pub bg: Option<Rgb>,
    pub ansi: [Option<Rgb>; 16],
    pub source: ThemeSource,
}

impl TerminalPalette {
    pub fn has_colors(&self) -> bool {
        self.fg.is_some() || self.bg.is_some() || self.ansi.iter().any(Option::is_some)
    }
}

/// Extracts OSC 10 (foreground), OSC 11 (background), and OSC 4 (`0..16` ANSI palette)
/// sequences terminated by ST (`ESC \`) or BEL (`0x07`).
///
/// Works on both direct PTY OSC query replies and Rex's `com.superlogical.terminal.format`
/// (`extra_palette: true`) VT output (which emits `\x1b]4;0;rgb:...\x1b\\` through `255`).
pub fn parse_osc_palette_stream(raw: &str) -> TerminalPalette {
    let mut fg = None;
    let mut bg = None;
    let mut ansi = [None; 16];

    let mut rest = raw;
    while let Some(start) = rest.find("\x1b]") {
        let after_intro = &rest[start + 2..];
        let Some((payload, consumed)) = split_osc_payload(after_intro) else {
            break;
        };
        rest = &after_intro[consumed..];

        let Some((code, body)) = payload.split_once(';') else {
            continue;
        };

        match code {
            "10" => {
                if let Some(first) = body.split(';').next()
                    && let Some(rgb) = parse_osc_color_reply(first)
                {
                    fg = Some(rgb);
                }
            }
            "11" => {
                if let Some(first) = body.split(';').next()
                    && let Some(rgb) = parse_osc_color_reply(first)
                {
                    bg = Some(rgb);
                }
            }
            "4" => {
                let mut parts = body.split(';');
                while let (Some(idx_str), Some(spec)) = (parts.next(), parts.next()) {
                    if let Ok(idx) = idx_str.parse::<usize>()
                        && idx < 16
                        && let Some(rgb) = parse_osc_color_reply(spec)
                    {
                        ansi[idx] = Some(rgb);
                    }
                }
            }
            _ => {}
        }
    }

    let source = if fg.is_some() || bg.is_some() {
        ThemeSource::TerminalOsc
    } else if ansi.iter().any(Option::is_some) {
        ThemeSource::RexPalette
    } else {
        ThemeSource::AnsiFallback
    };

    TerminalPalette {
        fg,
        bg,
        ansi,
        source,
    }
}

fn split_osc_payload(after_intro: &str) -> Option<(&str, usize)> {
    let st_pos = after_intro.find("\x1b\\");
    let bel_pos = after_intro.find('\x07');
    let next_osc = after_intro.find("\x1b]");

    let (term_pos, term_len) = match (st_pos, bel_pos) {
        (Some(s), Some(b)) if s < b => (s, 2),
        (Some(_), Some(b)) => (b, 1),
        (Some(s), None) => (s, 2),
        (None, Some(b)) => (b, 1),
        (None, None) => return None,
    };

    // If a malformed sequence lacks its terminator before the next OSC introducer, skip it.
    if let Some(next) = next_osc
        && next < term_pos
    {
        return Some(("", next));
    }

    Some((&after_intro[..term_pos], term_pos + term_len))
}

/// Inspects the `COLORFGBG` environment variable (`fg;bg` or `fg;extra;bg`) to infer
/// whether the terminal background is light (`Some(true)`) or dark (`Some(false)`).
pub fn detect_colorfgbg_light() -> Option<bool> {
    let raw = env::var("COLORFGBG").ok()?;
    parse_colorfgbg_light(&raw)
}

fn parse_colorfgbg_light(raw: &str) -> Option<bool> {
    let bg_token = raw.trim().rsplit(';').next()?.trim();
    let idx: u8 = bg_token.parse().ok()?;
    match idx {
        0..=6 | 8 => Some(false),
        7 | 9..=15 => Some(true),
        _ => None,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupCapabilities {
    pub palette: Option<TerminalPalette>,
    pub kitty_graphics: bool,
    pub csi16t_cell_px: Option<CellPixelSize>,
}

/// Parses OSC palette, Kitty Graphics query OK, and `CSI 16 t` cell-size replies from
/// a combined startup probe response stream.
pub fn parse_startup_capabilities(raw: &str, no_color: bool) -> StartupCapabilities {
    let mut palette = parse_osc_palette_stream(raw);
    let palette = if palette.has_colors() {
        palette.source = ThemeSource::TerminalOsc;
        Some(palette)
    } else {
        None
    };

    let kitty_graphics = !no_color && parse_kitty_graphics_ok(raw);
    let csi16t_cell_px =
        parse_csi_16t_cell_size(raw).and_then(|(w, h)| CellPixelSize::new(w, h));

    StartupCapabilities {
        palette,
        kitty_graphics,
        csi16t_cell_px,
    }
}

/// Safe non-hanging PTY startup probe combining OSC 10/11/4 (`0..15`), Kitty Graphics
/// Protocol support query (`a=q,i=31`), and `CSI 16 t` cell pixel size ahead of a
/// DA1 (`ESC [ c`) sentinel so responsive terminals finish in a single round-trip.
///
/// Call ONLY when terminal raw mode is enabled and stdin/stdout are attached to a TTY.
/// Never leaves a background thread blocked on stdin/tty after returning.
pub fn probe_pty_capabilities(timeout: Duration) -> StartupCapabilities {
    if timeout.is_zero() || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return StartupCapabilities::default();
    }

    probe_pty_capabilities_platform(timeout, no_color_requested())
}

#[cfg(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    all(
        target_os = "linux",
        any(
            target_arch = "x86",
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "riscv64"
        )
    )
))]
fn probe_pty_capabilities_platform(timeout: Duration, no_color: bool) -> StartupCapabilities {
    use std::fs::OpenOptions;
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::fs::OpenOptionsExt;
    use std::thread;
    use std::time::Instant;

    #[cfg(target_os = "linux")]
    const O_NONBLOCK: i32 = 0x0800;
    #[cfg(not(target_os = "linux"))]
    const O_NONBLOCK: i32 = 0x0004;

    let Ok(mut tty) = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(O_NONBLOCK)
        .open("/dev/tty")
    else {
        return StartupCapabilities::default();
    };

    let mut query = String::with_capacity(320);
    query.push_str("\x1b]10;?\x1b\\\x1b]11;?\x1b\\");
    for idx in 0..16 {
        use std::fmt::Write as _;
        let _ = write!(query, "\x1b]4;{idx};?\x1b\\");
    }
    if !no_color {
        query.push_str("\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\");
    }
    query.push_str("\x1b[16t\x1b[c");

    if tty.write_all(query.as_bytes()).is_err() || tty.flush().is_err() {
        return StartupCapabilities::default();
    }

    let deadline = Instant::now() + timeout;
    let mut acc = Vec::with_capacity(1024);
    let mut buf = [0u8; 512];

    loop {
        match tty.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                acc.extend_from_slice(&buf[..n]);
                if has_da1_reply(&acc) {
                    break;
                }
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let wait = (deadline - now).min(Duration::from_millis(5));
                thread::sleep(wait);
            }
            Err(_) => break,
        }
    }

    if acc.is_empty() {
        return StartupCapabilities::default();
    }

    let raw = String::from_utf8_lossy(&acc);
    parse_startup_capabilities(&raw, no_color)
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    all(
        target_os = "linux",
        any(
            target_arch = "x86",
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "riscv64"
        )
    )
)))]
fn probe_pty_capabilities_platform(_timeout: Duration, _no_color: bool) -> StartupCapabilities {
    StartupCapabilities::default()
}

fn has_da1_reply(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == 0x1b && bytes[i + 1] == b'[' && bytes[i + 2] == b'?' {
            let mut j = i + 3;
            while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b';') {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'c' {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub source: ThemeSource,
    pub is_light: bool,
    pub canvas_bg: Color,
    pub surface_bg: Color,
    pub text: Color,
    pub text_dim: Color,
    pub text_muted: Color,
    pub border_active: Color,
    pub border_inactive: Color,
    pub accent: Color,
    pub accent_soft_bg: Color,
    pub selected_bg: Color,
    pub selected_fg: Color,
    pub selected_unfocused_bg: Color,
    pub added_fg: Color,
    pub added_bg: Color,
    pub added_word_bg: Color,
    pub deleted_fg: Color,
    pub deleted_bg: Color,
    pub deleted_word_bg: Color,
    pub changed_fg: Color,
    /// The reviewer's own words and controls. The agent's use `accent`.
    pub you_fg: Color,
    /// Text on a filled button in `accent` or `you_fg`.
    pub button_fg: Color,
    syn_keyword: Color,
    syn_type: Color,
    syn_function: Color,
    syn_string: Color,
    syn_number: Color,
    syn_attribute: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self::ansi_fallback()
    }
}

impl Theme {
    /// Derives a cohesive `Theme` from a parsed `TerminalPalette`.
    ///
    /// Falls back to [`Theme::ansi_fallback`] if `palette` carries no RGB entries.
    pub fn from_palette(palette: TerminalPalette) -> Self {
        Self::from_palette_with_hint(palette, None)
    }

    /// Derives a `Theme` from a `TerminalPalette` with an optional light/dark hint
    /// (for example from [`detect_colorfgbg_light`]) used when OSC 11 background is absent.
    pub fn from_palette_with_hint(palette: TerminalPalette, light_hint: Option<bool>) -> Self {
        if !palette.has_colors() {
            return Self::ansi_fallback_with_light(light_hint.unwrap_or(false));
        }

        let (is_light, bg, fg) = resolve_base_colors(&palette, light_hint);

        let fallback_red = if is_light {
            Rgb::new(0xb8, 0x32, 0x32)
        } else {
            Rgb::new(0xdd, 0x7a, 0x72)
        };
        let fallback_green = if is_light {
            Rgb::new(0x28, 0x7a, 0x4c)
        } else {
            Rgb::new(0x7c, 0xbf, 0xa0)
        };
        let fallback_yellow = if is_light {
            Rgb::new(0x9a, 0x67, 0x00)
        } else {
            Rgb::new(0xd2, 0xb0, 0x71)
        };
        let fallback_blue = if is_light {
            Rgb::new(0x1f, 0x5f, 0xa6)
        } else {
            Rgb::new(0x72, 0x9f, 0xc0)
        };
        let fallback_magenta = if is_light {
            Rgb::new(0x7b, 0x42, 0x9a)
        } else {
            Rgb::new(0xa6, 0x8f, 0xc0)
        };
        let fallback_cyan = if is_light {
            Rgb::new(0x1b, 0x7c, 0x74)
        } else {
            Rgb::new(0x66, 0xc2, 0xb5)
        };

        let red = palette.ansi[1].or(palette.ansi[9]).unwrap_or(fallback_red);
        let green = palette.ansi[2]
            .or(palette.ansi[10])
            .unwrap_or(fallback_green);
        let yellow = palette.ansi[3]
            .or(palette.ansi[11])
            .unwrap_or(fallback_yellow);
        let blue = palette.ansi[4].or(palette.ansi[12]).unwrap_or(fallback_blue);
        let magenta = palette.ansi[5]
            .or(palette.ansi[13])
            .unwrap_or(fallback_magenta);
        let cyan = palette.ansi[6].or(palette.ansi[14]).unwrap_or(fallback_cyan);

        let dim_rgb = if !is_light {
            palette.ansi[7]
                .filter(|c| color_distance(*c, bg) > 45.0)
                .unwrap_or_else(|| blend(bg, fg, 0.72))
        } else {
            blend(bg, fg, 0.68)
        };
        let muted_rgb = readable(
            palette.ansi[8]
            .filter(|c| color_distance(*c, bg) > 35.0 && color_distance(*c, fg) > 35.0)
            .unwrap_or_else(|| blend(bg, fg, 0.44)),
            bg,
            fg,
        );

        // Names and warnings are text, so they must stay readable in any palette.
        let accent_rgb = readable(cyan, bg, fg);
        let you_rgb = readable(magenta, bg, fg);
        let warn_rgb = readable(yellow, bg, fg);
        let number_rgb = blend(yellow, red, 0.45);

        let surface_alpha = if is_light { 0.05 } else { 0.06 };
        let border_inactive_alpha = if is_light { 0.22 } else { 0.20 };
        let accent_soft_alpha = if is_light { 0.14 } else { 0.16 };
        let selected_alpha = if is_light { 0.18 } else { 0.24 };
        let unfocused_alpha = if is_light { 0.08 } else { 0.10 };
        let added_bg_alpha = if is_light { 0.12 } else { 0.14 };
        let added_word_alpha = if is_light { 0.28 } else { 0.30 };
        let deleted_bg_alpha = if is_light { 0.12 } else { 0.15 };
        let deleted_word_alpha = if is_light { 0.28 } else { 0.32 };

        Self {
            source: palette.source,
            is_light,
            canvas_bg: Color::Reset,
            surface_bg: to_color(blend(bg, fg, surface_alpha)),
            text: to_color(fg),
            text_dim: to_color(dim_rgb),
            text_muted: to_color(muted_rgb),
            border_active: to_color(dim_rgb),
            border_inactive: to_color(blend(bg, fg, border_inactive_alpha)),
            accent: to_color(accent_rgb),
            accent_soft_bg: to_color(blend(bg, accent_rgb, accent_soft_alpha)),
            selected_bg: to_color(blend(bg, blue, selected_alpha)),
            selected_fg: to_color(fg),
            selected_unfocused_bg: to_color(blend(bg, fg, unfocused_alpha)),
            added_fg: to_color(green),
            added_bg: to_color(blend(bg, green, added_bg_alpha)),
            added_word_bg: to_color(blend(bg, green, added_word_alpha)),
            deleted_fg: to_color(red),
            deleted_bg: to_color(blend(bg, red, deleted_bg_alpha)),
            deleted_word_bg: to_color(blend(bg, red, deleted_word_alpha)),
            changed_fg: to_color(warn_rgb),
            you_fg: to_color(you_rgb),
            button_fg: to_color(
                [bg, fg]
                    .into_iter()
                    .max_by(|a, b| contrast(*a, accent_rgb).total_cmp(&contrast(*b, accent_rgb)))
                    .unwrap_or(bg),
            ),
            syn_keyword: to_color(magenta),
            syn_type: to_color(yellow),
            syn_function: to_color(blue),
            syn_string: to_color(green),
            syn_number: to_color(number_rgb),
            syn_attribute: to_color(cyan),
        }
    }

    /// Parses Rex's `com.superlogical.terminal.format` (`extra_palette: true`) VT output
    /// into a `Theme` sourced as [`ThemeSource::RexPalette`].
    pub fn from_rex_vt_palette(vt: &str, light_hint: Option<bool>) -> Option<Self> {
        let mut palette = parse_osc_palette_stream(vt);
        if !palette.has_colors() {
            return None;
        }
        palette.source = ThemeSource::RexPalette;
        Some(Self::from_palette_with_hint(palette, light_hint))
    }

    /// Monochrome theme respecting `NO_COLOR` with `Color::Reset` across all slots.
    pub fn no_color() -> Self {
        Self {
            source: ThemeSource::NoColor,
            is_light: false,
            canvas_bg: Color::Reset,
            surface_bg: Color::Reset,
            text: Color::Reset,
            text_dim: Color::Reset,
            text_muted: Color::Reset,
            border_active: Color::Reset,
            border_inactive: Color::Reset,
            accent: Color::Reset,
            accent_soft_bg: Color::Reset,
            selected_bg: Color::Reset,
            selected_fg: Color::Reset,
            selected_unfocused_bg: Color::Reset,
            added_fg: Color::Reset,
            added_bg: Color::Reset,
            added_word_bg: Color::Reset,
            deleted_fg: Color::Reset,
            deleted_bg: Color::Reset,
            deleted_word_bg: Color::Reset,
            changed_fg: Color::Reset,
            you_fg: Color::Reset,
            button_fg: Color::Reset,
            syn_keyword: Color::Reset,
            syn_type: Color::Reset,
            syn_function: Color::Reset,
            syn_string: Color::Reset,
            syn_number: Color::Reset,
            syn_attribute: Color::Reset,
        }
    }

    pub fn uses_no_color(&self) -> bool {
        self.source == ThemeSource::NoColor
    }

    /// Portable ANSI-16 fallback theme when neither Rex palette nor OSC colors are available.
    pub fn ansi_fallback() -> Self {
        Self::ansi_fallback_with_light(false)
    }

    pub fn ansi_fallback_with_light(is_light: bool) -> Self {
        if is_light {
            return Self {
                source: ThemeSource::AnsiFallback,
                is_light: true,
                canvas_bg: Color::Reset,
                surface_bg: Color::Reset,
                text: Color::Reset,
                text_dim: Color::DarkGray,
                text_muted: Color::DarkGray,
                border_active: Color::DarkGray,
                border_inactive: Color::Gray,
                accent: Color::Blue,
                accent_soft_bg: Color::Reset,
                selected_bg: Color::LightBlue,
                selected_fg: Color::Black,
                selected_unfocused_bg: Color::Gray,
                added_fg: Color::Green,
                added_bg: Color::Reset,
                added_word_bg: Color::Gray,
                deleted_fg: Color::Red,
                deleted_bg: Color::Reset,
                deleted_word_bg: Color::Gray,
                changed_fg: Color::Yellow,
                you_fg: Color::Magenta,
                button_fg: Color::White,
                syn_keyword: Color::Magenta,
                syn_type: Color::Yellow,
                syn_function: Color::Blue,
                syn_string: Color::Green,
                syn_number: Color::Red,
                syn_attribute: Color::Cyan,
            };
        }

        Self {
            source: ThemeSource::AnsiFallback,
            is_light: false,
            canvas_bg: Color::Reset,
            surface_bg: Color::Reset,
            text: Color::Reset,
            text_dim: Color::Gray,
            text_muted: Color::DarkGray,
            border_active: Color::Gray,
            border_inactive: Color::DarkGray,
            accent: Color::Cyan,
            accent_soft_bg: Color::Reset,
            selected_bg: Color::Blue,
            selected_fg: Color::White,
            selected_unfocused_bg: Color::DarkGray,
            added_fg: Color::Green,
            added_bg: Color::Reset,
            added_word_bg: Color::DarkGray,
            deleted_fg: Color::Red,
            deleted_bg: Color::Reset,
            deleted_word_bg: Color::DarkGray,
            changed_fg: Color::Yellow,
            you_fg: Color::Magenta,
            button_fg: Color::Black,
            syn_keyword: Color::Magenta,
            syn_type: Color::Yellow,
            syn_function: Color::Blue,
            syn_string: Color::Green,
            syn_number: Color::LightYellow,
            syn_attribute: Color::Cyan,
        }
    }

    /// Maps a Tree-sitter or fallback `TokenKind` to a cohesive syntax highlight `Style`
    /// derived from this theme's palette.
    pub fn token_style(&self, kind: TokenKind) -> Style {
        match kind {
            TokenKind::Plain => Style::default().fg(self.text),
            TokenKind::Keyword => Style::default()
                .fg(self.syn_keyword)
                .add_modifier(Modifier::BOLD),
            TokenKind::Type => Style::default().fg(self.syn_type),
            TokenKind::Function => Style::default().fg(self.syn_function),
            TokenKind::String => Style::default().fg(self.syn_string),
            TokenKind::Comment => Style::default()
                .fg(self.text_muted)
                .add_modifier(Modifier::ITALIC),
            TokenKind::Number => Style::default().fg(self.syn_number),
            TokenKind::Attribute => Style::default().fg(self.syn_attribute),
            TokenKind::Operator => Style::default().fg(self.text_dim),
        }
    }

    /// Human-readable label for status bars and diagnostics.
    pub fn label(&self) -> &'static str {
        match (self.source, self.is_light) {
            (ThemeSource::RexPalette, false) => "rex-palette (dark)",
            (ThemeSource::RexPalette, true) => "rex-palette (light)",
            (ThemeSource::TerminalOsc, false) => "osc-palette (dark)",
            (ThemeSource::TerminalOsc, true) => "osc-palette (light)",
            (ThemeSource::AnsiFallback, false) => "ansi-fallback",
            (ThemeSource::AnsiFallback, true) => "ansi-fallback (light)",
            (ThemeSource::NoColor, _) => "no-color",
        }
    }
}

fn resolve_base_colors(palette: &TerminalPalette, light_hint: Option<bool>) -> (bool, Rgb, Rgb) {
    const DEFAULT_DARK_BG: Rgb = Rgb::new(0x1f, 0x25, 0x27);
    const DEFAULT_DARK_FG: Rgb = Rgb::new(0xe5, 0xed, 0xed);
    const DEFAULT_LIGHT_BG: Rgb = Rgb::new(0xf7, 0xf8, 0xfa);
    const DEFAULT_LIGHT_FG: Rgb = Rgb::new(0x24, 0x29, 0x2f);

    if let Some(bg) = palette.bg {
        let light = is_light_bg(bg);
        let fg = palette
            .fg
            .or_else(|| pick_contrasting_fg(&palette.ansi, light))
            .unwrap_or(if light {
                DEFAULT_LIGHT_FG
            } else {
                DEFAULT_DARK_FG
            });
        return (light, bg, fg);
    }

    match light_hint {
        Some(true) => {
            // Light theme without explicit OSC 11:
            // Either ansi[0] is already a light background, or ansi[15]/ansi[7] is the light canvas
            // while ansi[0] is dark foreground text.
            let (bg, fg) = if let Some(c0) = palette.ansi[0]
                && is_light_bg(c0)
            {
                let fg = palette
                    .fg
                    .or_else(|| pick_darkest(&[palette.ansi[15], palette.ansi[7]]))
                    .unwrap_or(DEFAULT_LIGHT_FG);
                (c0, fg)
            } else {
                let bg = pick_lightest(&[palette.ansi[15], palette.ansi[7]])
                    .filter(|c| is_light_bg(*c))
                    .unwrap_or(DEFAULT_LIGHT_BG);
                let fg = palette
                    .fg
                    .or(palette.ansi[0])
                    .filter(|c| !is_light_bg(*c))
                    .unwrap_or(DEFAULT_LIGHT_FG);
                (bg, fg)
            };
            (true, bg, fg)
        }
        Some(false) => {
            let bg = palette
                .ansi[0]
                .filter(|c| !is_light_bg(*c))
                .unwrap_or(DEFAULT_DARK_BG);
            let fg = palette
                .fg
                .or(palette.ansi[15])
                .or(palette.ansi[7])
                .unwrap_or(DEFAULT_DARK_FG);
            (false, bg, fg)
        }
        None => {
            if let Some(c0) = palette.ansi[0] {
                let light = is_light_bg(c0);
                let fg = palette
                    .fg
                    .or_else(|| pick_contrasting_fg(&palette.ansi, light))
                    .unwrap_or(if light {
                        DEFAULT_LIGHT_FG
                    } else {
                        DEFAULT_DARK_FG
                    });
                (light, c0, fg)
            } else if let Some(fg) = palette.fg {
                let light = !is_light_bg(fg);
                let bg = if light {
                    DEFAULT_LIGHT_BG
                } else {
                    DEFAULT_DARK_BG
                };
                (light, bg, fg)
            } else {
                (false, DEFAULT_DARK_BG, DEFAULT_DARK_FG)
            }
        }
    }
}

fn pick_contrasting_fg(ansi: &[Option<Rgb>; 16], is_light: bool) -> Option<Rgb> {
    if is_light {
        pick_darkest(&[ansi[0], ansi[7], ansi[15]]).filter(|c| !is_light_bg(*c))
    } else {
        pick_lightest(&[ansi[15], ansi[7]]).filter(|c| is_light_bg(*c))
    }
}

fn pick_lightest(candidates: &[Option<Rgb>]) -> Option<Rgb> {
    candidates
        .iter()
        .copied()
        .flatten()
        .max_by(|a, b| luminance(*a).total_cmp(&luminance(*b)))
}

fn pick_darkest(candidates: &[Option<Rgb>]) -> Option<Rgb> {
    candidates
        .iter()
        .copied()
        .flatten()
        .min_by(|a, b| luminance(*a).total_cmp(&luminance(*b)))
}

fn luminance(c: Rgb) -> f32 {
    0.2126 * f32::from(c.r) + 0.7152 * f32::from(c.g) + 0.0722 * f32::from(c.b)
}

fn color_distance(a: Rgb, b: Rgb) -> f32 {
    let dr = f32::from(a.r) - f32::from(b.r);
    let dg = f32::from(a.g) - f32::from(b.g);
    let db = f32::from(a.b) - f32::from(b.b);
    (dr * dr + dg * dg + db * db).sqrt()
}

/// WCAG relative luminance, unlike the perceptual estimate in `luminance`.
fn relative_luminance(c: Rgb) -> f32 {
    let linear = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
}

fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (a, b) = (relative_luminance(a), relative_luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Moves `color` towards the foreground until text in it meets the WCAG AA contrast of 4.5.
fn readable(color: Rgb, bg: Rgb, fg: Rgb) -> Rgb {
    (0..=20u8)
        .map(|step| blend(color, fg, f32::from(step) / 20.0))
        .find(|c| contrast(*c, bg) >= 4.5)
        .unwrap_or(fg)
}

const fn to_color(rgb: Rgb) -> Color {
    Color::Rgb(rgb.r, rgb.g, rgb.b)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_REX_DARK_VT: &str = concat!(
        "\x1b]4;0;rgb:1f1f/2525/2727\x1b\\",
        "\x1b]4;1;rgb:dddd/7a7a/7272\x1b\\",
        "\x1b]4;2;rgb:7c7c/bfbf/a0a0\x1b\\",
        "\x1b]4;3;rgb:d2d2/b0b0/7171\x1b\\",
        "\x1b]4;4;rgb:7272/9f9f/c0c0\x1b\\",
        "\x1b]4;5;rgb:a6a6/8f8f/c0c0\x1b\\",
        "\x1b]4;6;rgb:6666/c2c2/b5b5\x1b\\",
        "\x1b]4;7;rgb:a9a9/b7b7/b7b7\x1b\\",
        "\x1b]4;8;rgb:5757/6464/6666\x1b\\",
        "\x1b]4;15;rgb:e5e5/eded/eded\x1b\\",
        "\x1b]4;16;rgb:0000/0000/0000\x1b\\",
        "\x1b]4;255;rgb:eeee/eeee/eeee\x1b\\",
        "prompt$ echo hi\r\n"
    );

    #[test]
    fn parse_osc_palette_stream_parses_rex_extra_palette_vt() {
        let pal = parse_osc_palette_stream(SAMPLE_REX_DARK_VT);
        assert_eq!(pal.source, ThemeSource::RexPalette);
        assert_eq!(pal.fg, None);
        assert_eq!(pal.bg, None);
        assert_eq!(pal.ansi[0], Some(Rgb::new(0x1f, 0x25, 0x27)));
        assert_eq!(pal.ansi[1], Some(Rgb::new(0xdd, 0x7a, 0x72)));
        assert_eq!(pal.ansi[2], Some(Rgb::new(0x7c, 0xbf, 0xa0)));
        assert_eq!(pal.ansi[3], Some(Rgb::new(0xd2, 0xb0, 0x71)));
        assert_eq!(pal.ansi[4], Some(Rgb::new(0x72, 0x9f, 0xc0)));
        assert_eq!(pal.ansi[5], Some(Rgb::new(0xa6, 0x8f, 0xc0)));
        assert_eq!(pal.ansi[6], Some(Rgb::new(0x66, 0xc2, 0xb5)));
        assert_eq!(pal.ansi[7], Some(Rgb::new(0xa9, 0xb7, 0xb7)));
        assert_eq!(pal.ansi[8], Some(Rgb::new(0x57, 0x64, 0x66)));
        assert_eq!(pal.ansi[15], Some(Rgb::new(0xe5, 0xed, 0xed)));
    }

    #[test]
    fn parse_osc_palette_stream_handles_bel_st_and_chained_osc4() {
        let raw = concat!(
            "\x1b]10;rgb:e5e5/eded/eded\x07",
            "\x1b]11;rgb:1f1f/2525/2727\x1b\\",
            "\x1b]4;1;rgb:dd/7a/72;2;rgb:7c/bf/a0\x07",
            "\x1b[?62;22c"
        );
        let pal = parse_osc_palette_stream(raw);
        assert_eq!(pal.source, ThemeSource::TerminalOsc);
        assert_eq!(pal.fg, Some(Rgb::new(0xe5, 0xed, 0xed)));
        assert_eq!(pal.bg, Some(Rgb::new(0x1f, 0x25, 0x27)));
        assert_eq!(pal.ansi[1], Some(Rgb::new(0xdd, 0x7a, 0x72)));
        assert_eq!(pal.ansi[2], Some(Rgb::new(0x7c, 0xbf, 0xa0)));
    }

    #[test]
    fn from_rex_vt_palette_derives_dark_theme_matching_rex_colors() {
        let theme = Theme::from_rex_vt_palette(SAMPLE_REX_DARK_VT, None).expect("valid palette");
        assert_eq!(theme.source, ThemeSource::RexPalette);
        assert!(!theme.is_light);
        assert_eq!(theme.label(), "rex-palette (dark)");
        assert_eq!(theme.canvas_bg, Color::Reset);
        assert_eq!(theme.text, Color::Rgb(0xe5, 0xed, 0xed));
        assert_eq!(theme.text_dim, Color::Rgb(0xa9, 0xb7, 0xb7));
        // The palette's own muted gray has a contrast of 2.5, too low for comments and hints.
        let Color::Rgb(r, g, b) = theme.text_muted else {
            panic!("{:?}", theme.text_muted);
        };
        assert!(contrast(Rgb::new(r, g, b), Rgb::new(0x1f, 0x25, 0x27)) >= 4.5);
        assert!(r < 0xa9, "muted text must stay quieter than dim text");
        assert_eq!(theme.accent, Color::Rgb(0x66, 0xc2, 0xb5));
        assert_eq!(theme.added_fg, Color::Rgb(0x7c, 0xbf, 0xa0));
        assert_eq!(theme.deleted_fg, Color::Rgb(0xdd, 0x7a, 0x72));
        assert_eq!(theme.changed_fg, Color::Rgb(0xd2, 0xb0, 0x71));

        // Surface & diff backgrounds are blended true-color tints, distinct from pure reset.
        assert!(matches!(theme.surface_bg, Color::Rgb(_, _, _)));
        assert!(matches!(theme.added_bg, Color::Rgb(_, _, _)));
        assert!(matches!(theme.added_word_bg, Color::Rgb(_, _, _)));
        assert_ne!(theme.added_bg, theme.added_word_bg);
        assert_ne!(theme.deleted_bg, theme.deleted_word_bg);
    }

    #[test]
    fn light_theme_derivation_works_for_osc11_and_hinted_rex_palette() {
        // Case 1: Explicit light OSC 11 background.
        let osc_light = concat!(
            "\x1b]10;rgb:2424/2929/2f2f\x1b\\",
            "\x1b]11;rgb:fdfd/f6f6/e3e3\x1b\\",
            "\x1b]4;1;rgb:cc/33/33\x1b\\",
            "\x1b]4;2;rgb:22/86/3a\x1b\\",
            "\x1b]4;4;rgb:03/66/d6\x1b\\",
            "\x1b]4;6;rgb:1b/7c/74\x1b\\"
        );
        let theme = Theme::from_palette(parse_osc_palette_stream(osc_light));
        assert_eq!(theme.source, ThemeSource::TerminalOsc);
        assert!(theme.is_light);
        assert_eq!(theme.label(), "osc-palette (light)");
        assert_eq!(theme.canvas_bg, Color::Reset);
        assert_eq!(theme.text, Color::Rgb(0x24, 0x29, 0x2f));
        assert_eq!(theme.added_fg, Color::Rgb(0x22, 0x86, 0x3a));

        // Case 2: Rex extra_palette where ansi[0] is dark text and ansi[15] is light canvas, with light_hint = Some(true).
        let rex_light_vt = concat!(
            "\x1b]4;0;rgb:2e2e/3434/4040\x1b\\",
            "\x1b]4;1;rgb:bf/61/6a\x1b\\",
            "\x1b]4;2;rgb:2e/7d/32\x1b\\",
            "\x1b]4;6;rgb:00/79/6b\x1b\\",
            "\x1b]4;15;rgb:ec/ef/f4\x1b\\"
        );
        let theme2 = Theme::from_rex_vt_palette(rex_light_vt, Some(true)).expect("light palette");
        assert_eq!(theme2.source, ThemeSource::RexPalette);
        assert!(theme2.is_light);
        assert_eq!(theme2.label(), "rex-palette (light)");
        assert_eq!(theme2.text, Color::Rgb(0x2e, 0x34, 0x40));
        // Surface should be a very light tint near #eceff4.
        let Color::Rgb(r, g, b) = theme2.surface_bg else {
            panic!("expected RGB surface_bg");
        };
        assert!(is_light_bg(Rgb::new(r, g, b)));
    }

    #[test]
    fn ansi_fallback_and_empty_inputs_behave_cleanly() {
        assert!(Theme::from_rex_vt_palette("plain text without osc", None).is_none());

        let fallback = Theme::ansi_fallback();
        assert_eq!(fallback.source, ThemeSource::AnsiFallback);
        assert_eq!(fallback.label(), "ansi-fallback");
        assert_eq!(fallback.canvas_bg, Color::Reset);
        assert_eq!(fallback.surface_bg, Color::Reset);
        assert_eq!(fallback.added_fg, Color::Green);
        assert_eq!(fallback.deleted_fg, Color::Red);

        let empty_pal = parse_osc_palette_stream("");
        assert_eq!(empty_pal.source, ThemeSource::AnsiFallback);
        assert_eq!(Theme::from_palette(empty_pal), fallback);
    }

    #[test]
    fn token_style_maps_all_token_kinds_cohesively() {
        let theme = Theme::from_rex_vt_palette(SAMPLE_REX_DARK_VT, None).unwrap();

        let kw = theme.token_style(TokenKind::Keyword);
        assert_eq!(kw.fg, Some(Color::Rgb(0xa6, 0x8f, 0xc0)));
        assert!(kw.add_modifier.contains(Modifier::BOLD));

        let comment = theme.token_style(TokenKind::Comment);
        assert_eq!(comment.fg, Some(theme.text_muted));
        assert!(comment.add_modifier.contains(Modifier::ITALIC));

        assert_eq!(theme.token_style(TokenKind::Plain).fg, Some(theme.text));
        assert_eq!(theme.token_style(TokenKind::String).fg, Some(theme.added_fg));
        assert_eq!(theme.token_style(TokenKind::Type).fg, Some(theme.changed_fg));
        assert_eq!(
            theme.token_style(TokenKind::Function).fg,
            Some(Color::Rgb(0x72, 0x9f, 0xc0))
        );
        assert_eq!(theme.token_style(TokenKind::Attribute).fg, Some(theme.accent));
        assert_eq!(theme.token_style(TokenKind::Operator).fg, Some(theme.text_dim));
        assert!(matches!(
            theme.token_style(TokenKind::Number).fg,
            Some(Color::Rgb(_, _, _))
        ));
    }

    #[test]
    fn parse_colorfgbg_light_handles_standard_values() {
        assert_eq!(parse_colorfgbg_light("15;0"), Some(false));
        assert_eq!(parse_colorfgbg_light("7;0"), Some(false));
        assert_eq!(parse_colorfgbg_light("15;default;0"), Some(false));
        assert_eq!(parse_colorfgbg_light("0;15"), Some(true));
        assert_eq!(parse_colorfgbg_light("0;7"), Some(true));
        assert_eq!(parse_colorfgbg_light("default;default"), None);
        assert_eq!(parse_colorfgbg_light(""), None);
    }

    #[test]
    fn da1_reply_detection_recognizes_sentinel() {
        assert!(has_da1_reply(b"\x1b]11;rgb:00/00/00\x1b\\\x1b[?62;22c"));
        assert!(!has_da1_reply(b"\x1b]11;rgb:00/00/00\x1b\\"));
    }

    #[test]
    fn no_color_theme_resets_all_colors_and_detects_env_value() {
        use std::ffi::OsStr;

        assert!(!is_no_color_env(None));
        assert!(!is_no_color_env(Some(OsStr::new(""))));
        assert!(is_no_color_env(Some(OsStr::new("1"))));
        assert!(is_no_color_env(Some(OsStr::new("0"))));

        let theme = Theme::no_color();
        assert_eq!(theme.source, ThemeSource::NoColor);
        assert!(theme.uses_no_color());
        assert_eq!(theme.label(), "no-color");
        for color in [
            theme.canvas_bg,
            theme.surface_bg,
            theme.text,
            theme.text_dim,
            theme.text_muted,
            theme.border_active,
            theme.border_inactive,
            theme.accent,
            theme.accent_soft_bg,
            theme.selected_bg,
            theme.selected_fg,
            theme.selected_unfocused_bg,
            theme.added_fg,
            theme.added_bg,
            theme.added_word_bg,
            theme.deleted_fg,
            theme.deleted_bg,
            theme.deleted_word_bg,
            theme.changed_fg,
            theme.you_fg,
            theme.button_fg,
        ] {
            assert_eq!(color, Color::Reset);
        }
        for kind in [
            TokenKind::Plain,
            TokenKind::Keyword,
            TokenKind::Type,
            TokenKind::Function,
            TokenKind::String,
            TokenKind::Comment,
            TokenKind::Number,
            TokenKind::Attribute,
            TokenKind::Operator,
        ] {
            assert_eq!(theme.token_style(kind).fg, Some(Color::Reset));
        }
    }

    #[test]
    fn ansi_fallback_with_light_provides_legible_light_background_contrast() {
        let dark = Theme::ansi_fallback_with_light(false);
        let light = Theme::ansi_fallback_with_light(true);

        assert!(!dark.is_light);
        assert!(light.is_light);
        assert!(!light.uses_no_color());
        assert_eq!(light.label(), "ansi-fallback (light)");
        assert_eq!(light.selected_fg, Color::Black);
        assert_ne!(light.selected_fg, dark.selected_fg);
        assert_ne!(light.token_style(TokenKind::Number).fg, Some(Color::LightYellow));
        assert_eq!(light.text_dim, Color::DarkGray);
        assert_eq!(light.selected_unfocused_bg, Color::Gray);
    }

    #[test]
    fn parse_startup_capabilities_extracts_palette_kitty_and_csi16t_and_respects_no_color() {
        let sample = concat!(
            "\x1b]10;rgb:e5e5/eded/eded\x1b\\",
            "\x1b]11;rgb:1f1f/2525/2727\x1b\\",
            "\x1b]4;15;rgb:eaea/eaea/eaea\x1b\\",
            "\x1b_Gi=31;OK\x1b\\",
            "\x1b[6;16;8t",
            "\x1b[?62;22c"
        );

        let caps = parse_startup_capabilities(sample, false);
        assert!(caps.kitty_graphics);
        assert_eq!(caps.csi16t_cell_px, CellPixelSize::new(8, 16));
        let pal = caps.palette.expect("palette parsed");
        assert_eq!(pal.source, ThemeSource::TerminalOsc);
        assert_eq!(pal.fg, Some(Rgb::new(0xe5, 0xed, 0xed)));
        assert_eq!(pal.bg, Some(Rgb::new(0x1f, 0x25, 0x27)));

        let no_color_caps = parse_startup_capabilities(sample, true);
        assert!(!no_color_caps.kitty_graphics);
        assert_eq!(no_color_caps.csi16t_cell_px, CellPixelSize::new(8, 16));
    }
}
