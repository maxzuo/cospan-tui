use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

mod events;

const STATE_LIMIT: usize = 32 * 1024 * 1024;
const SPEC_LIMIT: usize = 2 * 1024 * 1024;
const PROGRESS_LIMIT: usize = 64 * 1024;
const RESULT_LIMIT: usize = 128 * 1024;
const STATUS_LIMIT: usize = 64 * 1024;
const MAX_WARNINGS: usize = 20;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Job {
    pub id: String,
    pub target: String,
    pub model: String,
    pub status: String,
    pub cwd: String,
    pub session: String,
    pub session_title: String,
    pub caller_host: String,
    pub started: i64,
    pub finished: Option<i64>,
    pub phase: String,
    pub task: String,
    pub parent: String,
    pub dir: PathBuf,
}

impl Job {
    pub fn active(&self) -> bool {
        matches!(
            self.status.as_str(),
            "queued" | "pending" | "starting" | "running" | "canceling" | "cancelling"
        )
    }

    fn artifact(&self, extension: &str) -> PathBuf {
        self.dir.join(format!("{}{extension}", self.id))
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Detail {
    pub activity: String,
    pub result: String,
    pub prompt: String,
    pub files: Vec<String>,
}

pub struct Store {
    home: PathBuf,
    trajectories: HashMap<PathBuf, Trajectory>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Version {
    modified: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl From<&Metadata> for Version {
    fn from(meta: &Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            modified: meta.modified().ok(),
            len: meta.len(),
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        }
    }
}

#[derive(Default)]
struct Trajectory {
    version: Option<Version>,
    jobs: Vec<IndexedJob>,
    warning: Option<String>,
}

struct IndexedJob {
    job: Job,
    started_at: Option<OffsetDateTime>,
    spec: Snapshot<Spec>,
    progress: Snapshot<String>,
    events: Snapshot<String>,
    final_status: Snapshot<FinalStatus>,
}

struct Snapshot<T> {
    version: Option<Version>,
    value: T,
}

impl<T: Default> Default for Snapshot<T> {
    fn default() -> Self {
        Self {
            version: None,
            value: T::default(),
        }
    }
}

impl<T: Default> Snapshot<T> {
    fn refresh(&mut self, path: &Path, project: impl FnOnce(&Path) -> T) {
        self.refresh_version(path, artifact_version(path), project);
    }

    fn refresh_version(
        &mut self,
        path: &Path,
        version: Option<Version>,
        project: impl FnOnce(&Path) -> T,
    ) {
        if version != self.version {
            self.version = version;
            self.value = if version.is_some() {
                project(path)
            } else {
                T::default()
            };
        }
    }
}

#[derive(Default)]
struct Spec {
    session: String,
    caller_host: String,
    parent: String,
    model: String,
    task: String,
}

#[derive(Default)]
struct FinalStatus {
    status: String,
    finished: Option<OffsetDateTime>,
}

impl Store {
    pub fn new(home: PathBuf) -> Self {
        Self {
            home,
            trajectories: HashMap::new(),
        }
    }

    pub fn scan(&mut self) -> (Vec<Job>, Vec<String>) {
        let mut warnings = Vec::new();
        let base = self.home.join("trajectories");
        match fs::read_dir(&base) {
            Ok(entries) => {
                let mut seen = HashSet::new();
                let mut incomplete = false;
                for entry in entries {
                    let Ok(entry) = entry else {
                        incomplete = true;
                        continue;
                    };
                    match entry.file_type() {
                        Ok(kind) if kind.is_dir() => {
                            let path = entry.path();
                            self.trajectories
                                .entry(path.clone())
                                .or_default()
                                .refresh(&path);
                            seen.insert(path);
                        }
                        Err(error) if error.kind() != io::ErrorKind::NotFound => incomplete = true,
                        _ => {}
                    }
                }
                if incomplete {
                    warnings.push("Could not read every Cospan trajectory directory".to_owned());
                } else {
                    self.trajectories.retain(|path, _| seen.contains(path));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.trajectories.clear(),
            Err(error) => warnings.push(format!("Cannot read Cospan trajectories ({error})")),
        }

        let mut jobs = Vec::new();
        for trajectory in self.trajectories.values_mut() {
            warnings.extend(trajectory.warning.iter().cloned());
            jobs.extend(trajectory.jobs.iter_mut().map(IndexedJob::project));
        }
        jobs.sort_unstable_by(|a, b| {
            b.started
                .cmp(&a.started)
                .then_with(|| a.id.cmp(&b.id))
                .then_with(|| a.dir.cmp(&b.dir))
        });
        let mut ids = HashSet::new();
        jobs.retain(|job| ids.insert(job.id.clone()));
        warnings.sort_unstable();
        if warnings.len() > MAX_WARNINGS {
            let omitted = warnings.len() - MAX_WARNINGS;
            warnings.truncate(MAX_WARNINGS);
            warnings.push(format!("{omitted} additional trajectory warnings"));
        }
        (jobs, warnings)
    }
}

impl Trajectory {
    fn refresh(&mut self, path: &Path) {
        let file = path.join("state.json");
        let meta = match fs::symlink_metadata(&file) {
            Ok(meta) if meta.is_file() => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                *self = Self::default();
                return;
            }
            _ => {
                self.version = None;
                self.warn(path, "state.json is inaccessible");
                return;
            }
        };
        let version = Version::from(&meta);
        if self.version == Some(version) {
            return;
        }
        let state = match read_json(&file, STATE_LIMIT) {
            Ok(state) => state,
            Err(error) => {
                self.version = Some(version);
                self.warn(path, &format!("could not read state.json ({error})"));
                return;
            }
        };
        let Some(records) = state["jobs"].as_array() else {
            self.version = Some(version);
            self.warn(path, "state.json has no jobs array");
            return;
        };

        let mut previous: HashMap<_, _> = std::mem::take(&mut self.jobs)
            .into_iter()
            .map(|indexed| (indexed.job.id.clone(), indexed))
            .collect();
        let dir = path.join("jobs");
        let mut rejected = 0;
        self.jobs = records
            .iter()
            .filter_map(|record| {
                let Some((job, started_at)) = job_record(record, &dir) else {
                    rejected += 1;
                    return None;
                };
                let old = previous.remove(&job.id);
                let mut indexed = match old {
                    // A continued flow reuses its ID and artifact names. Drop live caches for the old run.
                    Some(mut old) if started_at == old.started_at => {
                        old.job = job;
                        old
                    }
                    _ => IndexedJob {
                        job,
                        started_at,
                        spec: Snapshot::default(),
                        progress: Snapshot::default(),
                        events: Snapshot::default(),
                        final_status: Snapshot::default(),
                    },
                };
                indexed.refresh_spec();
                Some(indexed)
            })
            .collect();
        self.version = Some(version);
        self.warning = None;
        if rejected != 0 {
            self.warn(path, &format!("skipped {rejected} malformed job records"));
        }
    }

    fn warn(&mut self, trajectory: &Path, message: &str) {
        let name = trajectory.file_name().unwrap_or_default().to_string_lossy();
        self.warning = Some(format!("{}: {message}", line(&name, 160)));
    }
}

impl IndexedJob {
    fn refresh_spec(&mut self) {
        self.spec.refresh(&self.job.artifact(".spec.json"), |path| {
            read_json(path, SPEC_LIMIT)
                .map(|spec| Spec {
                    session: field(&spec, "caller_session_id", 160),
                    caller_host: field(&spec, "caller_host", 120),
                    parent: parent(&spec, &self.job.id),
                    model: first_field(&spec, &["model", "flow_name"], 120),
                    task: line(strip_prompt(value_text(&spec, "prompt")), 180),
                })
                .unwrap_or_default()
        });
    }

    fn project(&mut self) -> Job {
        if self.job.active() && self.spec.version.is_none() {
            self.refresh_spec();
        }
        let mut job = self.job.clone();
        if job.session.is_empty() {
            job.session.clone_from(&self.spec.value.session);
        }
        if job.caller_host.is_empty() {
            job.caller_host.clone_from(&self.spec.value.caller_host);
        }
        if job.parent.is_empty() {
            job.parent.clone_from(&self.spec.value.parent);
        }
        if job.model.is_empty() {
            job.model.clone_from(&self.spec.value.model);
        }
        if job.task.is_empty() {
            job.task.clone_from(&self.spec.value.task);
        }
        if self.job.active() {
            self.refresh_live(&mut job);
        }
        job
    }

    fn refresh_live(&mut self, job: &mut Job) {
        self.final_status
            .refresh(&job.artifact(".result.md.status.json"), |path| {
                read_json(path, STATUS_LIMIT)
                    .map(|value| FinalStatus {
                        status: field(&value, "status", 24),
                        finished: date(&value["finished_at"]),
                    })
                    .unwrap_or_default()
            });
        let final_status = &self.final_status.value;
        // Cospan commits this sidecar before updating state. It proves completion even on a
        // different host. A PID and worker birth ticks, by themselves, cannot prove a worker died.
        if matches!(
            final_status.status.as_str(),
            "done" | "error" | "canceled" | "attention"
        ) && let (Some(started), Some(finished)) = (self.started_at, final_status.finished)
            && finished >= started
        {
            job.status.clone_from(&final_status.status);
            job.finished = Some(finished.unix_timestamp());
            job.phase.clear();
            return;
        }
        self.progress
            .refresh(&job.artifact(".progress.json"), |path| {
                read_json(path, PROGRESS_LIMIT)
                    .map(|value| field(&value, "phase", 48))
                    .unwrap_or_default()
            });
        let progress_time = self.progress.version.and_then(|version| version.modified);
        let event_path = job.artifact(".events.jsonl");
        let event_version = artifact_version(&event_path);
        let event_time = event_version.and_then(|version| version.modified);
        let progress_phase = self.progress.value.as_str();
        let phase = if matches!(progress_phase, "" | "starting") || event_time > progress_time {
            self.events
                .refresh_version(&event_path, event_version, |path| {
                    events::read_events(path).phase
                });
            if self.events.value.is_empty() {
                progress_phase
            } else {
                self.events.value.as_str()
            }
        } else {
            progress_phase
        };
        if !phase.is_empty() {
            job.phase = phase.to_owned();
        }
    }
}

pub fn detail(job: &Job) -> Detail {
    if !valid_id(&job.id) {
        return Detail::default();
    }
    let prompt = read_json(&job.artifact(".spec.json"), SPEC_LIMIT)
        .map(|value| clean_text(strip_prompt(value_text(&value, "prompt")), RESULT_LIMIT))
        .unwrap_or_default();
    let (mut result, delta_files) = read_result(&job.artifact(".result.md"));
    let progress = read_json(&job.artifact(".progress.json"), PROGRESS_LIMIT).unwrap_or_default();
    let events = events::read_events(&job.artifact(".events.jsonl"));
    let (activity, mut files, reply) = events.into_detail(&progress);
    for file in delta_files {
        events::add_file(&mut files, &file);
    }
    if result.is_empty() {
        result = reply;
    }
    Detail {
        activity,
        result,
        prompt,
        files,
    }
}

fn job_record(value: &Value, dir: &Path) -> Option<(Job, Option<OffsetDateTime>)> {
    let id = value_text(value, "id");
    if !valid_id(id) {
        return None;
    }
    let started = date(&value["started_at"]).or_else(|| date(&value["created_at"]));
    Some((
        Job {
            id: id.to_owned(),
            target: field(value, "target", 60),
            model: first_field(value, &["model", "flow_name"], 120),
            status: field(value, "status", 24),
            cwd: ["cwd", "workspace_root"]
                .into_iter()
                .map(|key| clean_text(value_text(value, key), 4096))
                .find(|path| !path.is_empty())
                .unwrap_or_default(),
            session: field(value, "caller_session_id", 160),
            caller_host: field(value, "caller_host", 120),
            started: started
                .map(OffsetDateTime::unix_timestamp)
                .unwrap_or_default(),
            finished: date(&value["finished_at"]).map(OffsetDateTime::unix_timestamp),
            phase: field(value, "phase", 48),
            task: line(
                strip_prompt(
                    ["task", "prompt_preview", "prompt"]
                        .into_iter()
                        .map(|key| value_text(value, key))
                        .find(|value| !value.is_empty())
                        .unwrap_or_default(),
                ),
                180,
            ),
            parent: parent(value, id),
            dir: dir.to_owned(),
            ..Job::default()
        },
        started,
    ))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 180
        && !matches!(id, "." | "..")
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

fn parent(value: &Value, id: &str) -> String {
    ["parent_job_id", "flow_id"]
        .into_iter()
        .map(|key| value_text(value, key))
        .find(|candidate| *candidate != id && valid_id(candidate))
        .unwrap_or_default()
        .to_owned()
}

fn date(value: &Value) -> Option<OffsetDateTime> {
    if let Some(number) = value.as_i64() {
        let seconds = if number.unsigned_abs() >= 100_000_000_000 {
            number.div_euclid(1000)
        } else {
            number
        };
        return OffsetDateTime::from_unix_timestamp(seconds).ok();
    }
    OffsetDateTime::parse(value.as_str()?, &Rfc3339).ok()
}

fn value_text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn field(value: &Value, key: &str, limit: usize) -> String {
    line(value_text(value, key), limit)
}

fn first_field(value: &Value, keys: &[&str], limit: usize) -> String {
    keys.iter()
        .map(|key| field(value, key, limit))
        .find(|field| !field.is_empty())
        .unwrap_or_default()
}

fn strip_prompt(text: &str) -> &str {
    let text = text.trim();
    if text.starts_with("[cospan delegation context]") {
        for separator in ["\n[Task]\n", "\r\n[Task]\r\n"] {
            if let Some((_, task)) = text.split_once(separator) {
                return task.trim();
            }
        }
    }
    if text.starts_with("[cospan follow-up |")
        && let Some((context, task)) = text.split_once('\n')
        && context.trim_end().ends_with(']')
    {
        return task.trim();
    }
    if text.starts_with("[cospan-flow orchestrate]")
        && let Some((_, task)) = text.split_once("\n## Stage Task\n")
    {
        return task.trim();
    }
    if text.starts_with("[Refine Evaluation")
        && let Some((_, task)) = text.split_once("\n## Task\n")
    {
        return task.split("\n\n## ").next().unwrap_or_default().trim();
    }
    if text.starts_with("You are synthesizing ")
        && let Some((_, task)) = text.split_once("\n## Original Prompt\n")
        && let Some((task, _)) = task.split_once("\n\n## Blind Proposals")
    {
        return task.trim();
    }
    text
}

fn read_result(path: &Path) -> (String, Vec<String>) {
    let Ok(bytes) = read_head(path, RESULT_LIMIT + 1) else {
        return (String::new(), Vec::new());
    };
    let truncated = bytes.len() > RESULT_LIMIT;
    let raw = String::from_utf8_lossy(&bytes[..bytes.len().min(RESULT_LIMIT)]);
    let mut files = Vec::new();
    let mut body = raw.as_ref();
    if let Some((base, diagnostics)) = body.split_once("\n\n---\n[cospan workspace delta]") {
        collect_delta_files(diagnostics, &mut files);
        body = base;
    }
    if let Some((base, _)) = body.split_once("\n\n---\n[cospan warning]") {
        if let Some((_, warnings)) = body.split_once("\n\n---\n[cospan warning]") {
            collect_delta_files(warnings, &mut files);
        }
        body = base;
    }
    if let Some((heading, message)) = body.split_once('\n')
        && matches!(heading, "Job failed:" | "Job needs attention:")
    {
        // Failure results append a machine-readable diagnostic packet with raw previews.
        let message = message.lines().next().unwrap_or_default().trim();
        let heading = heading.trim_end_matches(':');
        let message = if message.contains(['{', '}']) {
            ""
        } else {
            message
        };
        let message = line(&events::public_text(message, 280), 240);
        let result = if message.is_empty() {
            heading.to_owned()
        } else {
            format!("{heading}\n\n{message}")
        };
        return (result, files);
    }
    let mut result = events::public_text(body, RESULT_LIMIT);
    if truncated && body.len() >= RESULT_LIMIT {
        result.push_str("\n\n[Result truncated]");
    }
    (result, files)
}

fn collect_delta_files(delta: &str, files: &mut Vec<String>) {
    for entry in delta.lines().take(100).map(str::trim) {
        let entry = entry.strip_prefix("- ").unwrap_or(entry).trim_start();
        if let Some((status, path)) = entry.split_once(' ')
            && matches!(
                status,
                "M" | "A" | "D" | "R" | "C" | "??" | "MM" | "AM" | "reverted/cleaned"
            )
        {
            events::add_file(
                files,
                path.rsplit_once(" -> ").map_or(path, |(_, name)| name),
            );
        }
    }
}

fn artifact_version(path: &Path) -> Option<Version> {
    fs::symlink_metadata(path)
        .ok()
        .filter(Metadata::is_file)
        .map(|metadata| Version::from(&metadata))
}

fn open_artifact(path: &Path) -> io::Result<(File, u64)> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    Ok((file, metadata.len()))
}

fn read_head(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let (file, len) = open_artifact(path)?;
    let mut bytes = Vec::with_capacity((len as usize).min(limit));
    file.take(limit as u64).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn read_json(path: &Path, limit: usize) -> io::Result<Value> {
    let bytes = read_head(path, limit + 1)?;
    if bytes.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds size limit",
        ));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::from)
}

fn line(text: &str, limit: usize) -> String {
    let clean = clean_text(text, limit.saturating_mul(4));
    let mut output = String::new();
    for word in clean.split_whitespace() {
        if !output.is_empty() {
            output.push(' ');
        }
        output.push_str(word);
        if output.len() > limit {
            output.truncate(output.floor_char_boundary(limit.saturating_sub(3)));
            output.push('…');
            break;
        }
    }
    output
}

fn clean_text(text: &str, limit: usize) -> String {
    enum Escape {
        None,
        Start,
        Intermediate,
        Csi,
        String,
        StringTerminator,
    }
    let mut output = String::new();
    let mut state = Escape::None;
    for ch in text.chars() {
        state = match state {
            Escape::None => match ch {
                '\x1b' => Escape::Start,
                '\u{009b}' => Escape::Csi,
                '\u{0090}' | '\u{0098}' | '\u{009d}' | '\u{009e}' | '\u{009f}' => Escape::String,
                '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}' => Escape::None,
                '\t' if output.len() < limit => {
                    output.push(' ');
                    Escape::None
                }
                ch if !ch.is_control() || ch == '\n' => {
                    if output.len() + ch.len_utf8() > limit {
                        break;
                    }
                    output.push(ch);
                    Escape::None
                }
                _ => Escape::None,
            },
            Escape::Start => match ch {
                '[' => Escape::Csi,
                ']' | 'P' | 'X' | '^' | '_' => Escape::String,
                ' '..='/' => Escape::Intermediate,
                '\x1b' => Escape::Start,
                _ => Escape::None,
            },
            Escape::Intermediate if (' '..='/').contains(&ch) => Escape::Intermediate,
            Escape::Intermediate => Escape::None,
            Escape::Csi if ch == '\x1b' => Escape::Start,
            Escape::Csi if ('@'..='~').contains(&ch) => Escape::None,
            Escape::Csi => Escape::Csi,
            Escape::String | Escape::StringTerminator if matches!(ch, '\x07' | '\u{009c}') => {
                Escape::None
            }
            Escape::StringTerminator if ch == '\\' => Escape::None,
            Escape::String | Escape::StringTerminator if ch == '\x1b' => Escape::StringTerminator,
            Escape::String | Escape::StringTerminator => Escape::String,
        };
    }
    output.trim().to_owned()
}

#[cfg(test)]
mod tests;
