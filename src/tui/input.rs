use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;
use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use unicode_width::UnicodeWidthStr;

/// Quiet mouse reporting: normal click/wheel (`1000`), button-drag (`1002`), and SGR coordinates
/// (`1006`) without `1003` any-event pointer-hover tracking.
pub(super) const ENABLE_QUIET_MOUSE: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1006h";
pub(super) const DISABLE_QUIET_MOUSE: &str = "\x1b[?1006l\x1b[?1002l\x1b[?1000l";

/// Asks for distinct codes for combinations such as Shift+Enter, which otherwise arrive as Enter
/// or not at all. Terminals without the Kitty keyboard protocol ignore it. Windows reports
/// modifiers through its console API instead.
pub(super) const ENABLE_KEY_MODIFIERS: &str = if cfg!(windows) { "" } else { "\x1b[>1u" };
pub(super) const DISABLE_KEY_MODIFIERS: &str = if cfg!(windows) { "" } else { "\x1b[<u" };

pub(super) const KITTY_CLEAR_ALL_SEQ: &str = "\x1b_Ga=d,d=A,q=2;\x1b\\";

pub(super) const PANIC_RESTORE_SEQ: &str =
    "\x1b[<u\x1b[?2004l\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[0 q\x1b[?1049l\x1b[?25h";

pub(super) fn enable_input_modes<W: Write>(writer: &mut W) -> io::Result<()> {
    writer.write_all(ENABLE_QUIET_MOUSE.as_bytes())?;
    writer.write_all(ENABLE_KEY_MODIFIERS.as_bytes())
}

pub(super) fn disable_input_modes<W: Write>(writer: &mut W) -> io::Result<()> {
    writer.write_all(DISABLE_KEY_MODIFIERS.as_bytes())?;
    writer.write_all(DISABLE_QUIET_MOUSE.as_bytes())
}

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

/// Many terminals send the same byte for Shift+Enter and Enter, so Ctrl+J works everywhere.
pub(super) fn inserts_newline(key: KeyEvent) -> bool {
    key.code == KeyCode::Enter && key.modifiers == KeyModifiers::SHIFT
        || key.code == KeyCode::Char('j') && key.modifiers == KeyModifiers::CONTROL
}

/// Byte offset and display width of each grapheme in one line of text.
fn graphemes(line: &str) -> Vec<(usize, usize)> {
    let base = line.as_ptr() as usize;
    Span::raw(line)
        .styled_graphemes(Style::default())
        .map(|g| (g.symbol.as_ptr() as usize - base, g.symbol.width()))
        .filter(|(offset, _)| *offset <= line.len())
        .collect()
}

pub(super) fn tail_graphemes(text: &str, max_cols: usize) -> (&str, u16) {
    let mut used = 0usize;
    let mut start = text.len();
    for (offset, width) in graphemes(text).into_iter().rev() {
        if used + width > max_cols {
            break;
        }
        used += width;
        start = offset;
    }
    (&text[start..], used.min(u16::MAX as usize) as u16)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Edit {
    Ignored,
    Moved,
    Changed,
}

/// Editable text with a cursor, shared by every text field.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(from = "String")]
pub struct TextInput {
    text: String,
    /// Byte offset, always on a grapheme boundary.
    cursor: usize,
    /// Column to return to while moving up and down across shorter rows.
    goal: Option<usize>,
}

impl Serialize for TextInput {
    fn serialize<S: serde::Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        self.text.serialize(to)
    }
}

impl std::ops::Deref for TextInput {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

impl<T: Into<String>> From<T> for TextInput {
    fn from(text: T) -> Self {
        let text = text.into();
        Self {
            cursor: text.len(),
            text,
            goal: None,
        }
    }
}

impl PartialEq<str> for TextInput {
    fn eq(&self, other: &str) -> bool {
        self.text == other
    }
}

impl PartialEq<&str> for TextInput {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}

impl TextInput {
    pub(super) fn insert(&mut self, text: &str) {
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.goal = None;
    }

    fn line(&self) -> std::ops::Range<usize> {
        let start = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
        let end = self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |i| self.cursor + i);
        start..end
    }

    fn previous(&self) -> usize {
        let line = self.line();
        if self.cursor == line.start {
            return self.cursor.saturating_sub(1);
        }
        graphemes(&self.text[line.start..self.cursor])
            .last()
            .map_or(line.start, |(offset, _)| line.start + offset)
    }

    fn next(&self) -> usize {
        let line = self.line();
        if self.cursor == line.end {
            return (self.cursor + 1).min(self.text.len());
        }
        graphemes(&self.text[self.cursor..line.end])
            .get(1)
            .map_or(line.end, |(offset, _)| self.cursor + offset)
    }

