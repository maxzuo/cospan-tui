use self::jsonl::{Cursor, Version};
use self::receipts::{Receipt, Rollout, timestamp};
use crate::data::Job;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration as StdDuration, Instant, UNIX_EPOCH};
use time::{Date, Duration, OffsetDateTime};

mod jsonl;
mod owner;
mod receipts;
#[cfg(test)]
mod tests;

pub use self::owner::SessionOwner;

// A rollout stays in the directory for its creation date even when resumed.
// Allow an extra future day for rollouts filed in a local timezone ahead of UTC.
const LOOKBACK_DAYS: i64 = 14;
const LIVE_REFRESH: StdDuration = StdDuration::from_secs(3);
const OLD_LIVE_REFRESH: StdDuration = StdDuration::from_secs(60);
const HEADER_LIMIT: u64 = 64 * 1024;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub updated: i64,
    pub live: bool,
    pub owner: Option<SessionOwner>,
}

pub struct Resolver {
    home: PathBuf,
    rollouts: HashMap<PathBuf, Rollout>,
    titles: HashMap<String, Title>,
    title_cursor: Cursor,
    live_cache: HashMap<String, (Instant, bool)>,
    live_names: (Instant, HashSet<String>),
    owners: owner::OwnerCache,
    catalog_rollouts: HashMap<PathBuf, CatalogRollout>,
}

struct Title {
    updated: Option<OffsetDateTime>,
    text: String,
    cwd: String,
}

#[derive(Clone)]
struct CatalogRollout {
    version: Version,
    id: String,
    cwd: String,
    public: bool,
}

#[derive(Clone, Default)]
enum Caller<'a> {
    #[default]
    Unknown,
    Known(&'a str),
    Ambiguous,
}

impl Resolver {
    pub fn new(home: PathBuf) -> Self {
        Self {
            home,
            rollouts: HashMap::new(),
            titles: HashMap::new(),
            title_cursor: Cursor::default(),
            live_cache: HashMap::new(),
            live_names: (Instant::now() - StdDuration::from_secs(60), HashSet::new()),
            owners: owner::OwnerCache::default(),
            catalog_rollouts: HashMap::new(),
        }
    }

    pub fn resolve(&mut self, jobs: &mut [Job]) {
        if jobs.is_empty() {
            return;
        }
        self.refresh_titles();
        self.refresh_rollouts(jobs);

        let mut evidence: HashMap<&str, Vec<(&Rollout, &Receipt)>> = HashMap::new();
        for rollout in self.rollouts.values() {
            for receipt in rollout.receipts() {
                evidence
                    .entry(&receipt.id)
                    .or_default()
                    .push((rollout, receipt));
            }
        }

        let callers = jobs
            .iter()
            .map(|job| {
                if !job.session.trim().is_empty() {
                    return Caller::Known(job.session.as_str());
                }
                let Some(receipts) = evidence.get(job.id.as_str()) else {
                    return Caller::Unknown;
                };
                let mut caller: Option<&Rollout> = None;
                for &(rollout, receipt) in receipts {
                    if !receipt.matches(job) {
                        continue;
                    }
                    if caller.is_some_and(|previous| previous.id() != rollout.id()) {
                        return Caller::Ambiguous;
                    }
                    caller = Some(rollout);
                }
                caller.map_or(Caller::Unknown, |rollout| {
                    let session = rollout
                        .root_id()
                        .filter(|root| self.title(root).is_some())
                        .unwrap_or_else(|| rollout.id());
                    Caller::Known(session)
                })
            })
            .collect();
        let callers = inherit_callers(jobs, callers)
            .into_iter()
            .map(|caller| match caller {
                Caller::Known(id) => {
                    let safe_id = clean(id);
                    let title = self.title(id).unwrap_or(&safe_id).to_owned();
                    (safe_id, title)
                }
                Caller::Unknown | Caller::Ambiguous => (String::new(), String::new()),
            })
            .collect::<Vec<_>>();
        for (job, (session, title)) in jobs.iter_mut().zip(callers) {
            job.session = session;
            job.session_title = title;
        }
    }

