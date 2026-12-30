//! The session page, driven by keys and by clicks on what it shows.

use crossterm::event::KeyCode;

use super::mouse::{CLICK, DOWN, UP, Ui};
use super::*;
use crate::{
    app::Action,
    sessions::{SessionInfo, SessionOwner},
    updates::Status,
};

fn info(id: &str, title: &str, age: i64, live: bool) -> SessionInfo {
    SessionInfo {
        id: id.into(),
        title: title.into(),
        cwd: format!("/work/{id}-dir"),
        updated: NOW - age,
        live,
        owner: None,
    }
}

fn catalog() -> Vec<SessionInfo> {
    vec![
        info(SESSION, "Cospan TUI dashboard", 60, true),
        info("019b-open", "Plan the release", 120, true),
        info("019b-old", "Old notes", 200_000, false),
        // Untitled sessions arrive with the ID as their title.
        info(
            "019b-untitled-4c8a1be9",
            "019b-untitled-4c8a1be9",
            300,
            false,
        ),
    ]
}

/// The session page over the usual jobs.
fn browsing() -> App {
    let jobs = app().jobs;
    let mut app = App {
        now: NOW,
        ..App::default()
    };
    app.show_sessions();
    app.update_inventory(jobs, vec![]);
    app.update_catalog(catalog());
    app
}

/// `count` live sessions without jobs, latest first.
fn many(count: usize) -> App {
    let mut app = App {
        now: NOW,
        ..App::default()
    };
    app.show_sessions();
    app.update_inventory(vec![], vec![]);
    app.update_catalog(numbered(count));
    app
}

fn numbered(count: usize) -> Vec<SessionInfo> {
    (0..count)
        .map(|n| info(&format!("id-{n}"), &format!("<{n}>"), n as i64, true))
        .collect()
}

fn viewed(ui: &Ui) -> Option<&str> {
    ui.app.session.as_deref()
}

fn selected(ui: &Ui) -> &str {
    ui.app.browser.current().unwrap().id.as_deref().unwrap()
}

#[test]
fn session_page_shows_sessions_and_no_job_pane() {
    let mut app = browsing();
    app.update_statuses = Some([Status::Failed("offline".into()), Status::Pending]);
    for (width, height) in [(80, 24), (180, 40)] {
        let out = screen(&mut app, width, height);
        for part in [
            "◆ cospan › Sessions",
            "a active sessions",
            "g all jobs",
            "ACTIVE/ALL",
            "● running  Cospan TUI dashboard",
            "2/2",
            "◇ live     Plan the release",
            "2m ago",
            "· recent   Untitled",
            "Unknown session",
            "019b-open-dir",
            "1/5 of 6",
            "→ open",
            "q quit",
            SESSION,
        ] {
            assert!(out.contains(part), "missing {part:?} in\n{out}");
        }
        for part in ["Old notes", "Activity", "TASK"] {
            assert!(!out.contains(part), "unexpected {part:?} in\n{out}");
        }
    }
    app.mode = Mode::Help;
    let out = screen(&mut app, 80, 24);
    for part in [
        "Keys · Sessions",
        "◇ live",
        "○ dormant",
        "Dormant",
        "PID",
        "tmux",
        "Updates",
        "npm cospan",
        "offline",
        "Codex plugin",
    ] {
        assert!(out.contains(part), "missing {part:?} in\n{out}");
    }
}

#[test]
fn dormant_sessions_and_owners_render_clearly_at_80_columns() {
    let dormant_id = "019b6a3e-7f21-7c10-9d55-2f4c8a1be999";
    let mut dormant_tmux = info(dormant_id, "Stale tmux session", 9_000, true);
    dormant_tmux.cwd = "/oscar/home/someone/very/deep/nested/workspace/directory/cospan-tui".into();
    dormant_tmux.owner = Some(SessionOwner {
        pid: 230499,
        tmux_session: Some("work".into()),
        tmux_pane: Some("1.0".into()),
    });

    let mut dormant_plain = info("019b-plain-pid", "Non-tmux dormant", 10_000, true);
    dormant_plain.owner = Some(SessionOwner {
        pid: 230500,
        tmux_session: None,
        tmux_pane: None,
    });

    let dormant_remote = info("019b-remote", "Remote NFS dormant", 11_000, true);

    let mut app = App {
        now: NOW,
        ..App::default()
    };
    app.show_sessions();
    app.update_inventory(vec![], vec![]);
    app.update_catalog(vec![
        info("019b-live", "Active session", 60, true),
        dormant_tmux,
        dormant_plain,
        dormant_remote,
        info("019b-idle", "Closed session", 200_000, false),
    ]);

    // Default view hides dormant and idle; header counts only active sessions.
    let active_out = screen(&mut app, 80, 24);
    assert!(active_out.contains("1 active session"), "{active_out}");
    assert!(active_out.contains("Active session"), "{active_out}");
    assert!(!active_out.contains("Stale tmux session"), "{active_out}");
    assert!(!active_out.contains("Closed session"), "{active_out}");

    // Press 'a' to reveal dormant and idle sessions.
    app.handle_key(crossterm::event::KeyEvent::new(
        KeyCode::Char('a'),
        crossterm::event::KeyModifiers::NONE,
    ));
    // Select the first dormant session (index 1, after the active session).
    app.handle_key(crossterm::event::KeyEvent::new(
        KeyCode::Down,
        crossterm::event::KeyModifiers::NONE,
    ));
    let out = screen(&mut app, 80, 24);
    for part in [
        "1 active session",
        "○ dormant",
        "Stale tmux session",
        "cospan-tui",
        dormant_id,
        "pid 230499 · tmux work:1.0",
    ] {
        assert!(out.contains(part), "missing {part:?} in\n{out}");
    }

    // Non-tmux local owner shows pid without guessing a tmux session.
    app.handle_key(crossterm::event::KeyEvent::new(
        KeyCode::Down,
        crossterm::event::KeyModifiers::NONE,
    ));
    let plain_out = screen(&mut app, 80, 24);
    assert!(plain_out.contains("pid 230500"), "{plain_out}");
    assert!(!plain_out.contains("pid 230500 · tmux"), "{plain_out}");

    // Remote/unavailable owner renders gracefully without guessing.
    app.handle_key(crossterm::event::KeyEvent::new(
        KeyCode::Down,
        crossterm::event::KeyModifiers::NONE,
    ));
    let remote_out = screen(&mut app, 80, 24);
    assert!(remote_out.contains("owner unavailable"), "{remote_out}");
}

