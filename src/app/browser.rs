//! The session browser and moving between it, job lists and a single job.

use std::cmp::Reverse;

use crossterm::event::KeyCode;

use super::{Action, App, Mode, SessionRow, contains_all};
use crate::sessions::SessionInfo;

/// Seconds after its last change that a session still counts as active.
const RECENT: i64 = 3600;

/// What a session is doing, busiest first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Activity {
    /// Cospan jobs are running or queued.
    Running,
    /// Codex has the session open and it changed within the past hour.
    Live,
    /// The session or one of its jobs changed within the past hour.
    Recent,
    /// Codex still holds the session open, with no activity in the past hour.
    Dormant,
    Idle,
}

impl Activity {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Live | Self::Recent)
    }

    fn rank(self) -> u8 {
        match self {
            Self::Running | Self::Live => 0,
            Self::Recent => 1,
            Self::Dormant => 2,
            Self::Idle => 3,
        }
    }
}

impl SessionRow {
    pub fn activity(&self, now: i64) -> Activity {
        let recent = self.updated > 0 && now - self.updated <= RECENT;
        if self.active > 0 {
            Activity::Running
        } else if self.live && recent {
            Activity::Live
        } else if self.live {
            Activity::Dormant
        } else if recent {
            Activity::Recent
        } else {
            Activity::Idle
        }
    }

    fn key(&self) -> &str {
        self.id.as_deref().unwrap_or("")
    }
}

/// The session page. Its search, filter and position are its own, so they
/// survive a visit to a job list.
#[derive(Debug, Default)]
pub struct Browser {
    pub open: bool,
    /// Include sessions that are dormant or idle.
    pub all: bool,
    pub query: String,
    /// Every known session, with or without jobs: active ones first, then
    /// dormant and idle, each by latest change.
    pub rows: Vec<SessionRow>,
    pub visible: Vec<usize>,
    pub selected: usize,
    pub offset: usize,
    /// The wheel moved the list off the selection, as in `App::list_scrolled`.
    pub scrolled: bool,
    /// Renderer sets the number of sessions on screen.
    pub page: usize,
}

impl Browser {
    pub fn get(&self, index: usize) -> Option<&SessionRow> {
        self.rows.get(*self.visible.get(index)?)
    }

    pub fn current(&self) -> Option<&SessionRow> {
        self.get(self.selected)
    }

    fn id_at(&self, index: usize) -> Option<String> {
        self.get(index).map(|row| row.key().to_owned())
    }

    pub(super) fn position(&self, id: &str) -> Option<usize> {
        self.visible
            .iter()
            .position(|&index| self.rows[index].key() == id)
    }

    pub(super) fn select(&mut self, index: usize) {
        self.scrolled = false;
        self.selected = index.min(self.visible.len().saturating_sub(1));
    }

    /// Take new rows, holding the selection and a wheel-scrolled list still.
    pub(super) fn replace(&mut self, mut rows: Vec<SessionRow>, now: i64) {
        let selected = self.id_at(self.selected);
        let top = (self.scrolled && self.offset > 0)
            .then(|| self.id_at(self.offset))
            .flatten();
        rows.sort_by_cached_key(|row| {
            (
                row.activity(now).rank(),
                Reverse(row.updated),
                row.title.to_lowercase(),
                row.id.clone(),
            )
        });
        self.rows = rows;
        self.filter(selected.as_deref(), self.selected, now);
        if let Some(index) = top.and_then(|id| self.position(&id)) {
            self.offset = index;
        }
    }

    pub(super) fn refilter(&mut self, now: i64) {
        let selected = self.id_at(self.selected);
        self.scrolled = false;
        self.filter(selected.as_deref(), 0, now);
    }

    fn filter(&mut self, selected: Option<&str>, fallback: usize, now: i64) {
        let query = self.query.to_lowercase();
        let terms: Vec<_> = query.split_whitespace().collect();
        let shown = |row: &SessionRow| {
            (self.all || row.activity(now).is_active())
                && contains_all(&[row.key(), &row.title, &row.cwd], &terms)
        };
        self.visible = (0..self.rows.len())
            .filter(|&index| shown(&self.rows[index]))
            .collect();
        self.selected = selected
            .and_then(|id| self.position(id))
            .unwrap_or_else(|| fallback.min(self.visible.len().saturating_sub(1)));
    }
}

