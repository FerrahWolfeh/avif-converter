//! Convert tab — renders the per-file size-delta table and totals bar.

use bytesize::ByteSize;
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState},
    Frame,
};

use crate::app::{App, JobStatus, RowState};
use crate::encoders::avif::encode::Stage;

// ─── Spinner ────────────────────────────────────────────────────────────────

const SPINNER: &[char] = &['⣾', '⣽', '⣻', '⢿', '⡿', '⣟', '⣯', '⣷'];

fn spinner_char(tick: u64) -> char {
    SPINNER[(tick as usize) % SPINNER.len()]
}

// ─── Colour helpers ─────────────────────────────────────────────────────────

fn delta_color(orig: u64, enc: u64) -> (String, Color) {
    if orig == 0 {
        return ("  n/a".to_string(), Color::DarkGray);
    }
    let pct = (enc as f64 / orig as f64) * 100.0 - 100.0;
    if pct <= 0.0 {
        (format!("{pct:+.1}%"), Color::Green)
    } else {
        (format!("{pct:+.1}%"), Color::Red)
    }
}

fn size_bar(orig: u64, enc: u64, width: usize) -> String {
    if orig == 0 || width == 0 {
        return " ".repeat(width);
    }
    let pct = (1.0 - (enc as f64 / orig as f64)).clamp(0.0, 1.0);
    let filled = (pct * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);
    format!("{}{}", "█".repeat(filled), "░".repeat(empty))
}

// ─── Layout ─────────────────────────────────────────────────────────────────

pub fn draw_convert(f: &mut Frame, area: Rect, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(3)])
        .split(area);

    // The preview takes the right side when there is one and room for it.
    match app.preview_source() {
        Some(source) if chunks[0].width >= 100 => {
            let [table, preview] = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Min(60), Constraint::Percentage(40)])
                .areas(chunks[0]);
            draw_file_table(f, table, app);
            app.preview.draw(f, preview, source);
        }
        _ => draw_file_table(f, chunks[0], app),
    }
    draw_totals(f, chunks[1], app);
}

// ─── File table ─────────────────────────────────────────────────────────────

