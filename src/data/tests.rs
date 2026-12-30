use super::*;
use serde_json::json;
use tempfile::TempDir;

struct Fixture {
    home: TempDir,
    trajectory: PathBuf,
    jobs: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let trajectory = home.path().join("trajectories/example-123456");
        let jobs = trajectory.join("jobs");
        fs::create_dir_all(&jobs).unwrap();
        Self {
            home,
            trajectory,
            jobs,
        }
    }

    fn state(&self, jobs: Value) {
        let replacement = self.trajectory.join("state.tmp");
        fs::write(
            &replacement,
            json!({"jobs": jobs, "sessions": {}}).to_string(),
        )
        .unwrap();
        fs::rename(replacement, self.trajectory.join("state.json")).unwrap();
    }

    fn job(&self, id: &str, target: &str) -> Job {
        Job {
            id: id.to_owned(),
            target: target.to_owned(),
            dir: self.jobs.clone(),
            ..Job::default()
        }
    }

    fn artifact(&self, id: &str, suffix: &str, data: impl AsRef<[u8]>) {
        fs::write(self.jobs.join(format!("{id}{suffix}")), data).unwrap();
    }

    fn events(&self, id: &str, records: &[Value]) {
        let data = records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        self.artifact(id, ".events.jsonl", data);
    }
}

#[test]
fn discovers_all_trajectories_and_recovers_from_state_rotation() {
    let fixture = Fixture::new();
    let sibling = fixture.home.path().join("trajectories/other-123456");
    fs::create_dir(&sibling).unwrap();
    fs::write(
        sibling.join("state.json"),
        r#"{"jobs":[{"id":"old","target":"agy","status":"done","started_at":1740830000,"finished_at":1740830100000}]}"#,
    ).unwrap();
    fixture.artifact(
        "claude-1", ".spec.json",
        json!({
            "target": "claude",
            "caller_host": "codex",
            "flow_id": "flow-1",
            "caller_session_id": "caller-42",
            "prompt": "[cospan delegation context]\n- Workspace: /repo\n\n[Task]\nRead the examples.\n\nSummarize them."
        }).to_string(),
    );
    fixture.state(json!([
        {"id":"claude-1","target":"claude","model":"opus","status":"running","cwd":"/repo","started_at":"2025-03-01T12:00:00.000Z"},
        {"id":"../../outside","status":"running"},
        null
    ]));
    let mut store = Store::new(fixture.home.path().to_owned());
    let (jobs, warnings) = store.scan();
    assert_eq!(jobs.len(), 2);
    assert_eq!(warnings.len(), 1);
    let first = &jobs[0];
    assert_eq!(first.id, "claude-1");
    assert!(first.active());
    assert_eq!(first.started, 1740830400);
    assert_eq!(first.caller_host, "codex");
    assert_eq!(first.session, "caller-42");
    assert_eq!(first.parent, "flow-1");
    assert_eq!(first.task, "Read the examples. Summarize them.");
    assert_eq!(jobs[1].finished, Some(1740830100));
    assert_eq!(store.scan(), (jobs.clone(), warnings));

    let state = fixture.trajectory.join("state.json");
    fs::write(&state, "{\n\"jobs\":").unwrap();
    let (visible, warnings) = store.scan();
    assert_eq!(visible, jobs);
    assert_eq!(warnings.len(), 1);
    fixture
        .state(json!([{"id":"claude-1","status":"done","started_at":"2025-03-01T12:00:00.000Z"}]));
    let (updated, warnings) = store.scan();
    assert!(warnings.is_empty());
    assert!(!updated[0].active());

    fs::remove_file(&state).unwrap();
    let (remaining, warnings) = store.scan();
    assert_eq!(
        remaining
            .iter()
            .map(|job| job.id.as_str())
            .collect::<Vec<_>>(),
        ["old"]
    );
    assert!(warnings.is_empty());
}

