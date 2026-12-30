use super::jsonl::{Cursor, Version};
use crate::data::Job;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

#[derive(Default)]
pub(super) struct Rollout {
    cursor: Cursor,
    records: Records,
}

#[derive(Default)]
struct Records {
    id: String,
    root_id: Option<String>,
    created: Option<OffsetDateTime>,
    calls: HashMap<String, Dispatch>,
    receipts: Vec<Receipt>,
}

struct Dispatch {
    previous: Option<String>,
}

#[derive(PartialEq, Eq)]
pub(super) struct Receipt {
    pub(super) id: String,
    target: Option<String>,
    started: Option<OffsetDateTime>,
    recorded: Option<OffsetDateTime>,
}

impl Receipt {
    pub(super) fn matches(&self, job: &Job) -> bool {
        if self
            .target
            .as_deref()
            .is_some_and(|target| !job.target.is_empty() && target != job.target)
        {
            return false;
        }
        if job.started <= 0 {
            return true;
        }
        if self
            .started
            .is_some_and(|time| time.unix_timestamp().abs_diff(job.started) > 3)
        {
            return false;
        }
        self.recorded.is_none_or(|time| {
            // A detached launch returns immediately. Allow for delayed tool
            // logging and old rollouts with timestamps at second precision.
            let recorded = time.unix_timestamp();
            recorded >= job.started.saturating_sub(5)
                && recorded <= job.started.saturating_add(15 * 60)
        })
    }
}

impl Rollout {
    pub(super) fn refresh(&mut self, path: &Path, version: Version) {
        if self.cursor.replaced(version) {
            *self = Self::default();
        }
        let records = &mut self.records;
        let _ = self.cursor.read(path, version, |line| records.visit(line));
    }

    pub(super) fn id(&self) -> &str {
        &self.records.id
    }

    pub(super) fn root_id(&self) -> Option<&str> {
        self.records.root_id.as_deref()
    }

    pub(super) fn receipts(&self) -> &[Receipt] {
        &self.records.receipts
    }
}

