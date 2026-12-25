//! UI state and what every action does. Input is in `input`, drawing in `view` and `popup`.
use crate::editor::Editor;
use crate::paste::Clip;
use crate::text::{one_line, sanitize, truncate};
use crate::theme::{self, Theme};
use e3_core::*;
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod environments;
mod input;
mod menus;
mod request;
pub use request::{Form, Press, web};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub theme: String,
    pub sidebar: bool,
    pub sidebar_width: u16,
    pub reasoning: bool,
    pub settled_open: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: "t3".into(),
            sidebar: true,
            sidebar_width: 36,
            reasoning: false,
            settled_open: true,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Act {
    Quit,
    Select(String),
    NewThread,
    NewThreadIn(String),
    PickProject,
    ToggleSidebar,
    ToggleSettled,
    ToggleSnoozed,
    ToggleReasoning,
    Search,
    Palette,
    Switcher,
    Archived,
    Diff,
    Shell,
    Settings,
    Usage,
    PullRequests,
    OpenPullRequest(PullRequest),
    Reconnect,
    ModelMenu,
    EffortMenu,
    AccessMenu,
    BranchMenu,
    CheckoutMenu,
    SetModel(ModelSelection),
    SetRuntime(RuntimeMode),
    TogglePlan,
    SetWorktree(bool),
    SwitchBranch(String, String),
    NewBranch(String),
    Attach,
    StashDraft,
    StashMenu,
    StashRestore(String),
    StashDelete(String),
    Send(SendMode),
    ResumeLimited,
    Thread(String, ThreadAction),
    ThreadMenu(String),
    ConfirmDelete(String),
    RenameThread(String),
    SnoozeCustom(String),
    ProjectMenu,
    ToggleTerminal,
    ToggleFiles,
    OpenLocalLink(String),
    OpenWebLink(String),
    NewTerminal,
    ChooseTerminal(String),
    CloseTerminal(String),
    AddProject,
    FormFocus(usize),
    FormPress(Press),
    FormShow,
    /// Types a code block's commands into the thread's terminal and runs them.
    RunCode(String),
    /// The machines e3code works with.
    Environments,
    EnvironmentMenu(String),
    AddSsh,
    AddLink,
    RemoveEnvironment(String),
    AddProjectOn(String),
    Browse {
        environment: String,
        path: String,
    },
    AddProjectAt {
        environment: String,
        path: String,
    },
    TypeProjectPath(String),
    RenameProject(String),
    RemoveProject(String),
    ConfirmRemoveProject(String),
    ConfirmGit(String),
    QueueMenu(String, String),
    EditQueued(String, String),
    RevertMenu,
    Git(String),
    GitStatus,
    GitPull,
    Copy(String),
    Cite {
        comment: bool,
    },
    /// The buttons under a response, by item id.
    CopyResponse(String),
    ForkResponse(String),
    ReplyResponse(String),
    RemoveResponse(usize),
    CopySelection,
    RemoveCitation(usize),
    RemoveAttachment(usize),
    ToggleExpand(String),
    SetTheme(String),
    ThemeMenu,
    /// A partial server settings patch.
    ServerSetting(serde_json::Value),
    /// Which provider the Usage window shows; all of them when empty.
    UsageProvider(Option<String>),
    LoadEarlier,
    Complete(usize),
    ScrollBottom,
    Nothing,
}

#[derive(Debug, Clone)]
pub enum Context {
    Thread(String),
    Project(String),
    Transcript { item: Option<usize> },
    Composer,
}

/// A clickable screen area from the last frame. Later entries sit on top.
#[derive(Debug, Clone)]
pub struct Hit {
    pub rect: Rect,
    pub left: Option<Act>,
    pub right: Option<Context>,
}

#[derive(Debug, Clone, Default)]
pub struct MenuItem {
    pub label: String,
    pub detail: String,
    pub act: Option<Act>,
    pub children: Vec<MenuItem>,
    pub checked: bool,
    pub disabled: bool,
    pub destructive: bool,
    pub separator: bool,
}

pub fn item(label: impl Into<String>, act: Act) -> MenuItem {
    MenuItem {
        label: label.into(),
        act: Some(act),
        ..Default::default()
    }
}

impl MenuItem {
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }
    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }
    pub fn separated(mut self) -> Self {
        self.separator = true;
        self
    }
    pub fn submenu(label: impl Into<String>, children: Vec<MenuItem>) -> Self {
        Self {
            label: label.into(),
            children,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone)]
pub enum PromptKind {
    Rename(String),
    Snooze(String),
    RenameProject(String),
    Comment(Citation),
    Branch(String),
    EditQueued(String, String),
    AddSsh,
    AddLink,
    /// A project folder on the machine with this key.
    ProjectPath(String),
}

pub enum Overlay {
    /// Anchored dropdown or right-click menu.
    Menu {
        at: Position,
        items: Vec<MenuItem>,
        cursor: usize,
        /// The first content row shown, when the menu is taller than the screen.
        first: usize,
        /// The cursor `first` was last adjusted to keep in view.
        followed: Option<usize>,
        rect: Rect,
    },
    /// Centred list with a filter box.
    Picker {
        title: String,
        items: Vec<MenuItem>,
        filter: Editor,
        cursor: usize,
        /// Search results: the server matches the filter, so it is not applied again here.
        live: bool,
        rect: Rect,
    },
    /// The model picker.
    Models {
        state: crate::picker::State,
        rect: Rect,
    },
    /// The sidebar's project menu.
    Projects {
        state: crate::projects::State,
        rect: Rect,
    },
    /// The "Attach file" window, also used to pick a project's folder.
    Files {
        state: crate::browser::State,
        rect: Rect,
    },
    Prompt {
        title: String,
        editor: Editor,
        kind: PromptKind,
        rect: Rect,
    },
    Text {
        title: String,
        lines: Vec<Line<'static>>,
        scroll: usize,
        rect: Rect,
    },
    Settings {
        state: crate::settings::State,
        rect: Rect,
    },
    Usage {
        state: crate::usage::State,
        rect: Rect,
    },
}

impl Overlay {
    pub fn rect(&self) -> Rect {
        match self {
            Overlay::Menu { rect, .. }
            | Overlay::Picker { rect, .. }
            | Overlay::Models { rect, .. }
            | Overlay::Files { rect, .. }
            | Overlay::Projects { rect, .. }
            | Overlay::Prompt { rect, .. }
            | Overlay::Text { rect, .. }
            | Overlay::Settings { rect, .. }
            | Overlay::Usage { rect, .. } => *rect,
        }
    }
}

pub fn filtered<'a>(items: &'a [MenuItem], query: &str) -> Vec<&'a MenuItem> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    items
        .iter()
        .filter(|i| {
            let hay = format!("{} {}", i.label, i.detail).to_lowercase();
            words.iter().all(|w| hay.contains(w))
        })
        .collect()
}

/// Where a new thread will be created once its first message is sent.
#[derive(Debug, Clone)]
pub struct Pending {
    pub project_id: String,
    pub model: ModelSelection,
    pub runtime: RuntimeMode,
    pub plan: bool,
    pub worktree: bool,
}

