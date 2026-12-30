mod app;
mod data;
mod sessions;
mod ui;
mod updates;

use std::env;
use std::error::Error;
use std::ffi::OsString;
use std::io::{self, BufWriter, IsTerminal, Stdout, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, Event, MouseEventKind,
};
use crossterm::execute;
use crossterm::style::Print;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::{Terminal, backend::CrosstermBackend};
use time::OffsetDateTime;

use crate::app::{Action, App};
use crate::data::{Detail, Job, Store};
use crate::sessions::Resolver;

const REFRESH_INTERVAL: Duration = Duration::from_millis(1500);
const INPUT_WAIT: Duration = Duration::from_millis(75);

/// Report clicks, the wheel and drags in SGR coordinates. Crossterm's
/// `EnableMouseCapture` also reports idle pointer movement, which is unused.
const ENABLE_MOUSE: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1006h";
/// How long a click on `q quit` waits for its button release.
const RELEASE_WAIT: Duration = Duration::from_millis(500);

fn starts_on_sessions(options: &Options, interactive: bool) -> bool {
    interactive
        && !options.once
        && !options.active_only
        && !options.all_jobs
        && options.session.is_none()
}

const HELP: &str = "\
cospan-tui — monitor local Cospan jobs

Usage: cospan-tui [OPTIONS]

Options:
  --once                 Print a tab-separated snapshot and exit
  --active               Show only active jobs initially
  --all-jobs             Start with all Cospan jobs instead of sessions (alias --jobs)
  --session <SELECTOR>   Select a session by ID or a unique ID/title substring
  --home <PATH>          Use this Cospan home (alias --cospan-home)
  --codex-home <PATH>    Use this Codex home for sessions and plugin updates
  --no-session-lookup    Skip reading Codex session metadata
  --no-mouse             Leave the mouse to the terminal
  --no-auto-update       Skip Cospan CLI and Codex plugin update checks
  -h, --help             Print help
  -V, --version          Print version

With redirected input or output, a snapshot is printed automatically.
Cospan home defaults to COSPAN_HOME, COSPAN_CONFIG_DIR, or ~/.cospan.
Codex home defaults to CODEX_HOME or ~/.codex.
Press ? in the TUI for key bindings.";

#[derive(Debug, Default)]
struct Options {
    once: bool,
    active_only: bool,
    all_jobs: bool,
    session: Option<String>,
    cospan_home: Option<PathBuf>,
    codex_home: Option<PathBuf>,
    no_session_lookup: bool,
    no_mouse: bool,
    no_auto_update: bool,
}

#[derive(Debug)]
enum Command {
    Run(Options),
    Help,
    Version,
}

impl Options {
    fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
        let mut options = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let Some(flag) = arg.to_str() else {
                return Err(format!("unexpected argument {arg:?}"));
            };
            let (name, value) = flag
                .split_once('=')
                .map_or((flag, None), |(name, value)| (name, Some(value)));
            let mut value_for = || {
                value
                    .map(OsString::from)
                    .or_else(|| {
                        args.next()
                            .filter(|value| !value.as_encoded_bytes().starts_with(b"--"))
                    })
                    .ok_or_else(|| format!("{name} requires a value"))
            };
            match name {
                "--help" | "-h" if value.is_none() => return Ok(Command::Help),
                "--version" | "-V" if value.is_none() => return Ok(Command::Version),
                "--once" if value.is_none() => options.once = true,
                "--active" if value.is_none() => options.active_only = true,
                "--all-jobs" | "--jobs" if value.is_none() => options.all_jobs = true,
                "--no-session-lookup" if value.is_none() => options.no_session_lookup = true,
                "--no-mouse" if value.is_none() => options.no_mouse = true,
                "--no-auto-update" if value.is_none() => options.no_auto_update = true,
                "--session" => {
                    options.session = Some(value_for()?.into_string().map_err(|_| {
                        "--session requires a UTF-8 session ID or substring".to_owned()
                    })?);
                }
                "--home" | "--cospan-home" => options.cospan_home = Some(value_for()?.into()),
                "--codex-home" => options.codex_home = Some(value_for()?.into()),
                _ => return Err(format!("unexpected argument {arg:?}")),
            }
        }
        Ok(Command::Run(options))
    }

    fn reader(&mut self) -> Result<Inventory, String> {
        let cospan_home = self
            .cospan_home
            .take()
            .or_else(|| env_path("COSPAN_HOME"))
            .or_else(|| env_path("COSPAN_CONFIG_DIR"))
            .or_else(|| home_path(".cospan"))
            .ok_or_else(|| "cannot find Cospan home. Set COSPAN_HOME or pass --home".to_owned())?;
        let resolver = if self.no_session_lookup {
            None
        } else {
            let codex_home = self.codex_home().ok_or_else(|| {
                "cannot find Codex home. Set CODEX_HOME or pass --no-session-lookup".to_owned()
            })?;
            Some(Resolver::new(codex_home))
        };
        Ok(Inventory {
            store: Store::new(cospan_home),
            resolver,
        })
    }

    fn codex_home(&self) -> Option<PathBuf> {
        self.codex_home
            .clone()
            .or_else(|| env_path("CODEX_HOME"))
            .or_else(|| home_path(".codex"))
    }
}

