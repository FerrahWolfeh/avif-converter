//! Inspect tab — expandable ISOBMFF box tree on the left, detail panel on the right.

use bytesize::ByteSize;
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState},
    Frame,
};

use crate::app::{App, FlatNode};
use crate::isobmff::{BoxDetail, ImageProps};

// ─── Entry ────────────────────────────────────────────────────────────────────

pub fn draw_inspect(f: &mut Frame, area: Rect, app: &App) {
    let insp = &app.inspect;

    // Header: file path being inspected.
    let header_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Min(0)])
        .split(area);

    let path_str = insp
        .file_path
        .as_deref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "No file selected — navigate Convert tab cursor then press Tab".into());

    let path_span = Span::styled(&path_str, Style::default().fg(Color::Cyan));
    f.render_widget(Paragraph::new(path_span), header_chunks[0]);

    // Error placeholder.
    if let Some(err) = &insp.error {
        let msg = Paragraph::new(Span::styled(
            format!("⚠  {err}"),
            Style::default().fg(Color::Red),
        ))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Red)),
        );
        f.render_widget(msg, header_chunks[1]);
        return;
    }

    if insp.parsed.is_none() && insp.file_path.is_none() {
        let msg = Paragraph::new(Span::styled(
            "Switch to the Convert tab, move the cursor to a file, then press Tab to inspect it.",
            Style::default().fg(Color::DarkGray),
        ))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray)),
        );
        f.render_widget(msg, header_chunks[1]);
        return;
    }

    // Two-column split: tree (60%) | detail (40%).
    let split = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
        .split(header_chunks[1]);

    draw_box_tree(f, split[0], app);
    draw_detail_panel(f, split[1], app);
}

// ─── Box tree ─────────────────────────────────────────────────────────────────

fn draw_box_tree(f: &mut Frame, area: Rect, app: &App) {
    let insp = &app.inspect;

    let rows: Vec<Row> = insp
        .flat
        .iter()
        .enumerate()
        .map(|(i, node)| build_tree_row(node, i == insp.cursor))
        .collect();

    let widths = [Constraint::Min(24), Constraint::Length(10)];

    let table = Table::new(rows, widths)
        .block(
            Block::default()
                .title(Span::styled(
                    " Box Tree ",
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ))
                .title_bottom(Line::from(Span::styled(
                    " j/k=navigate  Enter/Space=expand ",
                    Style::default().fg(Color::DarkGray),
                )))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray)),
        )
        .column_spacing(1);

    f.render_stateful_widget(
        table,
        area,
        &mut TableState::default().with_selected(if insp.flat.is_empty() {
            None
        } else {
            Some(insp.cursor)
        }),
    );
}

fn build_tree_row(node: &FlatNode, is_cursor: bool) -> Row<'static> {
    let indent = "  ".repeat(node.depth);
    let icon = if node.has_children {
        if node.is_expanded {
            "▼ "
        } else {
            "▶ "
        }
    } else {
        "─ "
    };

    let name = std::str::from_utf8(&node.fourcc)
        .unwrap_or("????")
        .to_owned();
    let label = format!("{indent}{icon}{name}");

    let summary = box_summary(node);

    let (label_style, size_style) = if is_cursor {
        (
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
            Style::default().fg(Color::Black).bg(Color::Cyan),
        )
    } else if node.has_children {
        (
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
            Style::default().fg(Color::DarkGray),
        )
    } else {
        (
            Style::default().fg(Color::White),
            Style::default().fg(Color::DarkGray),
        )
    };

    let size_str = if node.size > 0 {
        ByteSize::b(node.size as u64).to_string()
    } else {
        String::new()
    };

    let label_cell = Cell::from(format!("{label}  {summary}")).style(label_style);
    let size_cell = Cell::from(size_str).style(size_style);

    Row::new(vec![label_cell, size_cell])
}

