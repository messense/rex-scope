use anyhow::{Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};

/// Grace period keeping a replaced Kitty image ID alive before deleting it so the
/// replacement frame can commit without flickering.
pub const LINGER_WINDOW: Duration = Duration::from_millis(250);

/// Kitty Graphics Protocol virtual placeholder character (Private Use Area).
pub const PLACEHOLDER_CHAR: char = '\u{10EEEE}';

/// Maximum row or column index representable by Kitty's 297 combining diacritics.
pub const MAX_PLACEHOLDER_DIM: u16 = 297;

/// Maximum base64 payload bytes per Kitty graphics escape command chunk.
pub const MAX_BASE64_CHUNK_BYTES: usize = 4096;

/// Default maximum number of cached Kitty virtual image slots.
pub const DEFAULT_MAX_SLOTS: usize = 16;

/// Default maximum total cached PNG payload bytes across slots (32 MiB).
pub const DEFAULT_MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;

/// Maximum byte size for zero-reencode PNG pass-through when already within display bounds.
pub const PASSTHROUGH_PNG_MAX_BYTES: usize = 128 * 1024;

/// Official Kitty Graphics Protocol 297 row/column combining diacritics (`gen/rowcolumn-diacritics.txt`).
pub const DIACRITICS: [char; 297] = [
    '\u{0305}', '\u{030D}', '\u{030E}', '\u{0310}', '\u{0312}', '\u{033D}', '\u{033E}', '\u{033F}',
    '\u{0346}', '\u{034A}', '\u{034B}', '\u{034C}', '\u{0350}', '\u{0351}', '\u{0352}', '\u{0357}',
    '\u{035B}', '\u{0363}', '\u{0364}', '\u{0365}', '\u{0366}', '\u{0367}', '\u{0368}', '\u{0369}',
    '\u{036A}', '\u{036B}', '\u{036C}', '\u{036D}', '\u{036E}', '\u{036F}', '\u{0483}', '\u{0484}',
    '\u{0485}', '\u{0486}', '\u{0487}', '\u{0592}', '\u{0593}', '\u{0594}', '\u{0595}', '\u{0597}',
    '\u{0598}', '\u{0599}', '\u{059C}', '\u{059D}', '\u{059E}', '\u{059F}', '\u{05A0}', '\u{05A1}',
    '\u{05A8}', '\u{05A9}', '\u{05AB}', '\u{05AC}', '\u{05AF}', '\u{05C4}', '\u{0610}', '\u{0611}',
    '\u{0612}', '\u{0613}', '\u{0614}', '\u{0615}', '\u{0616}', '\u{0617}', '\u{0657}', '\u{0658}',
    '\u{0659}', '\u{065A}', '\u{065B}', '\u{065D}', '\u{065E}', '\u{06D6}', '\u{06D7}', '\u{06D8}',
    '\u{06D9}', '\u{06DA}', '\u{06DB}', '\u{06DC}', '\u{06DF}', '\u{06E0}', '\u{06E1}', '\u{06E2}',
    '\u{06E4}', '\u{06E7}', '\u{06E8}', '\u{06EB}', '\u{06EC}', '\u{0730}', '\u{0732}', '\u{0733}',
    '\u{0735}', '\u{0736}', '\u{073A}', '\u{073D}', '\u{073F}', '\u{0740}', '\u{0741}', '\u{0743}',
    '\u{0745}', '\u{0747}', '\u{0749}', '\u{074A}', '\u{07EB}', '\u{07EC}', '\u{07ED}', '\u{07EE}',
    '\u{07EF}', '\u{07F0}', '\u{07F1}', '\u{07F3}', '\u{0816}', '\u{0817}', '\u{0818}', '\u{0819}',
    '\u{081B}', '\u{081C}', '\u{081D}', '\u{081E}', '\u{081F}', '\u{0820}', '\u{0821}', '\u{0822}',
    '\u{0823}', '\u{0825}', '\u{0826}', '\u{0827}', '\u{0829}', '\u{082A}', '\u{082B}', '\u{082C}',
    '\u{082D}', '\u{0951}', '\u{0953}', '\u{0954}', '\u{0F82}', '\u{0F83}', '\u{0F86}', '\u{0F87}',
    '\u{135D}', '\u{135E}', '\u{135F}', '\u{17DD}', '\u{193A}', '\u{1A17}', '\u{1A75}', '\u{1A76}',
    '\u{1A77}', '\u{1A78}', '\u{1A79}', '\u{1A7A}', '\u{1A7B}', '\u{1A7C}', '\u{1B6B}', '\u{1B6D}',
    '\u{1B6E}', '\u{1B6F}', '\u{1B70}', '\u{1B71}', '\u{1B72}', '\u{1B73}', '\u{1CD0}', '\u{1CD1}',
    '\u{1CD2}', '\u{1CDA}', '\u{1CDB}', '\u{1CE0}', '\u{1DC0}', '\u{1DC1}', '\u{1DC3}', '\u{1DC4}',
    '\u{1DC5}', '\u{1DC6}', '\u{1DC7}', '\u{1DC8}', '\u{1DC9}', '\u{1DCB}', '\u{1DCC}', '\u{1DD1}',
    '\u{1DD2}', '\u{1DD3}', '\u{1DD4}', '\u{1DD5}', '\u{1DD6}', '\u{1DD7}', '\u{1DD8}', '\u{1DD9}',
    '\u{1DDA}', '\u{1DDB}', '\u{1DDC}', '\u{1DDD}', '\u{1DDE}', '\u{1DDF}', '\u{1DE0}', '\u{1DE1}',
    '\u{1DE2}', '\u{1DE3}', '\u{1DE4}', '\u{1DE5}', '\u{1DE6}', '\u{1DFE}', '\u{20D0}', '\u{20D1}',
    '\u{20D4}', '\u{20D5}', '\u{20D6}', '\u{20D7}', '\u{20DB}', '\u{20DC}', '\u{20E1}', '\u{20E7}',
    '\u{20E9}', '\u{20F0}', '\u{2CEF}', '\u{2CF0}', '\u{2CF1}', '\u{2DE0}', '\u{2DE1}', '\u{2DE2}',
    '\u{2DE3}', '\u{2DE4}', '\u{2DE5}', '\u{2DE6}', '\u{2DE7}', '\u{2DE8}', '\u{2DE9}', '\u{2DEA}',
    '\u{2DEB}', '\u{2DEC}', '\u{2DED}', '\u{2DEE}', '\u{2DEF}', '\u{2DF0}', '\u{2DF1}', '\u{2DF2}',
    '\u{2DF3}', '\u{2DF4}', '\u{2DF5}', '\u{2DF6}', '\u{2DF7}', '\u{2DF8}', '\u{2DF9}', '\u{2DFA}',
    '\u{2DFB}', '\u{2DFC}', '\u{2DFD}', '\u{2DFE}', '\u{2DFF}', '\u{A66F}', '\u{A67C}', '\u{A67D}',
    '\u{A6F0}', '\u{A6F1}', '\u{A8E0}', '\u{A8E1}', '\u{A8E2}', '\u{A8E3}', '\u{A8E4}', '\u{A8E5}',
    '\u{A8E6}', '\u{A8E7}', '\u{A8E8}', '\u{A8E9}', '\u{A8EA}', '\u{A8EB}', '\u{A8EC}', '\u{A8ED}',
    '\u{A8EE}', '\u{A8EF}', '\u{A8F0}', '\u{A8F1}', '\u{AAB0}', '\u{AAB2}', '\u{AAB3}', '\u{AAB7}',
    '\u{AAB8}', '\u{AABE}', '\u{AABF}', '\u{AAC1}', '\u{FE20}', '\u{FE21}', '\u{FE22}', '\u{FE23}',
    '\u{FE24}', '\u{FE25}', '\u{FE26}', '\u{10A0F}', '\u{10A38}', '\u{1D185}', '\u{1D186}', '\u{1D187}',
    '\u{1D188}', '\u{1D189}', '\u{1D1AA}', '\u{1D1AB}', '\u{1D1AC}', '\u{1D1AD}', '\u{1D242}', '\u{1D243}',
    '\u{1D244}',
];

/// Terminal cell dimensions in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellPixelSize {
    pub width_px: u16,
    pub height_px: u16,
}

impl CellPixelSize {
    /// Conservative 1:2 default fallback (`8x16` px) when terminal pixel queries are unavailable.
    pub const DEFAULT: Self = Self {
        width_px: 8,
        height_px: 16,
    };

    /// Creates a validated non-zero cell pixel size.
    pub const fn new(width_px: u16, height_px: u16) -> Option<Self> {
        if width_px == 0 || height_px == 0 {
            None
        } else {
            Some(Self {
                width_px,
                height_px,
            })
        }
    }

    /// Computes cell pixel size from `TIOCGWINSZ` (`cols, rows, xpixel, ypixel`).
    pub const fn from_winsize(cols: u16, rows: u16, xpixel: u16, ypixel: u16) -> Option<Self> {
        if cols == 0 || rows == 0 || xpixel == 0 || ypixel == 0 {
            return None;
        }
        Self::new(xpixel / cols, ypixel / rows)
    }
}

impl Default for CellPixelSize {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Resolves terminal cell pixel size in priority order:
/// 1. `TIOCGWINSZ` (`(cols, rows, xpixel, ypixel)`) when pixel fields are non-zero,
/// 2. `CSI 16 t` startup probe result,
/// 3. Rex `block call size` `(cell_width_px, cell_height_px)`,
/// 4. `8x16` default fallback.
pub fn resolve_cell_pixel_size(
    tiocgwinsz: Option<(u16, u16, u16, u16)>,
    csi16t: Option<CellPixelSize>,
    rex_block_px: Option<(u16, u16)>,
) -> CellPixelSize {
    if let Some((cols, rows, xpixel, ypixel)) = tiocgwinsz
        && let Some(size) = CellPixelSize::from_winsize(cols, rows, xpixel, ypixel)
    {
        return size;
    }
    if let Some(size) = csi16t
        && let Some(valid) = CellPixelSize::new(size.width_px, size.height_px)
    {
        return valid;
    }
    if let Some((w, h)) = rex_block_px
        && let Some(valid) = CellPixelSize::new(w, h)
    {
        return valid;
    }
    CellPixelSize::DEFAULT
}

/// Queries live `TIOCGWINSZ` cell pixel dimensions through Crossterm.
pub fn query_tiocgwinsz_cell_px() -> Option<CellPixelSize> {
    let ws = crossterm::terminal::window_size().ok()?;
    CellPixelSize::from_winsize(ws.columns, ws.rows, ws.width, ws.height)
}

/// Computes aspect-correct `(cols, rows)` for an image of `(img_w, img_h)` pixels within
/// `(max_cols, max_rows)` terminal cells, never upscaling beyond native pixel size and
/// capped at Kitty's 297-diacritic grid limit.
pub fn fit_image_cells(
    img_w: u32,
    img_h: u32,
    max_cols: u16,
    max_rows: u16,
    cell_px: CellPixelSize,
) -> (u16, u16) {
    if img_w == 0 || img_h == 0 || max_cols == 0 || max_rows == 0 {
        return (0, 0);
    }

    let cell_w = u32::from(cell_px.width_px.max(1));
    let cell_h = u32::from(cell_px.height_px.max(1));
    let cap_cols = max_cols.min(MAX_PLACEHOLDER_DIM);
    let cap_rows = max_rows.min(MAX_PLACEHOLDER_DIM);

    let max_native_cols = img_w.div_ceil(cell_w).min(u32::from(cap_cols)).max(1) as u16;
    let max_native_rows = img_h.div_ceil(cell_h).min(u32::from(cap_rows)).max(1) as u16;

    let box_w_px = f64::from(cap_cols) * f64::from(cell_w);
    let box_h_px = f64::from(cap_rows) * f64::from(cell_h);
    let scale = (box_w_px / f64::from(img_w))
        .min(box_h_px / f64::from(img_h))
        .min(1.0);

    let target_w_px = f64::from(img_w) * scale;
    let target_h_px = f64::from(img_h) * scale;

    let cols = (target_w_px / f64::from(cell_w))
        .round()
        .clamp(1.0, f64::from(max_native_cols)) as u16;
    let rows = (target_h_px / f64::from(cell_h))
        .round()
        .clamp(1.0, f64::from(max_native_rows)) as u16;

    (cols, rows)
}

/// Supported image formats for binary diff and Markdown asset inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
    Ico,
    Svg,
}

