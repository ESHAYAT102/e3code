use crate::auth::{Auth, now, read_private, save_private, time};
use crate::operations;
use crate::rpc::{self, Rpc, Update};
use crate::state::{self, Detail, Shell};
use crate::terminal::{self, Key, Launch, Terminals};
use crate::*;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, mpsc};
use std::time::Duration;
use tokio::sync::mpsc as async_mpsc;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;

const SHELL: u64 = 1;
const CONFIG: u64 = 2;
const INITIAL_THREAD_STREAM: u64 = terminal::METADATA;

pub fn connect(options: Options) -> Result<Client, ConnectError> {
    connect_with_status(options, |_| {})
}

/// Connect and report startup progress while the caller waits for the initial socket.
pub fn connect_with_status(
    mut options: Options,
    status: impl Fn(&str) + Send + 'static,
) -> Result<Client, ConnectError> {
    let (commands, receive) = mpsc::channel();
    let (emit, events) = mpsc::channel();
    let (started, ready) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("e3code-core".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            let Ok(runtime) = runtime else {
                let _ = started.send(Err(ConnectError::Failed(
                    "Could not initialize the connection runtime".into(),
                )));
                return;
            };
            runtime.block_on(async move {
                let initial = async {
                    let auth = Auth::prepare(&options, status).await?;
                    let socket = rpc::open(&auth).await?;
                    Ok::<_, ConnectError>((auth, socket))
                }
                .await;
                match initial {
                    Ok((auth, socket)) => {
                        options.pair = None;
                        if started.send(Ok(())).is_ok() {
                            Engine::new(receive, emit, &auth)
                                .run(auth, socket, options)
                                .await;
                        }
                    }
                    Err(error) => {
                        let _ = started.send(Err(error));
                    }
                }
            });
        })
        .map_err(|_| ConnectError::Failed("Could not start the connection thread".into()))?;
    ready.recv().map_err(|_| {
        ConnectError::Failed("The connection thread exited during startup".into())
    })??;
    Ok(Client { commands, events })
}

type Socket = (Rpc, async_mpsc::Receiver<Update>, JoinHandle<()>);

enum Completion {
    Notice(Result<(), String>),
    Title(String, String, Result<(), String>),
    Reply(u64, Result<Reply, String>),
    Created(Result<String, String>),
    History {
        generation: u64,
        cursor: String,
        result: Result<Value, String>,
    },
}

struct Engine {
    commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<Event>,
    shell: Shell,
    detail: Detail,
    selected: Option<String>,
    detail_error: Option<String>,
    provider_list: Arc<Value>,
    usage_sources: Value,
    stash: Vec<StashEntry>,
    generation: u64,
    shell_dirty: bool,
    detail_dirty: bool,
    next_sidebar_at: Option<i64>,
    queued: VecDeque<Command>,
    visits: JoinSet<()>,
    reads: JoinSet<Completion>,
    read_requests: HashSet<u64>,
    mutation: Option<JoinHandle<Completion>>,
    submission_request: Option<u64>,
    titles: HashMap<String, String>,
    terminals: Terminals,
}