#[test]
fn update_notices_show_on_every_page() {
    let mut app = browsing();
    app.update_statuses = Some([Status::Failed("offline".into()), Status::Pending]);
    let notice = Status::Failed("offline".into());
    let notice = format!("npm {}", notice.summary().unwrap());
    for key in [KeyCode::Null, KeyCode::Right, KeyCode::Right] {
        app.handle_key(crossterm::event::KeyEvent::new(
            key,
            crossterm::event::KeyModifiers::NONE,
        ));
        for width in [50, 80] {
            let out = screen(&mut app, width, 24);
            assert!(out.contains(&notice), "{width}\n{out}");
        }
    }
    assert!(app.showing_job());
}

#[test]
fn clicks_select_then_open_and_the_back_control_returns() {
    for (width, height) in [(80, 24), (180, 40), (44, 24)] {
        let mut ui = Ui::new(browsing(), width, height);
        assert_eq!(ui.click("Plan the"), Action::Redraw);
        assert!(ui.app.browsing_sessions());
        assert_eq!(selected(&ui), "019b-open");
        ui.click("Plan the");
        assert!(!ui.app.browsing_sessions());
        assert_eq!(viewed(&ui), Some("019b-open"));
        ui.find("No Cospan jobs in this session");
        ui.click("returns to sessions");
        assert_eq!(selected(&ui), "019b-open");

        // The arrow at the end of a row opens it at once.
        let (_, y) = ui.find("Cospan TUI");
        ui.send(CLICK, (width - 2, y));
        assert_eq!(viewed(&ui), Some(SESSION));
        assert_eq!(ui.app.visible.len(), 2);
        ui.click("←");
        assert!(ui.app.browsing_sessions());
        assert_eq!(selected(&ui), SESSION);
        // Headings and blank space do nothing.
        for spot in [ui.find("SESSION"), (2, height - 5)] {
            assert_eq!(ui.send(CLICK, spot), Action::None, "{width} {spot:?}");
        }
    }
}

#[test]
fn page_controls_are_buttons() {
    let mut ui = Ui::new(browsing(), 120, 30);
    ui.click("a active sessions");
    ui.find("Old notes");
    ui.click("all sessions");
    assert!(!ui.app.browser.all);

    ui.click("/ search");
    ui.app.handle_paste("plan");
    ui.draw();
    ui.find("1 match");
    ui.click("Plan the");
    assert_eq!(ui.app.mode, Mode::Normal);
    assert_eq!(viewed(&ui), Some("019b-open"), "it was already selected");
    ui.click("← Sessions");
    ui.find("/ plan");
    ui.press(KeyCode::Esc);

    ui.click("g all jobs");
    ui.find("cospan › All jobs");
    ui.find("f All sessions");
    assert_eq!((viewed(&ui), ui.app.visible.len()), (None, 4));
    ui.click("← Sessions");
    ui.press(KeyCode::Home);
    ui.click("→ open");
    ui.find("cospan › Session jobs");
    ui.find("f Cospan TUI dashboard");
    ui.click("→ open");
    ui.find("cospan › Job");
    ui.click("← Jobs");
    ui.click("g all jobs");
    assert_eq!((viewed(&ui), ui.app.visible.len()), (None, 4));
    ui.press(KeyCode::Char('g'));
    assert!(ui.app.browsing_sessions());
    assert_eq!(ui.click("quit"), Action::Quit);
}