#[test]
fn polls_artifacts_and_only_reconciles_current_terminal_status() {
    let fixture = Fixture::new();
    fixture.state(json!([{
        "id":"flow-1",
        "target":"flow",
        "status":"running",
        "pid":4294967294u64,
        "caller_host":"codex",
        "worker_identity":{"pid":4294967294u64,"born":"ticks:1234"},
        "started_at":"2025-03-01T12:00:00.900Z"
    }]));
    fixture.artifact(
        "flow-1",
        ".result.md.status.json",
        r#"{"status":"error","finished_at":"2025-03-01T12:00:00.100Z"}"#,
    );
    fixture.artifact(
        "flow-1",
        ".progress.json",
        r#"{"phase":"investigating","recent_activities":[]}"#,
    );
    let mut store = Store::new(fixture.home.path().to_owned());

    let (jobs, warnings) = store.scan();
    assert!(warnings.is_empty());
    assert!(jobs[0].active());
    assert_eq!(jobs[0].phase, "investigating");

    fixture.artifact(
        "flow-1",
        ".progress.json",
        r#"{"phase":"editing","recent_activities":[]}"#,
    );
    assert_eq!(store.scan().0[0].phase, "editing");

    fixture.artifact(
        "flow-1",
        ".result.md.status.json",
        r#"{"status":"done","finished_at":"2025-03-01T12:00:02.500Z"}"#,
    );
    let done = &store.scan().0[0];
    assert!(!done.active());
    assert_eq!(done.finished, Some(1740830402));
}

#[test]
fn displays_claude_activity_and_workspace_delta_without_raw_payloads() {
    let fixture = Fixture::new();
    let job = fixture.job("claude-1", "claude");
    fixture.artifact(
        "claude-1",
        ".spec.json",
        r#"{"prompt":"[cospan follow-up | mode: writable]\n\nUpdate two files."}"#,
    );
    fixture.artifact("claude-1", ".progress.json", json!({
        "phase":"responding",
        "touched_files":["src/known.rs"],
        "recent_activities":[
            {"tool":"Grep","status":"done","started_at":"2025-03-01T12:00:00Z","output_preview":"private output"}
        ],
        "latest_text":{"text":"Reviewed progress","updated_at":"2025-03-01T12:00:02Z"}
    }).to_string());
    fixture.events("claude-1", &[
        json!({"type":"assistant","timestamp":"2025-03-01T12:00:01Z","message":{"id":"message-1","content":[
            {"type":"thinking","thinking":"private thought"},
            {"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test --token private-command","description":"Run tests"}},
            {"type":"tool_use","id":"t2","name":"Edit","input":{"file_path":"src/lib.rs","new_string":"private edit"}}
        ]}}),
        json!({"type":"user","timestamp":"2025-03-01T12:00:02Z","message":{"content":[
            {"type":"tool_result","tool_use_id":"t1","content":"private result"},
            {"type":"tool_result","tool_use_id":"t2","content":"private result"}
        ]}}),
        json!({"type":"assistant","timestamp":"2025-03-01T12:00:03Z","message":{"id":"message-2","content":[
            {"type":"text","text":"\u{001b}[31mUpdated\u{001b}[0m both files. <thinking>private markup</thinking>\u{001b}]52;private clip\u{0007}"}
        ]}})
    ]);
    fixture.artifact(
        "claude-1", ".result.md",
        "Status: DONE\n\nUpdated both files.\n\n---\n[cospan workspace delta]\n-  M src/lib.rs\n- ?? src/new example.rs\n- R old.rs -> new.rs\n",
    );
    let details = detail(&job);
    assert_eq!(details.prompt, "Update two files.");
    assert_eq!(details.result, "Status: DONE\n\nUpdated both files.");
    assert_eq!(
        details.files,
        ["src/lib.rs", "src/known.rs", "src/new example.rs", "new.rs"]
    );
    assert_eq!(
        details.activity,
        "Grep · done\nBash · done · Run tests\nEdit · done · src/lib.rs\nUpdated both files."
    );
    assert!(!format!("{details:?}").contains("private"));
}

