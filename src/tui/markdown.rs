use super::*;
use crate::languages::{LangKind, detect_lang};
use ratatui::Frame;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, ListItem};
use std::cell::Cell;
use std::sync::Arc;
use unicode_width::UnicodeWidthChar;

#[derive(Default)]
struct Layout {
    width: u16,
    kitty_state: (bool, bool, bool, crate::kitty::CellPixelSize, u64, u64),
    lines: Vec<Line<'static>>,
    deferred_graphics: Vec<render::DeferredMarkdownGraphic>,
    // Each entry is the first visual row for the corresponding source line.
    starts: Vec<usize>,
    links: Vec<(usize, Range<u16>, Arc<str>)>,
    selected: usize,
    top: Cell<usize>,
    area: Rect,
    body: Rect,
}

impl Layout {
    fn line_number(&self) -> u32 {
        self.starts
            .partition_point(|&row| row <= self.selected)
            .max(1) as u32
    }

    fn start(&self, scrolloff: usize) -> usize {
        let height = self.body.height as usize;
        render::keep_visible(&self.top, self.selected, self.lines.len(), height, scrolloff)
    }

    fn shift(&mut self, by: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(by)
            .min(self.lines.len().saturating_sub(1));
    }

    // The renderer keeps each destination visible as "label (url)". Index the
    // label and destination together, including links split over visual rows.
    fn index_links(&mut self, source: &[String]) {
        self.links.clear();
        for (i, text) in source.iter().enumerate() {
            if !text.contains("https://") && !text.contains("http://") {
                continue;
            }
            let first = self.starts[i];
            let end = self.starts.get(i + 1).copied().unwrap_or(self.lines.len());
            let mut rendered = String::new();
            let mut cells = Vec::new();
            for (row, line) in self.lines.iter().enumerate().take(end).skip(first) {
                let mut x = 0;
                for span in &line.spans {
                    let label = span.style.add_modifier.contains(Modifier::UNDERLINED);
                    for ch in span.content.chars() {
                        let w = ch.width().unwrap_or(0) as u16;
                        if !ch.is_whitespace() {
                            cells.push((rendered.len(), row, x..x + w, label));
                            rendered.push(ch);
                        }
                        x += w;
                    }
                }
            }
            let mut consumed = 0;
            for (pos, _) in text.match_indices("http") {
                let rest = &text[pos..];
                if !(rest.starts_with("https://") || rest.starts_with("http://")) {
                    continue;
                }
                let url = rest
                    .split(|ch: char| ch.is_whitespace() || matches!(ch, ')' | '>' | '"' | '\x60'))
                    .next()
                    .unwrap_or_default()
                    .trim_end_matches(['.', ',', ';']);
                let Some(offset) = rendered[consumed..].find(url) else {
                    continue;
                };
                let start = consumed + offset;
                consumed = start + url.len();
                let mut a = cells.partition_point(|c| c.0 < start);
                let b = cells.partition_point(|c| c.0 < consumed);
                if rendered[..start].ends_with('(') && a >= 2 && cells[a - 2].3 {
                    a -= 1;
                    while a > 0 && cells[a - 1].3 {
                        a -= 1;
                    }
                }
                let url: Arc<str> = url.into();
                while a < b {
                    let row = cells[a].1;
                    let left = cells[a].2.start;
                    a += 1;
                    while a < b && cells[a].1 == row {
                        a += 1;
                    }
                    self.links
                        .push((row, left..cells[a - 1].2.end, url.clone()));
                }
            }
        }
    }
}

pub(super) struct Preview {
    path: String,
    initial_line: u32,
    layout: RefCell<Layout>,
}

impl Preview {
    pub(super) fn path(&self) -> &str {
        &self.path
    }

    pub(super) fn selected_has_link(&self) -> bool {
        let layout = self.layout.borrow();
        layout
            .links
            .iter()
            .any(|(row, _, _)| *row == layout.selected)
    }

