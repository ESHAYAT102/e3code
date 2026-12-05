use crate::model::{Event, TerminalAction, TerminalSnapshot, TerminalSummary, TerminalUpdate};
use crate::rpc::{Rpc, Update};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::mpsc::Sender;
use std::time::Duration;
use tokio::task::JoinSet;
use tokio::time::Instant;

pub(crate) const METADATA: u64 = 3;
// Thread subscriptions count up from 4. Unary RPCs count up from 1 << 32.
const FIRST_STREAM: u64 = 1 << 31;
const MAX_PENDING: usize = 128;
const ATTACH_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_WRITE_UNITS: usize = 65_536;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Key {
    pub thread: String,
    pub terminal: String,
}

impl Key {
    fn payload(&self) -> Value {
        json!({"threadId": self.thread, "terminalId": self.terminal})
    }
}

#[derive(Clone)]
pub(crate) struct Launch {
    pub root: String,
    pub cwd: String,
    pub worktree: Option<String>,
}

impl Launch {
    pub fn new(root: String, worktree: Option<String>) -> Self {
        Self {
            cwd: worktree.clone().unwrap_or_else(|| root.clone()),
            root,
            worktree,
        }
    }
}

#[derive(Clone)]
struct Attachment {
    launch: Launch,
    grid: (u16, u16),
    resume: bool,
}

impl Attachment {
    fn payload(&self, key: &Key, restart: bool) -> Value {
        let mut env = json!({"T3CODE_PROJECT_ROOT": self.launch.root});
        if let Some(worktree) = &self.launch.worktree {
            env["T3CODE_WORKTREE_PATH"] = json!(worktree);
        }
        json!({
            "threadId": key.thread, "terminalId": key.terminal,
            "cwd": self.launch.cwd, "worktreePath": self.launch.worktree,
            "cols": self.grid.0, "rows": self.grid.1, "env": env,
            "resume": self.resume, "restartIfNotRunning": restart
        })
    }
}

enum Work {
    Attach(Attachment, bool),
    Action(TerminalAction),
}

#[derive(Default)]
struct Session {
    attachment: Option<Attachment>,
    stream: Option<u64>,
    awaiting_snapshot: Option<Instant>,
    pending: VecDeque<Work>,
    busy: Option<Operation>,
    pid: Option<u64>,
    closed: bool,
}

#[derive(Clone, Copy)]
enum Operation {
    Attach,
    Close,
    Input,
    Clear,
    Other,
}

pub(crate) struct Completion(Key, Operation, Result<(), String>);

pub(crate) struct Terminals {
    events: Sender<Event>,
    sessions: HashMap<Key, Session>,
    streams: HashMap<u64, Key>,
    summaries: BTreeMap<Key, TerminalSummary>,
    has_metadata: bool,
    next_stream: u64,
    pub jobs: JoinSet<Completion>,
}

impl Terminals {
    pub fn new(events: Sender<Event>) -> Self {
        Self {
            events,
            sessions: HashMap::new(),
            streams: HashMap::new(),
            summaries: BTreeMap::new(),
            has_metadata: false,
            next_stream: FIRST_STREAM,
            jobs: JoinSet::new(),
        }
    }

    pub fn location(&self, key: &Key) -> Option<&TerminalSummary> {
        self.summaries.get(key)
    }

    pub fn previous_launch(&self, key: &Key) -> Option<Launch> {
        Some(self.sessions.get(key)?.attachment.as_ref()?.launch.clone())
    }

    pub fn list(&self, thread: &str) {
        if self.has_metadata {
            let start = Key {
                thread: thread.into(),
                terminal: String::new(),
            };
            let terminals = self
                .summaries
                .range(start..)
                .take_while(|(key, _)| key.thread == thread)
                .map(|(_, summary)| summary.clone())
                .collect();
            let _ = self.events.send(Event::Terminals {
                thread_id: thread.into(),
                terminals,
            });
        }
    }

    pub fn event(&self, key: &Key, update: TerminalUpdate) {
        let _ = self.events.send(Event::Terminal {
            thread_id: key.thread.clone(),
            terminal_id: key.terminal.clone(),
            update,
        });
    }

    pub fn reset_environment(&mut self) {
        self.sessions.clear();
        self.summaries.clear();
    }

