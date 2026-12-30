mod browser;
mod mouse;

use ratatui::{Terminal, backend::TestBackend, layout::Position, style::Color};

use super::{draw, text};
use crate::{
    app::{App, Mode, SessionRow, Sort, Tab},
    data::{Detail, Job},
    updates::Status,
};

const NOW: i64 = 1_798_600_000;
const SESSION: &str = "019b6a3e-7f21-7c10-9d55-2f4c8a1be903";

fn job(id: &str, status: &str, session: &str, title: &str) -> Job {
    let active = matches!(status, "running" | "queued");
    Job {
        id: id.into(),
        target: "claude".into(),
        model: "opus".into(),
        status: status.into(),
        cwd: "/oscar/home/someone/cospan-tui".into(),
        session: session.into(),
        session_title: title.into(),
        caller_host: "codex-mcp-client".into(),
        started: NOW - 724,
        finished: (!active).then_some(NOW - 60),
        phase: "investigating".into(),
        task: "Build the polished dashboard renderer".into(),
        ..Job::default()
    }
}

fn app() -> App {
    let mut jobs = vec![
        job(
            "claude-261229235301-c99b0e",
            "running",
            SESSION,
            "Cospan TUI dashboard",
        ),
        job(
            "agy-261229201007-3bf69b",
            "queued",
            SESSION,
            "Cospan TUI dashboard",
        ),
        job("agy-261229153945-6086c4", "done", "", ""),
        job(
            "claude-261229170233-eed98b",
            "error",
            "019b-other",
            "日本語のセッション名",
        ),
    ];
    jobs[1].target = "agy".into();
    jobs[1].model = "gemini-helium-medium".into();
    jobs[1].task = "数据分析 👩‍💻 résumé ".repeat(12);
    jobs[2].cwd = format!(
        "/oscar/data/{}/experiments",
        "very-long-directory-name/".repeat(12)
    );
    let row = |id: Option<&str>, title: &str, total, active| SessionRow {
        id: id.map(Into::into),
        title: title.into(),
        total,
        active,
        ..SessionRow::default()
    };
    App {
        visible: (0..jobs.len()).collect(),
        jobs,
        detail: Detail {
            activity: (1..=300).map(|n| format!("step {n}\n")).collect(),
            result: "# Report\n\nAll good.\n```\nlet x = 1;\n```\n".into(),
            prompt: "Build it".into(),
            files: vec!["/oscar/home/someone/cospan-tui/src/ui.rs".into()],
        },
        sessions: vec![
            row(None, "All sessions", 4, 2),
            row(Some(SESSION), "Cospan TUI dashboard", 2, 2),
            row(Some(""), "", 1, 0),
            row(Some("019b-other"), "日本語のセッション名", 1, 0),
        ],
        loading: false,
        now: NOW,
        ..App::default()
    }
}

fn terminal(app: &mut App, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| draw(frame, app)).unwrap();
    terminal
}

fn screen(app: &mut App, width: u16, height: u16) -> String {
    let terminal = terminal(app, width, height);
    let buffer = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        let mut x = 0;
        let mut row = String::new();
        while x < width {
            let symbol = buffer[(x, y)].symbol();
            row.push_str(symbol);
            x += (text::width(symbol) as u16).max(1);
        }
        out.push_str(row.trim_end());
        out.push('\n');
    }
    out
}

#[test]
fn standard_terminal_identifies_the_selected_job() {
    let out = screen(&mut app(), 80, 24);
    for part in [
        "cospan",
        "2 active",
        "1 waiting",
        "1 failed in 24h",
        "investigating",
        "12m04s elapsed",
        "Build the polished dashboard renderer",
        "Cospan TUI dashboard",
        SESSION,
        "claude-261229235301-c99b0e",
        "/oscar/home/someone/cospan-tui",
        "All sessions",
        "step 300",
        "following",
        "? help",
        "q quit",
        "1/4",
    ] {
        assert!(out.contains(part), "missing {part:?} in\n{out}");
    }
}