    pub(super) fn draw(&self, frame: &mut Frame<'_>, area: Rect, app: &App) {
        let Some(source) = app.file_lines_cache.get(&self.path) else {
            return;
        };
        let t = &app.theme;
        let mut layout = self.layout.borrow_mut();
        let body = Block::default().borders(Borders::TOP).inner(area);
        let mut inline = render::InlineLayout::new(app, body);
        layout.area = area;
        layout.body = Rect { height: inline.visible_rows() as u16, ..body };
        let kitty_state = (
            app.kitty.is_supported(),
            app.theme.uses_no_color(),
            app.theme.is_light,
            app.kitty.cell_pixel_size(),
            app.kitty.generation(),
            app.mermaid_generation(),
        );
        if layout.width != body.width || layout.kitty_state != kitty_state || layout.starts.is_empty() {
            let line = if layout.starts.is_empty() {
                self.initial_line
            } else {
                layout.line_number()
            };
            layout.width = body.width;
            layout.kitty_state = kitty_state;
            layout.starts.clear();
            let deferred = RefCell::new(Vec::new());
            let md_ctx = render::MarkdownRenderContext {
                app,
                base_doc_path: Some(&self.path),
                max_image_rows: 14,
                allow_kitty_graphics: app.kitty.is_supported(),
                allow_svg_fences: true,
                allow_mermaid_fences: true,
                deferred: Some(&deferred),
            };
            layout.lines = render::markdown_rows_with_context(
                source.iter().map(String::as_str),
                body.width as usize,
                t,
                Style::default().fg(t.text),
                Some(&md_ctx),
                |row| layout.starts.push(row),
            );
            layout.deferred_graphics = deferred.into_inner();
            layout.selected = layout
                .starts
                .get(line.saturating_sub(1) as usize)
                .copied()
                .unwrap_or(0);
            layout.index_links(source);
        }
        let title = format!(
            " Markdown · {}:{} · m source ",
            self.path,
            layout.line_number()
        );
        let block = Block::default()
            .title(title)
            .borders(Borders::TOP)
            .border_style(Style::default().fg(t.border_active));
        frame.render_widget(block, area);
        let start = layout.start(app.config.diff.scrolloff);
        let visible_end = start.saturating_add(inline.visible_rows());

        // Stage Kitty placements lazily only for graphics intersecting the visible viewport so
        // documents with >16 images never thrash the Kitty LRU or rasterize off-screen assets.
        if app.kitty.is_supported() && !layout.deferred_graphics.is_empty() {
            let Layout {
                lines,
                deferred_graphics,
                ..
            } = &mut *layout;
            for g in deferred_graphics.iter_mut() {
                if g.row_start + g.placeholder_rows <= start || g.row_start >= visible_end {
                    continue;
                }
                if g.uploaded_slot
                    .is_some_and(|slot| app.kitty.is_slot_live(slot))
                {
                    continue;
                }
                let placement = match &g.kind {
                    render::DeferredGraphicKind::LocalImage { target } => {
                        match app.resolve_markdown_image(
                            Some(&self.path),
                            target,
                            g.max_cols,
                            g.max_rows,
                            true,
                        ) {
                            ResolvedMarkdownImage::Loaded { placement, .. } => placement,
                            _ => None,
                        }
                    }
                    render::DeferredGraphicKind::SvgFence { source } => {
                        app.prepare_markdown_svg_fence(source, g.max_cols, g.max_rows)
                    }
                    render::DeferredGraphicKind::MermaidFence { source } => {
                        app.prepare_markdown_mermaid_fence(source, g.max_cols, g.max_rows)
                    }
                };
                if let Some(placement) = placement {
                    let placeholders = placement.placeholder_lines();
                    for offset in 0..g.placeholder_rows {
                        if let Some(slot_line) = lines.get_mut(g.row_start + offset) {
                            if let Some(pl) = placeholders.get(offset) {
                                let mut spans = Vec::with_capacity(pl.spans.len() + 1);
                                spans.push(Span::raw("  "));
                                spans.extend(pl.spans.iter().cloned());
                                *slot_line = Line::from(spans);
                            } else {
                                *slot_line = Line::default();
                            }
                        }
                    }
                    g.uploaded_slot = Some(placement.slot);
                }
            }
        }
        let mut rows = Vec::new();
        for (i, line) in layout
            .lines
            .iter()
            .enumerate()
            .skip(start)
            .take(inline.visible_rows())
        {
            let mut style = Style::default().bg(t.canvas_bg);
            if i == layout.selected {
                style = if t.uses_no_color() {
                    style.add_modifier(Modifier::REVERSED)
                } else {
                    style.bg(t.selected_unfocused_bg)
                };
            }
            rows.push(ListItem::new(line.clone()).style(style));
            if i == layout.selected {
                inline.place_after(rows.len(), rows.len());
            }
        }
        inline.draw(frame, app, rows);
    }

