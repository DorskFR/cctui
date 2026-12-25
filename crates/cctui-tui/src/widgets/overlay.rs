//! The bordered box every modal draws itself in, and its line of key hints.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear};

use crate::theme;

/// Clears `area`, frames it, and returns the space inside the border.
pub fn frame_in(frame: &mut Frame, area: Rect, title: &str) -> Rect {
    frame.render_widget(Clear, area);
    let block =
        Block::default().borders(Borders::ALL).border_style(theme::border_focused()).title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    inner
}

/// A centred box around `rows` lines, clipped rather than drawn outside a short
/// frame.
pub fn centred(frame_area: Rect, width: u16, rows: u16) -> Rect {
    let height = (rows + 2).min(frame_area.height);
    let width = width.min(frame_area.width);
    Rect {
        x: frame_area.x + (frame_area.width.saturating_sub(width)) / 2,
        y: frame_area.y + (frame_area.height.saturating_sub(height)) / 2,
        width,
        height,
    }
}

/// Key/label pairs as one line.
pub fn hints(pairs: &[(&str, &str)]) -> Line<'static> {
    let mut spans = Vec::with_capacity(pairs.len() * 2);
    for (index, (key, label)) in pairs.iter().enumerate() {
        let lead = if index == 0 { " " } else { "" };
        spans.push(Span::styled(format!("{lead}{key} "), theme::hotkey()));
        spans.push(Span::raw(format!("{label}  ")));
    }
    Line::from(spans)
}
