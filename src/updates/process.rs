use std::io::{self, Read, Seek};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use super::Control;

pub const MAX_OUTPUT: u64 = 512 * 1024;
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const UPDATE_TIMEOUT: Duration = Duration::from_secs(120);
const CHILD_WAIT: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tool {
    Npm,
    Codex,
    Curl,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Codex => "codex",
            Self::Curl => "curl",
        }
    }
}

#[derive(Debug)]
pub enum CommandError {
    Missing,
    Failed(String),
}

pub trait Runner {
    fn output(&self, tool: Tool, args: &[&str], update: bool) -> Result<Vec<u8>, CommandError>;
}

pub struct Processes<'a> {
    control: &'a Control,
    codex_home: Option<PathBuf>,
}

impl<'a> Processes<'a> {
    pub fn new(control: &'a Control, codex_home: Option<PathBuf>) -> Self {
        Self {
            control,
            codex_home,
        }
    }
}

impl Runner for Processes<'_> {
    fn output(&self, tool: Tool, args: &[&str], update: bool) -> Result<Vec<u8>, CommandError> {
        if self.control.stopped() {
            return Err(CommandError::Failed("stopped".into()));
        }
        let _install = if update {
            Some(
                self.control
                    .start_install()
                    .ok_or_else(|| CommandError::Failed("stopped".into()))?,
            )
        } else {
            None
        };
        let mut command = Command::new(tool.name());
        command.args(args);
        if tool == Tool::Codex {
            if let Some(home) = &self.codex_home {
                command.env("CODEX_HOME", home);
            }
            command.env("GIT_TERMINAL_PROMPT", "0");
        }
        run(command, self.control, update)
    }
}

fn run(mut command: Command, control: &Control, update: bool) -> Result<Vec<u8>, CommandError> {
    let mut output = tempfile::tempfile().map_err(failed)?;
    command
        .stdin(Stdio::null())
        .stdout(output.try_clone().map_err(failed)?)
        .stderr(Stdio::null());
    #[cfg(unix)]
    command.process_group(0);
    let child = command.spawn().map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => CommandError::Missing,
        _ => failed(error),
    })?;
    let mut child = RunningChild(Some(child));
    let deadline = Instant::now()
        + if update {
            UPDATE_TIMEOUT
        } else {
            CHECK_TIMEOUT
        };
    loop {
        if output.metadata().map_err(failed)?.len() > MAX_OUTPUT {
            return Err(CommandError::Failed("output exceeded 512 KiB".into()));
        }
        if let Some(status) = child.0.as_mut().unwrap().try_wait().map_err(failed)? {
            child.0 = None;
            if !status.success() {
                return Err(failed(status));
            }
            output.rewind().map_err(failed)?;
            let mut data = Vec::new();
            output
                .take(MAX_OUTPUT + 1)
                .read_to_end(&mut data)
                .map_err(failed)?;
            if data.len() as u64 > MAX_OUTPUT {
                return Err(CommandError::Failed("output exceeded 512 KiB".into()));
            }
            return Ok(data);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(CommandError::Failed("timed out".into()));
        }
        let wait = remaining.min(CHILD_WAIT);
        if update {
            thread::sleep(wait);
        } else if !control.pause(wait) {
            return Err(CommandError::Failed("stopped".into()));
        }
    }
}

fn failed(error: impl std::fmt::Display) -> CommandError {
    CommandError::Failed(error.to_string())
}

struct RunningChild(Option<Child>);

impl Drop for RunningChild {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            #[cfg(unix)]
            // The child is the leader of a dedicated group whose ID is still ours.
            unsafe {
                libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
