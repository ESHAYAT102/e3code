use crate::Subagent;
use crate::auth::time;
use crate::state::{item_status, strval, values};
use serde_json::Value;

pub(crate) fn id(agent: &Value) -> Option<&str> {
    agent["subagentId"]
        .as_str()
        .or_else(|| agent["id"].as_str())
}

pub(crate) fn active(agent: &Value) -> bool {
    matches!(strval(&agent["status"]), "pending" | "running" | "waiting")
}

pub(crate) fn render(agent: &Value, item: Option<&Value>) -> Option<Subagent> {
    let field = |key: &str| {
        agent
            .get(key)
            .or_else(|| item.and_then(|item| item.get(key)))
    };
    let text = |key| {
        field(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
    };
    let date = |key| field(key).and_then(time);
    let title = item
        .and_then(|item| item["title"].as_str())
        .filter(|title| !title.trim().is_empty())
        .or_else(|| text("title"))
        .map(str::to_owned)
        .or_else(|| text("prompt").map(prompt_title))
        .unwrap_or_else(|| "Subagent".into());
    Some(Subagent {
        id: id(agent)?.into(),
        title,
        driver: text("driver").unwrap_or_default().into(),
        status: field("status").map(item_status).unwrap_or_default(),
        started_at: date("startedAt"),
        completed_at: date("completedAt"),
        thread_id: text("childThreadId").map(str::to_owned),
    })
}

fn prompt_title(prompt: &str) -> String {
    let prompt = prompt.trim();
    if prompt.encode_utf16().count() <= 80 {
        return prompt.into();
    }
    let mut units = 0;
    let mut truncated: String = prompt
        .chars()
        .take_while(|ch| {
            units += ch.len_utf16();
            units <= 77
        })
        .collect();
    truncated.push_str("...");
    truncated
}

pub(crate) fn parent_thread(thread: &Value) -> Option<&str> {
    let lineage = &thread["lineage"];
    (lineage["relationshipToParent"] == "subagent")
        .then(|| lineage["parentThreadId"].as_str())
        .flatten()
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StopTarget {
    pub parent_id: String,
    pub run_id: String,
    pub id: String,
    pub app_owned: bool,
}

pub(crate) fn stop_targets<'a>(
    agents: impl Iterator<Item = &'a Value>,
    parent_id: &str,
    child_id: &str,
) -> Vec<StopTarget> {
    let mut targets: Vec<_> = agents
        .filter(|agent| agent["childThreadId"] == child_id && active(agent))
        .filter_map(|agent| {
            let origin = agent["origin"].as_str()?;
            if !matches!(origin, "app_owned" | "provider_native") {
                return None;
            }
            Some(StopTarget {
                parent_id: parent_id.into(),
                run_id: agent["runId"].as_str()?.into(),
                id: id(agent)?.into(),
                app_owned: origin == "app_owned",
            })
        })
        .collect();
    targets.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    targets.dedup_by(|a, b| a.id == b.id);
    targets
}

fn is_delegate_tool(tool: &str) -> bool {
    let tool = tool.trim();
    let tool = tool
        .strip_suffix(" completed")
        .or_else(|| tool.strip_suffix(" complete"))
        .map_or(tool, str::trim_end);
    let Some(prefix) = tool.strip_suffix("delegate_task") else {
        return false;
    };
    if prefix.is_empty() {
        return true;
    }
    let name = prefix.trim_end_matches(|ch: char| "_.-:/ ·".contains(ch));
    if name == prefix {
        return false;
    }
    let prefix = name.to_ascii_lowercase();
    matches!(
        prefix.as_str(),
        "t3-code"
            | "t3_code"
            | "t3code"
            | "t3 code"
            | "t3-code-direct"
            | "t3_code_direct"
            | "mcp__t3-code"
            | "mcp__t3_code"
            | "mcp__t3code"
            | "mcp__t3-code-direct"
            | "mcp__t3_code_direct"
            | "mcp_t3-code"
            | "mcp_t3_code"
            | "mcp_t3code"
    ) || prefix.starts_with("t3-code-")
}

const TERMINAL_OUTPUT: &str = "\nCommand output:\n";

/// Return the task ID in a successful delegate's compact or provider-wrapped response.
pub(crate) fn delegated_task(item: &Value) -> Option<String> {
    if item["type"] != "dynamic_tool"
        || !matches!(strval(&item["status"]), "running" | "completed")
        || !is_delegate_tool(strval(&item["toolName"]))
    {
        return None;
    }
    result_task(&item["output"], 0, &mut 16_384).ok().flatten()
}

fn result_task(value: &Value, depth: usize, budget: &mut usize) -> Result<Option<String>, ()> {
    if depth > 4 {
        return Err(());
    }
    if let Some(text) = value.as_str() {
        return result_text(text, depth, budget);
    }
    if value.is_array() {
        if values(value).count() > 32 {
            return Err(());
        }
        let mut task = None;
        for block in values(value) {
            let text = &block["text"];
            let next = result_task(text.get("text").unwrap_or(text), depth + 1, budget)?;
            task = task.or(next);
        }
        return Ok(task);
    }
    if value["isError"] == true
        || value["is_error"] == true
        || value["_tag"] == "OrchestratorMcpFailure"
        || !value["error"].is_null()
    {
        return Err(());
    }
    if let Some(content) = ["structuredContent", "content"]
        .iter()
        .filter_map(|key| value.get(key))
        .find(|content| !content.is_null())
    {
        return result_task(content, depth + 1, budget);
    }
    if let Some((_, text)) = strval(&value["output"]).split_once(TERMINAL_OUTPUT) {
        return result_text(text, depth, budget);
    }
    Ok(value["taskId"]
        .as_str()
        .filter(|id| !id.trim().is_empty() && id.encode_utf16().count() <= 256)
        .map(str::to_owned))
}

fn result_text(text: &str, depth: usize, budget: &mut usize) -> Result<Option<String>, ()> {
    *budget = budget.checked_sub(text.len()).ok_or(())?;
    match serde_json::from_str(text) {
        Ok(decoded) => result_task(&decoded, depth + 1, budget),
        Err(_) => Ok(None),
    }
}
