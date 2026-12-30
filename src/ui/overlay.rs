//! Modal panels: the session picker and the key reference.

use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph},
};

use super::{
    page_title, plural, scrollbar, session_name, style_if,
    text::{fit, fit_tail, one_line, pad, pad_left, wrap},
    theme,
};
use crate::app::{Activity, App, Pane, Regions, SessionRow, Target};
use crate::updates::{Channel, Status as UpdateStatus};

/// Dim the dashboard and open a centered panel, returning its inside. Clicks
/// outside the panel close it.
fn panel(frame: &mut Frame, regions: &mut Regions, title: &str, columns: u16, rows: u16) -> Rect {
    let screen = frame.area();
    // Leave the footer alone: it carries this panel's keys.
    let space = Rect {
        height: screen.height - 1,
        ..screen
    };
    frame.buffer_mut().set_style(space, theme::BACKDROP);
    let (w, h) = (columns.min(space.width), rows.min(space.height));
    let area = Rect::new((space.width - w) / 2, (space.height - h) / 2, w, h);
    regions.overlay(screen, area);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::ACCENT)
        .title(Span::styled(format!(" {title} "), theme::ACCENT_STRONG));
    let inside = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    inside
}

fn name(row: &SessionRow) -> String {
    match &row.id {
        None if row.title.is_empty() => "All sessions".into(),
        None => one_line(&row.title),
        Some(id) => session_name(id, &row.title),
    }
}

pub fn sessions(frame: &mut Frame, app: &mut App, regions: &mut Regions) {
    let count = app.sessions.len();
    let mut cursor = app.session_cursor.min(count.saturating_sub(1));
    let rows = u16::try_from(count + 4).unwrap_or(u16::MAX);
    let columns = (frame.area().width.saturating_sub(4)).clamp(24, 104);
    let inside = panel(frame, regions, "Sessions", columns, rows.max(6));
    if inside.height == 0 || inside.width < 4 {
        return;
    }
    // Two rows below the list: a rule and the full id under the cursor.
    let reserve = if inside.height >= 5 { 2 } else { 0 };
    let list = Rect {
        height: inside.height - reserve,
        ..inside
    };
    let height = list.height as usize;
    let bottom = count.saturating_sub(height);
    let top = if app.sessions_scrolled {
        // Keep the choice on screen: Enter applies it.
        let top = app.session_offset.min(bottom);
        cursor = cursor.clamp(top, top + height - 1);
        top
    } else {
        cursor.saturating_sub(height / 2).min(bottom)
    };
    app.session_offset = top;
    app.session_cursor = cursor;
    regions.pane(inside, Pane::Sessions);

    let max = inside.width as usize;
    let id_width = match max {
        98.. => 36,
        54.. => 9,
        _ => 0,
    };
    let counts = if max >= 44 { 20 } else { 8 };
    let title_width =
        max.saturating_sub(4 + counts + 1 + if id_width > 0 { id_width + 2 } else { 0 });
    for (y, (index, row)) in app
        .sessions
        .iter()
        .enumerate()
        .skip(top)
        .take(height)
        .enumerate()
    {
        let selected = index == cursor;
        let current = row.id == app.session;
        let main = style_if(selected, theme::STRONG, theme::TEXT);
        let live = if row.active > 0 {
            format!("● {}", row.active)
        } else {
            String::new()
        };
        let mut spans = vec![
            Span::styled(if selected { "▌" } else { " " }, theme::ACCENT),
            Span::styled(if current { "✓ " } else { "  " }, theme::ACCENT),
            Span::styled(pad(&name(row), title_width), main),
        ];
        if id_width > 0 {
            let id = fit_tail(&one_line(row.id.as_deref().unwrap_or("")), id_width);
            spans.push(Span::styled(
                format!("  {}", pad(&id, id_width)),
                theme::DIM,
            ));
        }
        if counts == 20 {
            let live = if row.active > 0 {
                format!("{live} active")
            } else {
                live
            };
            spans.push(Span::styled(pad_left(&live, 11), theme::LIVE));
            spans.push(Span::styled(
                pad_left(&plural(row.total, "job"), 9),
                theme::MUTED,
            ));
        } else {
            spans.push(Span::styled(pad_left(&live, 4), theme::LIVE));
            spans.push(Span::styled(
                pad_left(&row.total.to_string(), 4),
                theme::MUTED,
            ));
        }
        let spot = Rect {
            y: list.y + y as u16,
            height: 1,
            ..list
        };
        let base = style_if(selected, theme::SELECTED, theme::TEXT);
        frame.render_widget(Paragraph::new(Line::from(spans)).style(base), spot);
        regions.target(spot, Target::Session(row.id.clone()));
    }
    scrollbar(frame, list, count, top);

    if reserve > 0 {
        let rule = Rect {
            y: list.bottom(),
            height: 1,
            ..inside
        };
        frame.render_widget(Line::styled("─".repeat(max), theme::RULE), rule);
        let about = match app.sessions.get(cursor).map(|row| &row.id) {
            Some(Some(id)) if id.is_empty() => "Jobs whose caller recorded no session".into(),
            Some(Some(id)) => one_line(id),
            Some(None) => "Jobs from every session".into(),
            None => "No sessions found".into(),
        };
        let spot = Rect {
            y: rule.y + 1,
            height: 1,
            ..inside
        };
        frame.render_widget(
            Line::styled(
                format!(" {}", fit(&about, max.saturating_sub(2))),
                theme::MUTED,
            ),
            spot,
        );
    }
}

