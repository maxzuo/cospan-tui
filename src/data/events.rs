use super::{clean_text, date, field, first_field, line, open_artifact, value_text};
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use time::OffsetDateTime;

const TAIL_LIMIT: u64 = 512 * 1024;
const RECORD_LIMIT: usize = 160 * 1024;
const MAX_ACTIVITIES: usize = 64;
const MAX_FILES: usize = 50;
const ACTIVITY_TEXT_LIMIT: usize = 2500;
const REPLY_LIMIT: usize = 32 * 1024;

#[derive(Default)]
pub(super) struct Observation {
    pub(super) phase: String,
    activities: Vec<Activity>,
    files: Vec<String>,
    reply: String,
}

struct Activity {
    key: String,
    timestamp: Option<OffsetDateTime>,
    content: Content,
}

enum Content {
    Tool {
        name: String,
        context: String,
        status: &'static str,
    },
    Text(String),
}

impl Activity {
    fn render(&self) -> String {
        match &self.content {
            Content::Tool {
                name,
                context,
                status,
            } if !context.is_empty() => {
                format!("{name} · {status} · {context}")
            }
            Content::Tool { name, status, .. } => format!("{name} · {status}"),
            Content::Text(text) => public_text(text, ACTIVITY_TEXT_LIMIT),
        }
    }
}

pub(super) fn read_events(path: &Path) -> Observation {
    let mut observed = Observation::default();
    let Ok((mut file, len)) = open_artifact(path) else {
        return observed;
    };
    let offset = len.saturating_sub(TAIL_LIMIT);
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return observed;
    }
    let mut tail = Vec::with_capacity((len - offset) as usize);
    if file.take(TAIL_LIMIT).read_to_end(&mut tail).is_err() {
        return observed;
    }
    // Discard a possibly partial first record when the tail starts inside the file.
    let mut records = tail.split(|&byte| byte == b'\n');
    if offset != 0 {
        records.next();
    }
    for raw in records.filter(|line| !line.is_empty() && line.len() <= RECORD_LIMIT) {
        if let Ok(event) = serde_json::from_slice::<Value>(raw) {
            observed.project(&event);
        }
    }
    observed
}

impl Observation {
    fn project(&mut self, event: &Value) {
        match value_text(event, "event") {
            "step_update" => {
                self.agy_step(&event["step_update"], event_time(event));
                return;
            }
            "result" if event["result"].is_object() => {
                let result = &event["result"];
                if !matches!(value_text(result, "status"), "ERROR" | "FAILED")
                    && result["error"].is_null()
                {
                    self.reply = public_text(value_text(result, "response"), REPLY_LIMIT);
                }
                return;
            }
            _ => {}
        }
        let timestamp = event_time(event);
        match value_text(event, "type") {
            "assistant" => self.claude_message(event, timestamp),
            "user" => self.claude_tool_results(event),
            "tool_progress" => {
                let name = field(event, "tool_name", 100);
                let key = field(event, "tool_use_id", 160);
                if !name.is_empty() && self.by_key(&key).is_none() {
                    self.tool(key, name, "running", timestamp, &Value::Null);
                }
            }
            "result"
                if event["is_error"].as_bool() != Some(true)
                    && !value_text(event, "subtype").starts_with("error") =>
            {
                self.reply = public_text(value_text(event, "result"), REPLY_LIMIT);
            }
            "item.started" | "item.updated" | "item.completed" => self.codex_item(event, timestamp),
            _ => {}
        }
    }

    fn agy_step(&mut self, step: &Value, timestamp: Option<OffsetDateTime>) {
        let Some(index) = step["step_index"].as_u64() else {
            return;
        };
        let key = format!("agy:{index}");
        let status = status(value_text(step, "state"));
        match value_text(step, "step_type") {
            "tool" => {
                let info = &step["tool_info"];
                let name = first_field(step, &["tool_name"], 100);
                let name = if name.is_empty() {
                    field(info, "name", 100)
                } else {
                    name
                };
                let params = &info["parameters"];
                self.record_mutation(&name, params);
                self.tool(key, name, status, timestamp, params);
            }
            "agent_response" => {
                self.text(key, value_text(step, "text_delta"), timestamp, true);
            }
            _ => {}
        }
    }