fn env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

fn home_path(directory: &str) -> Option<PathBuf> {
    env_path("HOME").map(|home| home.join(directory))
}

struct Inventory {
    store: Store,
    resolver: Option<Resolver>,
}

impl Inventory {
    fn scan(
        &mut self,
        include_catalog: bool,
    ) -> (Vec<Job>, Vec<String>, Vec<crate::sessions::SessionInfo>) {
        let (mut jobs, warnings) = self.store.scan();
        let catalog = if let Some(resolver) = &mut self.resolver {
            resolver.resolve(&mut jobs);
            if include_catalog {
                resolver.catalog()
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        (jobs, warnings, catalog)
    }
}

enum Request {
    Scan,
    Detail { generation: u64, job: Box<Job> },
}

enum Update {
    Inventory(Vec<Job>, Vec<String>, Vec<crate::sessions::SessionInfo>),
    Detail { generation: u64, detail: Detail },
}

fn background(mut reader: Inventory) -> io::Result<(SyncSender<Request>, Receiver<Update>)> {
    let (requests, work) = mpsc::sync_channel(2);
    let (updates, results) = mpsc::channel();
    thread::Builder::new()
        .name("cospan-tui-reader".into())
        .spawn(move || {
            for request in work {
                let update = match request {
                    Request::Scan => {
                        let (jobs, warnings, catalog) = reader.scan(true);
                        Update::Inventory(jobs, warnings, catalog)
                    }
                    Request::Detail { generation, job } => Update::Detail {
                        generation,
                        detail: data::detail(&job),
                    },
                };
                if updates.send(update).is_err() {
                    break;
                }
            }
        })?;
    Ok((requests, results))
}

static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);
static MOUSE_ACTIVE: AtomicBool = AtomicBool::new(false);

struct TerminalGuard;

impl TerminalGuard {
    fn enter(mouse: bool) -> io::Result<(Self, Terminal<CrosstermBackend<Stdout>>)> {
        let main_thread = thread::current().id();
        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if thread::current().id() == main_thread {
                restore_terminal();
            }
            previous_hook(info);
        }));

        enable_raw_mode()?;
        TERMINAL_ACTIVE.store(true, Ordering::Relaxed);
        let guard = Self;
        MOUSE_ACTIVE.store(mouse, Ordering::Relaxed);
        enter_screen(&mut io::stdout(), mouse)?;
        let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
        terminal.clear()?;
        Ok((guard, terminal))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

fn restore_terminal() {
    if TERMINAL_ACTIVE.swap(false, Ordering::Relaxed) {
        // Reporting stops before echo returns, so late events stay invisible.
        let mouse = MOUSE_ACTIVE.swap(false, Ordering::Relaxed);
        let _ = leave_screen(&mut io::stdout(), mouse);
        let _ = disable_raw_mode();
    }
}

fn enter_screen(output: &mut impl Write, mouse: bool) -> io::Result<()> {
    execute!(output, EnterAlternateScreen, Hide, EnableBracketedPaste)?;
    if mouse {
        execute!(output, Print(ENABLE_MOUSE))?;
    }
    Ok(())
}

fn leave_screen(output: &mut impl Write, mouse: bool) -> io::Result<()> {
    if mouse {
        execute!(output, DisableMouseCapture)?;
    }
    execute!(output, DisableBracketedPaste, Show, LeaveAlternateScreen)
}

