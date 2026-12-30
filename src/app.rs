mod browser;
mod mouse;

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::data::{Detail, Job};
use crate::sessions::{SessionInfo, SessionOwner};
use crate::updates::Status as UpdateStatus;
pub use browser::{Activity, Browser};
pub use mouse::{Pane, Regions, Split, Target};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Normal,
    Search,
    Sessions,
    Help,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tab {
    Activity,
    Result,
    Prompt,
    Files,
}

impl Tab {
    pub fn cycle(self, backwards: bool) -> Self {
        match (self, backwards) {
            (Self::Activity, false) | (Self::Prompt, true) => Self::Result,
            (Self::Result, false) | (Self::Files, true) => Self::Prompt,
            (Self::Prompt, false) | (Self::Activity, true) => Self::Files,
            (Self::Files, false) | (Self::Result, true) => Self::Activity,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Sort {
    Recent,
    Session,
    Agent,
    Status,
}

impl Sort {
    fn next(self) -> Self {
        match self {
            Self::Recent => Self::Session,
            Self::Session => Self::Agent,
            Self::Agent => Self::Status,
            Self::Status => Self::Recent,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SessionRow {
    pub id: Option<String>,
    pub title: String,
    pub total: usize,
    pub active: usize,
    pub cwd: String,
    /// Latest change to the session or its jobs, in Unix seconds.
    pub updated: i64,
    /// Codex has the session open.
    pub live: bool,
    /// Local process holding the session lock, when available.
    pub owner: Option<SessionOwner>,
}

pub struct App {
    pub jobs: Vec<Job>,
    pub visible: Vec<usize>,
    pub selected: usize,
    pub offset: usize,
    /// The wheel moved the list off the selection. Leave the offset alone until
    /// the selection moves or scrolls back into view.
    pub list_scrolled: bool,
    pub detail: Detail,
    pub tab: Tab,
    pub scroll: usize,
    /// Renderer sets the last valid top line for the current detail viewport.
    pub detail_max: usize,
    /// Renderer sets the number of scrollable lines per detail page.
    pub detail_page: usize,
    pub expanded: bool,
    /// Side-by-side pane widths, once the user has dragged the divider.
    pub split: Option<Split>,
    /// The left button is down on the divider.
    pub dragging: bool,
    pub mode: Mode,
    pub query: String,
    pub active_only: bool,
    pub sort: Sort,
    pub session: Option<String>,
    pub browser: Browser,
    /// Codex sessions, once the first scan has reported them.
    pub catalog: Option<Vec<SessionInfo>>,
    /// Choices of the job list's session picker: all, then those with jobs.
    pub sessions: Vec<SessionRow>,
    pub session_cursor: usize,
    /// First session on screen, set by the renderer unless the wheel moved it.
    pub session_offset: usize,
    pub sessions_scrolled: bool,
    pub warnings: Vec<String>,
    pub update_statuses: Option<[UpdateStatus; 2]>,
    pub loading: bool,
    pub now: i64,
    /// Renderer records the clickable and scrollable areas of each frame.
    pub regions: Regions,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    None,
    Redraw,
    Refresh,
    Quit,
}

impl Default for App {
    fn default() -> Self {
        Self {
            jobs: Vec::new(),
            visible: Vec::new(),
            selected: 0,
            offset: 0,
            list_scrolled: false,
            detail: Detail::default(),
            tab: Tab::Activity,
            scroll: usize::MAX,
            detail_max: 0,
            detail_page: 12,
            expanded: false,
            split: None,
            dragging: false,
            mode: Mode::Normal,
            query: String::new(),
            active_only: false,
            sort: Sort::Recent,
            session: None,
            browser: Browser::default(),
            catalog: None,
            sessions: vec![SessionRow {
                title: "All sessions".into(),
                ..SessionRow::default()
            }],
            session_cursor: 0,
            session_offset: 0,
            sessions_scrolled: false,
            warnings: Vec::new(),
            update_statuses: None,
            loading: true,
            now: 0,
            regions: Regions::default(),
        }
    }
}

impl App {
    pub fn current(&self) -> Option<&Job> {
        self.visible
            .get(self.selected)
            .and_then(|&index| self.jobs.get(index))
    }

    /// The page is one expanded job.
    pub fn showing_job(&self) -> bool {
        !self.browser.open && self.expanded && self.current().is_some()
    }

    pub fn update_inventory(&mut self, jobs: Vec<Job>, warnings: Vec<String>) {
        self.refresh(|app| {
            app.jobs = jobs;
            app.warnings = warnings;
            app.loading = false;
        });
    }

    /// Apply new data, holding selections and wheel-scrolled lists still.
    fn refresh(&mut self, change: impl FnOnce(&mut Self)) {
        let previous = self.current().map(|job| job.id.clone());
        // Hold a wheel-scrolled list still as jobs arrive above it.
        let top = (self.list_scrolled && self.offset > 0)
            .then(|| self.visible.get(self.offset))
            .flatten()
            .map(|&index| self.jobs[index].id.clone());
        change(self);
        self.rebuild_sessions();
        self.rebuild_visible(previous.as_deref(), self.selected);
        if let Some(row) = top.and_then(|id| self.visible_row(&id)) {
            self.offset = row;
        }
    }

    pub fn apply_session_selector(&mut self, value: &str) -> Result<(), String> {
        if value.is_empty()
            || self
                .sessions
                .iter()
                .chain(&self.browser.rows)
                .any(|row| row.id.as_deref() == Some(value))
        {
            self.session = Some(value.to_owned());
            self.refilter();
            return Ok(());
        }

        let term = value.to_lowercase();
        let matches_selector = |id: &str, title: &str| {
            id.to_lowercase().contains(&term) || title.to_lowercase().contains(&term)
        };
        let mut matches: Vec<_> = self
            .sessions
            .iter()
            .filter_map(|row| row.id.as_deref().map(|id| (id, &row.title)))
            .filter(|(id, title)| matches_selector(id, title))
            .collect();
        if matches.is_empty() && self.catalog.is_some() {
            matches = self
                .browser
                .rows
                .iter()
                .filter(|row| row.total == 0)
                .filter_map(|row| row.id.as_deref().map(|id| (id, &row.title)))
                .filter(|(id, title)| matches_selector(id, title))
                .collect();
        }
        self.session = match matches.as_slice() {
            [(id, _)] => Some((*id).to_owned()),
            [] => return Err(format!("no session matches {value:?}")),
            _ => {
                let mut choices = matches
                    .iter()
                    .take(5)
                    .map(|(id, title)| format!("{title} ({id})"))
                    .collect::<Vec<_>>();
                if matches.len() > 5 {
                    choices.push(format!("{} more", matches.len() - 5));
                }
                return Err(format!(
                    "session selector {value:?} is ambiguous. Matches include {}",
                    choices.join(", ")
                ));
            }
        };
        self.refilter();
        Ok(())
    }

    /// The search text of the page on screen.
    pub fn page_query(&self) -> &str {
        if self.browser.open {
            &self.browser.query
        } else {
            &self.query
        }
    }

    fn query_mut(&mut self) -> &mut String {
        if self.browser.open {
            &mut self.browser.query
        } else {
            &mut self.query
        }
    }

    fn search_changed(&mut self) {
        if self.browser.open {
            self.browser.refilter(self.now);
        } else {
            self.refilter();
        }
    }

    pub fn handle_paste(&mut self, value: &str) -> Action {
        if self.mode != Mode::Search || value.is_empty() {
            return Action::None;
        }
        self.query_mut().extend(value.chars().filter_map(|ch| {
            if ch.is_whitespace() {
                Some(' ')
            } else if ch.is_control() {
                None
            } else {
                Some(ch)
            }
        }));
        self.search_changed();
        Action::Redraw
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Action::Quit;
        }
        if self.mode == Mode::Search {
            return self.handle_search_key(key);
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return Action::None;
        }
        if key.code == KeyCode::Char('q') {
            return Action::Quit;
        }
        if key.code == KeyCode::Char('r') {
            return Action::Refresh;
        }
        if self.mode == Mode::Help {
            return match key.code {
                KeyCode::Esc | KeyCode::Left | KeyCode::Char('?') => {
                    self.mode = Mode::Normal;
                    Action::Redraw
                }
                _ => Action::None,
            };
        }
        if self.mode == Mode::Sessions {
            return self.handle_session_key(key.code);
        }
        self.handle_normal_key(key)
    }

    fn handle_search_key(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Enter | KeyCode::Left => self.mode = Mode::Normal,
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.query_mut().clear();
                self.search_changed();
            }
            KeyCode::Backspace => {
                self.query_mut().pop();
                self.search_changed();
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.query_mut().clear();
                self.search_changed();
            }
            KeyCode::Char(ch)
                if !ch.is_control()
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.query_mut().push(ch);
                self.search_changed();
            }
            _ => return Action::None,
        }
        Action::Redraw
    }

    fn handle_session_key(&mut self, key: KeyCode) -> Action {
        self.sessions_scrolled = false;
        match key {
            KeyCode::Down | KeyCode::Char('j') => {
                self.session_cursor =
                    (self.session_cursor + 1).min(self.sessions.len().saturating_sub(1));
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.session_cursor = self.session_cursor.saturating_sub(1);
            }
            KeyCode::Enter | KeyCode::Right => {
                self.session = self
                    .sessions
                    .get(self.session_cursor)
                    .and_then(|row| row.id.clone());
                self.refilter();
                self.mode = Mode::Normal;
            }
            KeyCode::Esc | KeyCode::Left | KeyCode::Char('f') => self.mode = Mode::Normal,
            _ => return Action::None,
        }
        Action::Redraw
    }

    fn handle_normal_key(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Char('/') => self.mode = Mode::Search,
            KeyCode::Char('?') => self.mode = Mode::Help,
            KeyCode::Char('g') => self.toggle_all_jobs(),
            _ if self.browser.open => return self.handle_browser_key(key.code),
            KeyCode::Down | KeyCode::Char('j') => {
                self.select((self.selected + 1).min(self.visible.len().saturating_sub(1)));
            }
            KeyCode::Up | KeyCode::Char('k') => self.select(self.selected.saturating_sub(1)),
            KeyCode::Char('s') => {
                self.sort = self.sort.next();
                self.refilter();
            }
            KeyCode::Char('f') => {
                self.mode = Mode::Sessions;
                self.sessions_scrolled = false;
                self.session_cursor = self.session_row(self.session.as_deref());
            }
            KeyCode::Char('a') => {
                self.active_only = !self.active_only;
                self.refilter();
            }
            KeyCode::Esc | KeyCode::Left if self.showing_job() => self.expanded = false,
            KeyCode::Esc if !self.query.is_empty() => {
                self.query.clear();
                self.refilter();
            }
            KeyCode::Esc | KeyCode::Left => self.back_to_sessions(),
            KeyCode::Right if self.current().is_some() && !self.expanded => self.expanded = true,
            KeyCode::Enter if self.current().is_some() => self.expanded = !self.expanded,
            KeyCode::BackTab | KeyCode::Tab => {
                let backwards =
                    key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT);
                self.set_tab(self.tab.cycle(backwards));
            }
            KeyCode::PageUp => {
                self.scroll = self
                    .scroll
                    .min(self.detail_max)
                    .saturating_sub(self.detail_page.max(1));
            }
            KeyCode::PageDown if self.scroll != usize::MAX => {
                self.scroll = self
                    .scroll
                    .saturating_add(self.detail_page.max(1))
                    .min(self.detail_max);
            }
            KeyCode::Home => self.scroll = 0,
            KeyCode::End => self.scroll = usize::MAX,
            _ => return Action::None,
        }
        Action::Redraw
    }

