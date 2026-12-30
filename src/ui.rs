//! Dashboard rendering. `draw` reads the app and writes back only what depends
//! on the terminal size: the list offsets, the page metrics, clamped selection and scroll, and the mouse regions.

mod browser;
mod detail;
mod list;
mod overlay;
mod text;
mod theme;

#[cfg(test)]
mod tests;

use std::collections::HashSet;

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::{
    app::{App, Mode, Regions, Sort, Target},
    data::Job,
    updates::{Channel, Status as UpdateStatus},
};
use text::{fit, fit_tail, one_line, width};

/// Side-by-side panes need room for a readable table and readable output.
const SPLIT_WIDTH: u16 = 140;

pub fn draw(frame: &mut Frame, app: &mut App) {
    // Taken out while drawing, so the renderer can fill it and read the app.
    let mut regions = std::mem::take(&mut app.regions);
    regions.clear();
    draw_screen(frame, app, &mut regions);
    app.regions = regions;
}

fn draw_screen(frame: &mut Frame, app: &mut App, regions: &mut Regions) {
    let area = frame.area();
    if area.is_empty() {
        return;
    }
    app.selected = app.selected.min(app.visible.len().saturating_sub(1));
    if area.width < 24 || area.height < 7 {
        draw_tiny(frame, app, area);
        return;
    }

    let warning = u16::from(!app.warnings.is_empty() && area.height >= 10);
    let [header, filters, body, alert, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(warning),
        Constraint::Length(1),
    ])
    .areas(area);

    draw_header(frame, app, header);
    draw_filters(frame, app, regions, filters);
    draw_body(frame, app, regions, body);
    draw_warning(frame, app, alert);

    match app.mode {
        Mode::Sessions => overlay::sessions(frame, app, regions),
        Mode::Help => overlay::help(frame, app, regions),
        Mode::Normal | Mode::Search => {}
    }
    // Last, because its hints stay clickable while an overlay is open.
    draw_footer(frame, app, regions, footer);
}