fn draw_file_table(f: &mut Frame, area: Rect, app: &App) {
    let header_style = Style::default()
        .fg(Color::Cyan)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);

    let header = Row::new(vec![
        Cell::from("Filename").style(header_style),
        Cell::from("Original").style(header_style),
        Cell::from("Encoded").style(header_style),
        Cell::from("Reduction").style(header_style),
        Cell::from("Δ %").style(header_style),
        Cell::from("Time").style(header_style),
        Cell::from("Status").style(header_style),
    ])
    .height(1)
    .bottom_margin(0);

    let available_w = area.width.saturating_sub(2 + 12 + 12 + 14 + 7 + 8 + 12 + 6) as usize;
    let name_w = available_w.max(16);

    let rows: Vec<Row> = app
        .rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let is_cursor = i == app.cursor;
            let is_skipped = row.skipped;

            let cursor_bg = Color::Rgb(35, 35, 55); // subtle highlight for cursor row

            match &row.state {
                RowState::Queued => {
                    let name_text = truncate(&row.name, name_w);
                    let orig_str = if row.orig_size > 0 {
                        ByteSize::b(row.orig_size).to_string()
                    } else {
                        "—".to_string()
                    };

                    let (name_cell, status_cell) = if is_skipped {
                        // Show skipped rows in red with a [skip] badge.
                        (
                            Cell::from(format!("✗ {}", name_text))
                                .style(Style::default().fg(Color::Red)),
                            Cell::from(Span::styled(
                                "[skip] Space=unskip",
                                Style::default().fg(Color::Red),
                            )),
                        )
                    } else {
                        (
                            Cell::from(name_text.clone())
                                .style(Style::default().fg(Color::DarkGray)),
                            Cell::from(Span::styled(
                                if is_cursor {
                                    "queued  Space=skip"
                                } else {
                                    "queued"
                                },
                                Style::default().fg(Color::DarkGray),
                            )),
                        )
                    };

                    let row_style = if is_cursor {
                        Style::default().bg(cursor_bg)
                    } else {
                        Style::default()
                    };

                    Row::new(vec![
                        name_cell,
                        Cell::from(orig_str).style(Style::default().fg(Color::DarkGray)),
                        Cell::from("—").style(Style::default().fg(Color::DarkGray)),
                        Cell::from("░░░░░░░░░░░░").style(Style::default().fg(if is_skipped {
                            Color::Red
                        } else {
                            Color::DarkGray
                        })),
                        Cell::from("—  ").style(Style::default().fg(Color::DarkGray)),
                        Cell::from("—").style(Style::default().fg(Color::DarkGray)),
                        status_cell,
                    ])
                    .style(row_style)
                }

                RowState::Encoding {
                    since, progress, ..
                } => {
                    let elapsed = since.elapsed();
                    let spin = spinner_char(app.tick);
                    let name = truncate(&row.name, name_w);
                    let orig_str = if row.orig_size > 0 {
                        ByteSize::b(row.orig_size).to_string()
                    } else {
                        "—".to_string()
                    };
                    let scanning = || -> String {
                        let pos = (app.tick as usize / 2) % 12;
                        (0..12).map(|i| if i == pos { '▓' } else { '░' }).collect()
                    };
                    let (bar, status): (String, std::borrow::Cow<str>) = match progress.stage() {
                        Stage::Superblocks { done, total } if total > 0 => {
                            let filled = (done * 12 / total).min(12);
                            let bar = format!("{}{}", "▓".repeat(filled), "░".repeat(12 - filled));
                            (bar, format!("{:>3}%", done * 100 / total).into())
                        }
                        Stage::Loading => (scanning(), "loading".into()),
                        Stage::Preparing | Stage::Superblocks { .. } => {
                            (scanning(), "preparing".into())
                        }
                        Stage::Deblocking => ("▓".repeat(12), "deblocking".into()),
                        Stage::Cdef => ("▓".repeat(12), "CDEF".into()),
                        Stage::Restoration => ("▓".repeat(12), "restoration".into()),
                        Stage::Packaging => ("▓".repeat(12), "packaging".into()),
                        Stage::Scoring => ("▓".repeat(12), "scoring".into()),
                        Stage::Saving => ("▓".repeat(12), "saving".into()),
                    };

                    Row::new(vec![
                        Cell::from(name).style(
                            Style::default()
                                .fg(Color::White)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Cell::from(orig_str).style(Style::default().fg(Color::Blue)),
                        Cell::from("—"),
                        Cell::from(bar).style(Style::default().fg(Color::Yellow)),
                        Cell::from("—  "),
                        Cell::from(format!("{:.1}s", elapsed.as_secs_f32()))
                            .style(Style::default().fg(Color::DarkGray)),
                        Cell::from(Span::styled(
                            format!("{spin} {status}"),
                            Style::default()
                                .fg(Color::Yellow)
                                .add_modifier(Modifier::BOLD),
                        )),
                    ])
                }

                RowState::Done {
                    orig,
                    enc,
                    elapsed,
                    score,
                    output,
                } => {
                    let output_name = output
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy())
                        .unwrap_or_default();
                    let name = truncate(&row.name, name_w);
                    let (delta_str, delta_col) = delta_color(*orig, *enc);
                    let bar = size_bar(*orig, *enc, 12);
                    let bar_col = if *enc < *orig {
                        Color::Green
                    } else {
                        Color::Red
                    };

                    let mut status_text = format!("✓ {output_name}");
                    if let Some(s) = score {
                        status_text.push_str(&format!("  s2={s:.1}"));
                    }

                    Row::new(vec![
                        Cell::from(name).style(Style::default().fg(Color::White)),
                        Cell::from(ByteSize::b(*orig).to_string())
                            .style(Style::default().fg(Color::Blue)),
                        Cell::from(ByteSize::b(*enc).to_string())
                            .style(Style::default().fg(Color::Green)),
                        Cell::from(bar).style(Style::default().fg(bar_col)),
                        Cell::from(delta_str)
                            .style(Style::default().fg(delta_col).add_modifier(Modifier::BOLD)),
                        Cell::from(format!("{:.2?}", elapsed))
                            .style(Style::default().fg(Color::DarkGray)),
                        Cell::from(Span::styled(status_text, Style::default().fg(Color::Green))),
                    ])
                }

                RowState::Error(msg) => {
                    let name = truncate(&row.name, name_w);
                    Row::new(vec![
                        Cell::from(name).style(Style::default().fg(Color::Red)),
                        Cell::from("—"),
                        Cell::from("—"),
                        Cell::from("████████████").style(Style::default().fg(Color::Red)),
                        Cell::from("—  "),
                        Cell::from("—"),
                        Cell::from(Span::styled(
                            format!("✗ {}", truncate(msg, 28)),
                            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                        )),
                    ])
                }
            }
        })
        .collect();

    let widths = [
        Constraint::Min(16),
        Constraint::Length(12),
        Constraint::Length(12),
        Constraint::Length(14),
        Constraint::Length(7),
        Constraint::Length(8),
        Constraint::Min(22),
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .block(
            Block::default()
                .title(Span::styled(
                    " Files ",
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ))
                .title_bottom(Line::from(Span::styled(
                    " ↑↓/jk=navigate  Space=skip  r=start  s=settings  x=stop  c=clear ",
                    Style::default().fg(Color::DarkGray),
                )))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray)),
        )
        .row_highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .column_spacing(1);

    // Use TableState::with_selected so ratatui auto-scrolls to keep cursor visible.
    let skipped_count = app.rows.iter().filter(|r| r.skipped).count();
    let title_extra = if skipped_count > 0 {
        format!(" ({skipped_count} skipped)")
    } else {
        String::new()
    };
    let _ = title_extra; // rendered in the block title above; kept for future use

    f.render_stateful_widget(
        table,
        area,
        &mut TableState::default().with_selected(if app.rows.is_empty() {
            None
        } else {
            Some(app.cursor)
        }),
    );
}