    fn select(&mut self, index: usize) {
        self.list_scrolled = false;
        if index != self.selected {
            self.selected = index;
            self.reset_detail();
        }
    }

    fn set_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.scroll = if self.tab == Tab::Activity {
            usize::MAX
        } else {
            0
        };
        self.detail_max = 0;
    }

    fn reset_detail(&mut self) {
        self.detail = Detail::default();
        let tab = match self.current() {
            Some(job) if job.finished.is_some() => Tab::Result,
            _ => Tab::Activity,
        };
        self.set_tab(tab);
    }

    fn visible_row(&self, id: &str) -> Option<usize> {
        self.visible
            .iter()
            .position(|&index| self.jobs[index].id == id)
    }

    fn session_row(&self, id: Option<&str>) -> usize {
        self.sessions
            .iter()
            .position(|row| row.id.as_deref() == id)
            .unwrap_or(0)
    }

    fn rebuild_sessions(&mut self) {
        let previous_cursor = self
            .sessions
            .get(self.session_cursor)
            .and_then(|row| row.id.clone());
        let previous_top = self
            .sessions
            .get(self.session_offset)
            .map(|row| row.id.clone());
        let mut all = SessionRow {
            title: "All sessions".into(),
            ..SessionRow::default()
        };
        // Each row, with the start of the job that its project came from.
        let mut sessions = BTreeMap::new();
        for info in self.catalog.iter().flatten() {
            if info.id.is_empty() {
                continue;
            }
            let row = SessionRow {
                id: Some(info.id.clone()),
                title: real_title(&info.id, &info.title).to_owned(),
                cwd: info.cwd.clone(),
                updated: info.updated,
                live: info.live,
                owner: info.owner.clone(),
                ..SessionRow::default()
            };
            let known = !info.cwd.is_empty();
            let newest = if known { i64::MAX } else { i64::MIN };
            sessions.insert(info.id.as_str(), (row, newest));
        }
        for job in &self.jobs {
            let active = usize::from(job.active());
            all.total += 1;
            all.active += active;
            let (row, newest) = sessions.entry(job.session.as_str()).or_insert_with(|| {
                let row = SessionRow {
                    id: Some(job.session.clone()),
                    ..SessionRow::default()
                };
                (row, i64::MIN)
            });
            row.total += 1;
            row.active += active;
            row.updated = row.updated.max(job.started).max(job.finished.unwrap_or(0));
            if row.title.is_empty() {
                row.title = real_title(&job.session, &job.session_title).to_owned();
            }
            if job.started > *newest && !job.cwd.is_empty() {
                *newest = job.started;
                row.cwd.clone_from(&job.cwd);
            }
        }
        if let Some((row, _)) = sessions.get_mut("") {
            row.title = "Unknown session".into();
        }
        let every: Vec<_> = sessions.into_values().map(|(row, _)| row).collect();
        let mut rows: Vec<_> = every.iter().filter(|row| row.total > 0).cloned().collect();
        for row in &mut rows {
            if row.title.is_empty() {
                row.title = row.id.clone().unwrap_or_default();
            }
        }
        rows.sort_by_cached_key(|row| {
            (
                row.id.as_deref() == Some(""),
                row.title.to_lowercase(),
                row.id.clone(),
            )
        });
        self.browser.replace(every, self.now);
        self.sessions.clear();
        self.sessions.push(all);
        self.sessions.extend(rows);
        self.session_cursor = self.session_row(previous_cursor.as_deref());
        if let Some(id) = previous_top {
            self.session_offset = self.session_row(id.as_deref());
        }
    }

    fn refilter(&mut self) {
        let previous = self.current().map(|job| job.id.clone());
        self.list_scrolled = false;
        self.rebuild_visible(previous.as_deref(), 0);
    }

    fn rebuild_visible(&mut self, previous: Option<&str>, fallback: usize) {
        let query = self.query.to_lowercase();
        let terms: Vec<_> = query.split_whitespace().collect();
        self.visible.clear();
        self.visible
            .extend(self.jobs.iter().enumerate().filter_map(|(index, job)| {
                if (self.active_only && !job.active())
                    || self.session.as_ref().is_some_and(|id| job.session != *id)
                {
                    return None;
                }
                matches_query(job, &terms).then_some(index)
            }));
        let recent = |index: usize| {
            let job = &self.jobs[index];
            (!job.active(), Reverse(job.started), job.id.as_str())
        };
        match self.sort {
            Sort::Recent => self.visible.sort_unstable_by_key(|&index| recent(index)),
            Sort::Session => {
                let order: HashMap<_, _> = self
                    .sessions
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, row)| row.id.as_deref().map(|id| (id, idx)))
                    .collect();
                self.visible.sort_unstable_by_key(|&index| {
                    let group = order
                        .get(self.jobs[index].session.as_str())
                        .copied()
                        .unwrap_or(usize::MAX);
                    (group, recent(index))
                });
            }
            Sort::Agent => self.visible.sort_by_cached_key(|&index| {
                let job = &self.jobs[index];
                (
                    job.target.to_lowercase(),
                    job.model.to_lowercase(),
                    recent(index),
                )
            }),
            Sort::Status => self.visible.sort_by_cached_key(|&index| {
                (self.jobs[index].status.to_lowercase(), recent(index))
            }),
        }
        self.selected = previous
            .and_then(|id| self.visible_row(id))
            .unwrap_or_else(|| fallback.min(self.visible.len().saturating_sub(1)));
        if !self.list_scrolled {
            self.offset = self.offset.min(self.selected);
        }
        if self.current().map(|job| job.id.as_str()) != previous {
            self.reset_detail();
        }
    }
}

