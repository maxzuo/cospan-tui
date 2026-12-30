use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use super::clean;

/// Minimum interval between bulk owner lookups (`/proc/locks` + `tmux`).
const OWNER_REFRESH: Duration = Duration::from_secs(15);

#[cfg(target_os = "linux")]
const MAX_PROC_LOCKS: u64 = 4 * 1024 * 1024;
#[cfg(target_os = "linux")]
const MAX_TMUX_OUTPUT: u64 = 512 * 1024;
#[cfg(target_os = "linux")]
const TMUX_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(target_os = "linux")]
const TMUX_POLL: Duration = Duration::from_millis(20);

/// Local process holding a session's writer lock, plus its tmux pane if any.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SessionOwner {
    pub pid: u32,
    pub tmux_session: Option<String>,
    pub tmux_pane: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) struct FileId {
    pub major: u32,
    pub minor: u32,
    pub inode: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TmuxPane {
    pub session: String,
    pub pane: Option<String>,
}

#[derive(Default)]
pub(super) struct OwnerCache {
    last_refresh: Option<Instant>,
    cached: HashMap<String, SessionOwner>,
}

impl OwnerCache {
    pub(super) fn resolve(
        &mut self,
        home: &Path,
        live_ids: &[&str],
    ) -> &HashMap<String, SessionOwner> {
        self.resolve_with(Instant::now(), live_ids, || lookup_owners(home, live_ids))
    }

    fn resolve_with(
        &mut self,
        now: Instant,
        live_ids: &[&str],
        lookup: impl FnOnce() -> HashMap<String, SessionOwner>,
    ) -> &HashMap<String, SessionOwner> {
        if live_ids.is_empty() {
            self.cached.clear();
            return &self.cached;
        }
        if self
            .last_refresh
            .is_some_and(|checked| now.duration_since(checked) < OWNER_REFRESH)
        {
            return &self.cached;
        }
        self.last_refresh = Some(now);
        self.cached = lookup();
        &self.cached
    }
}

#[cfg(target_os = "linux")]
fn lookup_owners(home: &Path, live_ids: &[&str]) -> HashMap<String, SessionOwner> {
    let lock_pids = read_proc_locks();
    if lock_pids.is_empty() {
        return HashMap::new();
    }
    let locks_dir = home.join("thread-writer-locks");
    let mut matched = Vec::new();
    for &id in live_ids {
        let path = locks_dir.join(format!("{id}.lock"));
        if let Some(file_id) = lock_file_id(&path)
            && let Some(&pid) = lock_pids.get(&file_id)
        {
            matched.push((id, pid));
        }
    }
    if matched.is_empty() {
        return HashMap::new();
    }

    let mut pid_ttys: HashMap<u32, Option<String>> = HashMap::new();
    for &(_, pid) in &matched {
        pid_ttys.entry(pid).or_insert_with(|| pid_tty(pid));
    }
    let panes = if pid_ttys.values().any(Option::is_some) {
        list_tmux_panes()
    } else {
        HashMap::new()
    };

    matched
        .into_iter()
        .map(|(id, pid)| {
            let tty = pid_ttys.get(&pid).and_then(Option::as_deref);
            (id.to_owned(), build_owner(pid, tty, &panes))
        })
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn lookup_owners(_home: &Path, _live_ids: &[&str]) -> HashMap<String, SessionOwner> {
    HashMap::new()
}

#[cfg(target_os = "linux")]
fn lock_file_id(path: &Path) -> Option<FileId> {
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let dev = meta.dev() as libc::dev_t;
    Some(FileId {
        major: libc::major(dev) as u32,
        minor: libc::minor(dev) as u32,
        inode: meta.ino(),
    })
}

#[cfg(target_os = "linux")]
fn read_proc_locks() -> HashMap<FileId, u32> {
    use std::fs::File;
    use std::io::Read;

    let Ok(file) = File::open("/proc/locks") else {
        return HashMap::new();
    };
    let mut text = String::new();
    if file.take(MAX_PROC_LOCKS).read_to_string(&mut text).is_err() {
        return HashMap::new();
    }
    parse_proc_locks(&text)
}

#[cfg(target_os = "linux")]
fn pid_tty(pid: u32) -> Option<String> {
    use std::fs;

    if let Ok(target) = fs::read_link(format!("/proc/{pid}/fd/0"))
        && let Some(tty) = normalize_tty_path(&target)
    {
        return Some(tty);
    }
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let tty_nr = parse_proc_stat_tty_nr(&stat)?;
    let dev = tty_nr as libc::dev_t;
    tty_path_from_major_minor(libc::major(dev) as u32, libc::minor(dev) as u32)
}

#[cfg(target_os = "linux")]
fn list_tmux_panes() -> HashMap<String, TmuxPane> {
    use std::io::{Read, Seek};
    use std::process::{Command, Stdio};
    use std::thread;

    let Ok(mut output) = tempfile::tempfile() else {
        return HashMap::new();
    };
    let Ok(stdout) = output.try_clone() else {
        return HashMap::new();
    };
    let Ok(mut child) = Command::new("tmux")
        .args([
            "list-panes",
            "-a",
            "-F",
            "#{pane_tty}\t#{session_name}\t#{window_index}.#{pane_index}",
        ])
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn()
    else {
        return HashMap::new();
    };

    let deadline = Instant::now() + TMUX_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if output
                    .metadata()
                    .is_ok_and(|meta| meta.len() > MAX_TMUX_OUTPUT)
                {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(remaining.min(TMUX_POLL));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    if !status.is_some_and(|code| code.success()) {
        return HashMap::new();
    }
    if output.rewind().is_err() {
        return HashMap::new();
    }
    let mut text = String::new();
    if output
        .take(MAX_TMUX_OUTPUT)
        .read_to_string(&mut text)
        .is_err()
    {
        return HashMap::new();
    }
    parse_tmux_panes(&text)
}

/// Parse Linux `/proc/locks` into a map of `(major, minor, inode) -> pid`
/// for held `WRITE` locks, ignoring waiting (`->`), `READ`, invalid-PID, and
/// conflicting multi-PID entries.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_proc_locks(text: &str) -> HashMap<FileId, u32> {
    let mut seen: HashMap<FileId, Option<u32>> = HashMap::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(ordinal) = parts.next() else {
            continue;
        };
        if !ordinal.ends_with(':') {
            continue;
        }
        let Some(kind) = parts.next() else {
            continue;
        };
        if kind == "->" {
            continue;
        }
        let Some(_mode) = parts.next() else {
            continue;
        };
        let Some(access) = parts.next() else {
            continue;
        };
        if access != "WRITE" {
            continue;
        }
        let Some(pid) = parts
            .next()
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|&pid| pid > 0)
        else {
            continue;
        };
        let Some(file_id) = parts.next().and_then(parse_file_id) else {
            continue;
        };
        seen.entry(file_id)
            .and_modify(|existing| {
                if *existing != Some(pid) {
                    *existing = None;
                }
            })
            .or_insert(Some(pid));
    }
    seen.into_iter()
        .filter_map(|(id, pid)| Some((id, pid?)))
        .collect()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_file_id(field: &str) -> Option<FileId> {
    let mut parts = field.split(':');
    let major = u32::from_str_radix(parts.next()?, 16).ok()?;
    let minor = u32::from_str_radix(parts.next()?, 16).ok()?;
    let inode = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(FileId {
        major,
        minor,
        inode,
    })
}

/// Extract `tty_nr` (field 7) from a Linux `/proc/<pid>/stat` line.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_proc_stat_tty_nr(text: &str) -> Option<u32> {
    let (_, after) = text.rsplit_once(')')?;
    let raw = after.split_whitespace().nth(4)?.parse::<i32>().ok()?;
    (raw != 0).then_some(raw as u32)
}

