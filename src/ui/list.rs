//! The job table, optionally grouped by calling session.

use std::collections::HashMap;

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::Paragraph,
};

use super::{
    Notice, draw_notice, elapsed, model, plural, project, scrollbar, session_name, style_if, task,
    text::{ago, duration, fit, one_line, pad, pad_left, width},
    theme,
};
use crate::{
    app::{App, Pane, Regions, Sort, Target},
    data::Job,
};

/// A screen row: a session heading, or a job by its index in `app.visible`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Row {
    Group(usize),
    Job(usize),
}

fn job(app: &App, index: usize) -> Option<&Job> {
    app.jobs.get(*app.visible.get(index)?)
}

fn starts_group(app: &App, index: usize) -> bool {
    let session = |i| job(app, i).map(|job| job.session.as_str());
    index == 0 || session(index) != session(index - 1)
}

pub fn rows_wanted(app: &App) -> usize {
    let groups = match app.sort {
        Sort::Session => (0..app.visible.len())
            .filter(|&i| starts_group(app, i))
            .count(),
        _ => 0,
    };
    app.visible.len() + groups
}

/// Rows shown from `offset`. The first group heading repeats, so a job is never
/// on screen without its session.
fn window(app: &App, offset: usize, height: usize, grouped: bool) -> Vec<Row> {
    let mut rows = Vec::with_capacity(height + 1);
    for index in offset..app.visible.len() {
        if rows.len() >= height {
            break;
        }
        if grouped && (index == offset || starts_group(app, index)) {
            rows.push(Row::Group(index));
        }
        rows.push(Row::Job(index));
    }
    rows.truncate(height);
    if matches!(rows.last(), Some(Row::Group(_))) {
        rows.pop();
    }
    rows
}

/// Move the offset as little as possible to show the selection without leaving
/// blank rows below the last job. A list scrolled by the wheel stays put.
fn scroll_to_selection(app: &mut App, height: usize, grouped: bool) -> Vec<Row> {
    let last = app.visible.len().saturating_sub(1);
    let selected = app.selected;
    let mut offset = if app.list_scrolled {
        app.offset.min(last)
    } else {
        let lowest = (selected + 1).saturating_sub(height);
        app.offset.clamp(lowest, selected)
    };
    let mut rows = window(app, offset, height, grouped);
    while !app.list_scrolled && offset < selected && !rows.contains(&Row::Job(selected)) {
        offset += 1;
        rows = window(app, offset, height, grouped);
    }
    while offset > 0 && rows.contains(&Row::Job(last)) {
        let earlier = window(app, offset - 1, height, grouped);
        if !earlier.contains(&Row::Job(last)) {
            break;
        }
        offset -= 1;
        rows = earlier;
    }
    app.offset = offset;
    app.list_scrolled &= !rows.contains(&Row::Job(selected));
    rows
}

/// Column widths; zero hides a column.
#[derive(Default)]
struct Columns {
    status: usize,
    agent: usize,
    project: usize,
    task: usize,
    session: usize,
    age: usize,
}

const TIME: usize = 6;

impl Columns {
    fn new(app: &App, total: usize) -> Self {
        // Columns shrink to their content so the task gets every spare cell.
        let widest = |cap: usize, floor: usize, text: fn(&Job) -> String| {
            let jobs = (0..app.visible.len()).filter_map(|i| job(app, i));
            jobs.map(|job| width(&text(job)))
                .max()
                .unwrap_or(0)
                .clamp(floor, cap)
        };
        let mut columns = Self::default();
        if total >= 72 {
            columns.status = 9;
        }
        if total >= 40 {
            columns.agent = widest((total / 5).clamp(8, 26), 5, agent);
        }
        if total >= 56 {
            columns.project = widest((total / 6).clamp(9, 24), 7, project);
        }
        if total >= 100 && app.sort != Sort::Session {
            columns.session = (total / 5).min(32);
        }
        if total >= 90 {
            columns.age = 8;
        }
        let Self {
            status,
            agent,
            project,
            session,
            age,
            ..
        } = columns;
        let fixed = [status, agent, project, session, age, TIME];
        let gaps: usize = fixed.iter().filter(|&&w| w > 0).map(|w| w + 2).sum();
        // Marker, glyph and space in front; scrollbar and margin behind.
        columns.task = total.saturating_sub(3 + 1 + gaps);
        columns
    }
}

