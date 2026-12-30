use super::{Resolver, receipts::timestamp};
use crate::data::Job;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

const CREATED: &str = "2026-04-14T23:46:00Z";
const START: &str = "2026-04-15T00:01:00Z";
const RECEIVED: &str = "2026-04-15T00:01:01Z";

fn job(id: &str) -> Job {
    Job {
        id: id.to_owned(),
        target: "claude".to_owned(),
        started: timestamp(&json!(START)).unwrap().unix_timestamp(),
        ..Job::default()
    }
}

fn meta(id: &str) -> Value {
    json!({"type":"session_meta","timestamp":CREATED,"payload":{"id":id,"timestamp":CREATED}})
}

fn event(payload: Value) -> Value {
    json!({"type":"event_msg","timestamp":RECEIVED,"payload":payload})
}

fn response(payload: Value) -> Value {
    json!({"type":"response_item","timestamp":RECEIVED,"payload":payload})
}

fn receipt(id: &str) -> Value {
    json!({"job_id":id,"target":"claude","status":"running","started_at":START})
}

fn text(content: Value) -> Value {
    json!({"type":"text","text":content.to_string()})
}

fn mcp_event(tool: &str, arguments: Value, result: Value) -> Value {
    event(json!({
        "type":"item_completed",
        "item":{"type":"McpToolCall","server":"cospan","tool":tool,
            "status":"completed","arguments":arguments,"result":result}
    }))
}

fn completed(tool: &str, id: &str) -> Value {
    mcp_event(
        tool,
        json!({"cwd":"/work"}),
        json!({"content":[text(receipt(id))],"isError":false}),
    )
}

fn append(path: &Path, entries: &[Value]) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    for entry in entries {
        writeln!(file, "{entry}").unwrap();
    }
}

fn rollout(home: &Path, day: &str, id: &str, entries: &[Value]) -> PathBuf {
    let directory = home.join("sessions/2026/04").join(day);
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join(format!("rollout-2026-04-{day}T14-00-00-{id}.jsonl"));
    append(&path, entries);
    path
}

#[test]
fn uses_dispatch_receipts_and_ignores_monitoring_and_quoted_text() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let mut wrong_target = receipt("wrong-target");
    wrong_target["target"] = json!("agy");
    let mut forked_copy = completed("cospan_send", "fork");
    forked_copy["timestamp"] = json!("2026-04-14T23:45:59Z");
    rollout(
        path,
        "13", // A session can dispatch a job on a later local day.
        "dispatch",
        &[
            meta("dispatch"),
            completed("cospan_send", "first"),
            completed("cospan_send", "second"),
            mcp_event(
                "cospan_send",
                json!({}),
                json!({"content":[text(wrong_target)]}),
            ),
            forked_copy,
        ],
    );
    rollout(
        path,
        "16",
        "next-day",
        &[meta("next-day"), completed("cospan_send", "next-day-job")],
    );
    rollout(
        path,
        "15",
        "monitor",
        &[
            meta("monitor"),
            completed("cospan_wait", "first"),
            completed("cospan_status", "read-only"),
            completed("cospan_observe", "read-only"),
            response(
                json!({"type":"message","role":"assistant","content":[text(receipt("quoted"))]}),
            ),
            mcp_event(
                "cospan_flow",
                json!({"trace":"trace"}),
                json!({"content":[text(receipt("trace"))]}),
            ),
            mcp_event(
                "cospan_send",
                json!({}),
                json!({"content":[text(receipt("failed"))],"isError":true}),
            ),
        ],
    );
    append(
        &path.join("session_index.jsonl"),
        &[json!({"id":"dispatch","thread_name":"Release\nreview\u{001b}\u{0085}\u{202e}"})],
    );
    let ids = [
        "first",
        "second",
        "read-only",
        "quoted",
        "trace",
        "failed",
        "wrong-target",
        "fork",
        "next-day-job",
    ];
    let mut jobs: Vec<_> = ids.into_iter().map(job).collect();
    Resolver::new(path.to_owned()).resolve(&mut jobs);
    assert_eq!(jobs[0].session, "dispatch");
    assert_eq!(jobs[1].session, "dispatch");
    assert_eq!(jobs[0].session_title, "Release review");
    assert!(jobs[2..8].iter().all(|job| job.session.is_empty()));
    assert_eq!(jobs[8].session, "next-day");
    assert_eq!(jobs[8].session_title, "next-day");
}