pub enum Request {
    Diff,
    Search,
    Archived,
    Files(String),
    Branches(String),
    PullRequests,
    Text(String),
    Limits,
    /// Usage history for this many days.
    UsageHistory(u32),
    Settings,
    /// The folders of the machine with this key.
    Folders(String),
    /// A provider's skills and commands in one folder.
    Catalog((String, String)),
    /// An attachment for the draft `draft`; `temporary` is deleted once it is uploaded.
    Upload {
        draft: String,
        temporary: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    pub line: usize,
    pub column: usize,
}

/// A mouse selection over transcript lines.
#[derive(Debug, Clone, Copy)]
pub struct Selection {
    pub anchor: Point,
    pub head: Point,
    pub dragging: bool,
}

impl Selection {
    pub fn range(&self) -> (Point, Point) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

/// The transcript as last drawn, so the mouse can be mapped back to text.
#[derive(Default)]
pub struct Rendered {
    pub lines: Vec<Line<'static>>,
    /// For each line, the index into `ThreadView::items`.
    pub owners: Vec<Option<usize>>,
    pub area: Rect,
    pub top: usize,
}

pub struct Completion {
    pub word: String,
    /// (inserted text, label, description)
    pub entries: Vec<(String, String, String)>,
    pub cursor: usize,
}

impl Completion {
    /// A line that says what is going on and cannot be chosen.
    fn note(word: &str, text: &str) -> Self {
        Self {
            word: word.to_string(),
            entries: vec![(String::new(), String::new(), text.to_string())],
            cursor: 0,
        }
    }

    pub fn is_note(&self) -> bool {
        self.entries.len() == 1 && self.entries[0].0.is_empty()
    }
}

const QUIT_COMMAND: &str = "/q";

/// A provider's skills and slash commands in one folder.
pub struct Catalog {
    lists: Option<(Vec<Named>, Vec<Named>)>,
    asked: Instant,
}

/// The composer of a thread that is not on screen.
#[derive(Default)]
struct Stowed {
    editor: Editor,
    attachments: Vec<Attachment>,
    citations: Vec<Citation>,
    responses: Vec<ResponseRef>,
}

impl Stowed {
    fn is_empty(&self) -> bool {
        self.editor.is_empty()
            && self.attachments.is_empty()
            && self.citations.is_empty()
            && self.responses.is_empty()
    }
}

struct Submission {
    key: String,
    contents: Draft,
}

/// Where the composer is in the thread's earlier prompts.
struct Recalled {
    index: usize,
    /// The prompt as it was put in the composer.
    text: String,
    /// What was there before the first step back.
    draft: String,
}

pub struct App {
    commands: Sender<Command>,
    pub config_dir: PathBuf,
    pub config: Config,
    pub themes: Vec<Theme>,
    pub theme: Theme,

    pub connected: bool,
    pub connection: String,
    pub server_label: String,
    pub environments: Vec<Environment>,
    /// The key of the machine the core was last told to focus on.
    pub focus: String,
    pub form: Option<Form>,
    /// The text last sent to the open search, and whether its answer is still due.
    searched: Option<String>,
    searching: bool,
    pub projects: Vec<Project>,
    pub sidebar: Sidebar,
    sidebar_loaded: bool,
    pub providers: Vec<Provider>,
    pub view: Option<ThreadView>,
    pub stash: Vec<StashEntry>,
    pub server_settings: Option<serde_json::Value>,
    /// The provider limits as the server last reported them.
    pub usage: Option<Vec<UsageWindow>>,
    pub(crate) limits_asked: Option<Instant>,
    pub usage_history: Option<Result<UsageSummary, String>>,

    pub selected: Option<String>,
    /// The only project the sidebar shows, or all of them.
    pub project_scope: Option<String>,
    pub pending: Option<Pending>,
    pub terminal: crate::terminal::Pane,
    pub files: crate::file_pane::Pane,
    pub editor: Editor,
    recalled: Option<Recalled>,
    pub attachments: Vec<Attachment>,
    /// Images pasted into the text: draft, content hash and file name.
    catalogs: HashMap<(String, String), Catalog>,
    pasted_images: Vec<(String, u64, String)>,
    pub citations: Vec<Citation>,
    /// Responses being replied to.
    pub responses: Vec<ResponseRef>,
    drafts: HashMap<String, Stowed>,
    submissions: HashMap<u64, Submission>,
    pub completion: Option<Completion>,
    dismissed_completion: String,

    pub overlays: Vec<Overlay>,
    pub hits: Vec<Hit>,
    pub mouse: Position,
    /// The sidebar as last drawn, zero when hidden, and the screen it shares.
    pub side: u16,
    pub screen_width: u16,
    /// The sidebar's edge is being dragged.
    pub resizing: bool,
    /// Lines scrolled up from the newest.
    pub scroll: usize,
    pub sidebar_scroll: usize,
    pub snoozed_open: bool,
    pub sidebar_focus: bool,
    /// Too narrow for the sidebar beside the chat, so one of them has the whole window.
    pub narrow: bool,
    /// Which of the two a narrow window shows. It starts on the thread list.
    pub listing: bool,
    /// The sidebar still has to scroll to the thread the keyboard moved to.
    pub reveal: bool,
    pub expanded: HashSet<String>,
    pub rendered: Rendered,
    pub selection: Option<Selection>,
    pub answers: Vec<(String, Vec<String>)>,
    pub status: Option<(String, bool, Instant)>,
    requests: HashMap<u64, Request>,
    next_request: u64,
    armed_quit: Option<Instant>,
    pub quit: bool,
    /// A directory the main loop should open a shell in.
    pub shell: Option<PathBuf>,
    /// Text the main loop should copy to the clipboard.
    pub clipboard: Option<String>,
    /// The main loop should read the system clipboard.
    pub paste_requested: bool,
}

impl App {
    pub fn new(commands: Sender<Command>, config_dir: PathBuf) -> Self {
        let config: Config = std::fs::read_to_string(config_dir.join("config.toml"))
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default();
        let themes = theme::load_all(&config_dir);
        let theme = themes
            .iter()
            .find(|t| t.name == config.theme)
            .unwrap_or(&themes[0])
            .clone();
        Self {
            commands,
            config_dir,
            config,
            themes,
            theme,
            connected: false,
            connection: "connecting".into(),
            server_label: String::new(),
            environments: Vec::new(),
            focus: String::new(),
            searched: None,
            form: None,
            searching: false,
            projects: Vec::new(),
            sidebar: Sidebar::default(),
            sidebar_loaded: false,
            providers: Vec::new(),
            view: None,
            stash: Vec::new(),
            server_settings: None,
            usage: None,
            limits_asked: None,
            usage_history: None,
            selected: None,
            project_scope: None,
            pending: None,
            editor: Editor::default(),
            attachments: Vec::new(),
            catalogs: Default::default(),
            pasted_images: Vec::new(),
            recalled: None,
            terminal: Default::default(),
            files: Default::default(),
            citations: Vec::new(),
            responses: Vec::new(),
            drafts: HashMap::new(),
            submissions: HashMap::new(),
            completion: None,
            dismissed_completion: String::new(),
            overlays: Vec::new(),
            hits: Vec::new(),
            mouse: Position::default(),
            side: 0,
            screen_width: 0,
            resizing: false,
            scroll: 0,
            sidebar_scroll: 0,
            snoozed_open: false,
            sidebar_focus: false,
            narrow: false,
            listing: true,
            reveal: false,
            expanded: HashSet::new(),
            rendered: Rendered::default(),
            selection: None,
            answers: Vec::new(),
            status: None,
            requests: HashMap::new(),
            next_request: 0,
            armed_quit: None,
            quit: false,
            shell: None,
            clipboard: None,
            paste_requested: false,
        }
    }