#[test]
fn sessions_header_counts_all_active_sessions_and_labels_jobs() {
    let mut app = app();
    app.browser.open = true;
    app.browser.query = "idle".into();
    app.browser.rows = vec![
        SessionRow {
            id: Some("running".into()),
            active: 1,
            ..SessionRow::default()
        },
        SessionRow {
            id: Some("live".into()),
            live: true,
            updated: NOW - 10,
            ..SessionRow::default()
        },
        SessionRow {
            id: Some("recent".into()),
            updated: NOW - 30,
            ..SessionRow::default()
        },
        SessionRow {
            id: Some("dormant-old".into()),
            live: true,
            updated: NOW - 7_200,
            ..SessionRow::default()
        },
        SessionRow {
            id: Some("dormant-unknown".into()),
            live: true,
            updated: 0,
            ..SessionRow::default()
        },
        SessionRow {
            id: Some("idle".into()),
            updated: NOW - 7_200,
            ..SessionRow::default()
        },
    ];
    app.browser.visible = vec![5];
    let out = screen(&mut app, 160, 24);
    for part in ["3 active sessions", "2 active jobs", "4 jobs", "2 projects"] {
        assert!(
            out.lines().next().unwrap().contains(part),
            "missing {part:?} in\n{out}"
        );
    }
    app.jobs.truncate(1);
    assert!(
        screen(&mut app, 160, 24)
            .lines()
            .next()
            .unwrap()
            .contains("1 active job")
    );

    app.update_statuses = Some([
        Status::Updating("1.2.3".into()),
        Status::Failed("network".into()),
    ]);
    let out = screen(&mut app, 70, 24);
    let header = out.lines().next().unwrap();
    assert!(
        header.contains("npm updating…"),
        "missing npm notice in\n{out}"
    );
    assert!(
        header.contains("plugin update error"),
        "missing plugin notice in\n{out}"
    );
}

/// Every small size, plus the sizes around each layout breakpoint. Widths are
/// independent, so they are shared out over a few threads.
fn sweep(mode: Mode) {
    const THREADS: usize = 4;
    let widths: Vec<u16> = (0..=60)
        .chain([72, 80, 100, 139, 140, 141, 200, 320])
        .collect();
    std::thread::scope(|scope| {
        for first in 0..THREADS {
            let widths = widths.iter().skip(first).step_by(THREADS);
            scope.spawn(move || widths.for_each(|&width| sweep_heights(mode, width)));
        }
    });
}

fn sweep_heights(mode: Mode, width: u16) {
    let mut app = app();
    app.mode = mode;
    app.sort = Sort::Session;
    app.session_cursor = 3;
    app.query = "界".repeat(40);
    app.warnings = vec!["cannot read state.json".into(); 9];
    for height in (0..=26).chain([40, 80]) {
        for expanded in [false, true] {
            app.expanded = expanded;
            app.selected = 1;
            app.tab = [Tab::Activity, Tab::Result, Tab::Prompt, Tab::Files]
                [(width as usize + height as usize) % 4];
            terminal(&mut app, width, height);
        }
    }
}

// One test per mode, so the harness runs them in parallel.

#[test]
fn every_size_renders_in_normal_mode() {
    sweep(Mode::Normal);
}

#[test]
fn every_size_renders_in_search_mode() {
    sweep(Mode::Search);
}

#[test]
fn every_size_renders_in_session_picker() {
    sweep(Mode::Sessions);
}

#[test]
fn every_size_renders_in_help() {
    sweep(Mode::Help);
}

#[test]
fn full_ids_survive_narrow_terminals() {
    let mut app = app();
    app.expanded = true;
    for width in [30, 40, 48, 60, 80, 140] {
        let out: String = screen(&mut app, width, 30).split_whitespace().collect();
        assert!(out.contains(SESSION), "session id at {width}\n{out}");
        assert!(
            out.contains("claude-261229235301-c99b0e"),
            "job id at {width}\n{out}"
        );
    }
}

#[test]
fn wide_terminal_shows_table_and_output_together() {
    let out = screen(&mut app(), 180, 40);
    let line = out.lines().find(|line| line.contains("STATUS")).unwrap();
    assert!(line.contains('│'), "{out}");
    assert!(out.contains("step 300"), "{out}");
    assert!(out.contains("2026-"), "start time is spelled out\n{out}");
}

#[test]
fn selection_stays_visible_and_offset_is_minimal() {
    for sort in [Sort::Recent, Sort::Session] {
        let mut app = app();
        app.sort = sort;
        app.jobs = (0..200)
            .map(|n| {
                let mut job = job(&format!("job-{n}"), "done", &format!("s{}", n / 3), "");
                job.task = format!("<task {n}>");
                job
            })
            .collect();
        app.visible = (0..200).collect();
        for selected in [0, 5, 199, 198, 100, 101, 0] {
            app.selected = selected;
            let out = screen(&mut app, 80, 24);
            assert!(
                out.contains(&format!("<task {selected}>")),
                "{selected}\n{out}"
            );
            assert!(app.offset <= selected);
        }
        // A filter that shortens the list must not leave it scrolled away.
        app.offset = 150;
        app.visible.truncate(3);
        app.selected = 2;
        assert!(screen(&mut app, 80, 24).contains("<task 0>"));
        assert_eq!(app.offset, 0);
    }
}

