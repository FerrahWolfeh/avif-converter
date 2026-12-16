//! Settings popup overlay.

use ratatui::{
    layout::{Constraint, Rect},
    style::{Color, Modifier, Style},
    text::Span,
    widgets::{Block, Borders, Cell, Clear, Row, Table, TableState},
    Frame,
};

use crate::app::{App, JobStatus, SettingsField};
use crate::name_fun::Name;

/// Draw a centered settings popup over whatever is under it.
pub fn draw_settings_popup(f: &mut Frame, area: Rect, app: &App) {
    let popup = centered_rect(44, 16, area);

    // Clear the background area first.
    f.render_widget(Clear, popup);

    let running = app.job_status == JobStatus::Running;

    let hint = if running {
        " Esc=close "
    } else {
        " r/Enter=start  ↑↓ navigate  ←→ change  Esc=close "
    };

    let block = Block::default()
        .title(Span::styled(
            " Settings ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Span::styled(hint, Style::default().fg(Color::DarkGray)))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));

    let rows: Vec<Row> = SettingsField::ALL
        .iter()
        .map(|field| {
            let is_active = *field == app.active_field;
            let label_style = if is_active {
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White)
            };

            let value_str = field_value(field, app);
            let value_style = if running {
                Style::default().fg(Color::DarkGray)
            } else if is_active {
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Yellow)
            };

            let arrow = if is_active && !running { " ◀▶" } else { "" };

            Row::new(vec![
                Cell::from(format!(" {}", field.label())).style(label_style),
                Cell::from(format!("{value_str}{arrow}")).style(value_style),
            ])
        })
        .collect();

    let widths = [Constraint::Length(16), Constraint::Min(10)];
    let table = Table::new(rows, widths).block(block).column_spacing(1);

    f.render_stateful_widget(table, popup, &mut TableState::default());
}

fn field_value(field: &SettingsField, app: &App) -> String {
    let s = &app.settings;
    match field {
        SettingsField::Quality => format!("{}", s.quality),
        SettingsField::Speed => format!("{}", s.speed),
        SettingsField::BitDepth => format!("{}-bit", s.bit_depth),
        SettingsField::Threads => {
            if s.threads == 0 {
                "auto".into()
            } else {
                format!("{}", s.threads)
            }
        }
        SettingsField::NameType => name_label(s.name_type),
        SettingsField::Replace => bool_label(s.replace),
        SettingsField::RemoveAlpha => bool_label(s.remove_alpha),
        SettingsField::Score => bool_label(s.score),
    }
}

fn name_label(n: Name) -> String {
    match n {
        Name::MD5 => "md5".into(),
        Name::SHA256 => "sha256".into(),
        Name::Blake2 => "blake2".into(),
        Name::Random => "random".into(),
        Name::Same => "same".into(),
    }
}

fn bool_label(b: bool) -> String {
    if b {
        "yes".into()
    } else {
        "no".into()
    }
}

/// Return a Rect centered in `r` with the given fixed width and height (in columns/rows).
fn centered_rect(width: u16, height: u16, r: Rect) -> Rect {
    let x = r.x + r.width.saturating_sub(width) / 2;
    let y = r.y + r.height.saturating_sub(height) / 2;
    Rect {
        x,
        y,
        width: width.min(r.width),
        height: height.min(r.height),
    }
}
