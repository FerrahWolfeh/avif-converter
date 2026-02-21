//! Top-level draw function for the ratatui terminal UI.

use ratatui::{
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Tabs},
    Frame,
};

use crate::app::tabs::convert::draw_convert;
use crate::app::tabs::inspect::draw_inspect;
use crate::app::{App, Tab};

pub fn draw(f: &mut Frame, app: &App) {
    let size = f.area();

    // Outer layout: tab bar at top, content below.
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // tab bar
            Constraint::Min(0),    // content area
        ])
        .split(size);

    draw_tab_bar(f, chunks[0], app);

    match app.tab {
        Tab::Convert => draw_convert(f, chunks[1], app),
        Tab::Inspect => draw_inspect(f, chunks[1]),
    }
}

fn draw_tab_bar(f: &mut Frame, area: ratatui::layout::Rect, app: &App) {
    let titles: Vec<Line> = Tab::ALL
        .iter()
        .map(|t| {
            if *t == app.tab {
                Line::from(Span::styled(
                    format!(" {} ", t.title()),
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ))
            } else {
                Line::from(Span::styled(
                    format!(" {} ", t.title()),
                    Style::default().fg(Color::DarkGray),
                ))
            }
        })
        .collect();

    let selected = Tab::ALL.iter().position(|t| *t == app.tab).unwrap_or(0);

    let tabs = Tabs::new(titles)
        .block(
            Block::default()
                .title(Span::styled(
                    " AVIF Toolkit ",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray))
                .title_bottom(Line::from(Span::styled(
                    " q=quit  Tab=next tab ",
                    Style::default().fg(Color::DarkGray),
                ))),
        )
        .select(selected)
        .highlight_style(Style::default()); // styling handled per-title above

    f.render_widget(tabs, area);
}