impl ImageFormat {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::Webp => "WebP",
            Self::Bmp => "BMP",
            Self::Ico => "ICO",
            Self::Svg => "SVG",
        }
    }

    pub const fn is_raster(self) -> bool {
        !matches!(self, Self::Svg)
    }

    pub fn from_extension(path: &str) -> Option<Self> {
        let ext = Path::new(path)
            .extension()
            .and_then(|e| e.to_str())?
            .to_ascii_lowercase();
        match ext.as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "gif" => Some(Self::Gif),
            "webp" => Some(Self::Webp),
            "bmp" => Some(Self::Bmp),
            "ico" => Some(Self::Ico),
            "svg" => Some(Self::Svg),
            _ => None,
        }
    }

    pub fn from_magic_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
            return Some(Self::Png);
        }
        if bytes.len() >= 3 && bytes[..3] == [0xFF, 0xD8, 0xFF] {
            return Some(Self::Jpeg);
        }
        if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
            return Some(Self::Gif);
        }
        if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            return Some(Self::Webp);
        }
        if bytes.len() >= 2 && &bytes[..2] == b"BM" {
            return Some(Self::Bmp);
        }
        if bytes.len() >= 4 && bytes[..4] == [0x00, 0x00, 0x01, 0x00] {
            return Some(Self::Ico);
        }
        if looks_like_svg(bytes) {
            return Some(Self::Svg);
        }
        None
    }
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let prefix_len = bytes.len().min(1024);
    let Ok(text) = std::str::from_utf8(&bytes[..prefix_len]) else {
        return false;
    };
    let trimmed = text.trim_start_matches('\u{FEFF}').trim_start();
    if trimmed.len() < 4 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("<svg")
        || ((lower.starts_with("<?xml") || lower.starts_with("<!doctype"))
            && lower.contains("<svg"))
}

/// Detects image format from magic bytes first, falling back to path extension.
pub fn detect_image_format(path: &str, bytes: &[u8]) -> Option<ImageFormat> {
    if !bytes.is_empty()
        && let Some(fmt) = ImageFormat::from_magic_bytes(bytes)
    {
        return Some(fmt);
    }
    ImageFormat::from_extension(path)
}

/// Formats a byte count into a compact human-readable unit (`B`, `KiB`, or `MiB`).
pub fn format_byte_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Formats a signed byte-size delta between `old_len` and `new_len` (for example `+2.8 KiB`).
pub fn format_byte_delta(old_len: usize, new_len: usize) -> String {
    let delta = new_len as i128 - old_len as i128;
    if delta == 0 {
        "±0 B".to_string()
    } else if delta > 0 {
        format!("+{}", format_byte_size(delta as usize))
    } else {
        format!("-{}", format_byte_size(delta.unsigned_abs() as usize))
    }
}

/// Formats an integer pixel count with thousands commas (for example `1,240`).
pub fn format_pixel_count(n: u64) -> String {
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Formats optional pixel dimensions as `W×H` or `unknown px`.
pub fn format_dimensions(dims: Option<(u32, u32)>) -> String {
    match dims {
        Some((w, h)) => format!("{w}×{h}"),
        None => "unknown px".to_string(),
    }
}

/// Lightweight pure-Rust header dimension parser supporting PNG, GIF, WebP, BMP, ICO, JPEG,
/// and SVG without requiring the optional `image` crate.
pub fn probe_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    match ImageFormat::from_magic_bytes(bytes)? {
        ImageFormat::Png => probe_png_dimensions(bytes),
        ImageFormat::Gif => probe_gif_dimensions(bytes),
        ImageFormat::Webp => probe_webp_dimensions(bytes),
        ImageFormat::Bmp => probe_bmp_dimensions(bytes),
        ImageFormat::Ico => probe_ico_dimensions(bytes),
        ImageFormat::Jpeg => probe_jpeg_dimensions(bytes),
        ImageFormat::Svg => probe_svg_dimensions(bytes),
    }
}

/// Returns whether the optional `svg-preview` (`resvg`) Cargo feature is compiled in.
pub const fn svg_preview_compiled() -> bool {
    cfg!(feature = "svg-preview")
}

/// Extracts natural `(width, height)` pixel dimensions for an SVG document.
/// Tries the fast 4 KiB header parser first and only parses the full DOM when needed.
pub fn probe_svg_dimensions(svg_bytes: &[u8]) -> Option<(u32, u32)> {
    if let Some(dims) = probe_svg_dimensions_header(svg_bytes) {
        return Some(dims);
    }
    #[cfg(feature = "svg-preview")]
    {
        let opts = resvg::usvg::Options::default();
        if let Ok(tree) = resvg::usvg::Tree::from_data(svg_bytes, &opts) {
            let size = tree.size();
            let w = size.width().round().clamp(1.0, 16384.0) as u32;
            let h = size.height().round().clamp(1.0, 16384.0) as u32;
            return non_zero_dims(w, h);
        }
    }
    None
}

fn probe_svg_dimensions_header(svg_bytes: &[u8]) -> Option<(u32, u32)> {
    let prefix_len = svg_bytes.len().min(4096);
    let text = std::str::from_utf8(&svg_bytes[..prefix_len]).ok()?;
    let lower = text.to_ascii_lowercase();
    let svg_start = lower.find("<svg")?;
    let tag_end_rel = text[svg_start..].find('>')?;
    let tag = &text[svg_start..svg_start + tag_end_rel];

    let width = extract_svg_attr(tag, "width").and_then(parse_svg_length);
    let height = extract_svg_attr(tag, "height").and_then(parse_svg_length);
    if let (Some(w), Some(h)) = (width, height) {
        return non_zero_dims(w, h);
    }

    if let Some(vb) = extract_svg_attr(tag, "viewBox") {
        let nums: Vec<f64> = vb
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<f64>().ok())
            .collect();
        if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
            let w = nums[2].round().clamp(1.0, 16384.0) as u32;
            let h = nums[3].round().clamp(1.0, 16384.0) as u32;
            return non_zero_dims(w, h);
        }
    }
    None
}

fn extract_svg_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let lower = tag.to_ascii_lowercase();
    let needle = name.to_ascii_lowercase();
    let mut offset = 0;
    while let Some(pos) = lower[offset..].find(&needle) {
        let start = offset + pos;
        let prev_ok = start == 0
            || tag.as_bytes()[start - 1].is_ascii_whitespace()
            || tag.as_bytes()[start - 1] == b'<';
        let after = start + needle.len();
        if prev_ok && after < tag.len() {
            let rest = tag[after..].trim_start();
            if let Some(after_eq) = rest.strip_prefix('=') {
                let after_eq = after_eq.trim_start();
                let quote = after_eq.as_bytes().first().copied()?;
                if quote == b'"' || quote == b'\'' {
                    let content = &after_eq[1..];
                    if let Some(end) = content.find(quote as char) {
                        return Some(content[..end].trim());
                    }
                }
            }
        }
        offset = after;
    }
    None
}

fn parse_svg_length(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.ends_with('%') {
        return None;
    }
    let num_str = trimmed
        .strip_suffix("px")
        .unwrap_or(trimmed)
        .trim();
    let val: f64 = num_str.parse().ok()?;
    if val.is_finite() && val > 0.0 {
        Some(val.round().clamp(1.0, 16384.0) as u32)
    } else {
        None
    }
}

fn non_zero_dims(w: u32, h: u32) -> Option<(u32, u32)> {
    if w > 0 && h > 0 { Some((w, h)) } else { None }
}

fn probe_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    non_zero_dims(w, h)
}

fn probe_gif_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 10 {
        return None;
    }
    let w = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
    let h = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
    non_zero_dims(w, h)
}

fn probe_bmp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 22 {
        return None;
    }
    let dib_size = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
    if dib_size == 12 {
        let w = u32::from(u16::from_le_bytes([bytes[18], bytes[19]]));
        let h = u32::from(u16::from_le_bytes([bytes[20], bytes[21]]));
        return non_zero_dims(w, h);
    }
    if dib_size >= 40 && bytes.len() >= 26 {
        let w = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs();
        let h = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
        return non_zero_dims(w, h);
    }
    None
}

fn probe_ico_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 22 {
        return None;
    }
    let count = usize::from(u16::from_le_bytes([bytes[4], bytes[5]]));
    if count == 0 {
        return None;
    }
    let mut best: Option<(u32, u32)> = None;
    for i in 0..count {
        let offset = 6 + i * 16;
        if offset + 2 > bytes.len() {
            break;
        }
        let w = if bytes[offset] == 0 {
            256
        } else {
            u32::from(bytes[offset])
        };
        let h = if bytes[offset + 1] == 0 {
            256
        } else {
            u32::from(bytes[offset + 1])
        };
        let area = u64::from(w) * u64::from(h);
        if best.is_none_or(|(bw, bh)| area > u64::from(bw) * u64::from(bh)) {
            best = Some((w, h));
        }
    }
    best
}

fn probe_webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 25 {
        return None;
    }
    match &bytes[12..16] {
        b"VP8 " => {
            if bytes.len() < 30 || bytes[23..26] != [0x9D, 0x01, 0x2A] {
                return None;
            }
            let w = u32::from(u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF);
            let h = u32::from(u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF);
            non_zero_dims(w, h)
        }
        b"VP8L" => {
            if bytes.len() < 25 || bytes[20] != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            non_zero_dims(w, h)
        }
        b"VP8X" => {
            if bytes.len() < 30 {
                return None;
            }
            let w = 1
                + (u32::from(bytes[24])
                    | (u32::from(bytes[25]) << 8)
                    | (u32::from(bytes[26]) << 16));
            let h = 1
                + (u32::from(bytes[27])
                    | (u32::from(bytes[28]) << 8)
                    | (u32::from(bytes[29]) << 16));
            non_zero_dims(w, h)
        }
        _ => None,
    }
}

fn probe_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut pos = 2;
    while pos + 1 < bytes.len() {
        if bytes[pos] != 0xFF {
            pos += 1;
            continue;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;

        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if pos + 2 > bytes.len() {
            break;
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[pos], bytes[pos + 1]]));
        if seg_len < 2 || pos + seg_len > bytes.len() {
            break;
        }
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof && seg_len >= 7 {
            let h = u32::from(u16::from_be_bytes([bytes[pos + 3], bytes[pos + 4]]));
            let w = u32::from(u16::from_be_bytes([bytes[pos + 5], bytes[pos + 6]]));
            return non_zero_dims(w, h);
        }
        pos += seg_len;
    }
    None
}

/// 24-bit Kitty image slot ID (`1..=0x00FF_FFFF`), encoded in placeholder foreground RGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageSlotId(u32);

impl ImageSlotId {
    pub const MIN_ID: u32 = 1;
    pub const MAX_ID: u32 = 0x00FF_FFFF;

    pub const fn new(id: u32) -> Option<Self> {
        if id >= Self::MIN_ID && id <= Self::MAX_ID {
            Some(Self(id))
        } else {
            None
        }
    }

    pub const fn get(self) -> u32 {
        self.0
    }

    pub const fn fg_color(self) -> Color {
        Color::Rgb(
            ((self.0 >> 16) & 0xFF) as u8,
            ((self.0 >> 8) & 0xFF) as u8,
            (self.0 & 0xFF) as u8,
        )
    }
}

/// Generates Ratatui `Line` rows containing Kitty `U+10EEEE` Unicode placeholders with explicit
/// row and column diacritics on every cell so overlapping modals never shift remaining columns.
pub fn placeholder_lines(slot: ImageSlotId, cols: u16, rows: u16) -> Vec<Line<'static>> {
    let cols = usize::from(cols.min(MAX_PLACEHOLDER_DIM));
    let rows = usize::from(rows.min(MAX_PLACEHOLDER_DIM));
    let style = Style::default().fg(slot.fg_color());
    let mut lines = Vec::with_capacity(rows);

    for &row_diacritic in &DIACRITICS[..rows] {
        let mut row_str = String::with_capacity(cols * 8);
        for &col_diacritic in &DIACRITICS[..cols] {
            row_str.push(PLACEHOLDER_CHAR);
            row_str.push(row_diacritic);
            row_str.push(col_diacritic);
        }
        lines.push(Line::from(Span::styled(row_str, style)));
    }
    lines
}