    pub fn send(&mut self, command: Command) {
        if self.commands.send(command).is_err() {
            self.notify("The connection to T3 Code has stopped.", true);
        }
    }

    fn query(&mut self, kind: Request, query: Query) {
        self.next_request += 1;
        self.requests.insert(self.next_request, kind);
        self.send(Command::Query {
            req: self.next_request,
            query,
        });
    }

    pub fn query_usage(&mut self, days: u32) {
        // Ask again on the next tick, whatever was asked before.
        self.limits_asked = None;
        self.query(Request::UsageHistory(days), Query::UsageSummary { days });
    }

    /// Keeps the limits current while they are on screen.
    pub fn tick(&mut self) {
        self.sync_focus();
        self.live_search();
        self.sync_form();
        const EVERY: Duration = Duration::from_secs(60);
        if self.limits_shown() && self.limits_asked.is_none_or(|at| at.elapsed() >= EVERY) {
            self.limits_asked = Some(Instant::now());
            self.query(Request::Limits, Query::RefreshUsageLimits);
        }
    }

    pub fn open_search(&mut self) {
        self.pick("Search all threads", Vec::new());
        if let Some(Overlay::Picker { live, .. }) = self.overlays.last_mut() {
            *live = true;
        }
        self.searched = None;
        self.live_search();
    }

    /// Asks again whenever the text has changed, one question at a time.
    fn live_search(&mut self) {
        let Some(Overlay::Picker {
            filter, live: true, ..
        }) = self.overlays.last()
        else {
            return;
        };
        let text = filter.text().trim().to_string();
        if self.searching || self.searched.as_ref() == Some(&text) {
            return;
        }
        self.searched = Some(text.clone());
        self.searching = true;
        self.query(Request::Search, Query::SearchThreads { text });
    }

    pub fn notify(&mut self, message: impl Into<String>, error: bool) {
        self.status = Some((message.into(), error, Instant::now()));
    }

    fn save_config(&mut self) {
        let result = std::fs::create_dir_all(&self.config_dir).and_then(|()| {
            let text = toml::to_string(&self.config).unwrap_or_default();
            std::fs::write(self.config_dir.join("config.toml"), text)
        });
        if let Err(error) = result {
            self.notify(format!("Could not save settings: {error}"), true);
        }
    }

    // ---- lookups ----

    pub fn threads(&self) -> impl Iterator<Item = &ThreadSummary> {
        let s = &self.sidebar;
        s.pinned
            .iter()
            .chain(&s.active)
            .chain(&s.snoozed)
            .chain(&s.settled)
    }

    /// The threads of `list` that the sidebar's project filter lets through.
    pub fn in_scope<'a>(
        &'a self,
        list: &'a [ThreadSummary],
    ) -> impl Iterator<Item = &'a ThreadSummary> {
        // A project that has since been removed no longer narrows the list.
        let scope = self
            .project_scope
            .as_ref()
            .filter(|id| self.project(id).is_some());
        list.iter()
            .filter(move |t| scope.is_none_or(|id| *id == t.project_id))
    }

    pub fn list_shown(&self) -> bool {
        self.narrow && self.listing
    }

    /// Leaves a narrow window's thread list for the chat, which is only now being read.
    pub fn show_chat(&mut self) {
        let was_list = self.list_shown();
        self.listing = false;
        self.sidebar_focus = false;
        if was_list && let Some(id) = self.selected.clone() {
            self.send(Command::Thread {
                thread_id: id,
                action: ThreadAction::MarkRead,
            });
        }
    }

    pub fn show_list(&mut self) {
        self.listing = true;
        self.reveal = true;
        self.sidebar_focus = false;
        self.terminal.focused = false;
        self.completion = None;
        self.selection = None;
        self.resizing = false;
    }

    /// The threads with a row in the sidebar, top to bottom. Snoozed and settled threads
    /// count only while their rows are on screen.
    pub(crate) fn listed_ids(&self) -> Vec<String> {
        let shelf = |open: bool| open && self.side > 0;
        let s = &self.sidebar;
        let snoozed: &[_] = if shelf(self.snoozed_open) {
            &s.snoozed
        } else {
            &[]
        };
        let settled: &[_] = if shelf(self.config.settled_open) {
            &s.settled
        } else {
            &[]
        };
        [&s.pinned[..], &s.active, snoozed, settled]
            .into_iter()
            .flat_map(|list| self.in_scope(list))
            .map(|t| t.id.clone())
            .collect()
    }

    /// Goes to the next or previous thread in the sidebar, wrapping at the ends.
    pub fn cycle_thread(&mut self, back: bool) {
        let ids = self.listed_ids();
        let count = ids.len();
        if count == 0 {
            return;
        }
        // From a hidden thread or the new-thread composer, start at the matching end.
        let at = self
            .current()
            .and_then(|current| ids.iter().position(|id| *id == current.id));
        let next = match at {
            Some(at) if back => (at + count - 1) % count,
            Some(at) => (at + 1) % count,
            None if back => count - 1,
            None => 0,
        };
        let id = ids[next].clone();
        self.completion = None;
        self.reveal = true;
        self.select(id);
    }

    /// Closes a settled or deleted thread, in favour of its nearest unfinished neighbour.
    pub(crate) fn leave_thread(&mut self, id: &str) {
        if self.current().is_none_or(|t| t.id != id) {
            return;
        }
        let project = self.current().map(|t| t.project_id.clone());
        let ids = self.listed_ids();
        let at = ids.iter().position(|other| other == id).unwrap_or(0);
        let (before, after) = ids.split_at(at);
        let next = after
            .iter()
            .chain(before.iter().rev())
            .find(|other| {
                *other != id
                    && self
                        .summary(other)
                        .is_some_and(|t| !t.settled && t.snoozed_until.is_none())
            })
            .cloned();
        match next {
            Some(next) => self.select(next),
            None => self.new_thread(project),
        }
    }

    pub fn summary(&self, id: &str) -> Option<&ThreadSummary> {
        self.threads().find(|t| t.id == id).or_else(|| {
            self.view
                .as_ref()
                .map(|v| &v.summary)
                .filter(|t| t.id == id)
        })
    }

    /// The thread on screen, or none while composing a new one.
    pub fn current(&self) -> Option<&ThreadSummary> {
        if self.pending.is_some() {
            return None;
        }
        self.selected.as_deref().and_then(|id| self.summary(id))
    }

    pub fn view(&self) -> Option<&ThreadView> {
        self.view
            .as_ref()
            .filter(|v| self.pending.is_none() && Some(&v.thread_id) == self.selected.as_ref())
    }

    pub fn project(&self, id: &str) -> Option<&Project> {
        self.projects.iter().find(|p| p.id == id)
    }

    pub fn current_project(&self) -> Option<&Project> {
        let id = match &self.pending {
            Some(p) => &p.project_id,
            None => &self.current()?.project_id,
        };
        self.project(id)
    }

    pub fn cwd(&self) -> Option<String> {
        self.current()
            .and_then(|t| t.worktree_path.clone())
            .or_else(|| self.current_project().map(|p| p.root.clone()))
    }

    pub fn selection_model(&self) -> Option<&ModelSelection> {
        match &self.pending {
            Some(p) => Some(&p.model),
            None => self.current().map(|t| &t.model),
        }
    }