#[test]
fn pairs_legacy_function_outputs_by_call_id_and_parses_nested_batches() {
    let home = tempfile::tempdir().unwrap();
    let items = json!([
        [{"type":"text","text":receipt("batch-a").to_string()}],
        [{"type":"text","text":receipt("batch-b").to_string()}],
    ]);
    rollout(
        home.path(),
        "15",
        "legacy",
        &[
            meta("legacy"),
            response(
                json!({"type":"function_call","name":"mcp__cospan__cospan_send","call_id":"send"}),
            ),
            response(
                json!({"type":"function_call","name":"mcp__cospan__cospan_wait","call_id":"wait"}),
            ),
            response(
                json!({"type":"function_call_output","call_id":"wait","output":[text(receipt("impersonated"))]}),
            ),
            response(json!({"type":"function_call_output","call_id":"send",
                "output":[{"type":"input_text","text":items.to_string()}]})),
            response(
                json!({"type":"custom_tool_call","namespace":"mcp__cospan","name":"cospan_continue",
                "call_id":"continue","input":"{\"id\":\"previous\"}"}),
            ),
            response(
                json!({"type":"custom_tool_call_output","call_id":"continue","output":[
                    text(receipt("previous")),
                    text(json!({"job_id":"continued","target":"claude","status":"running",
                        "continued_from":"previous","conversation_id":"different-child-thread"})),
                ]}),
            ),
            response(
                json!({"type":"custom_tool_call","name":"exec","call_id":"generic",
                "input":"quoted cospan_send"}),
            ),
            response(json!({"type":"custom_tool_call_output","call_id":"generic",
                "output":[text(receipt("untrusted"))]})),
        ],
    );
    let mut jobs = [
        "batch-a",
        "batch-b",
        "continued",
        "previous",
        "impersonated",
        "untrusted",
    ]
    .map(job);
    Resolver::new(home.path().into()).resolve(&mut jobs);
    for resolved in &jobs[..3] {
        assert_eq!(resolved.session, "legacy");
    }
    assert!(jobs[3..].iter().all(|job| job.session.is_empty()));
}

#[test]
fn refreshes_partial_records_titles_and_new_rollouts() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let old = rollout(path, "15", "old", &[meta("old")]);
    let index = path.join("session_index.jsonl");
    let mut resolver = Resolver::new(path.into());
    let bytes = completed("cospan_send", "partial").to_string();
    let midpoint = bytes.len() / 2;
    let mut file = OpenOptions::new().append(true).open(&old).unwrap();
    file.write_all(b"{malformed}\n").unwrap();
    file.write_all(&bytes.as_bytes()[..midpoint]).unwrap();
    let mut jobs = ["partial", "new"].map(job);
    resolver.resolve(&mut jobs);
    assert!(jobs.iter().all(|job| job.session.is_empty()));

    file.write_all(&bytes.as_bytes()[midpoint..]).unwrap();
    file.write_all(b"\n").unwrap();
    // Ignore a record larger than the line cap and recover at the next newline.
    let new = rollout(path, "15", "new", &[meta("new")]);
    let mut second = OpenOptions::new().append(true).open(&new).unwrap();
    second.write_all(&vec![b'x'; 1024 * 1024]).unwrap();
    resolver.resolve(&mut jobs);
    second.write_all(b"x\n").unwrap();
    append(&new, &[completed("cospan_send", "new")]);
    append(
        &index,
        &[
            json!({"id":"old","thread_name":"Updated","updated_at":"2026-04-15T00:10:00.09Z"}),
            json!({"id":"old","thread_name":"Older","updated_at":"2026-04-15T00:10:00.01Z"}),
        ],
    );
    let mut jobs = ["partial", "new"].map(job);
    resolver.resolve(&mut jobs);
    assert_eq!(jobs[0].session_title, "Updated");
    assert_eq!(jobs[1].session, "new");

    let mut title_replacement = File::create(&index).unwrap();
    let replaced = json!({"id":"old","thread_name":"Replacement"});
    writeln!(title_replacement, "{replaced}").unwrap();
    fs::remove_file(old).unwrap();
    rollout(path, "15", "old", &[meta("old")]);
    let mut jobs = ["partial", "new"].map(job);
    resolver.resolve(&mut jobs);
    assert!(jobs[0].session.is_empty());
    assert_eq!(jobs[1].session, "new");
    assert_eq!(resolver.title("old"), Some("Replacement"));
}

