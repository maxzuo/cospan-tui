//! The session page: one row per Codex session, with its Cospan job counts.

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

use super::{
    Notice, draw_notice, folder, home_path, indent, scrollbar, session_name, style_if,
    text::{ago, fit, fit_tail, one_line, pad, pad_left, width},
    theme,
};
use crate::app::{Activity, App, Pane, Regions, SessionRow, Target};

pub fn name(row: &SessionRow) -> String {
    session_name(row.id.as_deref().unwrap_or(""), &row.title)
}

/// Column widths; zero hides a column.
struct Columns {
    state: usize,
    title: usize,
    project: usize,
    jobs: usize,
    updated: usize,
}

impl Columns {
    fn new(app: &App, total: usize) -> Self {
        let state = if total >= 64 { 7 } else { 0 };
        let project = if total >= 56 {
            let rows = (0..app.browser.visible.len()).filter_map(|i| app.browser.get(i));
            let widest = rows.map(|row| width(&folder(&row.cwd))).max().unwrap_or(0);
            widest.clamp(7, (total / 5).clamp(9, 28))
        } else {
            0
        };
        let jobs = if total >= 56 { 10 } else { 6 };
        let updated = if total >= 40 { 8 } else { 0 };
        let fixed = [state, project, jobs, updated];
        let used: usize = fixed.iter().filter(|&&w| w > 0).map(|w| w + 2).sum();
        Self {
            state,
            // Marker, glyph and space in front; gap, arrow and scrollbar behind.
            title: total.saturating_sub(3 + 2 + 2 + used),
            project,
            jobs,
            updated,
        }
    }
}

pub fn draw(frame: &mut Frame, app: &mut App, regions: &mut Regions, area: Rect) {
    if app.browser.visible.is_empty() {
        draw_empty(frame, app, regions, area);
        return;
    }
    if area.height < 2 {
        return;
    }
    // Two rows below the list: a rule, then the selected session's ID and path.
    let about = if area.height >= 8 { 2 } else { 0 };
    let list = Rect {
        y: area.y + 1,
        height: area.height - 1 - about,
        ..area
    };
    let height = list.height as usize;
    let top = scroll(app, height);
    let columns = Columns::new(app, area.width as usize);
    regions.pane(area, Pane::Browser);

    frame.render_widget(heading(&columns), Rect { height: 1, ..area });
    let browser = &app.browser;
    for (y, index) in (top..browser.visible.len()).take(height).enumerate() {
        let Some(row) = browser.get(index) else {
            break;
        };
        let selected = index == browser.selected;
        let spot = Rect::new(list.x, list.y + y as u16, list.width, 1);
        let style = style_if(selected, theme::SELECTED, theme::TEXT);
        let line = session_line(row, &columns, app.now, selected);
        frame.render_widget(Paragraph::new(line).style(style), spot);

        let id = row.id.clone().unwrap_or_default();
        regions.target(spot, Target::Browse(id.clone()));
        let arrow = Rect {
            x: spot.right().saturating_sub(4),
            width: 4,
            ..spot
        };
        regions.target(arrow.intersection(spot), Target::Open(id));
    }
    scrollbar(frame, list, browser.visible.len(), top);

    if let (true, Some(row)) = (about > 0, browser.current()) {
        let max = area.width as usize;
        let rule = Rect {
            y: list.bottom(),
            height: 1,
            ..area
        };
        frame.render_widget(Line::styled("─".repeat(max), theme::RULE), rule);
        let spot = Rect {
            y: rule.y + 1,
            ..rule
        };
        frame.render_widget(
            indent(about_line(row, app.now, max.saturating_sub(2))),
            spot,
        );
    }
}

/// Settle the offset: show the selection unless the wheel moved off it, and
/// leave no blank rows below the last session.
fn scroll(app: &mut App, height: usize) -> usize {
    let browser = &mut app.browser;
    let count = browser.visible.len();
    let selected = browser.selected.min(count.saturating_sub(1));
    let mut top = browser.offset.min(count.saturating_sub(height));
    if !browser.scrolled {
        top = top.clamp((selected + 1).saturating_sub(height), selected);
    }
    browser.scrolled &= !(top..top + height).contains(&selected);
    browser.selected = selected;
    browser.offset = top;
    // Keep one row of context between pages.
    browser.page = height.saturating_sub(1).max(1);
    top
}

fn heading(columns: &Columns) -> Line<'static> {
    let mut out = String::from("   ");
    for (name, size) in [
        ("STATE", columns.state),
        ("SESSION", columns.title),
        ("PROJECT", columns.project),
    ] {
        if size > 0 {
            out.push_str(&pad(name, size));
            out.push_str("  ");
        }
    }
    let jobs = if columns.jobs >= 10 {
        "ACTIVE/ALL"
    } else {
        "JOBS"
    };
    out.push_str(&pad_left(jobs, columns.jobs));
    if columns.updated > 0 {
        out.push_str("  ");
        out.push_str(&pad_left("UPDATED", columns.updated));
    }
    Line::styled(out, theme::DIM)
}