    pub fn runtime(&self) -> RuntimeMode {
        self.pending
            .as_ref()
            .map(|p| p.runtime)
            .or(self.current().map(|t| t.runtime_mode))
            .unwrap_or_default()
    }

    pub fn plan_mode(&self) -> bool {
        self.pending
            .as_ref()
            .map(|p| p.plan)
            .or(self.current().map(|t| t.plan_mode))
            .unwrap_or(false)
    }

    pub fn provider(&self, instance: &str) -> Option<&Provider> {
        self.providers.iter().find(|p| p.instance_id == instance)
    }

    pub fn model(&self, selection: &ModelSelection) -> Option<&Model> {
        self.provider(&selection.instance_id)?
            .models
            .iter()
            .find(|m| m.slug == selection.model)
    }

    /// Context usage, only when the app would suggest compacting: a large Claude
    /// conversation resumed after its prompt cache has expired.
    pub fn compact_offer(&self) -> Option<ContextUsage> {
        const MIN_TOKENS: u64 = 200_000;
        const CACHE_TTL_MS: i64 = 70 * 60_000;
        let thread = self.current()?;
        let view = self.view()?;
        let usage = view.usage.filter(|u| u.used_tokens >= MIN_TOKENS)?;
        let provider = self.provider(&thread.model.instance_id)?;
        let setting = |key: &str| self.server_settings.as_ref().map(|s| &s[key]);
        let own = setting("providerInstances")
            .map(|all| &all[&thread.model.instance_id]["config"]["idleCompaction"])
            .and_then(|mode| mode.as_str())
            .filter(|mode| *mode != "default");
        let mode = own.or_else(|| setting("idleCompaction").and_then(|mode| mode.as_str()));
        (provider.driver == "claudeAgent"
            && mode != Some("off")
            && !self.busy()
            && view.queued.is_empty()
            && view.approvals.is_empty()
            && view.questions.is_empty()
            && now_ms() - thread.activity_at >= CACHE_TTL_MS)
            .then_some(usage)
    }

    /// Whether anything on screen is in motion: the agent, or one it started.
    pub fn animating(&self) -> bool {
        self.busy() || self.view().is_some_and(|v| !v.subagents.is_empty())
    }

    pub fn busy(&self) -> bool {
        self.current().is_some_and(|t| {
            matches!(
                t.status,
                ThreadStatus::Working
                    | ThreadStatus::Queued
                    | ThreadStatus::NeedsApproval
                    | ThreadStatus::NeedsInput
            )
        })
    }

    // ---- server events ----

    pub fn event(&mut self, event: Event) {
        match event {
            Event::Connection { connected, detail } => {
                self.connected = connected;
                self.connection = detail;
            }
            Event::Server { label, .. } => {
                self.server_label = label;
                // Settings decide whether compaction is ever suggested.
                self.query(Request::Settings, Query::Settings);
            }
            Event::Projects(projects) => {
                self.projects = projects;
                self.open_initial();
            }
            Event::Sidebar(sidebar) => {
                self.sidebar = sidebar;
                self.sidebar_loaded = true;
                self.note_created_drafts();
                self.open_initial();
            }
            Event::UsageLimits(windows) => self.usage = Some(windows),
            Event::Environments(environments) => self.environments = environments,
            Event::Providers(providers) => {
                self.providers = providers;
                self.fit_pending_model();
            }
            Event::Terminals {
                thread_id,
                terminals,
            } => self.terminal_list(thread_id, terminals),
            Event::Terminal {
                thread_id,
                terminal_id,
                update,
            } => self.terminal_update(thread_id, terminal_id, update),
            Event::Thread(view) => {
                if Some(&view.thread_id) == self.selected.as_ref() {
                    self.view = Some(*view);
                    self.sync_form();
                }
            }
            Event::Stash(stash) => self.stash = stash,
            Event::ThreadCreated { thread_id } => {
                if self.draft_thread_id().as_ref() == Some(&thread_id) {
                    self.move_draft(&thread_id);
                } else {
                    self.stow_draft();
                }
                self.finish_draft_thread(&thread_id);
                self.restore_draft(&thread_id);
                self.pending = None;
                self.selected = Some(thread_id);
                self.scroll = 0;
            }
            Event::Submission { req, result } => self.submission_finished(req, result),
            Event::Notice { error, message } => self.notify(message, error),
            Event::Reply { req, result } => {
                if let Some(request) = self.requests.remove(&req) {
                    self.reply(request, result);
                }
            }
        }
    }

    /// Shows the newest thread, or the empty composer, once there is something to show.
    /// Projects and threads arrive in either order, so both events call this.
    fn open_initial(&mut self) {
        if !self.sidebar_loaded || self.selected.is_some() || self.pending.is_some() {
            return;
        }
        let first = self
            .sidebar
            .pinned
            .iter()
            .chain(&self.sidebar.active)
            .next();
        match first.map(|t| t.id.clone()) {
            Some(id) => self.select(id),
            None => self.new_thread(None),
        }
    }

    /// A slow answer for a range that is no longer chosen is dropped.
    fn usage_answer(&mut self, days: u32, answer: Result<UsageSummary, String>) {
        let current = self
            .overlays
            .iter()
            .any(|o| matches!(o, Overlay::Usage { state, .. } if state.days == days));
        if current {
            self.usage_history = Some(answer);
        }
    }

