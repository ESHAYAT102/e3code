use crate::auth::{Auth, iso, now, time};
use crate::citations::{Message, ResponseSubagents, compose, queued_edit};
use crate::rpc::Rpc;
use crate::state::{encode_model, listed, skills, slash_commands, string, strval, values};
use crate::subagents::{self, StopTarget};
use crate::*;
use serde_json::{Map, Value, json};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

pub(crate) fn uuid() -> String {
    Uuid::new_v4().to_string()
}

pub(crate) async fn dispatch(
    rpc: &Rpc,
    id: &str,
    kind: &str,
    mut payload: Value,
) -> Result<Value, String> {
    payload["threadId"] = json!(id);
    payload["type"] = json!(kind);
    if payload["commandId"].is_null() {
        payload["commandId"] = json!(uuid());
    }
    rpc.call("orchestration.dispatchCommand", payload).await
}

pub(crate) async fn visit(rpc: &Rpc, id: &str, opened: bool) -> Result<Value, String> {
    dispatch(
        rpc,
        id,
        "thread.visit",
        json!({"visitedAt":iso(now())?, "opened":opened}),
    )
    .await
}

fn message_fields(message: Message) -> Value {
    let mut value =
        json!({"messageId":uuid(), "text":message.text, "attachments":message.attachments});
    if let Some(context) = message.context {
        value["context"] = context;
    }
    value
}

pub(crate) async fn create(
    rpc: &Rpc,
    auth: &Auth,
    new: NewThread,
    first: Option<Draft>,
    root: Option<String>,
    subagents: ResponseSubagents,
) -> Result<String, String> {
    let id = new.id.unwrap_or_else(uuid);
    let title = first
        .as_ref()
        .map(|draft| draft.text.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|text| !text.is_empty())
        .map(|text| text.chars().take(80).collect::<String>())
        .unwrap_or_else(|| "New thread".into());
    let interaction = interaction(new.plan_mode);
    let mut workspace = json!({"type":"root"});
    if new.new_worktree {
        let base = match new.branch {
            Some(base) => base,
            None => {
                let cwd = root.ok_or("The project workspace is unavailable")?;
                let status = rpc
                    .call("vcs.refreshStatus", json!({"cwd":cwd,"localOnly":true}))
                    .await?;
                status["branch"]
                    .as_str()
                    .or(status["refName"].as_str())
                    .map(str::to_owned)
                    .ok_or("Choose a base branch for the new worktree")?
            }
        };
        workspace = json!({"type":"worktree", "baseRef":base});
    } else if let Some(branch) = new.branch {
        workspace["branch"] = json!(branch);
    }
    let mut payload = json!({"commandId":uuid(), "threadId":id, "projectId":new.project_id,
        "title":title, "generateTitle":first.is_some(), "modelSelection":encode_model(&new.model),
        "runtimeMode":new.runtime_mode, "interactionMode":interaction, "workspaceStrategy":workspace});
    if let Some(draft) = first {
        payload["initialMessage"] =
            message_fields(compose(draft, &auth.descriptor.environment_id, &subagents)?);
    }
    let result = rpc.call("orchestration.launchThread", payload).await?;
    Ok(result["threadId"].as_str().unwrap_or(&id).to_owned())
}

pub(crate) async fn fork(
    rpc: &Rpc,
    thread_id: &str,
    point: ForkPoint,
    title: Option<String>,
) -> Result<String, String> {
    let title = match title {
        Some(title) => title,
        None => rpc
            .call(
                "orchestration.getThreadProjection",
                json!({"threadId":thread_id}),
            )
            .await?["thread"]["title"]
            .as_str()
            .ok_or("Could not read the displayed thread's title")?
            .to_owned(),
    };
    let target = uuid();
    rpc.call(
        "orchestration.dispatchCommand",
        json!({
            "type":"thread.fork", "commandId":uuid(), "createdBy":"user", "creationSource":"web",
            "sourceThreadId":point.source_thread_id, "targetThreadId":target,
            "sourcePoint":{"type":"run", "runId":point.run_id}, "title":format!("{title} fork")
        }),
    )
    .await?;
    Ok(target)
}

pub(crate) async fn send(
    rpc: &Rpc,
    auth: &Auth,
    id: &str,
    draft: Draft,
    mode: SendMode,
    compact: bool,
    subagents: ResponseSubagents,
) -> Result<(), String> {
    let mut payload = message_fields(compose(draft, &auth.descriptor.environment_id, &subagents)?);
    payload["createdBy"] = json!("user");
    payload["creationSource"] = json!("web");
    if compact {
        payload["idleCompaction"] = json!("onReturn");
    }
    payload["dispatchMode"] = json!({"type": if mode == SendMode::Queue { "queue_after_active" } else { "start_immediately" }});
    match mode {
        SendMode::Auto => payload["deliveryIntent"] = json!("auto"),
        SendMode::Steer => payload["deliveryIntent"] = json!("steer"),
        SendMode::Queue => payload["explicitQueue"] = json!(true),
    }
    dispatch(rpc, id, "message.dispatch", payload).await?;
    Ok(())
}

