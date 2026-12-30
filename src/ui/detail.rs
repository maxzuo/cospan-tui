//! The selected job: identity, then a scrolling view of its text.

use std::{
    cell::RefCell,
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    rc::Rc,
};

use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

use super::{
    Piece, draw_clickable, elapsed, home_path, indent, model, right, scrollbar, session_name,
    style_if, task,
    text::{ago, duration, fit, fit_tail, one_line, sanitize, timestamp, width, wrap},
    theme,
};
use crate::{
    app::{App, Pane, Regions, Tab, Target},
    data::Job,
};

const LABEL: usize = 9;
const TABS: [(Tab, &str); 4] = [
    (Tab::Activity, "Activity"),
    (Tab::Result, "Result"),
    (Tab::Prompt, "Prompt"),
    (Tab::Files, "Files"),
];

pub fn draw(frame: &mut Frame, app: &mut App, regions: &mut Regions, area: Rect, expanded: bool) {
    let Some(job) = app.current() else {
        return;
    };
    // Beside the table, the vertical rule already separates the panes.
    let stacked = area.x == 0 && !expanded;
    let mut y = area.y;
    if stacked {
        let rule = "─".repeat(area.width as usize);
        frame.render_widget(Line::styled(rule, theme::RULE), Rect { height: 1, ..area });
        y += 1;
    }
    let height = (area.bottom() - y) as usize;
    let inner = area.width.saturating_sub(2) as usize;

    let full = full_info(job, app.now, inner, if height >= 30 { 3 } else { 2 });
    let mut info = if full.len() + 14 <= height {
        full
    } else {
        compact_info(job, app.now, inner)
    };
    info.truncate(height.saturating_sub(4).max(1));
    // Breathing room between identity and output, when there is some.
    let gap = usize::from(height >= info.len() + 12);

    for line in info {
        if y < area.bottom() {
            frame.render_widget(
                indent(line),
                Rect {
                    y,
                    height: 1,
                    ..area
                },
            );
            y += 1;
        }
    }
    y += gap as u16;
    if y >= area.bottom() {
        return;
    }
    let tabs = Rect {
        y,
        height: 1,
        ..area
    };
    let body = Rect {
        y: y + 1,
        height: area.bottom() - y - 1,
        ..area
    };
    regions.pane(area, Pane::Detail);
    draw_text(frame, app, regions, tabs, body);
}

fn draw_text(frame: &mut Frame, app: &mut App, regions: &mut Regions, tabs: Rect, body: Rect) {
    // One column of margin on the left, margin plus scrollbar on the right.
    let rows = wrapped(app, body.width.saturating_sub(3) as usize);
    let height = body.height as usize;
    let bottom = rows.len().saturating_sub(height);
    app.detail_max = bottom;
    // Keep one line of context between pages.
    app.detail_page = height.saturating_sub(1).max(1);
    if app.scroll != usize::MAX {
        app.scroll = app.scroll.min(bottom);
    }
    let top = app.scroll.min(bottom);

    let used = draw_tabs(frame, app, regions, tabs);
    draw_position(frame, app, tabs, used, rows.len(), top, height);
    if rows.is_empty() {
        let message = Line::styled(empty_message(app), theme::DIM);
        let spot = Rect {
            x: body.x + 1,
            width: body.width.saturating_sub(2),
            ..body
        };
        frame.render_widget(Paragraph::new(message).wrap(Default::default()), spot);
        return;
    }
    // Slicing here keeps every frame cheap and avoids Paragraph's u16 scroll.
    for (row, (text, style)) in rows.iter().skip(top).take(height).enumerate() {
        let spot = Rect::new(
            body.x + 1,
            body.y + row as u16,
            body.width.saturating_sub(2),
            1,
        );
        frame.render_widget(Line::styled(text.as_str(), *style), spot);
    }
    scrollbar(frame, body, rows.len(), top);
}