    /// The start of the run of `part` characters before the cursor.
    fn word_start(&self, part: fn(char) -> bool) -> usize {
        let before = self.text[..self.cursor].trim_end_matches(|c| !part(c));
        before.trim_end_matches(part).len()
    }

    fn word_end(&self, part: fn(char) -> bool) -> usize {
        let after = self.text[self.cursor..].trim_start_matches(|c| !part(c));
        self.text.len() - after.trim_start_matches(part).len()
    }

    fn delete(&mut self, range: std::ops::Range<usize>) -> Edit {
        self.cursor = range.start;
        if range.is_empty() {
            return Edit::Moved;
        }
        self.text.replace_range(range, "");
        Edit::Changed
    }

    /// Applies one key. Enter, Tab, Esc, Up and Down stay with the caller.
    pub(super) fn edit(&mut self, key: KeyEvent) -> Edit {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let line = self.line();
        let target = match key.code {
            KeyCode::Left if ctrl || alt => self.word_start(word),
            KeyCode::Right if ctrl || alt => self.word_end(word),
            KeyCode::Char('b') if alt => self.word_start(word),
            KeyCode::Char('f') if alt => self.word_end(word),
            KeyCode::Left => self.previous(),
            KeyCode::Right => self.next(),
            KeyCode::Home if ctrl => 0,
            KeyCode::End if ctrl => self.text.len(),
            KeyCode::Home => line.start,
            KeyCode::End => line.end,
            KeyCode::Char('a') if ctrl => line.start,
            KeyCode::Char('e') if ctrl => line.end,
            _ => {
                self.goal = None;
                return match key.code {
                    KeyCode::Backspace if ctrl || alt => {
                        self.delete(self.word_start(word)..self.cursor)
                    }
                    KeyCode::Char('w') if ctrl => {
                        self.delete(self.word_start(|c| !c.is_whitespace())..self.cursor)
                    }
                    KeyCode::Backspace => self.delete(self.previous()..self.cursor),
                    KeyCode::Delete => self.delete(self.cursor..self.next()),
                    KeyCode::Char('u') if ctrl => self.delete(line.start..self.cursor),
                    KeyCode::Char('k') if ctrl => self.delete(self.cursor..line.end),
                    _ => match accepts_text_char(key) {
                        Some(c) => {
                            self.insert(c.encode_utf8(&mut [0; 4]));
                            Edit::Changed
                        }
                        None => Edit::Ignored,
                    },
                };
            }
        };
        self.cursor = target;
        self.goal = None;
        Edit::Moved
    }

    /// The part of a one-line field that fits in `cols`, and the cursor column inside it.
    pub(super) fn window(&self, cols: usize) -> (&str, u16) {
        let (before, column) = tail_graphemes(&self.text[..self.cursor], cols);
        let start = self.cursor - before.len();
        let room = cols - usize::from(column);
        let mut used = 0;
        let end = graphemes(&self.text[self.cursor..])
            .into_iter()
            .find(|(_, width)| {
                used += width;
                used > room
            })
            .map_or(self.text.len(), |(offset, _)| self.cursor + offset);
        (&self.text[start..end], column)
    }

    /// Wraps by terminal cells so indentation and trailing spaces stay editable. `label` cells
    /// are already taken on the first row.
    pub(super) fn rows(&self, width: usize, label: usize) -> Vec<std::ops::Range<usize>> {
        let width = width.max(1);
        let mut rows = Vec::new();
        let mut column = label;
        let mut start = 0;
        for line in self.text.split('\n') {
            let line_start = start;
            for (offset, cells) in graphemes(line) {
                let at = line_start + offset;
                if column + cells > width && column > 0 {
                    rows.push(start..at);
                    start = at;
                    column = 0;
                }
                column += cells;
            }
            let end = line_start + line.len();
            rows.push(start..end);
            if end == self.text.len() && column >= width {
                // Typing continues on a fresh row.
                rows.push(end..end);
            }
            start = end + 1;
            column = 0;
        }
        rows
    }

    /// Row and column of the cursor in `rows`.
    pub(super) fn cursor_in(
        &self,
        rows: &[std::ops::Range<usize>],
        width: usize,
        label: usize,
    ) -> (usize, usize) {
        let row = rows
            .iter()
            .rposition(|r| r.start <= self.cursor)
            .unwrap_or(0);
        let indent = if row == 0 { label } else { 0 };
        let column = indent + Span::raw(&self.text[rows[row].start..self.cursor]).width();
        (row, column.min(width.saturating_sub(1)))
    }