impl App {
    /// Start on the session page, listing active sessions.
    pub fn show_sessions(&mut self) {
        self.browser.all = false;
        self.browser.refilter(self.now);
        self.back_to_sessions();
    }

    pub fn browsing_sessions(&self) -> bool {
        self.browser.open
    }

    /// Take the latest Codex sessions. Call this on every scan, even when
    /// nothing changed, because sessions also turn idle as time passes.
    pub fn update_catalog(&mut self, catalog: Vec<SessionInfo>) {
        self.refresh(|app| {
            if app.catalog.replace(catalog).is_none() {
                // Until now only sessions with jobs were listed. Start at the
                // top of the full list instead of following one of those.
                app.browser.visible.clear();
            }
        });
    }

    pub(super) fn back_to_sessions(&mut self) {
        self.browser.open = true;
        self.expanded = false;
        self.mode = Mode::Normal;
        let viewed = self.session.as_deref();
        if let Some(index) = viewed.and_then(|id| self.browser.position(id)) {
            self.browser.select(index);
        }
    }

    /// Show every job of one session, or of all of them, finished ones too.
    fn open_jobs(&mut self, session: Option<String>) {
        self.browser.open = false;
        self.expanded = false;
        self.mode = Mode::Normal;
        self.session = session;
        self.active_only = false;
        self.query.clear();
        self.refilter();
    }

    pub(super) fn open_selected_session(&mut self) -> Action {
        let Some(id) = self.browser.id_at(self.browser.selected) else {
            return Action::None;
        };
        self.open_jobs(Some(id));
        Action::Redraw
    }

    pub(super) fn toggle_all_jobs(&mut self) {
        if self.browser.open || self.session.is_some() {
            self.open_jobs(None);
        } else {
            self.back_to_sessions();
        }
    }

    pub(super) fn handle_browser_key(&mut self, key: KeyCode) -> Action {
        let browser = &mut self.browser;
        let (selected, page) = (browser.selected, browser.page.max(1));
        match key {
            KeyCode::Down | KeyCode::Char('j') => browser.select(selected + 1),
            KeyCode::Up | KeyCode::Char('k') => browser.select(selected.saturating_sub(1)),
            KeyCode::PageDown => browser.select(selected + page),
            KeyCode::PageUp => browser.select(selected.saturating_sub(page)),
            KeyCode::Home => browser.select(0),
            KeyCode::End => browser.select(usize::MAX),
            KeyCode::Char('a') => {
                browser.all = !browser.all;
                browser.refilter(self.now);
            }
            KeyCode::Esc if !browser.query.is_empty() => {
                browser.query.clear();
                browser.refilter(self.now);
            }
            KeyCode::Enter | KeyCode::Right => return self.open_selected_session(),
            _ => return Action::None,
        }
        Action::Redraw
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyEvent, KeyModifiers};

    use super::*;
    use crate::data::Job;

    const NOW: i64 = 1_798_600_000;