/// Sources fall back to the ID for untitled sessions. Treat that as no title.
fn real_title<'a>(id: &str, title: &'a str) -> &'a str {
    if title == id { "" } else { title }
}

fn matches_query(job: &Job, terms: &[&str]) -> bool {
    let fields = [
        job.id.as_str(),
        &job.target,
        &job.model,
        &job.status,
        &job.cwd,
        &job.session,
        &job.session_title,
        &job.caller_host,
        &job.phase,
        &job.task,
        &job.parent,
    ];
    contains_all(&fields, terms)
}

/// Whether every lowercase term occurs somewhere in the fields.
fn contains_all(fields: &[&str], terms: &[&str]) -> bool {
    if terms.is_empty() {
        return true;
    }
    let text = fields.join(" ").to_lowercase();
    terms.iter().all(|term| text.contains(term))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: &str, status: &str, started: i64, session: &str, title: &str) -> Job {
        Job {
            id: id.into(),
            status: status.into(),
            started,
            finished: (status == "completed").then_some(started + 10),
            session: session.into(),
            session_title: title.into(),
            ..Job::default()
        }
    }

    fn press(app: &mut App, code: KeyCode) -> Action {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn ids(app: &App) -> Vec<&str> {
        app.visible
            .iter()
            .map(|&index| app.jobs[index].id.as_str())
            .collect()
    }

    #[test]
    fn refresh_and_sort_preserve_the_selected_job_and_detail() {
        let done = job("done", "completed", 9, "a", "Alpha");
        let running = job("running", "running", 5, "b", "Beta");
        let mut app = App::default();
        app.update_inventory(vec![done.clone(), running.clone()], vec![]);
        assert_eq!(ids(&app), ["running", "done"]);
        assert_eq!(app.current().unwrap().id, "running");
        assert_eq!(app.tab, Tab::Activity);
        assert_eq!(app.scroll, usize::MAX);

        press(&mut app, KeyCode::Down);
        assert_eq!(app.current().unwrap().id, "done");
        assert_eq!(app.tab, Tab::Result);
        app.detail.result = "kept result".into();
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.sort, Sort::Session);
        assert_eq!(ids(&app), ["done", "running"]);
        assert_eq!(app.current().unwrap().id, "done");
        assert_eq!(app.detail.result, "kept result");

        let later = job("later", "running", 20, "a", "Alpha");
        app.update_inventory(vec![later, running.clone(), done], vec![]);
        assert_eq!(ids(&app), ["later", "done", "running"]);
        assert_eq!(app.current().unwrap().id, "done");
        assert_eq!(app.detail.result, "kept result");

        app.update_inventory(vec![running], vec![]);
        assert_eq!(app.current().unwrap().id, "running");
        assert!(app.detail.result.is_empty());
    }

    #[test]
    fn live_search_combines_terms_with_active_and_session_filters() {
        let mut first = job("first", "running", 3, "alpha", "Café Tools");
        first.task = "Check router state".into();
        let mut second = job("second", "completed", 2, "beta", "Café Notes");
        second.task = "Document router state".into();
        let third = job("third", "running", 1, "alpha", "Café Tools");
        let mut app = App::default();
        app.update_inventory(vec![first, second, third], vec![]);

        press(&mut app, KeyCode::Char('/'));
        assert_eq!(app.handle_paste("CAFÉ\nrouter"), Action::Redraw);
        assert_eq!(app.query, "CAFÉ router");
        assert_eq!(ids(&app), ["first", "second"]);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(ids(&app), ["first"]);
        app.apply_session_selector("café tools").unwrap();
        assert_eq!(ids(&app), ["first"]);
        press(&mut app, KeyCode::Esc);
        assert!(app.query.is_empty());
        assert_eq!(ids(&app), ["first", "third"]);
    }

    #[test]
    fn session_picker_counts_and_selects_known_and_unknown_sessions() {
        let active = job("one", "running", 1, "known", "Deploy");
        let done = job("two", "completed", 2, "known", "Deploy");
        let unknown = job("three", "running", 3, "", "");
        let also_known = job("four", "completed", 4, "second", "Web deploy");
        let mut app = App::default();
        app.update_inventory(vec![unknown, done, also_known, active], vec![]);

        assert_eq!((app.sessions[0].total, app.sessions[0].active), (4, 2));
        assert_eq!((app.sessions[1].total, app.sessions[1].active), (2, 1));
        assert!(
            app.apply_session_selector("deploy")
                .unwrap_err()
                .contains("ambiguous")
        );
        app.apply_session_selector("known").unwrap();
        assert_eq!(ids(&app), ["one", "two"]);

        press(&mut app, KeyCode::Char('f'));
        assert_eq!(app.mode, Mode::Sessions);
        assert_eq!(app.session_cursor, 1);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.session.as_deref(), Some(""));
        assert_eq!(ids(&app), ["three"]);
    }

    #[test]
    fn detail_controls_use_the_current_viewport_and_follow_tail() {
        let mut app = App::default();
        app.update_inventory(vec![job("one", "running", 1, "", "")], vec![]);
        app.detail_max = 29;
        app.detail_page = 8;
        assert_eq!(press(&mut app, KeyCode::PageUp), Action::Redraw);
        assert_eq!(app.scroll, 21);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.scroll, 29);
        press(&mut app, KeyCode::Home);
        assert_eq!(app.scroll, 0);
        press(&mut app, KeyCode::End);
        assert_eq!(app.scroll, usize::MAX);
        press(&mut app, KeyCode::Tab);
        assert_eq!((app.tab, app.scroll), (Tab::Result, 0));
        press(&mut app, KeyCode::BackTab);
        assert_eq!((app.tab, app.scroll), (Tab::Activity, usize::MAX));
        press(&mut app, KeyCode::Enter);
        assert!(app.expanded);
        press(&mut app, KeyCode::Esc);
        assert!(!app.expanded);
    }

    #[test]
    fn key_actions_work_in_their_modes() {
        let mut app = App::default();
        assert_eq!(press(&mut app, KeyCode::Char('r')), Action::Refresh);
        press(&mut app, KeyCode::Char('?'));
        assert_eq!(app.mode, Mode::Help);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.mode, Mode::Normal);
        press(&mut app, KeyCode::Char('/'));
        assert_eq!(press(&mut app, KeyCode::Char('q')), Action::Redraw);
        assert_eq!(app.query, "q");
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Action::Quit
        );
    }
}
