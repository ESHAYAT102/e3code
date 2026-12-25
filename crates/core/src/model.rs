//! UI-facing contract. The UI sends `Command`s and renders the latest `Event`s.
//! Every timestamp is Unix milliseconds. Strings from the server are untrusted;
//! the UI sanitizes them before drawing.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Server URL. `None` discovers the local T3 Code server.
    pub url: Option<String>,
    /// Pairing code or pairing link.
    pub pair: Option<String>,
    /// `user@host` to reach over SSH. Used instead of `url`.
    pub ssh: Option<String>,
    /// Where credentials and the stash live. Default `~/.e3code`.
    pub directory: Option<PathBuf>,
    /// T3 Code data directory for local discovery and startup. Defaults to `T3CODE_HOME` or `~/.t3`.
    pub base_dir: Option<PathBuf>,
    pub allow_insecure_http: bool,
}

#[derive(Debug)]
pub enum ConnectError {
    PairingRequired,
    Failed(String),
}

/// A running connection. Dropping `commands` shuts the data layer down.
pub struct Client {
    pub commands: Sender<Command>,
    pub events: Receiver<Event>,
}

/// A machine running T3 Code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Environment {
    /// Empty for this client's own server.
    pub key: String,
    pub label: String,
    /// The SSH destination or server address; empty for this client's own server.
    pub address: String,
    pub connected: bool,
    /// Why it is not connected.
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvironmentTarget {
    /// `user@host`, or an alias from `~/.ssh/config`.
    Ssh(String),
    /// A pairing link made on that machine.
    Link(String),
}

#[derive(Debug, Clone)]
pub enum Event {
    /// Every machine this client works with, this one first. Sent by `connect_hub`.
    Environments(Vec<Environment>),
    Connection {
        connected: bool,
        detail: String,
    },
    Server {
        label: String,
        version: String,
        environment_id: String,
    },
    Projects(Vec<Project>),
    Sidebar(Sidebar),
    Providers(Vec<Provider>),
    /// The provider limits the server holds, sent again whenever they change.
    UsageLimits(Vec<UsageWindow>),
    /// The selected thread; replaces the previous value.
    Thread(Box<ThreadView>),
    /// Replaces the known server-side terminals for this thread, including an empty list.
    Terminals {
        thread_id: String,
        terminals: Vec<TerminalSummary>,
    },
    /// Ordered stream for one attached terminal.
    Terminal {
        thread_id: String,
        terminal_id: String,
        update: TerminalUpdate,
    },
    /// Newest first.
    Stash(Vec<StashEntry>),
    /// A thread this client created and selected.
    ThreadCreated {
        thread_id: String,
    },
    /// Result of a command that carried a `req` id.
    Reply {
        req: u64,
        result: Result<Reply, String>,
    },
    Submission {
        req: u64,
        result: Result<(), String>,
    },
    /// Progress or failure of a command without a reply.
    Notice {
        error: bool,
        message: String,
    },
}

pub const DEFAULT_TERMINAL_ID: &str = "term-1";