const KEYS: [(&str, &[(&str, &str)]); 3] = [
    (
        "Navigate",
        &[
            ("j k ↑ ↓", "select"),
            ("→ Enter", "open session or job"),
            ("← Esc", "back, close, clear"),
            ("g", "all jobs or sessions"),
            ("a", "active only, or all"),
            ("/", "search as you type"),
            ("s", "change job order"),
            ("r", "refresh now"),
            ("?", "this help"),
            ("q Ctrl-C", "quit"),
        ],
    ),
    (
        "Jobs and output",
        &[
            ("f", "choose a session"),
            ("Tab S-Tab", "switch view"),
            ("PgUp PgDn", "scroll"),
            ("Home End", "start, follow the end"),
        ],
    ),
    (
        "Mouse",
        &[
            ("Click", "select or press"),
            ("Click ›", "open that session"),
            ("Wheel", "scroll under pointer"),
            ("Drag │", "resize wide panes"),
            ("Shift-drag", "select text"),
        ],
    ),
];

pub fn help(frame: &mut Frame, app: &App, regions: &mut Regions) {
    let section = |index: usize| {
        let (title, keys) = KEYS[index];
        let mut lines = vec![Line::styled(format!(" {title}"), theme::STRONG)];
        lines.extend(keys.iter().map(|(key, label)| {
            Line::from(vec![
                Span::styled(format!(" {key:<10} "), theme::ACCENT),
                Span::styled(*label, theme::TEXT),
            ])
        }));
        lines
    };
    let legend: Vec<_> = if app.browsing_sessions() {
        [
            Activity::Running,
            Activity::Live,
            Activity::Recent,
            Activity::Dormant,
        ]
        .map(theme::activity)
        .into_iter()
        .map(|(glyph, name, style)| match name {
            "recent" => (glyph, "past hour", style),
            _ => (glyph, name, style),
        })
        .collect()
    } else {
        ["running", "queued", "done", "error", "cancelled"]
            .map(|status| {
                let (glyph, style) = theme::status(status);
                (glyph, status, style)
            })
            .into()
    };
    let legend = legend.into_iter().flat_map(|(glyph, name, style)| {
        [
            Span::styled(format!(" {glyph}"), style),
            Span::styled(format!(" {name} "), theme::MUTED),
        ]
    });
    let legend = Line::from(legend.collect::<Vec<_>>());

    let screen = frame.area();
    let two = screen.width >= 70;
    let columns: u16 = if two { 70 } else { 38 };
    let mut left = section(0);
    let mut side = Vec::new();
    if two {
        side = section(1);
        side.push(Line::default());
        side.extend(section(2));
    } else {
        left.extend(section(1));
    }
    let mut below = vec![Line::default(), legend];
    if app.browsing_sessions() {
        let mut notes = Vec::new();
        wrap(
            "Live is open and active in the past hour. Dormant is open without recent activity. Press a for all. Local PID and tmux below.",
            columns.min(screen.width).saturating_sub(4) as usize,
            &mut notes,
        );
        below.extend(
            notes
                .into_iter()
                .map(|line| Line::styled(format!(" {line}"), theme::DIM)),
        );
    }
    if let Some(statuses) = &app.update_statuses {
        below.push(Line::default());
        below.push(Line::styled(" Updates", theme::STRONG));
        for (channel, status) in Channel::ALL.into_iter().zip(statuses) {
            let mut text = Vec::new();
            let description = match (channel, status) {
                (Channel::Codex, UpdateStatus::Updated(_)) => {
                    format!("{} · restart Codex to load it", status.description())
                }
                _ => status.description(),
            };
            wrap(
                &format!("{} · {}", channel.label(), one_line(&description)),
                columns.min(screen.width) as usize - 4,
                &mut text,
            );
            below.extend(text.into_iter().map(|line| {
                Line::styled(
                    format!(" {line}"),
                    style_if(
                        matches!(status, UpdateStatus::Failed(_)),
                        theme::FAIL,
                        theme::MUTED,
                    ),
                )
            }));
        }
    }
    if !app.warnings.is_empty() {
        below.push(Line::default());
        below.push(Line::styled(" Warnings", theme::WAIT));
        let mut rows = Vec::new();
        for warning in &app.warnings {
            wrap(
                &one_line(warning),
                columns.min(screen.width) as usize - 4,
                &mut rows,
            );
        }
        below.extend(
            rows.into_iter()
                .map(|row| Line::styled(format!(" {row}"), theme::MUTED)),
        );
    }
    if !two {
        // Last, so a short terminal cuts these before the legend or warnings.
        below.push(Line::default());
        below.extend(section(2));
    }
    left.resize(left.len().max(side.len()), Line::default());
    let split = left.len() as u16;
    let rows = split + below.len() as u16 + 2;
    let inside = panel(
        frame,
        regions,
        &format!("Keys · {}", page_title(app)),
        columns,
        rows,
    );
    left.extend(below);
    frame.render_widget(Paragraph::new(left), inside);
    if two && inside.width > 36 {
        let spot = Rect {
            x: inside.x + 34,
            width: inside.width - 34,
            height: inside.height.min(split),
            ..inside
        };
        frame.render_widget(Paragraph::new(side), spot);
    }
}