    fn source(&self) -> u32 {
        let layout = self.layout.borrow();
        if layout.starts.is_empty() {
            self.initial_line
        } else {
            layout.line_number()
        }
    }
}

impl App {
    pub(super) fn markdown_selected_has_link(&self) -> bool {
        self.preview
            .as_ref()
            .is_some_and(Preview::selected_has_link)
    }

    pub(super) fn show_markdown(&mut self) {
        self.ensure_active_file_cached();
        let Some(file) = self.active_file() else {
            return;
        };
        if detect_lang(&file.path) != Some(LangKind::Markdown) {
            self.show_status("Preview is available for .md and .markdown files.".into());
            return;
        }
        let Some(source) = self.file_lines_cache.get(&file.path) else {
            self.show_status("No working file to preview.".into());
            return;
        };
        if source.iter().map(|s| s.len() + 1).sum::<usize>() > 512 * 1024 {
            self.show_status("Markdown preview is limited to 512 KiB.".into());
            return;
        }
        self.preview = Some(Preview {
            path: file.path.clone(),
            initial_line: self.editor_cursor_line(file).unwrap_or(1),
            layout: RefCell::default(),
        });
        self.focus = Focus::Main;
        self.clear_selection();
        self.show_status("Markdown · m source · c comment · click link to open".into());
    }

    pub(super) fn close_markdown_preview(&mut self) {
        if self.preview.take().is_some() {
            self.kitty.evict_all();
        }
    }

    fn visit_url(&mut self, url: &str) {
        if let Err(e) = crate::editor::open_url(url) {
            self.show_error(format!("Cannot open link: {e}"));
        }
    }

    pub(super) fn markdown_key(&mut self, key: KeyEvent) -> bool {
        let Some(preview) = &mut self.preview else {
            return false;
        };
        let layout = preview.layout.get_mut();
        let half_page = (layout.body.height / 2).max(1) as isize;
        match key.code {
            KeyCode::Char('d') if key.modifiers == KeyModifiers::CONTROL => layout.shift(half_page),
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => layout.shift(-half_page),
            KeyCode::Char('j') | KeyCode::Down => layout.shift(1),
            KeyCode::Char('k') | KeyCode::Up => layout.shift(-1),
            KeyCode::PageUp => layout.shift(-(layout.body.height as isize)),
            KeyCode::PageDown => layout.shift(layout.body.height as isize),
            KeyCode::Char('g') | KeyCode::Home if key.modifiers.is_empty() => layout.selected = 0,
            KeyCode::Char('G') | KeyCode::End => {
                layout.selected = layout.lines.len().saturating_sub(1)
            }
            KeyCode::Enter => {
                if let Some((_, _, url)) = layout
                    .links
                    .iter()
                    .find(|(row, _, _)| *row == layout.selected)
                    .cloned()
                {
                    self.visit_url(&url);
                }
            }
            KeyCode::Char('c' | 'Q' | 'x') => {
                let line = preview.source();
                self.open_in_full_file_at(line);
                if let Some((anchor, _)) = self.build_anchor_at_cursor(false)
                    && anchor.start_line == line
                    && self
                        .file_lines_cache
                        .get(&anchor.file)
                        .and_then(|lines| lines.get(line as usize - 1))
                        == Some(&anchor.snippet)
                {
                    return false;
                }
                self.show_status("This worktree line isn't in the selected revision.".into());
            }
            _ => {
                let line = preview.source();
                self.close_markdown_preview();
                self.open_in_full_file_at(line);
                return matches!(key.code, KeyCode::Char('m') | KeyCode::Esc);
            }
        }
        true
    }