    pub fn disconnected(&mut self) {
        self.jobs.abort_all();
        self.jobs = JoinSet::new();
        self.has_metadata = false;
        self.streams.clear();
        let events = &self.events;
        self.sessions.retain(|key, session| {
            if matches!(session.busy, Some(Operation::Close | Operation::Clear))
                || matches!(session.busy, Some(Operation::Input)) && session.pid.is_some()
                || session.pending.iter().any(|work| {
                    matches!(
                        work,
                        Work::Action(
                            TerminalAction::Write(_)
                                | TerminalAction::WriteReply(_)
                                | TerminalAction::Clear
                                | TerminalAction::Close
                        )
                    )
                })
            {
                let _ = events.send(Event::Terminal {
                    thread_id: key.thread.clone(),
                    terminal_id: key.terminal.clone(),
                    update: TerminalUpdate::Error(
                        "The connection closed during a terminal operation".into(),
                    ),
                });
            }
            if session
                .pending
                .iter()
                .any(|work| matches!(work, Work::Action(TerminalAction::Detach)))
            {
                return false;
            }
            session.busy = None;
            session.pending.clear();
            session.awaiting_snapshot = None;
            session.stream = None;
            session.pid = None;
            session.attachment.is_some()
        });
    }

    pub fn offline(&mut self, key: &Key, action: TerminalAction) {
        match action {
            TerminalAction::Detach => {
                self.sessions.remove(key);
            }
            TerminalAction::Resize { cols, rows } if self.sessions.contains_key(key) => {
                if let Some(attachment) = self
                    .sessions
                    .get_mut(key)
                    .and_then(|session| session.attachment.as_mut())
                {
                    attachment.grid = grid(cols, rows);
                }
            }
            _ => self.event(
                key,
                TerminalUpdate::Error("The server is disconnected".into()),
            ),
        }
    }

    pub fn reconnect(&mut self) {
        for session in self.sessions.values_mut() {
            if let Some(attachment) = &session.attachment {
                session
                    .pending
                    .push_back(Work::Attach(attachment.clone(), false));
            }
        }
    }

    pub fn command(&mut self, key: Key, action: TerminalAction, launch: Option<Launch>) {
        let work = match action {
            TerminalAction::Open { cols, rows }
            | TerminalAction::OpenDraft { cols, rows, .. }
            | TerminalAction::Restart { cols, rows } => {
                let Some(launch) = launch else {
                    self.event(
                        &key,
                        TerminalUpdate::Error("The terminal workspace is unavailable".into()),
                    );
                    return;
                };
                Work::Attach(
                    Attachment {
                        launch,
                        grid: grid(cols, rows),
                        resume: false,
                    },
                    matches!(action, TerminalAction::Restart { .. }),
                )
            }
            TerminalAction::Write(ref data) | TerminalAction::WriteReply(ref data)
                if data.is_empty() =>
            {
                return;
            }
            other => Work::Action(other),
        };
        let session = self.sessions.entry(key.clone()).or_default();
        if let Work::Action(TerminalAction::Resize { .. }) = work
            && matches!(
                session.pending.back(),
                Some(Work::Action(TerminalAction::Resize { .. }))
            )
        {
            *session.pending.back_mut().unwrap() = work;
        } else if session.pending.len() >= MAX_PENDING
            && !matches!(
                work,
                Work::Action(TerminalAction::Detach | TerminalAction::Close)
            )
        {
            self.event(
                &key,
                TerminalUpdate::Error("The terminal input queue is full".into()),
            );
        } else {
            session.pending.push_back(work);
        }
    }