/// Source pixel crop rectangle passed to Kitty `x,y,w,h` placement parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SourceCrop {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Interactive pan/zoom viewport over a rendered image (`zoom` in `1.0..=8.0`, normalized
/// `pan_x` / `pan_y` in `0.0..=1.0`, centered at `0.5, 0.5`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageViewport {
    pub zoom: f32,
    pub pan_x: f32,
    pub pan_y: f32,
}

impl Default for ImageViewport {
    fn default() -> Self {
        Self {
            zoom: Self::MIN_ZOOM,
            pan_x: 0.5,
            pan_y: 0.5,
        }
    }
}

impl ImageViewport {
    pub const MIN_ZOOM: f32 = 1.0;
    pub const MAX_ZOOM: f32 = 8.0;
    const ZOOM_STEPS: &'static [f32] = &[1.0, 1.25, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0];

    pub fn is_zoomed(self) -> bool {
        self.zoom > Self::MIN_ZOOM + 0.001
    }

    pub fn zoom_percent(self) -> u16 {
        (self.zoom * 100.0).round().clamp(100.0, 800.0) as u16
    }

    pub fn zoom_in(&mut self) -> bool {
        let next = Self::ZOOM_STEPS
            .iter()
            .copied()
            .find(|&step| step > self.zoom + 0.001)
            .unwrap_or(Self::MAX_ZOOM);
        if (next - self.zoom).abs() < 0.001 {
            return false;
        }
        self.zoom = next.clamp(Self::MIN_ZOOM, Self::MAX_ZOOM);
        true
    }

    pub fn zoom_out(&mut self) -> bool {
        let prev = Self::ZOOM_STEPS
            .iter()
            .rev()
            .copied()
            .find(|&step| step < self.zoom - 0.001)
            .unwrap_or(Self::MIN_ZOOM);
        if (prev - self.zoom).abs() < 0.001 {
            return false;
        }
        self.zoom = prev.clamp(Self::MIN_ZOOM, Self::MAX_ZOOM);
        if !self.is_zoomed() {
            self.pan_x = 0.5;
            self.pan_y = 0.5;
        }
        true
    }

    /// Adjusts normalized pan coordinates by `(dx, dy)` when zoomed. Returns `true` if changed.
    pub fn pan(&mut self, dx: f32, dy: f32) -> bool {
        if !self.is_zoomed() {
            return false;
        }
        let next_x = (self.pan_x + dx).clamp(0.0, 1.0);
        let next_y = (self.pan_y + dy).clamp(0.0, 1.0);
        let changed = (next_x - self.pan_x).abs() > 1e-4 || (next_y - self.pan_y).abs() > 1e-4;
        self.pan_x = next_x;
        self.pan_y = next_y;
        changed
    }

    /// Default pan step scaled so higher zoom levels move smoothly across the image.
    pub fn pan_step(self) -> f32 {
        (0.20 / (self.zoom - 1.0).max(0.5)).clamp(0.04, 0.25)
    }

    pub fn reset(&mut self) -> bool {
        let was = *self;
        *self = Self::default();
        was != *self
    }

    /// Computes pixel crop coordinates for an uploaded image of `(img_w, img_h)` pixels.
    pub fn source_crop(self, img_w: u32, img_h: u32) -> Option<SourceCrop> {
        if !self.is_zoomed() || img_w == 0 || img_h == 0 {
            return None;
        }
        let zoom = self.zoom.clamp(Self::MIN_ZOOM, Self::MAX_ZOOM);
        let w = (img_w as f32 / zoom).round().clamp(1.0, img_w as f32) as u32;
        let h = (img_h as f32 / zoom).round().clamp(1.0, img_h as f32) as u32;
        let max_x = img_w.saturating_sub(w);
        let max_y = img_h.saturating_sub(h);
        let x = ((max_x as f32) * self.pan_x.clamp(0.0, 1.0))
            .round()
            .min(max_x as f32) as u32;
        let y = ((max_y as f32) * self.pan_y.clamp(0.0, 1.0))
            .round()
            .min(max_y as f32) as u32;
        Some(SourceCrop { x, y, w, h })
    }
}

/// Raw uncompressed pixel layout for Kitty `f=24` (RGB) and `f=32` (RGBA) zlib-compressed frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RawPixelFormat {
    Rgb24 = 24,
    Rgba32 = 32,
}

impl RawPixelFormat {
    pub const fn code(self) -> u8 {
        self as u8
    }

    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgb24 => 3,
            Self::Rgba32 => 4,
        }
    }
}

/// Compresses raw RGB/RGBA pixel bytes with zlib (`o=z`) using fast compression for low-latency
/// raster and pixel-diff uploads.
#[cfg(feature = "kitty-images")]
pub fn compress_raw_pixels_zlib(raw_pixels: &[u8]) -> Result<Vec<u8>> {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(raw_pixels)?;
    Ok(encoder.finish()?)
}

#[cfg(not(feature = "kitty-images"))]
pub fn compress_raw_pixels_zlib(_raw_pixels: &[u8]) -> Result<Vec<u8>> {
    bail!("kitty-images Cargo feature is disabled; cannot zlib-compress raw pixels")
}

/// Encodes a PNG image into chunked in-band (`t=d`) Kitty Graphics Protocol virtual placement
/// escape sequences (`a=T,U=1,f=100,q=2`), with every base64 chunk `<= 4096` bytes.
pub fn encode_virtual_png_placement(
    slot: ImageSlotId,
    png_bytes: &[u8],
    cols: u16,
    rows: u16,
    out: &mut Vec<u8>,
) {
    encode_virtual_png_placement_cropped(slot, png_bytes, cols, rows, None, out);
}

/// Variant of [`encode_virtual_png_placement`] supporting an optional Kitty source crop rect.
pub fn encode_virtual_png_placement_cropped(
    slot: ImageSlotId,
    png_bytes: &[u8],
    cols: u16,
    rows: u16,
    crop: Option<SourceCrop>,
    out: &mut Vec<u8>,
) {
    let b64 = STANDARD.encode(png_bytes);
    let write_first = |out: &mut Vec<u8>, more: u8| {
        let _ = write!(
            out,
            "\x1b_Ga=T,U=1,t=d,f=100,i={},c={},r={}",
            slot.get(),
            cols,
            rows,
        );
        if let Some(c) = crop {
            let _ = write!(out, ",x={},y={},w={},h={}", c.x, c.y, c.w, c.h);
        }
        let _ = write!(out, ",q=2,m={more};");
    };
    if b64.is_empty() {
        write_first(out, 0);
        out.extend_from_slice(b"\x1b\\");
        return;
    }

    let chunks: Vec<&[u8]> = b64.as_bytes().chunks(MAX_BASE64_CHUNK_BYTES).collect();
    let total = chunks.len();
    for (idx, chunk) in chunks.into_iter().enumerate() {
        let more = u8::from(idx + 1 < total);
        if idx == 0 {
            write_first(out, more);
        } else {
            let _ = write!(out, "\x1b_Gm={more},q=2;");
        }
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
}

/// Encodes zlib-compressed raw RGB (`f=24`) or RGBA (`f=32`) pixel data (`o=z`) as a chunked
/// Kitty Graphics Protocol virtual placement.
#[allow(clippy::too_many_arguments)]
pub fn encode_virtual_raw_zlib_placement(
    slot: ImageSlotId,
    zlib_bytes: &[u8],
    width: u32,
    height: u32,
    format: RawPixelFormat,
    cols: u16,
    rows: u16,
    crop: Option<SourceCrop>,
    out: &mut Vec<u8>,
) {
    let b64 = STANDARD.encode(zlib_bytes);
    let write_first = |out: &mut Vec<u8>, more: u8| {
        let _ = write!(
            out,
            "\x1b_Ga=T,U=1,t=d,f={},o=z,s={},v={},i={},c={},r={}",
            format.code(),
            width,
            height,
            slot.get(),
            cols,
            rows,
        );
        if let Some(c) = crop {
            let _ = write!(out, ",x={},y={},w={},h={}", c.x, c.y, c.w, c.h);
        }
        let _ = write!(out, ",q=2,m={more};");
    };
    if b64.is_empty() {
        write_first(out, 0);
        out.extend_from_slice(b"\x1b\\");
        return;
    }

    let chunks: Vec<&[u8]> = b64.as_bytes().chunks(MAX_BASE64_CHUNK_BYTES).collect();
    let total = chunks.len();
    for (idx, chunk) in chunks.into_iter().enumerate() {
        let more = u8::from(idx + 1 < total);
        if idx == 0 {
            write_first(out, more);
        } else {
            let _ = write!(out, "\x1b_Gm={more},q=2;");
        }
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
}

/// Emits a lightweight Kitty placement update (`a=p,U=1`) for an already-uploaded image slot
/// with an optional source crop rectangle (`x, y, w, h`), avoiding pixel re-transmission.
pub fn encode_virtual_placement_crop(
    slot: ImageSlotId,
    cols: u16,
    rows: u16,
    crop: Option<SourceCrop>,
    out: &mut Vec<u8>,
) {
    let _ = write!(
        out,
        "\x1b_Ga=p,U=1,i={},c={},r={}",
        slot.get(),
        cols,
        rows,
    );
    if let Some(c) = crop {
        let _ = write!(out, ",x={},y={},w={},h={}", c.x, c.y, c.w, c.h);
    }
    out.extend_from_slice(b",q=2;\x1b\\");
}

/// Encodes a quiet (`q=2`) Kitty command to delete a single image ID and its data.
pub fn encode_delete_slot(slot: ImageSlotId, out: &mut Vec<u8>) {
    let _ = write!(out, "\x1b_Ga=d,d=I,i={},q=2;\x1b\\", slot.get());
}

/// Encodes a quiet (`q=2`) Kitty command to delete all active placements and free stored image data.
pub fn encode_delete_all(out: &mut Vec<u8>) {
    out.extend_from_slice(b"\x1b_Ga=d,d=A,q=2;\x1b\\");
}

/// Display-sized PNG ready for Kitty `f=100` virtual placement transmission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedPng {
    pub png_bytes: Vec<u8>,
    pub source_width: u32,
    pub source_height: u32,
    pub encoded_width: u32,
    pub encoded_height: u32,
}

/// Result of comparing two raster images pixel-by-pixel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixelDiffSummary {
    pub png_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub changed_pixels: u64,
    pub total_pixels: u64,
}

impl PixelDiffSummary {
    pub fn changed_percent(&self) -> f64 {
        if self.total_pixels == 0 {
            0.0
        } else {
            (self.changed_pixels as f64 * 100.0) / (self.total_pixels as f64)
        }
    }
}

/// Prepares raster image bytes as a display-sized PNG for `(cols, rows)` at `cell_px`.
///
/// Original PNG bytes that already fit within target pixel bounds and `<= 128 KiB` are passed
/// through untouched without re-encoding. Larger images or non-PNG formats are decoded and
/// downscaled with `FilterType::Triangle` when the `kitty-images` Cargo feature is enabled.
pub fn prepare_display_png(
    source_bytes: &[u8],
    cols: u16,
    rows: u16,
    cell_px: CellPixelSize,
) -> Result<PreparedPng> {
    let target_w = (u32::from(cols.max(1)) * u32::from(cell_px.width_px.max(1))).max(1);
    let target_h = (u32::from(rows.max(1)) * u32::from(cell_px.height_px.max(1))).max(1);

    if ImageFormat::from_magic_bytes(source_bytes) == Some(ImageFormat::Png)
        && source_bytes.len() <= PASSTHROUGH_PNG_MAX_BYTES
        && let Some((w, h)) = probe_png_dimensions(source_bytes)
        && w <= target_w
        && h <= target_h
    {
        return Ok(PreparedPng {
            png_bytes: source_bytes.to_vec(),
            source_width: w,
            source_height: h,
            encoded_width: w,
            encoded_height: h,
        });
    }

    decode_and_resize_png(source_bytes, target_w, target_h)
}

