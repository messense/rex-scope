use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;
use std::io::{self, Write};
use unicode_width::UnicodeWidthStr;

/// Quiet mouse reporting: normal click/wheel (`1000`), button-drag (`1002`), and SGR coordinates
/// (`1006`) without `1003` any-event pointer-hover tracking.
pub(super) const ENABLE_QUIET_MOUSE: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1006h";
pub(super) const DISABLE_QUIET_MOUSE: &str = "\x1b[?1006l\x1b[?1002l\x1b[?1000l";

/// Quiet Kitty graphics clear sequence emitted before alt-screen exit when Kitty was active.
pub(super) const KITTY_CLEAR_ALL_SEQ: &str = "\x1b_Ga=d,d=a,q=2;\x1b\\";

/// Reverse teardown sequence emitted by the panic hook before disabling raw mode.
pub(super) const PANIC_RESTORE_SEQ: &str =
    "\x1b[?2004l\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[0 q\x1b[?1049l\x1b[?25h";

pub(super) fn enable_quiet_mouse<W: Write>(writer: &mut W) -> io::Result<()> {
    writer.write_all(ENABLE_QUIET_MOUSE.as_bytes())
}

pub(super) fn disable_quiet_mouse<W: Write>(writer: &mut W) -> io::Result<()> {
    writer.write_all(DISABLE_QUIET_MOUSE.as_bytes())
}

/// Sanitizes pasted text for single-line or multiline TUI inputs:
/// - normalizes `\r\n` and `\r` to `\n`
/// - expands `\t` to 4 spaces so `unicode-width` matches terminal cells
/// - strips control characters other than `\n` (in multiline mode)
/// - keeps only the first line in single-line mode without trimming leading/trailing spaces
pub(super) fn clean_paste(raw: &str, multiline: bool) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let source = if multiline {
        normalized.as_str()
    } else {
        normalized.split('\n').next().unwrap_or("")
    };
    let mut out = String::with_capacity(source.len());
    for ch in source.chars() {
        if ch == '\t' {
            out.push_str("    ");
        } else if !ch.is_control() || (multiline && ch == '\n') {
            out.push(ch);
        }
    }
    out
}

/// Returns `Some(ch)` when `key` represents plain character input (no `Ctrl`, `Alt`, or `Super`).
pub(super) fn accepts_text_char(key: KeyEvent) -> Option<char> {
    match key.code {
        KeyCode::Char(c)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
                && !c.is_control() =>
        {
            Some(c)
        }
        _ => None,
    }
}

/// Slices `text` from the end on extended grapheme cluster boundaries so decomposed NFD strings
/// (such as `e\u{0301}`) are never split between a base character and its combining marks.
/// Returns the tail slice and its exact display cell width.
pub(super) fn tail_graphemes(text: &str, max_cols: usize) -> (&str, u16) {
    if text.is_empty() || max_cols == 0 {
        return ("", 0);
    }
    let base = text.as_ptr() as usize;
    let end = base + text.len();
    let graphemes: Vec<(usize, usize)> = Span::raw(text)
        .styled_graphemes(Style::default())
        .filter_map(|g| {
            let ptr = g.symbol.as_ptr() as usize;
            (ptr >= base && ptr <= end).then(|| (ptr - base, g.symbol.width()))
        })
        .collect();
    let mut used = 0usize;
    let mut start = text.len();
    for &(byte_idx, width) in graphemes.iter().rev() {
        if used + width > max_cols {
            break;
        }
        used += width;
        start = byte_idx;
    }
    (&text[start..], used.min(u16::MAX as usize) as u16)
}

/// Places the hardware terminal cursor only when `(x, y)` lies strictly inside `area`.
pub(super) fn set_hardware_cursor(frame: &mut Frame<'_>, area: Rect, x: u16, y: u16) {
    if area.width > 0
        && area.height > 0
        && x >= area.x
        && x < area.right()
        && y >= area.y
        && y < area.bottom()
    {
        frame.set_cursor_position((x, y));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_paste_normalizes_newlines_expands_tabs_and_preserves_spaces() {
        assert_eq!(
            clean_paste("  hello\tworld  \r\nsecond\x07line", false),
            "  hello    world  "
        );
        assert_eq!(
            clean_paste("a\r\nb\r\tc\x1b[31m", true),
            "a\nb\n    c[31m"
        );
        assert_eq!(clean_paste(" leading ", false), " leading ");
        assert_eq!(clean_paste("\nfirst", false), "");
    }

    #[test]
    fn accepts_text_char_rejects_control_alt_super_and_control_chars() {
        assert_eq!(
            accepts_text_char(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
            Some('a')
        );
        assert_eq!(
            accepts_text_char(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT)),
            Some('A')
        );
        assert_eq!(
            accepts_text_char(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            None
        );
        assert_eq!(
            accepts_text_char(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT)),
            None
        );
        assert_eq!(
            accepts_text_char(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::SUPER)),
            None
        );
        assert_eq!(
            accepts_text_char(KeyEvent::new(KeyCode::Char('\x00'), KeyModifiers::NONE)),
            None
        );
        assert_eq!(
            accepts_text_char(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            None
        );
    }

    #[test]
    fn tail_graphemes_keeps_nfd_combining_clusters_and_wide_cjk_intact() {
        let nfd = "cafe\u{0301}";
        assert_eq!(tail_graphemes(nfd, 1), ("e\u{0301}", 1));
        assert_eq!(tail_graphemes(nfd, 2), ("fe\u{0301}", 2));
        assert_eq!(tail_graphemes(nfd, 4), (nfd, 4));

        let nfd_prefix = "e\u{0301}x";
        assert_eq!(tail_graphemes(nfd_prefix, 1), ("x", 1));
        assert_eq!(tail_graphemes(nfd_prefix, 2), (nfd_prefix, 2));

        let cjk = format!("{}tail", "界".repeat(10));
        assert_eq!(tail_graphemes(&cjk, 6), ("界tail", 6));
        assert_eq!(tail_graphemes(&cjk, 5), ("tail", 4));
        assert_eq!(tail_graphemes("界", 1), ("", 0));
        assert_eq!(tail_graphemes("abc", 0), ("", 0));
    }

    #[test]
    fn quiet_mouse_and_panic_sequences_never_enable_1003_and_restore_cursor() {
        assert!(ENABLE_QUIET_MOUSE.contains("1000h"));
        assert!(ENABLE_QUIET_MOUSE.contains("1002h"));
        assert!(ENABLE_QUIET_MOUSE.contains("1006h"));
        assert!(!ENABLE_QUIET_MOUSE.contains("1003"));
        assert!(PANIC_RESTORE_SEQ.contains("\x1b[?2004l"));
        assert!(PANIC_RESTORE_SEQ.contains("\x1b[?1006l\x1b[?1002l\x1b[?1000l"));
        assert!(PANIC_RESTORE_SEQ.contains("\x1b[0 q"));
        assert!(PANIC_RESTORE_SEQ.contains("\x1b[?1049l"));
        assert!(PANIC_RESTORE_SEQ.contains("\x1b[?25h"));
    }
}