fn interaction(plan: bool) -> &'static str {
    if plan { "plan" } else { "default" }
}

#[derive(Default)]
pub(crate) struct InterruptContext {
    pub targets: Vec<StopTarget>,
    /// Presence indicates that the child or ordinary thread was already in a projection.
    pub child_parent: Option<Option<String>>,
}

async fn interrupt(rpc: &Rpc, id: &str, context: InterruptContext) -> Result<(), String> {
    let mut targets = context.targets;
    if targets.is_empty() {
        let parent = match context.child_parent {
            Some(known) => known,
            None => rpc
                .call("orchestration.getThreadProjection", json!({"threadId":id}))
                .await
                .ok()
                .and_then(|projection| {
                    subagents::parent_thread(&projection["thread"]).map(str::to_owned)
                }),
        };
        if let Some(parent_id) = parent {
            let projection = rpc
                .call(
                    "orchestration.getThreadProjection",
                    json!({"threadId":parent_id}),
                )
                .await?;
            targets = subagents::stop_targets(values(&projection["subagents"]), &parent_id, id);
        }
    }

    let mut stop_child = true;
    for target in targets {
        let result = dispatch(
            rpc,
            &target.parent_id,
            "subagent.stop",
            json!({"runId":target.run_id, "subagentId":target.id}),
        )
        .await;
        if !target.app_owned {
            // A provider-native subagent stops through the parent's owning provider session.
            result?;
            stop_child = false;
        }
        // Older servers reject parent-side stop for app-owned tasks. Stop the child too.
    }
    if stop_child {
        dispatch(rpc, id, "thread.stop", json!({})).await?;
    }
    Ok(())
}

/// Cards are answered by their own calls, not by orchestration commands. Errors are
/// worded here so that nothing typed can come back in one.
async fn answer_request(
    rpc: &Rpc,
    thread: &str,
    item: &str,
    answer: RequestAnswer,
) -> Result<(), String> {
    let (method, input) = request_call(thread, item, answer)?;
    rpc.call(method, input)
        .await
        .map(|_| ())
        .map_err(|_| "Could not answer the request. It may already be closed.".into())
}

fn request_call(
    thread: &str,
    item: &str,
    answer: RequestAnswer,
) -> Result<(&'static str, Value), String> {
    let mut input = json!({"threadId":thread, "turnItemId":item});
    let method = match answer {
        RequestAnswer::Save(values) => {
            input["answer"] = match values.as_slice() {
                [(name, secret)] if name.is_empty() => {
                    json!({"type":"save","secret":secret.0.trim()})
                }
                _ => {
                    let values: Map<String, Value> = values
                        .into_iter()
                        .map(|(name, secret)| (name, json!(secret.0.trim())))
                        .collect();
                    json!({"type":"save","values":values})
                }
            };
            "secrets.answerRequest"
        }
        RequestAnswer::DeclineSecret => {
            input["answer"] = json!({"type":"decline"});
            "secrets.answerRequest"
        }
        RequestAnswer::Link { code, url, access } => {
            let (origin, code) = crate::auth::pair_input(&code.0)
                .map_err(|_| "That is not a pairing link or code".to_string())?;
            let url = origin
                .map(|origin| origin.origin().ascii_serialization())
                .or(url)
                .ok_or("Paste the whole pairing link; the agent named no address")?;
            input["answer"] =
                json!({"type":"link","urls":[url],"access":access,"pairingCode":code});
            "peerLinks.answerRequest"
        }
        RequestAnswer::DeclineLink => {
            input["answer"] = json!({"type":"decline"});
            "peerLinks.answerRequest"
        }
        RequestAnswer::DeclineHandoff => "threadHandoff.cancel",
        RequestAnswer::Feedback {
            include_conversation,
        } => {
            input["answer"] = json!("send");
            input["includeConversation"] = json!(include_conversation);
            "agentFeedback.answerRequest"
        }
        RequestAnswer::DeclineFeedback => {
            input["answer"] = json!("decline");
            "agentFeedback.answerRequest"
        }
    };
    Ok((method, input))
}

