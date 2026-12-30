//! Mouse events aimed at text found on the rendered screen.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use super::*;
use crate::app::Action;

pub(super) const CLICK: MouseEventKind = MouseEventKind::Down(MouseButton::Left);
pub(super) const UP: MouseEventKind = MouseEventKind::ScrollUp;
pub(super) const DOWN: MouseEventKind = MouseEventKind::ScrollDown;

/// An app with the terminal it was last drawn on. Every event is followed by a
/// redraw when the app asks for one, as in the main loop.
pub(super) struct Ui {
    pub(super) app: App,
    terminal: Terminal<TestBackend>,
}

impl Ui {
    pub(super) fn new(mut app: App, width: u16, height: u16) -> Self {
        let terminal = terminal(&mut app, width, height);
        Self { app, terminal }
    }

    pub(super) fn draw(&mut self) {
        self.terminal
            .draw(|frame| draw(frame, &mut self.app))
            .unwrap();
    }

    pub(super) fn resize(&mut self, width: u16, height: u16) {
        self.terminal.backend_mut().resize(width, height);
        self.draw();
    }

    pub(super) fn rows(&self) -> Vec<String> {
        let buffer = self.terminal.backend().buffer();
        let row = |y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol());
        (0..buffer.area.height).map(|y| row(y).collect()).collect()
    }

    /// The first cell of `text`, searching from the top.
    pub(super) fn find(&self, text: &str) -> (u16, u16) {
        let buffer = self.terminal.backend().buffer();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                let rest = (x..buffer.area.width).map(|x| buffer[(x, y)].symbol());
                if rest.collect::<String>().starts_with(text) {
                    return (x, y);
                }
            }
        }
        panic!("{text:?} is not on screen\n{}", self.rows().join("\n"));
    }

    pub(super) fn send(&mut self, kind: MouseEventKind, (column, row): (u16, u16)) -> Action {
        let action = self.app.handle_mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
        if action == Action::Redraw {
            self.draw();
        }
        action
    }

    pub(super) fn click(&mut self, text: &str) -> Action {
        self.send(CLICK, self.find(text))
    }

    pub(super) fn press(&mut self, code: KeyCode) {
        self.app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        self.draw();
    }

    fn selected(&self) -> &str {
        &self.app.current().unwrap().id
    }
}

/// `count` finished jobs, newest first, three to a session.
fn many(count: usize) -> App {
    let mut app = App {
        now: NOW,
        ..App::default()
    };
    app.update_inventory((0..count).map(numbered).collect(), vec![]);
    app
}

fn numbered(n: usize) -> Job {
    let session = format!("s{:03}", n / 3);
    let mut job = job(&format!("job-{n}"), "done", &session, &session);
    job.started = NOW - 1_000 - n as i64;
    job.task = format!("<task {n}>");
    job
}

#[test]
fn clicks_select_jobs_and_tabs_in_both_layouts() {
    for (width, height) in [(80, 24), (180, 40)] {
        let mut ui = Ui::new(many(4), width, height);
        ui.app.detail.files = vec!["a".into(), "b".into()];
        ui.draw();
        assert_eq!(ui.click("<task 2>"), Action::Redraw);
        assert_eq!(ui.selected(), "job-2", "{width}");
        // The whole row is the button, not just its text.
        let (_, y) = ui.find("<task 1>");
        ui.send(CLICK, (0, y));
        assert_eq!(ui.selected(), "job-1", "{width}");

        for (label, tab) in [
            ("Prompt", Tab::Prompt),
            ("Files", Tab::Files),
            ("Activity", Tab::Activity),
            ("Result", Tab::Result),
        ] {
            ui.click(label);
            assert_eq!(ui.app.tab, tab, "{width}");
        }

        // Column headings, output and blank space do nothing.
        for spot in [ui.find("TASK"), ui.find("This job left"), (width - 1, 0)] {
            assert_eq!(ui.send(CLICK, spot), Action::None, "{width} {spot:?}");
        }
        assert_eq!(ui.selected(), "job-1");
    }
}