#[cfg(feature = "kitty-images")]
fn resize_decoded_to_png(
    decoded: image::DynamicImage,
    target_w: u32,
    target_h: u32,
) -> Result<PreparedPng> {
    use image::GenericImageView as _;
    use image::imageops::FilterType;
    use std::io::Cursor;

    let (source_width, source_height) = decoded.dimensions();
    let final_img = if source_width > target_w || source_height > target_h {
        decoded.resize(target_w, target_h, FilterType::Triangle)
    } else {
        decoded
    };
    let (encoded_width, encoded_height) = final_img.dimensions();

    let mut cursor = Cursor::new(Vec::new());
    final_img.write_to(&mut cursor, image::ImageFormat::Png)?;

    Ok(PreparedPng {
        png_bytes: cursor.into_inner(),
        source_width,
        source_height,
        encoded_width,
        encoded_height,
    })
}

#[cfg(feature = "kitty-images")]
fn decode_and_resize_png(source_bytes: &[u8], target_w: u32, target_h: u32) -> Result<PreparedPng> {
    let decoded = image::load_from_memory(source_bytes)?;
    resize_decoded_to_png(decoded, target_w, target_h)
}

#[cfg(not(feature = "kitty-images"))]
fn decode_and_resize_png(
    _source_bytes: &[u8],
    _target_w: u32,
    _target_h: u32,
) -> Result<PreparedPng> {
    bail!("kitty-images Cargo feature is disabled; cannot decode or downscale raster image")
}

/// Maximum pixel count allowed in an uncompressed RGBA pixel-diff canvas (4096×4096 = 64 MiB).
#[cfg(feature = "kitty-images")]
const MAX_PIXEL_DIFF_PIXELS: u64 = 4096 * 4096;

/// Builds an RGBA pixel-diff PNG comparing `old_bytes` and `new_bytes`, dimming unchanged
/// pixels to 30% luminance over a subtle checkerboard and highlighting changed pixels in
/// high-contrast magenta (or red for out-of-bounds dimension mismatches).
#[cfg(feature = "kitty-images")]
pub fn build_pixel_diff_png(
    old_bytes: &[u8],
    new_bytes: &[u8],
    target_max_px: (u32, u32),
) -> Result<PixelDiffSummary> {
    use image::imageops::FilterType;
    use image::{DynamicImage, Rgba, RgbaImage};
    use std::io::Cursor;

    if let (Some((ow, oh)), Some((nw, nh))) = (
        probe_image_dimensions(old_bytes),
        probe_image_dimensions(new_bytes),
    ) {
        let total = u64::from(ow.max(nw)) * u64::from(oh.max(nh));
        if total > MAX_PIXEL_DIFF_PIXELS {
            bail!(
                "image dimensions ({}×{}) exceed pixel-diff limit",
                ow.max(nw),
                oh.max(nh)
            );
        }
    }

    let old_img = image::load_from_memory(old_bytes)?.to_rgba8();
    let new_img = image::load_from_memory(new_bytes)?.to_rgba8();

    let width = old_img.width().max(new_img.width());
    let height = old_img.height().max(new_img.height());
    let total_pixels = u64::from(width) * u64::from(height);
    if total_pixels > MAX_PIXEL_DIFF_PIXELS {
        bail!("image dimensions ({width}×{height}) exceed pixel-diff limit");
    }

    let mut diff_img = RgbaImage::new(width, height);
    let mut changed_pixels: u64 = 0;

    for y in 0..height {
        for x in 0..width {
            let old_px = (x < old_img.width() && y < old_img.height())
                .then(|| *old_img.get_pixel(x, y));
            let new_px = (x < new_img.width() && y < new_img.height())
                .then(|| *new_img.get_pixel(x, y));

            let out_px = match (old_px, new_px) {
                (Some(o), Some(n)) if o == n => {
                    let bg = if ((x / 8) + (y / 8)).is_multiple_of(2) {
                        28u32
                    } else {
                        38u32
                    };
                    let luma = (u32::from(n[0]) * 77 + u32::from(n[1]) * 150 + u32::from(n[2]) * 29)
                        >> 8;
                    let alpha = u32::from(n[3]);
                    let dimmed = ((bg * 70) + (luma * 30 * alpha / 255)) / 100;
                    let v = dimmed.min(255) as u8;
                    Rgba([v, v, v, 255])
                }
                (Some(_), Some(_)) => {
                    changed_pixels += 1;
                    Rgba([245, 48, 150, 255])
                }
                _ => {
                    changed_pixels += 1;
                    Rgba([255, 72, 72, 255])
                }
            };
            diff_img.put_pixel(x, y, out_px);
        }
    }

    let dyn_diff = DynamicImage::ImageRgba8(diff_img);
    let (max_w, max_h) = target_max_px;
    let final_img = if max_w > 0 && max_h > 0 && (width > max_w || height > max_h) {
        dyn_diff.resize(max_w, max_h, FilterType::Triangle)
    } else {
        dyn_diff
    };

    let mut cursor = Cursor::new(Vec::new());
    final_img.write_to(&mut cursor, image::ImageFormat::Png)?;

    Ok(PixelDiffSummary {
        png_bytes: cursor.into_inner(),
        width,
        height,
        changed_pixels,
        total_pixels,
    })
}

/// Stub pixel-diff generator when the `kitty-images` Cargo feature is disabled.
#[cfg(not(feature = "kitty-images"))]
pub fn build_pixel_diff_png(
    _old_bytes: &[u8],
    _new_bytes: &[u8],
    _target_max_px: (u32, u32),
) -> Result<PixelDiffSummary> {
    bail!("kitty-images Cargo feature is disabled; cannot build pixel diff")
}

#[cfg(feature = "svg-preview")]
fn svg_fontdb() -> &'static std::sync::Arc<resvg::usvg::fontdb::Database> {
    use std::sync::{Arc, OnceLock};

    static FONTDB: OnceLock<Arc<resvg::usvg::fontdb::Database>> = OnceLock::new();
    FONTDB.get_or_init(|| {
        let mut db = resvg::usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    })
}

/// Starts loading system fonts for `resvg` on a background thread once so the first SVG preview
/// does not stall the TUI render thread.
pub fn warm_svg_fonts_async() {
    #[cfg(feature = "svg-preview")]
    {
        use std::sync::atomic::{AtomicBool, Ordering};
        static WARMED: AtomicBool = AtomicBool::new(false);
        if !WARMED.swap(true, Ordering::Relaxed) {
            std::thread::spawn(|| {
                let _ = svg_fontdb();
            });
        }
    }
}

/// Rasterizes an SVG document into a PNG scaled uniformly to fit within `target_max_px`
/// (clamped safely to `1..=2048` px per side) while preserving aspect ratio.
#[cfg(feature = "svg-preview")]
pub fn rasterize_svg_to_png(
    svg_bytes: &[u8],
    target_max_px: (u32, u32),
) -> Result<PreparedPng> {
    let options = resvg::usvg::Options {
        fontdb: std::sync::Arc::clone(svg_fontdb()),
        ..resvg::usvg::Options::default()
    };
    let tree = resvg::usvg::Tree::from_data(svg_bytes, &options)
        .map_err(|e| anyhow::anyhow!("failed to parse SVG: {e}"))?;
    let size = tree.size();
    let nat_w = f64::from(size.width());
    let nat_h = f64::from(size.height());
    if !nat_w.is_finite() || !nat_h.is_finite() || nat_w <= 0.0 || nat_h <= 0.0 {
        bail!("SVG has invalid or zero dimensions");
    }

    let source_width = nat_w.round().clamp(1.0, 16384.0) as u32;
    let source_height = nat_h.round().clamp(1.0, 16384.0) as u32;

    let max_w = target_max_px.0.clamp(1, 2048);
    let max_h = target_max_px.1.clamp(1, 2048);
    let scale = (f64::from(max_w) / nat_w).min(f64::from(max_h) / nat_h);

    let pix_w = (nat_w * scale).round().clamp(1.0, 2048.0) as u32;
    let pix_h = (nat_h * scale).round().clamp(1.0, 2048.0) as u32;

    let mut pixmap = resvg::tiny_skia::Pixmap::new(pix_w, pix_h)
        .ok_or_else(|| anyhow::anyhow!("failed to allocate {pix_w}×{pix_h} SVG pixmap"))?;
    let transform = resvg::tiny_skia::Transform::from_scale(
        pix_w as f32 / size.width(),
        pix_h as f32 / size.height(),
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let png_bytes = pixmap
        .encode_png()
        .map_err(|e| anyhow::anyhow!("failed to encode rasterized SVG PNG: {e}"))?;

    Ok(PreparedPng {
        png_bytes,
        source_width,
        source_height,
        encoded_width: pix_w,
        encoded_height: pix_h,
    })
}

/// Stub SVG rasterizer when the optional `svg-preview` Cargo feature is disabled.
#[cfg(not(feature = "svg-preview"))]
pub fn rasterize_svg_to_png(
    _svg_bytes: &[u8],
    _target_max_px: (u32, u32),
) -> Result<PreparedPng> {
    bail!("svg-preview feature is not enabled")
}

/// Computes the SHA-256 content key for caching Kitty image placements.
pub fn hash_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

/// Cache key identifying a specific rendered image payload at a terminal cell geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlacementKey {
    pub content_hash: [u8; 32],
    pub cols: u16,
    pub rows: u16,
}

/// Active virtual image placement metadata returned by [`KittySession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedPlacement {
    pub slot: ImageSlotId,
    pub cols: u16,
    pub rows: u16,
    pub source_width: u32,
    pub source_height: u32,
}

impl PreparedPlacement {
    pub fn placeholder_lines(&self) -> Vec<Line<'static>> {
        placeholder_lines(self.slot, self.cols, self.rows)
    }
}

#[derive(Clone)]
enum EncodedPayload {
    Png(Vec<u8>),
    RawZlib {
        bytes: Vec<u8>,
        width: u32,
        height: u32,
        format: RawPixelFormat,
    },
}

impl EncodedPayload {
    fn byte_len(&self) -> usize {
        match self {
            Self::Png(bytes) | Self::RawZlib { bytes, .. } => bytes.len(),
        }
    }

    fn encode_upload(
        &self,
        slot: ImageSlotId,
        cols: u16,
        rows: u16,
        crop: Option<SourceCrop>,
        out: &mut Vec<u8>,
    ) {
        match self {
            Self::Png(png) => {
                encode_virtual_png_placement_cropped(slot, png, cols, rows, crop, out);
            }
            Self::RawZlib {
                bytes,
                width,
                height,
                format,
            } => {
                encode_virtual_raw_zlib_placement(
                    slot, bytes, *width, *height, *format, cols, rows, crop, out,
                );
            }
        }
    }
}

struct CacheEntry {
    slot: ImageSlotId,
    payload: EncodedPayload,
    source_width: u32,
    source_height: u32,
    encoded_width: u32,
    encoded_height: u32,
    active_crop: Option<SourceCrop>,
    uploaded: bool,
    last_used: u64,
}

struct KittyInner {
    supported: bool,
    cell_px: CellPixelSize,
    generation: u64,
    next_id: u32,
    max_slots: usize,
    max_cache_bytes: usize,
    total_cached_bytes: usize,
    access_clock: u64,
    entries: HashMap<PlacementKey, CacheEntry>,
    lingering: Vec<(ImageSlotId, Instant)>,
    pending_writes: Vec<u8>,
}

impl KittyInner {
    fn alloc_slot_id(&mut self) -> ImageSlotId {
        for _ in 0..ImageSlotId::MAX_ID {
            let candidate = self.next_id;
            self.next_id = if candidate >= ImageSlotId::MAX_ID {
                ImageSlotId::MIN_ID
            } else {
                candidate + 1
            };
            let in_use = self.entries.values().any(|e| e.slot.get() == candidate)
                || self.lingering.iter().any(|(s, _)| s.get() == candidate);
            if !in_use
                && let Some(slot) = ImageSlotId::new(candidate)
            {
                return slot;
            }
        }
        ImageSlotId(ImageSlotId::MIN_ID)
    }