pub(crate) async fn thread_action(
    rpc: &Rpc,
    auth: &Auth,
    id: &str,
    action: ThreadAction,
    active_run: Option<String>,
    multi: HashMap<String, HashSet<String>>,
    interrupt_context: Option<InterruptContext>,
) -> Result<(), String> {
    use ThreadAction::*;
    if let Request { item_id, answer } = action {
        return answer_request(rpc, id, &item_id, answer).await;
    }
    let empty = json!({});
    let (kind, payload) = match action {
        // Answered above.
        Request { .. } => return Ok(()),
        Rename(title) => ("thread.metadata.update", json!({"title":title.trim()})),
        RegenerateTitle => ("thread.metadata.update", json!({"regenerateTitle":true})),
        Pin => ("thread.pin", empty),
        Unpin => ("thread.unpin", empty),
        Settle => ("thread.settle", empty),
        Unsettle => ("thread.unsettle", json!({"reason":"user"})),
        Snooze { until } => ("thread.snooze", json!({"snoozedUntil":iso(until)?})),
        Unsnooze => ("thread.unsnooze", json!({"reason":"user"})),
        Archive => ("thread.archive", empty),
        Unarchive => ("thread.unarchive", empty),
        Delete => ("thread.delete", empty),
        MarkRead => return visit(rpc, id, false).await.map(|_| ()),
        MarkUnread => ("thread.mark-unread", empty),
        AutoSettle(enabled) => ("thread.auto-settle.set", json!({"enabled":enabled})),
        Interrupt => return interrupt(rpc, id, interrupt_context.unwrap_or_default()).await,
        StopSession => {
            let projection = rpc
                .call("orchestration.getThreadProjection", json!({"threadId":id}))
                .await?;
            for session in values(&projection["providerSessions"]) {
                dispatch(
                    rpc,
                    id,
                    "provider-session.detach",
                    json!({"providerSessionId":session["id"],"reason":"client-requested"}),
                )
                .await?;
            }
            return Ok(());
        }
        Compact => {
            return send(
                rpc,
                auth,
                id,
                Draft {
                    text: "/compact".into(),
                    ..Draft::default()
                },
                SendMode::Auto,
                true,
                ResponseSubagents::new(),
            )
            .await;
        }
        ResumeQueue => ("queue.resume", empty),
        ResumeLimitedRun { run_id, held_queue } => {
            dispatch(
                rpc,
                id,
                "message.dispatch",
                json!({
                    "manualContinuationOfRunId": run_id,
                    "messageId": uuid(), "text": "", "attachments": [],
                    "createdBy": "user", "creationSource": "web",
                    "dispatchMode": {"type": "start_immediately"}
                }),
            )
            .await?;
            if held_queue {
                dispatch(rpc, id, "queue.resume", json!({})).await?;
            }
            return Ok(());
        }
        CancelQueued { run_id } => ("queued-run.cancel", json!({"runId":run_id})),
        PromoteQueued { run_id } => {
            if let Some(active) = active_run {
                (
                    "queued-message.promote-to-steer",
                    json!({"queuedRunId":run_id,"targetRunId":active}),
                )
            } else {
                ("queued-run.start", json!({"runId":run_id}))
            }
        }
        EditQueued { run_id, text } => {
            let projection = rpc
                .call("orchestration.getThreadProjection", json!({"threadId":id}))
                .await?;
            let message = values(&projection["runs"])
                .find(|run| run["id"] == run_id)
                .and_then(|run| {
                    values(&projection["messages"])
                        .find(|message| message["id"] == run["userMessageId"])
                })
                .ok_or("Could not read the queued message")?;
            let mut payload = queued_edit(text, message)?;
            payload["runId"] = json!(run_id);
            ("queued-run.edit", payload)
        }
        SetModel(model) => (
            "thread.model-selection.set",
            json!({"modelSelection":encode_model(&model)}),
        ),
        SetRuntimeMode(mode) => ("thread.runtime-mode.set", json!({"runtimeMode":mode})),
        SetPlanMode(plan) => (
            "thread.interaction-mode.set",
            json!({"interactionMode":interaction(plan)}),
        ),
        Respond {
            request_id,
            decision,
        } => (
            "runtime-request.respond",
            json!({"requestId":request_id,
            "decision":match decision {
                Decision::Accept => "accept",
                Decision::AcceptForSession => "acceptForSession",
                Decision::Decline => "decline",
                Decision::Cancel => "cancel",
            }}),
        ),
        Answer {
            request_id,
            answers,
        } => {
            let mut map = Map::new();
            for (id, answers) in answers {
                let selected = multi
                    .get(&id)
                    .is_some_and(|options| answers.iter().all(|answer| options.contains(answer)));
                if selected || answers.len() > 1 {
                    map.insert(id, json!(answers));
                } else if let Some(answer) = answers.into_iter().next() {
                    map.insert(id, json!(answer));
                }
            }
            (
                "runtime-request.respond",
                json!({"requestId":request_id,"answers":map}),
            )
        }
        DismissQuestions { request_id } => {
            ("thread.user-input.dismiss", json!({"requestId":request_id}))
        }
        Revert {
            checkpoint_id,
            scope_id,
        } => (
            "checkpoint.rollback",
            json!({"checkpointId":checkpoint_id,"scopeId":scope_id,"restoreFiles":true}),
        ),
    };
    dispatch(rpc, id, kind, payload).await?;
    Ok(())
}

pub(crate) async fn project(
    rpc: &Rpc,
    kind: &str,
    id: String,
    mut payload: Value,
) -> Result<(), String> {
    payload["type"] = json!(kind);
    payload["commandId"] = json!(uuid());
    payload["projectId"] = json!(id);
    rpc.call("projects.mutate", payload).await?;
    Ok(())
}