fn draw_body(frame: &mut Frame, app: &mut App, regions: &mut Regions, area: Rect) {
    if app.browsing_sessions() {
        browser::draw(frame, app, regions, area);
        return;
    }
    if app.current().is_none() {
        list::draw_empty(frame, app, regions, area);
        return;
    }
    if app.expanded {
        detail::draw(frame, app, regions, area, true);
        return;
    }
    if area.width >= SPLIT_WIDTH && area.height >= 12 {
        let left = match app.split {
            Some(split) => split.left(area.width),
            None => (area.width * 52 / 100).min(124),
        };
        let [table, rule, pane] = Layout::horizontal([
            Constraint::Length(left),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .areas(area);
        list::draw(frame, app, regions, table);
        let style = style_if(app.dragging, theme::ACCENT, theme::RULE);
        for y in rule.top()..rule.bottom() {
            frame.buffer_mut().set_string(rule.x, y, "│", style);
        }
        regions.divider(rule, area);
        detail::draw(frame, app, regions, pane, false);
        return;
    }
    if area.height < 11 {
        list::draw(frame, app, regions, area);
        return;
    }
    // Stacked: the table takes what it needs up to 40%, output gets the rest.
    let limit = (area.height * 2 / 5).max(5);
    let wanted = u16::try_from(list::rows_wanted(app) + 1).unwrap_or(u16::MAX);
    let [table, pane] = Layout::vertical([
        Constraint::Length(wanted.clamp(4, limit)),
        Constraint::Min(1),
    ])
    .areas(area);
    list::draw(frame, app, regions, table);
    detail::draw(frame, app, regions, pane, false);
}

/// Too small for a layout: keep the live count and the selection visible.
fn draw_tiny(frame: &mut Frame, app: &App, area: Rect) {
    let active = app.jobs.iter().filter(|job| job.active()).count();
    let max = area.width as usize;
    let mut lines = vec![Line::styled(
        fit(&format!("cospan · {active} active"), max),
        theme::ACCENT,
    )];
    let selection = if app.browsing_sessions() {
        app.browser.current().map(|row| {
            let (glyph, _, style) = theme::activity(row.activity(app.now));
            (glyph, style, browser::name(row))
        })
    } else {
        app.current().map(|job| {
            let (glyph, style) = theme::status(&job.status);
            (glyph, style, task(job))
        })
    };
    if let Some((glyph, style, name)) = selection {
        lines.push(Line::from(vec![
            Span::styled(format!("{glyph} "), style),
            Span::styled(fit(&name, max.saturating_sub(2)), theme::TEXT),
        ]));
    }
    lines.push(Line::styled(fit("Enlarge the terminal", max), theme::DIM));
    lines.push(Line::styled(fit("q quits", max), theme::DIM));
    frame.render_widget(Paragraph::new(lines), area);
}

/// What the page on screen shows.
fn page_title(app: &App) -> &'static str {
    if app.browsing_sessions() {
        "Sessions"
    } else if app.showing_job() {
        "Job"
    } else if app.session.is_some() {
        "Session jobs"
    } else {
        "All jobs"
    }
}

fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let sessions_page = app.browsing_sessions();
    let active = app.jobs.iter().filter(|job| job.active()).count();
    let waiting = app
        .jobs
        .iter()
        .filter(|job| theme::waiting(&job.status))
        .count();
    let failed = app.jobs.iter().filter(|job| {
        theme::failed(&job.status) && job.finished.is_some_and(|end| app.now - end < 86_400)
    });
    let failed = failed.count();
    let projects = app
        .jobs
        .iter()
        .map(|job| job.cwd.as_str())
        .collect::<HashSet<_>>()
        .len();

    let mut brand = vec![Span::styled("◆ cospan", theme::ACCENT_STRONG)];
    // Narrow terminals keep the room for counts and update notices.
    if area.width >= 60 {
        brand.push(Span::styled(" › ", theme::DIM));
        brand.push(Span::styled(page_title(app), theme::STRONG));
    }
    let mut parts = vec![brand];
    if app.loading {
        parts.push(vec![Span::styled("loading…", theme::WAIT)]);
    }
    if sessions_page {
        append_update_statuses(&mut parts, app);
    }
    if sessions_page {
        let active_sessions = app
            .browser
            .rows
            .iter()
            .filter(|row| row.activity(app.now).is_active())
            .count();
        parts.push(vec![Span::styled(
            plural(active_sessions, "active session"),
            if active_sessions > 0 {
                theme::LIVE
            } else {
                theme::MUTED
            },
        )]);
        parts.push(vec![Span::styled(
            plural(active, "active job"),
            if active > 0 {
                theme::LIVE
            } else {
                theme::MUTED
            },
        )]);
    } else if !app.loading || !app.jobs.is_empty() {
        let style = if active > 0 {
            theme::LIVE
        } else {
            theme::MUTED
        };
        let glyph = if active > 0 { "●" } else { "○" };
        parts.push(vec![Span::styled(
            format!("{glyph} {active} active"),
            style,
        )]);
    }
    if !sessions_page {
        append_update_statuses(&mut parts, app);
    }
    if waiting > 0 {
        parts.push(vec![Span::styled(
            format!("○ {waiting} waiting"),
            theme::WAIT,
        )]);
    }
    if failed > 0 {
        parts.push(vec![Span::styled(
            format!("✕ {failed} failed in 24h"),
            theme::FAIL,
        )]);
    }
    if !app.jobs.is_empty() {
        parts.push(vec![Span::styled(
            plural(app.jobs.len(), "job"),
            theme::MUTED,
        )]);
        parts.push(vec![Span::styled(
            plural(projects, "project"),
            theme::MUTED,
        )]);
    }
    let parts = parts
        .into_iter()
        .map(|part| part.into_iter().map(|span| (span, None)).collect())
        .collect();
    let line = pack(parts, "   ", area.width.saturating_sub(2) as usize);
    let line = line.into_iter().map(|(span, _)| span).collect();
    frame.render_widget(Paragraph::new(indent(line)).style(theme::BAR), area);
}