    pub fn tick(&mut self, rpc: &Rpc) {
        let now = Instant::now();
        let expired: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, session)| {
                session
                    .awaiting_snapshot
                    .is_some_and(|deadline| deadline <= now)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in expired {
            let session = self.sessions.get_mut(&key).unwrap();
            session.awaiting_snapshot = None;
            session.pending.retain(|work| {
                matches!(work, Work::Attach(..) | Work::Action(TerminalAction::Close))
            });
            session
                .pending
                .push_front(Work::Action(TerminalAction::Detach));
            self.event(
                &key,
                TerminalUpdate::Error("The terminal did not send a snapshot in time".into()),
            );
        }
        let ready: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, session)| ready(session))
            .map(|(key, _)| key.clone())
            .collect();
        for key in ready {
            self.advance(key, rpc.clone());
        }
        self.sessions.retain(|_, session| {
            session.attachment.is_some() || session.busy.is_some() || !session.pending.is_empty()
        });
    }

    fn advance(&mut self, key: Key, rpc: Rpc) {
        let session = self.sessions.get_mut(&key).unwrap();
        let work = session.pending.pop_front().unwrap();
        match work {
            Work::Attach(attachment, restart) => {
                session.busy = Some(Operation::Attach);
                let previous = session.stream.take();
                if let Some(previous) = previous {
                    self.streams.remove(&previous);
                }
                let id = self.next_stream;
                self.next_stream += 1;
                self.streams.insert(id, key.clone());
                session.stream = Some(id);
                session.awaiting_snapshot = Some(Instant::now() + ATTACH_TIMEOUT);
                session.pid = None;
                session.closed = false;
                let payload = attachment.payload(&key, restart);
                session.attachment = Some(attachment);
                self.jobs.spawn(async move {
                    if let Some(previous) = previous {
                        rpc.cancel(previous).await;
                    }
                    let result = rpc.subscribe(id, "terminal.attach", payload).await;
                    Completion(key, Operation::Attach, result)
                });
            }
            Work::Action(TerminalAction::Detach) => {
                session.busy = Some(Operation::Other);
                let previous = session.stream.take();
                if let Some(previous) = previous {
                    self.streams.remove(&previous);
                }
                session.attachment = None;
                session.awaiting_snapshot = None;
                self.jobs.spawn(async move {
                    if let Some(previous) = previous {
                        rpc.cancel(previous).await;
                    }
                    Completion(key, Operation::Other, Ok(()))
                });
            }
            Work::Action(action) => {
                if let TerminalAction::Resize { cols, rows } = action
                    && let Some(attachment) = &mut session.attachment
                {
                    attachment.grid = grid(cols, rows);
                }
                let op = match action {
                    TerminalAction::Close => Operation::Close,
                    TerminalAction::Write(_) | TerminalAction::WriteReply(_) => Operation::Input,
                    TerminalAction::Clear => Operation::Clear,
                    _ => Operation::Other,
                };
                session.busy = Some(op);
                let pid = session.pid;
                self.jobs.spawn(async move {
                    let result = operate(&rpc, &key, action, pid).await;
                    Completion(key, op, result)
                });
            }
        }
    }

    pub fn complete(&mut self, Completion(key, op, result): Completion, rpc: &Rpc) {
        let Some(session) = self.sessions.get_mut(&key) else {
            return;
        };
        session.busy = None;
        match (op, result) {
            (Operation::Close, Ok(())) => {
                let saw_close = session.closed;
                session.closed = true;
                session.attachment = None;
                session.pid = None;
                if session.stream.is_some() && !saw_close {
                    session.awaiting_snapshot = None;
                    session
                        .pending
                        .push_front(Work::Action(TerminalAction::Detach));
                }
                if !saw_close {
                    self.event(&key, TerminalUpdate::Closed);
                }
            }
            (op, Err(error)) => {
                if matches!(op, Operation::Attach) {
                    if let Some(id) = session.stream.take() {
                        self.streams.remove(&id);
                    }
                    session.attachment = None;
                    session.awaiting_snapshot = None;
                }
                self.event(&key, TerminalUpdate::Error(error));
            }
            _ => {}
        }
        if self.sessions.get(&key).is_some_and(ready) {
            self.advance(key, rpc.clone());
        }
    }

    pub fn update(&mut self, update: Update, selected: Option<&str>) -> Option<Update> {
        match update {
            Update::Data(METADATA, frames) => self.metadata(frames, selected),
            Update::End(METADATA, _) => self.has_metadata = false,
            Update::Data(id, frames) if id >= FIRST_STREAM => {
                if let Some(key) = self.streams.get(&id).cloned() {
                    self.output(&key, frames);
                }
            }
            Update::End(id, result) if id >= FIRST_STREAM => {
                if let Some(key) = self.streams.remove(&id) {
                    let session = self.sessions.get_mut(&key).unwrap();
                    session.stream = None;
                    session.awaiting_snapshot = None;
                    if session.attachment.take().is_some() {
                        self.event(
                            &key,
                            TerminalUpdate::Error(
                                result
                                    .err()
                                    .unwrap_or_else(|| "The terminal stream ended".into()),
                            ),
                        );
                    }
                }
            }
            other => return Some(other),
        }
        None
    }

    fn metadata(&mut self, frames: Vec<Value>, selected: Option<&str>) {
        let mut changed = BTreeSet::new();
        for mut frame in frames {
            match frame["type"].as_str() {
                Some("snapshot") => {
                    changed.extend(self.summaries.keys().map(|key| key.thread.clone()));
                    changed.extend(selected.map(str::to_owned));
                    self.summaries.clear();
                    self.has_metadata = true;
                    if let Value::Array(terminals) = frame["terminals"].take() {
                        for terminal in terminals {
                            if let Some((key, summary)) = summary(terminal) {
                                changed.insert(key.thread.clone());
                                self.summaries.insert(key, summary);
                            }
                        }
                    }
                }
                Some("upsert") => {
                    if let Some((key, summary)) = summary(frame["terminal"].take())
                        && self.summaries.get(&key) != Some(&summary)
                    {
                        changed.insert(key.thread.clone());
                        self.summaries.insert(key, summary);
                    }
                }
                Some("remove") => {
                    if let Some(key) = frame_key(&frame) {
                        changed.insert(key.thread.clone());
                        self.summaries.remove(&key);
                    }
                }
                _ => {}
            }
        }
        for thread in changed {
            self.list(&thread);
        }
    }

    fn output(&mut self, key: &Key, frames: Vec<Value>) {
        let mut output = String::new();
        for mut frame in frames {
            if frame["type"] == "output" {
                if let Value::String(data) = frame["data"].take() {
                    if output.is_empty() {
                        output = data;
                    } else {
                        output.push_str(&data);
                    }
                }
                continue;
            }
            if !output.is_empty() {
                self.event(key, TerminalUpdate::Output(std::mem::take(&mut output)));
            }
            let session = self.sessions.get_mut(key).unwrap();
            let event = match frame["type"].as_str() {
                Some("snapshot" | "restarted") => {
                    let pid = frame["snapshot"]["pid"].as_u64();
                    match serde_json::from_value::<TerminalSnapshot>(frame["snapshot"].take()) {
                        Ok(snapshot) => {
                            session.awaiting_snapshot = None;
                            session.pid = pid;
                            if let Some(attachment) = &mut session.attachment {
                                attachment.resume = true;
                            }
                            Some(TerminalUpdate::Snapshot(snapshot))
                        }
                        Err(_) => Some(TerminalUpdate::Error("Invalid terminal snapshot".into())),
                    }
                }
                Some("exited") => {
                    session.pid = None;
                    Some(TerminalUpdate::Exited {
                        code: int(&frame["exitCode"]),
                        signal: int(&frame["exitSignal"]),
                    })
                }
                Some("cleared") => Some(TerminalUpdate::Cleared {
                    pending_control_sequence: frame["pendingControlSequence"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                }),
                Some("activity") => {
                    frame["cols"]
                        .as_u64()
                        .zip(frame["rows"].as_u64())
                        .and_then(|(cols, rows)| {
                            Some(TerminalUpdate::Resized {
                                cols: cols.try_into().ok()?,
                                rows: rows.try_into().ok()?,
                            })
                        })
                }
                Some("closed") if !session.closed => {
                    session.closed = true;
                    session.attachment = None;
                    session.awaiting_snapshot = None;
                    session.pid = None;
                    session
                        .pending
                        .push_front(Work::Action(TerminalAction::Detach));
                    Some(TerminalUpdate::Closed)
                }
                Some("error") => frame["message"]
                    .as_str()
                    .map(|message| TerminalUpdate::Error(message.into())),
                _ => None,
            };
            if let Some(event) = event {
                self.event(key, event);
            }
        }
        if !output.is_empty() {
            self.event(key, TerminalUpdate::Output(output));
        }
    }
}