pub(crate) async fn history(auth: &Auth, id: &str, cursor: &str) -> Result<Value, String> {
    let mut url = auth.origin.clone();
    url.path_segments_mut()
        .expect("HTTP origin")
        .clear()
        .extend(["api", "orchestration", "threads", id, "history"]);
    auth.request(reqwest::Method::GET, url)
        .header("x-t3-orchestration-protocol", "2")
        .query(&[("cursor", cursor), ("view", "activity")])
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| "Could not load earlier thread history".to_owned())?
        .json()
        .await
        .map_err(|_| "Invalid thread history response".to_owned())
}

pub(crate) async fn upload(rpc: &Rpc, auth: &Auth, path: PathBuf) -> Result<Reply, String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .ok_or("Choose a file with a valid UTF-8 name")?
        .trim()
        .to_owned();
    let meta = tokio::fs::metadata(&path)
        .await
        .map_err(|_| "Could not inspect the attachment")?;
    if !meta.is_file() {
        return Err("Choose a regular file to upload".into());
    }
    let mime = mime_guess::from_path(&path).first_or_octet_stream();
    let mime = mime.essence_str();
    let image = matches!(
        mime,
        "image/gif" | "image/png" | "image/jpeg" | "image/webp"
    );
    let limit = if image { 10 } else { 50 } * 1024 * 1024;
    let size = meta.len();
    if size == 0 || size > limit {
        return Err("The attachment is empty or exceeds the upload limit".into());
    }
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| "Could not open the attachment")?;
    let mut wire = json!({"type":if image { "image" } else { "file" }, "name":name,"mimeType":mime,"sizeBytes":size});
    let prepared = rpc
        .call("attachments.createUploadUrl", wire.clone())
        .await?;
    let id = prepared["attachmentId"]
        .as_str()
        .ok_or("The server did not provide an attachment ID")?;
    let transfer = async {
        let raw = prepared["relativeUrl"]
            .as_str()
            .ok_or("The server did not provide an upload URL")?;
        let relative = raw.strip_prefix("/api/attachments/upload/").filter(|part| {
            !matches!(*part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        });
        if relative.is_none() {
            return Err("The server provided an invalid upload URL");
        }
        let url = auth
            .origin
            .join(raw)
            .map_err(|_| "The server provided an invalid upload URL")?;
        let stream = tokio_util::io::ReaderStream::new(tokio::io::AsyncReadExt::take(file, size));
        let response = auth
            .http
            .post(url)
            .header("content-type", mime)
            .header("content-length", size)
            .timeout(Duration::from_secs(120))
            .body(reqwest::Body::wrap_stream(stream))
            .send()
            .await
            .map_err(|_| "The attachment transfer failed")?;
        if !response.status().is_success() {
            return Err("The server rejected the attachment");
        }
        Ok(())
    }
    .await;
    if let Err(error) = transfer {
        let _ = rpc
            .call("attachments.delete", json!({"attachmentId":id}))
            .await;
        return Err(error.into());
    }
    wire["id"] = json!(id);
    Ok(Reply::Uploaded(Attachment { name, wire }))
}

pub(crate) fn path_title(path: &str) -> String {
    // A Windows server's paths, which `Path` does not split on Unix.
    if !path.starts_with('/')
        && let Some((_, name)) = path.trim_end_matches('\\').rsplit_once('\\')
    {
        return name.to_owned();
    }
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
        .to_owned()
}

async fn provider_catalog(
    rpc: &Rpc,
    instance_id: &str,
    cwd: &str,
    providers: &Value,
) -> Result<Reply, String> {
    let refreshed = rpc
        .call(
            "server.refreshProviders",
            json!({"instanceId": instance_id, "cwd": cwd, "workspaceSnapshotsOnDemand": true}),
        )
        .await?;
    let matching_provider = |provider: &&Value| provider["instanceId"] == instance_id;
    let provider = values(&refreshed["providers"])
        .find(matching_provider)
        .unwrap_or(&Value::Null);
    let global = values(providers)
        .find(matching_provider)
        .unwrap_or(&Value::Null);
    let snapshot = values(&provider["workspaceSnapshots"])
        .find(|snapshot| snapshot["cwd"] == cwd)
        .unwrap_or(&Value::Null);
    let entries = |field: &str| {
        if snapshot[field].is_array() {
            &snapshot[field]
        } else if values(&provider[field]).next().is_some() {
            &provider[field]
        } else {
            // On-demand replies can omit the global catalog; it arrives on the config stream.
            &global[field]
        }
    };
    Ok(Reply::Catalog {
        skills: skills(entries("skills")),
        slash_commands: slash_commands(entries("slashCommands")),
    })
}

