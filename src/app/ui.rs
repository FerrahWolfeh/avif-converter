//! Top-level draw function.

use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Tabs},
    Frame,
};

use crate::app::tabs::convert::draw_convert;
use crate::app::tabs::inspect::draw_inspect;
use crate::app::tabs::settings::draw_settings_popup;
use crate::app::{App, Tab};

pub fn draw(f: &mut Frame, app: &App) {
    let size = f.area();

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(0)])
        .split(size);

    draw_tab_bar(f, chunks[0], app);

    match app.tab {
        Tab::Convert => draw_convert(f, chunks[1], app),
        Tab::Inspect => draw_inspect(f, chunks[1], app),
    }

    // Draw settings popup on top of everything when open.
    if app.settings_open {
        draw_settings_popup(f, size, app);
    }
}

fn draw_tab_bar(f: &mut Frame, area: Rect, app: &App) {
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

    let hint = if app.tab == Tab::Convert {
        " r=start  s=settings  p=preview  v=compare  x=stop  c=clear  q=quit "
    } else {
        " Tab=switch  q=quit "
    };

    let tabs = Tabs::new(titles)
        .block(
            Block::default()
                .title(Span::styled(
                    " AVIF Toolkit ",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ))
                .title_bottom(Line::from(Span::styled(
                    hint,
                    Style::default().fg(Color::DarkGray),
                )))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray)),
        )
        .select(selected)
        .highlight_style(Style::default());

    f.render_widget(tabs, area);
}