/// Draw the tab labels, returning the columns they use.
fn draw_tabs(frame: &mut Frame, app: &App, regions: &mut Regions, area: Rect) -> usize {
    let max = area.width.saturating_sub(2) as usize;
    let label = |tab: Tab, name: &str| match (tab, app.detail.files.len()) {
        (Tab::Files, count @ 1..) => format!("{name} {count}"),
        _ => name.to_owned(),
    };
    let mut pieces: Vec<Piece> = Vec::new();
    if max >= 36 {
        for (tab, name) in TABS {
            if !pieces.is_empty() {
                pieces.push((Span::raw("  "), None));
            }
            let style = style_if(tab == app.tab, theme::TAB, theme::MUTED);
            let label = Span::styled(label(tab, name), style);
            pieces.push((label, Some(Target::Tab(tab))));
        }
    } else if let Some((tab, name)) = TABS.into_iter().find(|(tab, _)| *tab == app.tab) {
        let step = |backwards| Some(Target::Tab(tab.cycle(backwards)));
        pieces.push((Span::styled("‹ ", theme::DIM), step(true)));
        pieces.push((Span::styled(label(tab, name), theme::TAB), None));
        pieces.push((Span::styled(" ›", theme::DIM), step(false)));
    }
    let used = pieces.iter().map(|(span, _)| width(&span.content)).sum();
    draw_clickable(frame, regions, area, pieces);
    used
}

/// Show the visible range and follow state in the space right of the tabs.
fn draw_position(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    used: usize,
    total: usize,
    top: usize,
    height: usize,
) {
    let max = area.width.saturating_sub(2) as usize;
    let live = app.current().is_some_and(Job::active);
    let following = app.scroll == usize::MAX && live && app.tab == Tab::Activity;
    let mut status = Vec::new();
    if total > height {
        let range = format!("{}-{} of {total}", top + 1, (top + height).min(total));
        status.push(Span::styled(range, theme::DIM));
    }
    if following {
        let lead = if status.is_empty() {
            "following"
        } else {
            "  following"
        };
        status.push(Span::styled(lead, theme::LIVE));
    }
    // Drop the range first when the tabs leave little room.
    while !status.is_empty() {
        let size: usize = status.iter().map(|span| width(&span.content)).sum();
        if used + size + 2 <= max {
            right(frame, area, status);
            break;
        }
        status.remove(0);
    }
}

fn empty_message(app: &App) -> &'static str {
    let live = app.current().is_some_and(Job::active);
    match (app.tab, live) {
        (Tab::Activity, true) => "Waiting for the first activity…",
        (Tab::Activity, false) => "No activity was recorded for this job.",
        (Tab::Result, true) => "Still working. The result appears here when the job finishes.",
        (Tab::Result, false) => "This job left no result.",
        (Tab::Prompt, _) => "No prompt was recorded for this job.",
        (Tab::Files, _) => "No files are listed for this job.",
    }
}

type Rows = Rc<Vec<(String, Style)>>;

thread_local! {
    /// The last wrapped text. Most frames redraw the same text at the same
    /// width, and wrapping a long log costs far more than hashing it.
    static WRAPPED: RefCell<(u64, Rows)> = RefCell::default();
}

fn wrapped(app: &App, max: usize) -> Rows {
    let cwd = app.current().map_or("", |job| &job.cwd);
    let mut hasher = DefaultHasher::new();
    (max, app.tab as u8).hash(&mut hasher);
    match app.tab {
        Tab::Activity => app.detail.activity.hash(&mut hasher),
        Tab::Result => app.detail.result.hash(&mut hasher),
        Tab::Prompt => app.detail.prompt.hash(&mut hasher),
        Tab::Files => (cwd, &app.detail.files).hash(&mut hasher),
    }
    let key = hasher.finish();
    WRAPPED.with_borrow_mut(|(cached, rows)| {
        if *cached != key {
            *rows = Rc::new(match app.tab {
                Tab::Activity => prose(&app.detail.activity, max),
                Tab::Result => prose(&app.detail.result, max),
                Tab::Prompt => prose(&app.detail.prompt, max),
                Tab::Files => files(&app.detail.files, cwd, max),
            });
            *cached = key;
        }
        Rc::clone(rows)
    })
}

