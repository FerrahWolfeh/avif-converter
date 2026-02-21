//! Inspect tab — placeholder for future isobmff box tree + EXIF viewer.

use ratatui::{
    layout::{Alignment, Rect},
    style::{Color, Style},
    widgets::{Block, Borders, Paragraph},
    Frame,
};

pub fn draw_inspect(f: &mut Frame, area: Rect) {
    let text = "  isobmff box-tree viewer & EXIF explorer\n  (coming soon)";
    let block = Block::default()
        .title(" Inspect ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));
    let paragraph = Paragraph::new(text)
        .block(block)
        .alignment(Alignment::Left)
        .style(Style::default().fg(Color::DarkGray));
    f.render_widget(paragraph, area);
}