impl Engine {
    fn new(commands: mpsc::Receiver<Command>, events: mpsc::Sender<Event>, auth: &Auth) -> Self {
        let stash = match read_private(&auth.directory.join("stash.json")) {
            Ok(stash) => stash,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(_) => {
                let _ = events.send(Event::Notice {
                    error: true,
                    message: "Could not read the private stash file".into(),
                });
                Vec::new()
            }
        };
        Self {
            commands,
            terminals: Terminals::new(events.clone()),
            events,
            shell: Shell::default(),
            detail: Detail::default(),
            selected: None,
            detail_error: None,
            provider_list: Arc::new(Value::Null),
            usage_sources: Value::Null,
            stash,
            generation: INITIAL_THREAD_STREAM,
            shell_dirty: false,
            detail_dirty: false,
            next_sidebar_at: None,
            queued: VecDeque::new(),
            visits: JoinSet::new(),
            reads: JoinSet::new(),
            read_requests: HashSet::new(),
            mutation: None,
            submission_request: None,
            titles: HashMap::new(),
        }
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    fn notice(&self, result: Result<(), String>) {
        if let Err(message) = result {
            self.emit(Event::Notice {
                error: true,
                message,
            });
        }
    }

    fn connected(&self, connected: bool, detail: impl Into<String>) {
        self.emit(Event::Connection {
            connected,
            detail: detail.into(),
        });
    }

    fn server(&self, auth: &Auth) {
        self.emit(Event::Server {
            label: auth.descriptor.label.clone(),
            version: auth.descriptor.server_version.clone(),
            environment_id: auth.descriptor.environment_id.clone(),
        });
    }

    async fn run(mut self, mut auth: Auth, initial: Socket, options: Options) {
        self.server(&auth);
        self.emit(Event::Stash(self.stash.clone()));
        let mut socket = Some(initial);
        let mut renewal = None;
        let mut renew_at = Instant::now();
        loop {
            if let Some((rpc, mut updates, task)) = socket.take() {
                self.connected(true, "Connected");
                let result = self
                    .online(&auth, &rpc, &mut updates, &mut renewal, &mut renew_at)
                    .await;
                task.abort();
                self.terminals.disconnected();
                if let Some(task) = renewal.take() {
                    task.abort();
                }
                self.visits.abort_all();
                self.reads.abort_all();
                self.reads = JoinSet::new();
                for req in std::mem::take(&mut self.read_requests) {
                    self.emit(Event::Reply {
                        req,
                        result: Err("The connection closed before the query completed".into()),
                    });
                }
                if let Some(mutation) = self.mutation.take() {
                    // The socket owns the outstanding oneshots and dropping it resolves in-flight RPCs.
                    // HTTP operations can outlive the socket, so surface an unknown outcome promptly.
                    mutation.abort();
                    if let Some(req) = self.submission_request.take() {
                        self.emit(Event::Submission { req, result: Err("The connection closed while sending. Delivery is unknown; check the thread before resending.".into()) });
                    } else {
                        self.emit(Event::Notice { error:true, message:"The connection closed while an operation was in progress. Its outcome may be unknown.".into() });
                    }
                }
                self.reject_queued_submissions();
                self.titles.clear();
                match result {
                    Online::Closed => return,
                    Online::Retry => self.connected(false, "Reconnecting"),
                    Online::Renewed(next) => {
                        auth = *next;
                        self.connected(false, "Reconnecting with the renewed credential");
                    }
                }
            }
            let mut backoff = Duration::ZERO;
            loop {
                let connect_at = Instant::now() + backoff;
                loop {
                    match self.commands.try_recv() {
                        Ok(Command::Reconnect) => break,
                        Ok(command) => self.offline_command(command, &auth),
                        Err(mpsc::TryRecvError::Disconnected) => return,
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                    if Instant::now() >= connect_at {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
                let result = async {
                    // A dropped forward has to be opened again, on a new port.
                    let next_auth = if auth.local || options.ssh.is_some() {
                        Auth::prepare(&options, |status| self.connected(false, status)).await?
                    } else {
                        auth.clone()
                    };
                    let next_socket = rpc::open(&next_auth).await?;
                    Ok::<_, ConnectError>((next_auth, next_socket))
                }
                .await;
                match result {
                    Ok((next_auth, next)) => {
                        if auth.descriptor.environment_id != next_auth.descriptor.environment_id {
                            self.terminals.reset_environment();
                            self.shell = Shell::default();
                            self.detail = Detail::default();
                            self.selected = None;
                            self.detail_error = None;
                        }
                        if auth.origin != next_auth.origin
                            || auth.descriptor.environment_id != next_auth.descriptor.environment_id
                            || auth.descriptor.server_version != next_auth.descriptor.server_version
                        {
                            self.server(&next_auth);
                        }
                        auth = next_auth;
                        socket = Some(next);
                        break;
                    }
                    Err(ConnectError::PairingRequired) => {
                        self.connected(false, "Pair again with a fresh T3 Code pairing code");
                        backoff = Duration::from_secs(30);
                    }
                    Err(ConnectError::Failed(detail)) => {
                        self.connected(false, detail);
                        backoff = Duration::from_secs((backoff.as_secs() * 2).clamp(1, 20));
                    }
                }
            }
        }
    }

    /// Messages that never left the queue were certainly not sent. Keeping them would hold
    /// their drafts for as long as the server is away, and could deliver them to another one.
    fn reject_queued_submissions(&mut self) {
        for command in std::mem::take(&mut self.queued) {
            match command.submission_request() {
                Some(req) => self.emit(Event::Submission {
                    req,
                    result: Err("The connection closed before the message was sent".into()),
                }),
                None => self.queued.push_back(command),
            }
        }
    }

    fn offline_command(&mut self, command: Command, auth: &Auth) {
        if let Some(req) = command.submission_request() {
            self.emit(Event::Submission {
                req,
                result: Err("The server is disconnected".into()),
            });
            return;
        }
        match command {
            Command::StashPush(_) | Command::StashRemove(_) => self.stash_command(command, auth),
            Command::SelectThread(id) => {
                self.selected = id;
                self.detail = Detail::default();
                self.detail_dirty = true;
                self.flush();
            }
            Command::Terminal {
                thread_id,
                terminal_id,
                action,
            } => {
                self.terminals.offline(
                    &Key {
                        thread: thread_id,
                        terminal: terminal_id,
                    },
                    action,
                );
            }
            Command::Query { req, .. } | Command::Upload { req, .. } => self.emit(Event::Reply {
                req,
                result: Err("The server is disconnected".into()),
            }),
            _ => self.notice(Err("The server is disconnected".into())),
        }
    }

    async fn online(
        &mut self,
        auth: &Auth,
        rpc: &Rpc,
        updates: &mut async_mpsc::Receiver<Update>,
        renewal: &mut Option<JoinHandle<Option<Auth>>>,
        renew_at: &mut Instant,
    ) -> Online {
        let mut shell_input = json!({"omitIdleSubagents":true, "requestCompletionMarker":true});
        if let Some(sequence) = self.shell.sequence() {
            shell_input["afterSequence"] = json!(sequence);
        }
        if rpc
            .subscribe(SHELL, "orchestration.subscribeShell", shell_input)
            .await
            .is_err()
            || rpc
                .subscribe(
                    CONFIG,
                    "subscribeServerConfig",
                    json!({"omitKeybindings":true,"usageLimitSources":true}),
                )
                .await
                .is_err()
        {
            return Online::Retry;
        }
        if let Some(id) = self.selected.as_deref() {
            self.generation += 1;
            self.detail_error = None;
            self.detail_dirty = true;
            let mut input =
                json!({"threadId":id,"acceptBoundedSnapshot":true,"requestCompletionMarker":true});
            if let Some(sequence) = self.detail.sequence() {
                input["afterSequence"] = json!(sequence);
            }
            if rpc
                .subscribe(self.generation, "orchestration.subscribeThread", input)
                .await
                .is_err()
            {
                return Online::Retry;
            }
        }
        if rpc
            .subscribe(terminal::METADATA, "subscribeTerminalMetadata", json!({}))
            .await
            .is_err()
        {
            return Online::Retry;
        }
        self.terminals.reconnect();
        let auth = Arc::new(auth.clone());
        let mut tick = tokio::time::interval(Duration::from_millis(16));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if self.mutation.is_none()
                && let Some(command) = self.queued.pop_front()
            {
                self.start_mutation(command, rpc.clone(), auth.clone());
            }
            tokio::select! {
                update = updates.recv() => {
                    let Some(update) = update else { return Online::Retry };
                    if let Some(update) = self.terminals.update(update, self.selected.as_deref())
                        && !self.handle_update(update, rpc) { return Online::Retry; }
                }
                completion = self.terminals.jobs.join_next(), if !self.terminals.jobs.is_empty() => {
                    if let Some(Ok(completion)) = completion {
                        self.terminals.complete(completion, rpc);
                    }
                }
                completion = self.reads.join_next(), if !self.reads.is_empty() => {
                    if let Some(Ok(completion)) = completion {
                        self.complete(completion, rpc).await;
                    }
                }
                result = async { self.mutation.as_mut().unwrap().await }, if self.mutation.is_some() => {
                    self.mutation = None;
                    if let Some(req) = self.submission_request.take() {
                        let submission = match &result {
                            Ok(Completion::Created(result)) => result.as_ref().map(|_| ()).map_err(Clone::clone),
                            Ok(Completion::Notice(result)) => result.clone(),
                            _ => Err("Sending stopped unexpectedly. Delivery is unknown; check the thread before resending.".into()),
                        };
                        let success = submission.is_ok();
                        self.emit(Event::Submission { req, result: submission });
                        if !success {
                            continue;
                        }
                    }
                    if let Ok(completion) = result { self.complete(completion, rpc).await; }
                }
                _ = self.visits.join_next(), if !self.visits.is_empty() => {}
                result = async { renewal.as_mut().unwrap().await }, if renewal.is_some() => {
                    *renewal = None;
                    if let Ok(Some(auth)) = result { return Online::Renewed(Box::new(auth)); }
                }
                _ = tick.tick() => {
                    self.flush();
                    if Instant::now() >= *renew_at && renewal.is_none() {
                        *renew_at = Instant::now() + Duration::from_secs(3600);
                        if auth.should_renew() {
                            let mut replacement = (*auth).clone();
                            *renewal = Some(tokio::spawn(async move {
                                replacement.renew().await.ok().map(|()| replacement)
                            }));
                        }
                    }
                    for _ in 0..64 {
                        match self.commands.try_recv() {
                            Ok(Command::Reconnect) => return Online::Retry,
                            Ok(Command::SelectThread(id)) => {
                                if id != self.selected && self.subscribe(rpc, id, true).await.is_err() {
                                    return Online::Retry;
                                }
                            }
                            Ok(Command::Terminal { thread_id, terminal_id, action }) => {
                                self.terminal_command(thread_id, terminal_id, action);
                            }
                            Ok(command @ (Command::StashPush(_) | Command::StashRemove(_))) =>
                                self.stash_command(command, &auth),
                            Ok(command @ Command::LoadEarlier) => {
                                if !self.queued.iter().any(|command| matches!(command, Command::LoadEarlier)) {
                                    self.queued.push_back(command);
                                }
                            }
                            Ok(Command::Query { req, query }) if read_only(&query) => {
                                if self.reads.len() >= 8 {
                                    self.emit(Event::Reply { req,result:Err("Too many queries in progress".into()) });
                                    continue;
                                }
                                let threads = match query {
                                    Query::SearchThreads { .. } => self.shell.threads.clone(),
                                    _ => Default::default(),
                                };
                                self.read_requests.insert(req);
                                let rpc = rpc.clone();
                                let providers = Arc::clone(&self.provider_list);
                                self.reads.spawn(async move {
                                    Completion::Reply(req, operations::query(&rpc, query, threads, &providers).await)
                                });
                            }
                            Ok(command) => {
                                if self.queued.len() < 128 { self.queued.push_back(command); }
                                else { self.offline_command(command, &auth); }
                            }
                            Err(mpsc::TryRecvError::Disconnected) => return Online::Closed,
                            Err(mpsc::TryRecvError::Empty) => break,
                        }
                    }
                    self.terminals.tick(rpc);
                }
            }
        }
    }

    fn terminal_command(&mut self, thread_id: String, terminal_id: String, action: TerminalAction) {
        let key = Key {
            thread: thread_id,
            terminal: terminal_id,
        };
        let launch = match &action {
            TerminalAction::OpenDraft {
                project_id,
                worktree_path,
                ..
            } => self.terminal_project(project_id, worktree_path.clone()),
            TerminalAction::Open { .. } | TerminalAction::Restart { .. } => {
                let thread = self
                    .detail
                    .thread_record(&key.thread)
                    .or_else(|| self.shell.threads.get(&key.thread));
                let mut launch = thread
                    .and_then(|thread| {
                        self.terminal_project(
                            thread["projectId"].as_str()?,
                            state::optional(&thread["worktreePath"]),
                        )
                    })
                    .or_else(|| self.terminals.previous_launch(&key));
                if let Some(summary) = self.terminals.location(&key) {
                    match &mut launch {
                        Some(launch) => {
                            launch.cwd = summary.cwd.clone();
                            launch.worktree = summary.worktree_path.clone();
                        }
                        None => {
                            launch = Some(Launch {
                                root: summary.cwd.clone(),
                                cwd: summary.cwd.clone(),
                                worktree: summary.worktree_path.clone(),
                            })
                        }
                    }
                }
                launch
            }
            _ => None,
        };
        self.terminals.command(key, action, launch);
    }

    fn terminal_project(&self, project_id: &str, worktree: Option<String>) -> Option<Launch> {
        let root = state::optional(&self.shell.projects.get(project_id)?["workspaceRoot"])?;
        Some(Launch::new(root, worktree))
    }

    fn start_mutation(&mut self, command: Command, rpc: Rpc, auth: Arc<Auth>) {
        let submission_request = command.submission_request();
        let active_run = |id: &str| {
            self.shell
                .threads
                .get(id)
                .and_then(|thread| thread["activeRunId"].as_str())
                .or_else(|| {
                    (self.selected.as_deref() == Some(id))
                        .then(|| self.detail.active_run())
                        .flatten()
                })
                .map(str::to_owned)
        };
        let job = match command {
            Command::Send {
                thread_id,
                draft,
                mode,
                ..
            } => {
                let subagents = self.detail.reply_subagents(&draft, &self.shell);
                tokio::spawn(async move {
                    Completion::Notice(
                        operations::send(&rpc, &auth, &thread_id, draft, mode, false, subagents)
                            .await,
                    )
                })
            }
            Command::Thread {
                thread_id,
                action: ThreadAction::RegenerateTitle,
            } => {
                let request = operations::uuid();
                self.titles.insert(thread_id.clone(), request.clone());
                tokio::spawn(async move {
                    let result = operations::dispatch(
                        &rpc,
                        &thread_id,
                        "thread.metadata.update",
                        json!({"commandId":request, "regenerateTitle":true}),
                    )
                    .await
                    .map(|_| ());
                    Completion::Title(thread_id, request, result)
                })
            }
            Command::Thread { thread_id, action } => {
                let run = active_run(&thread_id);
                let interrupt = matches!(action, ThreadAction::Interrupt).then(|| {
                    operations::InterruptContext {
                        targets: self.detail.subagent_stop_targets(&thread_id),
                        child_parent: self
                            .detail
                            .thread_record(&thread_id)
                            .or_else(|| self.shell.threads.get(&thread_id))
                            .map(|thread| {
                                crate::subagents::parent_thread(thread).map(str::to_owned)
                            }),
                    }
                });
                let multi = if let ThreadAction::Answer { request_id, .. } = &action
                    && self.selected.as_deref() == Some(&thread_id)
                {
                    self.detail.multi_select(request_id)
                } else {
                    Default::default()
                };
                tokio::spawn(async move {
                    Completion::Notice(
                        operations::thread_action(
                            &rpc, &auth, &thread_id, action, run, multi, interrupt,
                        )
                        .await,
                    )
                })
            }
            Command::CreateThread { new, first, .. } => {
                let root = self
                    .shell
                    .projects
                    .get(&new.project_id)
                    .and_then(|project| project["workspaceRoot"].as_str())
                    .map(str::to_owned);
                let subagents = first
                    .as_ref()
                    .map(|draft| self.detail.reply_subagents(draft, &self.shell))
                    .unwrap_or_default();
                tokio::spawn(async move {
                    Completion::Created(
                        operations::create(&rpc, &auth, new, first, root, subagents).await,
                    )
                })
            }
            Command::Fork { thread_id, point } => {
                let title = self
                    .shell
                    .threads
                    .get(&thread_id)
                    .and_then(|thread| thread["title"].as_str())
                    .or_else(|| self.detail.title(&thread_id))
                    .map(str::to_owned);
                tokio::spawn(async move {
                    Completion::Created(operations::fork(&rpc, &thread_id, point, title).await)
                })
            }
            Command::AddProject { path } => tokio::spawn(async move {
                let path = path.trim();
                Completion::Notice(
                    operations::project(
                        &rpc,
                        "project.create",
                        operations::uuid(),
                        json!({"title":operations::path_title(path),"workspaceRoot":path}),
                    )
                    .await,
                )
            }),
            Command::RenameProject { project_id, title } => tokio::spawn(async move {
                Completion::Notice(
                    operations::project(
                        &rpc,
                        "project.update",
                        project_id,
                        json!({"title":title.trim()}),
                    )
                    .await,
                )
            }),
            Command::RemoveProject { project_id } => tokio::spawn(async move {
                Completion::Notice(
                    operations::project(&rpc, "project.delete", project_id, json!({})).await,
                )
            }),
            Command::Upload { req, path } => {
                self.read_requests.insert(req);
                tokio::spawn(async move {
                    Completion::Reply(req, operations::upload(&rpc, &auth, path).await)
                })
            }
            Command::Query { req, query } => {
                self.read_requests.insert(req);
                let mut threads = std::collections::HashMap::new();
                if let Query::GitAction {
                    thread_id: Some(id),
                    ..
                } = &query
                    && let Some(thread) = self.shell.threads.get(id)
                {
                    threads.insert(id.clone(), thread.clone());
                }
                tokio::spawn(async move {
                    Completion::Reply(
                        req,
                        operations::query(&rpc, query, threads, &Value::Null).await,
                    )
                })
            }
            Command::LoadEarlier => {
                let (Some(id), Some(cursor)) = (self.selected.clone(), self.detail.cursor.clone())
                else {
                    return;
                };
                let generation = self.generation;
                tokio::spawn(async move {
                    let result = operations::history(&auth, &id, &cursor).await;
                    Completion::History {
                        generation,
                        cursor,
                        result,
                    }
                })
            }
            _ => return,
        };
        self.mutation = Some(job);
        self.submission_request = submission_request;
    }

    async fn complete(&mut self, completion: Completion, rpc: &Rpc) {
        match completion {
            Completion::Notice(result) => self.notice(result),
            Completion::Title(id, request, result) => {
                if result.is_err() && self.titles.get(&id) == Some(&request) {
                    self.titles.remove(&id);
                }
                self.notice(result);
            }
            Completion::Reply(req, result) => {
                self.read_requests.remove(&req);
                self.emit(Event::Reply { req, result });
            }
            Completion::Created(Ok(id)) => {
                let result = self.subscribe(rpc, Some(id.clone()), true).await;
                self.notice(result);
                self.emit(Event::ThreadCreated { thread_id: id });
                self.detail_dirty = true;
            }
            Completion::Created(Err(error)) => self.notice(Err(error)),
            Completion::History {
                generation,
                cursor,
                result,
            } => {
                if generation == self.generation && self.detail.cursor.as_deref() == Some(&cursor) {
                    match result {
                        Ok(page) => {
                            self.detail.add_history(page);
                            self.detail_dirty = true;
                        }
                        Err(error) => self.notice(Err(error)),
                    }
                }
            }
        }
    }

    async fn subscribe(
        &mut self,
        rpc: &Rpc,
        id: Option<String>,
        mark_read: bool,
    ) -> Result<(), String> {
        if self.generation > INITIAL_THREAD_STREAM {
            rpc.cancel(self.generation).await;
        }
        self.generation += 1;
        self.selected = id;
        self.detail = Detail::default();
        self.detail_error = None;
        self.detail_dirty = true;
        if let Some(id) = self.selected.clone() {
            self.terminals.list(&id);
            rpc.subscribe(
                self.generation,
                "orchestration.subscribeThread",
                json!({"threadId":id,"acceptBoundedSnapshot":true}),
            )
            .await?;
            if mark_read {
                self.visit(rpc, id, true);
            }
        }
        Ok(())
    }

    fn visit(&mut self, rpc: &Rpc, id: String, opened: bool) {
        let rpc = rpc.clone();
        self.visits.spawn(async move {
            let _ = operations::visit(&rpc, &id, opened).await;
        });
    }

    fn handle_update(&mut self, update: Update, rpc: &Rpc) -> bool {
        let (id, frames) = match update {
            Update::Data(id, frames) => (id, frames),
            Update::End(id, result) => {
                if id == SHELL || id == CONFIG {
                    self.notice(result.map(|_| ()));
                    return false;
                }
                if id == self.generation {
                    self.detail_error = Some(
                        result
                            .err()
                            .unwrap_or_else(|| "The thread stream ended".into()),
                    );
                    self.detail_dirty = true;
                }
                return true;
            }
        };
        if id == SHELL {
            let mut project_change = false;
            for frame in frames {
                let updated = frame["kind"] == "thread.updated";
                let thread_id = updated.then(|| state::string(&frame["thread"]["id"]));
                let before = thread_id
                    .as_ref()
                    .and_then(|id| self.shell.threads.get(id))
                    .and_then(|thread| time(&thread["latestRunCompletedAt"]));
                let (projects, threads) = self.shell.apply(frame);
                project_change |= projects;
                self.shell_dirty |= threads;
                if let Some(id) = thread_id
                    && threads
                    && let Some(thread) = self.shell.threads.get(&id)
                {
                    let after = time(&thread["latestRunCompletedAt"]);
                    let visited = time(&thread["lastVisitedAt"]);
                    let title = &thread["lastTitleRegeneration"];
                    if self
                        .titles
                        .get(&id)
                        .is_some_and(|request| title["requestId"] == *request)
                    {
                        self.titles.remove(&id);
                        if title["status"] == "failed" || title["outcome"] == "failed" {
                            let detail = title["message"]
                                .as_str()
                                .unwrap_or("Could not regenerate the title");
                            self.notice(Err(detail.to_owned()));
                        }
                    }
                    if Some(&id) == self.selected.as_ref() {
                        self.detail_dirty = true;
                        if after > before && after > visited {
                            self.visit(rpc, id, false);
                        }
                    }
                } else if threads && self.selected.is_some() {
                    self.detail_dirty = true;
                }
            }
            if project_change {
                self.emit(Event::Projects(
                    self.shell
                        .projects
                        .values()
                        .filter(|p| p["archivedAt"].is_null())
                        .map(state::project)
                        .collect(),
                ));
            }
        } else if id == CONFIG {
            let mut limits_changed = false;
            for mut frame in frames {
                limits_changed |= matches!(
                    state::strval(&frame["type"]),
                    "snapshot" | "providerStatuses" | "usageLimitSourcesUpdated"
                );
                match state::strval(&frame["type"]) {
                    "snapshot" => {
                        self.provider_list = Arc::new(frame["config"]["providers"].take());
                        self.usage_sources = frame["config"]["usageLimitSources"].take();
                        self.emit(Event::Providers(state::providers(&self.provider_list)));
                    }
                    "providerStatuses" => {
                        self.provider_list = Arc::new(frame["payload"]["providers"].take());
                        self.emit(Event::Providers(state::providers(&self.provider_list)));
                    }
                    "usageLimitSourcesUpdated" => {
                        self.usage_sources = frame["payload"]["sources"].take()
                    }
                    _ => {}
                }
            }
            if limits_changed {
                self.emit(Event::UsageLimits(operations::usage(
                    &self.provider_list,
                    &self.usage_sources,
                )));
            }
        } else if id == self.generation {
            for frame in frames {
                self.detail_dirty |= self.detail.apply(frame);
            }
        }
        true
    }

    fn flush(&mut self) {
        let at = now();
        if self.shell_dirty || self.next_sidebar_at.is_some_and(|wake| at >= wake) {
            self.shell_dirty = false;
            self.next_sidebar_at = self
                .shell
                .threads
                .values()
                .flat_map(|thread| {
                    [
                        time(&thread["snoozedUntil"]),
                        time(&thread["latestUserMessageAt"]).map(|message| message + 120_001),
                    ]
                })
                .flatten()
                .filter(|wake| *wake > at)
                .min();
            self.emit(Event::Sidebar(state::sidebar(
                self.shell.threads.values(),
                at,
            )));
        }
        if self.detail_dirty {
            self.detail_dirty = false;
            if let Some(id) = &self.selected {
                self.emit(Event::Thread(Box::new(self.detail.view(
                    id,
                    self.shell.threads.get(id),
                    self.detail_error.clone(),
                ))));
            }
        }
    }

    fn stash_command(&mut self, command: Command, auth: &Auth) {
        let path = auth.directory.join("stash.json");
        match update_stash(&path, command) {
            Ok(next) => {
                self.stash = next;
                self.emit(Event::Stash(self.stash.clone()));
            }
            Err(message) => self.notice(Err(message.into())),
        }
    }
}

fn update_stash(path: &std::path::Path, command: Command) -> Result<Vec<StashEntry>, &'static str> {
    let lock = crate::private_fs::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))
        .and_then(|file| {
            if crate::private_fs::regular_file(&file.metadata()?) {
                Ok(file)
            } else {
                Err(std::io::Error::other("Expected a private regular file"))
            }
        })
        .map_err(|_| "Could not open the stash lock")?;
    lock.try_lock()
        .map_err(|_| "The stash is being changed by another client. Try again.")?;
    let mut entries = match read_private::<Vec<StashEntry>>(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return Err("Could not read the private stash file"),
    };
    match command {
        Command::StashPush(draft) => entries.insert(
            0,
            StashEntry {
                id: operations::uuid(),
                created_at: now(),
                draft,
            },
        ),
        Command::StashRemove(id) => entries.retain(|entry| entry.id != id),
        _ => return Ok(entries),
    }
    save_private(path, &entries).map_err(|_| "Could not save the private stash file")?;
    Ok(entries)
}