#[test]
fn session_headings_are_not_jobs() {
    let mut app = many(60);
    app.sort = Sort::Session;
    let mut ui = Ui::new(app, 80, 40);
    assert_eq!(ui.click("s001  3 jobs"), Action::None);
    assert_eq!(ui.selected(), "job-0");
    ui.click("<task 3>");
    assert_eq!(ui.selected(), "job-3");
    // Scrolled into the middle of a session, its heading repeats on top.
    ui.send(DOWN, ui.find("<task 3>"));
    ui.send(DOWN, ui.find("TASK"));
    let (x, y) = ui.find("TASK");
    assert_eq!(ui.send(CLICK, (x, y + 1)), Action::None);
    let first = format!("job-{}", ui.app.offset);
    ui.send(CLICK, (x, y + 2));
    assert_eq!(ui.selected(), first);
}

#[test]
fn wheel_scrolls_the_job_list_without_moving_the_selection() {
    for (width, height) in [(80, 24), (180, 40)] {
        for sort in [Sort::Recent, Sort::Session] {
            let mut app = many(60);
            app.sort = sort;
            let mut ui = Ui::new(app, width, height);
            let list = ui.find("<task 1>");
            ui.send(DOWN, list);
            assert_eq!((ui.app.offset, ui.app.selected), (3, 0));
            ui.draw();
            assert_eq!(ui.app.offset, 3, "a live redraw does not snap back");

            for _ in 0..60 {
                ui.send(DOWN, list);
            }
            let bottom = ui.app.offset;
            ui.find("<task 59>");
            // The last page is full, so one notch up moves right away.
            ui.send(UP, list);
            assert_eq!(ui.app.offset, bottom - 3);
            ui.send(DOWN, list);
            ui.click("<task 58>");
            assert_eq!((ui.selected(), ui.app.offset), ("job-58", bottom));

            // Keys bring an offscreen selection back.
            for _ in 0..60 {
                ui.send(UP, list);
            }
            assert_eq!((ui.app.offset, ui.app.selected), (0, 58));
            assert_eq!(ui.send(UP, list), Action::None);
            ui.press(KeyCode::Down);
            ui.find("<task 59>");
        }
    }
}