    fn reply(&mut self, request: Request, result: Result<Reply, String>) {
        if let Request::Upload {
            temporary: Some(path),
            ..
        } = &request
        {
            crate::paste::discard(path);
        }
        if matches!(request, Request::Search) {
            self.searching = false;
        }
        let reply = match result {
            Ok(reply) => reply,
            Err(error) => {
                if let Request::Upload {
                    draft,
                    temporary: Some(path),
                } = &request
                {
                    self.drop_pasted(draft, path);
                }
                if let Request::UsageHistory(days) = request {
                    self.usage_answer(days, Err(error));
                } else {
                    self.notify(error, true);
                }
                return;
            }
        };
        match (request, reply) {
            (Request::Folders(environment), Reply::Folders { path, folders }) => {
                self.folder_list(environment, path, folders);
            }
            (Request::Diff, Reply::Diff(diff)) => {
                let lines = crate::view::diff_lines(&diff, &self.theme);
                self.show_text("Changes", lines);
            }
            (Request::Search, Reply::Threads(hits)) => {
                if let Some(Overlay::Picker {
                    items,
                    cursor,
                    live: true,
                    ..
                }) = self.overlays.last_mut()
                {
                    *items = hits
                        .into_iter()
                        .map(|h| {
                            item(one_line(&h.title, 40), Act::Select(h.thread_id))
                                .detail(one_line(&h.snippet, 60))
                        })
                        .collect();
                    *cursor = 0;
                }
                self.live_search();
            }
            (Request::Archived, Reply::Threads(hits)) => {
                let items = hits
                    .into_iter()
                    .map(|h| {
                        let id = h.thread_id;
                        MenuItem::submenu(
                            one_line(&h.title, 60),
                            vec![
                                item("Open", Act::Select(id.clone())),
                                item(
                                    "Unarchive",
                                    Act::Thread(id.clone(), ThreadAction::Unarchive),
                                ),
                                item("Delete", Act::ConfirmDelete(id)).destructive(),
                            ],
                        )
                    })
                    .collect();
                self.pick("Archived threads", items);
            }
            (
                Request::Catalog(key),
                Reply::Catalog {
                    skills,
                    slash_commands,
                },
            ) => {
                if let Some(entry) = self.catalogs.get_mut(&key) {
                    entry.lists = Some((skills, slash_commands));
                }
                // The open menu was drawn without them.
                if self.completion.take().is_some() {
                    self.refresh_completion();
                }
            }
            (Request::Files(word), Reply::Files(files)) => {
                if self.editor.word() == word {
                    let entries: Vec<_> = files
                        .into_iter()
                        .map(|f| {
                            let (folder, name) = f.rsplit_once('/').unwrap_or(("", &f));
                            (format!("@{f} "), name.to_string(), folder.to_string())
                        })
                        .collect();
                    self.completion = Some(if entries.is_empty() {
                        Completion::note(&word, "No matching files")
                    } else {
                        Completion {
                            word,
                            entries,
                            cursor: 0,
                        }
                    });
                }
            }
            (Request::Branches(cwd), Reply::Branches(branches)) => {
                let mut items = vec![item("+ New branch…", Act::NewBranch(cwd.clone()))];
                items.extend(branches.into_iter().map(|(name, current)| {
                    item(sanitize(&name), Act::SwitchBranch(cwd.clone(), name)).checked(current)
                }));
                self.pick("Switch branch", items);
            }
            (Request::PullRequests, Reply::PullRequests(list)) => {
                if list.is_empty() {
                    return self.notify("No open pull requests.", false);
                }
                let items = list
                    .into_iter()
                    .map(|pr| {
                        let label = format!("#{} {}", pr.number, one_line(&pr.title, 56));
                        let repository = sanitize(&pr.repository);
                        item(label, Act::OpenPullRequest(pr)).detail(repository)
                    })
                    .collect();
                self.pick("Pull requests", items);
            }
            (Request::Text(title), Reply::Text(body)) => {
                let lines = sanitize(&body)
                    .lines()
                    .map(|l| Line::raw(l.to_string()))
                    .collect();
                self.show_text(&title, lines);
            }
            (Request::UsageHistory(days), Reply::UsageSummary(data)) => {
                self.usage_answer(days, Ok(*data));
            }
            (Request::Settings, Reply::Settings(value)) => self.server_settings = Some(value),
            (Request::Upload { draft, .. }, Reply::Uploaded(attachment)) => {
                // The user may have moved to another thread while it uploaded.
                if self.draft_key().as_ref() == Some(&draft) {
                    self.attachments.push(attachment);
                } else {
                    self.drafts
                        .entry(draft)
                        .or_default()
                        .attachments
                        .push(attachment);
                }
                self.status = None;
            }
            (Request::Text(title), Reply::Done) => self.notify(format!("{title} done."), false),
            _ => {}
        }
    }

    // ---- navigation ----

    /// Which draft the composer is editing.
    fn draft_key(&self) -> Option<String> {
        match (&self.pending, &self.selected) {
            (Some(p), _) => Some(format!("new:{}", p.project_id)),
            (None, id) => id.clone(),
        }
    }

    fn stow_draft(&mut self) {
        let Some(key) = self.draft_key() else {
            return;
        };
        let draft = Stowed {
            editor: std::mem::take(&mut self.editor),
            attachments: std::mem::take(&mut self.attachments),
            citations: std::mem::take(&mut self.citations),
            responses: std::mem::take(&mut self.responses),
        };
        self.drafts.insert(key, draft);
    }

    fn restore_draft(&mut self, key: &str) {
        let draft = self.drafts.remove(key).unwrap_or_default();
        self.editor = draft.editor;
        self.attachments = draft.attachments;
        self.citations = draft.citations;
        self.responses = draft.responses;
        self.completion = None;
    }

    pub fn select(&mut self, id: String) {
        if self.pending.is_none() && self.selected.as_deref() == Some(id.as_str()) {
            return;
        }
        self.stow_draft();
        self.restore_draft(&id);
        self.pending = None;
        self.selected = Some(id.clone());
        self.terminal.focused = false;
        self.scroll = 0;
        self.selection = None;
        self.answers.clear();
        self.send(Command::SelectThread(Some(id.clone())));
        self.sync_focus();
        // A thread highlighted in the list has not been read yet.
        if !self.list_shown() {
            self.send(Command::Thread {
                thread_id: id,
                action: ThreadAction::MarkRead,
            });
        }
    }

    fn default_model(&self, project: &Project) -> ModelSelection {
        project
            .default_model
            .clone()
            .or_else(|| self.selection_model().cloned())
            .or_else(|| self.threads().next().map(|t| t.model.clone()))
            .or_else(|| {
                self.providers.iter().find_map(|p| {
                    p.models.first().map(|m| ModelSelection {
                        instance_id: p.instance_id.clone(),
                        model: m.slug.clone(),
                        options: Vec::new(),
                    })
                })
            })
            .unwrap_or_default()
    }

    /// Opens the empty composer; the thread is only created when a message is sent.
    pub fn new_thread(&mut self, project: Option<String>) {
        let id = project
            .or_else(|| self.project_scope.clone())
            .or_else(|| self.current_project().map(|p| p.id.clone()));
        let Some(project) = id
            .and_then(|id| self.project(&id).cloned())
            .or_else(|| self.projects.first().cloned())
        else {
            return;
        };
        let pending = Pending {
            model: self.default_model(&project),
            runtime: self.runtime(),
            plan: false,
            worktree: false,
            project_id: project.id.clone(),
        };
        self.stow_draft();
        self.restore_draft(&format!("new:{}", project.id));
        self.pending = Some(pending);
        self.selected = None;
        self.view = None;
        self.selection = None;
        self.sidebar_focus = false;
        self.send(Command::SelectThread(None));
        self.sync_focus();
        self.fit_pending_model();
    }

    // ---- composer ----

    pub fn upload(&mut self, path: PathBuf, temporary: bool) {
        let Some(draft) = self.draft_key() else {
            return self.notify("Add a project first: ctrl+k → Add project.", true);
        };
        self.next_request += 1;
        let temporary = temporary.then(|| path.clone());
        self.requests
            .insert(self.next_request, Request::Upload { draft, temporary });
        self.notify("Uploading…", false);
        self.send(Command::Upload {
            req: self.next_request,
            path,
        });
    }

    fn uploading(&self) -> bool {
        let key = self.draft_key();
        self.requests
            .values()
            .any(|r| matches!(r, Request::Upload { draft, .. } if Some(draft) == key.as_ref()))
    }

    /// The system clipboard, read after ctrl+v.
    pub fn pasted(&mut self, clip: Result<Clip, String>) {
        match clip {
            Ok(Clip::Text(text)) if !text.is_empty() => self.paste(&text),
            Ok(Clip::Text(_)) => {}
            Ok(Clip::Image(path)) if self.overlays.is_empty() => self.paste_image(path),
            Ok(Clip::Image(path)) => {
                crate::paste::discard(&path);
                self.notify("Close the menu to paste an image.", true);
            }
            Err(error) => self.notify(error, true),
        }
    }

