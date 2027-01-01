use super::{App, MouseButton, MouseEvent, MouseEventKind, NARROW_WIDTH_THRESHOLD, Rect};

#[derive(Default)]
pub(super) struct DisplayState {
    rail_width: Option<u16>,
    resizing: bool,
}

impl DisplayState {
    pub(super) fn rail_width(&self, width: u16) -> u16 {
        let scaled = |percent| (u32::from(width) * percent / 100u32) as u16;
        let default = if width >= 120 {
            scaled(24).clamp(24, 34)
        } else if width >= NARROW_WIDTH_THRESHOLD {
            scaled(22).clamp(20, 25)
        } else {
            scaled(25).clamp(16, 22)
        };
        self.rail_width
            .unwrap_or(default)
            .clamp(16, max_width(width))
    }
}

fn max_width(width: u16) -> u16 {
    width.saturating_sub(48).max(16)
}

impl App {
    pub(super) fn resize_rail(&mut self, delta: i16) {
        let width = self
            .display
            .rail_width(self.last_width)
            .saturating_add_signed(delta);
        self.display.rail_width = Some(width.clamp(16, max_width(self.last_width)));
    }

    pub(super) fn handle_display_mouse(&mut self, mouse: MouseEvent, rail: Option<Rect>) -> bool {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.display.resizing = rail.is_some_and(|r| {
                    mouse.column + 1 == r.right() && (r.y..r.bottom()).contains(&mouse.row)
                });
                self.display.resizing
            }
            MouseEventKind::Drag(MouseButton::Left) if self.display.resizing => {
                self.display.rail_width = Some(
                    mouse
                        .column
                        .saturating_add(1)
                        .clamp(16, max_width(self.last_width)),
                );
                true
            }
            MouseEventKind::Up(MouseButton::Left) => std::mem::take(&mut self.display.resizing),
            _ => false,
        }
    }
}