fn box_summary(node: &FlatNode) -> String {
    match &node.detail {
        BoxDetail::Ftyp { major_brand, .. } => {
            format!(
                "brand={}",
                std::str::from_utf8(major_brand).unwrap_or("????")
            )
        }
        BoxDetail::Ispe { width, height } => format!("{width}×{height}"),
        BoxDetail::Av1C {
            seq_profile,
            high_bitdepth,
            twelve_bit,
            ..
        } => {
            let bits = if *twelve_bit {
                12
            } else if *high_bitdepth {
                10
            } else {
                8
            };
            format!("profile={seq_profile} {bits}-bit")
        }
        BoxDetail::Colr {
            primaries,
            transfer,
            ..
        } => {
            format!("nclx p={primaries} t={transfer}")
        }
        BoxDetail::Pixi { depth, channels } => format!("{channels}ch {depth}bit"),
        BoxDetail::Icc { profile } => format!("ICC {} bytes", profile.len()),
        BoxDetail::Irot { turns } => format!("{}° anticlockwise", u32::from(*turns) * 90),
        BoxDetail::Imir { axis: 0 } => "top ↔ bottom".to_owned(),
        BoxDetail::Imir { .. } => "left ↔ right".to_owned(),
        BoxDetail::Infe { id, item_type, .. } => {
            let t = std::str::from_utf8(item_type).unwrap_or("????");
            format!("id={id} type={t}")
        }
        BoxDetail::Pitm { primary_id } => format!("item={primary_id}"),
        BoxDetail::Iloc { items } => format!("{} item(s)", items.len()),
        BoxDetail::Ipma { entries } => format!("{} item(s)", entries.len()),
        BoxDetail::Iref { refs } => refs
            .iter()
            .map(|r| format!("{} {}→{:?}", fourcc_str(&r.kind), r.from, r.to))
            .collect::<Vec<_>>()
            .join(" "),
        BoxDetail::AuxC { urn } => urn.rsplit(':').next().unwrap_or_default().to_owned(),
        BoxDetail::Unknown => String::new(),
    }
}

// ─── Detail panel ─────────────────────────────────────────────────────────────

fn draw_detail_panel(f: &mut Frame, area: Rect, app: &App) {
    let insp = &app.inspect;
    let parsed = match &insp.parsed {
        Some(p) => p,
        None => {
            f.render_widget(
                Block::default()
                    .title(" Detail ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::DarkGray)),
                area,
            );
            return;
        }
    };

    // Split detail panel: props (top) + exif (bottom).
    let has_exif = !parsed.exif_tags.is_empty();
    let exif_h = if has_exif {
        (parsed.exif_tags.len() + 4).min(area.height as usize / 2) as u16
    } else {
        0
    };
    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(0), Constraint::Length(exif_h)])
        .split(area);

    // Top: box-specific detail for the currently-highlighted node.
    draw_node_detail(f, split[0], insp.flat.get(insp.cursor), &parsed.props);

    // Bottom: EXIF tags if present.
    if has_exif {
        draw_exif_panel(f, split[1], &parsed.exif_tags);
    }
}

fn draw_node_detail(f: &mut Frame, area: Rect, node: Option<&FlatNode>, props: &ImageProps) {
    let mut lines: Vec<Line> = Vec::new();

    // Always show the image properties summary at the top.
    if props.width > 0 || props.height > 0 {
        push_kv(
            &mut lines,
            "Dimensions",
            &format!("{}×{}", props.width, props.height),
        );
    }
    if let Some(bd) = props.bit_depth {
        push_kv(&mut lines, "Bit depth", &format!("{bd}-bit"));
    }
    push_kv(&mut lines, "Subsampling", props.subsampling());
    if props.has_alpha {
        push_kv(&mut lines, "Alpha", "yes");
    }
    if props.primaries.is_some() {
        push_kv(&mut lines, "Primaries", props.primaries_name());
        push_kv(&mut lines, "Transfer", props.transfer_name());
        push_kv(&mut lines, "Matrix", props.matrix_name());
        push_kv(
            &mut lines,
            "Full range",
            if props.full_range.unwrap_or(false) {
                "yes"
            } else {
                "no"
            },
        );
    }

    // If the highlighted node has specific detail, show it after a divider.
    if let Some(n) = node {
        if !matches!(n.detail, BoxDetail::Unknown) {
            lines.push(Line::from(Span::styled(
                "─────────────────────────",
                Style::default().fg(Color::DarkGray),
            )));
            let box_name = std::str::from_utf8(&n.fourcc).unwrap_or("????");
            lines.push(Line::from(Span::styled(
                format!(" {box_name} "),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )));
            push_box_detail_lines(&mut lines, &n.detail);
        }
    }

    let block = Block::default()
        .title(Span::styled(
            " Detail ",
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));

    f.render_widget(Paragraph::new(lines).block(block), area);
}