fn frame_key(frame: &Value) -> Option<Key> {
    Some(Key {
        thread: frame["threadId"].as_str()?.into(),
        terminal: frame["terminalId"].as_str()?.into(),
    })
}

fn summary(frame: Value) -> Option<(Key, TerminalSummary)> {
    Some((frame_key(&frame)?, serde_json::from_value(frame).ok()?))
}

fn grid(cols: u16, rows: u16) -> (u16, u16) {
    (cols.clamp(1, 1000), rows.clamp(1, 500))
}

fn ready(session: &Session) -> bool {
    session.busy.is_none()
        && session.pending.front().is_some_and(|work| {
            session.awaiting_snapshot.is_none()
                || matches!(work, Work::Action(TerminalAction::Detach))
        })
}

fn int(value: &Value) -> Option<i32> {
    value.as_i64()?.try_into().ok()
}

async fn operate(
    rpc: &Rpc,
    key: &Key,
    action: TerminalAction,
    pid: Option<u64>,
) -> Result<(), String> {
    let mut payload = key.payload();
    let tag = match action {
        TerminalAction::Write(data) => return write(rpc, payload, &data, pid, false).await,
        TerminalAction::WriteReply(data) => return write(rpc, payload, &data, pid, true).await,
        TerminalAction::Resize { cols, rows } => {
            let (cols, rows) = grid(cols, rows);
            payload["cols"] = json!(cols);
            payload["rows"] = json!(rows);
            "terminal.resize"
        }
        TerminalAction::Clear => "terminal.clear",
        TerminalAction::Close => {
            payload["deleteHistory"] = json!(true);
            "terminal.close"
        }
        _ => unreachable!("attachment actions are handled by the subscription"),
    };
    rpc.call(tag, payload).await.map(|_| ())
}