#[test]
fn catalog_includes_recent_zero_job_sessions_and_skips_subagents() {
    let home = tempfile::tempdir().unwrap();
    let now = time::OffsetDateTime::now_utc();
    let day = now.date();
    let directory = home.path().join("sessions").join(format!(
        "{:04}/{:02}/{:02}",
        day.year(),
        u8::from(day.month()),
        day.day()
    ));
    fs::create_dir_all(&directory).unwrap();
    let public = directory.join("rollout-public.jsonl");
    append(&public, &[meta("public")]);
    let stale = directory.join("rollout-stale-rollout.jsonl");
    append(&stale, &[meta("stale-rollout")]);
    File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH))
        .unwrap();
    let child = directory.join("rollout-child.jsonl");
    append(
        &child,
        &[json!({"type":"session_meta","timestamp":CREATED,"payload":{
            "id":"child","session_id":"public","parent_thread_id":"public","timestamp":CREATED
        }})],
    );
    append(
        &home.path().join("session_index.jsonl"),
        &[
            json!({"id":"indexed-old","thread_name":"Old title","cwd":"/old","updated_at":"2020-01-01T00:00:00Z"}),
            json!({"id":"indexed-unknown","thread_name":"Unknown date","cwd":"/unknown"}),
            json!({"id":"stale","thread_name":"Stale lock","updated_at":"2020-01-01T00:00:00Z"}),
        ],
    );

    let locks = home.path().join("thread-writer-locks");
    fs::create_dir_all(&locks).unwrap();
    let live_lock = File::create(locks.join("indexed-old.lock")).unwrap();
    live_lock.lock().unwrap();
    File::create(locks.join("stale.lock")).unwrap();

    let mut resolver = Resolver::new(home.path().into());
    let catalog = resolver.catalog();
    assert!(
        catalog
            .iter()
            .any(|session| session.id == "public" && session.updated > 0)
    );
    assert!(catalog.iter().any(|session| {
        session.id == "indexed-old"
            && session.title == "Old title"
            && session.cwd == "/old"
            && session.live
            && session.updated < 1_600_000_000
    }));
    assert!(catalog.iter().any(|session| {
        session.id == "indexed-unknown" && session.updated == 0 && !session.live
    }));
    assert!(
        catalog
            .iter()
            .any(|session| session.id == "stale" && !session.live)
    );
    assert!(!catalog.iter().any(|session| session.id == "stale-rollout"));
    assert!(!catalog.iter().any(|session| session.id == "child"));
}

#[test]
fn prefers_explicit_ids_and_titled_roots_then_inherits_flow_parents() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let mut child_meta = meta("agent");
    child_meta["payload"]["session_id"] = json!("root");
    child_meta["payload"]["parent_thread_id"] = json!("root");
    rollout(
        path,
        "15",
        "agent",
        &[child_meta, completed("cospan_send", "flow")],
    );
    rollout(
        path,
        "15",
        "one",
        &[meta("one"), completed("cospan_send", "ambiguous")],
    );
    rollout(
        path,
        "15",
        "two",
        &[meta("two"), completed("cospan_send", "ambiguous")],
    );
    append(
        &path.join("session_index.jsonl"),
        &[json!({"id":"root","thread_name":"Root title"})],
    );
    let mut jobs = [
        "grandchild",
        "child",
        "flow",
        "ambiguous",
        "explicit",
        "cycle-a",
        "cycle-b",
    ]
    .map(job);
    jobs[0].parent = "child".into();
    jobs[1].parent = "flow".into();
    jobs[3].parent = "flow".into();
    jobs[4].parent = "flow".into();
    jobs[4].session = "explicit-session".into();
    jobs[5].parent = "cycle-b".into();
    jobs[6].parent = "cycle-a".into();
    let mut resolver = Resolver::new(path.into());
    resolver.resolve(&mut jobs);
    for job in &jobs[..3] {
        assert_eq!(job.session, "root");
        assert_eq!(job.session_title, "Root title");
    }
    assert!(jobs[3].session.is_empty());
    assert_eq!(jobs[4].session, "explicit-session");
    assert!(jobs[5].session.is_empty());
    assert!(jobs[6].session.is_empty());

    fs::remove_file(path.join("session_index.jsonl")).unwrap();
    let mut jobs = [job("flow")];
    resolver.resolve(&mut jobs);
    assert_eq!(jobs[0].session, "agent");
}