    /// Return all indexed public sessions and recent sessions found in rollout headers.
    /// Rollout metadata has an independent cache and never reads conversation history.
    pub fn catalog(&mut self) -> Vec<SessionInfo> {
        self.refresh_titles();
        self.refresh_catalog_rollouts();

        let now = OffsetDateTime::now_utc().unix_timestamp();
        let cutoff = now.saturating_sub(Duration::days(LOOKBACK_DAYS).whole_seconds());
        let mut sessions = HashMap::<String, SessionInfo>::new();
        for (id, title) in &self.titles {
            if !safe_session_id(id) {
                continue;
            }
            let id = clean(id);
            let updated = title.updated.map_or(0, |date| date.unix_timestamp());
            sessions.insert(
                id.clone(),
                SessionInfo {
                    id: id.clone(),
                    title: if title.text.is_empty() {
                        id.clone()
                    } else {
                        title.text.clone()
                    },
                    cwd: title.cwd.clone(),
                    updated,
                    live: false,
                    owner: None,
                },
            );
        }
        for rollout in self.catalog_rollouts.values() {
            if !rollout.public || !safe_session_id(&rollout.id) {
                continue;
            }
            let updated = rollout
                .version
                .modified()
                .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |elapsed| elapsed.as_secs() as i64);
            if updated < cutoff || updated > now.saturating_add(86400) {
                continue;
            }
            let id = clean(&rollout.id);
            sessions
                .entry(id.clone())
                .and_modify(|session| {
                    session.updated = session.updated.max(updated);
                    if session.cwd.is_empty() {
                        session.cwd = rollout.cwd.clone();
                    }
                })
                .or_insert_with(|| SessionInfo {
                    title: self.title(&id).unwrap_or(&id).to_owned(),
                    cwd: rollout.cwd.clone(),
                    id: id.clone(),
                    updated,
                    live: false,
                    owner: None,
                });
        }
        for session in sessions.values_mut() {
            session.live = self.live(&session.id, session.updated, now);
        }
        let live_ids: Vec<&str> = sessions
            .values()
            .filter(|session| session.live)
            .map(|session| session.id.as_str())
            .collect();
        let owners = self.owners.resolve(&self.home, &live_ids);
        for session in sessions.values_mut() {
            if session.live {
                session.owner = owners.get(&session.id).cloned();
            }
        }
        let mut result: Vec<_> = sessions.into_values().collect();
        result.sort_by(|left, right| {
            right
                .updated
                .cmp(&left.updated)
                .then_with(|| left.id.cmp(&right.id))
        });
        result
    }

    fn live(&mut self, id: &str, updated: i64, now_unix: i64) -> bool {
        if !safe_session_id(id) {
            return false;
        }
        let now = Instant::now();
        let interval = if updated == 0 || now_unix.saturating_sub(updated) > 600 {
            OLD_LIVE_REFRESH
        } else {
            LIVE_REFRESH
        };
        if let Some((checked, live)) = self.live_cache.get(id)
            && now.duration_since(*checked) < interval
        {
            return *live;
        }
        if now.duration_since(self.live_names.0) >= LIVE_REFRESH {
            let directory = self.home.join("thread-writer-locks");
            let names = fs::read_dir(directory)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter_map(|name| name.strip_suffix(".lock").map(str::to_owned))
                .collect();
            self.live_names = (now, names);
        }
        if !self.live_names.1.contains(id) {
            self.live_cache.insert(id.to_owned(), (now, false));
            return false;
        }
        let path = self
            .home
            .join("thread-writer-locks")
            .join(format!("{id}.lock"));
        let live = fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file())
            && File::open(path).is_ok_and(|file| {
                matches!(
                    file.try_lock_shared(),
                    Err(std::fs::TryLockError::WouldBlock)
                )
            });
        self.live_cache.insert(id.to_owned(), (now, live));
        live
    }

    fn refresh_catalog_rollouts(&mut self) {
        let now = OffsetDateTime::now_utc().date();
        let mut paths = HashSet::new();
        for offset in -LOOKBACK_DAYS..=1 {
            let Some(day) = now.checked_add(Duration::days(offset)) else {
                continue;
            };
            let directory = self
                .home
                .join("sessions")
                .join(format!("{:04}", day.year()))
                .join(format!("{:02}", u8::from(day.month())))
                .join(format!("{:02}", day.day()));
            let Ok(entries) = fs::read_dir(directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name
                    .to_str()
                    .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
                {
                    let path = entry.path();
                    if let Some(version) = Version::read(&path) {
                        if self
                            .catalog_rollouts
                            .get(&path)
                            .is_none_or(|cached| cached.version != version)
                        {
                            if let Some(catalog_rollout) = read_catalog_rollout(&path, version) {
                                self.catalog_rollouts.insert(path.clone(), catalog_rollout);
                            } else {
                                self.catalog_rollouts.remove(&path);
                            }
                        }
                        paths.insert(path);
                    }
                }
            }
        }
        self.catalog_rollouts.retain(|path, _| paths.contains(path));
    }

    fn title(&self, session: &str) -> Option<&str> {
        self.titles
            .get(session)
            .map(|title| title.text.as_str())
            .filter(|text| !text.is_empty())
    }

    fn refresh_titles(&mut self) {
        let path = self.home.join("session_index.jsonl");
        let Some(version) = Version::read(&path) else {
            self.title_cursor = Cursor::default();
            self.titles.clear();
            return;
        };
        if self.title_cursor.replaced(version) {
            self.title_cursor = Cursor::default();
            self.titles.clear();
        }
        let titles = &mut self.titles;
        let _ = self.title_cursor.read(&path, version, |line| {
            let Ok(entry) = serde_json::from_slice::<Value>(line) else {
                return;
            };
            let Some(id) = entry["id"].as_str() else {
                return;
            };
            let name = entry["thread_name"].as_str().unwrap_or_default();
            let updated = timestamp(&entry["updated_at"]);
            if let Some(previous) = titles.get(id)
                && updated
                    .zip(previous.updated)
                    .is_some_and(|(new, old)| new < old)
            {
                return;
            }
            titles.insert(
                id.to_owned(),
                Title {
                    updated,
                    text: clean(name),
                    cwd: entry["cwd"].as_str().map(clean).unwrap_or_default(),
                },
            );
        });
    }

    fn refresh_rollouts(&mut self, jobs: &[Job]) {
        let mut days = BTreeMap::<Date, i64>::new();
        let now = OffsetDateTime::now_utc();
        for job in jobs
            .iter()
            .filter(|job| job.session.trim().is_empty() && !job.id.is_empty())
        {
            let start = OffsetDateTime::from_unix_timestamp(job.started)
                .ok()
                .filter(|_| job.started > 0)
                .unwrap_or(now);
            let earliest = if job.started > 0 {
                start.unix_timestamp().saturating_sub(5)
            } else {
                now.saturating_sub(Duration::days(LOOKBACK_DAYS))
                    .unix_timestamp()
            };
            for offset in -LOOKBACK_DAYS..=1 {
                if let Some(day) = start.date().checked_add(Duration::days(offset)) {
                    let oldest = days.entry(day).or_insert(earliest);
                    *oldest = (*oldest).min(earliest);
                }
            }
        }

        let mut seen = HashSet::new();
        let sessions = self.home.join("sessions");
        for (day, earliest) in days {
            let directory = sessions
                .join(format!("{:04}", day.year()))
                .join(format!("{:02}", u8::from(day.month())))
                .join(format!("{:02}", day.day()));
            let Ok(entries) = fs::read_dir(directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                if !name
                    .to_str()
                    .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
                {
                    continue;
                }
                let path = entry.path();
                let Some(version) = Version::read(&path) else {
                    continue;
                };
                if version
                    .modified()
                    .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                    .is_some_and(|elapsed| (elapsed.as_secs() as i64) < earliest)
                {
                    continue;
                }
                let rollout = self.rollouts.entry(path.clone()).or_default();
                rollout.refresh(&path, version);
                seen.insert(path);
            }
        }
        self.rollouts.retain(|path, _| seen.contains(path));
    }
}