    pub(super) fn markdown_mouse(&mut self, mouse: MouseEvent) -> bool {
        let scrolloff = self.config.diff.scrolloff;
        let Some(preview) = &mut self.preview else {
            return false;
        };
        let layout = preview.layout.get_mut();
        if !rect_contains(layout.body, mouse.column, mouse.row) {
            if rect_contains(layout.area, mouse.column, mouse.row) {
                return true;
            }
            if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                self.close_markdown_preview();
            }
            return false;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => layout.shift(-3),
            MouseEventKind::ScrollDown => layout.shift(3),
            MouseEventKind::Down(MouseButton::Left) => {
                let i = layout.start(scrolloff) + (mouse.row - layout.body.y) as usize;
                if i < layout.lines.len() {
                    layout.selected = i;
                    if let Some((_, _, url)) = layout
                        .links
                        .iter()
                        .find(|(row, cols, _)| {
                            *row == i && cols.contains(&(mouse.column - layout.body.x))
                        })
                        .cloned()
                    {
                        self.visit_url(&url);
                    }
                }
            }
            _ => {}
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_wrapped_destinations_have_separate_hit_regions() {
        let source = ["[测试](https://one.example/path) [Two](https://two.example)".to_owned()];
        let mut layout = Layout::default();
        layout.lines = render::markdown_rows(
            source.iter().map(String::as_str),
            16,
            &Theme::ansi_fallback(),
            Style::default(),
            |row| layout.starts.push(row),
        );
        layout.index_links(&source);
        assert!(layout.links[0].1.contains(&1) && layout.links[0].1.contains(&4));
        assert_eq!(&*layout.links[0].2, "https://one.example/path");
        assert!(
            layout
                .links
                .iter()
                .any(|(row, _, url)| *row > 0 && url.as_ref() == "https://one.example/path")
        );
        assert_eq!(
            layout.links.last().unwrap().2.as_ref(),
            "https://two.example"
        );
    }

    #[test]
    fn remote_image_badges_are_indexed_as_clickable_links_without_leading_bang() {
        let source = [
            r#"![Arch diagram](https://example.com/arch.png "Title") and ![](https://example.com/raw.png)"#
                .to_owned(),
        ];
        let mut layout = Layout::default();
        layout.lines = render::markdown_rows(
            source.iter().map(String::as_str),
            120,
            &Theme::ansi_fallback(),
            Style::default(),
            |row| layout.starts.push(row),
        );
        layout.index_links(&source);

        let rendered: String = layout
            .lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(rendered.contains("[Image: Arch diagram] (https://example.com/arch.png)"), "{rendered}");
        assert!(rendered.contains("[Image] (https://example.com/raw.png)"), "{rendered}");
        assert!(!rendered.contains("!Arch"), "leading ! leaked: {rendered}");
        assert!(!rendered.contains("!["), "raw image syntax leaked: {rendered}");

        let arch_link = layout
            .links
            .iter()
            .find(|(_, _, url)| url.as_ref() == "https://example.com/arch.png")
            .expect("arch image link indexed");
        assert!(arch_link.1.contains(&1), "badge should be clickable: {:?}", arch_link.1);
        assert!(
            layout
                .links
                .iter()
                .any(|(_, _, url)| url.as_ref() == "https://example.com/raw.png"),
            "empty-alt image link should be indexed"
        );
    }
}