pub(crate) async fn query(
    rpc: &Rpc,
    query: Query,
    threads: HashMap<String, Value>,
    providers: &Value,
) -> Result<Reply, String> {
    let empty = json!({});
    match query {
        Query::BrowseFolders { path } => {
            let data = rpc
                .call("filesystem.browse", json!({"partialPath":path}))
                .await?;
            Ok(Reply::Folders {
                path: string(&data["parentPath"]),
                folders: values(&data["entries"])
                    .map(|entry| (string(&entry["name"]), string(&entry["fullPath"])))
                    .collect(),
            })
        }
        Query::Diff { thread_id } => {
            let projection = rpc
                .call(
                    "orchestration.getThreadProjection",
                    json!({"threadId":thread_id}),
                )
                .await?;
            let ordinal = values(&projection["checkpoints"])
                .filter(|checkpoint| checkpoint["status"] == "ready")
                .filter_map(|checkpoint| checkpoint["appRunOrdinal"].as_u64())
                .max();
            let Some(ordinal) = ordinal else {
                return Ok(Reply::Diff(String::new()));
            };
            let data = rpc
                .call(
                    "orchestration.getFullThreadDiff",
                    json!({"threadId":thread_id,"toTurnCount":ordinal}),
                )
                .await?;
            let mut diff = string(&data["diff"]);
            for repository in values(&data["repositories"]) {
                if !diff.is_empty() {
                    diff.push_str("\n\n");
                }
                diff.push_str(strval(&repository["name"]));
                diff.push('\n');
                diff.push_str(strval(&repository["diff"]));
            }
            Ok(Reply::Diff(diff))
        }
        Query::SearchThreads { text } => search_threads(rpc, &text, &threads).await,
        Query::ArchivedThreads => {
            let result = rpc
                .call("orchestration.getArchivedShellSnapshot", empty)
                .await?;
            let mut rows: Vec<_> = values(&result["threads"])
                .filter(|thread| listed(thread))
                .collect();
            rows.sort_unstable_by_key(|thread| {
                (Reverse(time(&thread["archivedAt"])), strval(&thread["id"]))
            });
            Ok(Reply::Threads(
                rows.into_iter()
                    .map(|thread| SearchHit {
                        thread_id: string(&thread["id"]),
                        title: string(&thread["title"]),
                        snippet: string(&thread["latestVisibleMessage"]["text"]),
                    })
                    .collect(),
            ))
        }
        Query::SearchFiles { cwd, text } => {
            let text = truncate_utf16(text.trim(), 256);
            let result = rpc
                .call(
                    "projects.searchEntries",
                    json!({"cwd":cwd,"query":text,"limit":100,"kind":"file"}),
                )
                .await?;
            Ok(Reply::Files(
                values(&result["entries"])
                    .map(|entry| string(&entry["path"]))
                    .collect(),
            ))
        }
        Query::Branches { cwd } => {
            let mut branches = Vec::new();
            let mut cursor = None;
            loop {
                let mut input = json!({"cwd":cwd,"refKind":"all","limit":100});
                if let Some(cursor) = cursor {
                    input["cursor"] = json!(cursor);
                }
                let result = rpc.call("vcs.listRefs", input).await?;
                branches.extend(
                    values(&result["refs"])
                        .map(|entry| (string(&entry["name"]), entry["current"] == true)),
                );
                let next = result["nextCursor"].as_u64();
                if next.is_none() || next <= cursor {
                    break;
                }
                cursor = next;
            }
            Ok(Reply::Branches(branches))
        }
        Query::SwitchBranch { cwd, name } => rpc
            .call("vcs.switchRef", json!({"cwd":cwd,"refName":name}))
            .await
            .map(|_| Reply::Done),
        Query::CreateBranch { cwd, name } => rpc
            .call(
                "vcs.createRef",
                json!({"cwd":cwd,"refName":name,"switchRef":true}),
            )
            .await
            .map(|_| Reply::Done),
        Query::GitStatus { cwd } => {
            let status = rpc
                .call("vcs.refreshStatus", json!({"cwd":cwd,"localOnly":true}))
                .await?;
            if status["isRepo"] == false {
                return Ok(Reply::Text("This folder has no Git repository".into()));
            }
            let branch = status["refName"].as_str().unwrap_or("Detached HEAD");
            let mut output = branch.to_owned();
            for file in values(&status["workingTree"]["files"]) {
                output.push_str(&format!(
                    "\n{}  +{} -{}",
                    strval(&file["path"]),
                    file["insertions"],
                    file["deletions"]
                ));
            }
            Ok(Reply::Text(output))
        }
        Query::GitPull { cwd } => {
            let result = rpc.call("vcs.pull", json!({"cwd":cwd})).await?;
            let branch = result["refName"].as_str().unwrap_or("Current branch");
            let detail = if result["status"] == "skipped_up_to_date" {
                format!("{branch} is up to date")
            } else if let Some(upstream) = result["upstreamRef"].as_str() {
                format!("Updated {branch} from {upstream}")
            } else {
                format!("Updated {branch}")
            };
            Ok(Reply::Text(detail))
        }
        Query::GitAction {
            cwd,
            thread_id,
            action,
        } => {
            if !matches!(
                action.as_str(),
                "commit" | "push" | "commit_push" | "create_pr" | "commit_push_pr"
            ) {
                return Err("Unknown Git action".into());
            }
            let mut payload = json!({"cwd":cwd,"action":action,"actionId":uuid()});
            if let Some(id) = thread_id {
                if let Some(thread) = threads.get(&id) {
                    payload["projectId"] = thread["projectId"].clone();
                }
                payload["threadId"] = json!(id);
            }
            let progress = rpc.stream("git.runStackedAction", payload).await?;
            for status in values(&progress).rev() {
                let kind = strval(&status["kind"]);
                if kind == "action_failed" {
                    return Err(string(&status["message"]));
                }
                if kind == "action_finished" {
                    let result = &status["result"];
                    return Ok(Reply::Text(
                        result["toast"]["title"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| text_value(result)),
                    ));
                }
            }
            Err("The server did not report the Git action result".into())
        }
        Query::PullRequests => {
            let result = rpc
                .call("pullRequests.list", json!({"state":"open","limit":100}))
                .await?;
            Ok(Reply::PullRequests(
                values(&result["entries"])
                    .map(|entry| PullRequest {
                        project_id: string(&entry["projectId"]),
                        repository: string(&entry["repository"]),
                        host: entry["host"].as_str().map(str::to_owned).or_else(|| {
                            url::Url::parse(strval(&entry["url"]))
                                .ok()?
                                .host_str()
                                .map(str::to_owned)
                        }),
                        number: entry["number"].as_u64().unwrap_or_default(),
                        title: string(&entry["title"]),
                    })
                    .collect(),
            ))
        }
        Query::PullRequest {
            project_id,
            repository,
            host,
            number,
        } => {
            let mut payload =
                json!({"projectId":project_id,"repository":repository,"number":number});
            if let Some(host) = host {
                payload["host"] = json!(host);
            }
            let result = rpc.call("pullRequests.detail", payload).await?;
            Ok(Reply::Text(format!(
                "#{} {}\n{} • {} → {}\n{}\n\n{}",
                number,
                strval(&result["title"]),
                strval(&result["state"]),
                strval(&result["headBranch"]),
                strval(&result["baseBranch"]),
                strval(&result["url"]),
                strval(&result["body"])
            )))
        }
        Query::RefreshUsageLimits => rpc
            .call("server.refreshProviders", json!({"limitsOnly": true}))
            .await
            .map(|_| Reply::LimitsRefreshed),
        Query::UsageSummary { days } => crate::usage::query(rpc, days)
            .await
            .map(|summary| Reply::UsageSummary(Box::new(summary))),
        Query::ProviderCatalog { instance_id, cwd } => {
            provider_catalog(rpc, &instance_id, &cwd, providers).await
        }
        Query::Settings => rpc
            .call("server.getSettings", empty)
            .await
            .map(Reply::Settings),
        Query::UpdateSettings(patch) => rpc
            .call("server.updateSettings", json!({"patch":patch}))
            .await
            .map(Reply::Settings),
    }
}