#[test]
fn tasks_with_a_shared_opening_stay_distinguishable() {
    let mut app = app();
    for (job, name) in app.jobs.iter_mut().zip(["alpha", "beta", "日本", "delta"]) {
        job.task = format!("Read the primary paper https://example.org/papers/{name} and report");
    }
    let out = screen(&mut app, 80, 24);
    let table: String = out.lines().take(7).collect();
    for name in ["Read th…", "alpha", "beta", "日本", "delta"] {
        assert!(table.contains(name), "missing {name:?} in\n{out}");
    }
}

#[test]
fn stale_selection_is_clamped() {
    let mut app = app();
    app.selected = 99;
    app.offset = 99;
    assert!(screen(&mut app, 80, 24).contains("4/4"));
    assert_eq!(app.selected, 3);
}

#[test]
fn session_sort_groups_jobs_under_headings() {
    let mut app = app();
    app.sort = Sort::Session;
    let out = screen(&mut app, 100, 40);
    assert!(
        out.contains("Cospan TUI dashboard  2 jobs, 2 active"),
        "{out}"
    );
    assert!(out.contains("Unknown session  1 job"), "{out}");
}

#[test]
fn scroll_follows_clamps_and_reports_page_metrics() {
    let mut app = app();
    app.expanded = true;
    assert!(screen(&mut app, 80, 24).contains("step 300"));
    assert_eq!(app.scroll, usize::MAX, "follow is preserved");

    app.scroll = 9_999;
    screen(&mut app, 80, 24);
    let bottom = app.scroll;
    assert!(bottom < 300);

    assert_eq!(app.detail_max, bottom);
    assert_eq!(
        app.detail_page,
        300 - bottom - 1,
        "pages overlap by one line"
    );

    app.scroll = 0;
    let out = screen(&mut app, 80, 24);
    assert!(out.contains("step 1\n") || out.contains("step 1 "), "{out}");
    assert!(out.contains("of 300"), "{out}");
}

#[test]
fn output_beyond_u16_lines_is_reachable() {
    let mut app = app();
    app.expanded = true;
    app.detail.activity = (0..70_000).map(|n| format!("row {n}\n")).collect();
    assert!(screen(&mut app, 80, 24).contains("row 69999"));
}

#[test]
fn changed_output_is_not_served_from_the_cache() {
    let mut app = app();
    app.detail.activity = "first".into();
    assert!(screen(&mut app, 80, 24).contains("first"));
    app.detail.activity = "second".into();
    let out = screen(&mut app, 80, 24);
    assert!(out.contains("second") && !out.contains("first"), "{out}");
}

#[test]
fn escape_sequences_never_reach_the_terminal() {
    let mut app = app();
    app.detail.activity =
        "\u{1b}[H\u{1b}[J\u{1b}[31mred\u{1b}[0m\tend\u{1b}]0;title\u{7}!\r\n".into();
    app.jobs[0].task = "line one\n\u{1b}[2Jline two".into();
    let out = screen(&mut app, 80, 24);
    assert!(out.contains("red end!"), "{out}");
    assert!(out.contains("line one line two"), "{out}");
    assert!(!out.contains(|c: char| c.is_control() && c != '\n'));
}

#[test]
fn empty_states_explain_themselves() {
    let mut app = App::default();
    assert!(screen(&mut app, 80, 24).contains("Loading jobs"));
    app.loading = false;
    assert!(screen(&mut app, 80, 24).contains("No Cospan jobs yet"));

    let mut app = self::app();
    app.visible.clear();
    app.active_only = true;
    app.query = "zzz".into();
    let out = screen(&mut app, 80, 24);
    for part in [
        "No jobs match",
        "Esc clears the search",
        "a includes finished jobs",
    ] {
        assert!(out.contains(part), "missing {part:?} in\n{out}");
    }

    let mut app = self::app();
    app.detail = Detail::default();
    assert!(screen(&mut app, 80, 24).contains("Waiting for the first activity"));
}

#[test]
fn search_shows_the_query_tail_and_cursor() {
    let mut app = app();
    app.mode = Mode::Search;
    app.query = "ab界".into();
    let mut terminal = terminal(&mut app, 80, 24);
    assert_eq!(terminal.get_cursor_position().unwrap(), Position::new(7, 1));

    app.query = format!("{}needle", "x".repeat(200));
    let out = screen(&mut app, 40, 24);
    assert!(out.contains("needle") && out.contains("4 matches"), "{out}");
}