fn agent(job: &Job) -> String {
    let (target, model) = (one_line(&job.target), model(job));
    match (target.is_empty(), model.is_empty()) {
        (false, false) => format!("{target} {model}"),
        (true, true) => "–".into(),
        _ => target + &model,
    }
}

pub fn draw(frame: &mut Frame, app: &mut App, regions: &mut Regions, area: Rect) {
    if area.height < 2 {
        return;
    }
    let height = area.height as usize - 1;
    let grouped = app.sort == Sort::Session && height >= 3;
    let rows = scroll_to_selection(app, height, grouped);
    let columns = Columns::new(app, area.width as usize);
    regions.pane(area, Pane::Jobs);

    let mut counts: HashMap<&str, (usize, usize)> = HashMap::new();
    if grouped {
        for job in (0..app.visible.len()).filter_map(|i| job(app, i)) {
            let count = counts.entry(&job.session).or_default();
            count.0 += 1;
            count.1 += usize::from(job.active());
        }
    }

    frame.render_widget(heading(&columns), Rect { height: 1, ..area });
    for (y, row) in rows.iter().enumerate() {
        let spot = Rect::new(area.x, area.y + 1 + y as u16, area.width, 1);
        match *row {
            Row::Group(index) => {
                if let Some(job) = job(app, index) {
                    let count = counts
                        .get(job.session.as_str())
                        .copied()
                        .unwrap_or_default();
                    frame.render_widget(group_line(job, count, area.width as usize), spot);
                }
            }
            Row::Job(index) => {
                if let Some(job) = job(app, index) {
                    let selected = index == app.selected;
                    let task = distinct_task(app, index, columns.task);
                    let line = job_line(job, &task, &columns, app.now, selected);
                    let style = style_if(selected, theme::SELECTED, theme::TEXT);
                    frame.render_widget(Paragraph::new(line).style(style), spot);
                    regions.target(spot, Target::Job(job.id.clone()));
                }
            }
        }
    }
    let shown = rows.iter().filter(|row| matches!(row, Row::Job(_))).count();
    if shown < app.visible.len() {
        let track = Rect::new(area.x, area.y + 1, area.width, height as u16);
        // Headings take screen rows but are not jobs; scale the thumb to jobs.
        let total = app.visible.len() + height - shown;
        scrollbar(frame, track, total, app.offset);
    }
}

fn heading(columns: &Columns) -> Line<'static> {
    let mut out = String::from("   ");
    let cells = [
        ("STATUS", columns.status),
        ("AGENT", columns.agent),
        ("PROJECT", columns.project),
        ("TASK", columns.task),
        ("SESSION", columns.session),
    ];
    for (name, size) in cells {
        push_cell(&mut out, name, size);
    }
    out.push_str(&pad_left("TIME", TIME));
    if columns.age > 0 {
        out.push_str("  ");
        out.push_str(&pad_left("ENDED", columns.age));
    }
    Line::styled(out, theme::DIM)
}

/// Batches of jobs often open with the same words, which makes their truncated
/// tasks look identical. Shorten what a task shares with its neighbors so the
/// part that differs is on screen.
fn distinct_task(app: &App, index: usize, max: usize) -> String {
    let own = task_at(app, index).unwrap_or_default();
    if max < 16 || width(&own) <= max {
        return own;
    }
    let lead = max / 3;
    let neighbors = [index.checked_sub(1), index.checked_add(1)];
    let shared = neighbors
        .into_iter()
        .flatten()
        .filter_map(|i| task_at(app, i));
    let shared = shared
        .filter(|other| *other != own)
        .map(|other| {
            let pairs = own.char_indices().zip(other.chars());
            pairs
                .take_while(|((_, a), b)| a == b)
                .map(|((at, a), _)| at + a.len_utf8())
                .last()
        })
        .max()
        .flatten()
        .unwrap_or(0);
    // Back up to the start of the differing word or path segment.
    let start = own[..shared].rfind([' ', '/']).map_or(0, |at| at + 1);
    // Leave tasks alone when their difference is already in view.
    if width(&own[..start]) + 8 <= max {
        return own;
    }
    format!("{} {}", fit(&own, lead), &own[start..])
}