    fn touch(&mut self) -> u64 {
        self.access_clock = self.access_clock.wrapping_add(1);
        self.access_clock
    }

    fn reap_lingering_at(&mut self, now: Instant) -> usize {
        let mut reaped = 0usize;
        let mut remaining = Vec::with_capacity(self.lingering.len());
        for (slot, deadline) in self.lingering.drain(..) {
            if now >= deadline {
                encode_delete_slot(slot, &mut self.pending_writes);
                reaped += 1;
            } else {
                remaining.push((slot, deadline));
            }
        }
        self.lingering = remaining;
        reaped
    }

    fn evict_if_needed(&mut self, protect: PlacementKey) {
        while self.entries.len() > self.max_slots
            || (self.total_cached_bytes > self.max_cache_bytes && self.entries.len() > 1)
        {
            let victim = self
                .entries
                .iter()
                .filter(|(k, _)| **k != protect)
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| *k);

            let Some(victim_key) = victim else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&victim_key) {
                self.total_cached_bytes = self
                    .total_cached_bytes
                    .saturating_sub(evicted.payload.byte_len());
                if evicted.uploaded {
                    encode_delete_slot(evicted.slot, &mut self.pending_writes);
                }
            }
        }
    }
}

/// Stateful Kitty Graphics Protocol session managing virtual placeholder slots, bounded LRU
/// caching, and queued escape-sequence transmission.
///
/// Uses interior mutability (`RefCell`) so read-only render passes (`render::draw(&App)`) can
/// lazily stage placements while the event loop flushes pending wire bytes around `terminal.draw`.
pub struct KittySession {
    inner: RefCell<KittyInner>,
}

impl Default for KittySession {
    fn default() -> Self {
        Self::disabled()
    }
}

impl KittySession {
    pub fn new(supported: bool, cell_px: CellPixelSize) -> Self {
        Self::with_limits(
            supported,
            cell_px,
            DEFAULT_MAX_SLOTS,
            DEFAULT_MAX_CACHE_BYTES,
        )
    }

    pub fn with_limits(
        supported: bool,
        cell_px: CellPixelSize,
        max_slots: usize,
        max_cache_bytes: usize,
    ) -> Self {
        Self {
            inner: RefCell::new(KittyInner {
                supported,
                cell_px: CellPixelSize::new(cell_px.width_px, cell_px.height_px)
                    .unwrap_or(CellPixelSize::DEFAULT),
                generation: 0,
                next_id: ImageSlotId::MIN_ID,
                max_slots: max_slots.max(1),
                max_cache_bytes: max_cache_bytes.max(1),
                total_cached_bytes: 0,
                access_clock: 0,
                entries: HashMap::new(),
                lingering: Vec::new(),
                pending_writes: Vec::new(),
            }),
        }
    }

    pub fn disabled() -> Self {
        Self::new(false, CellPixelSize::DEFAULT)
    }

    pub fn is_supported(&self) -> bool {
        self.inner.borrow().supported
    }

    /// Monotonic counter incremented when Kitty support, cell pixel metrics, or all placements
    /// are invalidated so cached layouts know when to re-stage placeholders.
    pub fn generation(&self) -> u64 {
        self.inner.borrow().generation
    }

    pub fn set_supported(&self, supported: bool) {
        let mut inner = self.inner.borrow_mut();
        if inner.supported == supported {
            return;
        }
        if inner.supported && !supported {
            encode_delete_all(&mut inner.pending_writes);
            inner.entries.clear();
            inner.lingering.clear();
            inner.total_cached_bytes = 0;
        }
        inner.supported = supported;
        inner.generation = inner.generation.wrapping_add(1);
    }

    pub fn cell_pixel_size(&self) -> CellPixelSize {
        self.inner.borrow().cell_px
    }

    pub fn set_cell_pixel_size(&self, cell_px: CellPixelSize) {
        let Some(valid) = CellPixelSize::new(cell_px.width_px, cell_px.height_px) else {
            return;
        };
        let mut inner = self.inner.borrow_mut();
        if inner.cell_px == valid {
            return;
        }
        inner.cell_px = valid;
        inner.generation = inner.generation.wrapping_add(1);
        let had_uploaded = inner.entries.values().any(|e| e.uploaded) || !inner.lingering.is_empty();
        inner.entries.clear();
        inner.lingering.clear();
        inner.total_cached_bytes = 0;
        if had_uploaded {
            encode_delete_all(&mut inner.pending_writes);
        }
    }

    /// Marks all cached uploads as unuploaded and bumps generation without emitting stale
    /// delete commands for terminal placements that a pane resize has already cleared.
    pub fn invalidate_uploads(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.generation = inner.generation.wrapping_add(1);
        inner.pending_writes.clear();
        inner.lingering.clear();
        for entry in inner.entries.values_mut() {
            entry.uploaded = false;
            entry.active_crop = None;
        }
    }

    /// Retires an active slot into the `LINGER_WINDOW` (~250 ms) queue so its replacement frame
    /// can commit before `a=d,d=I` frees the old image ID.
    pub fn retire_slot_with_linger(&self, slot: ImageSlotId, now: Instant) -> bool {
        let mut inner = self.inner.borrow_mut();
        let key = inner
            .entries
            .iter()
            .find(|(_, entry)| entry.slot == slot)
            .map(|(k, _)| *k);
        let Some(key) = key else {
            return false;
        };
        if let Some(evicted) = inner.entries.remove(&key) {
            inner.total_cached_bytes = inner
                .total_cached_bytes
                .saturating_sub(evicted.payload.byte_len());
            if evicted.uploaded {
                inner.lingering.push((evicted.slot, now + LINGER_WINDOW));
            }
            return true;
        }
        false
    }

    /// Emits `a=d,d=I` deletes for any lingering slots whose `LINGER_WINDOW` has elapsed.
    pub fn reap_lingering(&self, now: Instant) -> usize {
        self.inner.borrow_mut().reap_lingering_at(now)
    }

    /// Earliest deadline among pending lingering slot deletes, if any.
    pub fn next_linger_deadline(&self) -> Option<Instant> {
        self.inner
            .borrow()
            .lingering
            .iter()
            .map(|(_, deadline)| *deadline)
            .min()
    }

    /// Fits `source_bytes` inside `(max_cols, max_rows)` using current cell pixel metrics,
    /// downscales if needed, caches the slot, and queues virtual placement wire bytes.
    pub fn prepare_image(
        &self,
        source_bytes: &[u8],
        max_cols: u16,
        max_rows: u16,
    ) -> Result<Option<PreparedPlacement>> {
        self.prepare_image_hashed(
            source_bytes,
            hash_bytes(source_bytes),
            None,
            max_cols,
            max_rows,
        )
    }

    /// Variant of [`Self::prepare_image`] that accepts a precomputed SHA-256 hash and optional
    /// probed dimensions to avoid hashing multi-MB image buffers on every render frame.
    pub fn prepare_image_hashed(
        &self,
        source_bytes: &[u8],
        content_hash: [u8; 32],
        known_dims: Option<(u32, u32)>,
        max_cols: u16,
        max_rows: u16,
    ) -> Result<Option<PreparedPlacement>> {
        self.prepare_image_hashed_with_viewport(
            source_bytes,
            content_hash,
            known_dims,
            max_cols,
            max_rows,
            ImageViewport::default(),
        )
    }

    /// Variant of [`Self::prepare_image_hashed`] applying an interactive pan/zoom [`ImageViewport`].
    /// When the slot is already uploaded, only a tiny Kitty crop placement (`a=p`) is emitted.
    pub fn prepare_image_hashed_with_viewport(
        &self,
        source_bytes: &[u8],
        content_hash: [u8; 32],
        known_dims: Option<(u32, u32)>,
        max_cols: u16,
        max_rows: u16,
        viewport: ImageViewport,
    ) -> Result<Option<PreparedPlacement>> {
        let (supported, cell_px) = {
            let inner = self.inner.borrow();
            (inner.supported, inner.cell_px)
        };
        if !supported || max_cols == 0 || max_rows == 0 {
            return Ok(None);
        }

        let probed = known_dims.or_else(|| probe_image_dimensions(source_bytes));
        if let Some((src_w, src_h)) = probed {
            let (cols, rows) = fit_image_cells(src_w, src_h, max_cols, max_rows, cell_px);
            if cols == 0 || rows == 0 {
                return Ok(None);
            }
            return self.prepare_image_at_cells_hashed_with_viewport(
                source_bytes,
                content_hash,
                cols,
                rows,
                viewport,
            );
        }

        // Header probe failed: decode once and reuse the decoded image for resizing.
        #[cfg(feature = "kitty-images")]
        {
            let decoded = image::load_from_memory(source_bytes)?;
            let (src_w, src_h) = image::GenericImageView::dimensions(&decoded);
            let (cols, rows) = fit_image_cells(src_w, src_h, max_cols, max_rows, cell_px);
            let cols = cols.min(MAX_PLACEHOLDER_DIM);
            let rows = rows.min(MAX_PLACEHOLDER_DIM);
            if cols == 0 || rows == 0 {
                return Ok(None);
            }
            let key = PlacementKey {
                content_hash,
                cols,
                rows,
            };
            if let Some(hit) = self.lookup_cached_placement(key, viewport) {
                return Ok(Some(hit));
            }
            let target_w = (u32::from(cols.max(1)) * u32::from(cell_px.width_px.max(1))).max(1);
            let target_h = (u32::from(rows.max(1)) * u32::from(cell_px.height_px.max(1))).max(1);
            let prepared = resize_decoded_to_png(decoded, target_w, target_h)?;
            Ok(self.insert_cached_payload(
                key,
                EncodedPayload::Png(prepared.png_bytes),
                prepared.source_width,
                prepared.source_height,
                prepared.encoded_width,
                prepared.encoded_height,
                viewport,
            ))
        }
        #[cfg(not(feature = "kitty-images"))]
        {
            bail!("unable to determine image dimensions");
        }
    }

    pub fn lookup_cached_by_hash(
        &self,
        content_hash: [u8; 32],
        cols: u16,
        rows: u16,
    ) -> Option<PreparedPlacement> {
        self.lookup_cached_by_hash_with_viewport(
            content_hash,
            cols,
            rows,
            ImageViewport::default(),
        )
    }

    pub fn lookup_cached_by_hash_with_viewport(
        &self,
        content_hash: [u8; 32],
        cols: u16,
        rows: u16,
        viewport: ImageViewport,
    ) -> Option<PreparedPlacement> {
        let cols = cols.min(MAX_PLACEHOLDER_DIM);
        let rows = rows.min(MAX_PLACEHOLDER_DIM);
        if cols == 0 || rows == 0 {
            return None;
        }
        self.lookup_cached_placement(
            PlacementKey {
                content_hash,
                cols,
                rows,
            },
            viewport,
        )
    }

    fn lookup_cached_placement(
        &self,
        key: PlacementKey,
        viewport: ImageViewport,
    ) -> Option<PreparedPlacement> {
        let mut inner = self.inner.borrow_mut();
        if !inner.supported || !inner.entries.contains_key(&key) {
            return None;
        }
        let tick = inner.touch();
        let (slot, source_width, source_height, reupload_payload, crop_update) = {
            let entry = inner.entries.get_mut(&key).expect("checked contains_key");
            entry.last_used = tick;
            let desired_crop = viewport.source_crop(entry.encoded_width, entry.encoded_height);
            let needs_upload = !entry.uploaded;
            let crop_changed = !needs_upload && entry.active_crop != desired_crop;
            entry.uploaded = true;
            entry.active_crop = desired_crop;
            (
                entry.slot,
                entry.source_width,
                entry.source_height,
                needs_upload.then(|| (entry.payload.clone(), desired_crop)),
                crop_changed.then_some(desired_crop),
            )
        };
        if let Some((payload, crop)) = reupload_payload {
            payload.encode_upload(slot, key.cols, key.rows, crop, &mut inner.pending_writes);
        } else if let Some(crop) = crop_update {
            encode_virtual_placement_crop(slot, key.cols, key.rows, crop, &mut inner.pending_writes);
        }
        Some(PreparedPlacement {
            slot,
            cols: key.cols,
            rows: key.rows,
            source_width,
            source_height,
        })
    }