    fn claude_message(&mut self, event: &Value, timestamp: Option<OffsetDateTime>) {
        let Some(blocks) = event["message"]["content"].as_array() else {
            return;
        };
        let msg = value_text(&event["message"], "id");
        for (index, block) in blocks.iter().enumerate() {
            match value_text(block, "type") {
                "text" => {
                    let key = if msg.is_empty() {
                        String::new()
                    } else {
                        format!("claude:{}:{index}", line(msg, 120))
                    };
                    self.text(key, value_text(block, "text"), timestamp, false);
                }
                "tool_use" => {
                    let name = field(block, "name", 100);
                    let id = field(block, "id", 160);
                    let input = &block["input"];
                    self.record_mutation(&name, input);
                    self.tool(id, name, "running", timestamp, input);
                }
                _ => {}
            }
        }
    }

    fn claude_tool_results(&mut self, event: &Value) {
        let Some(blocks) = event["message"]["content"].as_array() else {
            return;
        };
        for block in blocks {
            if value_text(block, "type") != "tool_result" {
                continue;
            }
            let id = field(block, "tool_use_id", 160);
            if let Some(activity) = self.by_key(&id)
                && let Content::Tool { status, .. } = &mut activity.content
            {
                *status = if block["is_error"].as_bool() == Some(true) {
                    "error"
                } else {
                    "done"
                };
            }
        }
    }

    fn codex_item(&mut self, event: &Value, timestamp: Option<OffsetDateTime>) {
        let item = &event["item"];
        let kind = value_text(item, "type");
        let key = field(item, "id", 160);
        let status = match value_text(item, "status") {
            "" if value_text(event, "type") == "item.completed" => "done",
            value => status(value),
        };
        let name = match kind {
            "agent_message" => {
                self.text(key, value_text(item, "text"), timestamp, false);
                return;
            }
            "file_change" => {
                if let Some(changes) = item["changes"].as_array() {
                    for change in changes {
                        add_file(&mut self.files, value_text(change, "path"));
                    }
                }
                "File change".to_owned()
            }
            "command_execution" => "Command".to_owned(),
            "web_search" => "Web search".to_owned(),
            "mcp_tool_call" => {
                let server = field(item, "server", 50);
                let tool = field(item, "tool", 60);
                if server.is_empty() || tool.is_empty() {
                    "MCP tool".to_owned()
                } else {
                    format!("MCP {server}/{tool}")
                }
            }
            "collab_tool_call" => {
                let tool = field(item, "tool", 60);
                if tool.is_empty() {
                    "Agent call".to_owned()
                } else {
                    format!("Agent {tool}")
                }
            }
            _ => return,
        };
        self.tool(key, name, status, timestamp, item);
    }

    fn record_mutation(&mut self, name: &str, input: &Value) {
        if is_mutation(name) {
            add_file(&mut self.files, tool_path(input));
        }
    }

    fn tool(
        &mut self,
        key: String,
        name: String,
        status: &'static str,
        timestamp: Option<OffsetDateTime>,
        input: &Value,
    ) {
        if name.is_empty() {
            return;
        }
        let command = first_string(input, &["command", "CommandLine", "command_line"]);
        let context = match first_string(input, &["description", "Description"]) {
            "" => tool_path(input),
            description => description,
        };
        let context = line(context, 140);
        self.phase = tool_phase(&name, command).to_owned();
        if let Some(old) = self.by_key(&key) {
            if let Content::Tool {
                status: old_status,
                context: old_context,
                ..
            } = &mut old.content
            {
                *old_status = status;
                if !context.is_empty() {
                    *old_context = context;
                }
            }
        } else {
            self.push(Activity {
                key,
                timestamp,
                content: Content::Tool {
                    name,
                    context,
                    status,
                },
            });
        }
    }