#[test]
fn a_refresh_keeps_the_scrolled_rows_and_the_meaning_of_clicks() {
    let mut ui = Ui::new(many(60), 80, 24);
    for _ in 0..4 {
        ui.send(DOWN, ui.find("TASK"));
    }
    let spot = ui.find("<task 12>");
    let mut newer = numbered(99);
    newer.started = NOW;
    let mut jobs: Vec<_> = (0..60).map(numbered).collect();
    jobs.push(newer);
    ui.app.update_inventory(jobs.clone(), vec![]);
    // Before the redraw, a click still means the job that was on screen.
    ui.app.handle_mouse(MouseEvent {
        kind: CLICK,
        column: spot.0,
        row: spot.1,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(ui.selected(), "job-12");

    let mut ui = Ui::new(many(60), 80, 24);
    for _ in 0..4 {
        ui.send(DOWN, ui.find("TASK"));
    }
    ui.app.update_inventory(jobs, vec![]);
    ui.draw();
    assert_eq!(ui.find("<task 12>"), spot);
    assert_eq!(ui.selected(), "job-0");
    // A job that disappeared cannot be clicked.
    ui.app.update_inventory(vec![numbered(0)], vec![]);
    assert_eq!(ui.send(CLICK, spot), Action::None);
}

#[test]
fn wheel_scrolls_output_up_from_follow() {
    for (width, height, expanded) in [(80, 24, false), (80, 24, true), (180, 40, false)] {
        let mut app = app();
        app.expanded = expanded;
        let mut ui = Ui::new(app, width, height);
        let spot = ui.find("step 300");
        assert_eq!(ui.send(DOWN, spot), Action::None, "already following");
        let bottom = ui.app.detail_max;
        ui.send(UP, spot);
        assert_eq!(ui.app.scroll, bottom - 3);
        assert_eq!(ui.app.selected, 0);
        ui.send(DOWN, spot);
        assert_eq!(ui.app.scroll, bottom);
        assert_eq!(ui.send(DOWN, spot), Action::None);

        // Output that fits stays in follow mode.
        ui.app.scroll = usize::MAX;
        ui.app.detail.activity = "short".into();
        ui.draw();
        assert_eq!(ui.send(UP, ui.find("short")), Action::None);
        assert_eq!(ui.app.scroll, usize::MAX);
    }
}

#[test]
fn filter_controls_and_footer_hints_are_buttons() {
    let mut ui = Ui::new(app(), 120, 24);
    ui.click("any status");
    assert!(ui.app.active_only);
    ui.click("a active only");
    assert!(!ui.app.active_only);
    ui.click("recent");
    assert_eq!(ui.app.sort, Sort::Session);

    ui.click("/ search");
    assert_eq!(ui.app.mode, Mode::Search);
    ui.app.handle_paste("dashboard");
    ui.draw();
    ui.click("Enter apply");
    assert_eq!(
        (ui.app.mode, ui.app.query.as_str()),
        (Mode::Normal, "dashboard")
    );
    ui.click("/ dashboard");
    let (_, y) = ui.find("agy");
    ui.send(CLICK, (0, y));
    assert_eq!(
        ui.app.mode,
        Mode::Normal,
        "a job click leaves the search field"
    );
    assert_eq!(ui.app.query, "dashboard");
    ui.click("/ dashboard");
    ui.click("clear");
    assert!(ui.app.query.is_empty());

    ui.app.selected = 0;
    ui.draw();
    let (x, y) = ui.find("j/k select");
    ui.send(CLICK, (x, y));
    assert_eq!(ui.app.selected, 1);
    ui.send(CLICK, (x + 2, y));
    assert_eq!(ui.app.selected, 0);
    assert_eq!(ui.send(CLICK, (x + 1, y)), Action::None);
    ui.click("Tab view");
    assert_eq!(ui.app.tab, Tab::Result);
    ui.click("Activity");
    // Selecting jobs above cleared the output, which the reader would reload.
    ui.app.detail = app().detail;
    ui.draw();
    ui.click("PgUp");
    assert_eq!(ui.app.scroll, ui.app.detail_max - ui.app.detail_page);
    ui.click("End");
    assert_eq!(ui.app.scroll, usize::MAX);
    ui.click("→ open");
    assert!(ui.app.expanded);
    ui.click("← Jobs");
    assert!(!ui.app.expanded);
    ui.click("open");
    ui.click("back");
    assert!(!ui.app.expanded);
    assert_eq!(ui.click("refresh"), Action::Refresh);
    assert_eq!(ui.click("quit"), Action::Quit);
}

#[test]
fn session_picker_scrolls_and_applies_the_clicked_choice() {
    for (width, height) in [(80, 24), (180, 40), (30, 12)] {
        let mut ui = Ui::new(many(300), width, height);
        ui.press(KeyCode::Char('f'));
        let spot = ui.find("✓ All");
        ui.send(DOWN, spot);
        assert_eq!(ui.app.session_offset, 3, "{width}");
        assert_eq!(ui.app.session_cursor, 3, "the choice stays on screen");
        for _ in 0..60 {
            ui.send(DOWN, spot);
        }
        ui.click("s099");
        assert_eq!(ui.app.mode, Mode::Normal);
        assert_eq!(ui.app.session.as_deref(), Some("s099"));
        assert_eq!(ui.app.visible.len(), 3);

        // It reopens at the current session.
        ui.press(KeyCode::Char('f'));
        ui.find("✓ s099");
    }
}

#[test]
fn overlays_close_without_click_through() {
    for mode in [Mode::Sessions, Mode::Help] {
        for (width, height) in [(80, 24), (180, 40)] {
            let mut ui = Ui::new(app(), width, height);
            let behind = [
                (0, ui.find("agy").1),
                ui.find("any status"),
                ui.find("q quit"),
            ];
            for spot in behind {
                ui.app.mode = mode;
                ui.draw();
                assert_eq!(ui.send(DOWN, spot), Action::None);
                assert_eq!(ui.send(CLICK, spot), Action::Redraw);
                assert_eq!(ui.app.mode, Mode::Normal);
                assert_eq!((ui.app.selected, ui.app.active_only), (0, false));
            }
            ui.app.mode = mode;
            ui.draw();
            assert_eq!(ui.click("╭"), Action::None, "the panel is not outside");
            assert_eq!(ui.app.mode, mode);
            ui.click("Esc c");
            assert_eq!(ui.app.mode, Mode::Normal);
        }
    }
}

#[test]
fn narrow_tabs_step_and_resizing_moves_the_targets() {
    let mut ui = Ui::new(app(), 30, 24);
    ui.click("›");
    assert_eq!(ui.app.tab, Tab::Result);
    ui.click("‹");
    assert_eq!(ui.app.tab, Tab::Activity);

    let old = ui.find("›");
    ui.resize(180, 40);
    assert_eq!(ui.send(CLICK, old), Action::None);
    ui.click("Prompt");
    assert_eq!(ui.app.tab, Tab::Prompt);

    ui.app.mode = Mode::Sessions;
    ui.resize(20, 5);
    for y in 0..5 {
        for kind in [CLICK, UP, DOWN] {
            assert_eq!(ui.send(kind, (3, y)), Action::None);
        }
    }
}

#[test]
fn other_mouse_events_are_ignored() {
    let mut ui = Ui::new(app(), 80, 24);
    let spot = (0, ui.find("agy").1);
    for kind in [
        MouseEventKind::Moved,
        MouseEventKind::Up(MouseButton::Left),
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Down(MouseButton::Right),
        MouseEventKind::Down(MouseButton::Middle),
        MouseEventKind::ScrollLeft,
    ] {
        assert_eq!(ui.send(kind, spot), Action::None);
    }
    let shifted = MouseEvent {
        kind: CLICK,
        column: spot.0,
        row: spot.1,
        modifiers: KeyModifiers::SHIFT,
    };
    assert_eq!(ui.app.handle_mouse(shifted), Action::None);
    assert_eq!(ui.app.selected, 0);
    assert_eq!(ui.send(CLICK, (500, 500)), Action::None);

    let empty = App {
        loading: false,
        ..App::default()
    };
    let mut ui = Ui::new(empty, 80, 24);
    for y in 2..23 {
        for kind in [CLICK, UP, DOWN] {
            assert_eq!(ui.send(kind, (40, y)), Action::None);
        }
    }
}

const DRAG: MouseEventKind = MouseEventKind::Drag(MouseButton::Left);
const RELEASE: MouseEventKind = MouseEventKind::Up(MouseButton::Left);

/// The divider's column, read off the screen.
fn divider(ui: &Ui) -> u16 {
    let (_, y) = ui.find("TIME");
    let buffer = ui.terminal.backend().buffer();
    (0..buffer.area.width)
        .find(|&x| (y..y + 8).all(|y| buffer[(x, y)].symbol() == "│"))
        .unwrap_or_else(|| panic!("no divider\n{}", ui.rows().join("\n")))
}

fn drag(ui: &mut Ui, to: u16) {
    ui.send(CLICK, (divider(ui), 10));
    ui.send(DRAG, (to, 10));
    ui.send(RELEASE, (to, 10));
}

#[test]
fn dragging_the_divider_resizes_both_panes_live() {
    let mut ui = Ui::new(many(60), 180, 40);
    let start = divider(&ui);
    assert_eq!(start, 180 * 52 / 100, "the default is unchanged");
    let (tab, tab_row) = ui.find("Prompt");
    let (_, job_row) = ui.find("<task 5>");

    // Pressing and releasing in place changes nothing.
    ui.send(CLICK, (start, 10));
    assert_eq!(ui.send(DRAG, (start, 11)), Action::None);
    ui.send(RELEASE, (start, 10));
    assert_eq!((divider(&ui), ui.app.split), (start, None));

    // Every step shows, over tabs, job rows, the header and the footer alike.
    ui.send(CLICK, (start, 10));
    let path = [(tab, tab_row), (60, job_row), (90, 0), (70, 39), (100, 20)];
    for (x, y) in path {
        assert_eq!(ui.send(DRAG, (x, y)), Action::Redraw);
        assert_eq!(divider(&ui), x);
    }
    // Released over a job row: no click, and no more dragging.
    ui.send(RELEASE, (100, job_row));
    assert_eq!(ui.send(DRAG, (60, 20)), Action::None);
    assert_eq!(divider(&ui), 100);
    assert_eq!((ui.selected(), ui.app.tab), ("job-0", Tab::Result));
    assert_eq!(ui.app.mode, Mode::Normal);

    // A drag that starts elsewhere never takes hold of the divider.
    ui.send(CLICK, (50, job_row));
    assert_eq!(ui.send(DRAG, (100, job_row)), Action::None);
    assert_eq!(ui.send(DRAG, (120, job_row)), Action::None);
    assert_eq!(divider(&ui), 100);
}

#[test]
fn a_modified_release_ends_the_drag() {
    let mut ui = Ui::new(app(), 180, 40);
    ui.send(CLICK, (divider(&ui), 10));
    let shifted = |kind, column| MouseEvent {
        kind,
        column,
        row: 10,
        modifiers: KeyModifiers::SHIFT,
    };
    assert_eq!(ui.app.handle_mouse(shifted(DRAG, 80)), Action::Redraw);
    assert_eq!(ui.app.handle_mouse(shifted(RELEASE, 80)), Action::Redraw);
    assert_eq!(ui.send(DRAG, (110, 10)), Action::None);
    ui.draw();
    assert_eq!(divider(&ui), 80);

    // A modified press belongs to the terminal.
    assert_eq!(ui.app.handle_mouse(shifted(CLICK, 80)), Action::None);
    assert_eq!(ui.send(DRAG, (110, 10)), Action::None);

    // If a release is lost, the next press starts afresh.
    ui.send(CLICK, (80, 10));
    ui.click("Prompt");
    assert_eq!(ui.send(DRAG, (110, 10)), Action::None);
    assert_eq!((divider(&ui), ui.app.tab), (80, Tab::Prompt));
}

#[test]
fn both_panes_keep_a_usable_width() {
    for width in [140, 180, 320] {
        let mut ui = Ui::new(app(), width, 40);
        drag(&mut ui, 0);
        assert_eq!(divider(&ui), 40);
        for part in ["AGENT", "Activity  Result  Prompt  Files"] {
            ui.find(part);
        }
        drag(&mut ui, width - 1);
        assert_eq!(width - 1 - divider(&ui), 40);
        for part in ["AGENT", "Activity  Result  Prompt  Files"] {
            ui.find(part);
        }
    }
}

#[test]
fn the_chosen_proportion_outlives_other_layouts() {
    let mut ui = Ui::new(many(60), 200, 40);
    drag(&mut ui, 150);
    ui.app
        .update_inventory((0..50).map(numbered).collect(), vec![]);
    ui.draw();
    assert_eq!(divider(&ui), 150);
    ui.press(KeyCode::Enter);
    assert_eq!(ui.send(CLICK, (150, 10)), Action::None, "no divider here");
    ui.press(KeyCode::Enter);
    assert_eq!(divider(&ui), 150);

    // Stacked, then wide again at other sizes. 160 columns hits the minimum,
    // which must not replace the choice.
    let untouched = Ui::new(many(50), 100, 40).rows();
    ui.resize(100, 40);
    assert_eq!(ui.rows(), untouched, "the stacked layout is unchanged");
    for (width, expected) in [(320, 240), (160, 119), (200, 150)] {
        ui.resize(width, 40);
        assert_eq!(divider(&ui), expected, "{width}");
    }
}

#[test]
fn clicks_and_scrolls_use_the_new_widths_after_a_drag() {
    let mut ui = Ui::new(many(60), 180, 40);
    let was_table = (80, 20);
    ui.send(DOWN, was_table);
    assert_eq!((ui.app.offset, ui.app.scroll), (3, 0));
    drag(&mut ui, 60);
    ui.app.detail.result = (1..=300).map(|n| format!("line {n}\n")).collect();
    ui.draw();
    ui.send(DOWN, was_table);
    assert_eq!(
        (ui.app.offset, ui.app.scroll),
        (3, 3),
        "now over the output"
    );
    assert_eq!(ui.send(CLICK, was_table), Action::None);
    ui.send(DOWN, (20, 20));
    assert_eq!((ui.app.offset, ui.app.scroll), (6, 3));
    ui.click("Files");
    assert_eq!(ui.app.tab, Tab::Files);
    let (_, y) = ui.find("<task 8>");
    ui.send(CLICK, (59, y));
    assert_eq!(ui.selected(), "job-8");

    // An overlay covers the divider.
    ui.press(KeyCode::Char('?'));
    ui.send(CLICK, (60, 39));
    assert_eq!(ui.app.mode, Mode::Normal);
    assert_eq!(ui.send(DRAG, (90, 20)), Action::None);
    assert_eq!(divider(&ui), 60);
}
