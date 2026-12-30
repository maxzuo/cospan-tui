# Cospan TUI

Cospan TUI opens on active Codex sessions, including sessions with no Cospan jobs.

| State | Meaning |
| --- | --- |
| `running` | Has a running or queued Cospan job (highest priority regardless of age) |
| `live` | Has an open writer lock and activity within the past hour |
| `recent` | Changed within the past hour (including recent Cospan job activity), with no open lock |
| `dormant` | Has an open writer lock with no activity in the past hour (or unknown last activity) |
| `idle` | Has no open lock and no activity in the past hour |

Dormant and idle sessions are hidden by default. Press `a` to show all sessions, including dormant ones. On Linux, selecting a session with a held local lock also displays the owning local PID and matching tmux session and pane (read-only and cached, or shown as unavailable when held remotely or on other platforms). The session catalog comes from `session_index.jsonl`, rollout headers from the last 14 days, and Cospan jobs. Drill into a session to see its Cospan jobs, then into a job for activity, results, prompts, and files. Inventory refreshes every 1.5 seconds and retains selections by ID.

## Build and run

```sh
cargo build --release --locked -j 1
./target/release/cospan-tui
```

Run `cargo install --path . --locked -j 1` to put `cospan-tui` on your Cargo binary path.

```sh
cospan-tui --active
cospan-tui --all-jobs
cospan-tui --session 'planning'
cospan-tui --home /path/to/cospan --no-session-lookup
cospan-tui --once --active
cospan-tui --no-mouse
cospan-tui --no-auto-update
```

In a Codex shell, run `cospan-tui --session "$CODEX_THREAD_ID"` to open that session's Cospan jobs directly.

`--session` accepts a full session ID or a unique, case-insensitive substring of a session ID or title. In interactive mode, substring searches check sessions with jobs first, then other known sessions. Pass `--session ''` to show jobs whose session is unknown. `--active` starts with active jobs. `--all-jobs` (alias `--jobs`) starts with all Cospan jobs. These options and `--session` bypass the sessions page. `--home` (also `--cospan-home`) overrides `COSPAN_HOME`, `COSPAN_CONFIG_DIR`, and `~/.cospan`, in that order. `--codex-home` overrides `CODEX_HOME` and `~/.codex`. Empty environment variables are ignored.

`--once` prints one tab-separated snapshot with a header and exits. A snapshot is also printed when stdin or stdout is redirected. Columns include the full job and session IDs, status, activity flag, timestamps in Unix seconds, phase, and task preview. Field values escape backslash, tab, newline, and carriage return as `\\`, `\t`, `\n`, and `\r`. Other control characters use `\u{hex}`. Warnings go to stderr.

## Cospan updates

An interactive TUI checks for stable updates to the global npm `cospan` package and the enabled `cospan@cospan` Codex plugin independently. It checks npm's public registry and Cospan's upstream GitHub repository in the background after startup, then about once an hour. The plugin check uses `curl` and the Codex home selected by `--codex-home`, `CODEX_HOME`, or `~/.codex`. The updater skips missing installations, linked npm checkouts, and plugins from other or pinned marketplaces.

Newer versions install when no monitored jobs are active. The header shows progress and `?` shows each check's result and installed version. Restart Codex to load a plugin update. If you quit during an install, the terminal returns to its normal screen while the current command finishes.

Pass `--no-auto-update` to disable checks and installs. Snapshot mode, including redirected input or output, skips both.

## Keys

| Key | Action |
| --- | --- |
| `j` / `k`, ↑ / ↓ | Move through sessions or jobs |
| `a` | Toggle active sessions or all sessions (including dormant and idle) on the sessions page. Toggle active jobs or all jobs on the jobs page |
| `g` | Toggle between sessions and all Cospan jobs |
| `Right` | Open the selected session's Cospan jobs or expand the selected job |
| `Enter` | Open a selected session or toggle expansion of a selected job |
| `Left` | Return from a job to its session's jobs, then from jobs to sessions |
| `/` | Search sessions or jobs, including session titles and task previews |
| `Enter` while searching | Keep the current search and return to the list |
| `Ctrl+U` while searching | Clear the search text |
| `f` | Open the session filter from a job list |
| `s` | Cycle Recent, Session, Agent, and Status sort orders. Recent puts active jobs first |
| `Tab` / `Shift+Tab` | Cycle Activity, Result, Prompt, and Files |
| `Page Up` / `Page Down` | Scroll the detail pane by a page |
| `Home` / `End` | Go to the beginning or follow the end of the detail pane |
| `Esc` | Close help, clear search, collapse expanded detail, or return from the job list to sessions when no search is active |
| `r` | Request a refresh |
| `?` | Show help |
| `q` / `Ctrl+C` | Quit. In search, use `Ctrl+C` |

## Mouse

| Action | Effect |
| --- | --- |
| Wheel over a session or job list | Scroll the list. The selection stays where it is, and `j` / `k` bring it back into view |
| Wheel over the detail pane | Scroll the output, normal or expanded. Scrolling up stops following, and `End` resumes it |
| Click a job | Select it. Session headings are not clickable |
| Click a detail tab | Switch to it. Narrow windows show `‹` and `›` to step through the tabs |
| Click a session | Select it. Click the selected row again or click any row’s `›` to open its jobs |
| Click a filter, sort, or search control, or a footer hint | Same as pressing its key, including `q quit` |
| Drag the line between side-by-side panes | Resize them. Each pane keeps at least 40 columns, and the proportion is remembered until you quit |
| Click outside the session filter or help | Close it, and nothing else |

While the TUI runs, most terminals select text with `Shift`+drag (`Option`+drag in iTerm2). Clicks and scrolls with a modifier held are ignored. `--no-mouse` leaves the mouse, and the terminal's mouse settings, alone. In tmux, mouse input also needs `set -g mouse on`.

## Data and privacy

The job monitor targets Cospan 0.3.0. It reads `<home>/trajectories/<workspace>/state.json` and artifacts in the sibling `jobs/` directory. Only jobs dispatched through Cospan have a record here. Native Codex agents run through a separate path. Use Cospan to cancel a job.

Activity shows public assistant text, tool statuses, and progress when available. It reads up to the latest 512 KiB of the job's event log. Result and Prompt each display up to 128 KiB. Details may be incomplete while the job is writing them. The TUI displays times in UTC.

The monitor uses `caller_session_id` when present. Otherwise it looks for matching launch receipts in local Codex rollouts, checking calendar dates from 14 days before the launch through one day after. It uses `session_index.jsonl` for titles and shows an unknown session when there is no match. `--no-session-lookup` skips reading Codex session files and displays session fields already present in job records. It is the explicit Cospan-only fallback, so the sessions page has no Codex catalog to show.