    fn info(id: &str, age: i64, live: bool) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            title: format!("Title {id}"),
            cwd: format!("/work/{id}"),
            updated: NOW - age,
            live,
            owner: None,
        }
    }

    fn job(id: &str, session: &str, status: &str, age: i64) -> Job {
        Job {
            id: id.into(),
            session: session.into(),
            status: status.into(),
            started: NOW - age,
            finished: (status == "done").then_some(NOW - age + 10),
            cwd: format!("/jobs/{id}"),
            ..Job::default()
        }
    }

    fn catalog() -> Vec<SessionInfo> {
        vec![
            info("idle", 90_000, false),
            info("recent", 600, false),
            info("dormant", 7_200, true),
            info("live", 1_200, true),
            info("busy", 50_000, false),
        ]
    }

    fn jobs() -> Vec<Job> {
        vec![
            job("b1", "busy", "running", 100),
            job("b2", "busy", "done", 9_000),
            job("i1", "idle", "done", 80_000),
        ]
    }

    fn app() -> App {
        let mut app = App {
            now: NOW,
            ..App::default()
        };
        app.show_sessions();
        app.update_inventory(jobs(), vec![]);
        app.update_catalog(catalog());
        app
    }

    fn press(app: &mut App, code: KeyCode) -> Action {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn shown(app: &App) -> Vec<&str> {
        let rows = app.browser.visible.iter();
        rows.map(|&index| app.browser.rows[index].key()).collect()
    }

    fn selected(app: &App) -> &str {
        app.browser.current().unwrap().key()
    }

    fn job_ids(app: &App) -> Vec<&str> {
        let rows = app.visible.iter();
        rows.map(|&index| app.jobs[index].id.as_str()).collect()
    }

    #[test]
    fn sessions_are_filtered_by_activity_and_ordered() {
        let mut app = app();
        assert!(app.browsing_sessions());
        // Running and live sessions first, each by latest change.
        assert_eq!(shown(&app), ["busy", "live", "recent"]);
        assert_eq!(selected(&app), "busy", "the first catalog starts on top");
        let states = [Activity::Running, Activity::Live, Activity::Recent];
        for (index, state) in states.into_iter().enumerate() {
            assert_eq!(app.browser.get(index).unwrap().activity(NOW), state);
        }

        press(&mut app, KeyCode::Char('a'));
        assert_eq!(shown(&app), ["busy", "live", "recent", "dormant", "idle"]);
        assert_eq!(app.browser.get(3).unwrap().activity(NOW), Activity::Dormant);
        assert_eq!(app.browser.get(4).unwrap().activity(NOW), Activity::Idle);
        assert!(!app.active_only, "the job filter is separate");
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(shown(&app), ["busy", "live", "recent"]);
        assert_eq!(selected(&app), "busy");
    }

    #[test]
    fn activity_classification_and_aging_follow_lock_and_recency_rules() {
        let mut running_old = SessionRow {
            id: Some("running-old".into()),
            active: 1,
            updated: 0,
            live: false,
            ..SessionRow::default()
        };
        assert_eq!(running_old.activity(NOW), Activity::Running);
        running_old.updated = NOW - 500_000;
        assert_eq!(running_old.activity(NOW), Activity::Running);

        let live_boundary = SessionRow {
            id: Some("live-boundary".into()),
            updated: NOW - RECENT,
            live: true,
            ..SessionRow::default()
        };
        assert_eq!(live_boundary.activity(NOW), Activity::Live);
        assert_eq!(live_boundary.activity(NOW + 1), Activity::Dormant);

        let dormant_unknown = SessionRow {
            id: Some("dormant-unknown".into()),
            updated: 0,
            live: true,
            ..SessionRow::default()
        };
        assert_eq!(dormant_unknown.activity(NOW), Activity::Dormant);
        assert!(!dormant_unknown.activity(NOW).is_active());

        let recent_boundary = SessionRow {
            id: Some("recent-boundary".into()),
            updated: NOW - RECENT,
            live: false,
            ..SessionRow::default()
        };
        assert_eq!(recent_boundary.activity(NOW), Activity::Recent);
        assert_eq!(recent_boundary.activity(NOW + 1), Activity::Idle);

        // A live session ages into Dormant and leaves the default active view
        // while staying visible when `a` (all) is toggled on.
        let mut app = app();
        assert!(shown(&app).contains(&"live"));
        assert!(!shown(&app).contains(&"dormant"));
        app.now = NOW + 2_401;
        app.update_catalog(catalog());
        assert!(!shown(&app).contains(&"live"));
        press(&mut app, KeyCode::Char('a'));
        assert!(shown(&app).contains(&"live"));
        assert!(shown(&app).contains(&"dormant"));
        assert_eq!(
            app.browser
                .rows
                .iter()
                .find(|row| row.key() == "live")
                .unwrap()
                .activity(app.now),
            Activity::Dormant
        );
    }

    #[test]
    fn toggle_all_preserves_selection_and_search() {
        let mut app = app();
        press(&mut app, KeyCode::Char('/'));
        app.handle_paste("title");
        press(&mut app, KeyCode::Enter);
        // Select "recent" (index 2 in active view).
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(selected(&app), "recent");
        assert_eq!(app.browser.query, "title");

        press(&mut app, KeyCode::Char('a'));
        assert_eq!(shown(&app), ["busy", "live", "recent", "dormant", "idle"]);
        assert_eq!(selected(&app), "recent");
        assert_eq!(app.browser.query, "title");

        // Select "dormant" then hide non-active again: search stays, selection clamps safely.
        press(&mut app, KeyCode::Down);
        assert_eq!(selected(&app), "dormant");
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(shown(&app), ["busy", "live", "recent"]);
        assert_eq!(selected(&app), "busy");
        assert_eq!(app.browser.query, "title");
    }

    #[test]
    fn jobs_and_catalog_merge_into_one_row_per_session() {
        let mut app = app();
        let busy = app.browser.current().unwrap();
        assert_eq!((busy.active, busy.total), (1, 2));
        assert_eq!(busy.title, "Title busy");
        assert_eq!((busy.cwd.as_str(), busy.updated), ("/work/busy", NOW - 100));

        // Without a catalog, jobs alone supply the rows. The newest job names
        // the project, and IDs standing in for titles are dropped.
        let mut orphan = job("x", "", "running", 5);
        orphan.parent = "gone".into();
        let mut jobs = jobs();
        jobs[0].session_title = "busy".into();
        jobs.push(orphan);
        app.update_inventory(jobs, vec![]);
        app.update_catalog(vec![]);
        assert_eq!(shown(&app), ["", "busy"]);
        let rows = &app.browser;
        assert_eq!(rows.get(0).unwrap().title, "Unknown session");
        assert_eq!(rows.get(1).unwrap().title, "");
        assert_eq!(rows.get(1).unwrap().cwd, "/jobs/b1");
    }

    #[test]
    fn a_job_finishing_within_the_hour_keeps_its_session_active() {
        let mut app = app();
        let mut long = job("l", "idle", "done", 80_000);
        long.finished = Some(NOW - 3_600);
        app.update_inventory(vec![long], vec![]);
        assert!(shown(&app).contains(&"idle"));
        // Time alone retires it on the next scan.
        app.now += 1;
        app.update_catalog(catalog());
        assert!(!shown(&app).contains(&"idle"));
    }

    #[test]
    fn arrows_walk_from_sessions_to_one_job_and_back() {
        let mut app = app();
        app.active_only = true;
        app.query = "stale".into();
        press(&mut app, KeyCode::Right);
        assert!(!app.browsing_sessions());
        assert_eq!(app.session.as_deref(), Some("busy"));
        assert_eq!(job_ids(&app), ["b1", "b2"], "finished jobs are included");

        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Right);
        assert!(app.expanded);
        assert_eq!(press(&mut app, KeyCode::Right), Action::None);
        press(&mut app, KeyCode::Left);
        assert!(!app.expanded && !app.browsing_sessions());
        assert_eq!(app.current().unwrap().id, "b2");
        press(&mut app, KeyCode::Left);
        assert!(app.browsing_sessions());
        assert_eq!(selected(&app), "busy");
        assert_eq!(press(&mut app, KeyCode::Left), Action::None);
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);

        press(&mut app, KeyCode::Enter);
        assert_eq!(app.current().unwrap().id, "b2", "the job stays selected");
        press(&mut app, KeyCode::Enter);
        assert!(app.expanded);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);
        assert!(app.browsing_sessions());
    }

    #[test]
    fn a_session_without_jobs_opens_empty() {
        let mut app = app();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Right);
        assert_eq!(app.session.as_deref(), Some("live"));
        assert!(app.current().is_none());
        assert_eq!(press(&mut app, KeyCode::Right), Action::None);
        // Its first job appears without leaving the page.
        let mut jobs = jobs();
        jobs.push(job("new", "live", "running", 1));
        app.update_inventory(jobs, vec![]);
        assert_eq!(app.current().unwrap().id, "new");
        press(&mut app, KeyCode::Left);
        assert_eq!(selected(&app), "live");
        // The job picker lists only sessions that have jobs.
        assert!(app.sessions.iter().all(|row| row.total > 0));
    }

    #[test]
    fn g_switches_between_sessions_and_all_jobs() {
        let mut app = app();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('g'));
        assert!(!app.browsing_sessions());
        assert_eq!((app.session.as_deref(), app.visible.len()), (None, 3));
        press(&mut app, KeyCode::Char('g'));
        assert!(app.browsing_sessions());
        assert_eq!(selected(&app), "live");

        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Char('g'));
        assert_eq!((app.session.as_deref(), app.visible.len()), (None, 3));
        press(&mut app, KeyCode::Left);
        assert!(app.browsing_sessions());
    }

    #[test]
    fn a_picked_session_is_selected_on_return() {
        let mut app = app();
        press(&mut app, KeyCode::Char('a'));
        press(&mut app, KeyCode::Char('g'));
        press(&mut app, KeyCode::Char('f'));
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Left);
        assert_eq!(app.mode, Mode::Normal, "Left closes the picker first");
        assert!(!app.browsing_sessions());
        press(&mut app, KeyCode::Char('f'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Right);
        assert_eq!(app.session.as_deref(), Some("idle"));
        press(&mut app, KeyCode::Left);
        assert_eq!(selected(&app), "idle");
    }

    #[test]
    fn search_is_separate_from_the_job_search() {
        let mut app = app();
        press(&mut app, KeyCode::Char('/'));
        app.handle_paste("TITLE work/rec");
        assert_eq!(shown(&app), ["recent"]);
        assert!(app.query.is_empty());
        press(&mut app, KeyCode::Left);
        assert_eq!(app.mode, Mode::Normal, "Left leaves the field");
        press(&mut app, KeyCode::Right);
        assert_eq!(app.session.as_deref(), Some("recent"));
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('z'));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Esc);
        assert!(app.query.is_empty() && !app.browsing_sessions());
        press(&mut app, KeyCode::Esc);
        assert_eq!(shown(&app), ["recent"], "the session search is kept");
        press(&mut app, KeyCode::Esc);
        assert_eq!(shown(&app).len(), 3);
        assert_eq!(selected(&app), "recent");
    }

    #[test]
    fn live_updates_keep_the_selected_session() {
        let mut app = app();
        press(&mut app, KeyCode::End);
        assert_eq!(selected(&app), "recent");
        let mut later = catalog();
        later[1].title = "Renamed".into();
        later.push(info("new", 0, true));
        app.update_catalog(later.clone());
        assert_eq!(shown(&app), ["new", "busy", "live", "recent"]);
        assert_eq!(selected(&app), "recent");
        assert_eq!(app.browser.current().unwrap().title, "Renamed");

        // Going live moves it up, and the selection follows.
        later[1].live = true;
        app.update_catalog(later.clone());
        assert_eq!(app.browser.selected, 2);
        assert_eq!(selected(&app), "recent");

        // When it disappears, the selection stays in range.
        later.remove(1);
        app.update_catalog(later);
        assert_eq!(selected(&app), "live");
    }

    #[test]
    fn explicit_startup_stays_on_jobs() {
        let mut app = App {
            now: NOW,
            ..App::default()
        };
        app.update_inventory(jobs(), vec![]);
        app.update_catalog(catalog());
        assert!(!app.browsing_sessions());
        assert_eq!(app.visible.len(), 3);
        // A full ID also names a session that has no jobs yet.
        app.apply_session_selector("live").unwrap();
        assert!(app.visible.is_empty());
        press(&mut app, KeyCode::Left);
        assert_eq!(selected(&app), "live");
    }

    #[test]
    fn selector_finds_a_zero_job_catalog_session_before_browser_opens() {
        let mut app = App {
            now: NOW,
            ..App::default()
        };
        app.update_catalog(vec![SessionInfo {
            id: "thread-empty-42".into(),
            title: "Résumé planning".into(),
            cwd: "/work/planning".into(),
            updated: NOW - 90_000,
            live: false,
            owner: None,
        }]);

        assert!(!app.browsing_sessions());
        app.apply_session_selector("RÉSUMÉ").unwrap();
        assert_eq!(app.session.as_deref(), Some("thread-empty-42"));
        assert!(app.visible.is_empty());
    }

    #[test]
    fn selector_prefers_job_session_matches_over_zero_job_catalog_matches() {
        let mut app = App {
            now: NOW,
            ..App::default()
        };
        app.update_inventory(vec![job("j1", "job-session", "done", 20)], vec![]);
        app.jobs[0].session_title = "Deploy now".into();
        app.update_catalog(vec![SessionInfo {
            id: "zero-session".into(),
            title: "Deploy later".into(),
            cwd: "/work/later".into(),
            updated: NOW - 90_000,
            live: false,
            owner: None,
        }]);

        app.apply_session_selector("deploy").unwrap();
        assert_eq!(app.session.as_deref(), Some("job-session"));
    }
}