fn session_line(row: &SessionRow, columns: &Columns, now: i64, selected: bool) -> Line<'static> {
    let activity = row.activity(now);
    let (glyph, state, state_style) = theme::activity(activity);
    let busy = matches!(activity, Activity::Running | Activity::Live);
    let main = match (selected, busy) {
        (true, _) => theme::STRONG,
        (_, true) => theme::TEXT,
        _ => theme::MUTED,
    };
    let side = style_if(selected || busy, theme::MUTED, theme::DIM);
    let mut spans = vec![
        Span::styled(if selected { "▌" } else { " " }, theme::ACCENT),
        Span::styled(format!("{glyph} "), state_style),
    ];
    for (text, size, style) in [
        (state.to_owned(), columns.state, state_style),
        (name(row), columns.title, main),
        (folder(&row.cwd), columns.project, side),
    ] {
        if size > 0 {
            spans.push(Span::styled(pad(&text, size) + "  ", style));
        }
    }
    let jobs = if row.total > 0 {
        format!("{}/{}", row.active, row.total)
    } else {
        "–".into()
    };
    spans.push(Span::styled(
        pad_left(&jobs, columns.jobs),
        style_if(row.active > 0, theme::LIVE, side),
    ));
    if columns.updated > 0 {
        let age = if row.updated > 0 {
            ago(now - row.updated)
        } else {
            "–".into()
        };
        let age = pad_left(&age, columns.updated);
        spans.push(Span::styled(format!("  {age}"), side));
    }
    spans.push(Span::styled(
        "  ›",
        style_if(selected, theme::ACCENT, theme::DIM),
    ));
    Line::from(spans)
}

fn about_line(row: &SessionRow, now: i64, max: usize) -> Vec<Span<'static>> {
    let id = one_line(row.id.as_deref().unwrap_or(""));
    if id.is_empty() {
        let text = "Jobs whose caller recorded no session";
        return vec![Span::styled(fit(text, max), theme::MUTED)];
    }
    let id = fit_tail(&id, max);
    let mut room = max.saturating_sub(width(&id));
    let mut spans = vec![Span::styled(id, theme::MUTED)];
    if let Some((owner, style)) = owner_label(row, now)
        && room >= 10
    {
        let shown = fit(&owner, room - 2);
        room = room.saturating_sub(width(&shown) + 2);
        spans.push(Span::styled(format!("  {shown}"), style));
    }
    if room >= 14 && !row.cwd.is_empty() {
        let path = fit_tail(&home_path(&row.cwd), room - 2);
        spans.push(Span::styled(format!("  {path}"), theme::DIM));
    }
    spans
}

fn owner_label(row: &SessionRow, now: i64) -> Option<(String, Style)> {
    if let Some(owner) = &row.owner {
        let mut label = format!("pid {}", owner.pid);
        if let Some(session) = owner
            .tmux_session
            .as_deref()
            .map(one_line)
            .filter(|s| !s.is_empty())
        {
            label.push_str(" · tmux ");
            label.push_str(&session);
            if let Some(pane) = owner
                .tmux_pane
                .as_deref()
                .map(one_line)
                .filter(|s| !s.is_empty())
            {
                label.push(':');
                label.push_str(&pane);
            }
        }
        let style = if row.activity(now) == Activity::Dormant {
            theme::WAIT
        } else {
            theme::TEXT
        };
        Some((label, style))
    } else if row.live {
        Some(("owner unavailable".into(), theme::DIM))
    } else {
        None
    }
}

/// Say why the page is empty and offer the keys that change it.
fn draw_empty(frame: &mut Frame, app: &App, regions: &mut Regions, area: Rect) {
    let browser = &app.browser;
    let mut notice = if app.loading {
        Notice::new(
            "Loading sessions…",
            "Reading Codex sessions and Cospan jobs",
        )
    } else if browser.rows.is_empty() {
        Notice::new(
            "No Codex sessions yet",
            "Sessions appear here when Codex starts one",
        )
    } else if !browser.query.is_empty() {
        Notice::new("No sessions match this search", "").action(
            "Esc",
            KeyCode::Esc,
            "clears the search",
        )
    } else {
        Notice::new(
            "No active sessions",
            "None is running or changed in the past hour",
        )
    };
    if !app.loading && !browser.all && !browser.rows.is_empty() {
        notice = notice.action(
            "a",
            KeyCode::Char('a'),
            "includes dormant and older sessions",
        );
    }
    if !app.jobs.is_empty() {
        notice = notice.action("g", KeyCode::Char('g'), "shows all Cospan jobs");
    }
    draw_notice(frame, regions, area, notice);
}