fn text_value(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

fn truncate_utf16(text: &str, max: usize) -> &str {
    let mut used = 0;
    for (index, ch) in text.char_indices() {
        used += ch.len_utf16();
        if used > max {
            return &text[..index];
        }
    }
    text
}

async fn search_threads(
    rpc: &Rpc,
    text: &str,
    threads: &HashMap<String, Value>,
) -> Result<Reply, String> {
    let text = truncate_utf16(text.trim(), 200);
    let needle = text.to_lowercase();
    let mut local: Vec<_> = threads
        .values()
        .filter(|thread| {
            listed(thread)
                && thread["archivedAt"].is_null()
                && strval(&thread["title"]).to_lowercase().contains(&needle)
        })
        .collect();
    local.sort_unstable_by_key(|thread| {
        (Reverse(time(&thread["updatedAt"])), strval(&thread["id"]))
    });
    let mut hits: Vec<_> = local
        .into_iter()
        .take(50)
        .map(|thread| SearchHit {
            thread_id: string(&thread["id"]),
            title: string(&thread["title"]),
            snippet: String::new(),
        })
        .collect();
    if text.encode_utf16().count() >= 2 {
        let result = rpc
            .call(
                "orchestration.searchThreads",
                json!({"query":text,"limit":50}),
            )
            .await?;
        let mut ids: HashSet<_> = hits.iter().map(|hit| hit.thread_id.clone()).collect();
        let matches: Vec<_> = values(&result["matches"])
            .filter(|entry| {
                let id = strval(&entry["threadId"]);
                threads.get(id).is_none_or(listed) && ids.insert(id.to_owned())
            })
            .take(50)
            .collect();
        let missing: Vec<_> = matches
            .iter()
            .map(|entry| strval(&entry["threadId"]))
            .filter(|id| !threads.contains_key(*id))
            .collect();
        let titles = if missing.is_empty() {
            Value::Null
        } else {
            rpc.call(
                "orchestration.getThreadTitles",
                json!({"threadIds":missing}),
            )
            .await
            .unwrap_or_default()
        };
        hits.extend(matches.into_iter().map(|entry| {
            let id = string(&entry["threadId"]);
            let title = threads
                .get(&id)
                .and_then(|thread| thread["title"].as_str())
                .or(titles[&id].as_str())
                .unwrap_or(&id)
                .to_owned();
            SearchHit {
                thread_id: id,
                title,
                snippet: string(&entry["snippet"]),
            }
        }));
    }
    Ok(Reply::Threads(hits))
}

pub(crate) fn usage(raw: &Value, sources: &Value) -> Vec<UsageWindow> {
    let mut windows = Vec::new();
    let mut fingerprints = HashSet::new();
    for provider in values(raw).filter(|provider| provider["enabled"] != false) {
        let name = provider["displayName"]
            .as_str()
            .unwrap_or(strval(&provider["instanceId"]));
        let limits = &provider["usageLimits"];
        if let Some(fingerprint) = limits["credentialFingerprint"].as_str()
            && !fingerprints.insert((strval(&provider["driver"]), fingerprint))
        {
            continue;
        }
        add_windows(&mut windows, name, limits);
    }
    for source in values(sources) {
        let name = strval(&source["label"]);
        for account in values(&source["accounts"]) {
            let name = format!(
                "{name} · {}",
                account["email"]
                    .as_str()
                    .unwrap_or(strval(&account["driver"]))
            );
            add_windows(&mut windows, &name, &account["usageLimits"]);
        }
        for account in values(&source["quotaAccounts"]) {
            let name = format!("{name} · {}", strval(&account["label"]));
            add_windows(&mut windows, &name, account);
        }
    }
    windows
}

fn add_windows(windows: &mut Vec<UsageWindow>, provider: &str, limits: &Value) {
    windows.extend(values(&limits["windows"]).map(|window| {
        UsageWindow {
            provider: provider.to_owned(),
            label: string(&window["label"]),
            used_percent: window["usedPercent"].as_f64(),
            resets_at: time(&window["resetsAt"]),
            detail: values(&window["modelIds"])
                .map(strval)
                .collect::<Vec<_>>()
                .join(", "),
            ..UsageWindow::default()
        }
    }));
    let credits = &limits["resetCredits"];
    // Resets that refill different things are listed apart.
    let options: Vec<&Value> = values(&credits["options"]).collect();
    let banked = |label: String, credit: &Value, expires: &str| {
        Some(UsageWindow {
            provider: provider.to_owned(),
            label,
            banked: credit["availableCount"].as_u64().filter(|count| *count > 0),
            expires_at: time(&credit[expires]),
            ..UsageWindow::default()
        })
        .filter(|row| row.banked.is_some())
    };
    if options.is_empty() {
        windows.extend(banked("Banked resets".into(), credits, "nextExpiresAt"));
    } else {
        windows.extend(
            options
                .into_iter()
                .filter_map(|option| banked(string(&option["label"]), option, "expiresAt")),
        );
    }
    let detail = if limits["needsUsageAccess"] == true {
        Some("Usage access required")
    } else {
        limits["unavailable"]["message"].as_str()
    };
    if let Some(detail) = detail {
        windows.push(UsageWindow {
            provider: provider.to_owned(),
            label: "Usage limits".into(),
            detail: detail.to_owned(),
            ..UsageWindow::default()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn provider_catalog_prefers_workspace_entries_and_falls_back_per_list() {
        let rpc = Rpc::mock(|tag, payload| {
            let cwd = payload["cwd"].as_str().unwrap();
            assert_eq!(tag, "server.refreshProviders");
            assert_eq!(
                payload,
                json!({"instanceId": "claude", "cwd": cwd, "workspaceSnapshotsOnDemand": true})
            );
            Ok(json!({"providers": [
                {"instanceId": "other", "skills": [{"name": "other"}]},
                {
                    "instanceId": "claude",
                    "skills": [],
                    "slashCommands": [{"name": "global-command", "description": "Global command"}],
                    "workspaceSnapshots": [
                        {"cwd": "/other", "skills": [{"name": "wrong-workspace"}]},
                        {"cwd": "/empty", "skills": [], "slashCommands": []},
                        {"cwd": "/partial", "skills": []},
                        {
                            "cwd": "/workspace",
                            "skills": [
                                {"name": "skill", "enabled": false},
                                {"name": "hidden", "userInvocable": false},
                                {"name": "skill", "shortDescription": "Short", "description": "Long"},
                                {"name": "skill", "description": "Duplicate"},
                                {"name": "another", "description": "Description"}
                            ],
                            "slashCommands": [
                                {"name": "command", "description": "Workspace command"},
                                {"name": "command", "description": "Duplicate"}
                            ]
                        }
                    ]
                }
            ]}))
        });
        let providers = json!([{"instanceId": "claude", "skills": [
            {"name": "hidden", "userInvocable": false},
            {"name": "global-skill", "shortDescription": "Global skill"},
            {"name": "global-skill", "description": "Duplicate"}
        ]}]);
        for (cwd, expected_skills, expected_commands) in [
            (
                "/workspace",
                vec![("skill", "Short"), ("another", "Description")],
                vec![("command", "Workspace command")],
            ),
            ("/empty", vec![], vec![]),
            (
                "/partial",
                vec![],
                vec![("global-command", "Global command")],
            ),
            (
                "/missing",
                vec![("global-skill", "Global skill")],
                vec![("global-command", "Global command")],
            ),
        ] {
            let reply = query(
                &rpc,
                Query::ProviderCatalog {
                    instance_id: "claude".into(),
                    cwd: cwd.into(),
                },
                HashMap::new(),
                &providers,
            )
            .await
            .unwrap();
            let Reply::Catalog {
                skills,
                slash_commands,
            } = reply
            else {
                panic!("Expected a catalog reply, got {reply:?}");
            };
            let entries = |names: Vec<Named>| {
                names
                    .into_iter()
                    .map(|n| (n.name, n.description))
                    .collect::<Vec<_>>()
            };
            let owned = |names: Vec<(&str, &str)>| {
                names
                    .into_iter()
                    .map(|(name, description)| (name.to_owned(), description.to_owned()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(entries(skills), owned(expected_skills), "{cwd}");
            assert_eq!(entries(slash_commands), owned(expected_commands), "{cwd}");
        }
    }

    #[tokio::test]
    async fn interrupt_ends_the_parent_task_then_stops_the_app_owned_child() {
        let (sent, received) = std::sync::mpsc::channel();
        let rpc = Rpc::mock(move |tag, payload| {
            assert_eq!(tag, "orchestration.dispatchCommand");
            let parent_stop = payload["type"] == "subagent.stop";
            sent.send(payload).unwrap();
            if parent_stop {
                // Older servers can reject the parent task command.
                Err("Unsupported parent task stop".into())
            } else {
                Ok(json!({}))
            }
        });
        interrupt(
            &rpc,
            "child",
            InterruptContext {
                targets: vec![StopTarget {
                    parent_id: "parent".into(),
                    run_id: "run".into(),
                    id: "task".into(),
                    app_owned: true,
                }],
                child_parent: None,
            },
        )
        .await
        .unwrap();
        let calls: Vec<_> = received.try_iter().collect();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["type"], "subagent.stop");
        assert_eq!(calls[0]["threadId"], "parent");
        assert_eq!(calls[0]["runId"], "run");
        assert_eq!(calls[0]["subagentId"], "task");
        assert_eq!(calls[1]["type"], "thread.stop");
        assert_eq!(calls[1]["threadId"], "child");
    }

    #[tokio::test]
    async fn interrupt_routes_a_native_child_to_its_parent_provider_session() {
        let (sent, received) = std::sync::mpsc::channel();
        let rpc = Rpc::mock(move |tag, payload| {
            let response = match (tag, payload["threadId"].as_str().unwrap()) {
                ("orchestration.getThreadProjection", "child") => json!({
                    "thread":{"lineage":{"relationshipToParent":"subagent","parentThreadId":"parent"}}
                }),
                ("orchestration.getThreadProjection", "parent") => json!({"subagents":[{
                    "id":"task","runId":"run","status":"running","origin":"provider_native",
                    "childThreadId":"child"
                }]}),
                ("orchestration.dispatchCommand", "parent") => json!({}),
                _ => panic!("Unexpected RPC call"),
            };
            sent.send((tag.to_owned(), payload)).unwrap();
            Ok(response)
        });
        interrupt(&rpc, "child", InterruptContext::default())
            .await
            .unwrap();
        let calls: Vec<_> = received.try_iter().collect();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[2].1["type"], "subagent.stop");
        assert_eq!(calls[2].1["threadId"], "parent");
        assert_eq!(calls[2].1["runId"], "run");
        assert_eq!(calls[2].1["subagentId"], "task");
    }
}

#[cfg(test)]
mod request_tests {
    use super::*;

    #[test]
    fn cards_are_answered_in_the_servers_shapes_and_secrets_never_print() {
        let one = RequestAnswer::Save(vec![(String::new(), Secret("hunter2 ".into()))]);
        assert!(!format!("{one:?}").contains("hunter2"));
        let (method, input) = request_call("t", "i", one).unwrap();
        assert_eq!(method, "secrets.answerRequest");
        assert_eq!(input["answer"], json!({"type":"save","secret":"hunter2"}));
        let two = RequestAnswer::Save(vec![
            ("user".into(), Secret("a".into())),
            ("pass".into(), Secret("b".into())),
        ]);
        let (_, input) = request_call("t", "i", two).unwrap();
        assert_eq!(input["answer"]["values"], json!({"user":"a","pass":"b"}));
        let bare = |url: Option<&str>| RequestAnswer::Link {
            code: Secret("abc".into()),
            url: url.map(Into::into),
            access: "auto".into(),
        };
        assert!(request_call("t", "i", bare(None)).is_err());
        let (_, input) = request_call("t", "i", bare(Some("https://box.example"))).unwrap();
        assert_eq!(input["answer"]["pairingCode"], "abc");
    }
}