#[test]
fn wheel_and_keys_scroll_long_session_lists() {
    for (width, height) in [(80, 24), (180, 40), (30, 12)] {
        let mut ui = Ui::new(many(100), width, height);
        let spot = ui.find("<1>");
        ui.send(DOWN, spot);
        let step = ui.app.browser.offset;
        assert!((1..=3).contains(&step));
        assert_eq!(ui.app.browser.selected, 0);
        // Sessions arriving above leave the scrolled rows in place.
        let top = format!("<{step}>");
        let at = ui.find(&top);
        let mut later = numbered(100);
        later.push(info("new", "<new>", -1, true));
        ui.app.update_catalog(later);
        ui.draw();
        assert_eq!(ui.find(&top), at);
        assert_eq!(selected(&ui), "id-0");

        for _ in 0..100 {
            ui.send(DOWN, spot);
        }
        ui.find("<99>");
        let bottom = ui.app.browser.offset;
        ui.send(UP, spot);
        assert!(ui.app.browser.offset < bottom);

        ui.press(KeyCode::Down);
        assert_eq!(selected(&ui), "id-1");
        ui.find("<1>");
        ui.press(KeyCode::End);
        ui.find("<99>");
        let last = ui.app.browser.selected;
        ui.press(KeyCode::PageUp);
        assert_eq!(ui.app.browser.selected, last - ui.app.browser.page);
        ui.press(KeyCode::Home);
        ui.find("<new>");
    }
}

#[test]
fn a_refresh_between_drawing_and_clicking_keeps_the_target() {
    let mut ui = Ui::new(many(10), 80, 24);
    let spot = ui.find("<3>");
    let mut later = numbered(10);
    later.push(info("new", "<new>", -1, true));
    ui.app.update_catalog(later);
    ui.send(CLICK, spot);
    assert_eq!(selected(&ui), "id-3");
    let spot = ui.find("<5>");
    ui.app.update_catalog(vec![]);
    assert_eq!(ui.send(CLICK, spot), Action::None);
}

#[test]
fn resizing_keeps_the_selection_visible_and_moves_the_targets() {
    let mut ui = Ui::new(many(100), 180, 60);
    ui.press(KeyCode::End);
    for (width, height) in [(80, 24), (40, 10), (24, 7), (200, 50)] {
        ui.resize(width, height);
        ui.find("<99>");
        let (x, y) = ui.find("<98>");
        ui.send(CLICK, (x, y));
        assert_eq!(selected(&ui), "id-98", "{width}x{height}");
        ui.press(KeyCode::Down);
    }
    // A terminal too small for the page has no stale buttons.
    ui.resize(20, 5);
    ui.find("<99>");
    for y in 0..5 {
        for kind in [CLICK, UP, DOWN] {
            assert_eq!(ui.send(kind, (3, y)), Action::None);
        }
    }
}

#[test]
fn every_size_renders_the_session_page() {
    for mode in [Mode::Normal, Mode::Search, Mode::Help] {
        let mut app = browsing();
        app.browser.all = true;
        app.warnings = vec!["cannot read state.json".into(); 9];
        app.mode = mode;
        for width in (0..=60).chain([64, 80, 140, 320]) {
            for height in (0..=12).chain([24, 60]) {
                terminal(&mut app, width, height);
            }
        }
    }
}

#[test]
fn empty_session_pages_offer_a_way_out() {
    let mut app = App {
        now: NOW,
        ..App::default()
    };
    app.show_sessions();
    assert!(screen(&mut app, 80, 24).contains("Loading sessions"));
    app.update_inventory(vec![], vec![]);
    app.update_catalog(vec![]);
    assert!(screen(&mut app, 80, 24).contains("No Codex sessions yet"));

    app.update_catalog(vec![info("old", "Old notes", 200_000, false)]);
    let mut ui = Ui::new(app, 80, 24);
    ui.find("No active sessions");
    ui.click("includes dormant and older sessions");
    ui.find("Old notes");
    ui.press(KeyCode::Char('/'));
    ui.app.handle_paste("zzz");
    ui.draw();
    ui.find("No sessions match");
    ui.click("clears the search");
    ui.find("Old notes");

    // Clicking a key's action in the search field does not type that key.
    ui.press(KeyCode::Char('a'));
    ui.press(KeyCode::Char('/'));
    ui.app.handle_paste("old");
    ui.draw();
    ui.click("includes dormant and older sessions");
    assert_eq!(ui.app.browser.query, "old");
    ui.find("Old notes");

    let mut app = browsing();
    app.now = NOW + 100_000;
    app.update_inventory(vec![job("j", "done", "s", "Finished")], vec![]);
    app.update_catalog(vec![]);
    let mut ui = Ui::new(app, 80, 24);
    ui.click("shows all Cospan jobs");
    assert!(!ui.app.browsing_sessions());
    assert_eq!(ui.app.visible.len(), 1);
}

/// `cargo test print_session -- --ignored --nocapture` to look at the result.
#[test]
#[ignore = "prints screens for visual review"]
fn print_session_screens() {
    let mut app = browsing();
    for (width, height) in [(80, 24), (180, 20), (44, 14), (24, 9)] {
        println!("{width}x{height}\n{}", screen(&mut app, width, height));
    }
    app.mode = Mode::Help;
    println!("help\n{}", screen(&mut app, 80, 24));
}