impl Records {
    fn visit(&mut self, line: &[u8]) {
        let Ok(line) = std::str::from_utf8(line) else {
            return;
        };
        // Avoid decoding messages, reasoning, and unrelated tool I/O. Check
        // dispatch calls as well as lines that could contain their receipt.
        if !line.contains("job_id") && !line.contains("cospan_") && !line.contains("session_meta") {
            return;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let payload = &record["payload"];
        if record["type"] == "session_meta" && self.id.is_empty() {
            let Some(id) = string(&payload["id"]).or_else(|| string(&payload["session_id"])) else {
                return;
            };
            self.id = id.to_owned();
            if string(&payload["parent_thread_id"]).is_some() {
                self.root_id = string(&payload["session_id"])
                    .filter(|root| *root != id)
                    .map(str::to_owned);
            }
            self.created =
                timestamp(&payload["timestamp"]).or_else(|| timestamp(&record["timestamp"]));
            return;
        }
        if self.id.is_empty() {
            return;
        }
        let recorded = timestamp(&record["timestamp"]);
        if recorded
            .zip(self.created)
            .is_some_and(|(recorded, created)| recorded < created)
        {
            return;
        }
        match (record["type"].as_str(), payload["type"].as_str()) {
            (Some("event_msg"), Some("item_completed")) => {
                let item = &payload["item"];
                if matches!(item["type"].as_str(), Some("McpToolCall" | "mcp_tool_call"))
                    && item["status"]
                        .as_str()
                        .is_none_or(|status| status.eq_ignore_ascii_case("completed"))
                    && let Some(dispatch) = Dispatch::mcp(item)
                {
                    dispatch.collect(&item["result"], recorded, &mut self.receipts, 0);
                }
            }
            (Some("event_msg"), Some("mcp_tool_call_end")) => {
                if let Some(dispatch) = Dispatch::mcp(&payload["invocation"]) {
                    dispatch.collect(&payload["result"], recorded, &mut self.receipts, 0);
                }
            }
            (Some("response_item"), Some("function_call" | "custom_tool_call")) => {
                if let (Some(call_id), Some(dispatch)) =
                    (string(&payload["call_id"]), Dispatch::response(payload))
                {
                    self.calls.insert(call_id.to_owned(), dispatch);
                }
            }
            (Some("response_item"), Some("function_call_output" | "custom_tool_call_output")) => {
                let Some(call_id) = string(&payload["call_id"]) else {
                    return;
                };
                if let Some(dispatch) = self.calls.remove(call_id) {
                    dispatch.collect(&payload["output"], recorded, &mut self.receipts, 0);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch {
    fn mcp(item: &Value) -> Option<Self> {
        let server = string(&item["server"])?;
        if !matches!(server, "cospan" | "mcp__cospan") {
            return None;
        }
        Self::new(string(&item["tool"])?, &item["arguments"])
    }

    fn response(item: &Value) -> Option<Self> {
        let name = string(&item["name"])?;
        let tool = match string(&item["namespace"]) {
            Some("cospan" | "mcp__cospan") => name,
            None => name.strip_prefix("mcp__cospan__").unwrap_or(name),
            _ => return None,
        };
        let arguments = item.get("arguments").unwrap_or(&item["input"]);
        Self::new(tool, arguments)
    }

    fn new(tool: &str, arguments: &Value) -> Option<Self> {
        let decoded;
        let arguments = if let Some(text) = arguments.as_str() {
            decoded = serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
            &decoded
        } else {
            arguments
        };
        let previous = match tool {
            "cospan_send" => None,
            "cospan_continue" => string(&arguments["id"]),
            "cospan_flow" => {
                if ["list", "info", "trace"].iter().any(|key| {
                    arguments[*key].as_bool() == Some(true) || string(&arguments[*key]).is_some()
                }) || (string(&arguments["flow"]).is_none()
                    && string(&arguments["continue"]).is_none())
                {
                    return None;
                }
                string(&arguments["continue"])
            }
            _ => return None,
        };
        Some(Self {
            previous: previous.map(str::to_owned),
        })
    }

    fn collect(
        &self,
        value: &Value,
        recorded: Option<OffsetDateTime>,
        receipts: &mut Vec<Receipt>,
        depth: usize,
    ) {
        if depth > 12 {
            return;
        }
        match value {
            Value::String(text) => {
                if let Ok(decoded) = serde_json::from_str::<Value>(text) {
                    self.collect(&decoded, recorded, receipts, depth + 1);
                }
            }
            Value::Array(values) => {
                for item in values {
                    self.collect(item, recorded, receipts, depth + 1);
                }
            }
            Value::Object(_) => {
                if value["isError"].as_bool() == Some(true)
                    || value["is_error"].as_bool() == Some(true)
                    || value["success"].as_bool() == Some(false)
                {
                    return;
                }
                if let Some(id) = string(&value["job_id"]) {
                    if self.previous.as_deref() == Some(id)
                        || value["continued_from"].as_str() == Some(id)
                        || value["status"].as_str().is_some_and(|status| {
                            !matches!(
                                status,
                                "running" | "queued" | "pending" | "starting" | "started"
                            )
                        })
                    {
                        return;
                    }
                    let receipt = Receipt {
                        id: id.to_owned(),
                        target: string(&value["target"]).map(str::to_owned),
                        started: timestamp(&value["started_at"]),
                        recorded,
                    };
                    if !receipts.contains(&receipt) {
                        receipts.push(receipt);
                    }
                    return;
                }
                if matches!(
                    value["type"].as_str(),
                    Some("text" | "input_text" | "output_text")
                ) {
                    self.collect(&value["text"], recorded, receipts, depth + 1);
                }
                for field in [
                    "Ok",
                    "content",
                    "structuredContent",
                    "structured_content",
                    "result",
                ] {
                    if let Some(nested) = value.get(field) {
                        self.collect(nested, recorded, receipts, depth + 1);
                    }
                }
            }
            _ => {}
        }
    }
}

pub(super) fn timestamp(value: &Value) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(value.as_str()?, &Rfc3339).ok()
}

fn string(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}