    /// Puts the image where the cursor is, as `image-1`, `image-2` and so on within one
    /// prompt. The same image goes in only once.
    fn paste_image(&mut self, path: PathBuf) {
        let (Ok(bytes), Some(draft)) = (std::fs::read(&path), self.draft_key()) else {
            return self.upload(path, true);
        };
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        let hash = hasher.finish();
        let text = self.editor.text();
        let mine = || self.pasted_images.iter().filter(|p| p.0 == draft);
        if mine().any(|(_, h, n)| *h == hash && text.contains(&format!("[{n}]"))) {
            return crate::paste::discard(&path);
        }
        // Numbers are not reused while the prompt lasts: a deleted token can be undone.
        let number = mine()
            .map(|p| p.2.as_str())
            .chain(self.attachments.iter().map(|a| a.name.as_str()))
            .filter_map(|n| n.strip_prefix("image-")?.split('.').next()?.parse().ok())
            .max()
            .map_or(1, |n: u32| n + 1);
        let extension = path
            .extension()
            .map_or("png".into(), |e| e.to_string_lossy());
        let name = format!("image-{number}.{extension}");
        let named = path.with_file_name(&name);
        if let Err(error) = std::fs::rename(&path, &named) {
            return self.notify(format!("Could not paste the image: {error}"), true);
        }
        self.pasted_images.push((draft, hash, name.clone()));
        self.editor.insert_atom(format!("[{name}]"));
        self.completion = None;
        self.upload(named, true);
    }

    /// Takes the token of an image that failed to upload back out of its draft.
    fn drop_pasted(&mut self, draft: &str, path: &std::path::Path) {
        let Some(name) = path.file_name().map(|n| n.to_string_lossy()) else {
            return;
        };
        self.pasted_images
            .retain(|p| p.0 != draft || p.2 != name.as_ref());
        let current = self.draft_key().as_deref() == Some(draft);
        let editor = if current {
            Some(&mut self.editor)
        } else {
            self.drafts.get_mut(draft).map(|d| &mut d.editor)
        };
        if let Some(editor) = editor {
            editor.remove_atom(&format!("[{name}]"));
        }
    }

    /// Whether the attachment lives in the text rather than in a chip above it.
    pub fn is_inline(&self, attachment: &Attachment) -> bool {
        let draft = self.draft_key();
        self.pasted_images
            .iter()
            .any(|p| Some(&p.0) == draft.as_ref() && p.2 == attachment.name)
    }

    /// Attachments that go with the message: not those whose token was deleted.
    fn sent_attachments(&self) -> Vec<Attachment> {
        let text = self.editor.text();
        self.attachments
            .iter()
            .filter(|a| !self.is_inline(a) || text.contains(&format!("[{}]", a.name)))
            .cloned()
            .collect()
    }

    pub fn draft(&self) -> Draft {
        Draft {
            text: crate::mentions::expand(self.editor.text().trim(), &self.editor.atoms),
            attachments: self.sent_attachments(),
            citations: self.citations.clone(),
            responses: self.responses.clone(),
        }
    }

    pub fn has_draft(&self) -> bool {
        !self.editor.text().trim().is_empty()
            || !self.sent_attachments().is_empty()
            || !self.citations.is_empty()
            || !self.responses.is_empty()
    }

    pub fn resumable_limit(&self) -> Option<(&str, &UsageLimitResume)> {
        let view = self.view()?;
        if self.has_draft()
            || self.uploading()
            || view.loading
            || view.summary.archived
            || !self.connected
            || self.current()?.status != ThreadStatus::Failed
            || !view.approvals.is_empty()
            || !view.questions.is_empty()
        {
            return None;
        }
        let resume = view.usage_limit_resume.as_ref()?;
        (resume.resets_at <= now_ms()).then_some((view.thread_id.as_str(), resume))
    }

    fn clear_draft(&mut self) {
        if let Some(draft) = self.draft_key() {
            self.pasted_images.retain(|p| p.0 != draft);
        }
        self.editor = Editor::default();
        self.attachments.clear();
        self.citations.clear();
        self.responses.clear();
        self.completion = None;
    }

    fn submission_finished(&mut self, req: u64, result: Result<(), String>) {
        let Some(Submission { key, contents }) = self.submissions.remove(&req) else {
            return;
        };
        if let Err(error) = result {
            self.notify(error, true);
            return;
        }
        let current = self.draft_key().as_deref() == Some(&key);
        if current {
            self.stow_draft();
        }
        let Some(draft) = self.drafts.get_mut(&key) else {
            return;
        };
        // Whatever was added while it was being sent has not been sent.
        if let Some(rest) = draft.editor.text().strip_prefix(&contents.text) {
            if rest.is_empty() {
                draft.editor = Editor::default();
            } else {
                draft.editor.drop_prefix(contents.text.len());
            }
            draft
                .attachments
                .retain(|a| !contents.attachments.contains(a));
            draft.citations.retain(|c| !contents.citations.contains(c));
            draft.responses.retain(|r| !contents.responses.contains(r));
        }
        let uploading = self
            .requests
            .values()
            .any(|request| matches!(request, Request::Upload { draft, .. } if draft == &key));
        if draft.is_empty() && !uploading {
            self.drafts.remove(&key);
            self.pasted_images.retain(|entry| entry.0 != key);
        }
        if current {
            self.restore_draft(&key);
        }
    }

    /// The core has stopped for good, so nothing it still owed will come. Returns whether
    /// that was news.
    pub fn core_stopped(&mut self) -> bool {
        if !self.connected && self.submissions.is_empty() {
            return false;
        }
        self.connected = false;
        self.connection = "stopped".into();
        let message = if self.submissions.is_empty() {
            "The connection to T3 Code has stopped. Restart e3code."
        } else {
            "The connection to T3 Code stopped while sending. Delivery is unknown."
        };
        self.submissions.clear();
        self.notify(message, true);
        true
    }

    /// Hands the new-thread draft on screen to the thread made from it, unless something
    /// was already written there.
    fn move_draft(&mut self, id: &str) {
        let Some(from) = self.draft_key() else {
            return;
        };
        self.stow_draft();
        if self.drafts.get(id).is_some_and(|draft| !draft.is_empty()) {
            return;
        }
        if let Some(draft) = self.drafts.remove(&from) {
            self.drafts.insert(id.into(), draft);
        }
        for entry in &mut self.pasted_images {
            if entry.0 == from {
                entry.0 = id.into();
            }
        }
        for request in self.requests.values_mut() {
            if let Request::Upload { draft, .. } = request
                && *draft == from
            {
                *draft = id.into();
            }
        }
    }

    /// The unanswered question, if the agent is waiting for one.
    pub fn question(&self) -> Option<(&QuestionRequest, &Question)> {
        let request = self.view()?.questions.first()?;
        Some((request, request.questions.get(self.answers.len())?))
    }

    fn answer(&mut self, text: &str) {
        let Some((request, question)) = self.question() else {
            return;
        };
        let picks: Vec<Option<String>> = text
            .split(',')
            .map(|p| {
                let n: usize = p.trim().parse().ok()?;
                question.options.get(n.checked_sub(1)?).map(|o| o.0.clone())
            })
            .collect();
        let numbered =
            picks.iter().all(Option::is_some) && (question.multi_select || picks.len() == 1);
        let values = if numbered {
            picks.into_iter().flatten().collect()
        } else {
            vec![text.to_string()]
        };
        let request_id = request.request_id.clone();
        let total = request.questions.len();
        let id = question.id.clone();
        self.answers.push((id, values));
        self.editor = Editor::default();
        if self.answers.len() == total
            && let Some(thread_id) = self.selected.clone()
        {
            let answers = std::mem::take(&mut self.answers);
            let action = ThreadAction::Answer {
                request_id,
                answers,
            };
            self.send(Command::Thread { thread_id, action });
        }
    }