    /// Moves one wrapped row up or down. Returns false at the first or last row.
    pub(super) fn move_row(&mut self, down: bool, width: usize, label: usize) -> bool {
        let rows = self.rows(width, label);
        let (row, column) = self.cursor_in(&rows, width, label);
        let target = if down { row + 1 } else { row.wrapping_sub(1) };
        let Some(range) = rows.get(target).cloned() else {
            return false;
        };
        let goal = self.goal.unwrap_or(column);
        let mut column = if target == 0 { label } else { 0 };
        self.cursor = range.end;
        for (offset, cells) in graphemes(&self.text[range.clone()]) {
            if column + cells > goal {
                self.cursor = range.start + offset;
                break;
            }
            column += cells;
        }
        // The end of a wrapped row is drawn as the start of the next one.
        if self.cursor == range.end && rows.get(target + 1).is_some_and(|r| r.start == range.end) {
            self.cursor = self.previous().max(range.start);
        }
        self.goal = Some(goal);
        true
    }
}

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

    fn press(input: &mut TextInput, keys: &[(KeyCode, KeyModifiers)]) {
        for (code, modifiers) in keys {
            input.edit(KeyEvent::new(*code, *modifiers));
        }
    }

    #[test]
    fn text_input_edits_at_the_cursor_by_grapheme_word_and_line() {
        const NONE: KeyModifiers = KeyModifiers::NONE;
        const CTRL: KeyModifiers = KeyModifiers::CONTROL;
        const ALT: KeyModifiers = KeyModifiers::ALT;
        let mut input = TextInput::from("helo world");
        press(&mut input, &[(KeyCode::Left, ALT), (KeyCode::Left, NONE), (KeyCode::Left, NONE)]);
        press(&mut input, &[(KeyCode::Char('l'), NONE)]);
        assert_eq!(input, "hello world");
        press(&mut input, &[(KeyCode::Right, ALT), (KeyCode::Char('w'), CTRL)]);
        assert_eq!(input, " world");

        let mut input = TextInput::from("cafe\u{0301}界\nsecond line");
        press(&mut input, &[(KeyCode::Char('a'), CTRL), (KeyCode::Char('k'), CTRL)]);
        assert_eq!(input, "cafe\u{0301}界\n");
        // Backspace joins the lines, then removes whole clusters.
        press(&mut input, &[(KeyCode::Backspace, NONE); 3]);
        assert_eq!(input, "caf");
        press(&mut input, &[(KeyCode::Home, NONE), (KeyCode::Delete, NONE)]);
        assert_eq!(input, "af");
        assert_eq!(input.edit(KeyEvent::new(KeyCode::Char('x'), CTRL)), Edit::Ignored);
        assert_eq!(input, "af");
    }

    #[test]
    fn text_input_keeps_the_cursor_in_view_and_moves_by_wrapped_row() {
        let left = (KeyCode::Left, KeyModifiers::NONE);
        let mut input = TextInput::from("abcdefgh");
        assert_eq!(input.window(4), ("efgh", 4));
        press(&mut input, &[left; 6]);
        assert_eq!(input.window(4), ("abcd", 2));

        // Rows: "abcd" "efgh" "x" "界界" "" where the last one continues a full row.
        let mut input = TextInput::from("abcdefgh\nx\n界界");
        let position = |input: &TextInput| input.cursor_in(&input.rows(4, 0), 4, 0);
        assert_eq!(position(&input), (4, 0));
        press(&mut input, &[left]);
        assert_eq!(position(&input), (3, 2));
        assert!(input.move_row(false, 4, 0));
        assert_eq!(position(&input), (2, 1));
        // The column is restored after passing the short row.
        assert!(input.move_row(false, 4, 0));
        assert_eq!(position(&input), (1, 2));
        assert!(input.move_row(false, 4, 0) && !input.move_row(false, 4, 0));
        assert_eq!(position(&input), (0, 2));
    }

    #[test]
    fn quiet_mouse_and_panic_sequences_never_enable_1003_and_restore_cursor() {
        assert!(ENABLE_QUIET_MOUSE.contains("1000h"));
        assert!(ENABLE_QUIET_MOUSE.contains("1002h"));
        assert!(ENABLE_QUIET_MOUSE.contains("1006h"));
        assert!(!ENABLE_QUIET_MOUSE.contains("1003"));
        assert!(PANIC_RESTORE_SEQ.contains("\x1b[<u"));
        assert!(PANIC_RESTORE_SEQ.contains("\x1b[?2004l"));
        assert!(PANIC_RESTORE_SEQ.contains("\x1b[?1006l\x1b[?1002l\x1b[?1000l"));
        assert!(PANIC_RESTORE_SEQ.contains("\x1b[0 q"));
        assert!(PANIC_RESTORE_SEQ.contains("\x1b[?1049l"));
        assert!(PANIC_RESTORE_SEQ.contains("\x1b[?25h"));
    }
}