enum Online {
    Closed,
    Retry,
    Renewed(Box<Auth>),
}

fn read_only(query: &Query) -> bool {
    !matches!(
        query,
        Query::SwitchBranch { .. }
            | Query::CreateBranch { .. }
            | Query::GitPull { .. }
            | Query::GitAction { .. }
            | Query::UpdateSettings(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disconnect_answers_queued_messages_and_keeps_other_work() {
        let (_commands, receive) = mpsc::channel();
        let (events, emitted) = mpsc::channel();
        let mut engine = Engine {
            commands: receive,
            terminals: Terminals::new(events.clone()),
            events,
            shell: Shell::default(),
            detail: Detail::default(),
            selected: None,
            detail_error: None,
            provider_list: Arc::new(Value::Null),
            usage_sources: Value::Null,
            stash: Vec::new(),
            generation: INITIAL_THREAD_STREAM,
            shell_dirty: false,
            detail_dirty: false,
            next_sidebar_at: None,
            queued: VecDeque::new(),
            visits: JoinSet::new(),
            reads: JoinSet::new(),
            read_requests: HashSet::new(),
            mutation: None,
            submission_request: None,
            titles: HashMap::new(),
        };
        let send = |req| Command::Send {
            req: Some(req),
            thread_id: "a".into(),
            draft: Draft::default(),
            mode: SendMode::Auto,
        };
        engine
            .queued
            .extend([send(1), Command::LoadEarlier, send(2)]);
        engine.reject_queued_submissions();
        let answers: Vec<_> = emitted
            .try_iter()
            .filter_map(|event| match event {
                Event::Submission { req, result } => Some((req, result.is_err())),
                _ => None,
            })
            .collect();
        assert_eq!(answers, [(1, true), (2, true)]);
        assert!(matches!(
            engine.queued.make_contiguous(),
            [Command::LoadEarlier]
        ));
    }
}
