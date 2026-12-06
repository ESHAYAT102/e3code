use crate::auth::{now, time};
use crate::citations::{ResponseSubagents, label, segments};
use crate::subagents::{self, StopTarget};
use crate::*;
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

pub(crate) fn values(value: &Value) -> impl DoubleEndedIterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

pub(crate) fn strval(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
pub(crate) fn string(value: &Value) -> String {
    strval(value).to_owned()
}
pub(crate) fn optional(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

pub(crate) fn encode_model(model: &ModelSelection) -> Value {
    let mut value = json!({"instanceId":model.instance_id,"model":model.model});
    if !model.options.is_empty() {
        value["options"] = json!(
            model
                .options
                .iter()
                .map(|(id, value)| json!({"id":id,"value":value}))
                .collect::<Vec<_>>()
        );
    }
    value
}

fn model(value: &Value) -> ModelSelection {
    let options = if let Some(map) = value["options"].as_object() {
        map.iter()
            .map(|(id, value)| (id.clone(), value.clone()))
            .collect()
    } else {
        values(&value["options"])
            .filter_map(|option| Some((option["id"].as_str()?.to_owned(), option["value"].clone())))
            .collect()
    };
    ModelSelection {
        instance_id: optional(&value["instanceId"]).unwrap_or_else(|| string(&value["provider"])),
        model: string(&value["model"]),
        options,
    }
}

/// The card a turn item still waits on, if it is one.
fn input_request(item: &Value) -> Option<InputRequest> {
    let pending = |key: &str| item[key] == "pending";
    let kind = match item["type"].as_str()? {
        "secret_request" if pending("secretStatus") => {
            let label = string(&item["label"]);
            let mut fields: Vec<SecretField> = values(&item["fields"])
                .map(|field| SecretField {
                    name: string(&field["name"]),
                    label: string(&field["label"]),
                    placeholder: string(&field["placeholder"]),
                    secret: field["secret"] != false,
                })
                .collect();
            if fields.is_empty() {
                fields.push(SecretField {
                    name: String::new(),
                    label: label.clone(),
                    placeholder: optional(&item["placeholder"])
                        .unwrap_or_else(|| "Paste the secret".into()),
                    secret: true,
                });
            }
            RequestKind::Secret {
                label,
                reason: string(&item["reason"]),
                url: optional(&item["url"]),
                file: item["delivery"] == "file",
                fields,
            }
        }
        "link_request" if pending("linkStatus") => RequestKind::Link {
            url: optional(&item["url"]),
            reason: string(&item["reason"]),
            access: optional(&item["requestedAccess"])
                .unwrap_or_else(|| "approval-required".into()),
        },
        "handoff_request" if pending("handoffStatus") => RequestKind::Handoff {
            label: string(&item["label"]),
        },
        "feedback_request" if pending("feedbackStatus") => {
            let preview = &item["preview"];
            RequestKind::Feedback {
                report: [
                    ("Kind", "kind"),
                    ("About", "subject"),
                    ("Expected", "expected"),
                    ("Happened", "actual"),
                    ("Did instead", "workaround"),
                ]
                .into_iter()
                .filter_map(|(name, key)| Some((name.to_string(), optional(&preview[key])?)))
                .collect(),
                has_conversation: !item["conversationTrace"].is_null(),
            }
        }
        _ => return None,
    };
    Some(InputRequest {
        id: string(&item["id"]),
        kind,
    })
}

pub(crate) fn project(value: &Value) -> Project {
    Project {
        id: string(&value["id"]),
        environment: String::new(),
        title: string(&value["title"]),
        root: string(&value["workspaceRoot"]),
        default_model: (!value["defaultModelSelection"].is_null())
            .then(|| model(&value["defaultModelSelection"])),
    }
}

pub(crate) fn listed(thread: &Value) -> bool {
    thread["lineage"]["relationshipToParent"] != "subagent"
        && thread["lineage"]["sideChat"] != true
        && thread["lineage"]["workflowStep"] != true
        && thread["deletedAt"].is_null()
}

fn activity(thread: &Value) -> i64 {
    [
        "latestUserMessageAt",
        "latestRunRequestedAt",
        "latestRunStartedAt",
        "latestRunCompletedAt",
    ]
    .iter()
    .filter_map(|key| time(&thread[*key]))
    .max()
    .or_else(|| time(&thread["updatedAt"]))
    .unwrap_or_default()
}

fn fresh_request(thread: &Value) -> bool {
    let request = &thread["pendingRuntimeRequest"];
    let snoozed = time(&thread["snoozedAt"]);
    (!request.is_null()
        && (request["kind"] != "user_input"
            || time(&request["createdAt"])
                .zip(snoozed)
                .is_none_or(|(request, snoozed)| request > snoozed)))
        || thread["pendingGuestMessageCount"]
            .as_u64()
            .unwrap_or_default()
            > 0
        || (thread["status"] == "failed"
            && snoozed.is_none_or(|snoozed| {
                time(&thread["latestRunCompletedAt"]).is_some_and(|failed| failed > snoozed)
            }))
}

pub(crate) fn summary(thread: &Value, at: i64) -> ThreadSummary {
    let pending = &thread["pendingRuntimeRequest"];
    let status = if !pending.is_null() {
        if pending["kind"] == "user_input" {
            ThreadStatus::NeedsInput
        } else {
            ThreadStatus::NeedsApproval
        }
    } else {
        match thread["activityRunStatus"]
            .as_str()
            .unwrap_or_else(|| strval(&thread["status"]))
        {
            "preparing" | "queued" | "starting" => ThreadStatus::Queued,
            "running" | "waiting" => ThreadStatus::Working,
            "failed" => ThreadStatus::Failed,
            _ => {
                let queued = time(&thread["latestUserMessageAt"]).is_some_and(|message| {
                    at.abs_diff(message) <= 120_000
                        && [
                            "latestRunRequestedAt",
                            "latestRunStartedAt",
                            "latestRunCompletedAt",
                        ]
                        .iter()
                        .all(|key| time(&thread[*key]).is_none_or(|run| run < message))
                });
                if queued {
                    ThreadStatus::Queued
                } else {
                    ThreadStatus::Idle
                }
            }
        }
    };
    let completed = time(&thread["latestRunCompletedAt"]);
    let visited = time(&thread["lastVisitedAt"]);
    let settled = thread["settledOverride"] == "settled";
    let wake = time(&thread["snoozedUntil"]);
    let early = fresh_request(thread);
    let woke = if early {
        time(&pending["createdAt"])
            .or(completed)
            .or_else(|| time(&thread["updatedAt"]))
    } else {
        wake.filter(|wake| *wake <= at)
    };
    let unseen_wake = !settled
        && woke.is_some_and(|woke| {
            visited.is_none_or(|visit| visit < woke)
                && completed.is_none_or(|completion| completion < woke)
        });
    let unseen_run = !matches!(strval(&thread["status"]), "interrupted" | "cancelled")
        && completed
            .zip(visited)
            .is_some_and(|(done, seen)| done > seen);
    ThreadSummary {
        id: string(&thread["id"]),
        project_id: string(&thread["projectId"]),
        title: string(&thread["title"]),
        status,
        unread: unseen_run || unseen_wake,
        pinned: !thread["pinnedAt"].is_null(),
        settled,
        snoozed_until: wake.filter(|wake| *wake > at && !early),
        archived: !thread["archivedAt"].is_null(),
        activity_at: activity(thread),
        model: model(&thread["modelSelection"]),
        runtime_mode: serde_json::from_value(thread["runtimeMode"].clone()).unwrap_or_default(),
        plan_mode: thread["interactionMode"] == "plan",
        branch: optional(&thread["branch"]),
        worktree_path: optional(&thread["worktreePath"]),
        auto_settle: thread["autoSettleDisabledAt"].is_null(),
        has_completed_run: completed.is_some(),
    }
}

fn active_key(thread: &Value) -> String {
    if let Some(key) = thread["activeOrderKey"].as_str() {
        return key.to_owned();
    }
    const MAX: i64 = 26_i64.pow(10) - 1;
    let anchor = time(&thread["createdAt"])
        .unwrap_or_default()
        .max(time(&thread["unsettledAt"]).unwrap_or_default());
    let mut value = MAX - anchor.clamp(0, MAX);
    let mut key = *b"0aaaaaaaaaan";
    for index in (1..=10).rev() {
        key[index] = b'a' + (value % 26) as u8;
        value /= 26;
    }
    String::from_utf8(key.to_vec()).expect("ASCII order key")
}

pub(crate) fn sidebar<'a>(rows: impl Iterator<Item = &'a Value>, at: i64) -> Sidebar {
    let mut pinned = Vec::new();
    let mut active = Vec::new();
    let mut snoozed = Vec::new();
    let mut settled = Vec::new();
    for thread in rows.filter(|thread| listed(thread) && thread["archivedAt"].is_null()) {
        let row = summary(thread, at);
        if let Some(wake) = row.snoozed_until {
            snoozed.push((wake, row));
        } else if row.settled {
            settled.push((
                Reverse(time(&thread["settledAt"]).unwrap_or(row.activity_at)),
                row,
            ));
        } else if row.pinned {
            pinned.push((
                thread["pinOrderKey"].as_str(),
                Reverse(time(&thread["createdAt"]).unwrap_or_default()),
                row,
            ));
        } else {
            active.push((active_key(thread), row));
        }
    }
    active.sort_unstable_by(|a, b| (&a.0, &a.1.id).cmp(&(&b.0, &b.1.id)));
    settled.sort_unstable_by(|a, b| (a.0, &a.1.id).cmp(&(b.0, &b.1.id)));
    snoozed.sort_unstable_by(|a, b| (a.0, &a.1.id).cmp(&(b.0, &b.1.id)));
    pinned.sort_unstable_by(|a, b| match (a.0, b.0) {
        (Some(left), Some(right)) => left.cmp(right).then_with(|| a.2.id.cmp(&b.2.id)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => (a.1, &a.2.id).cmp(&(b.1, &b.2.id)),
    });
    Sidebar {
        active: active.into_iter().map(|(_, row)| row).collect(),
        settled: settled.into_iter().map(|(_, row)| row).collect(),
        snoozed: snoozed.into_iter().map(|(_, row)| row).collect(),
        pinned: pinned.into_iter().map(|(_, _, row)| row).collect(),
    }
}

fn catalog_names<'a>(
    entries: impl Iterator<Item = &'a Value>,
    description: impl Fn(&'a Value) -> &'a str,
) -> Vec<Named> {
    let mut seen = HashSet::new();
    entries
        .filter_map(|entry| {
            let name = entry["name"].as_str()?;
            seen.insert(name).then(|| Named {
                name: name.to_owned(),
                description: description(entry).to_owned(),
            })
        })
        .collect()
}

pub(crate) fn skills(raw: &Value) -> Vec<Named> {
    catalog_names(
        values(raw).filter(|skill| skill["enabled"] != false && skill["userInvocable"] != false),
        |skill| {
            skill["shortDescription"]
                .as_str()
                .unwrap_or_else(|| strval(&skill["description"]))
        },
    )
}

pub(crate) fn slash_commands(raw: &Value) -> Vec<Named> {
    catalog_names(values(raw), |command| strval(&command["description"]))
}

pub(crate) fn providers(raw: &Value) -> Vec<Provider> {
    values(raw)
        .filter(|provider| provider["enabled"] != false)
        .map(|provider| Provider {
            instance_id: string(&provider["instanceId"]),
            driver: string(&provider["driver"]),
            name: optional(&provider["displayName"])
                .unwrap_or_else(|| string(&provider["instanceId"])),
            status: string(&provider["status"]),
            version: string(&provider["version"]),
            models: values(&provider["models"])
                .map(|model| Model {
                    slug: string(&model["slug"]),
                    name: string(&model["name"]),
                    options: values(&model["capabilities"]["optionDescriptors"])
                        .map(|descriptor| ModelOption {
                            id: string(&descriptor["id"]),
                            label: string(&descriptor["label"]),
                            choices: if descriptor["type"] == "boolean" {
                                let default = descriptor["currentValue"].as_bool().unwrap_or(false);
                                vec![
                                    (json!(false), "Off".into(), !default),
                                    (json!(true), "On".into(), default),
                                ]
                            } else {
                                values(&descriptor["options"])
                                    .map(|choice| {
                                        (
                                            choice["id"].clone(),
                                            string(&choice["label"]),
                                            choice["isDefault"] == true,
                                        )
                                    })
                                    .collect()
                            },
                        })
                        .collect(),
                })
                .collect(),
            skills: skills(&provider["skills"]),
            slash_commands: slash_commands(&provider["slashCommands"]),
        })
        .collect()
}

#[derive(Default)]
pub(crate) struct Shell {
    pub projects: BTreeMap<String, Value>,
    pub threads: HashMap<String, Value>,
    sequence: Option<u64>,
}

impl Shell {
    pub fn sequence(&self) -> Option<u64> {
        self.sequence
    }
    pub fn apply(&mut self, mut frame: Value) -> (bool, bool) {
        if frame["kind"] == "snapshot" {
            let enrichment = frame["resolvedRepositoryIdentityRoots"].is_array();
            let snapshot = &mut frame["snapshot"];
            if enrichment {
                for (id, incoming) in records(snapshot["projects"].take()) {
                    if let Some(current) = self.projects.get_mut(&id)
                        && current["workspaceRoot"] == incoming["workspaceRoot"]
                    {
                        current["repositoryIdentity"] = incoming["repositoryIdentity"].clone();
                    }
                }
                return (true, false);
            }
            self.sequence = snapshot["snapshotSequence"].as_u64();
            self.projects = records(snapshot["projects"].take()).into_iter().collect();
            self.threads = records(snapshot["threads"].take());
            self.threads
                .extend(records(snapshot["archivedThreads"].take()));
            return (true, true);
        }
        let sequence = frame["sequence"].as_u64();
        if sequence <= self.sequence {
            return (false, false);
        }
        self.sequence = sequence;
        match strval(&frame["kind"]) {
            "project.updated" => {
                let project = frame["project"].take();
                self.projects.insert(string(&project["id"]), project);
                (true, false)
            }
            "project.removed" => {
                self.projects.remove(strval(&frame["projectId"]));
                (true, false)
            }
            "thread.updated" => {
                upsert(&mut self.threads, frame["thread"].take());
                (false, true)
            }
            "thread.removed" => {
                let id = strval(&frame["threadId"]);
                // Archive transitions can send the new location before removing the old one.
                if self.threads.get(id).is_some_and(|thread| {
                    (!thread["archivedAt"].is_null()) == (frame["location"] == "archive")
                }) {
                    self.threads.remove(id);
                    return (false, true);
                }
                (false, false)
            }
            _ => (false, false),
        }
    }
}

fn records(raw: Value) -> HashMap<String, Value> {
    let mut map = HashMap::new();
    if let Value::Array(entries) = raw {
        for entry in entries {
            upsert(&mut map, entry);
        }
    }
    map
}

fn upsert(map: &mut HashMap<String, Value>, entry: Value) {
    if let Some(id) = entry["id"].as_str() {
        map.insert(id.to_owned(), entry);
    }
}

struct Row {
    visibility: String,
    source: String,
    item: Value,
    rendered: Option<Item>,
    delegated_task: Option<String>,
}

impl Row {
    fn new(item: Value, source: String, visibility: String) -> Self {
        let rendered = render(&item);
        let delegated_task = subagents::delegated_task(&item);
        Self {
            visibility,
            source,
            item,
            rendered,
            delegated_task,
        }
    }

    fn projected(mut value: Value) -> Self {
        let item = value["item"].take();
        Self::new(
            item,
            string(&value["sourceThreadId"]),
            string(&value["visibility"]),
        )
    }
}

#[derive(Default)]
pub(crate) struct Detail {
    thread: Value,
    runs: HashMap<String, Value>,
    attempts: HashMap<String, Value>,
    messages: HashMap<String, Value>,
    requests: HashMap<String, Value>,
    turns: HashMap<String, Value>,
    nodes: HashMap<String, Value>,
    provider_sessions: HashMap<String, Value>,
    provider_threads: HashMap<String, Value>,
    subagents: HashMap<String, Value>,
    checkpoints: HashMap<String, Value>,
    transfers: HashMap<String, Value>,
    rows: Vec<Row>,
    // Retain metadata for requests and compactions outside the conversation window.
    auxiliary: HashMap<String, Value>,
    sequence: Option<u64>,
    pub cursor: Option<String>,
    pub has_earlier: bool,
    latest_ordinal: Option<u64>,
}

impl Detail {
    pub fn sequence(&self) -> Option<u64> {
        self.sequence
    }
    pub fn ready(&self) -> bool {
        self.sequence.is_some()
    }

    pub fn title(&self, id: &str) -> Option<&str> {
        (self.thread["id"] == id)
            .then(|| self.thread["title"].as_str())
            .flatten()
    }

    pub fn thread_record(&self, id: &str) -> Option<&Value> {
        (self.thread["id"] == id).then_some(&self.thread)
    }

    pub fn subagent_stop_targets(&self, child_id: &str) -> Vec<StopTarget> {
        let Some(parent_id) = self.thread["id"].as_str() else {
            return Vec::new();
        };
        subagents::stop_targets(self.subagent_records().into_values(), parent_id, child_id)
    }

    pub fn apply(&mut self, mut frame: Value) -> bool {
        if frame["kind"] == "snapshot" {
            let sequence = frame["snapshotSequence"].as_u64();
            let projection = &mut frame["projection"];
            let rows = projection["visibleTurnItems"]
                .take()
                .as_array_mut()
                .map(std::mem::take)
                .unwrap_or_default()
                .into_iter()
                .map(Row::projected)
                .collect::<Vec<_>>();
            *self = Self {
                sequence,
                thread: projection["thread"].take(),
                runs: records(projection["runs"].take()),
                attempts: records(projection["attempts"].take()),
                messages: records(projection["messages"].take()),
                requests: records(projection["runtimeRequests"].take()),
                turns: records(projection["providerTurns"].take()),
                nodes: records(projection["nodes"].take()),
                provider_sessions: records(projection["providerSessions"].take()),
                provider_threads: records(projection["providerThreads"].take()),
                subagents: records(projection["subagents"].take()),
                checkpoints: records(projection["checkpoints"].take()),
                transfers: records(projection["contextTransfers"].take()),
                auxiliary: records(projection["turnItems"].take()),
                rows,
                ..Self::default()
            };
            self.cursor = optional(&frame["historyCursor"]);
            self.has_earlier = frame["hasMoreHistory"] == true;
            self.latest_ordinal = frame["latestLocalTurnOrdinal"].as_u64();
            return true;
        }
        let sequence = frame["sequence"].as_u64();
        if self.sequence.is_none() || sequence <= self.sequence {
            return false;
        }
        self.sequence = sequence;
        let event = &mut frame["event"];
        let event_type = string(&event["type"]);
        let mut payload = event["payload"].take();
        match event_type.as_str() {
            "run.created" | "run.updated" => {
                let id = string(&payload["id"]);
                let released = payload["status"] != "queued"
                    && self
                        .runs
                        .get(&id)
                        .is_some_and(|run| run["status"] == "queued");
                upsert(&mut self.runs, payload);
                if released {
                    let inputs: Vec<_> = self
                        .auxiliary
                        .values()
                        .filter(|item| item["runId"] == id && item["inputIntent"] == "queued_turn")
                        .cloned()
                        .collect();
                    for input in inputs {
                        self.turn_item(input, false);
                    }
                }
            }
            "run-attempt.created" | "run-attempt.updated" => upsert(&mut self.attempts, payload),
            "message.updated" => upsert(&mut self.messages, payload),
            "runtime-request.updated" => upsert(&mut self.requests, payload),
            "node.updated" => upsert(&mut self.nodes, payload),
            "subagent.updated" => upsert(&mut self.subagents, payload),
            "provider-session.attached" | "provider-session.updated" => {
                upsert(&mut self.provider_sessions, payload)
            }
            "provider-session.detached" => {
                self.provider_sessions
                    .remove(strval(&payload["providerSessionId"]));
            }
            "provider-thread.updated" => {
                let placeholder = payload["status"] == "not_loaded"
                    && payload["firstRunOrdinal"].is_null()
                    && payload["nativeThreadRef"].is_null()
                    && payload["providerSessionId"].is_null();
                if payload["appThreadId"] == self.thread["id"] && !placeholder {
                    self.thread["activeProviderThreadId"] = payload["id"].clone();
                }
                upsert(&mut self.provider_threads, payload);
            }
            "provider-turn.updated" => {
                if payload["tokenUsage"].is_null()
                    && let Some(old) = self
                        .turns
                        .get(strval(&payload["id"]))
                        .and_then(|old| old.get("tokenUsage"))
                {
                    payload["tokenUsage"] = old.clone();
                }
                upsert(&mut self.turns, payload);
            }
            "checkpoint.captured" => upsert(&mut self.checkpoints, payload),
            "context-transfer.created" | "context-transfer.updated" => {
                upsert(&mut self.transfers, payload)
            }
            "turn-item.updated" => self.turn_item(payload, true),
            "thread.visit-recorded" => {
                self.thread["lastVisitedAt"] = payload["lastVisitedAt"].take()
            }
            kind if kind.starts_with("thread.") && payload["id"] == self.thread["id"] => {
                self.thread = payload
            }
            _ => return false,
        }
        true
    }

    fn turn_item(&mut self, mut item: Value, check_window: bool) {
        let id = string(&item["id"]);
        let index = self
            .rows
            .iter()
            .rposition(|row| row.item["id"] == id && row.visibility == "local");
        let ordinal = item["ordinal"].as_u64().unwrap_or_default();
        let partial = check_window
            && self.has_earlier
            && index.is_none()
            && self.latest_ordinal.is_some_and(|latest| ordinal <= latest);
        let prior = index
            .map(|index| &self.rows[index].item)
            .or_else(|| self.auxiliary.get(&id));
        for (marker, body) in [("textOmitted", "text"), ("filesOmitted", "files")] {
            if item[marker] == true {
                let source = match marker {
                    "textOmitted" => self.messages.get(strval(&item["messageId"])),
                    _ => self.checkpoints.get(strval(&item["checkpointId"])),
                };
                if let Some(value) = source
                    .and_then(|row| row.get(body))
                    .or_else(|| prior.and_then(|row| row.get(body)))
                {
                    item[body] = value.clone();
                }
            }
        }
        if item["inputIntent"] == "queued_turn"
            || item["type"] == "subagent" && (partial || self.auxiliary.contains_key(&id))
            || matches!(
                strval(&item["type"]),
                "approval_request"
                    | "user_input_request"
                    | "compaction"
                    | "run_interrupt_request"
                    | "secret_request"
                    | "link_request"
                    | "handoff_request"
                    | "feedback_request"
            )
        {
            upsert(&mut self.auxiliary, item.clone());
        }
        if partial
            && !self
                .runs
                .get(strval(&item["runId"]))
                .is_some_and(|run| live(run) || run["status"] == "queued")
        {
            return;
        }
        let row = Row::new(item, string(&self.thread["id"]), "local".into());
        if let Some(index) = index {
            if self.rows[index].item["ordinal"] == row.item["ordinal"] {
                self.rows[index] = row;
                return;
            }
            self.rows.remove(index);
        }
        let insert = self
            .rows
            .iter()
            .position(|other| {
                other.visibility == "local"
                    && (
                        other.item["ordinal"].as_u64().unwrap_or_default(),
                        strval(&other.item["id"]),
                    ) > (ordinal, &id)
            })
            .unwrap_or(self.rows.len());
        self.rows.insert(insert, row);
    }

    pub fn add_history(&mut self, mut page: Value) {
        let known: HashSet<_> = self
            .rows
            .iter()
            .map(|row| (row.source.as_str(), strval(&row.item["id"])))
            .collect();
        let mut earlier = page["items"]
            .as_array_mut()
            .map(std::mem::take)
            .unwrap_or_default()
            .into_iter()
            .map(Row::projected)
            .filter(|row| !known.contains(&(row.source.as_str(), strval(&row.item["id"]))))
            .collect::<Vec<_>>();
        earlier.append(&mut self.rows);
        self.rows = earlier;
        self.cursor = optional(&page["nextCursor"]);
        self.has_earlier = page["hasMoreHistory"] == true && self.cursor.is_some();
    }

    fn visible(&self, row: &Row) -> bool {
        if row.visibility != "local" {
            return true;
        }
        let item = &row.item;
        if let Some(run) = self.runs.get(strval(&item["runId"])) {
            if run["status"] == "rolled_back" {
                return false;
            }
            if item["type"] == "user_message"
                && item["inputIntent"] == "queued_turn"
                && (run["status"] == "queued"
                    || run["status"] == "cancelled" && run["startedAt"].is_null())
            {
                return false;
            }
        }
        item["type"] != "run_interrupt_result"
            || !self.attempts.values().any(|attempt| {
                attempt["runId"] == item["runId"]
                    && attempt["rootNodeId"] == item["nodeId"]
                    && attempt["status"] == "superseded"
            })
            || self.auxiliary.values().any(|request| {
                request["type"] == "run_interrupt_request"
                    && request["runId"] == item["runId"]
                    && request["status"] != "cancelled"
            })
    }

    pub fn active_run(&self) -> Option<&str> {
        self.runs
            .values()
            .filter(|run| live(run))
            .max_by_key(|run| run["ordinal"].as_u64())
            .and_then(|run| run["id"].as_str())
    }

    fn subagent_records(&self) -> HashMap<&str, &Value> {
        let mut agents = HashMap::new();
        for item in self.auxiliary.values().chain(
            self.rows
                .iter()
                .filter(|row| row.visibility == "local")
                .map(|row| &row.item),
        ) {
            if item["type"] == "subagent"
                && let Some(id) = subagents::id(item)
            {
                let current = agents.entry(id).or_insert(item);
                if time(&item["updatedAt"]) >= time(&current["updatedAt"]) {
                    *current = item;
                }
            }
        }
        agents.extend(
            self.subagents
                .iter()
                .map(|(id, agent)| (id.as_str(), agent)),
        );
        agents
    }

    fn running_subagents(&self, shell: Option<&Value>) -> Vec<Subagent> {
        let records = self.subagent_records();
        let mut known_tasks = HashSet::new();
        let mut known_children = HashSet::new();
        let mut agents = Vec::new();
        for (id, agent) in records {
            known_tasks.insert(id);
            for reference in ["nativeTaskRef", "nativeItemRef"] {
                known_tasks.extend(agent[reference]["nativeId"].as_str());
            }
            known_children.extend(agent["childThreadId"].as_str());
            if subagents::active(agent)
                && !self
                    .runs
                    .get(strval(&agent["runId"]))
                    .is_some_and(|run| run["status"] == "rolled_back")
                && let Some(view) = subagents::render(agent, None)
            {
                agents.push(view);
            }
        }
        // Providers can report background subagents before a corresponding record exists.
        for task in shell
            .into_iter()
            .flat_map(|thread| values(&thread["pendingBackgroundTasks"]))
        {
            if task["kind"] != "subagent" {
                continue;
            }
            let Some(id) = task["taskId"].as_str() else {
                continue;
            };
            let child = task["childThreadId"].as_str();
            if known_tasks.contains(id) || child.is_some_and(|id| known_children.contains(id)) {
                continue;
            }
            agents.push(Subagent {
                id: id.into(),
                title: optional(&task["description"]).unwrap_or_else(|| "Subagent".into()),
                status: ItemStatus::Running,
                thread_id: child.map(str::to_owned),
                ..Subagent::default()
            });
        }

        // A child can receive several tasks. Show its latest active task once.
        agents.sort_unstable_by(|a, b| {
            b.started_at
                .cmp(&a.started_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut children = HashSet::new();
        agents.retain(|agent| {
            agent
                .thread_id
                .as_ref()
                .is_none_or(|id| children.insert(id.clone()))
        });
        agents
    }

    fn usage_limit_resume(&self) -> Option<UsageLimitResume> {
        let run = self
            .runs
            .values()
            .filter(|run| !run["startedAt"].is_null() && run["status"] != "rolled_back")
            .max_by_key(|run| run["ordinal"].as_u64())?;
        if run["status"] != "failed" {
            return None;
        }
        let root = self
            .attempts
            .get(strval(&run["activeAttemptId"]))
            .and_then(|attempt| attempt["rootNodeId"].as_str())
            .or_else(|| run["rootNodeId"].as_str());
        let failure = &self.rows.iter().rev().map(|row| &row.item).find(|item| {
            item["type"] == "error"
                && item["runId"] == run["id"]
                && root.is_none_or(|root| item["nodeId"] == root)
        })?["failure"];
        if failure["class"] != "usage_limit" {
            return None;
        }
        Some(UsageLimitResume {
            run_id: run["id"].as_str()?.to_owned(),
            resets_at: time(&failure["resetAt"])?,
            held_queue: self
                .runs
                .values()
                .any(|run| run["status"] == "queued" && run["queueHeld"] == true),
        })
    }

    pub fn view(&self, id: &str, shell: Option<&Value>, error: Option<String>) -> ThreadView {
        let mut summary = summary(shell.unwrap_or(&self.thread), now());
        summary.id = id.to_owned();
        let (approvals, questions) = self.pending();
        let mut queued: Vec<_> = self
            .runs
            .values()
            .filter(|run| {
                run["status"] == "queued"
                    && self
                        .messages
                        .get(strval(&run["userMessageId"]))
                        .is_none_or(|message| {
                            message["delegatedCompletion"].is_null()
                                && message["notification"].is_null()
                        })
            })
            .collect();
        queued.sort_unstable_by_key(|run| {
            (
                run["queuePosition"]
                    .as_u64()
                    .or_else(|| run["ordinal"].as_u64()),
                run["ordinal"].as_u64(),
            )
        });
        let mut checkpoints: Vec<_> = self
            .checkpoints
            .values()
            .filter(|item| item["status"] == "ready")
            .collect();
        checkpoints.sort_unstable_by_key(|item| Reverse(time(&item["capturedAt"])));
        ThreadView {
            thread_id: id.to_owned(),
            summary,
            loading: !self.ready() && error.is_none(),
            error,
            has_earlier: self.has_earlier,
            last_run_model: self
                .runs
                .values()
                .filter(|run| !run["startedAt"].is_null() && run["status"] != "rolled_back")
                .max_by_key(|run| run["ordinal"].as_u64())
                .map(|run| model(&run["modelSelection"]))
                .filter(|selection| !selection.model.is_empty()),
            usage_limit_resume: self.usage_limit_resume(),
            items: self.items(),
            subagents: self.running_subagents(shell),
            queued: queued
                .into_iter()
                .map(|run| QueuedMessage {
                    run_id: string(&run["id"]),
                    text: self
                        .messages
                        .get(strval(&run["userMessageId"]))
                        .map(|msg| {
                            optional(&msg["context"]["guest"]["text"])
                                .unwrap_or_else(|| string(&msg["text"]))
                        })
                        .unwrap_or_else(|| "Queued message".into()),
                })
                .collect(),
            approvals,
            questions,
            requests: self.input_requests(id),
            usage: self.context_usage(),
            checkpoints: checkpoints
                .into_iter()
                .map(|item| Checkpoint {
                    checkpoint_id: string(&item["id"]),
                    scope_id: string(&item["scopeId"]),
                    turn: u32_value(
                        item["appRunOrdinal"]
                            .as_u64()
                            .or_else(|| item["ordinalWithinScope"].as_u64()),
                    ),
                    files: item["filesTotal"]["count"]
                        .as_u64()
                        .map(|count| count as usize)
                        .unwrap_or_else(|| values(&item["files"]).count()),
                })
                .collect(),
        }
    }

    fn items(&self) -> Vec<Item> {
        let rows: Vec<_> = self.rows.iter().filter(|row| self.visible(row)).collect();
        let child_cards: HashSet<_> = rows
            .iter()
            .filter(|row| row.item["type"] == "subagent" && row.item["origin"] == "app_owned")
            .filter_map(|row| {
                Some((
                    row.source.as_str(),
                    row.item["runId"].as_str()?,
                    subagents::id(&row.item)?,
                ))
            })
            .collect();
        let active_run = self.active_run();
        // A promptless restart remains part of the current visual response.
        let active_response_runs: HashSet<_> = if active_run.is_some() {
            rows.iter()
                .rev()
                .take_while(|row| !starts_response(&row.item))
                .filter_map(|row| row.item["runId"].as_str())
                .collect()
        } else {
            HashSet::new()
        };
        let runless_active = self.thread["lineage"]["relationshipToParent"] == "subagent"
            && self.thread["creationSource"] == "provider"
            && self.nodes.values().any(|node| {
                node["kind"] == "root_turn"
                    && node["runId"].is_null()
                    && matches!(strval(&node["status"]), "pending" | "running" | "waiting")
            });
        let answered_runs: HashSet<_> = rows
            .iter()
            .filter(|row| row.item["type"] == "assistant_message" && !blank_reply(&row.item))
            .filter_map(|row| row.item["runId"].as_str())
            .collect();
        let mut seen_runs = HashSet::new();
        let mut seen_runless_response = false;
        let mut items = Vec::with_capacity(rows.len());
        for row in rows.into_iter().rev() {
            if row.delegated_task.as_deref().is_some_and(|task| {
                row.item["runId"]
                    .as_str()
                    .is_some_and(|run| child_cards.contains(&(row.source.as_str(), run, task)))
            }) {
                continue;
            }
            let Some(mut rendered) = row.rendered.clone() else {
                continue;
            };
            let item = &row.item;
            if let ItemKind::Subagent(agent) = &mut rendered.kind
                && let Some(record) = self.subagents.get(&agent.id)
                && let Some(live_agent) = subagents::render(record, Some(item))
            {
                rendered.status = live_agent.status;
                *agent = live_agent;
            }
            match &rendered.kind {
                ItemKind::User { .. } => seen_runless_response = false,
                ItemKind::Assistant { text, streaming } => {
                    let run_id = item["runId"].as_str();
                    if item["status"] == "cancelled"
                        && text.is_empty()
                        && values(&item["attachments"]).next().is_none()
                        || blank_reply(item) && run_id.is_some_and(|id| answered_runs.contains(id))
                    {
                        // The web timeline ignores these rows when choosing a terminal message.
                        items.push(rendered);
                        continue;
                    }
                    let terminal = match run_id {
                        Some(id) => {
                            seen_runs.insert(id)
                                && active_run != Some(id)
                                && !active_response_runs.contains(id)
                        }
                        None => {
                            !std::mem::replace(&mut seen_runless_response, true) && !runless_active
                        }
                    };
                    if terminal && !streaming {
                        rendered.response = Some(ResponseMeta {
                            completed_at: time(&item["updatedAt"])
                                .or_else(|| time(&item["completedAt"]))
                                .unwrap_or_default(),
                            fork: self.fork_point(row),
                        });
                    }
                }
                _ => {}
            }
            let model_switch = matches!(&rendered.kind, ItemKind::User { .. })
                .then(|| {
                    (
                        model(&item["modelSwitch"]["from"]),
                        model(&item["modelSwitch"]["to"]),
                    )
                })
                .filter(|(from, to)| {
                    !from.instance_id.is_empty()
                        && from.instance_id == to.instance_id
                        && !from.model.is_empty()
                        && !to.model.is_empty()
                        && from.model != to.model
                });
            let switch_id = model_switch
                .as_ref()
                .map(|_| format!("{}:model-switch", rendered.id));
            items.push(rendered);
            if let (Some(id), Some((from, to))) = (switch_id, model_switch) {
                items.push(Item {
                    id,
                    kind: ItemKind::ModelSwitch { from, to },
                    ..Default::default()
                });
            }
        }
        items.reverse();
        items
    }

    fn fork_point(&self, row: &Row) -> Option<ForkPoint> {
        let item = &row.item;
        let run_id = item["runId"].as_str()?;
        if item["status"] != "completed" {
            return None;
        }
        // Use the source projection's capabilities. Inherited rows can outlive it.
        let capabilities = self
            .provider_threads
            .get(item["providerThreadId"].as_str().unwrap_or_default())
            .and_then(|thread| {
                self.provider_sessions
                    .get(thread["providerSessionId"].as_str()?)
            })
            .and_then(|session| session.get("capabilities"));
        if let Some(capabilities) = capabilities {
            let native = capabilities["threads"]["canForkThread"] == true
                && capabilities["threads"]["canForkFromTurn"] == true
                && capabilities["identity"]["nativeThreadIds"] == "strong";
            if !native && capabilities["context"]["supportsFullThreadHandoff"] != true {
                return None;
            }
        }
        Some(ForkPoint {
            source_thread_id: row.source.clone(),
            run_id: run_id.into(),
        })
    }

    pub fn reply_subagents(&self, draft: &Draft, shell: &Shell) -> ResponseSubagents {
        draft
            .responses
            .iter()
            .filter_map(|response| {
                if self.thread["id"] != response.thread_id {
                    return None;
                }
                let index = self
                    .rows
                    .iter()
                    .position(|row| row.item["id"] == response.item_id)?;
                let is_input = |row: &&Row| {
                    matches!(strval(&row.item["type"]), "user_message" | "notification")
                };
                let inputs = self.rows[..index]
                    .iter()
                    .rev()
                    .skip_while(|row| !is_input(row))
                    .take_while(is_input);
                let find_task = |id: &str| {
                    self.subagents.get(id).or_else(|| {
                        self.rows
                            .iter()
                            .rev()
                            .map(|row| &row.item)
                            .find(|item| item["type"] == "subagent" && item["subagentId"] == id)
                    })
                };
                let find_local = |id: &str| {
                    self.subagents
                        .values()
                        .chain(self.rows.iter().map(|row| &row.item))
                        .find(|item| item["childThreadId"] == id)
                };
                let mut children = Vec::new();
                for row in inputs {
                    let item = &row.item;
                    if item["type"] == "notification" {
                        if let Some(id) = item["source"]["childThreadId"].as_str() {
                            children.push((Some(id), find_local(id)));
                        }
                        children.extend(
                            values(&item["source"]["taskIds"])
                                .filter_map(|id| Some((None, Some(find_task(id.as_str()?)?)))),
                        );
                    } else {
                        let message = self.messages.get(strval(&item["messageId"]));
                        children.extend(
                            message
                                .into_iter()
                                .flat_map(|msg| values(&msg["delegatedCompletion"]["taskIds"]))
                                .filter_map(|id| Some((None, Some(find_task(id.as_str()?)?)))),
                        );
                        if let Some(id) = item["senderThreadId"].as_str()
                            && let Some(task) = find_local(id)
                        {
                            children.push((Some(id), Some(task)));
                        }
                    }
                }
                let mut seen = HashSet::new();
                let children: Vec<_> = children
                    .into_iter()
                    .filter_map(|(id, task)| {
                        let task = task.unwrap_or(&Value::Null);
                        let remote = &task["remoteChild"];
                        let local = id.or_else(|| task["childThreadId"].as_str());
                        let (id, environment) = match local {
                            Some(id) => (id, None),
                            None => (
                                remote["threadId"].as_str()?,
                                remote["environmentId"].as_str(),
                            ),
                        };
                        if !seen.insert((environment, id)) {
                            return None;
                        }
                        let title = [
                            task["title"].as_str(),
                            remote["title"].as_str(),
                            local
                                .and_then(|id| shell.threads.get(id))
                                .and_then(|thread| thread["title"].as_str()),
                        ]
                        .into_iter()
                        .flatten()
                        .find(|title| !title.trim().is_empty())
                        .unwrap_or("Agent");
                        let mut record =
                            json!({"threadId":id, "title":label(title, "response", 200)});
                        if let Some(environment) = environment {
                            record["environmentId"] = json!(environment);
                        }
                        Some(record)
                    })
                    .take(20)
                    .collect();
                (!children.is_empty()).then(|| (response.message_id.clone(), children))
            })
            .collect()
    }

    pub fn multi_select(&self, request_id: &str) -> HashMap<String, HashSet<String>> {
        self.rows
            .iter()
            .map(|row| &row.item)
            .chain(self.auxiliary.values())
            .find(|item| item["requestId"] == request_id)
            .into_iter()
            .flat_map(|item| values(&item["questions"]))
            .filter(|question| question["multiSelect"] == true)
            .map(|question| {
                (
                    string(&question["id"]),
                    values(&question["options"])
                        .map(|option| {
                            optional(&option["value"]).unwrap_or_else(|| string(&option["label"]))
                        })
                        .collect(),
                )
            })
            .collect()
    }

    fn pending(&self) -> (Vec<Approval>, Vec<QuestionRequest>) {
        let mut pending: Vec<_> = self
            .requests
            .values()
            .filter(|request| request["status"] == "pending")
            .collect();
        pending.sort_unstable_by_key(|request| time(&request["createdAt"]));
        let mut approvals = Vec::new();
        let mut questions = Vec::new();
        for request in pending {
            let item = self
                .rows
                .iter()
                .rev()
                .map(|row| &row.item)
                .chain(self.auxiliary.values())
                .find(|item| item["requestId"] == request["id"]);
            if request["kind"] == "user_input" {
                if let Some(item) = item {
                    questions.push(QuestionRequest {
                        request_id: string(&request["id"]),
                        questions: values(&item["questions"])
                            .map(|question| Question {
                                id: string(&question["id"]),
                                header: string(&question["header"]),
                                question: string(&question["question"]),
                                multi_select: question["multiSelect"] == true,
                                options: values(&question["options"])
                                    .map(|option| {
                                        (
                                            optional(&option["value"])
                                                .unwrap_or_else(|| string(&option["label"])),
                                            string(&option["label"]),
                                            string(&option["description"]),
                                        )
                                    })
                                    .collect(),
                            })
                            .collect(),
                    });
                }
            } else if item.is_some_and(|item| item["type"] == "approval_request") {
                let item = item.unwrap();
                approvals.push(Approval {
                    request_id: string(&request["id"]),
                    kind: string(&request["kind"]),
                    detail: optional(&item["prompt"])
                        .or_else(|| optional(&item["title"]))
                        .unwrap_or_default(),
                    reason: optional(&item["reason"]),
                });
            }
        }
        (approvals, questions)
    }

    fn input_requests(&self, thread: &str) -> Vec<InputRequest> {
        let own = self
            .rows
            .iter()
            // A fork shows the cards it inherited, but only their thread can answer them.
            .filter(|row| row.visibility != "inherited")
            .map(|row| &row.item);
        let mut seen = std::collections::HashSet::new();
        own.chain(self.auxiliary.values())
            .filter(|item| {
                item["threadId"]
                    .as_str()
                    .is_none_or(|owner| owner == thread)
            })
            // A visible row takes precedence even after it is no longer pending.
            .filter(|item| seen.insert(strval(&item["id"])))
            .filter_map(input_request)
            .collect()
    }

    fn context_usage(&self) -> Option<ContextUsage> {
        let active = strval(&self.thread["activeProviderThreadId"]);
        let provider = self.provider_threads.get(active);
        let latest = self
            .turns
            .values()
            .filter(|turn| {
                !turn["tokenUsage"].is_null()
                    && (active.is_empty() || turn["providerThreadId"] == active)
            })
            .max_by_key(|turn| {
                (
                    time(&turn["tokenUsage"]["updatedAt"]),
                    turn["ordinal"].as_u64(),
                )
            })
            .map(|turn| &turn["tokenUsage"])
            .or_else(|| {
                let fork = &self.thread["forkedFrom"];
                if fork["type"] != "run" || provider.is_some_and(|p| !p["contextUsage"].is_null()) {
                    return None;
                }
                self.transfers
                    .values()
                    .find(|transfer| {
                        transfer["type"] == "fork"
                            && transfer["targetThreadId"] == self.thread["id"]
                            && transfer["sourceThreadId"] == fork["threadId"]
                            && transfer["sourcePoint"]["runId"] == fork["runId"]
                            && transfer["sourceProviderInstanceId"]
                                == self.thread["modelSelection"]["instanceId"]
                            && (transfer["status"] == "pending"
                                || transfer["resolution"]["strategy"] == "native_fork")
                    })
                    .and_then(|transfer| transfer.get("sourceTokenUsage"))
            });
        let usage = latest.or_else(|| provider.map(|p| &p["contextUsage"]));
        let max_tokens = usage.and_then(|usage| usage["maxTokens"].as_u64());
        let usage_at = latest
            .and_then(|usage| time(&usage["updatedAt"]))
            .or_else(|| provider.and_then(|p| time(&p["updatedAt"])));
        let compacted = self
            .rows
            .iter()
            .map(|row| &row.item)
            .chain(self.auxiliary.values())
            .filter(|item| {
                item["type"] == "compaction"
                    && item["status"] == "completed"
                    && (active.is_empty()
                        || item["providerThreadId"].is_null()
                        || item["providerThreadId"] == active)
            })
            .max_by_key(|item| time(&item["completedAt"]).or_else(|| time(&item["updatedAt"])));
        if let Some(compacted) = compacted
            && time(&compacted["completedAt"]).or_else(|| time(&compacted["updatedAt"])) > usage_at
        {
            return Some(ContextUsage {
                used_tokens: compacted["afterTokenCount"].as_u64()?,
                max_tokens,
            });
        }
        Some(ContextUsage {
            used_tokens: usage?["usedTokens"].as_u64()?,
            max_tokens,
        })
    }
}

fn starts_response(item: &Value) -> bool {
    item["type"] == "notification"
        || (item["type"] == "user_message"
            && !matches!(
                strval(&item["inputIntent"]),
                "steer" | "promoted_queued_to_steer"
            ))
}

fn blank_reply(item: &Value) -> bool {
    item["streaming"] != true
        && values(&item["attachments"]).next().is_none()
        && strval(&item["text"]).trim().is_empty()
}

fn live(run: &Value) -> bool {
    matches!(
        strval(&run["status"]),
        "preparing" | "starting" | "running" | "waiting"
    )
}

fn u32_value(value: Option<u64>) -> u32 {
    value.unwrap_or_default().min(u32::MAX as u64) as u32
}

pub(crate) fn item_status(status: &Value) -> ItemStatus {
    match strval(status) {
        "pending" | "running" | "waiting" => ItemStatus::Running,
        "failed" | "cancelled" | "interrupted" => ItemStatus::Failed,
        _ => ItemStatus::Done,
    }
}

fn render(item: &Value) -> Option<Item> {
    let kind = match strval(&item["type"]) {
        "user_message" => ItemKind::User {
            segments: segments(strval(&item["text"]), &item["context"]),
            attachments: values(&item["attachments"])
                .map(|attachment| string(&attachment["name"]))
                .collect(),
        },
        "assistant_message" => ItemKind::Assistant {
            text: string(&item["text"]),
            streaming: item["streaming"] == true,
        },
        "handoff" => {
            let mut from: Vec<_> = values(&item["fromModelSelections"]).map(model).collect();
            if from.is_empty() {
                from.extend(
                    values(&item["fromProviderInstanceIds"])
                        .filter_map(Value::as_str)
                        .map(|instance| ModelSelection {
                            instance_id: instance.into(),
                            ..Default::default()
                        }),
                );
            }
            ItemKind::ContextHandoff {
                from,
                to: ModelSelection {
                    instance_id: string(&item["toProviderInstanceId"]),
                    model: string(&item["toModel"]),
                    ..Default::default()
                },
            }
        }
        "reasoning" => ItemKind::Reasoning {
            text: string(&item["text"]),
        },
        "command_execution" => ItemKind::Command {
            input: string(&item["input"]),
            output: string(&item["output"]),
            exit_code: item["exitCode"].as_i64().and_then(|n| n.try_into().ok()),
        },
        "file_change" => ItemKind::FileChange {
            path: string(&item["fileName"]),
            additions: u32_value(item["additions"].as_u64()),
            deletions: u32_value(item["deletions"].as_u64()),
            diff: string(&item["diffStr"]),
        },
        "proposed_plan" => ItemKind::Plan {
            markdown: string(&item["markdown"]),
        },
        "todo_list" => ItemKind::Todo {
            steps: values(&item["steps"])
                .map(|step| {
                    (
                        string(&step["text"]),
                        item_status(&step["status"]),
                        step["status"] == "completed",
                    )
                })
                .collect(),
        },
        "error" => ItemKind::Error {
            message: string(&item["failure"]["message"]),
        },
        "compaction" => ItemKind::Notice {
            message: optional(&item["summary"]).unwrap_or_else(|| "Context compaction".into()),
        },
        "system_notice" | "run_interrupt_request" | "run_interrupt_result" => ItemKind::Notice {
            message: string(&item["message"]),
        },
        "notification" => ItemKind::Notice {
            message: optional(&item["detail"]).unwrap_or_else(|| string(&item["title"])),
        },
        "subagent" => ItemKind::Subagent(subagents::render(item, None)?),
        "approval_request" | "user_input_request" | "checkpoint" => return None,
        tool => {
            if tool.is_empty() {
                return None;
            }
            let label = optional(&item["title"])
                .or_else(|| optional(&item["toolName"]))
                .unwrap_or_else(|| tool.replace('_', " "));
            let detail = [
                "result", "progress", "output", "prompt", "input", "pattern", "patterns", "results",
            ]
            .iter()
            .filter_map(|key| item.get(*key))
            .find(|detail| !detail.is_null() && detail.as_str() != Some(""))
            .map(|detail| {
                detail
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| detail.to_string())
            })
            .unwrap_or_default();
            ItemKind::Tool { label, detail }
        }
    };
    Some(Item {
        id: string(&item["id"]),
        message_id: optional(&item["messageId"]),
        status: item_status(&item["status"]),
        kind,
        response: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolved_secret_cards_cannot_reappear_from_older_projected_items() {
        let pending = json!({
            "id":"secret", "threadId":"thread", "runId":"old-run", "ordinal":5,
            "type":"secret_request", "status":"pending", "secretStatus":"pending", "delivery":"file"
        });
        let mut saved = pending.clone();
        saved["status"] = json!("completed");
        saved["secretStatus"] = json!("saved");
        let snapshot = |visible: Vec<Value>| {
            json!({
                "kind":"snapshot", "snapshotSequence":1, "hasMoreHistory":true, "latestLocalTurnOrdinal":10,
                "projection":{"thread":{"id":"thread"}, "turnItems":[pending], "visibleTurnItems":visible}
            })
        };
        let mut detail = Detail::default();
        detail.apply(snapshot(vec![
            json!({"visibility":"local","sourceThreadId":"thread","item":saved}),
        ]));
        assert!(detail.input_requests("thread").is_empty());

        detail.apply(snapshot(vec![]));
        assert_eq!(detail.input_requests("thread").len(), 1);
        detail.apply(json!({"sequence":2,"event":{"type":"turn-item.updated","payload":saved}}));
        assert!(detail.rows.is_empty());
        assert!(detail.input_requests("thread").is_empty());
    }

    #[test]
    fn usage_limit_resume_targets_the_latest_failed_root_run() {
        let mut detail = Detail::default();
        detail.apply(json!({"kind":"snapshot","snapshotSequence":1,"projection":{
            "thread":{"id":"thread"},
            "runs":[
                {"id":"failed","ordinal":1,"startedAt":1,"status":"failed","rootNodeId":"root"},
                {"id":"queued","ordinal":2,"status":"queued","queueHeld":true}
            ],
            "visibleTurnItems":[
                {"visibility":"local","item":{"id":"failure","type":"error","nodeId":"root","runId":"failed","failure":{"class":"usage_limit","resetAt":200}}},
                {"visibility":"local","item":{"id":"unrelated","type":"error","nodeId":"child","runId":"failed","failure":{"class":"other"}}}
            ]
        }}));
        let resume = detail
            .view("thread", None, None)
            .usage_limit_resume
            .unwrap();
        assert_eq!(
            (resume.run_id.as_str(), resume.resets_at, resume.held_queue),
            ("failed", 200, true)
        );
        detail.apply(
            json!({"sequence":2,"event":{"type":"run.updated","payload":{
                "id":"queued","ordinal":2,"status":"completed","startedAt":201
            }}}),
        );
        assert!(detail.usage_limit_resume().is_none());
    }

    #[test]
    fn projects_handoff_items_without_exposing_the_context_summary() {
        let handoff = json!({
            "id":"handoff", "type":"handoff", "ordinal":2, "status":"completed",
            "fromModelSelections":[{"instanceId":"codex","model":"gpt-6.2-sol"}],
            "toProviderInstanceId":"claudeAgent", "toModel":"claude-sonnet-5-5",
            "summary":"Internal handoff context"
        });
        let mut detail = Detail::default();
        detail.apply(json!({"kind":"snapshot","snapshotSequence":1,"projection":{
            "thread":{"id":"thread"},
            "runs":[
                {"id":"old","ordinal":1,"startedAt":"2026-12-05T12:00:00Z","modelSelection":{"instanceId":"codex","model":"gpt-6.2-sol"}},
                {"id":"queued","ordinal":2,"status":"queued","modelSelection":{"instanceId":"claudeAgent","model":"claude-sonnet-5-5"}}
            ],
            "visibleTurnItems":[{"sourceThreadId":"thread","visibility":"local","item":handoff}]
        }}));
        let view = detail.view("thread", None, None);
        assert_eq!(view.last_run_model.unwrap().model, "gpt-6.2-sol");
        assert!(
            matches!(&view.items[0].kind, ItemKind::ContextHandoff { from, to }
            if from[0].model == "gpt-6.2-sol" && to.model == "claude-sonnet-5-5")
        );

        detail.apply(json!({"sequence":2,"event":{"type":"turn-item.updated","payload":handoff}}));
        assert_eq!(detail.items().len(), 1);
    }

    #[test]
    fn subagent_cards_and_banner_follow_projection_updates_outside_the_timeline_window() {
        let mut detail = Detail::default();
        let started = "2026-12-05T12:00:00.000Z";
        let record = json!({
            "id":"agent", "origin":"app_owned", "status":"waiting", "runId":"run",
            "title":"Check tests", "driver":"codex", "startedAt":started, "childThreadId":"child"
        });
        let older = json!({
            "id":"older", "origin":"provider_native", "status":"running",
            "prompt":"Read the docs", "driver":"claudeAgent", "startedAt":"2026-12-04T00:00:00Z"
        });
        detail.apply(json!({"kind":"snapshot","snapshotSequence":1,"hasMoreHistory":true,"projection":{
            "thread":{"id":"parent"},
            "subagents":[record, older],
            "visibleTurnItems":[{"sourceThreadId":"parent","visibility":"local","item":{
                "id":"card", "type":"subagent", "subagentId":"agent", "origin":"app_owned",
                "status":"running", "runId":"run", "title":"Check tests", "childThreadId":"child"
            }}]
        }}));
        let shell = json!({
            "pendingBackgroundTasks":[{"kind":"subagent", "taskId":"stale-child", "childThreadId":"child"}]
        });
        let view = detail.view("parent", Some(&shell), None);
        assert_eq!(view.items.len(), 1);
        assert_eq!(view.subagents.len(), 2);
        assert_eq!(view.subagents[0].id, "agent");
        assert_eq!(view.subagents[1].title, "Read the docs");
        let ItemKind::Subagent(card) = &view.items[0].kind else {
            panic!("Missing card")
        };
        assert_eq!(card.id, "agent");
        assert_eq!(card.status, ItemStatus::Running);
        assert_eq!(card.driver, "codex");
        assert_eq!(card.thread_id.as_deref(), Some("child"));
        assert_eq!(card.started_at, time(&json!(started)));
        assert_eq!(detail.subagent_stop_targets("child")[0].run_id, "run");

        let completed = "2026-12-05T12:10:00.000Z";
        let mut finished = record;
        finished["status"] = json!("completed");
        finished["completedAt"] = json!(completed);
        detail.apply(json!({"kind":"event","sequence":2,"event":{
            "type":"subagent.updated","payload":finished
        }}));
        let view = detail.view("parent", Some(&shell), None);
        assert_eq!(view.subagents.len(), 1);
        assert_eq!(view.subagents[0].id, "older");
        let ItemKind::Subagent(card) = &view.items[0].kind else {
            panic!("Missing card")
        };
        assert_eq!(card.status, ItemStatus::Done);
        assert_eq!(card.completed_at, time(&json!(completed)));
        assert!(detail.subagent_stop_targets("child").is_empty());
    }

    #[test]
    fn only_successful_delegates_with_matching_cards_in_their_run_are_hidden() {
        let mut detail = Detail::default();
        let row = |item| json!({"sourceThreadId":"parent","visibility":"local","item":item});
        let delegate = |id, run, output| {
            row(json!({
                "id":id, "runId":run, "type":"dynamic_tool", "status":"completed",
                "toolName":"mcp__t3_code_direct__delegate_task", "output":output
            }))
        };
        detail.apply(json!({"kind":"snapshot","snapshotSequence":1,"projection":{
            "thread":{"id":"parent"},
            "visibleTurnItems":[
                delegate("duplicate", "run", json!({"structuredContent":{"taskId":"agent"}})),
                delegate("different-run", "other-run", json!({"taskId":"agent"})),
                delegate("failure", "run", json!({"content":[{"text":"{\"taskId\":\"agent\"}"},{"text":"{\"isError\":true}"}]})),
                delegate("no-task-id", "run", json!({})),
                row(json!({"id":"card","runId":"run","type":"subagent","status":"running",
                    "subagentId":"agent","origin":"app_owned"}))
            ]
        }}));
        let items = detail.items();
        let ids: Vec<_> = items.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(ids, ["different-run", "failure", "no-task-id", "card"]);
    }

    #[test]
    fn response_metadata_tracks_the_terminal_message_and_fork_capabilities() {
        let mut detail = Detail::default();
        let assistant = |id, run, status, text, streaming| {
            json!({
                "visibility":"local", "sourceThreadId":"thread",
                "item":{"type":"assistant_message","id":id,"messageId":id,"runId":run,
                    "status":status,"text":text,"streaming":streaming,"providerThreadId":"native",
                    "updatedAt":"2026-12-05T12:00:00.001Z"}
            })
        };
        let user = json!({"sourceThreadId":"thread","visibility":"local",
            "item":{"type":"user_message","id":"prompt","runId":"active","text":"Go","status":"completed"}});
        detail.apply(json!({"kind":"snapshot","snapshotSequence":1,"projection":{
            "thread":{"id":"thread"},
            "runs":[{"id":"previous","status":"completed"},{"id":"active","status":"running"}],
            "providerThreads":[{"id":"native","providerSessionId":"session"}],
            "providerSessions":[{"id":"session","capabilities":{
                "threads":{"canForkThread":true,"canForkFromTurn":true},
                "identity":{"nativeThreadIds":"weak"},"context":{"supportsFullThreadHandoff":false}
            }}],
            "visibleTurnItems":[
                assistant("commentary",Some("previous"),"completed","Working",false),
                assistant("final",Some("previous"),"completed","Answer",false),
                assistant("blank",Some("previous"),"completed","",false),
                user,
                assistant("open",Some("active"),"completed","Progress",false),
                assistant("stream",Some("restart"),"running","Partial",true),
                assistant("restart-final",Some("restart"),"completed","Also active",false),
            ]
        }}));
        let items = detail.view("thread", None, None).items;
        let metadata: Vec<_> = items
            .iter()
            .filter_map(|item| {
                item.response
                    .as_ref()
                    .map(|response| (item.id.as_str(), response))
            })
            .collect();
        assert_eq!(metadata.len(), 1);
        assert_eq!(metadata[0].0, "final");
        assert_eq!(metadata[0].1.completed_at, 1_796_472_000_001);
        assert_eq!(metadata[0].1.fork, None);
        detail.apply(
            json!({"sequence":2,"event":{"type":"provider-session.updated","payload":{
                "id":"session","capabilities":{"context":{"supportsFullThreadHandoff":true}}
            }}}),
        );
        let items = detail.view("thread", None, None).items;
        assert_eq!(
            items[1].response.as_ref().unwrap().fork,
            Some(ForkPoint {
                source_thread_id: "thread".into(),
                run_id: "previous".into()
            })
        );
        detail.apply(
            json!({"sequence":3,"event":{"type":"provider-session.detached",
            "payload":{"providerSessionId":"session"}}}),
        );
        assert!(
            detail.view("thread", None, None).items[1]
                .response
                .as_ref()
                .unwrap()
                .fork
                .is_some()
        );
    }

    #[test]
    fn runless_responses_are_grouped_between_user_messages() {
        let row = |id, kind, status, streaming| {
            Row::new(
                json!({"id":id, "type":kind, "status":status, "text":"text","streaming":streaming,
                "updatedAt":42}),
                "thread".into(),
                "local".into(),
            )
        };
        let detail = Detail {
            rows: vec![
                row("commentary", "assistant_message", "completed", false),
                row("answer", "assistant_message", "interrupted", false),
                row("prompt", "user_message", "completed", false),
                row("replacement", "assistant_message", "completed", false),
                row("stream", "assistant_message", "running", true),
            ],
            ..Detail::default()
        };
        let responses: Vec<_> = detail
            .items()
            .into_iter()
            .filter_map(|item| item.response.map(|response| (item.id, response.fork)))
            .collect();
        assert_eq!(responses, vec![("answer".into(), None)]);
    }

    #[test]
    fn sidebar_prioritizes_snooze_and_settlement_and_uses_order_keys() {
        let rows = json!([
            {"id":"old","createdAt":2,"settledOverride":"settled","settledAt":4,"pinnedAt":2},
            {"id":"snoozed","settledOverride":"settled","snoozedUntil":50,"snoozedAt":5},
            {"id":"question","snoozedUntil":50,"snoozedAt":5,"pendingRuntimeRequest":{"kind":"user_input","createdAt":6}},
            {"id":"child","lineage":{"relationshipToParent":"subagent"}},
            {"id":"late-pin","pinnedAt":3,"pinOrderKey":"z"},
            {"id":"early-pin","pinnedAt":2,"pinOrderKey":"a"},
            {"id":"archived","archivedAt":3}
        ]);
        let sidebar = sidebar(values(&rows), 10);
        assert_eq!(sidebar.settled[0].id, "old");
        assert_eq!(sidebar.snoozed[0].id, "snoozed");
        assert_eq!(
            sidebar
                .active
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["question"]
        );
        assert_eq!(
            sidebar
                .pinned
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["early-pin", "late-pin"]
        );
        assert_eq!(sidebar.active[0].status, ThreadStatus::NeedsInput);
    }

    #[test]
    fn shell_enrichment_preserves_existing_threads_and_projects() {
        let mut shell = Shell::default();
        shell.apply(json!({"kind":"snapshot","snapshot":{
            "snapshotSequence":10,"projects":[{"id":"project","workspaceRoot":"/project","title":"Project"}],
            "threads":[{"id":"thread","projectId":"project"}],"archivedThreads":[]
        }}));
        shell.apply(json!({"kind":"snapshot","resolvedRepositoryIdentityRoots":["/project"],"snapshot":{
            "snapshotSequence":10,"projects":[{"id":"project","workspaceRoot":"/project","repositoryIdentity":{"host":"example.com"}}],
            "threads":[],"archivedThreads":[]
        }}));
        assert_eq!(shell.projects["project"]["title"], "Project");
        assert_eq!(
            shell.projects["project"]["repositoryIdentity"]["host"],
            "example.com"
        );
        assert!(shell.threads.contains_key("thread"));
        assert_eq!(shell.sequence(), Some(10));
    }

    #[test]
    fn reducer_replaces_streamed_bodies_and_ignores_replays() {
        let mut detail = Detail::default();
        detail.apply(json!({"kind":"snapshot","snapshotSequence":2,"projection":{"thread":{"id":"thread"},"visibleTurnItems":[]}}));
        let frame = |sequence, text, streaming| {
            json!({"kind":"event","sequence":sequence,"event":{
            "type":"turn-item.updated","payload":{"id":"item","messageId":"message","ordinal":1,
                "type":"assistant_message","text":text,"streaming":streaming}}})
        };
        assert!(detail.apply(frame(3, "a", true)));
        assert!(
            detail.apply(json!({"sequence":4,"event":{"type":"message.updated",
            "payload":{"id":"message","text":"ab"}}}))
        );
        let mut completed = frame(5, "", false);
        completed["event"]["payload"]["textOmitted"] = json!(true);
        assert!(detail.apply(completed));
        assert!(!detail.apply(frame(3, "stale", true)));
        let view = detail.view("thread", None, None);
        assert_eq!(view.items.len(), 1);
        assert!(view.items[0].response.is_some());
        assert!(
            matches!(&view.items[0].kind, ItemKind::Assistant { text, streaming: false } if text == "ab")
        );
    }
}