/// Wrap text with light Markdown cues: headings, fenced code, quiet log lines.
fn prose(text: &str, max: usize) -> Vec<(String, Style)> {
    let mut out = Vec::new();
    let mut rows = Vec::new();
    let mut fenced = false;
    for line in text.trim_end().lines() {
        let line = sanitize(line);
        let body = line.trim_start();
        let fence = body.starts_with("```") || body.starts_with("~~~");
        let hashes = body.bytes().take_while(|&b| b == b'#').count();
        let style = if fence {
            theme::DIM
        } else if fenced {
            theme::CODE
        } else if (1..=6).contains(&hashes) && body[hashes..].starts_with(' ') {
            theme::ACCENT_STRONG
        } else if body.starts_with("[cospan]") {
            theme::DIM
        } else if let Some(style) = tool_style(body) {
            style
        } else {
            theme::TEXT
        };
        fenced ^= fence;
        wrap(&line, max, &mut rows);
        out.extend(rows.drain(..).map(|row| (row, style)));
    }
    out
}

/// Activity reports tool calls as `Tool · status · context`. Finished calls
/// recede so that replies, running calls and failures stand out.
fn tool_style(line: &str) -> Option<Style> {
    match line.split(" · ").nth(1)?.trim_end() {
        "done" => Some(theme::DIM),
        "running" => Some(theme::LIVE),
        "error" => Some(theme::FAIL),
        "canceled" => Some(theme::WAIT),
        _ => None,
    }
}

fn files(files: &[String], cwd: &str, max: usize) -> Vec<(String, Style)> {
    let mut rows = Vec::new();
    for file in files {
        // Paths inside the project read better without its prefix.
        let short = Path::new(file)
            .strip_prefix(cwd)
            .ok()
            .and_then(Path::to_str);
        let short = short.filter(|path| !cwd.is_empty() && !path.is_empty());
        wrap(&one_line(short.unwrap_or(file)), max, &mut rows);
    }
    rows.into_iter().map(|row| (row, theme::TEXT)).collect()
}

type Info = Vec<Vec<Span<'static>>>;

/// Status, agent and phase on the left; timing on the right.
fn status_line(job: &Job, now: i64, max: usize) -> Vec<Span<'static>> {
    let (glyph, style) = theme::status(&job.status);
    let status = one_line(&job.status).to_lowercase();
    let status = if status.is_empty() {
        "unknown"
    } else {
        &status
    };
    let timing = match (elapsed(job, now), job.finished) {
        (Some(time), _) if job.active() => format!("{} elapsed", duration(time)),
        (Some(time), Some(end)) => format!("ran {}, ended {}", duration(time), ago(now - end)),
        _ => String::new(),
    };
    // Timing also sits in the table, so it yields to the agent when tight.
    let timing = if width(&timing) + 32 <= max {
        timing
    } else {
        String::new()
    };
    let room = max.saturating_sub(width(&timing) + 2);

    let mut parts = vec![(format!("{glyph} {status}"), style)];
    for (text, style) in [
        (one_line(&job.target), theme::STRONG),
        (model(job), theme::TEXT),
        (
            if job.active() {
                one_line(&job.phase)
            } else {
                String::new()
            },
            theme::WAIT,
        ),
    ] {
        if !text.is_empty() {
            parts.push((text, style));
        }
    }
    let mut spans: Vec<Span> = Vec::new();
    let mut used = 0;
    for (index, (text, style)) in parts.into_iter().enumerate() {
        // Target and model read as one name.
        let gap = if index == 0 {
            ""
        } else if index == 2 {
            " "
        } else {
            "  "
        };
        let text = fit(&text, room.saturating_sub(used + gap.len()));
        if text.is_empty() {
            break;
        }
        used += gap.len() + width(&text);
        spans.push(Span::raw(gap));
        spans.push(Span::styled(text, style));
    }
    if !timing.is_empty() {
        spans.push(Span::raw(
            " ".repeat(max.saturating_sub(used + width(&timing))),
        ));
        spans.push(Span::styled(
            timing,
            style_if(job.active(), theme::LIVE, theme::MUTED),
        ));
    }
    spans
}