    fn text(&mut self, key: String, text: &str, timestamp: Option<OffsetDateTime>, delta: bool) {
        if text.is_empty() {
            return;
        }
        self.phase = "responding".to_owned();
        if let Some(old) = self.by_key(&key)
            && let Content::Text(previous) = &mut old.content
        {
            if !delta {
                previous.clear();
            }
            let remaining = ACTIVITY_TEXT_LIMIT.saturating_sub(previous.len());
            previous.push_str(&text[..text.floor_char_boundary(remaining.min(text.len()))]);
            return;
        }
        let text = &text[..text.floor_char_boundary(ACTIVITY_TEXT_LIMIT.min(text.len()))];
        self.push(Activity {
            key,
            timestamp,
            content: Content::Text(text.to_owned()),
        });
    }

    fn by_key(&mut self, key: &str) -> Option<&mut Activity> {
        if key.is_empty() {
            return None;
        }
        self.activities
            .iter_mut()
            .rev()
            .find(|event| event.key == key)
    }

    fn push(&mut self, activity: Activity) {
        if self.activities.len() == MAX_ACTIVITIES {
            self.activities.remove(0);
        }
        self.activities.push(activity);
    }

    pub(super) fn into_detail(mut self, progress: &Value) -> (String, Vec<String>, String) {
        if let Some(paths) = progress["touched_files"].as_array() {
            for path in paths {
                add_file(&mut self.files, path.as_str().unwrap_or_default());
            }
        }

        let projected = progress_activities(progress);
        let mut activity = self.activities;
        if activity.is_empty() {
            activity = projected;
        } else {
            // Progress is a compact projection of the events. Prefer the event stream when
            // they overlap. Keep snapshot entries from outside the bounded tail.
            let first_timestamp = activity.first().and_then(|first| first.timestamp);
            let last_timestamp = activity.last().and_then(|last| last.timestamp);
            let has_text = activity
                .iter()
                .any(|entry| matches!(entry.content, Content::Text(_)));
            let mut prefix = Vec::new();
            let mut suffix = Vec::new();
            for entry in projected {
                if entry
                    .timestamp
                    .zip(first_timestamp)
                    .is_some_and(|(stamp, first)| stamp < first)
                {
                    prefix.push(entry);
                } else if entry
                    .timestamp
                    .zip(last_timestamp)
                    .is_some_and(|(stamp, last)| stamp > last)
                    || (!has_text && matches!(entry.content, Content::Text(_)))
                {
                    suffix.push(entry);
                }
            }
            prefix.append(&mut activity);
            prefix.append(&mut suffix);
            activity = prefix;
        }

        let mut rendered = Vec::new();
        for entry in activity
            .iter()
            .skip(activity.len().saturating_sub(MAX_ACTIVITIES))
        {
            let text = entry.render();
            if !text.is_empty() {
                rendered.push(text);
            }
        }
        (rendered.join("\n"), self.files, self.reply)
    }
}

fn progress_activities(progress: &Value) -> Vec<Activity> {
    let mut activity = Vec::new();
    if let Some(items) = progress["recent_activities"].as_array() {
        for entry in items.iter().rev().take(MAX_ACTIVITIES).rev() {
            let name = first_field(entry, &["tool", "name"], 100);
            if !name.is_empty() {
                activity.push(Activity {
                    key: String::new(),
                    timestamp: date(&entry["started_at"]).or_else(|| date(&entry["updated_at"])),
                    content: Content::Tool {
                        name,
                        context: String::new(),
                        status: status(value_text(entry, "status")),
                    },
                });
            }
        }
    }
    let latest = &progress["latest_text"];
    let text = if let Some(text) = latest.as_str() {
        public_text(text, ACTIVITY_TEXT_LIMIT)
    } else {
        public_text(value_text(latest, "text"), ACTIVITY_TEXT_LIMIT)
    };
    if !text.is_empty() {
        activity.push(Activity {
            key: String::new(),
            timestamp: date(&latest["updated_at"]),
            content: Content::Text(text),
        });
    }
    if activity.iter().all(|entry| entry.timestamp.is_some()) {
        activity.sort_by_key(|entry| entry.timestamp);
    }
    activity
}