    /// Prepares and caches `source_bytes` for an explicit `(cols, rows)` virtual placeholder grid.
    pub fn prepare_image_at_cells(
        &self,
        source_bytes: &[u8],
        cols: u16,
        rows: u16,
    ) -> Result<Option<PreparedPlacement>> {
        self.prepare_image_at_cells_hashed_with_viewport(
            source_bytes,
            hash_bytes(source_bytes),
            cols,
            rows,
            ImageViewport::default(),
        )
    }

    fn prepare_image_at_cells_hashed_with_viewport(
        &self,
        source_bytes: &[u8],
        content_hash: [u8; 32],
        cols: u16,
        rows: u16,
        viewport: ImageViewport,
    ) -> Result<Option<PreparedPlacement>> {
        let cols = cols.min(MAX_PLACEHOLDER_DIM);
        let rows = rows.min(MAX_PLACEHOLDER_DIM);
        if cols == 0 || rows == 0 {
            return Ok(None);
        }

        let key = PlacementKey {
            content_hash,
            cols,
            rows,
        };

        let cell_px = {
            let inner = self.inner.borrow();
            if !inner.supported {
                return Ok(None);
            }
            inner.cell_px
        };
        if let Some(hit) = self.lookup_cached_placement(key, viewport) {
            return Ok(Some(hit));
        }

        let prepared = prepare_display_png(source_bytes, cols, rows, cell_px)?;
        Ok(self.insert_cached_payload(
            key,
            EncodedPayload::Png(prepared.png_bytes),
            prepared.source_width,
            prepared.source_height,
            prepared.encoded_width,
            prepared.encoded_height,
            viewport,
        ))
    }

    /// Caches and stages an already-encoded PNG (such as a pixel diff or rasterized SVG).
    pub fn prepare_preencoded_png(
        &self,
        png_bytes: &[u8],
        source_width: u32,
        source_height: u32,
        cols: u16,
        rows: u16,
    ) -> Option<PreparedPlacement> {
        self.prepare_preencoded_png_hashed(
            png_bytes,
            hash_bytes(png_bytes),
            source_width,
            source_height,
            cols,
            rows,
        )
    }

    /// Variant of [`Self::prepare_preencoded_png`] taking a precomputed SHA-256 hash.
    pub fn prepare_preencoded_png_hashed(
        &self,
        png_bytes: &[u8],
        content_hash: [u8; 32],
        source_width: u32,
        source_height: u32,
        cols: u16,
        rows: u16,
    ) -> Option<PreparedPlacement> {
        self.prepare_preencoded_png_hashed_with_viewport(
            png_bytes,
            content_hash,
            source_width,
            source_height,
            cols,
            rows,
            ImageViewport::default(),
        )
    }