fn write_chunks(data: &str) -> impl Iterator<Item = &str> {
    let mut remaining = data;
    std::iter::from_fn(move || {
        if remaining.is_empty() {
            return None;
        }
        let split = if remaining.len() <= MAX_WRITE_UNITS {
            remaining.len()
        } else {
            let mut units = 0;
            remaining
                .char_indices()
                .find_map(|(offset, ch)| {
                    units += ch.len_utf16();
                    (units > MAX_WRITE_UNITS).then_some(offset)
                })
                .unwrap_or(remaining.len())
        };
        let (chunk, rest) = remaining.split_at(split);
        remaining = rest;
        Some(chunk)
    })
}

async fn write(
    rpc: &Rpc,
    mut payload: Value,
    data: &str,
    pid: Option<u64>,
    reply: bool,
) -> Result<(), String> {
    if let Some(pid) = pid {
        payload["expectedPid"] = json!(pid);
    }
    if reply {
        payload["reply"] = json!(true);
    }
    let mut chunks = write_chunks(data).peekable();
    let Some(mut chunk) = chunks.next() else {
        return Ok(());
    };
    let split = !reply && chunks.peek().is_some();
    let bracketed = data.starts_with("\x1b[200~") && data.ends_with("\x1b[201~");
    let field = if bracketed {
        "bracketedPaste"
    } else {
        "plainWrite"
    };
    let mut first = true;
    loop {
        let next = chunks.next();
        payload["data"] = json!(chunk);
        if split {
            payload[field] = json!(if first {
                "start"
            } else if next.is_some() {
                "continue"
            } else {
                "end"
            });
        }
        if let Err(error) = rpc.call("terminal.write", payload.clone()).await {
            if split {
                payload[field] = json!("abort");
                payload["data"] = json!(if bracketed { "\x1b[201~" } else { "" });
                let _ = rpc.call("terminal.write", payload).await;
            }
            return Err(error);
        }
        let Some(next) = next else { return Ok(()) };
        chunk = next;
        first = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[tokio::test]
    async fn large_paste_respects_utf16_limit_and_preserves_order() {
        let mut data = "\x1b[200~".to_owned();
        data.push_str(&"a".repeat(MAX_WRITE_UNITS - data.len() - 1));
        data.push_str("🙂done\x1b[201~");
        let (send, receive) = mpsc::channel();
        let rpc = Rpc::mock(move |tag, payload| {
            assert_eq!(tag, "terminal.write");
            send.send(payload).unwrap();
            Ok(Value::Null)
        });

        write(&rpc, json!({}), &data, Some(42), false)
            .await
            .unwrap();
        let chunks = receive.try_iter().collect::<Vec<_>>();
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0]["bracketedPaste"], "start");
        assert_eq!(chunks[1]["bracketedPaste"], "end");
        let first = chunks[0]["data"].as_str().unwrap();
        let last = chunks[1]["data"].as_str().unwrap();
        assert_eq!(first.encode_utf16().count(), MAX_WRITE_UNITS - 1);
        assert!(last.starts_with('🙂'));
        assert_eq!([first, last].concat(), data);
        assert!(chunks.iter().all(|chunk| chunk["expectedPid"] == 42));
    }
}