fn append_update_statuses(parts: &mut Vec<Vec<Span<'static>>>, app: &App) {
    if let Some(statuses) = &app.update_statuses {
        for (channel, status) in Channel::ALL.into_iter().zip(statuses) {
            if let Some(summary) = status.summary() {
                let label = match channel {
                    Channel::Npm => "npm",
                    Channel::Codex => "plugin",
                };
                let style = match status {
                    UpdateStatus::Updated(_) => theme::LIVE,
                    UpdateStatus::Failed(_) => theme::FAIL,
                    _ => theme::WAIT,
                };
                parts.push(vec![Span::styled(format!("{label} {summary}"), style)]);
            }
        }
    }
}

/// The view line doubles as the hint for the keys that change it.
fn draw_filters(frame: &mut Frame, app: &App, regions: &mut Regions, area: Rect) {
    let max = area.width.saturating_sub(2) as usize;
    if app.mode == Mode::Search {
        draw_search(frame, app, area, max);
        return;
    }
    let browsing = app.browsing_sessions();
    let (selected, shown, total) = if browsing {
        let browser = &app.browser;
        (browser.selected, browser.visible.len(), browser.rows.len())
    } else {
        (app.selected, app.visible.len(), app.jobs.len())
    };
    let position = if shown == 0 { 0 } else { selected + 1 };
    let mut count = format!("{position}/{shown}");
    if shown < total && max >= 60 {
        count += &format!(" of {total}");
    }
    let left = max.saturating_sub(width(&count) + 2);

    let chip = |key: char, value: String, set: bool| {
        let style = if set { theme::ACCENT } else { theme::MUTED };
        let target = Some(Target::Key(KeyCode::Char(key)));
        vec![
            (Span::styled(format!("{key} "), theme::DIM), target.clone()),
            (Span::styled(value, style), target),
        ]
    };
    let mut parts = if browsing {
        let show = match (app.browser.all, left >= 40) {
            (true, true) => "all sessions",
            (false, true) => "active sessions",
            (true, false) => "all",
            (false, false) => "active",
        };
        vec![
            chip('a', show.into(), !app.browser.all),
            chip('g', "all jobs".into(), false),
        ]
    } else {
        let show = if app.active_only {
            "active only"
        } else {
            "any status"
        };
        let sort = match app.sort {
            Sort::Recent => "recent",
            Sort::Session => "by session",
            Sort::Agent => "by agent",
            Sort::Status => "by status",
        };
        let session = fit(&session_filter(app), (left / 3).max(14));
        vec![
            back(app, left >= 40),
            chip('f', session, app.session.is_some()),
            chip('a', show.into(), app.active_only),
            chip('s', sort.into(), app.sort != Sort::Recent),
        ]
    };
    // An active search changes what is listed, so it outranks the defaults.
    let query = one_line(app.page_query());
    if query.is_empty() {
        parts.push(chip('/', "search".into(), false));
    } else {
        let after = if browsing { 1 } else { 2 };
        parts.insert(after, chip('/', fit(&query, (left / 4).max(8)), true));
    }
    if !browsing && app.session.is_some() {
        parts.push(chip('g', "all jobs".into(), false));
    }
    let line = pack(parts, "   ", left);
    draw_clickable(frame, regions, area, line);
    right(frame, area, vec![Span::styled(count, theme::MUTED)]);
}