fn field(label: &str, value: String, style: Style) -> Vec<Span<'static>> {
    vec![
        Span::styled(format!("{label:<LABEL$}"), theme::DIM),
        Span::styled(value, style),
    ]
}

/// An id is only useful whole: drop the label, then wrap, before truncating.
fn id_lines(label: &str, id: &str, max: usize) -> Info {
    let id = one_line(id);
    if width(&id) + LABEL <= max {
        return vec![field(label, id, theme::MUTED)];
    }
    let mut rows = Vec::new();
    wrap(&id, max, &mut rows);
    rows.into_iter()
        .map(|row| vec![Span::styled(row, theme::MUTED)])
        .collect()
}

fn session_label(job: &Job) -> String {
    if !job.session.is_empty() && one_line(&job.session_title).is_empty() {
        return "Untitled session".into();
    }
    let name = session_name(&job.session, &job.session_title);
    let host = one_line(&job.caller_host);
    if job.session.is_empty() && !host.is_empty() {
        format!("{name}, called from {host}")
    } else {
        name
    }
}

fn full_info(job: &Job, now: i64, max: usize, task_rows: usize) -> Info {
    let room = max.saturating_sub(LABEL);
    let mut info = vec![status_line(job, now, max)];
    let mut rows = Vec::new();
    wrap(&task(job), max, &mut rows);
    if rows.len() > task_rows {
        // Rejoin the overflow so the ellipsis lands at the right edge.
        let rest = rows.split_off(task_rows - 1).join(" ");
        rows.push(fit(&rest, max));
    }
    info.extend(
        rows.into_iter()
            .map(|row| vec![Span::styled(row, theme::STRONG)]),
    );
    info.push(field(
        "session",
        fit(&session_label(job), room),
        theme::TEXT,
    ));
    if !job.session.is_empty() {
        info.extend(id_lines("", &job.session, max));
    }
    info.extend(id_lines("job", &job.id, max));
    info.push(field(
        "project",
        fit_tail(&home_path(&job.cwd), room),
        theme::MUTED,
    ));
    if job.started > 0
        && let Some(start) = timestamp(job.started)
    {
        let text = format!("{start}, {}", ago(now - job.started));
        info.push(field("started", fit(&text, room), theme::MUTED));
    }
    if !job.parent.is_empty() {
        info.extend(id_lines("parent", &job.parent, max));
    }
    info
}

/// The same facts in fewer rows, most important first: callers cut the end.
fn compact_info(job: &Job, now: i64, max: usize) -> Info {
    let mut info = vec![
        status_line(job, now, max),
        vec![Span::styled(fit(&task(job), max), theme::STRONG)],
    ];
    let (title, id, job_id) = (
        session_label(job),
        one_line(&job.session),
        one_line(&job.id),
    );
    let room = max.saturating_sub(LABEL);

    if id.is_empty() {
        info.push(field("session", fit(&title, room), theme::TEXT));
    } else if room >= width(&id) + 18 {
        let title = fit(&title, room - width(&id) - 2);
        let mut line = field("session", title, theme::TEXT);
        line.push(Span::styled(format!("  {id}"), theme::MUTED));
        info.push(line);
    } else {
        info.push(field("session", fit(&title, room), theme::TEXT));
        info.extend(id_lines("", &id, max));
    }

    if room >= width(&job_id) + 20 {
        let mut line = field("job", job_id.clone(), theme::MUTED);
        let path = fit_tail(&home_path(&job.cwd), room - width(&job_id) - 2);
        line.push(Span::styled(format!("  {path}"), theme::MUTED));
        info.push(line);
    } else {
        info.extend(id_lines("job", &job_id, max));
        info.push(field(
            "project",
            fit_tail(&home_path(&job.cwd), room),
            theme::MUTED,
        ));
    }
    info
}