    fn submit(&mut self, mode: SendMode) {
        // e3code's own command; it never reaches the agent.
        if self.editor.text().trim() == QUIT_COMMAND {
            self.quit = true;
            return;
        }
        if self.question().is_some() {
            let text = self.editor.text().trim().to_string();
            if !text.is_empty() {
                self.answer(&text);
            }
            return;
        }
        // Sending now would leave the attachment behind.
        if self.uploading() {
            return self.notify("Still uploading. Send again in a moment.", false);
        }
        if !self.has_draft() {
            return;
        }
        let Some(key) = self.draft_key() else {
            return self.notify("Add a project first: ctrl+k → Add project.", true);
        };
        if self
            .submissions
            .values()
            .any(|submission| submission.key == key)
        {
            return self.notify(
                "Waiting for the server to acknowledge the submission.",
                false,
            );
        }
        let reserved = self.reserve_draft_thread();
        if let Some(id) = &reserved
            && self.summary(id).is_some()
        {
            // An earlier attempt got through although its confirmation did not.
            self.move_draft(id);
            self.finish_draft_thread(id);
            self.select(id.clone());
            return self.notify(
                "The thread was already created. Check it before sending again.",
                true,
            );
        }
        self.next_request += 1;
        let req = self.next_request;
        let draft = self.draft();
        let command = if let Some(p) = self.pending.clone() {
            let new = NewThread {
                id: reserved,
                project_id: p.project_id,
                model: p.model,
                runtime_mode: p.runtime,
                plan_mode: p.plan,
                branch: None,
                new_worktree: p.worktree,
            };
            Command::CreateThread {
                req: Some(req),
                new,
                first: Some(draft),
            }
        } else if let Some(thread_id) = self.selected.clone() {
            // While the agent works, enter queues; there is nothing to steer when it is idle.
            let mode = match mode {
                SendMode::Auto if self.busy() => SendMode::Queue,
                SendMode::Steer if !self.busy() => SendMode::Auto,
                mode => mode,
            };
            Command::Send {
                req: Some(req),
                thread_id,
                draft,
                mode,
            }
        } else {
            return;
        };
        if self.commands.send(command).is_err() {
            return self.notify("The connection to T3 Code has stopped.", true);
        }
        self.submissions.insert(
            req,
            Submission {
                key,
                contents: Draft {
                    text: self.editor.text().into(),
                    attachments: self.attachments.clone(),
                    citations: self.citations.clone(),
                    responses: self.responses.clone(),
                },
            },
        );
        self.scroll = 0;
    }