/// The way back, named after the page it leads to.
fn back(app: &App, named: bool) -> Vec<Piece> {
    let target = Some(Target::Key(KeyCode::Left));
    let mut pieces = vec![(Span::styled("←", theme::ACCENT), target.clone())];
    if named {
        let page = if app.showing_job() {
            " Jobs"
        } else {
            " Sessions"
        };
        pieces.push((Span::styled(page, theme::MUTED), target));
    }
    pieces
}

fn draw_search(frame: &mut Frame, app: &App, area: Rect, max: usize) {
    let (shown, hint) = if app.browsing_sessions() {
        let shown = app.browser.visible.len();
        (shown, " title, project or session ID")
    } else {
        (app.visible.len(), " task, project, agent or session")
    };
    let matches = plural_with(shown, "match", "matches");
    let room = max.saturating_sub(width(&matches) + 5);
    // Keep the end of the query, where typing happens, in view.
    let query = fit_tail(&text::sanitize(app.page_query()), room);
    let cursor = area.x + 3 + width(&query) as u16;
    let mut spans = vec![
        Span::styled("/ ", theme::ACCENT_STRONG),
        Span::styled(query.clone(), theme::STRONG),
    ];
    if query.is_empty() {
        spans.push(Span::styled(fit(hint, room), theme::DIM));
    }
    frame.render_widget(indent(spans), area);
    right(frame, area, vec![Span::styled(matches, theme::MUTED)]);
    frame.set_cursor_position((cursor.min(area.right() - 1), area.y));
}

fn draw_warning(frame: &mut Frame, app: &App, area: Rect) {
    let (Some(first), false) = (app.warnings.first(), area.is_empty()) else {
        return;
    };
    let more = match app.warnings.len() - 1 {
        0 => String::new(),
        n => format!("  +{n} more, see ?"),
    };
    let max = (area.width as usize).saturating_sub(4 + width(&more));
    let spans = vec![
        Span::styled("! ", theme::WAIT),
        Span::styled(fit(&one_line(first), max), theme::WAIT),
        Span::styled(more, theme::DIM),
    ];
    frame.render_widget(indent(spans), area);
}

fn draw_footer(frame: &mut Frame, app: &App, regions: &mut Regions, area: Rect) {
    use KeyCode::{Down, End, Enter, Esc, Left, PageDown, PageUp, Right, Tab, Up};
    const MOVE: &[(&str, KeyCode)] = &[("j", Down), ("k", Up)];
    const PAGE: &[(&str, KeyCode)] = &[("PgUp", PageUp), ("PgDn", PageDown)];
    const OPEN: Hint = (&[("→", Right)], "open");
    const BACK: Hint = (&[("←", Left)], "back");
    const REFRESH: Hint = (&[("r", KeyCode::Char('r'))], "refresh");
    const HELP: Hint = (&[("?", KeyCode::Char('?'))], "help");
    const QUIT: Hint = (&[("q", KeyCode::Char('q'))], "quit");
    let hints: &[Hint] = match app.mode {
        Mode::Search => &[(&[("Enter", Enter)], "apply"), (&[("Esc", Esc)], "clear")],
        Mode::Sessions => &[
            (&[("Enter", Enter)], "show session"),
            (&[("Esc", Esc)], "cancel"),
            (MOVE, "move"),
        ],
        Mode::Help => &[(&[("Esc", Esc)], "close")],
        // `? help` comes early so it survives narrow terminals.
        Mode::Normal if app.browsing_sessions() => {
            &[(MOVE, "select"), HELP, OPEN, QUIT, (PAGE, "page"), REFRESH]
        }
        Mode::Normal if app.showing_job() => &[
            BACK,
            HELP,
            (&[("Tab", Tab)], "view"),
            (PAGE, "scroll"),
            QUIT,
            (&[("End", End)], "follow"),
            (MOVE, "next job"),
        ],
        // An empty list has nothing to select or open.
        Mode::Normal if app.current().is_none() => &[BACK, HELP, QUIT, REFRESH],
        Mode::Normal => &[
            (MOVE, "select"),
            HELP,
            OPEN,
            BACK,
            (&[("Tab", Tab)], "view"),
            (PAGE, "scroll"),
            QUIT,
            (&[("End", End)], "follow"),
            REFRESH,
        ],
    };
    let parts = hints
        .iter()
        .map(|(keys, label)| hint(keys, label))
        .collect();
    let line = pack(parts, "   ", area.width.saturating_sub(2) as usize);
    frame.buffer_mut().set_style(area, theme::BAR);
    draw_clickable(frame, regions, area, line);
}