fn first_string<'a>(value: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .map(|key| value_text(value, key))
        .find(|text| !text.is_empty())
        .unwrap_or_default()
}

fn tool_path(input: &Value) -> &str {
    first_string(
        input,
        &["file_path", "notebook_path", "path", "Path", "TargetFile"],
    )
}

fn status(raw: &str) -> &'static str {
    match raw {
        "completed" | "done" | "DONE" | "success" => "done",
        "failed" | "FAILED" | "ERROR" | "error" | "errored" | "declined" => "error",
        "canceled" | "cancelled" | "CANCELED" | "CANCELLED" => "canceled",
        _ => "running",
    }
}

fn event_time(event: &Value) -> Option<OffsetDateTime> {
    ["timestamp", "written_at", "updated_at", "time"]
        .iter()
        .find_map(|key| date(&event[key]))
}

fn is_mutation(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "edit"
            | "write"
            | "delete"
            | "multiedit"
            | "notebookedit"
            | "editnotebook"
            | "notebook_edit"
            | "write_file"
            | "edit_file"
            | "apply_patch"
            | "file_change"
            | "file change"
            | "search_replace"
            | "strreplace"
            | "hashline_edit"
    )
}

fn tool_phase(name: &str, command: &str) -> &'static str {
    if is_mutation(name) {
        return "editing";
    }
    let command_tool = matches!(
        name.to_ascii_lowercase().as_str(),
        "bash" | "shell" | "command" | "run_command" | "run_terminal_cmd"
    );
    let verifying = command_tool
        && command
            .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-')
            .take(32)
            .any(|word| {
                matches!(
                    word,
                    "test"
                        | "tests"
                        | "lint"
                        | "build"
                        | "typecheck"
                        | "type-check"
                        | "check"
                        | "verify"
                        | "validate"
                        | "pytest"
                        | "jest"
                        | "vitest"
                        | "tsc"
                        | "eslint"
                        | "ruff"
                )
            });
    if verifying {
        "verifying"
    } else {
        "investigating"
    }
}

pub(super) fn add_file(files: &mut Vec<String>, path: &str) {
    if files.len() == MAX_FILES || path.is_empty() {
        return;
    }
    let path = clean_text(path, 500).replace(['\n', '\t'], " ");
    if !path.is_empty() && !files.contains(&path) {
        files.push(path);
    }
}

pub(super) fn public_text(text: &str, limit: usize) -> String {
    let text = clean_text(text, limit);
    let lower = text.to_ascii_lowercase();
    let tags = [
        "<thinking>",
        "</thinking>",
        "<reasoning>",
        "</reasoning>",
        "<analysis>",
        "</analysis>",
        "<think>",
        "</think>",
    ];
    let mut search = 0;
    let mut start = 0;
    let mut depth = 0;
    let mut confirmed_public = 0;
    let mut output = String::new();
    while let Some(offset) = lower[search..].find('<') {
        let at = search + offset;
        let Some(tag) = tags.into_iter().find(|tag| lower[at..].starts_with(tag)) else {
            search = at + 1;
            continue;
        };
        if tag.starts_with("</") {
            if depth == 0 {
                // Bounded tails can begin inside a tagged block.
                output.truncate(confirmed_public);
            } else {
                depth -= 1;
                if depth == 0 {
                    confirmed_public = output.len();
                }
            }
        } else {
            if depth == 0 {
                output.push_str(&text[start..at]);
            }
            depth += 1;
        }
        start = at + tag.len();
        search = start;
    }
    if depth == 0 {
        output.push_str(&text[start..]);
    }
    output.trim().to_owned()
}