/// Map Linux controlling-TTY `(major, minor)` to a `/dev/pts/N` or `/dev/ttyN` path.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn tty_path_from_major_minor(major: u32, minor: u32) -> Option<String> {
    match major {
        136..=143 => {
            let index = (major - 136) * 256 + minor;
            Some(format!("/dev/pts/{index}"))
        }
        4 if minor < 64 => Some(format!("/dev/tty{minor}")),
        _ => None,
    }
}

/// Accept a resolved fd/0 target only when it points to a live terminal device.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn normalize_tty_path(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if text.ends_with(" (deleted)") || text.chars().any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return None;
    }
    if text.starts_with("/dev/pts/") || text.starts_with("/dev/tty") {
        Some(text.to_owned())
    } else {
        None
    }
}

/// Parse `tmux list-panes -a -F "#{pane_tty}\t#{session_name}\t#{window_index}.#{pane_index}"`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_tmux_panes(text: &str) -> HashMap<String, TmuxPane> {
    let mut panes = HashMap::new();
    for line in text.lines() {
        let Some((tty, rest)) = line.split_once('\t') else {
            continue;
        };
        let tty = tty.trim();
        if !tty.starts_with("/dev/") {
            continue;
        }
        let (session, pane) = match rest.rsplit_once('\t') {
            Some((session, pane)) => (session, Some(pane)),
            None => (rest, None),
        };
        let session = clean(session);
        if session.is_empty() {
            continue;
        }
        let pane = pane.map(clean).filter(|value| !value.is_empty());
        panes
            .entry(tty.to_owned())
            .or_insert(TmuxPane { session, pane });
    }
    panes
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn build_owner(
    pid: u32,
    tty: Option<&str>,
    panes: &HashMap<String, TmuxPane>,
) -> SessionOwner {
    let matched = tty.and_then(|device| panes.get(device));
    SessionOwner {
        pid,
        tmux_session: matched.map(|pane| pane.session.clone()),
        tmux_pane: matched.and_then(|pane| pane.pane.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_locks_parses_write_locks_and_ignores_waiters_readers_and_invalid_pids() {
        let sample = "\
129: FLOCK  ADVISORY  WRITE 230499 00:3e:678918992021809810 0 EOF
130: -> FLOCK  ADVISORY  WRITE 230500 00:3e:678918992021809810 0 EOF
131: FLOCK  ADVISORY  READ  230501 00:3e:678918992021809811 0 EOF
132: OFDLCK ADVISORY  WRITE -1 00:3e:678918992021809812 0 EOF
133: FLOCK  ADVISORY  WRITE 0 00:3e:678918992021809813 0 EOF
134: FLOCK  ADVISORY  WRITE 230600 fd:0A:42 0 EOF
135: FLOCK  ADVISORY  WRITE 230499 00:3e:678918992021809810 0 EOF
136: FLOCK  ADVISORY  WRITE 230700 bad:id 0 EOF
137: FLOCK  ADVISORY  WRITE 230800 00:3e:999 0 EOF
138: FLOCK  ADVISORY  WRITE 230450 00:3e:999 0 EOF
139: FLOCK  ADVISORY  WRITE 230800 00:3e:999 0 EOF
malformed line
";
        let locks = parse_proc_locks(sample);
        assert_eq!(locks.len(), 2);
        // Repeated entries for the same PID remain unambiguous.
        assert_eq!(
            locks.get(&FileId {
                major: 0x00,
                minor: 0x3e,
                inode: 678918992021809810,
            }),
            Some(&230499)
        );
        assert_eq!(
            locks.get(&FileId {
                major: 0xfd,
                minor: 0x0a,
                inode: 42,
            }),
            Some(&230600)
        );
        // Conflicting PIDs on the same device and inode are omitted rather than guessed.
        assert_eq!(
            locks.get(&FileId {
                major: 0x00,
                minor: 0x3e,
                inode: 999,
            }),
            None
        );
    }

    #[test]
    fn proc_stat_and_tty_decoding_handle_parentheses_and_non_tty() {
        let stat = "230499 (codex (v2) worker) S 230400 230499 230350 34858 -1 4194304";
        let tty_nr = parse_proc_stat_tty_nr(stat).unwrap();
        assert_eq!(tty_nr, 34858); // 0x882a -> major 136, minor 42
        assert_eq!(
            tty_path_from_major_minor(136, 42).as_deref(),
            Some("/dev/pts/42")
        );
        assert_eq!(
            tty_path_from_major_minor(137, 5).as_deref(),
            Some("/dev/pts/261")
        );
        assert_eq!(tty_path_from_major_minor(0, 0), None);

        let no_tty = "230499 (codex) S 1 230499 230499 0 -1 4194304";
        assert_eq!(parse_proc_stat_tty_nr(no_tty), None);
    }

    #[test]
    fn fd_zero_tty_normalization_rejects_deleted_and_non_tty() {
        assert_eq!(
            normalize_tty_path(Path::new("/dev/pts/19")).as_deref(),
            Some("/dev/pts/19")
        );
        assert_eq!(normalize_tty_path(Path::new("/dev/pts/19 (deleted)")), None);
        assert_eq!(normalize_tty_path(Path::new("/dev/null")), None);
        assert_eq!(normalize_tty_path(Path::new("pipe:[12345]")), None);
    }

    #[test]
    fn tmux_pane_parsing_and_owner_mapping_are_exact() {
        let output = "\
/dev/pts/42\tdev-work\t1.0
/dev/pts/99\tdetached\twith\ttab\t2.3
/dev/pts/100\tclean\u{0007}\u{202e}name\t0.1
not-a-device\tignored\t0.0
";
        let panes = parse_tmux_panes(output);
        assert_eq!(
            build_owner(230499, Some("/dev/pts/42"), &panes),
            SessionOwner {
                pid: 230499,
                tmux_session: Some("dev-work".into()),
                tmux_pane: Some("1.0".into()),
            }
        );
        assert_eq!(
            build_owner(230500, Some("/dev/pts/99"), &panes),
            SessionOwner {
                pid: 230500,
                tmux_session: Some("detached with tab".into()),
                tmux_pane: Some("2.3".into()),
            }
        );
        assert_eq!(
            build_owner(230503, Some("/dev/pts/100"), &panes),
            SessionOwner {
                pid: 230503,
                tmux_session: Some("cleanname".into()),
                tmux_pane: Some("0.1".into()),
            }
        );
        // Non-tmux pts or missing tty: never guesses a tmux session.
        assert_eq!(
            build_owner(230501, Some("/dev/pts/5"), &panes),
            SessionOwner {
                pid: 230501,
                tmux_session: None,
                tmux_pane: None,
            }
        );
        assert_eq!(
            build_owner(230502, None, &panes),
            SessionOwner {
                pid: 230502,
                tmux_session: None,
                tmux_pane: None,
            }
        );
    }

    #[test]
    fn owner_cache_rate_limits_and_skips_when_no_live_sessions() {
        let mut cache = OwnerCache::default();
        let start = Instant::now();
        let mut calls = 0;

        // No live sessions: never invokes lookup.
        let empty = cache.resolve_with(start, &[], || {
            calls += 1;
            HashMap::new()
        });
        assert!(empty.is_empty());
        assert_eq!(calls, 0);

        // First live lookup runs immediately.
        let first = cache.resolve_with(start, &["s1"], || {
            calls += 1;
            HashMap::from([(
                "s1".into(),
                SessionOwner {
                    pid: 100,
                    tmux_session: Some("main".into()),
                    tmux_pane: Some("0.0".into()),
                },
            )])
        });
        assert_eq!(calls, 1);
        assert_eq!(first.get("s1").map(|o| o.pid), Some(100));

        // Within OWNER_REFRESH: reuses cache without spawning or reading.
        let cached = cache.resolve_with(start + Duration::from_secs(5), &["s1", "s2"], || {
            calls += 1;
            HashMap::new()
        });
        assert_eq!(calls, 1);
        assert_eq!(cached.get("s1").map(|o| o.pid), Some(100));

        // After OWNER_REFRESH: refreshes again.
        let refreshed = cache.resolve_with(start + OWNER_REFRESH, &["s1"], || {
            calls += 1;
            HashMap::from([(
                "s1".into(),
                SessionOwner {
                    pid: 200,
                    tmux_session: None,
                    tmux_pane: None,
                },
            )])
        });
        assert_eq!(calls, 2);
        assert_eq!(refreshed.get("s1").map(|o| o.pid), Some(200));
    }
}