    /// Puts an earlier prompt of this thread in the composer, or steps back toward what
    /// was being written.
    fn recall(&mut self, older: bool) {
        let mut prompts: Vec<String> = self
            .view()
            .into_iter()
            .flat_map(|v| &v.items)
            .filter_map(|item| match &item.kind {
                ItemKind::User { segments, .. } => Some(
                    segments
                        .iter()
                        .filter_map(|s| match s {
                            Segment::Text(text) => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<String>()
                        .trim()
                        .to_string(),
                ),
                _ => None,
            })
            .filter(|text| !text.is_empty())
            .collect();
        prompts.dedup();
        let shown = |text: &str| crate::mentions::collapse(text).0;
        // An edited prompt is a new draft, and walking starts over from it.
        let at = self.recalled.take().filter(|r| {
            shown(&r.text) == self.editor.text() && prompts.get(r.index) == Some(&r.text)
        });
        let (index, draft) = match at {
            Some(r) => (r.index, r.draft),
            None if older => (prompts.len(), self.editor.text().to_string()),
            None => return,
        };
        let index = if older {
            index.saturating_sub(1)
        } else {
            index + 1
        };
        self.completion = None;
        match prompts.get(index) {
            Some(text) => {
                self.editor.load(text);
                self.recalled = Some(Recalled {
                    index,
                    text: text.clone(),
                    draft,
                });
            }
            None => self.editor.set(&draft),
        }
    }

    /// Asks for a folder's lists unless they are recent. True while the first answer
    /// is still on its way.
    fn fetch_catalog(&mut self, key: &(String, String)) -> bool {
        const FRESH: Duration = Duration::from_secs(60);
        if self
            .catalogs
            .get(key)
            .is_none_or(|c| c.asked.elapsed() > FRESH)
        {
            let lists = self.catalogs.remove(key).and_then(|c| c.lists);
            let asked = Instant::now();
            self.catalogs.insert(key.clone(), Catalog { lists, asked });
            self.query(
                Request::Catalog(key.clone()),
                Query::ProviderCatalog {
                    instance_id: key.0.clone(),
                    cwd: key.1.clone(),
                },
            );
        }
        self.catalogs[key].lists.is_none()
    }

    /// Recomputes `@` file, `$` skill and `/` command suggestions after the draft changes.
    pub fn refresh_completion(&mut self) {
        let word = self.editor.word().to_string();
        if !word.is_empty() && word == self.dismissed_completion {
            return;
        }
        self.dismissed_completion.clear();
        if self.completion.as_ref().is_some_and(|c| c.word == word) {
            return;
        }
        self.completion = None;
        if let Some(text) = word.strip_prefix('@') {
            // A bare `@` lists files straight away, as in the app.
            if let Some(cwd) = self.cwd() {
                let text = text.to_string();
                self.completion = Some(Completion::note(&word, "Searching files…"));
                self.query(Request::Files(word), Query::SearchFiles { cwd, text });
            }
        } else if word.starts_with('$') || (word.starts_with('/') && self.editor.text() == word) {
            let prefix = &word[..1];
            let query = word[1..].to_lowercase();
            let instance = self
                .selection_model()
                .map(|m| m.instance_id.clone())
                .unwrap_or_default();
            // Skills can differ by folder; the global lists stand in until the folder's
            // arrive.
            let key = self.cwd().map(|cwd| (instance.clone(), cwd));
            let loading = key.as_ref().is_some_and(|key| self.fetch_catalog(key));
            let folder = key
                .and_then(|key| self.catalogs.get(&key))
                .and_then(|c| c.lists.as_ref());
            let global = self.provider(&instance);
            let list = match folder {
                Some((skills, commands)) => Some(if prefix == "$" { skills } else { commands }),
                None => global.map(|p| {
                    if prefix == "$" {
                        &p.skills
                    } else {
                        &p.slash_commands
                    }
                }),
            };
            let mut entries: Vec<_> = list
                .into_iter()
                .flatten()
                .filter(|n| {
                    n.name.to_lowercase().contains(&query)
                        || n.description.to_lowercase().contains(&query)
                })
                .take(100)
                .map(|n| {
                    let name = format!("{prefix}{}", n.name.trim_start_matches(['$', '/']));
                    (
                        format!("{name} "),
                        sanitize(&name),
                        one_line(&n.description, 50),
                    )
                })
                .collect();
            // Typed in full it comes first, so enter quits straight away.
            if prefix == "/" && QUIT_COMMAND[1..].starts_with(&query) {
                let at = if query.is_empty() { entries.len() } else { 0 };
                let quit = (
                    format!("{QUIT_COMMAND} "),
                    QUIT_COMMAND.to_string(),
                    "Quit e3code".to_string(),
                );
                entries.insert(at, quit);
            }
            if !entries.is_empty() {
                self.completion = Some(Completion {
                    word,
                    entries,
                    cursor: 0,
                });
            } else if prefix == "$" {
                let text = if loading {
                    "Loading skills…"
                } else {
                    "No matching skills"
                };
                self.completion = Some(Completion::note(&word, text));
            }
        }
    }

    // ---- overlays ----

    pub fn menu(&mut self, at: Position, items: Vec<MenuItem>) {
        let cursor = items
            .iter()
            .position(|i| i.checked && !i.disabled)
            .or_else(|| items.iter().position(|i| !i.disabled))
            .unwrap_or(0);
        self.overlays.push(Overlay::Menu {
            at,
            items,
            cursor,
            first: 0,
            followed: None,
            rect: Rect::default(),
        });
    }

    pub fn pick(&mut self, title: impl Into<String>, items: Vec<MenuItem>) {
        self.overlays.push(Overlay::Picker {
            title: title.into(),
            items,
            filter: Editor::default(),
            cursor: 0,
            live: false,
            rect: Rect::default(),
        });
    }

    fn prompt(&mut self, title: impl Into<String>, initial: &str, kind: PromptKind) {
        self.overlays.push(Overlay::Prompt {
            title: title.into(),
            editor: Editor::with(initial),
            kind,
            rect: Rect::default(),
        });
    }

    fn show_text(&mut self, title: &str, lines: Vec<Line<'static>>) {
        self.overlays.push(Overlay::Text {
            title: title.into(),
            lines,
            scroll: 0,
            rect: Rect::default(),
        });
    }

    /// Runs the highlighted entry of the top menu or picker.
    pub fn choose(&mut self) {
        let (entry, at) = match self.overlays.last() {
            Some(Overlay::Menu {
                items,
                cursor,
                rect,
                ..
            }) => (
                items.get(*cursor).cloned(),
                Position::new(rect.right().saturating_sub(1), rect.y + 1 + *cursor as u16),
            ),
            Some(Overlay::Picker {
                items,
                filter,
                cursor,
                live,
                rect,
                ..
            }) => (
                filtered(items, if *live { "" } else { filter.text() })
                    .get(*cursor)
                    .map(|i| (*i).clone()),
                Position::new(rect.x + 4, rect.y + 4),
            ),
            _ => return,
        };
        let Some(entry) = entry.filter(|e| !e.disabled) else {
            return;
        };
        if !entry.children.is_empty() {
            return self.menu(at, entry.children);
        }
        // A dropdown inside settings leaves the window open.
        self.overlays.retain(|o| {
            matches!(
                o,
                Overlay::Settings { .. } | Overlay::Usage { .. } | Overlay::Models { .. }
            )
        });
        if let Some(act) = entry.act {
            self.run(act);
        }
    }

    pub fn submit_prompt(&mut self) {
        let Some(Overlay::Prompt { editor, kind, .. }) = self.overlays.pop() else {
            return;
        };
        let value = editor.text().trim().to_string();
        match kind {
            PromptKind::Comment(mut citation) => {
                citation.comment = (!value.is_empty()).then_some(value);
                self.citations.push(citation);
            }
            _ if value.is_empty() => {}
            PromptKind::Rename(id) => self.thread_action(id, ThreadAction::Rename(value)),
            PromptKind::Snooze(id) => match value.parse::<f64>() {
                Ok(hours) if hours > 0.0 => {
                    let until = now_ms() + (hours * 3_600_000.0) as i64;
                    self.thread_action(id, ThreadAction::Snooze { until });
                }
                _ => self.notify("Enter a number of hours.", true),
            },
            PromptKind::RenameProject(project_id) => self.send(Command::RenameProject {
                project_id,
                title: value,
            }),
            PromptKind::Branch(cwd) => self.query(
                Request::Text("Create branch".into()),
                Query::CreateBranch { cwd, name: value },
            ),
            PromptKind::AddSsh => self.add_environment(EnvironmentTarget::Ssh(value)),
            PromptKind::AddLink => self.add_environment(EnvironmentTarget::Link(value)),
            PromptKind::ProjectPath(environment) => self.add_project_at(&environment, value),
            PromptKind::EditQueued(id, run_id) => self.thread_action(
                id,
                ThreadAction::EditQueued {
                    run_id,
                    text: value,
                },
            ),
        }
    }

    // ---- citations ----

    pub fn selected_text(&self) -> String {
        let Some(selection) = self.selection else {
            return String::new();
        };
        let (from, to) = selection.range();
        let mut out = Vec::new();
        for line in from.line..=to.line {
            let Some(rendered) = self.rendered.lines.get(line) else {
                break;
            };
            let start = if line == from.line { from.column } else { 0 };
            let end = if line == to.line {
                to.column + 1
            } else {
                usize::MAX
            };
            let mut column = 0;
            let mut part = String::new();
            for c in rendered.to_string().chars() {
                if column >= start && column < end {
                    part.push(c);
                }
                column += unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
            }
            out.push(part.trim_end().to_string());
        }
        out.join("\n").trim().to_string()
    }

    /// A citation for the selection, or for the whole message `fallback` when nothing is selected.
    pub fn citation(&self, fallback: Option<usize>) -> Option<Citation> {
        let view = self.view()?;
        let selected = self.selection.filter(|s| !s.is_empty());
        let index = match selected {
            Some(s) => {
                let (from, to) = s.range();
                let owners = &self.rendered.owners;
                let first = owners.get(from.line).copied().flatten()?;
                (owners.get(to.line).copied().flatten()? == first).then_some(first)?
            }
            None => fallback?,
        };
        let source = view.items.get(index)?;
        let ItemKind::Assistant { text, .. } = &source.kind else {
            return None;
        };
        let quote = if selected.is_some() {
            self.selected_text()
        } else {
            text.clone()
        };
        (!quote.trim().is_empty()).then(|| Citation {
            thread_id: view.thread_id.clone(),
            message_id: source
                .message_id
                .clone()
                .unwrap_or_else(|| source.id.clone()),
            item_id: source.id.clone(),
            message_text: text.clone(),
            quote: truncate(&quote, 4000),
            comment: None,
        })
    }

    /// An assistant message on screen and its markdown.
    pub fn response(&self, item_id: &str) -> Option<(&Item, &str)> {
        let item = self.view()?.items.iter().find(|i| i.id == item_id)?;
        match &item.kind {
            ItemKind::Assistant { text, .. } => Some((item, text)),
            _ => None,
        }
    }

    /// The finished response that the assistant message at `index` is part of: itself, or
    /// the one that closes its turn.
    pub fn response_ending(&self, index: usize) -> Option<&Item> {
        let items = self.view()?.items.get(index..)?;
        if !matches!(items.first()?.kind, ItemKind::Assistant { .. }) {
            return None;
        }
        items
            .iter()
            .take_while(|i| !matches!(i.kind, ItemKind::User { .. }))
            .find(|i| i.response.is_some())
    }

    pub fn thread_action(&mut self, thread_id: String, action: ThreadAction) {
        let leaving = matches!(action, ThreadAction::Settle | ThreadAction::Delete)
            .then(|| thread_id.clone());
        self.send(Command::Thread { thread_id, action });
        if let Some(id) = leaving {
            self.leave_thread(&id);
        }
    }
}