#[test]
fn session_picker_shows_the_full_id_under_the_cursor() {
    let mut app = app();
    app.mode = Mode::Sessions;
    app.session_cursor = 1;
    for width in [44, 80, 160] {
        let out = screen(&mut app, width, 24);
        assert!(out.contains(SESSION), "{width}\n{out}");
        assert!(out.contains("Unknown session"), "{width}\n{out}");
    }
    app.sessions = (0..90)
        .map(|n| SessionRow {
            id: Some(format!("id-{n}")),
            title: format!("<{n}>"),
            total: 1,
            ..SessionRow::default()
        })
        .collect();
    for cursor in [0, 44, 89, 500] {
        app.session_cursor = cursor;
        assert!(screen(&mut app, 80, 24).contains(&format!("<{}>", cursor.min(89))));
    }
}

#[test]
fn help_lists_keys_and_warnings() {
    let mut app = app();
    app.mode = Mode::Help;
    app.warnings = vec!["cannot read state.json".into()];
    let out = screen(&mut app, 80, 24);
    for part in [
        "Keys · All jobs",
        "open session or job",
        "all jobs or sessions",
        "choose a session",
        "follow the end",
        "Ctrl-C",
        "cannot read state.json",
    ] {
        assert!(out.contains(part), "missing {part:?} in\n{out}");
    }
}

#[test]
fn selected_row_is_highlighted() {
    let mut app = app();
    let terminal = terminal(&mut app, 80, 24);
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(0, 3)].symbol(), "▌");
    assert_eq!(buffer[(79, 3)].bg, Color::Indexed(238));
    assert_ne!(buffer[(79, 4)].bg, Color::Indexed(238));
}

#[test]
fn activity_highlights_running_and_failed_tools() {
    let mut app = app();
    app.detail.activity = "Bash · done · ls\nRead · error · x\nEdit · running · y\nA reply".into();
    let terminal = terminal(&mut app, 80, 24);
    let buffer = terminal.backend().buffer();
    let row = |text: &str| {
        (0..24).find(|&y| {
            (0..80)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .contains(text)
        })
    };
    let color = |text: &str| buffer[(1, row(text).unwrap())].fg;
    assert_eq!(color("Bash · done"), Color::Indexed(244));
    assert_eq!(color("Read · error"), Color::Indexed(203));
    assert_eq!(color("Edit · running"), Color::Indexed(114));
    assert_eq!(color("A reply"), Color::Indexed(252));
}

#[test]
fn wrapping_loses_nothing_and_respects_width() {
    let samples = [
        "the quick brown fox jumps over the lazy dog",
        "- a bullet whose continuation should line up with its text",
        "/a/very/long/path/without/any/spaces/that/must/still/be/shown/in/full.rs",
        "日本語のとても長い文章 and mixed ascii 👩‍💻👩‍💻👩‍💻 words",
        "    indented code that wraps around the edge",
    ];
    for sample in samples {
        for max in 2..50 {
            let mut rows = Vec::new();
            text::wrap(sample, max, &mut rows);
            assert!(
                rows.iter().all(|row| text::width(row) <= max),
                "{max}: {rows:?}"
            );
            let squash = |s: &str| s.split_whitespace().collect::<String>();
            assert_eq!(squash(&rows.concat()), squash(sample), "{max}: {rows:?}");
        }
    }
    let mut rows = Vec::new();
    text::wrap("- alpha beta gamma", 12, &mut rows);
    assert_eq!(rows, ["- alpha beta", "  gamma"]);
}

#[test]
fn truncation_is_exact_with_wide_characters() {
    assert_eq!(text::fit("日本語", 4), "日…");
    assert_eq!(text::fit_tail("日本語", 4), "…語");
    assert_eq!(text::pad("日本語", 4), "日… ");
    assert_eq!(text::fit("abc", 0), "");
    assert_eq!(text::fit_tail("/a/b/project", 8), "…project");
}

#[test]
fn durations_fit_their_column() {
    for (seconds, expected) in [
        (-5, "0s"),
        (59, "59s"),
        (724, "12m04s"),
        (86_399, "23h59m"),
        (8_639_999, "99d23h"),
    ] {
        assert_eq!(text::duration(seconds), expected);
        assert!(expected.len() <= 6);
    }
}

/// `cargo test print_screens -- --ignored --nocapture` to look at the result.
#[test]
#[ignore = "prints screens for visual review"]
fn print_screens() {
    let mut app = app();
    for (width, height) in [(80, 24), (180, 36), (44, 24)] {
        println!("{width}x{height}\n{}", screen(&mut app, width, height));
    }
    app.sort = Sort::Session;
    app.expanded = false;
    println!("grouped\n{}", screen(&mut app, 110, 30));
    app.tab = Tab::Result;
    app.expanded = true;
    println!("expanded\n{}", screen(&mut app, 80, 24));
    app.mode = Mode::Sessions;
    println!("sessions\n{}", screen(&mut app, 80, 24));
    app.mode = Mode::Help;
    println!("help\n{}", screen(&mut app, 80, 24));
}
