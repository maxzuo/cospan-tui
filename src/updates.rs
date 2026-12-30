//! Keep package management off the dashboard's inventory and input threads.

mod channels;
mod process;
#[cfg(test)]
mod tests;

use std::env;
use std::fs::{self, File, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use channels::{Channels, Check};
use process::{Processes, Runner};

const START_DELAY: Duration = Duration::from_secs(3);
const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Channel {
    Npm,
    Codex,
}

impl Channel {
    pub const ALL: [Self; 2] = [Self::Npm, Self::Codex];

    pub fn label(self) -> &'static str {
        match self {
            Self::Npm => "npm cospan",
            Self::Codex => "Codex plugin",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Status {
    Pending,
    Checking,
    Current(String),
    Available(String),
    Updating(String),
    Updated(String),
    Skipped(&'static str),
    Failed(String),
    Cached(String),
}

impl Status {
    pub fn description(&self) -> String {
        match self {
            Self::Pending => "check scheduled".into(),
            Self::Checking => "checking…".into(),
            Self::Current(version) => format!("{version} up to date"),
            Self::Available(version) => format!("{version} available · waiting for idle"),
            Self::Updating(version) => format!("updating to {version}…"),
            Self::Updated(version) => format!("updated to {version}"),
            Self::Skipped(reason) => (*reason).into(),
            Self::Failed(reason) | Self::Cached(reason) => reason.clone(),
        }
    }

    pub fn summary(&self) -> Option<&str> {
        match self {
            Self::Checking => Some("checking…"),
            Self::Available(_) => Some("update queued"),
            Self::Updating(_) => Some("updating…"),
            Self::Updated(version) => Some(version),
            Self::Failed(_) => Some("update error"),
            _ => None,
        }
    }
}

pub struct Worker {
    reports: mpsc::Receiver<(Channel, Status)>,
    control: Arc<Control>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub fn start(cache: PathBuf, codex_home: Option<PathBuf>) -> io::Result<Self> {
        let (send, reports) = mpsc::channel();
        let control = Arc::new(Control::new());
        let state = Arc::clone(&control);
        let thread = thread::Builder::new()
            .name("cospan-tui-updates".into())
            .spawn(move || run(&cache, codex_home, &state, &send))?;
        Ok(Self {
            reports,
            control,
            thread: Some(thread),
        })
    }

    pub fn reports(&self) -> impl Iterator<Item = (Channel, Status)> + '_ {
        self.reports.try_iter()
    }

    pub fn jobs_active(&self, active: bool) {
        let mut state = self.control.state.lock().unwrap();
        if state.busy != active {
            state.busy = active;
            self.control.changed.notify_all();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let mut state = self.control.state.lock().unwrap();
        state.stopped = true;
        if state.installing {
            eprintln!("cospan-tui: finishing the current update before exiting");
        }
        drop(state);
        self.control.changed.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Control {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    busy: bool,
    stopped: bool,
    installing: bool,
}

impl Control {
    fn new() -> Self {
        Self {
            state: Mutex::new(State {
                busy: true,
                stopped: false,
                installing: false,
            }),
            changed: Condvar::new(),
        }
    }

    fn stopped(&self) -> bool {
        self.state.lock().unwrap().stopped
    }

    /// Returns false when the dashboard shuts down.
    fn pause(&self, duration: Duration) -> bool {
        let state = self.state.lock().unwrap();
        let (state, _) = self
            .changed
            .wait_timeout_while(state, duration, |state| !state.stopped)
            .unwrap();
        !state.stopped
    }

    fn wait_until_idle(&self) -> bool {
        let state = self.state.lock().unwrap();
        let state = self
            .changed
            .wait_while(state, |state| state.busy && !state.stopped)
            .unwrap();
        !state.stopped
    }

    fn start_install(&self) -> Option<InstallGuard<'_>> {
        let state = self.state.lock().unwrap();
        let mut state = self
            .changed
            .wait_while(state, |state| state.busy && !state.stopped)
            .unwrap();
        if state.stopped {
            return None;
        }
        state.installing = true;
        Some(InstallGuard(self))
    }
}

struct InstallGuard<'a>(&'a Control);

impl Drop for InstallGuard<'_> {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().installing = false;
    }
}

fn run(
    cache: &Path,
    codex_home: Option<PathBuf>,
    control: &Control,
    send: &mpsc::Sender<(Channel, Status)>,
) {
    let scope = update_scope(codex_home.as_deref());
    let channels = Channels::new(Processes::new(control, codex_home.clone()), codex_home);
    let mut delay = START_DELAY;
    while control.pause(delay) {
        delay = CHECK_INTERVAL;
        let mut lock = match lock_cache(cache) {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                for channel in Channel::ALL {
                    let _ = send.send((channel, Status::Skipped("another TUI is checking")));
                }
                continue;
            }
            Err(_) => {
                for channel in Channel::ALL {
                    let _ = send.send((channel, Status::Failed("cannot lock update cache".into())));
                }
                continue;
            }
        };
        match recent_results(&mut lock, scope) {
            Ok(Some((remaining, results))) => {
                for (channel, result) in Channel::ALL.into_iter().zip(results) {
                    let _ = send.send((channel, Status::Cached(result)));
                }
                delay = remaining;
                continue;
            }
            Ok(_) => {}
            Err(_) => {
                for channel in Channel::ALL {
                    let _ = send.send((channel, Status::Failed("cannot read update cache".into())));
                }
                continue;
            }
        }
        let results = check_and_apply(&channels, control, send);
        if control.stopped() {
            break;
        }
        let _ = save_results(&mut lock, scope, results);
    }
}

fn check_and_apply(
    channels: &Channels<impl Runner>,
    control: &Control,
    send: &mpsc::Sender<(Channel, Status)>,
) -> [Status; 2] {
    let mut results = [Status::Pending, Status::Pending];
    let mut report = |channel: Channel, status: Status| {
        results[channel as usize] = status.clone();
        let _ = send.send((channel, status));
    };
    let mut candidates = Vec::new();
    for channel in Channel::ALL {
        if control.stopped() {
            return results;
        }
        report(channel, Status::Checking);
        let status = match channels.check(channel) {
            Ok(Check::Update(candidate)) => {
                let status = Status::Available(candidate.version().into());
                candidates.push((channel, candidate));
                status
            }
            Ok(Check::Complete(status)) => status,
            Err(error) => Status::Failed(error),
        };
        report(channel, status);
    }
    for (channel, candidate) in candidates {
        if !control.wait_until_idle() {
            return results;
        }
        report(channel, Status::Updating(candidate.version().into()));
        let status = channels.apply(candidate).unwrap_or_else(Status::Failed);
        report(channel, status);
    }
    results
}

fn lock_cache(cache: &Path) -> io::Result<Option<File>> {
    fs::create_dir_all(cache)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(cache.join("update-check"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

fn seconds_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn update_scope(codex_home: Option<&Path>) -> u64 {
    let mut scope = DefaultHasher::new();
    codex_home.hash(&mut scope);
    for key in ["PATH", "NPM_CONFIG_PREFIX", "npm_config_prefix"] {
        env::var_os(key).hash(&mut scope);
    }
    scope.finish()
}

fn recent_results(cache: &mut File, scope: u64) -> io::Result<Option<(Duration, [String; 2])>> {
    let mut bytes = Vec::new();
    cache.take(4096).read_to_end(&mut bytes)?;
    let Ok(previous) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Ok(None);
    };
    if previous["scope"].as_u64() != Some(scope) {
        return Ok(None);
    }
    let now = seconds_now();
    let age = match previous["time"].as_u64() {
        Some(time) if time <= now => Duration::from_secs(now - time),
        _ => return Ok(None),
    };
    let remaining = CHECK_INTERVAL.saturating_sub(age);
    if remaining.is_zero() {
        return Ok(None);
    }
    match (previous["npm"].as_str(), previous["codex"].as_str()) {
        (Some(npm), Some(codex)) => Ok(Some((remaining, [npm.to_owned(), codex.to_owned()]))),
        _ => Ok(None),
    }
}

fn save_results(cache: &mut File, scope: u64, [npm, codex]: [Status; 2]) -> io::Result<()> {
    let previous = serde_json::json!({
        "scope": scope,
        "time": seconds_now(),
        "npm": npm.description(),
        "codex": codex.description(),
    });
    cache.rewind()?;
    cache.set_len(0)?;
    writeln!(cache, "{previous}")
}