fn task_at(app: &App, index: usize) -> Option<String> {
    job(app, index).map(task)
}

fn push_cell(out: &mut String, text: &str, size: usize) {
    if size > 0 {
        out.push_str(&pad(text, size));
        out.push_str("  ");
    }
}

fn job_line(job: &Job, task: &str, columns: &Columns, now: i64, selected: bool) -> Line<'static> {
    let active = job.active();
    let (glyph, status_style) = theme::status(&job.status);
    // Finished work recedes; live work and the selection stay bright.
    let main = match (selected, active) {
        (true, _) => theme::STRONG,
        (_, true) => theme::TEXT,
        _ => theme::MUTED,
    };
    let side = style_if(selected || active, theme::MUTED, theme::DIM);
    let mut spans = vec![
        Span::styled(if selected { "▌" } else { " " }, theme::ACCENT),
        Span::styled(format!("{glyph} "), status_style),
    ];
    let mut cell = |text: &str, size: usize, style| {
        if size > 0 {
            spans.push(Span::styled(pad(text, size) + "  ", style));
        }
    };
    let status = one_line(&job.status).to_lowercase();
    cell(
        if status.is_empty() {
            "unknown"
        } else {
            &status
        },
        columns.status,
        status_style,
    );
    cell(&agent(job), columns.agent, side);
    cell(&project(job), columns.project, side);
    cell(task, columns.task, main);
    cell(
        &session_name(&job.session, &job.session_title),
        columns.session,
        side,
    );

    let time = elapsed(job, now).map_or("–".into(), duration);
    spans.push(Span::styled(
        pad_left(&time, TIME),
        style_if(active, theme::LIVE, side),
    ));
    if columns.age > 0 {
        let age = match job.finished {
            Some(end) if !active => ago(now - end),
            _ if active => "live".into(),
            _ => "–".into(),
        };
        spans.push(Span::styled(
            "  ".to_owned() + &pad_left(&age, columns.age),
            side,
        ));
    }
    Line::from(spans)
}

fn group_line(job: &Job, (total, active): (usize, usize), max: usize) -> Line<'static> {
    let mut count = format!("  {}", plural(total, "job"));
    if active > 0 {
        count += &format!(", {active} active");
    }
    let name = session_name(&job.session, &job.session_title);
    let name = fit(&name, max.saturating_sub(width(&count) + 3));
    let used = 1 + width(&name) + width(&count);
    let mut spans = vec![
        Span::raw(" "),
        Span::styled(name, theme::ACCENT),
        Span::styled(count, theme::DIM),
    ];
    if used + 6 < max {
        spans.push(Span::styled(
            " ".to_owned() + &"─".repeat(max - used - 3),
            theme::RULE,
        ));
    }
    Line::from(spans)
}

/// Say why the list is empty and offer the keys that change it.
pub fn draw_empty(frame: &mut Frame, app: &App, regions: &mut Regions, area: Rect) {
    let scoped = |id: &String| !app.jobs.iter().any(|job| job.session == *id);
    let notice = if app.loading {
        Notice::new("Loading jobs…", "Reading Cospan job records")
    } else if app.session.as_ref().is_some_and(scoped) {
        Notice::new(
            "No Cospan jobs in this session",
            "Agents appear here when they start",
        )
        .action("←", KeyCode::Left, "returns to sessions")
        .action("g", KeyCode::Char('g'), "shows all Cospan jobs")
    } else if app.jobs.is_empty() {
        Notice::new("No Cospan jobs yet", "Agents appear here when they start")
    } else {
        let mut notice = Notice::new("No jobs match this view", "");
        if !app.query.is_empty() {
            notice = notice.action("Esc", KeyCode::Esc, "clears the search");
        }
        if app.active_only {
            notice = notice.action("a", KeyCode::Char('a'), "includes finished jobs");
        }
        if app.session.is_some() {
            notice = notice.action("f", KeyCode::Char('f'), "picks another session");
        }
        notice
    };
    draw_notice(frame, regions, area, notice);
}