fn read_catalog_rollout(path: &Path, version: Version) -> Option<CatalogRollout> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file.take(HEADER_LIMIT));
    let mut line = Vec::new();
    reader.read_until(b'\n', &mut line).ok()?;
    if line.len() as u64 > HEADER_LIMIT {
        return None;
    }
    let record = serde_json::from_slice::<Value>(&line).ok()?;
    if record["type"] != "session_meta" {
        return None;
    }
    let payload = &record["payload"];
    let id = payload["id"]
        .as_str()
        .or_else(|| payload["session_id"].as_str())?;
    if !safe_session_id(id) {
        return None;
    }
    let has_parent = payload["parent_thread_id"]
        .as_str()
        .is_some_and(|parent| !parent.is_empty());
    let public = !has_parent
        && !is_subagent_source(&record["source"])
        && !is_subagent_source(&payload["source"]);
    Some(CatalogRollout {
        version,
        id: id.to_owned(),
        cwd: payload["cwd"].as_str().map(clean).unwrap_or_default(),
        public,
    })
}

fn is_subagent_source(source: &Value) -> bool {
    match source {
        Value::String(text) => text.eq_ignore_ascii_case("subagent"),
        Value::Object(values) => values.contains_key("subagent"),
        _ => false,
    }
}

fn safe_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn inherit_callers<'a>(jobs: &'a [Job], mut callers: Vec<Caller<'a>>) -> Vec<Caller<'a>> {
    let mut by_id = HashMap::new();
    for (index, job) in jobs
        .iter()
        .enumerate()
        .filter(|(_, job)| !job.id.is_empty())
    {
        by_id
            .entry(job.id.as_str())
            .and_modify(|entry| *entry = None)
            .or_insert(Some(index));
    }
    let mut visited = vec![false; jobs.len()];
    let mut path = Vec::new();
    for start in 0..jobs.len() {
        let mut current = start;
        while matches!(callers[current], Caller::Unknown) && !visited[current] {
            visited[current] = true;
            path.push(current);
            let Some(&Some(parent)) = by_id.get(jobs[current].parent.as_str()) else {
                break;
            };
            current = parent;
        }
        let caller = callers[current].clone();
        for index in path.drain(..) {
            callers[index] = caller.clone();
        }
    }
    callers
}

pub(super) fn clean(text: &str) -> String {
    text.chars()
        .filter_map(|character| match character {
            '\t' | '\n' | '\r' => Some(' '),
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => None,
            other if other.is_control() => None,
            other => Some(other),
        })
        .take(200)
        .collect::<String>()
        .trim()
        .to_owned()
}