/// Consume the release that follows a click, or the shell would read it as
/// typed text after exit.
fn await_release() -> io::Result<()> {
    let deadline = Instant::now() + RELEASE_WAIT;
    while event::poll(deadline.saturating_duration_since(Instant::now()))? {
        if matches!(event::read()?, Event::Mouse(mouse) if matches!(mouse.kind, MouseEventKind::Up(_)))
        {
            break;
        }
    }
    Ok(())
}

fn run_interactive(options: Options, reader: Inventory) -> Result<(), Box<dyn Error>> {
    let (requests, updates) = background(reader)?;
    let mouse_enabled = !options.no_mouse;
    let mut app = App {
        active_only: options.active_only,
        now: OffsetDateTime::now_utc().unix_timestamp(),
        ..App::default()
    };
    if starts_on_sessions(&options, true) {
        app.show_sessions();
    }
    let updater = if options.no_auto_update {
        None
    } else {
        let cache = env_path("XDG_CACHE_HOME")
            .filter(|path| path.is_absolute())
            .or_else(|| home_path(".cache"));
        let started = cache
            .ok_or_else(|| "no update cache directory".to_owned())
            .and_then(|path| {
                updates::Worker::start(path.join("cospan-tui"), options.codex_home())
                    .map_err(|_| "cannot start update worker".to_owned())
            });
        match started {
            Ok(worker) => {
                app.update_statuses = Some([updates::Status::Pending, updates::Status::Pending]);
                Some(worker)
            }
            Err(reason) => {
                app.update_statuses = Some(std::array::from_fn(|_| {
                    updates::Status::Failed(reason.clone())
                }));
                None
            }
        }
    };
    let (_guard, mut terminal) = TerminalGuard::enter(mouse_enabled)?;
    let mut initial_session = options.session;
    let mut redraw = true;
    let mut next_scan = Instant::now();
    let mut scan_pending = false;
    let mut detail_pending = false;
    let mut detail_needed = false;
    let mut generation = 0_u64;
    let mut selected_id = None::<String>;
    let mut was_browsing_sessions = app.browsing_sessions();

    loop {
        if let Some(worker) = &updater {
            for (channel, status) in worker.reports() {
                if let Some(statuses) = &mut app.update_statuses {
                    statuses[channel as usize] = status;
                }
                redraw = true;
            }
        }
        loop {
            match updates.try_recv() {
                Ok(Update::Inventory(jobs, warnings, catalog)) => {
                    scan_pending = false;
                    app.now = OffsetDateTime::now_utc().unix_timestamp();
                    if let Some(worker) = &updater {
                        worker.jobs_active(jobs.iter().any(Job::active));
                    }
                    if app.loading || app.jobs != jobs || app.warnings != warnings {
                        app.update_inventory(jobs, warnings);
                        redraw = true;
                    }
                    let catalog_changed = app.catalog.as_ref() != Some(&catalog);
                    app.update_catalog(catalog);
                    redraw |= catalog_changed || app.browsing_sessions();
                    if let Some(selector) = initial_session.take() {
                        app.apply_session_selector(&selector)?;
                    }
                    detail_needed = !app.browsing_sessions() && app.current().is_some();
                }
                Ok(Update::Detail {
                    generation: reply,
                    detail,
                }) => {
                    detail_pending = false;
                    if !app.browsing_sessions()
                        && reply == generation
                        && app.current().map(|job| job.id.as_str()) == selected_id.as_deref()
                        && app.detail != detail
                    {
                        app.detail = detail;
                        redraw = true;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Err("background reader stopped".into()),
            }
        }

        let browsing_sessions = app.browsing_sessions();
        let current = (!browsing_sessions).then(|| app.current()).flatten();
        if browsing_sessions != was_browsing_sessions {
            was_browsing_sessions = browsing_sessions;
            generation = generation.wrapping_add(1);
            selected_id = None;
            detail_needed = !browsing_sessions && current.is_some();
        }
        if current.map(|job| job.id.as_str()) != selected_id.as_deref() {
            generation = generation.wrapping_add(1);
            selected_id = current.map(|job| job.id.clone());
            detail_needed = current.is_some();
        }
        let instant = Instant::now();
        if !scan_pending && instant >= next_scan {
            requests.send(Request::Scan)?;
            next_scan = instant + REFRESH_INTERVAL;
            scan_pending = true;
        }
        if !browsing_sessions && detail_needed && !detail_pending {
            if let Some(job) = app.current() {
                requests.send(Request::Detail {
                    generation,
                    job: Box::new(job.clone()),
                })?;
                detail_pending = true;
            }
            detail_needed = false;
        }

        let now = OffsetDateTime::now_utc().unix_timestamp();
        if now != app.now {
            app.now = now;
            redraw |= app.browsing_sessions()
                || app.visible.iter().any(|&index| app.jobs[index].active());
        }
        // Rewrapping long output at each width is slow, so a fast drag skips to
        // the latest position.
        if redraw && !(app.dragging && event::poll(Duration::ZERO)?) {
            terminal.draw(|frame| ui::draw(frame, &mut app))?;
            redraw = false;
        }
        if event::poll(INPUT_WAIT)? {
            let event = event::read()?;
            let clicked = matches!(event, Event::Mouse(_));
            let action = match event {
                Event::Key(key) => app.handle_key(key),
                Event::Mouse(mouse) if mouse_enabled => app.handle_mouse(mouse),
                Event::Paste(value) => app.handle_paste(&value),
                Event::Resize(_, _) => Action::Redraw,
                _ => Action::None,
            };
            match action {
                Action::Quit => {
                    if clicked {
                        await_release()?;
                    }
                    break;
                }
                Action::Refresh => next_scan = Instant::now(),
                Action::Redraw => redraw = true,
                Action::None => (),
            }
        }
    }
    Ok(())
}

fn run_snapshot(options: Options, mut reader: Inventory) -> Result<(), Box<dyn Error>> {
    let mut app = App {
        active_only: options.active_only,
        ..App::default()
    };
    let (jobs, warnings, _catalog) = reader.scan(false);
    app.update_inventory(jobs, warnings);
    for warning in &app.warnings {
        eprintln!("cospan-tui: {warning}");
    }
    if let Some(selector) = options.session {
        app.apply_session_selector(&selector)?;
    }
    let mut output = BufWriter::new(io::stdout().lock());
    match write_snapshot(&mut output, &app).and_then(|()| output.flush()) {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result.map_err(Into::into),
    }
}

fn write_snapshot(output: &mut impl Write, app: &App) -> io::Result<()> {
    writeln!(
        output,
        "job_id\tstatus\tactive\ttarget\tmodel\tsession_id\tsession_title\tstarted\tfinished\tphase\ttask\tparent_id\tcwd\tcaller_host"
    )?;
    for &index in &app.visible {
        let job = &app.jobs[index];
        let started = job.started.to_string();
        let finished = job
            .finished
            .map(|stamp| stamp.to_string())
            .unwrap_or_default();
        let fields = [
            job.id.as_str(),
            &job.status,
            if job.active() { "true" } else { "false" },
            &job.target,
            &job.model,
            &job.session,
            &job.session_title,
            &started,
            &finished,
            &job.phase,
            &job.task,
            &job.parent,
            &job.cwd,
            &job.caller_host,
        ];
        for (column, field) in fields.iter().enumerate() {
            if column > 0 {
                output.write_all(b"\t")?;
            }
            write_field(output, field)?;
        }
        output.write_all(b"\n")?;
    }
    Ok(())
}

fn write_field(output: &mut impl Write, field: &str) -> io::Result<()> {
    let mut start = 0;
    for (position, ch) in field.char_indices() {
        let escaped = match ch {
            '\\' => b"\\\\".as_slice(),
            '\t' => b"\\t",
            '\n' => b"\\n",
            '\r' => b"\\r",
            _ if ch.is_control() => {
                output.write_all(&field.as_bytes()[start..position])?;
                write!(output, "\\u{{{:x}}}", ch as u32)?;
                start = position + ch.len_utf8();
                continue;
            }
            _ => continue,
        };
        output.write_all(&field.as_bytes()[start..position])?;
        output.write_all(escaped)?;
        start = position + ch.len_utf8();
    }
    output.write_all(&field.as_bytes()[start..])
}

fn main() -> ExitCode {
    let mut options = match Options::parse(env::args_os().skip(1)) {
        Ok(Command::Run(options)) => options,
        Ok(Command::Help) => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Ok(Command::Version) => {
            println!("cospan-tui {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("cospan-tui: {error}\nRun cospan-tui --help for usage.");
            return ExitCode::from(2);
        }
    };
    let result = options.reader().map_err(Into::into).and_then(|reader| {
        if options.once || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            run_snapshot(options, reader)
        } else {
            run_interactive(options, reader)
        }
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cospan-tui: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Command, String> {
        Options::parse(args.iter().map(OsString::from))
    }

    #[test]
    fn cli_parses_options_and_aliases() {
        let Command::Run(options) = parse(&[
            "--once",
            "--active",
            "--session=Café",
            "--cospan-home",
            "/some job data",
            "--codex-home=/some codex data",
            "--no-session-lookup",
            "--no-mouse",
            "--no-auto-update",
        ])
        .unwrap() else {
            panic!("expected run options");
        };
        assert!(options.once && options.active_only && options.no_session_lookup);
        assert!(options.no_mouse && options.no_auto_update);
        assert_eq!(options.session.as_deref(), Some("Café"));
        assert_eq!(options.cospan_home, Some(PathBuf::from("/some job data")));
        assert_eq!(options.codex_home, Some(PathBuf::from("/some codex data")));
        assert!(matches!(parse(&["--help"]), Ok(Command::Help)));
        assert_eq!(
            parse(&["--session", "--active"]).unwrap_err(),
            "--session requires a value"
        );
    }

    #[test]
    fn startup_modes_choose_sessions_only_for_unfiltered_interactive_run() {
        let Command::Run(defaults) = parse(&[]).unwrap() else {
            panic!("expected run options");
        };
        assert!(starts_on_sessions(&defaults, true));
        assert!(!starts_on_sessions(&defaults, false));

        for args in [
            vec!["--active"],
            vec!["--all-jobs"],
            vec!["--jobs"],
            vec!["--session", "planning"],
            vec!["--once"],
        ] {
            let Command::Run(options) = parse(&args).unwrap() else {
                panic!("expected run options");
            };
            assert!(!starts_on_sessions(&options, true), "{args:?}");
        }
    }

    #[test]
    fn mouse_reporting_is_optional_and_switched_off_after_use() {
        let entered = |mouse| {
            let mut output = Vec::new();
            enter_screen(&mut output, mouse).unwrap();
            String::from_utf8(output).unwrap()
        };
        assert!(entered(true).contains(ENABLE_MOUSE));
        for mode in ["?1000h", "?1002h", "?1006h"] {
            assert!(entered(true).contains(mode), "missing {mode}");
        }
        // Moving the pointer without a button held must cost nothing.
        assert!(!entered(true).contains("?1003h"));

        let left = |mouse| {
            let mut output = Vec::new();
            leave_screen(&mut output, mouse).unwrap();
            String::from_utf8(output).unwrap()
        };
        for mode in ["?1000l", "?1002l", "?1006l", "?2004l", "?25h", "?1049l"] {
            assert!(left(true).contains(mode), "missing {mode}");
        }
        // Without mouse support, the terminal's own mouse modes are untouched.
        for output in [entered(false), left(false)] {
            assert!(!output.contains("?100") && !output.contains("?1015"));
        }
    }

    #[test]
    fn tsv_keeps_full_ids_and_escapes_embedded_controls() {
        let mut app = App::default();
        app.update_inventory(
            vec![Job {
                id: "job-1234567890".into(),
                status: "running".into(),
                session: "session-1234567890".into(),
                phase: "step 2/3".into(),
                task: "Café\tcheck\nrouter\\state\u{1b}".into(),
                ..Job::default()
            }],
            vec![],
        );
        let mut output = Vec::new();
        write_snapshot(&mut output, &app).unwrap();
        let output = String::from_utf8(output).unwrap();
        let lines: Vec<_> = output.lines().collect();
        assert_eq!(lines.len(), 2);
        let fields: Vec<_> = lines[1].split('\t').collect();
        assert_eq!(fields.len(), lines[0].split('\t').count());
        assert_eq!(fields[0], "job-1234567890");
        assert_eq!(fields[2], "true");
        assert_eq!(fields[5], "session-1234567890");
        assert_eq!(fields[9], "step 2/3");
        assert_eq!(fields[10], "Café\\tcheck\\nrouter\\\\state\\u{1b}");
    }
}