// ─── Totals bar ─────────────────────────────────────────────────────────────

fn draw_totals(f: &mut Frame, area: Rect, app: &App) {
    let done = app.done_count;
    let total = app.total_files;
    let errors = app.error_count;
    let skipped = app.rows.iter().filter(|r| r.skipped).count();

    let frac = if total > 0 {
        done as f64 / total as f64
    } else {
        0.0
    };
    let bar_w = 10usize;
    let filled = (frac * bar_w as f64).round() as usize;
    let progress_bar = format!(
        "[{}{}]",
        "█".repeat(filled),
        "░".repeat(bar_w.saturating_sub(filled))
    );

    let ratio_str = if app.total_orig > 0 {
        let pct = (app.total_enc as f64 / app.total_orig as f64) * 100.0 - 100.0;
        let ratio = app.total_orig as f64 / app.total_enc.max(1) as f64;
        format!(
            "{}  ->  {}  ({:+.1}%,  ~{:.1}x smaller)",
            ByteSize::b(app.total_orig),
            ByteSize::b(app.total_enc),
            pct,
            ratio,
        )
    } else {
        String::new()
    };

    let elapsed_str = match app.job_status {
        JobStatus::Idle => {
            if app.rows.is_empty() {
                "  No files found".to_string()
            } else {
                format!(
                    "  {} file(s) ready{}",
                    app.rows.len() - skipped,
                    if skipped > 0 {
                        format!("  ({skipped} skipped)")
                    } else {
                        String::new()
                    }
                )
            }
        }
        JobStatus::Running => "  Encoding…".to_string(),
        JobStatus::Stopping => "  Stopping after the files in progress…".to_string(),
        JobStatus::Done => {
            let verb = if app.run_cancelled { "Stopped" } else { "Done" };
            match app.run_elapsed {
                Some(d) => format!("  {verb} after {d:.2?}"),
                None => format!("  {verb}"),
            }
        }
    };

    let err_str = match (&app.message, errors) {
        (Some(msg), _) => format!("  ! {msg}"),
        (None, 0) => String::new(),
        (None, n) => format!("  ! {n} error(s)"),
    };

    let ratio_col = if app.total_enc < app.total_orig.max(1) {
        Color::Green
    } else if app.total_orig == 0 {
        Color::DarkGray
    } else {
        Color::Red
    };

    let line = Line::from(vec![
        Span::styled("  ", Style::default()),
        Span::styled(progress_bar, Style::default().fg(Color::Cyan)),
        Span::styled("  Files: ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!("{done}/{total}"),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("   "),
        Span::styled(ratio_str, Style::default().fg(ratio_col)),
        Span::styled(elapsed_str, Style::default().fg(Color::DarkGray)),
        Span::styled(
            err_str,
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
    ]);

    let border_col = if app.pipeline_done {
        Color::Green
    } else if done > 0 {
        Color::Yellow
    } else {
        Color::DarkGray
    };

    f.render_widget(
        Paragraph::new(line).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border_col)),
        ),
        area,
    );
}

// ─── Helpers ────────────────────────────────────────────────────────────────

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!(
            "{}…",
            s.chars().take(max.saturating_sub(1)).collect::<String>()
        )
    }
}