fn push_box_detail_lines(lines: &mut Vec<Line<'static>>, detail: &BoxDetail) {
    match detail {
        BoxDetail::Ftyp {
            major_brand,
            compatible,
        } => {
            push_kv(
                lines,
                "Major brand",
                std::str::from_utf8(major_brand).unwrap_or("????"),
            );
            let compat: Vec<&str> = compatible
                .iter()
                .filter_map(|b| std::str::from_utf8(b).ok())
                .collect();
            push_kv(lines, "Compatible", &compat.join(", "));
        }
        BoxDetail::Ispe { width, height } => {
            push_kv(lines, "Width", &width.to_string());
            push_kv(lines, "Height", &height.to_string());
        }
        BoxDetail::Av1C {
            seq_profile,
            seq_level,
            high_bitdepth,
            twelve_bit,
            monochrome,
            sub_x,
            sub_y,
        } => {
            push_kv(lines, "seq_profile", &seq_profile.to_string());
            push_kv(lines, "seq_level", &seq_level.to_string());
            push_kv(lines, "high_bitdepth", bool_str(*high_bitdepth));
            push_kv(lines, "twelve_bit", bool_str(*twelve_bit));
            push_kv(lines, "monochrome", bool_str(*monochrome));
            push_kv(lines, "chroma_sub_x", bool_str(*sub_x));
            push_kv(lines, "chroma_sub_y", bool_str(*sub_y));
        }
        BoxDetail::Colr {
            primaries,
            transfer,
            matrix,
            full_range,
        } => {
            push_kv(lines, "colour_type", "nclx");
            push_kv(lines, "primaries", &primaries.to_string());
            push_kv(lines, "transfer", &transfer.to_string());
            push_kv(lines, "matrix", &matrix.to_string());
            push_kv(lines, "full_range", bool_str(*full_range));
        }
        BoxDetail::Pixi { channels, depth } => {
            push_kv(lines, "channels", &channels.to_string());
            push_kv(lines, "depth", &depth.to_string());
        }
        BoxDetail::Icc { profile } => {
            push_kv(lines, "colour_type", "ICC");
            push_kv(lines, "bytes", &profile.len().to_string());
        }
        BoxDetail::Irot { turns } => push_kv(lines, "quarter_turns", &turns.to_string()),
        BoxDetail::Imir { axis } => push_kv(lines, "axis", &axis.to_string()),
        BoxDetail::Infe { id, item_type, .. } => {
            push_kv(lines, "item_id", &id.to_string());
            push_kv(
                lines,
                "item_type",
                std::str::from_utf8(item_type).unwrap_or("????"),
            );
        }
        BoxDetail::Pitm { primary_id } => push_kv(lines, "primary_item", &primary_id.to_string()),
        BoxDetail::Iloc { items } => {
            for it in items {
                let extents = it
                    .extents
                    .iter()
                    .map(|(off, len)| format!("off={off} len={len}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let method = match it.construction_method {
                    0 => "",
                    1 => " (idat)",
                    _ => " (item)",
                };
                push_item_line(lines, it.item_id, format!("{extents}{method}"));
            }
        }
        BoxDetail::Ipma { entries } => {
            for e in entries {
                let props = e
                    .props
                    .iter()
                    .map(|(i, essential)| format!("{i}{}", if *essential { "!" } else { "" }))
                    .collect::<Vec<_>>()
                    .join(" ");
                push_item_line(lines, e.item_id, format!("props {props}"));
            }
        }
        BoxDetail::Iref { refs } => {
            for r in refs {
                push_item_line(
                    lines,
                    r.from,
                    format!("{} → {:?}", fourcc_str(&r.kind), r.to),
                );
            }
        }
        BoxDetail::AuxC { urn } => push_kv(lines, "aux_type", urn),
        BoxDetail::Unknown => {}
    }
}

fn draw_exif_panel(f: &mut Frame, area: Rect, tags: &[(String, String)]) {
    let rows: Vec<Row> = tags
        .iter()
        .map(|(k, v)| {
            Row::new(vec![
                Cell::from(format!("  {k}")).style(Style::default().fg(Color::Cyan)),
                Cell::from(v.clone()).style(Style::default().fg(Color::White)),
            ])
        })
        .collect();

    let widths = [Constraint::Length(22), Constraint::Min(10)];

    let table = Table::new(rows, widths)
        .block(
            Block::default()
                .title(Span::styled(
                    " EXIF ",
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Yellow)),
        )
        .column_spacing(1);

    f.render_widget(table, area);
}

// ─── Helpers ─────────────────────────────────────────────────────────────────

fn fourcc_str(f: &[u8; 4]) -> &str {
    std::str::from_utf8(f).unwrap_or("????")
}

fn push_item_line(lines: &mut Vec<Line<'static>>, id: u32, text: String) {
    lines.push(Line::from(vec![
        Span::styled(format!("  id={id:<3} "), Style::default().fg(Color::Yellow)),
        Span::styled(text, Style::default().fg(Color::White)),
    ]));
}

fn push_kv(lines: &mut Vec<Line<'static>>, key: &'static str, value: &str) {
    lines.push(Line::from(vec![
        Span::styled(format!("  {key:<16}"), Style::default().fg(Color::DarkGray)),
        Span::styled(value.to_owned(), Style::default().fg(Color::White)),
    ]));
}

fn bool_str(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}