    /// Variant of [`Self::prepare_preencoded_png_hashed`] applying an interactive pan/zoom
    /// [`ImageViewport`]. Re-places via `a=p` crop updates when already uploaded.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_preencoded_png_hashed_with_viewport(
        &self,
        png_bytes: &[u8],
        content_hash: [u8; 32],
        source_width: u32,
        source_height: u32,
        cols: u16,
        rows: u16,
        viewport: ImageViewport,
    ) -> Option<PreparedPlacement> {
        let cols = cols.min(MAX_PLACEHOLDER_DIM);
        let rows = rows.min(MAX_PLACEHOLDER_DIM);
        if cols == 0 || rows == 0 {
            return None;
        }
        let key = PlacementKey {
            content_hash,
            cols,
            rows,
        };
        if !self.inner.borrow().supported {
            return None;
        }
        if let Some(hit) = self.lookup_cached_placement(key, viewport) {
            return Some(hit);
        }
        let (encoded_width, encoded_height) =
            probe_image_dimensions(png_bytes).unwrap_or((source_width, source_height));
        self.insert_cached_payload(
            key,
            EncodedPayload::Png(png_bytes.to_vec()),
            source_width,
            source_height,
            encoded_width,
            encoded_height,
            viewport,
        )
    }

    /// Compresses raw RGB (`f=24`) or RGBA (`f=32`) pixel data with zlib (`o=z`), caches the
    /// slot, and queues virtual placement wire bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_raw_pixels_hashed_with_viewport(
        &self,
        raw_pixels: &[u8],
        content_hash: [u8; 32],
        width: u32,
        height: u32,
        format: RawPixelFormat,
        cols: u16,
        rows: u16,
        viewport: ImageViewport,
    ) -> Result<Option<PreparedPlacement>> {
        let cols = cols.min(MAX_PLACEHOLDER_DIM);
        let rows = rows.min(MAX_PLACEHOLDER_DIM);
        if cols == 0 || rows == 0 || width == 0 || height == 0 {
            return Ok(None);
        }
        let expected_len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(format.bytes_per_pixel());
        if raw_pixels.len() != expected_len {
            bail!(
                "raw pixel buffer length ({}) does not match {width}×{height}×{}",
                raw_pixels.len(),
                format.bytes_per_pixel()
            );
        }
        let key = PlacementKey {
            content_hash,
            cols,
            rows,
        };
        if !self.inner.borrow().supported {
            return Ok(None);
        }
        if let Some(hit) = self.lookup_cached_placement(key, viewport) {
            return Ok(Some(hit));
        }
        let zlib_bytes = compress_raw_pixels_zlib(raw_pixels)?;
        Ok(self.insert_cached_payload(
            key,
            EncodedPayload::RawZlib {
                bytes: zlib_bytes,
                width,
                height,
                format,
            },
            width,
            height,
            width,
            height,
            viewport,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_cached_payload(
        &self,
        key: PlacementKey,
        payload: EncodedPayload,
        source_width: u32,
        source_height: u32,
        encoded_width: u32,
        encoded_height: u32,
        viewport: ImageViewport,
    ) -> Option<PreparedPlacement> {
        let mut inner = self.inner.borrow_mut();
        if !inner.supported {
            return None;
        }
        let slot = inner.alloc_slot_id();
        let tick = inner.touch();
        let crop = viewport.source_crop(encoded_width, encoded_height);
        payload.encode_upload(slot, key.cols, key.rows, crop, &mut inner.pending_writes);
        inner.total_cached_bytes += payload.byte_len();
        inner.entries.insert(
            key,
            CacheEntry {
                slot,
                payload,
                source_width,
                source_height,
                encoded_width,
                encoded_height,
                active_crop: crop,
                uploaded: true,
                last_used: tick,
            },
        );
        inner.evict_if_needed(key);
        Some(PreparedPlacement {
            slot,
            cols: key.cols,
            rows: key.rows,
            source_width,
            source_height,
        })
    }

    pub fn has_pending_writes(&self) -> bool {
        !self.inner.borrow().pending_writes.is_empty()
    }

    pub fn take_pending_writes(&self) -> Vec<u8> {
        std::mem::take(&mut self.inner.borrow_mut().pending_writes)
    }

    pub fn flush_to(&self, out: &mut impl Write) -> io::Result<()> {
        self.reap_lingering(Instant::now());
        let bytes = self.take_pending_writes();
        if bytes.is_empty() {
            return Ok(());
        }
        out.write_all(&bytes)?;
        out.flush()
    }

    pub fn evict_slot(&self, slot: ImageSlotId) -> bool {
        let mut inner = self.inner.borrow_mut();
        let key = inner
            .entries
            .iter()
            .find(|(_, entry)| entry.slot == slot)
            .map(|(k, _)| *k);
        let Some(key) = key else {
            return false;
        };
        if let Some(evicted) = inner.entries.remove(&key) {
            inner.total_cached_bytes = inner
                .total_cached_bytes
                .saturating_sub(evicted.payload.byte_len());
            if evicted.uploaded {
                encode_delete_slot(evicted.slot, &mut inner.pending_writes);
            }
            return true;
        }
        false
    }

    pub fn evict_all(&self) {
        let mut inner = self.inner.borrow_mut();
        let should_clear = inner.supported
            || inner.entries.values().any(|e| e.uploaded)
            || !inner.lingering.is_empty();
        inner.entries.clear();
        inner.lingering.clear();
        inner.total_cached_bytes = 0;
        inner.generation = inner.generation.wrapping_add(1);
        if should_clear {
            encode_delete_all(&mut inner.pending_writes);
        }
    }

    /// Writes `a=d,d=A,q=2` directly to `out` before `$EDITOR` suspend or TUI exit and marks
    /// cached slots unuploaded so the next redraw automatically re-transmits active images.
    pub fn suspend_cleanup(&self, out: &mut impl Write) -> io::Result<()> {
        let mut inner = self.inner.borrow_mut();
        let had_uploaded =
            inner.entries.values().any(|e| e.uploaded) || !inner.lingering.is_empty();
        let should_clear = inner.supported || had_uploaded;
        inner.pending_writes.clear();
        inner.lingering.clear();
        inner.generation = inner.generation.wrapping_add(1);
        for entry in inner.entries.values_mut() {
            entry.uploaded = false;
            entry.active_crop = None;
        }
        drop(inner);

        if should_clear {
            let mut cmd = Vec::with_capacity(24);
            encode_delete_all(&mut cmd);
            out.write_all(&cmd)?;
            out.flush()?;
        }
        Ok(())
    }

    pub fn is_slot_live(&self, slot: ImageSlotId) -> bool {
        let inner = self.inner.borrow();
        inner.supported
            && inner
                .entries
                .values()
                .any(|e| e.slot == slot && e.uploaded)
    }

    pub fn cached_slot_count(&self) -> usize {
        self.inner.borrow().entries.len()
    }

    pub fn cached_bytes(&self) -> usize {
        self.inner.borrow().total_cached_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use unicode_width::UnicodeWidthStr;

    fn minimal_png_header(w: u32, h: u32) -> Vec<u8> {
        let mut data = Vec::with_capacity(24);
        data.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        data.extend_from_slice(&13u32.to_be_bytes());
        data.extend_from_slice(b"IHDR");
        data.extend_from_slice(&w.to_be_bytes());
        data.extend_from_slice(&h.to_be_bytes());
        data
    }

    #[cfg(feature = "kitty-images")]
    fn make_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        use image::{DynamicImage, Rgba, RgbaImage};
        use std::io::Cursor;

        let img = RgbaImage::from_pixel(w, h, Rgba(rgba));
        let mut cursor = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(img)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .expect("encode solid png");
        cursor.into_inner()
    }

    #[test]
    fn diacritics_table_has_expected_length_and_prefixes() {
        assert_eq!(DIACRITICS.len(), usize::from(MAX_PLACEHOLDER_DIM));
        assert_eq!(DIACRITICS[0], '\u{0305}');
        assert_eq!(DIACRITICS[1], '\u{030D}');
        assert_eq!(DIACRITICS[2], '\u{030E}');
        assert_eq!(DIACRITICS[3], '\u{0310}');
        assert_eq!(DIACRITICS[4], '\u{0312}');
        assert_eq!(DIACRITICS[296], '\u{1D244}');
    }

    #[test]
    fn cell_pixel_size_resolution_priority() {
        assert_eq!(
            resolve_cell_pixel_size(
                Some((80, 24, 640, 384)),
                CellPixelSize::new(16, 30),
                Some((10, 20))
            ),
            CellPixelSize {
                width_px: 8,
                height_px: 16
            }
        );
        assert_eq!(
            resolve_cell_pixel_size(
                Some((80, 24, 0, 0)),
                CellPixelSize::new(16, 30),
                Some((10, 20))
            ),
            CellPixelSize {
                width_px: 16,
                height_px: 30
            }
        );
        assert_eq!(
            resolve_cell_pixel_size(None, None, Some((16, 30))),
            CellPixelSize {
                width_px: 16,
                height_px: 30
            }
        );
        assert_eq!(
            resolve_cell_pixel_size(None, None, Some((0, 30))),
            CellPixelSize::DEFAULT
        );
    }

    #[test]
    fn probe_image_dimensions_parses_all_raster_headers() {
        let png = minimal_png_header(1280, 720);
        assert_eq!(detect_image_format("shot.bin", &png), Some(ImageFormat::Png));
        assert_eq!(probe_image_dimensions(&png), Some((1280, 720)));

        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&320u16.to_le_bytes());
        gif.extend_from_slice(&200u16.to_le_bytes());
        assert_eq!(detect_image_format("anim.gif", &gif), Some(ImageFormat::Gif));
        assert_eq!(probe_image_dimensions(&gif), Some((320, 200)));

        let mut vp8 = Vec::new();
        vp8.extend_from_slice(b"RIFF\x20\x00\x00\x00WEBPVP8 \x14\x00\x00\x00");
        vp8.extend_from_slice(&[0, 0, 0, 0x9D, 0x01, 0x2A]);
        vp8.extend_from_slice(&640u16.to_le_bytes());
        vp8.extend_from_slice(&480u16.to_le_bytes());
        assert_eq!(detect_image_format("a.webp", &vp8), Some(ImageFormat::Webp));
        assert_eq!(probe_image_dimensions(&vp8), Some((640, 480)));

        let mut vp8l = Vec::new();
        vp8l.extend_from_slice(b"RIFF\x14\x00\x00\x00WEBPVP8L\x08\x00\x00\x00");
        vp8l.push(0x2F);
        let bits: u32 = (512 - 1) | ((256 - 1) << 14);
        vp8l.extend_from_slice(&bits.to_le_bytes());
        assert_eq!(probe_image_dimensions(&vp8l), Some((512, 256)));

        let mut vp8x = Vec::new();
        vp8x.extend_from_slice(b"RIFF\x1E\x00\x00\x00WEBPVP8X\x0A\x00\x00\x00");
        vp8x.extend_from_slice(&[0, 0, 0, 0]);
        let w_m1: u32 = 1920 - 1;
        let h_m1: u32 = 1080 - 1;
        vp8x.extend_from_slice(&[
            (w_m1 & 0xFF) as u8,
            ((w_m1 >> 8) & 0xFF) as u8,
            ((w_m1 >> 16) & 0xFF) as u8,
            (h_m1 & 0xFF) as u8,
            ((h_m1 >> 8) & 0xFF) as u8,
            ((h_m1 >> 16) & 0xFF) as u8,
        ]);
        assert_eq!(probe_image_dimensions(&vp8x), Some((1920, 1080)));

        let mut bmp = vec![0u8; 26];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&800i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&(-600i32).to_le_bytes());
        assert_eq!(detect_image_format("x.bmp", &bmp), Some(ImageFormat::Bmp));
        assert_eq!(probe_image_dimensions(&bmp), Some((800, 600)));

        let mut ico = vec![0u8; 6 + 32];
        ico[0..4].copy_from_slice(&[0, 0, 1, 0]);
        ico[4..6].copy_from_slice(&2u16.to_le_bytes());
        ico[6] = 32;
        ico[7] = 32;
        ico[22] = 0;
        ico[23] = 0;
        assert_eq!(detect_image_format("app.ico", &ico), Some(ImageFormat::Ico));
        assert_eq!(probe_image_dimensions(&ico), Some((256, 256)));

        let jpeg = vec![
            0xFF, 0xD8,
            0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00,
            0xFF, 0xC0, 0x00, 0x0B,
            0x08,
            0x02, 0xD0,
            0x05, 0x00,
            0x03, 0x00, 0x00, 0x00,
            0xFF, 0xD9,
        ];
        assert_eq!(
            detect_image_format("photo.jpg", &jpeg),
            Some(ImageFormat::Jpeg)
        );
        assert_eq!(probe_image_dimensions(&jpeg), Some((1280, 720)));

        let svg = b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
        assert_eq!(detect_image_format("icon.svg", svg), Some(ImageFormat::Svg));
        assert!(!ImageFormat::Svg.is_raster());
    }

    #[test]
    fn fit_image_cells_preserves_aspect_ratio_on_desktop_and_retina_ipad() {
        let desktop = CellPixelSize::new(8, 16).unwrap();
        let ipad = CellPixelSize::new(16, 30).unwrap();

        assert_eq!(fit_image_cells(1600, 1200, 40, 20, desktop), (40, 15));
        assert_eq!(fit_image_cells(1600, 1200, 40, 20, ipad), (40, 16));

        assert_eq!(fit_image_cells(16, 16, 40, 20, desktop), (2, 1));
        assert_eq!(fit_image_cells(16, 16, 40, 20, ipad), (1, 1));

        let (cols, rows) = fit_image_cells(10_000, 10_000, 400, 400, desktop);
        assert!(cols <= MAX_PLACEHOLDER_DIM);
        assert!(rows <= MAX_PLACEHOLDER_DIM);
    }

    #[test]
    fn encode_virtual_png_placement_chunks_at_4096_bytes_with_q2_and_u1() {
        let slot = ImageSlotId::new(42).unwrap();
        let payload = vec![0xABu8; 7000];
        let mut wire = Vec::new();
        encode_virtual_png_placement(slot, &payload, 30, 12, &mut wire);

        let text = String::from_utf8(wire).expect("ascii wire format");
        let cmds: Vec<&str> = text
            .split("\x1b\\")
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(cmds.len(), 3);

        assert!(cmds[0].starts_with("\x1b_Ga=T,U=1,t=d,f=100,i=42,c=30,r=12,q=2,m=1;"));
        assert!(cmds[1].starts_with("\x1b_Gm=1,q=2;"));
        assert!(cmds[2].starts_with("\x1b_Gm=0,q=2;"));

        let mut reassembled = String::new();
        for cmd in cmds {
            let (_, b64_chunk) = cmd.split_once(';').expect("header;payload");
            assert!(b64_chunk.len() <= MAX_BASE64_CHUNK_BYTES);
            reassembled.push_str(b64_chunk);
        }
        assert_eq!(STANDARD.decode(reassembled).unwrap(), payload);
    }

    #[test]
    fn placeholder_lines_render_one_cell_per_column_in_ratatui_buffer() {
        let slot = ImageSlotId::new(0x12_3456).unwrap();
        assert_eq!(slot.fg_color(), Color::Rgb(0x12, 0x34, 0x56));

        let lines = placeholder_lines(slot, 6, 3);
        assert_eq!(lines.len(), 3);

        let mut buf = Buffer::empty(Rect::new(0, 0, 6, 3));
        for (y, line) in lines.iter().enumerate() {
            assert_eq!(line.width(), 6);
            buf.set_line(0, y as u16, line, 6);
        }

        for r in 0..3usize {
            for c in 0..6usize {
                let cell = &buf[(c as u16, r as u16)];
                let expected = format!("{}{}{}", PLACEHOLDER_CHAR, DIACRITICS[r], DIACRITICS[c]);
                assert_eq!(cell.symbol(), expected);
                assert_eq!(cell.symbol().width(), 1);
                assert_eq!(cell.fg, Color::Rgb(0x12, 0x34, 0x56));
            }
        }
    }

    #[test]
    fn lru_eviction_and_suspend_cleanup_emit_expected_kitty_commands() {
        let session = KittySession::with_limits(
            true,
            CellPixelSize::new(8, 16).unwrap(),
            2,
            DEFAULT_MAX_CACHE_BYTES,
        );

        let png1 = minimal_png_header(16, 16);
        let png2 = minimal_png_header(24, 16);
        let png3 = minimal_png_header(32, 16);

        let p1 = session.prepare_image(&png1, 10, 10).unwrap().unwrap();
        let _ = session.take_pending_writes();
        let p2 = session.prepare_image(&png2, 10, 10).unwrap().unwrap();
        let _ = session.take_pending_writes();

        let p1_again = session.prepare_image(&png1, 10, 10).unwrap().unwrap();
        assert_eq!(p1_again.slot, p1.slot);
        assert!(!session.has_pending_writes());

        let _p3 = session.prepare_image(&png3, 10, 10).unwrap().unwrap();
        assert_eq!(session.cached_slot_count(), 2);
        let wire = String::from_utf8(session.take_pending_writes()).unwrap();
        let expected_delete = format!("\x1b_Ga=d,d=I,i={},q=2;\x1b\\", p2.slot.get());
        assert!(wire.contains(&expected_delete), "missing eviction delete: {wire}");

        let mut out = Vec::new();
        session.suspend_cleanup(&mut out).unwrap();
        assert_eq!(out, b"\x1b_Ga=d,d=A,q=2;\x1b\\");
        assert_eq!(session.cached_slot_count(), 2);

        let p1_after_resume = session.prepare_image(&png1, 10, 10).unwrap().unwrap();
        assert_eq!(p1_after_resume.slot, p1.slot);
        let reupload = String::from_utf8(session.take_pending_writes()).unwrap();
        assert!(
            reupload.starts_with(&format!("\x1b_Ga=T,U=1,t=d,f=100,i={},", p1.slot.get())),
            "expected automatic re-upload after suspend: {reupload}"
        );

        session.set_cell_pixel_size(CellPixelSize::new(16, 30).unwrap());
        assert_eq!(session.cached_slot_count(), 0);
        assert_eq!(session.cached_bytes(), 0);
        let mut flushed = Vec::new();
        session.flush_to(&mut flushed).unwrap();
        assert_eq!(flushed, b"\x1b_Ga=d,d=A,q=2;\x1b\\");
        assert!(!session.has_pending_writes());
    }

    #[test]
    fn disabled_session_and_byte_budget_eviction_and_png_passthrough_behave_cleanly() {
        let disabled = KittySession::disabled();
        let png = minimal_png_header(16, 16);
        assert_eq!(disabled.prepare_image(&png, 10, 10).unwrap(), None);
        assert!(!disabled.has_pending_writes());

        let passthrough =
            prepare_display_png(&png, 10, 10, CellPixelSize::new(8, 16).unwrap()).unwrap();
        assert_eq!(passthrough.png_bytes, png);
        assert_eq!(
            (passthrough.source_width, passthrough.source_height),
            (16, 16)
        );

        let session = KittySession::with_limits(
            true,
            CellPixelSize::new(8, 16).unwrap(),
            16,
            30,
        );
        let p1 = session
            .prepare_image(&minimal_png_header(16, 16), 10, 10)
            .unwrap()
            .unwrap();
        let _ = session.take_pending_writes();
        let _p2 = session
            .prepare_image(&minimal_png_header(24, 16), 10, 10)
            .unwrap()
            .unwrap();
        assert_eq!(session.cached_slot_count(), 1);
        let wire = String::from_utf8(session.take_pending_writes()).unwrap();
        assert!(wire.contains(&format!("\x1b_Ga=d,d=I,i={},q=2;\x1b\\", p1.slot.get())));
    }

    #[cfg(feature = "kitty-images")]
    #[test]
    fn downscales_large_png_to_display_bounds_and_computes_pixel_diff() {
        let big = make_solid_png(2000, 1200, [40, 120, 200, 255]);
        let cell_px = CellPixelSize::new(8, 16).unwrap();
        let prepared = prepare_display_png(&big, 30, 12, cell_px).expect("downscale");

        assert_eq!((prepared.source_width, prepared.source_height), (2000, 1200));
        assert!(prepared.encoded_width <= 30 * 8);
        assert!(prepared.encoded_height <= 12 * 16);
        assert_eq!(
            probe_image_dimensions(&prepared.png_bytes),
            Some((prepared.encoded_width, prepared.encoded_height))
        );

        let old_png = make_solid_png(20, 10, [10, 20, 30, 255]);
        let mut new_rgba = image::RgbaImage::from_pixel(20, 10, image::Rgba([10, 20, 30, 255]));
        for y in 2..6 {
            for x in 3..8 {
                new_rgba.put_pixel(x, y, image::Rgba([250, 240, 230, 255]));
            }
        }
        let mut cur = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(new_rgba)
            .write_to(&mut cur, image::ImageFormat::Png)
            .unwrap();
        let new_png = cur.into_inner();

        let diff = build_pixel_diff_png(&old_png, &new_png, (200, 200)).expect("pixel diff");
        assert_eq!((diff.width, diff.height), (20, 10));
        assert_eq!(diff.total_pixels, 200);
        assert_eq!(diff.changed_pixels, 20);
        assert!((diff.changed_percent() - 10.0).abs() < 1e-6);
        assert_eq!(probe_image_dimensions(&diff.png_bytes), Some((20, 10)));

        let taller = make_solid_png(20, 15, [10, 20, 30, 255]);
        let mismatch = build_pixel_diff_png(&old_png, &taller, (200, 200)).expect("mismatch diff");
        assert_eq!((mismatch.width, mismatch.height), (20, 15));
        assert_eq!(mismatch.total_pixels, 300);
        assert_eq!(mismatch.changed_pixels, 100);
    }

    #[test]
    fn metadata_formatters_render_sizes_deltas_and_commas() {
        assert_eq!(format_byte_size(0), "0 B");
        assert_eq!(format_byte_size(512), "512 B");
        assert_eq!(format_byte_size(1536), "1.5 KiB");
        assert_eq!(format_byte_size(2 * 1024 * 1024), "2.00 MiB");
        assert_eq!(format_byte_delta(1024, 1024), "±0 B");
        assert_eq!(format_byte_delta(1024, 3891), "+2.8 KiB");
        assert_eq!(format_byte_delta(4096, 2048), "-2.0 KiB");
        assert_eq!(format_pixel_count(0), "0");
        assert_eq!(format_pixel_count(999), "999");
        assert_eq!(format_pixel_count(1240), "1,240");
        assert_eq!(format_pixel_count(1_234_567), "1,234,567");
        assert_eq!(format_dimensions(Some((800, 600))), "800×600");
        assert_eq!(format_dimensions(None), "unknown px");
    }

    #[test]
    fn svg_dimension_probing_and_rasterization() {
        let svg_wh = br##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"><rect width="200" height="100" fill="#3366cc"/></svg>"##;
        let svg_vb = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 320 160"><circle cx="80" cy="80" r="60" fill="#cc3366"/></svg>"##;

        assert_eq!(probe_image_dimensions(svg_wh), Some((200, 100)));
        assert_eq!(probe_image_dimensions(svg_vb), Some((320, 160)));

        #[cfg(feature = "svg-preview")]
        {
            assert!(svg_preview_compiled());
            let prepared = rasterize_svg_to_png(svg_wh, (400, 400)).expect("rasterize svg");
            assert_eq!((prepared.source_width, prepared.source_height), (200, 100));
            assert_eq!((prepared.encoded_width, prepared.encoded_height), (400, 200));
            assert_eq!(
                probe_image_dimensions(&prepared.png_bytes),
                Some((400, 200))
            );
            assert!(rasterize_svg_to_png(b"not valid xml <<>", (200, 200)).is_err());
        }

        #[cfg(not(feature = "svg-preview"))]
        {
            assert!(!svg_preview_compiled());
            let err = rasterize_svg_to_png(svg_wh, (400, 400)).unwrap_err();
            assert!(err.to_string().contains("svg-preview"));
        }
    }

    #[test]
    fn image_viewport_zoom_pan_and_source_crop_behave_cleanly() {
        let mut vp = ImageViewport::default();
        assert!(!vp.is_zoomed());
        assert_eq!(vp.zoom_percent(), 100);
        assert_eq!(vp.source_crop(400, 200), None);
        assert!(!vp.pan(0.1, 0.0));

        assert!(vp.zoom_in());
        assert_eq!(vp.zoom_percent(), 125);
        assert!(vp.zoom_in());
        assert_eq!(vp.zoom_percent(), 150);
        assert!(vp.zoom_in());
        assert_eq!(vp.zoom_percent(), 200);
        assert!(vp.is_zoomed());

        let center = vp.source_crop(400, 200).unwrap();
        assert_eq!(center, SourceCrop { x: 100, y: 50, w: 200, h: 100 });

        assert!(vp.pan(-0.5, -0.5));
        let top_left = vp.source_crop(400, 200).unwrap();
        assert_eq!(top_left, SourceCrop { x: 0, y: 0, w: 200, h: 100 });

        assert!(vp.pan(1.0, 1.0));
        let bottom_right = vp.source_crop(400, 200).unwrap();
        assert_eq!(bottom_right, SourceCrop { x: 200, y: 100, w: 200, h: 100 });

        for _ in 0..20 {
            vp.zoom_in();
        }
        assert_eq!(vp.zoom_percent(), 800);
        assert!(!vp.zoom_in());

        assert!(vp.reset());
        assert_eq!(vp, ImageViewport::default());
        assert!(!vp.reset());
    }

    #[test]
    fn crop_only_pan_zoom_replaces_placement_under_4kib_without_reupload() {
        let session = KittySession::new(true, CellPixelSize::new(8, 16).unwrap());
        let mut big_png = minimal_png_header(160, 160);
        big_png.resize(32 * 1024, 0x42);
        let hash = hash_bytes(&big_png);

        let p1 = session
            .prepare_image_hashed_with_viewport(&big_png, hash, Some((160, 160)), 20, 10, ImageViewport::default())
            .unwrap()
            .unwrap();
        let initial_wire = session.take_pending_writes();
        assert!(initial_wire.len() > 4096, "initial upload should transmit full image");
        assert!(String::from_utf8_lossy(&initial_wire).contains("a=T,U=1"));

        let mut vp = ImageViewport {
            zoom: 2.0,
            ..Default::default()
        };
        let p2 = session
            .prepare_image_hashed_with_viewport(&big_png, hash, Some((160, 160)), 20, 10, vp)
            .unwrap()
            .unwrap();
        assert_eq!(p2.slot, p1.slot);
        let zoom_wire = session.take_pending_writes();
        assert!(
            zoom_wire.len() < 4096,
            "zoom placement should emit <4 KiB, got {}",
            zoom_wire.len()
        );
        let zoom_text = String::from_utf8(zoom_wire).unwrap();
        assert!(zoom_text.contains("a=p,U=1,"), "{zoom_text}");
        assert!(zoom_text.contains(",x=40,y=40,w=80,h=80,q=2;"), "{zoom_text}");
        assert!(!zoom_text.contains("a=T"), "{zoom_text}");

        // Same viewport emits zero wire bytes.
        let _ = session
            .prepare_image_hashed_with_viewport(&big_png, hash, Some((160, 160)), 20, 10, vp)
            .unwrap()
            .unwrap();
        assert!(!session.has_pending_writes());

        // Panning emits another tiny `a=p` crop update.
        vp.pan(-0.25, 0.25);
        let _ = session
            .prepare_image_hashed_with_viewport(&big_png, hash, Some((160, 160)), 20, 10, vp)
            .unwrap()
            .unwrap();
        let pan_wire = session.take_pending_writes();
        assert!(pan_wire.len() < 256);
        let pan_text = String::from_utf8(pan_wire).unwrap();
        assert!(pan_text.contains("a=p,U=1,"), "{pan_text}");
        assert!(pan_text.contains(",x=20,y=60,w=80,h=80,q=2;"), "{pan_text}");

        // Resetting back to 100% emits uncropped `a=p`.
        vp.reset();
        let _ = session
            .prepare_image_hashed_with_viewport(&big_png, hash, Some((160, 160)), 20, 10, vp)
            .unwrap()
            .unwrap();
        let reset_text = String::from_utf8(session.take_pending_writes()).unwrap();
        assert!(reset_text.contains("a=p,U=1,"), "{reset_text}");
        assert!(!reset_text.contains(",x="), "{reset_text}");
    }

    #[test]
    fn invalidate_uploads_bumps_generation_without_deletes_and_reuploads_on_redraw() {
        let session = KittySession::new(true, CellPixelSize::new(8, 16).unwrap());
        let png = minimal_png_header(32, 32);
        let p1 = session.prepare_image(&png, 10, 10).unwrap().unwrap();
        let _ = session.take_pending_writes();
        let gen_before = session.generation();

        session.invalidate_uploads();
        assert_eq!(session.generation(), gen_before + 1);
        assert!(!session.has_pending_writes(), "resize invalidation must not emit stale deletes");
        assert!(!session.is_slot_live(p1.slot));

        let p2 = session.prepare_image(&png, 10, 10).unwrap().unwrap();
        assert_eq!(p2.slot, p1.slot);
        let wire = String::from_utf8(session.take_pending_writes()).unwrap();
        assert!(wire.starts_with(&format!("\x1b_Ga=T,U=1,t=d,f=100,i={},", p1.slot.get())));
    }

    #[test]
    fn linger_window_defers_slot_delete_and_cleans_up_on_teardown() {
        let session = KittySession::new(true, CellPixelSize::new(8, 16).unwrap());
        let png = minimal_png_header(32, 32);
        let p1 = session.prepare_image(&png, 10, 10).unwrap().unwrap();
        let _ = session.take_pending_writes();

        let t0 = Instant::now();
        assert!(session.retire_slot_with_linger(p1.slot, t0));
        assert!(!session.has_pending_writes());
        assert!(session.next_linger_deadline().is_some());

        // Not yet expired at +100ms.
        assert_eq!(session.reap_lingering(t0 + Duration::from_millis(100)), 0);
        assert!(!session.has_pending_writes());

        // Expired at +260ms -> emits d=I.
        assert_eq!(session.reap_lingering(t0 + Duration::from_millis(260)), 1);
        let wire = String::from_utf8(session.take_pending_writes()).unwrap();
        assert_eq!(wire, format!("\x1b_Ga=d,d=I,i={},q=2;\x1b\\", p1.slot.get()));
        assert!(session.next_linger_deadline().is_none());

        // Teardown with active lingering slot clears cleanly via d=A without leaking.
        let p2 = session.prepare_image(&png, 10, 10).unwrap().unwrap();
        let _ = session.take_pending_writes();
        assert!(session.retire_slot_with_linger(p2.slot, t0));
        let mut out = Vec::new();
        session.suspend_cleanup(&mut out).unwrap();
        assert_eq!(out, b"\x1b_Ga=d,d=A,q=2;\x1b\\");
        assert!(session.next_linger_deadline().is_none());
    }

    #[cfg(feature = "kitty-images")]
    #[test]
    fn raw_zlib_rgb_and_rgba_uploads_encode_f24_f32_oz_and_round_trip() {
        use flate2::read::ZlibDecoder;
        use std::io::Read;

        let session = KittySession::new(true, CellPixelSize::new(8, 16).unwrap());
        let rgba = vec![0xAAu8; 16 * 8 * 4];
        let hash = hash_bytes(&rgba);
        let p = session
            .prepare_raw_pixels_hashed_with_viewport(
                &rgba,
                hash,
                16,
                8,
                RawPixelFormat::Rgba32,
                4,
                2,
                ImageViewport::default(),
            )
            .unwrap()
            .unwrap();
        let wire = String::from_utf8(session.take_pending_writes()).unwrap();
        assert!(
            wire.starts_with(&format!(
                "\x1b_Ga=T,U=1,t=d,f=32,o=z,s=16,v=8,i={},c=4,r=2,q=2,m=0;",
                p.slot.get()
            )),
            "{wire}"
        );
        let (_, b64_and_st) = wire.split_once(';').unwrap();
        let b64 = b64_and_st.strip_suffix("\x1b\\").unwrap();
        let compressed = STANDARD.decode(b64).unwrap();
        let mut decoded = Vec::new();
        ZlibDecoder::new(compressed.as_slice())
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(decoded, rgba);

        let rgb = vec![0x55u8; 8 * 8 * 3];
        let mut wire_rgb = Vec::new();
        let z = compress_raw_pixels_zlib(&rgb).unwrap();
        encode_virtual_raw_zlib_placement(
            ImageSlotId::new(7).unwrap(),
            &z,
            8,
            8,
            RawPixelFormat::Rgb24,
            2,
            1,
            Some(SourceCrop { x: 2, y: 2, w: 4, h: 4 }),
            &mut wire_rgb,
        );
        let text_rgb = String::from_utf8(wire_rgb).unwrap();
        assert!(
            text_rgb.starts_with(
                "\x1b_Ga=T,U=1,t=d,f=24,o=z,s=8,v=8,i=7,c=2,r=1,x=2,y=2,w=4,h=4,q=2,m=0;"
            ),
            "{text_rgb}"
        );
    }
}