/// Keys with their names, then what they do.
type Hint = (&'static [(&'static str, KeyCode)], &'static str);

/// The label belongs to the key when there is only one; otherwise each key name
/// is its own button.
fn hint(keys: &[(&'static str, KeyCode)], label: &str) -> Vec<Piece> {
    let mut pieces = Vec::new();
    for &(name, code) in keys {
        if !pieces.is_empty() {
            pieces.push((Span::styled("/", theme::ACCENT), None));
        }
        let target = Some(Target::Key(code));
        pieces.push((Span::styled(name, theme::ACCENT), target));
    }
    let target = match keys {
        [(_, code)] => Some(Target::Key(*code)),
        _ => None,
    };
    pieces.push((Span::styled(format!(" {label}"), theme::MUTED), target));
    pieces
}

/// Text, and what clicking it does.
type Piece = (Span<'static>, Option<Target>);

/// Draw one indented line and record where its clickable pieces landed.
fn draw_clickable(frame: &mut Frame, regions: &mut Regions, area: Rect, pieces: Vec<Piece>) {
    let mut x = area.x + 1;
    let mut spans = Vec::with_capacity(pieces.len() + 1);
    for (span, target) in pieces {
        let size = width(&span.content) as u16;
        if let Some(target) = target {
            let spot = Rect::new(x, area.y, size, 1);
            regions.target(spot.intersection(area), target);
        }
        x = x.saturating_add(size);
        spans.push(span);
    }
    frame.render_widget(indent(spans), area);
}

/// Join whole parts in order for as long as they fit.
fn pack(parts: Vec<Vec<Piece>>, gap: &'static str, max: usize) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    let mut used = 0;
    for part in parts {
        let lead = if out.is_empty() { 0 } else { gap.len() };
        let size: usize = part.iter().map(|(span, _)| width(&span.content)).sum();
        if used + lead + size > max {
            break;
        }
        if lead > 0 {
            out.push((Span::raw(gap), None));
        }
        out.extend(part);
        used += lead + size;
    }
    out
}

/// One column of left margin, shared by every line on the screen.
fn indent(mut spans: Vec<Span<'static>>) -> Line<'static> {
    spans.insert(0, Span::raw(" "));
    Line::from(spans)
}

/// Draw spans flush right, inside a one-column margin.
fn right(frame: &mut Frame, area: Rect, spans: Vec<Span<'static>>) {
    let size = spans.iter().map(|span| width(&span.content)).sum::<usize>() as u16;
    if size + 1 >= area.width || area.is_empty() {
        return;
    }
    let spot = Rect::new(area.right() - size - 1, area.y, size, 1);
    frame.render_widget(Line::from(spans), spot);
}

/// A one-column scrollbar, drawn only when content overflows.
fn scrollbar(frame: &mut Frame, area: Rect, total: usize, top: usize) {
    let height = area.height as usize;
    if total <= height || area.is_empty() {
        return;
    }
    let thumb = (height * height / total).clamp(1, height);
    let span = total - height;
    let start = (top.min(span) * (height - thumb) + span / 2) / span;
    for row in 0..height {
        let inside = (start..start + thumb).contains(&row);
        let (symbol, style) = if inside {
            ("┃", theme::MUTED)
        } else {
            ("│", theme::RULE)
        };
        frame
            .buffer_mut()
            .set_string(area.right() - 1, area.y + row as u16, symbol, style);
    }
}

/// Why a view is empty, and keys that change that.
struct Notice {
    lines: Vec<(Line<'static>, Option<Target>)>,
}

impl Notice {
    fn new(title: &'static str, note: &'static str) -> Self {
        let mut lines = vec![(Line::styled(title, theme::STRONG), None)];
        if !note.is_empty() {
            lines.push((Line::styled(note, theme::MUTED), None));
        }
        Self { lines }
    }

    fn action(mut self, key: &'static str, code: KeyCode, label: &str) -> Self {
        let line = Line::from(vec![
            Span::styled(key, theme::ACCENT),
            Span::styled(format!(" {label}"), theme::MUTED),
        ]);
        self.lines.push((line, Some(Target::Key(code))));
        self
    }
}

/// Draw a notice centered, a little above the middle. Its actions are buttons.
fn draw_notice(frame: &mut Frame, regions: &mut Regions, area: Rect, notice: Notice) {
    let height = (notice.lines.len() as u16).min(area.height);
    let top = area.y + (area.height - height) / 3;
    for (y, (line, target)) in (top..top + height).zip(notice.lines) {
        let size = (line.width() as u16).min(area.width);
        let spot = Rect::new(area.x + (area.width - size) / 2, y, size, 1);
        frame.render_widget(line, spot);
        if let Some(target) = target {
            regions.target(spot, target);
        }
    }
}

fn plural(count: usize, noun: &str) -> String {
    plural_with(count, noun, &format!("{noun}s"))
}

fn plural_with(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

// Shared wording for job fields.

fn task(job: &Job) -> String {
    let task = one_line(&job.task);
    if task.is_empty() {
        "(no task text)".into()
    } else {
        task
    }
}

fn project(job: &Job) -> String {
    folder(&job.cwd)
}

/// The last part of a path.
fn folder(path: &str) -> String {
    let path = one_line(path);
    match path.trim_end_matches('/').rsplit('/').next() {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ if path.is_empty() => "–".into(),
        _ => path,
    }
}

/// A whole path, with the home directory shortened.
fn home_path(path: &str) -> String {
    let path = one_line(path);
    let home = std::env::var("HOME").unwrap_or_default();
    match path.strip_prefix(&home) {
        Some(rest) if home.len() > 1 && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ if path.is_empty() => "unknown".into(),
        _ => path,
    }
}

/// Model without a repeated target prefix: `claude` + `claude-opus` reads twice.
fn model(job: &Job) -> String {
    let model = one_line(&job.model);
    match model
        .strip_prefix(&job.target)
        .and_then(|rest| rest.strip_prefix('-'))
    {
        Some(rest) if !job.target.is_empty() && !rest.is_empty() => rest.to_owned(),
        _ => model,
    }
}

/// The best short name for a session. Codex ids start with a timestamp, so the
/// distinguishing part of an untitled one is its end.
fn session_name(id: &str, title: &str) -> String {
    let title = one_line(title);
    if !title.is_empty() {
        title
    } else if id.is_empty() {
        "Unknown session".into()
    } else {
        format!("Untitled {}", fit_tail(&one_line(id), 9))
    }
}

fn session_filter(app: &App) -> String {
    let Some(id) = &app.session else {
        return "All sessions".into();
    };
    let mut rows = app.browser.rows.iter().chain(&app.sessions);
    let row = rows.find(|row| row.id.as_ref() == Some(id));
    session_name(id, row.map_or("", |row| &row.title))
}

/// Running time so far, or total time once finished.
fn elapsed(job: &Job, now: i64) -> Option<i64> {
    let end = if job.active() {
        Some(now)
    } else {
        job.finished
    };
    end.filter(|_| job.started > 0).map(|end| end - job.started)
}

fn style_if(condition: bool, yes: Style, no: Style) -> Style {
    if condition { yes } else { no }
}