#[test]
fn projects_agy_and_codex_when_progress_is_missing() {
    let fixture = Fixture::new();
    fixture.state(json!([
        {"id":"agy-1","target":"agy","status":"running"},
        {"id":"codex-1","target":"codex","status":"running"}
    ]));
    fixture.events("agy-1", &[
        json!({"event":"init", "conversation_id":"agy-conv"}),
        json!({"event":"step_update","step_update":{"step_index":1,"step_type":"tool","state":"ACTIVE","tool_name":"write_file","tool_info":{"parameters":{"Path":"report.txt"},"output":"private tool write"}}}),
        json!({"event":"step_update","step_update":{"step_index":1,"step_type":"tool","state":"DONE","tool_name":"write_file","tool_info":{"parameters":{"Path":"report.txt"}}}}),
        json!({"event":"step_update","step_update":{"step_index":2,"step_type":"agent_response","state":"ACTIVE","text_delta":"Wrote the "}}),
        json!({"event":"step_update","step_update":{"step_index":2,"step_type":"agent_response","state":"ACTIVE","text_delta":"report."}}),
        json!({"event":"step_update","step_update":{"step_index":2,"step_type":"agent_response","state":"DONE","usage":{"thinking_tokens":13}}}),
        json!({"event":"result","result":{"status":"DONE","response":"Report complete."}}),
    ]);
    fixture.events("codex-1", &[
        json!({"type":"thread.started","thread_id":"codex-conv"}),
        json!({"type":"item.completed","item":{"id":"i1","type":"reasoning","text":"private reasoning"}}),
        json!({"type":"item.completed","item":{"id":"i2","type":"agent_message","text":"Checking the changes."}}),
        json!({"type":"item.completed","item":{"id":"i3","type":"file_change","changes":[{"kind":"update","path":"tests/smoke.rs"}],"status":"completed"}}),
        json!({"type":"item.started","item":{"id":"i4","type":"command_execution","command":"cargo test","status":"in_progress"}}),
        json!({"type":"item.completed","item":{"id":"i4","type":"command_execution","command":"cargo test","status":"completed","aggregated_output":"private command output","exit_code":0}}),
    ]);
    let mut store = Store::new(fixture.home.path().to_owned());
    let (jobs, warnings) = store.scan();
    assert!(warnings.is_empty());
    assert_eq!(jobs[0].phase, "responding");
    assert_eq!(jobs[1].phase, "verifying");
    let agy = detail(&jobs[0]);
    assert_eq!(
        agy.activity,
        "write_file · done · report.txt\nWrote the report."
    );
    assert_eq!(agy.files, ["report.txt"]);
    assert_eq!(agy.result, "Report complete.");
    let codex = detail(&jobs[1]);
    assert_eq!(
        codex.activity,
        "Checking the changes.\nFile change · done\nCommand · done"
    );
    assert_eq!(codex.files, ["tests/smoke.rs"]);

    fixture.events("codex-1", &[
        json!({"type":"item.completed","item":{"id":"i5","type":"agent_message","text":"All checks passed."}}),
    ]);
    assert_eq!(store.scan().0[1].phase, "responding");
}

#[test]
fn limits_event_tail_and_skips_invalid_records() {
    let fixture = Fixture::new();
    let job = fixture.job("codex-1", "codex");
    let raw = format!(
        "{}\n{}\n{{\"not a full event\"\n{}",
        json!({"type":"item.completed","item":{"id":"early","type":"agent_message","text":"Outside tail"}}),
        " ".repeat(600_000),
        json!({"type":"item.completed","item":{"id":"late","type":"agent_message","text":"Visible footer"}})
    );
    fixture.artifact("codex-1", ".events.jsonl", raw);
    fixture.artifact(
        "codex-1",
        ".result.md",
        "Job failed:\nRunner exited.\n\n{\"private\":\"diagnostic packet\"}\n",
    );
    let details = detail(&job);
    assert_eq!(details.activity, "Visible footer");
    assert_eq!(details.result, "Job failed\n\nRunner exited.");
    assert_eq!(
        detail(&fixture.job("../outside", "codex")),
        Detail::default()
    );
}