/// The web app uses the first free `term-N` number. Pass `None` before the
/// first metadata event to append a UUID and avoid attaching an unseen terminal.
pub fn next_terminal_id(terminals: Option<&[TerminalSummary]>) -> String {
    let Some(terminals) = terminals else {
        return format!("{DEFAULT_TERMINAL_ID}-{}", uuid::Uuid::new_v4());
    };
    let used: std::collections::HashSet<_> = terminals
        .iter()
        .filter_map(|terminal| {
            let id = terminal.id.to_ascii_lowercase();
            let suffix = id
                .strip_prefix("term-")
                .or_else(|| id.strip_prefix("terminal-"))?;
            let number = match suffix.split_once('-') {
                Some((number, uuid)) if uuid.len() == 36 && uuid::Uuid::parse_str(uuid).is_ok() => {
                    number
                }
                None => suffix,
                _ => return None,
            };
            let parsed = number.parse::<u64>().ok()?;
            (parsed.to_string() == number).then_some(parsed)
        })
        .collect();
    let number = (1..).find(|number| !used.contains(number)).unwrap();
    format!("term-{number}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TerminalStatus {
    Starting,
    Running,
    Exited,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSummary {
    #[serde(rename = "terminalId")]
    pub id: String,
    pub label: String,
    pub status: TerminalStatus,
    pub has_running_subprocess: bool,
    pub cwd: String,
    pub worktree_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSnapshot {
    pub history: String,
    pub status: TerminalStatus,
    pub exit_code: Option<i32>,
    pub exit_signal: Option<i32>,
    pub error: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

#[derive(Debug, Clone)]
pub enum TerminalUpdate {
    /// Reset the emulator, apply the server grid if present, then replay history.
    /// Delivered on initial attach, reconnect, restart, or server-side resync.
    Snapshot(TerminalSnapshot),
    /// Raw VT text, including control sequences.
    Output(String),
    /// Reset the emulator, then feed any unfinished control sequence.
    Cleared {
        pending_control_sequence: String,
    },
    Resized {
        cols: u16,
        rows: u16,
    },
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
    },
    /// The server removed the terminal. A later explicit Open can recreate it.
    Closed,
    Error(String),
}

#[derive(Debug, Clone)]
pub enum TerminalAction {
    /// Open or attach. Switch to a different terminal by detaching the old one.
    Open {
        cols: u16,
        rows: u16,
    },
    /// Open for a local draft. Use a UUID for its thread id and pass the same id
    /// to `NewThread::id` when submitting the draft.
    OpenDraft {
        project_id: String,
        worktree_path: Option<String>,
        cols: u16,
        rows: u16,
    },
    /// Attaches and starts a shell if the previous shell stopped.
    Restart {
        cols: u16,
        rows: u16,
    },
    /// Sends input in order for this terminal. Unconfirmed input is dropped on reconnect.
    Write(String),
    /// A VT emulator reply to a query. The server deduplicates replies from viewers.
    WriteReply(String),
    Resize {
        cols: u16,
        rows: u16,
    },
    Clear,
    /// Kill the process and delete server history.
    Close,
    /// Stop receiving output without affecting the server terminal.
    Detach,
}

#[derive(Debug, Clone, Default)]
pub struct Project {
    pub id: String,
    /// `Environment::key` of the machine it is on; empty for this client's own server.
    pub environment: String,
    pub title: String,
    pub root: String,
    pub default_model: Option<ModelSelection>,
}

#[derive(Debug, Clone, Default)]
pub struct Sidebar {
    pub pinned: Vec<ThreadSummary>,
    pub active: Vec<ThreadSummary>,
    pub snoozed: Vec<ThreadSummary>,
    pub settled: Vec<ThreadSummary>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThreadStatus {
    #[default]
    Idle,
    Queued,
    Working,
    NeedsApproval,
    NeedsInput,
    Failed,
}

#[derive(Debug, Clone, Default)]
pub struct ThreadSummary {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub status: ThreadStatus,
    pub unread: bool,
    pub pinned: bool,
    pub settled: bool,
    pub snoozed_until: Option<i64>,
    pub archived: bool,
    /// Last activity, used for the relative time label.
    pub activity_at: i64,
    pub model: ModelSelection,
    pub runtime_mode: RuntimeMode,
    pub plan_mode: bool,
    pub branch: Option<String>,
    pub worktree_path: Option<String>,
    pub auto_settle: bool,
    pub has_completed_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeMode {
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    #[default]
    FullAccess,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ModelSelection {
    pub instance_id: String,
    pub model: String,
    /// (option id, JSON string or bool value)
    pub options: Vec<(String, serde_json::Value)>,
}

#[derive(Debug, Clone, Default)]
pub struct Provider {
    pub instance_id: String,
    /// Driver kind such as `claudeAgent` or `codex`.
    pub driver: String,
    pub name: String,
    pub status: String,
    pub version: String,
    pub models: Vec<Model>,
    pub skills: Vec<Named>,
    pub slash_commands: Vec<Named>,
}

#[derive(Debug, Clone, Default)]
pub struct Named {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Default)]
pub struct Model {
    pub slug: String,
    pub name: String,
    pub options: Vec<ModelOption>,
}

#[derive(Debug, Clone, Default)]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    /// (value, label, is default). Boolean options use JSON true/false.
    pub choices: Vec<(serde_json::Value, String, bool)>,
}

#[derive(Debug, Clone, Default)]
pub struct ThreadView {
    pub thread_id: String,
    /// Present even when the thread is absent from the sidebar (archived, old).
    pub summary: ThreadSummary,
    pub loading: bool,
    pub error: Option<String>,
    pub has_earlier: bool,
    /// Model of the most recent run that started in this thread.
    pub last_run_model: Option<ModelSelection>,
    pub usage_limit_resume: Option<UsageLimitResume>,
    pub items: Vec<Item>,
    pub subagents: Vec<Subagent>,
    pub queued: Vec<QueuedMessage>,
    pub approvals: Vec<Approval>,
    pub questions: Vec<QuestionRequest>,
    /// Cards the agent is waiting on: secrets, links, moves and feedback.
    pub requests: Vec<InputRequest>,
    pub usage: Option<ContextUsage>,
    pub checkpoints: Vec<Checkpoint>,
}

#[derive(Debug, Clone)]
pub struct UsageLimitResume {
    pub run_id: String,
    pub resets_at: i64,
    pub held_queue: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputRequest {
    /// The turn item that asked.
    pub id: String,
    pub kind: RequestKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestKind {
    Secret {
        label: String,
        reason: String,
        url: Option<String>,
        /// The agent's commands can read the value from a file.
        file: bool,
        /// A request for a single value has one field, named "".
        fields: Vec<SecretField>,
    },
    Link {
        url: Option<String>,
        reason: String,
        /// `read-only`, `approval-required`, `auto-accept-edits`, `auto`, `full-access`.
        access: String,
    },
    /// The agent asked to move this thread to another machine.
    Handoff { label: String },
    Feedback {
        /// (field, text) exactly as it would be sent.
        report: Vec<(String, String)>,
        has_conversation: bool,
    },
}

impl Default for RequestKind {
    fn default() -> Self {
        Self::Handoff {
            label: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretField {
    pub name: String,
    pub label: String,
    pub placeholder: String,
    /// Typed masked.
    pub secret: bool,
}

/// A typed secret or pairing code. It never prints.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestAnswer {
    /// (field name, value)
    Save(Vec<(String, Secret)>),
    /// A pairing link, or a bare code when the request named the address.
    Link {
        code: Secret,
        url: Option<String>,
        access: String,
    },
    Feedback {
        include_conversation: bool,
    },
    DeclineSecret,
    DeclineLink,
    DeclineHandoff,
    DeclineFeedback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ItemStatus {
    Running,
    #[default]
    Done,
    Failed,
}

#[derive(Debug, Clone, Default)]
pub struct Subagent {
    pub id: String,
    pub title: String,
    /// Driver of the agent running it, e.g. "codex", "claudeAgent"; empty if unknown.
    pub driver: String,
    pub status: ItemStatus,
    /// Unix ms.
    pub started_at: Option<i64>,
    pub completed_at: Option<i64>,
    /// The child thread that can be opened, when there is one.
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Item {
    pub id: String,
    /// Message id for user and assistant messages; needed for citations.
    pub message_id: Option<String>,
    pub status: ItemStatus,
    pub kind: ItemKind,
    /// Set on the assistant message that ends a finished response: the one the app puts
    /// its copy, fork and reply buttons under.
    pub response: Option<ResponseMeta>,
}

#[derive(Debug, Clone, Default)]
pub struct ResponseMeta {
    /// Milliseconds since the Unix epoch.
    pub completed_at: i64,
    /// Present when the app would offer "Fork from this response".
    pub fork: Option<ForkPoint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkPoint {
    pub source_thread_id: String,
    pub run_id: String,
}

/// "Reply to this response": the context the app attaches to the next message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResponseRef {
    pub thread_id: String,
    pub message_id: String,
    pub item_id: String,
    /// Full markdown of the response.
    pub message_text: String,
}

#[derive(Debug, Clone, Default)]
pub enum ItemKind {
    User {
        segments: Vec<Segment>,
        attachments: Vec<String>,
    },
    /// Markdown. `streaming` while text is still arriving.
    Assistant {
        text: String,
        streaming: bool,
    },
    Reasoning {
        text: String,
    },
    Command {
        input: String,
        output: String,
        exit_code: Option<i32>,
    },
    FileChange {
        path: String,
        additions: u32,
        deletions: u32,
        diff: String,
    },
    Subagent(Subagent),
    /// Any other tool call: search, web, MCP.
    Tool {
        label: String,
        detail: String,
    },
    Todo {
        steps: Vec<(String, ItemStatus, bool)>,
    },
    Plan {
        markdown: String,
    },
    Error {
        message: String,
    },
    ContextHandoff {
        from: Vec<ModelSelection>,
        to: ModelSelection,
    },
    ModelSwitch {
        from: ModelSelection,
        to: ModelSelection,
    },
    #[default]
    Divider,
    Notice {
        message: String,
    },
}

/// A rendered user message: plain text interleaved with chips.
#[derive(Debug, Clone)]
pub enum Segment {
    Text(String),
    Citation {
        quote: String,
        comment: Option<String>,
    },
    /// Any other composer context reference, shown by label.
    Chip(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Citation {
    pub thread_id: String,
    pub message_id: String,
    pub item_id: String,
    /// Full markdown of the quoted message, used to locate the quote.
    pub message_text: String,
    /// What the user selected, as rendered in the terminal (may be wrapped).
    pub quote: String,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct QueuedMessage {
    pub run_id: String,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct Approval {
    pub request_id: String,
    pub kind: String,
    pub detail: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Accept,
    AcceptForSession,
    Decline,
    Cancel,
}

#[derive(Debug, Clone, Default)]
pub struct QuestionRequest {
    pub request_id: String,
    pub questions: Vec<Question>,
}

#[derive(Debug, Clone, Default)]
pub struct Question {
    pub id: String,
    pub header: String,
    pub question: String,
    /// (value, label, description)
    pub options: Vec<(String, String, String)>,
    pub multi_select: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ContextUsage {
    pub used_tokens: u64,
    pub max_tokens: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct Checkpoint {
    pub checkpoint_id: String,
    pub scope_id: String,
    pub turn: u32,
    pub files: usize,
}

/// A local file already uploaded to the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    /// The server's attachment reference, passed back verbatim on send.
    pub wire: serde_json::Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Draft {
    pub text: String,
    pub attachments: Vec<Attachment>,
    pub citations: Vec<Citation>,
    #[serde(default)]
    pub responses: Vec<ResponseRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StashEntry {
    pub id: String,
    pub created_at: i64,
    pub draft: Draft,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SendMode {
    /// Start a turn (the server decides when idle).
    #[default]
    Auto,
    Queue,
    Steer,
}

#[derive(Debug, Clone)]
pub struct NewThread {
    /// Set to the thread UUID used by a draft terminal, or let core allocate it.
    pub id: Option<String>,
    pub project_id: String,
    pub model: ModelSelection,
    pub runtime_mode: RuntimeMode,
    pub plan_mode: bool,
    pub branch: Option<String>,
    /// `true` runs the thread in a new git worktree.
    pub new_worktree: bool,
}

#[derive(Debug, Clone)]
pub enum ThreadAction {
    Rename(String),
    RegenerateTitle,
    Pin,
    Unpin,
    Settle,
    Unsettle,
    Snooze {
        until: i64,
    },
    Unsnooze,
    Archive,
    Unarchive,
    Delete,
    MarkRead,
    MarkUnread,
    AutoSettle(bool),
    Interrupt,
    StopSession,
    Compact,
    ResumeQueue,
    ResumeLimitedRun {
        run_id: String,
        held_queue: bool,
    },
    CancelQueued {
        run_id: String,
    },
    PromoteQueued {
        run_id: String,
    },
    EditQueued {
        run_id: String,
        text: String,
    },
    SetModel(ModelSelection),
    SetRuntimeMode(RuntimeMode),
    SetPlanMode(bool),
    Respond {
        request_id: String,
        decision: Decision,
    },
    /// (question id, selected values or one free-text answer)
    Answer {
        request_id: String,
        answers: Vec<(String, Vec<String>)>,
    },
    DismissQuestions {
        request_id: String,
    },
    /// Answers a card in `ThreadView::requests`.
    Request {
        item_id: String,
        answer: RequestAnswer,
    },
    Revert {
        checkpoint_id: String,
        scope_id: String,
    },
}

#[derive(Debug, Clone)]
pub enum Command {
    /// The machine being looked at. Providers, queries, uploads and new projects are
    /// its own; commands that name a thread or project still go where that one lives.
    Focus(String),
    AddEnvironment(EnvironmentTarget),
    /// Forgets a machine. Its server and threads are left alone.
    RemoveEnvironment(String),
    SelectThread(Option<String>),
    Terminal {
        thread_id: String,
        terminal_id: String,
        action: TerminalAction,
    },
    LoadEarlier,
    /// Creates a thread, selects it, emits `ThreadCreated`, then sends `first`.
    CreateThread {
        req: Option<u64>,
        new: NewThread,
        first: Option<Draft>,
    },
    Send {
        req: Option<u64>,
        thread_id: String,
        draft: Draft,
        mode: SendMode,
    },
    Thread {
        thread_id: String,
        action: ThreadAction,
    },
    /// Forks `thread_id`'s response into a new thread, selects it and emits `ThreadCreated`.
    Fork {
        thread_id: String,
        point: ForkPoint,
    },
    AddProject {
        path: String,
    },
    RenameProject {
        project_id: String,
        title: String,
    },
    RemoveProject {
        project_id: String,
    },
    Upload {
        req: u64,
        path: PathBuf,
    },
    StashPush(Draft),
    /// Removes the entry; the UI restores it from the last `Stash` event.
    StashRemove(String),
    Query {
        req: u64,
        query: Query,
    },
    Reconnect,
}

impl Command {
    pub(crate) fn submission_request(&self) -> Option<u64> {
        match self {
            Self::Send { req, .. } | Self::CreateThread { req, .. } => *req,
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Query {
    /// Whole-thread diff of the selected thread.
    Diff {
        thread_id: String,
    },
    SearchThreads {
        text: String,
    },
    ArchivedThreads,
    SearchFiles {
        cwd: String,
        text: String,
    },
    Branches {
        cwd: String,
    },
    SwitchBranch {
        cwd: String,
        name: String,
    },
    CreateBranch {
        cwd: String,
        name: String,
    },
    GitStatus {
        cwd: String,
    },
    GitPull {
        cwd: String,
    },
    /// `commit`, `push`, `commit_push`, `create_pr`, `commit_push_pr`.
    GitAction {
        cwd: String,
        thread_id: Option<String>,
        action: String,
    },
    PullRequests,
    PullRequest {
        project_id: String,
        repository: String,
        host: Option<String>,
        number: u64,
    },
    /// Asks the server to read every provider's limits again.
    RefreshUsageLimits,
    /// The app's Usage page: token and cost history for the last `days` local days;
    /// `days == 1` means the past 24 hours in hourly buckets.
    UsageSummary {
        days: u32,
    },
    ProviderCatalog {
        instance_id: String,
        cwd: String,
    },
    /// The folders inside `path` on the server; `~/` is its home.
    BrowseFolders {
        path: String,
    },
    Settings,
    /// A partial settings patch, as the app sends it.
    UpdateSettings(serde_json::Value),
}

#[derive(Debug, Clone)]
pub enum Reply {
    Uploaded(Attachment),
    Diff(String),
    Threads(Vec<SearchHit>),
    Files(Vec<String>),
    Branches(Vec<(String, bool)>),
    PullRequests(Vec<PullRequest>),
    /// The server re-read the limits; they arrive as `Event::UsageLimits`.
    LimitsRefreshed,
    UsageSummary(Box<UsageSummary>),
    Catalog {
        skills: Vec<Named>,
        slash_commands: Vec<Named>,
    },
    Settings(serde_json::Value),
    Folders {
        path: String,
        /// (name, full path) as the server spells them.
        folders: Vec<(String, String)>,
    },
    /// Human-readable text (git output, PR detail).
    Text(String),
    Done,
}

#[derive(Debug, Clone, Default)]
pub struct SearchHit {
    pub thread_id: String,
    pub title: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Default)]
pub struct PullRequest {
    pub project_id: String,
    pub repository: String,
    pub host: Option<String>,
    pub number: u64,
    pub title: String,
}

#[derive(Debug, Clone, Default)]
pub struct UsageSummary {
    /// Every x-axis slot in order, empty ones included: `YYYY-MM-DD`, or the hour's
    /// RFC 3339 start for the past 24 hours.
    pub slots: Vec<String>,
    pub buckets: Vec<UsageBucket>,
    /// (provider, distinct sessions)
    pub sessions: Vec<(String, u64)>,
    /// Anything that makes the numbers incomplete (access not granted, scan failed,
    /// prices unavailable, still refreshing), already worded for the user.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct UsageBucket {
    /// One of `UsageSummary::slots`.
    pub slot: String,
    /// The app's usage provider kind, e.g. `claude`, `codex`.
    pub provider: String,
    pub model: String,
    pub uncached_input: u64,
    pub cached_input: u64,
    pub cache_write: u64,
    pub output: u64,
    pub cost_usd: f64,
    pub cache_savings_usd: f64,
    /// Input, cache read, cache write, output.
    pub category_cost_usd: [f64; 4],
}

#[derive(Debug, Clone, Default)]
pub struct UsageWindow {
    pub provider: String,
    pub label: String,
    /// 0..=100, when the provider reports one.
    pub used_percent: Option<f64>,
    pub resets_at: Option<i64>,
    pub detail: String,
    /// Set on a row of banked resets: how many are available.
    pub banked: Option<u64>,
    /// When the first of them expires.
    pub expires_at: Option<i64>,
}
