//! `--demo`: an in-memory stand-in for the data layer, so the UI can be tried without a server.
//! Nothing here reads or changes real threads, files or settings on the server.
use crate::app::now_ms;
use e3_core::*;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

const HOUR: i64 = 3_600_000;

struct Thread {
    summary: ThreadSummary,
    items: Vec<Item>,
    queued: Vec<QueuedMessage>,
    approvals: Vec<Approval>,
    questions: Vec<QuestionRequest>,
    tokens: u64,
}

/// A reply being typed out.
struct Stream {
    thread: String,
    item: String,
    words: Vec<String>,
    sent: usize,
}

struct Demo {
    events: Sender<Event>,
    projects: Vec<Project>,
    threads: Vec<Thread>,
    stash: Vec<StashEntry>,
    selected: Option<String>,
    streams: Vec<Stream>,
    settings: serde_json::Value,
    next: u64,
}

pub fn connect() -> Client {
    let (commands, receiver) = channel();
    let (events, client_events) = channel();
    let mut demo = Demo::new(events);
    demo.hello();
    std::thread::spawn(move || demo.run(receiver));
    Client {
        commands,
        events: client_events,
    }
}

fn model(instance: &str, slug: &str) -> ModelSelection {
    ModelSelection {
        instance_id: instance.into(),
        model: slug.into(),
        options: Vec::new(),
    }
}

fn usage_history(days: u32) -> UsageSummary {
    let today = chrono::Local::now().date_naive();
    let count = days.max(2);
    let slots: Vec<String> = (0..count)
        .rev()
        .map(|back| {
            (today - chrono::Duration::days(back.into()))
                .format("%Y-%m-%d")
                .to_string()
        })
        .collect();
    let mut buckets = Vec::new();
    for (n, slot) in slots.iter().rev().take(6).enumerate() {
        for (provider, model, cost) in [
            ("claude", "claude-sonnet-5-5", 21.5),
            ("codex", "gpt-6.2-sol", 7.25),
        ] {
            let cost = cost * (1.0 + (n % 3) as f64);
            buckets.push(UsageBucket {
                slot: slot.clone(),
                provider: provider.into(),
                model: model.into(),
                uncached_input: 90_000,
                cached_input: (cost * 4_000_000.0) as u64,
                cache_write: 400_000,
                output: 80_000,
                cost_usd: cost,
                cache_savings_usd: cost * 9.0,
                category_cost_usd: [cost * 0.1, cost * 0.6, cost * 0.2, cost * 0.1],
            });
        }
    }
    UsageSummary {
        slots,
        buckets,
        sessions: vec![("claude".into(), 7), ("codex".into(), 14)],
        notes: Vec::new(),
    }
}

fn user(id: &str, text: &str) -> Item {
    Item {
        id: id.into(),
        message_id: Some(format!("msg-{id}")),
        status: ItemStatus::Done,
        response: None,
        kind: ItemKind::User {
            segments: vec![Segment::Text(text.into())],
            attachments: vec![],
        },
    }
}

fn item(id: &str, kind: ItemKind) -> Item {
    Item {
        id: id.into(),
        message_id: Some(format!("msg-{id}")),
        status: ItemStatus::Done,
        response: None,
        kind,
    }
}

fn assistant(id: &str, text: &str) -> Item {
    let mut item = item(
        id,
        ItemKind::Assistant {
            text: text.into(),
            streaming: false,
        },
    );
    item.response = Some(response_meta(id));
    item
}

fn response_meta(item_id: &str) -> ResponseMeta {
    ResponseMeta {
        completed_at: now_ms(),
        fork: Some(ForkPoint {
            source_thread_id: String::new(),
            run_id: item_id.into(),
        }),
    }
}

const DIFF: &str = "diff --git a/src/main.rs b/src/main.rs
@@ -1,4 +1,6 @@
 fn main() {
-    println!(\"hello\");
+    let app = App::new();
+    app.run();
 }";

const ANSWER: &str = "I built the terminal client. Here is what changed:

## What works
- **Sidebar** with thread cards and a Settled shelf
- **Right-click menus** on threads, projects and messages
- **Citations**: drag across this text and press *Cite*

```rust
fn main() {
    App::new().run();
}
```

> Everything keeps your terminal's own background.

Run `cargo test` to check it.";

fn seed() -> (Vec<Project>, Vec<Thread>) {
    let project = |id: &str, title: &str| Project {
        id: id.into(),
        title: title.into(),
        root: std::env::current_dir()
            .map(|d| d.display().to_string())
            .unwrap_or_default(),
        default_model: None,
    };
    let thread =
        |id: &str, project: &str, title: &str, hours: i64, provider: (&str, &str)| Thread {
            summary: ThreadSummary {
                id: id.into(),
                project_id: project.into(),
                title: title.into(),
                activity_at: now_ms() - hours * HOUR,
                model: model(provider.0, provider.1),
                branch: Some("main".into()),
                auto_settle: true,
                has_completed_run: true,
                ..Default::default()
            },
            items: vec![
                user("u1", &format!("Let's work on: {title}")),
                assistant("a1", "Sure. Tell me where to start."),
            ],
            queued: Vec::new(),
            approvals: Vec::new(),
            questions: Vec::new(),
            tokens: 42_000,
        };
    let claude = ("claude", "sonnet");
    let codex = ("codex", "sol");

    let mut main = thread("t1", "t1code", "Build Full Terminal Chat Client", 6, claude);
    main.tokens = 236_000;
    main.items = vec![
        user(
            "u1",
            "I want a terminal client that looks like the real app.",
        ),
        item(
            "r1",
            ItemKind::Reasoning {
                text: "Check the layout of the app first.".into(),
            },
        ),
        item(
            "c1",
            ItemKind::Command {
                input: "rg -l Sidebar apps/web/src".into(),
                output:
                    "apps/web/src/components/Sidebar.tsx\napps/web/src/components/Sidebar.logic.ts"
                        .into(),
                exit_code: Some(0),
            },
        ),
        item(
            "f1",
            ItemKind::FileChange {
                path: "src/main.rs".into(),
                additions: 2,
                deletions: 1,
                diff: DIFF.into(),
            },
        ),
        item(
            "p1",
            ItemKind::Todo {
                steps: vec![
                    ("Draw the sidebar".into(), ItemStatus::Done, true),
                    ("Add right-click menus".into(), ItemStatus::Done, true),
                    ("Connect to the server".into(), ItemStatus::Running, false),
                ],
            },
        ),
        assistant("a1", ANSWER),
    ];

    let mut approval = thread("t2", "eshos", "eshOS", 11, claude);
    approval.summary.status = ThreadStatus::NeedsApproval;
    approval.approvals = vec![Approval {
        request_id: "ap1".into(),
        kind: "command".into(),
        detail: "sudo pacman -Syu".into(),
        reason: Some("Update packages before building the image.".into()),
    }];

    let mut question = thread("t3", "t1code", "Pick a colour scheme", 1, codex);
    question.summary.status = ThreadStatus::NeedsInput;
    question.questions = vec![QuestionRequest {
        request_id: "q1".into(),
        questions: vec![Question {
            id: "scheme".into(),
            header: "Theme".into(),
            question: "Which theme should be the default?".into(),
            options: vec![
                ("t3".into(), "T3".into(), "Matches the app".into()),
                (
                    "terminal".into(),
                    "Terminal".into(),
                    "Your terminal's colours".into(),
                ),
            ],
            multi_select: false,
        }],
    }];

    let mut homelab = thread("s1", "homelab", "Homelab", 22, codex);
    homelab.summary.settled = true;
    let mut ssh = thread("s2", "homelab", "SSH", 48, claude);
    ssh.summary.settled = true;

    (
        vec![
            project("t1code", "t1code"),
            project("eshos", "eshos"),
            project("homelab", "esh homelab"),
        ],
        vec![main, approval, question, homelab, ssh],
    )
}

fn providers() -> Vec<Provider> {
    let named = |name: &str, description: &str| Named {
        name: name.into(),
        description: description.into(),
    };
    let effort = ModelOption {
        id: "effort".into(),
        label: "Effort".into(),
        choices: ["low", "medium", "high", "xhigh"]
            .iter()
            .map(|e| (serde_json::json!(e), e.to_string(), *e == "medium"))
            .collect(),
    };
    let provider = |id: &str, driver: &str, name: &str, models: &[(&str, &str)]| Provider {
        instance_id: id.into(),
        driver: driver.into(),
        name: name.into(),
        status: "ready".into(),
        version: "demo".into(),
        models: models
            .iter()
            .map(|(slug, name)| Model {
                slug: slug.to_string(),
                name: name.to_string(),
                options: vec![effort.clone()],
            })
            .collect(),
        skills: vec![
            named("code-review", "Review the current diff"),
            named("deep-research", "Research a topic"),
        ],
        slash_commands: vec![
            named("compact", "Summarize the conversation"),
            named("init", "Write AGENTS.md"),
        ],
    };
    vec![
        provider(
            "claude",
            "claudeAgent",
            "Claude",
            &[("sonnet", "Sonnet 5.5"), ("opus", "Opus 5.5")],
        ),
        provider(
            "codex",
            "codex",
            "Codex",
            &[("sol", "6.2 Sol"), ("astra", "6.2 Astra")],
        ),
    ]
}

impl Demo {
    fn new(events: Sender<Event>) -> Self {
        let (projects, threads) = seed();
        Self {
            events,
            projects,
            threads,
            stash: vec![
                StashEntry {
                    id: "st1".into(),
                    created_at: now_ms() - 2 * HOUR,
                    draft: Draft {
                        text: "Also add vim keys to the sidebar".into(),
                        ..Default::default()
                    },
                },
                StashEntry {
                    id: "st2".into(),
                    created_at: now_ms() - 20 * HOUR,
                    draft: Draft {
                        text: "Write the README".into(),
                        ..Default::default()
                    },
                },
            ],
            selected: None,
            streams: Vec::new(),
            settings: serde_json::json!({
                "enableAssistantStreaming": true,
                "automaticGitFetch": false,
                "confirmThreadDelete": true,
                "favorites": [
                    {"provider": "claude", "model": "sonnet"},
                    {"provider": "claude", "model": "opus"},
                    {"provider": "codex", "model": "sol"},
                ],
            }),
            next: 0,
        }
    }

    fn emit(&self, event: Event) {
        // A closed receiver means the UI is exiting.
        let _ = self.events.send(event);
    }

    fn id(&mut self) -> String {
        self.next += 1;
        format!("demo-{}", self.next)
    }

    fn hello(&mut self) {
        self.emit(Event::Connection {
            connected: true,
            detail: "demo".into(),
        });
        self.emit(Event::Server {
            label: "ESH".into(),
            version: "demo".into(),
            environment_id: "demo".into(),
        });
        self.emit(Event::Projects(self.projects.clone()));
        self.emit(Event::Providers(providers()));
        self.emit(Event::Stash(self.stash.clone()));
        self.sidebar();
        self.emit(Event::Notice {
            error: false,
            message: "Demo mode: sample data only, nothing touches your real threads.".into(),
        });
    }

    fn sidebar(&self) {
        let mut sidebar = Sidebar::default();
        for t in self
            .threads
            .iter()
            .map(|t| &t.summary)
            .filter(|t| !t.archived)
        {
            let list = if t.snoozed_until.is_some() {
                &mut sidebar.snoozed
            } else if t.settled {
                &mut sidebar.settled
            } else if t.pinned {
                &mut sidebar.pinned
            } else {
                &mut sidebar.active
            };
            list.push(t.clone());
        }
        self.emit(Event::Sidebar(sidebar));
    }

    fn view(&self) {
        let Some(t) = self
            .selected
            .as_ref()
            .and_then(|id| self.threads.iter().find(|t| &t.summary.id == id))
        else {
            return;
        };
        self.emit(Event::Thread(Box::new(ThreadView {
            thread_id: t.summary.id.clone(),
            summary: t.summary.clone(),
            items: t.items.clone(),
            queued: t.queued.clone(),
            approvals: t.approvals.clone(),
            questions: t.questions.clone(),
            usage: Some(ContextUsage {
                used_tokens: t.tokens,
                max_tokens: Some(1_000_000),
            }),
            subagents: Vec::new(),
            checkpoints: vec![Checkpoint {
                checkpoint_id: "c1".into(),
                scope_id: "s".into(),
                turn: 1,
                files: 1,
            }],
            ..Default::default()
        })));
    }

    fn changed(&self) {
        self.sidebar();
        self.view();
    }

    fn thread(&mut self, id: &str) -> Option<&mut Thread> {
        self.threads.iter_mut().find(|t| t.summary.id == id)
    }

    fn start_reply(&mut self, thread_id: &str, prompt: &str) {
        let item_id = self.id();
        let reply = format!(
            "This is a **demo reply** to: _{}_\n\nNo agent is running. Try these:\n\n\
             - right-click a thread in the sidebar\n- drag across this text to cite it\n\
             - press `ctrl+s` to stash a prompt\n- press `ctrl+k` for every command",
            prompt.replace(['\n', '_'], " ")
        );
        let Some(t) = self.thread(thread_id) else {
            return;
        };
        t.summary.status = ThreadStatus::Working;
        t.summary.activity_at = now_ms();
        let mut item = assistant(&item_id, "");
        item.status = ItemStatus::Running;
        t.items.push(item);
        self.streams.push(Stream {
            thread: thread_id.into(),
            item: item_id,
            words: reply.split_inclusive(' ').map(str::to_string).collect(),
            sent: 0,
        });
    }

    fn tick(&mut self) {
        let mut streams = std::mem::take(&mut self.streams);
        let mut visible = false;
        let mut finished = Vec::new();
        for s in &mut streams {
            s.sent = (s.sent + 1).min(s.words.len());
            let done = s.sent == s.words.len();
            let text = s.words[..s.sent].concat();
            if let Some(t) = self.threads.iter_mut().find(|t| t.summary.id == s.thread)
                && let Some(item) = t.items.iter_mut().find(|i| i.id == s.item)
            {
                item.kind = ItemKind::Assistant {
                    text,
                    streaming: !done,
                };
                if done {
                    item.status = ItemStatus::Done;
                    item.response = Some(response_meta(&item.id));
                    finished.push(s.thread.clone());
                }
            }
            visible |= self.selected.as_ref() == Some(&s.thread);
        }
        streams.retain(|s| s.sent < s.words.len());
        self.streams = streams;
        for id in &finished {
            let selected = self.selected.as_ref() == Some(id);
            let mut next = None;
            if let Some(t) = self.thread(id) {
                t.summary.status = ThreadStatus::Idle;
                t.summary.has_completed_run = true;
                t.summary.unread = !selected;
                t.tokens += 3_000;
                if !t.queued.is_empty() {
                    next = Some(t.queued.remove(0).text);
                }
            }
            if let Some(text) = next {
                let item_id = self.id();
                if let Some(t) = self.thread(id) {
                    t.items.push(user(&item_id, &text));
                }
                self.start_reply(id, &text);
            }
        }
        if !finished.is_empty() {
            self.sidebar();
        }
        if visible {
            self.view();
        }
    }

    fn send(&mut self, thread_id: &str, draft: Draft, mode: SendMode) {
        let id = self.id();
        let working = self.streams.iter().any(|s| s.thread == thread_id);
        let Some(t) = self.thread(thread_id) else {
            return;
        };
        if working && mode != SendMode::Steer {
            t.queued.push(QueuedMessage {
                run_id: id,
                text: draft.text,
            });
            return;
        }
        let mut segments: Vec<Segment> = draft
            .citations
            .into_iter()
            .map(|c| Segment::Citation {
                quote: c.quote,
                comment: c.comment,
            })
            .collect();
        segments.extend(
            draft
                .responses
                .iter()
                .map(|_| Segment::Chip("↩ Reply".into())),
        );
        segments.push(Segment::Text(draft.text.clone()));
        let attachments = draft.attachments.into_iter().map(|a| a.name).collect();
        t.items.push(item(
            &id,
            ItemKind::User {
                segments,
                attachments,
            },
        ));
        t.summary.settled = false;
        if t.summary.title == "New thread" {
            t.summary.title = draft.text.chars().take(40).collect();
        }
        if !working {
            self.start_reply(thread_id, &draft.text);
        }
    }

    fn action(&mut self, thread_id: &str, action: ThreadAction) {
        if matches!(action, ThreadAction::Delete) {
            self.threads.retain(|t| t.summary.id != thread_id);
            self.streams.retain(|s| s.thread != thread_id);
            return;
        }
        if matches!(action, ThreadAction::Interrupt | ThreadAction::StopSession) {
            self.streams.retain(|s| s.thread != thread_id);
        }
        let promoted = match &action {
            ThreadAction::PromoteQueued { run_id } => self.thread(thread_id).and_then(|t| {
                let at = t.queued.iter().position(|q| &q.run_id == run_id)?;
                Some(t.queued.remove(at).text)
            }),
            _ => None,
        };
        if let Some(text) = promoted {
            let draft = Draft {
                text,
                ..Default::default()
            };
            return self.send(thread_id, draft, SendMode::Steer);
        }
        let id = self.id();
        let Some(t) = self.thread(thread_id) else {
            return;
        };
        let s = &mut t.summary;
        match action {
            ThreadAction::Rename(title) => s.title = title,
            ThreadAction::RegenerateTitle => s.title = format!("{} (regenerated)", s.title),
            ThreadAction::Pin => s.pinned = true,
            ThreadAction::Unpin => s.pinned = false,
            ThreadAction::Settle => {
                s.settled = true;
                s.pinned = false;
            }
            ThreadAction::Unsettle => s.settled = false,
            ThreadAction::Snooze { until } => s.snoozed_until = Some(until),
            ThreadAction::Unsnooze => s.snoozed_until = None,
            ThreadAction::Archive => s.archived = true,
            ThreadAction::Unarchive => s.archived = false,
            ThreadAction::MarkRead => s.unread = false,
            ThreadAction::MarkUnread => s.unread = true,
            ThreadAction::AutoSettle(on) => s.auto_settle = on,
            ThreadAction::Interrupt | ThreadAction::StopSession => s.status = ThreadStatus::Idle,
            ThreadAction::Compact => {
                t.tokens = 12_000;
                t.items.push(item(&id, ItemKind::Divider));
            }
            ThreadAction::CancelQueued { run_id } => t.queued.retain(|q| q.run_id != run_id),
            ThreadAction::EditQueued { run_id, text } => {
                if let Some(q) = t.queued.iter_mut().find(|q| q.run_id == run_id) {
                    q.text = text;
                }
            }
            ThreadAction::SetModel(model) => s.model = model,
            ThreadAction::SetRuntimeMode(mode) => s.runtime_mode = mode,
            ThreadAction::SetPlanMode(on) => s.plan_mode = on,
            ThreadAction::Respond { decision, .. } => {
                t.approvals.clear();
                s.status = ThreadStatus::Idle;
                let message = format!("Approval answered: {decision:?}");
                t.items.push(item(&id, ItemKind::Notice { message }));
            }
            ThreadAction::Answer { answers, .. } => {
                t.questions.clear();
                s.status = ThreadStatus::Idle;
                let message = format!(
                    "You answered: {}",
                    answers
                        .into_iter()
                        .flat_map(|a| a.1)
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                t.items.push(item(&id, ItemKind::Notice { message }));
            }
            ThreadAction::DismissQuestions { .. } => t.questions.clear(),
            ThreadAction::Revert { .. } => t.items.truncate(2),
            ThreadAction::Delete
            | ThreadAction::ResumeQueue
            | ThreadAction::PromoteQueued { .. } => {}
        }
    }

    fn query(&self, query: Query) -> Reply {
        let matches = |wanted: &dyn Fn(&ThreadSummary) -> bool| {
            Reply::Threads(
                self.threads
                    .iter()
                    .filter(|t| wanted(&t.summary))
                    .map(|t| SearchHit {
                        thread_id: t.summary.id.clone(),
                        title: t.summary.title.clone(),
                        snippet: "demo match".into(),
                    })
                    .collect(),
            )
        };
        match query {
            Query::Diff { .. } => Reply::Diff(DIFF.into()),
            Query::SearchThreads { text } => {
                let text = text.to_lowercase();
                matches(&|t| t.title.to_lowercase().contains(&text))
            }
            Query::ArchivedThreads => matches(&|t| t.archived),
            Query::SearchFiles { text, .. } => Reply::Files(
                [
                    "src/main.rs",
                    "src/view.rs",
                    "src/theme.rs",
                    "README.md",
                    "Cargo.toml",
                ]
                .into_iter()
                .filter(|f| f.to_lowercase().contains(&text.to_lowercase()))
                .map(str::to_string)
                .collect(),
            ),
            Query::Branches { .. } => Reply::Branches(vec![
                ("main".into(), true),
                ("feature/themes".into(), false),
            ]),
            Query::GitStatus { .. } => Reply::Text("On branch main\n 1 file changed".into()),
            Query::PullRequests => Reply::PullRequests(vec![PullRequest {
                project_id: "t1code".into(),
                repository: "demo/t1code".into(),
                host: None,
                number: 7,
                title: "Add right-click menus".into(),
            }]),
            Query::PullRequest { number, .. } => Reply::Text(format!(
                "#{number} Add right-click menus\n\nDemo pull request."
            )),
            Query::Usage => Reply::Usage(
                [
                    ("Claude", "5 hour limit", 38.0, 2),
                    ("Claude", "Weekly", 64.0, 70),
                    ("Codex", "Weekly", 91.0, 30),
                ]
                .into_iter()
                .map(|(provider, label, percent, hours)| UsageWindow {
                    provider: provider.into(),
                    label: label.into(),
                    used_percent: Some(percent),
                    resets_at: Some(now_ms() + hours * HOUR),
                    detail: String::new(),
                })
                .collect(),
            ),
            Query::UsageSummary { days } => Reply::UsageSummary(Box::new(usage_history(days))),
            Query::Settings => Reply::Settings(self.settings.clone()),
            Query::ProviderCatalog { .. } => Reply::Catalog {
                skills: [
                    ("review", "Review the current changes"),
                    ("deep-research", "Research a topic across sources"),
                    ("pdf", "Read and write PDF files"),
                ]
                .map(|(name, description)| Named {
                    name: name.into(),
                    description: description.into(),
                })
                .into(),
                slash_commands: vec![Named {
                    name: "compact".into(),
                    description: "Summarize the conversation".into(),
                }],
            },
            _ => Reply::Text("Demo mode: nothing was run.".into()),
        }
    }

    /// Returns false once the UI has gone away.
    fn command(&mut self, command: Command) {
        match command {
            Command::SelectThread(id) => {
                self.selected = id;
                self.view();
            }
            Command::LoadEarlier | Command::Reconnect => {}
            Command::Terminal {
                thread_id,
                terminal_id,
                action,
            } => {
                use e3_core::{TerminalAction, TerminalUpdate};
                let update = match action {
                    TerminalAction::Open { cols, rows }
                    | TerminalAction::OpenDraft { cols, rows, .. } => {
                        TerminalUpdate::Snapshot(e3_core::TerminalSnapshot {
                            history: "\x1b[32mdemo\x1b[0m \x1b[34m~/code/t1code\x1b[0m $ ".into(),
                            status: e3_core::TerminalStatus::Running,
                            exit_code: None,
                            exit_signal: None,
                            error: None,
                            cols: Some(cols),
                            rows: Some(rows),
                        })
                    }
                    TerminalAction::Write(data) if data == "\x04" => TerminalUpdate::Exited {
                        code: Some(0),
                        signal: None,
                    },
                    TerminalAction::Write(data) => {
                        TerminalUpdate::Output(data.replace('\r', "\r\n$ "))
                    }
                    TerminalAction::Close => TerminalUpdate::Closed,
                    _ => return,
                };
                self.emit(Event::Terminal {
                    thread_id,
                    terminal_id,
                    update,
                });
            }
            Command::CreateThread { new, first } => {
                let id = new.id.unwrap_or_else(|| self.id());
                self.threads.insert(
                    0,
                    Thread {
                        summary: ThreadSummary {
                            id: id.clone(),
                            project_id: new.project_id,
                            title: "New thread".into(),
                            activity_at: now_ms(),
                            model: new.model,
                            runtime_mode: new.runtime_mode,
                            plan_mode: new.plan_mode,
                            auto_settle: true,
                            ..Default::default()
                        },
                        items: Vec::new(),
                        queued: Vec::new(),
                        approvals: Vec::new(),
                        questions: Vec::new(),
                        tokens: 1_000,
                    },
                );
                self.selected = Some(id.clone());
                self.emit(Event::ThreadCreated {
                    thread_id: id.clone(),
                });
                if let Some(draft) = first {
                    self.send(&id, draft, SendMode::Auto);
                }
                self.changed();
            }
            Command::Fork { thread_id, point } => {
                let id = self.id();
                let Some(source) = self.thread(&thread_id) else {
                    return;
                };
                let mut summary = source.summary.clone();
                summary.id = id.clone();
                summary.title = format!("{} fork", summary.title);
                summary.activity_at = now_ms();
                summary.settled = false;
                let end = source.items.iter().position(|i| i.id == point.run_id);
                let items = source.items[..end.map_or(0, |i| i + 1)].to_vec();
                self.threads.insert(
                    0,
                    Thread {
                        summary,
                        items,
                        queued: Vec::new(),
                        approvals: Vec::new(),
                        questions: Vec::new(),
                        tokens: 1_000,
                    },
                );
                self.selected = Some(id.clone());
                self.emit(Event::ThreadCreated { thread_id: id });
                self.changed();
            }
            Command::Send {
                thread_id,
                draft,
                mode,
            } => {
                self.send(&thread_id, draft, mode);
                self.changed();
            }
            Command::Thread { thread_id, action } => {
                self.action(&thread_id, action);
                self.changed();
            }
            Command::AddProject { path } => {
                let id = self.id();
                let title = path
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or("project");
                let project = Project {
                    id,
                    title: title.into(),
                    root: path.clone(),
                    default_model: None,
                };
                self.projects.push(project);
                self.emit(Event::Projects(self.projects.clone()));
            }
            Command::RenameProject { project_id, title } => {
                if let Some(p) = self.projects.iter_mut().find(|p| p.id == project_id) {
                    p.title = title;
                }
                self.emit(Event::Projects(self.projects.clone()));
            }
            Command::RemoveProject { project_id } => {
                self.projects.retain(|p| p.id != project_id);
                self.threads.retain(|t| t.summary.project_id != project_id);
                self.emit(Event::Projects(self.projects.clone()));
                self.changed();
            }
            Command::Upload { req, path } => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let result = Ok(Reply::Uploaded(Attachment {
                    name,
                    wire: serde_json::Value::Null,
                }));
                self.emit(Event::Reply { req, result });
            }
            Command::StashPush(draft) => {
                let id = self.id();
                self.stash.insert(
                    0,
                    StashEntry {
                        id,
                        created_at: now_ms(),
                        draft,
                    },
                );
                self.emit(Event::Stash(self.stash.clone()));
            }
            Command::StashRemove(id) => {
                self.stash.retain(|e| e.id != id);
                self.emit(Event::Stash(self.stash.clone()));
            }
            Command::Query { req, query } => {
                if let Query::UpdateSettings(patch) = &query
                    && let (Some(settings), Some(patch)) =
                        (self.settings.as_object_mut(), patch.as_object())
                {
                    settings.extend(patch.clone());
                    return self.emit(Event::Reply {
                        req,
                        result: Ok(Reply::Done),
                    });
                }
                let result = Ok(self.query(query));
                self.emit(Event::Reply { req, result });
            }
        }
    }

    fn run(mut self, commands: Receiver<Command>) {
        let step = Duration::from_millis(60);
        let mut last = Instant::now();
        loop {
            match commands.recv_timeout(step) {
                Ok(command) => self.command(command),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if !self.streams.is_empty() && last.elapsed() >= step {
                self.tick();
                last = Instant::now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settling_and_sending_update_the_sample_state() {
        let (sender, receiver) = channel();
        let mut demo = Demo::new(sender);
        demo.command(Command::SelectThread(Some("t1".into())));
        demo.command(Command::Thread {
            thread_id: "t1".into(),
            action: ThreadAction::Settle,
        });
        let settled = receiver.try_iter().filter_map(|e| match e {
            Event::Sidebar(s) => Some(s.settled.iter().any(|t| t.id == "t1")),
            _ => None,
        });
        assert_eq!(settled.last(), Some(true));
        let draft = Draft {
            text: "hi".into(),
            ..Default::default()
        };
        demo.command(Command::Send {
            thread_id: "t1".into(),
            draft,
            mode: SendMode::Auto,
        });
        while !demo.streams.is_empty() {
            demo.tick();
        }
        let last = demo.thread("t1").unwrap().items.last().unwrap().clone();
        assert!(matches!(
            last.kind,
            ItemKind::Assistant {
                streaming: false,
                ..
            }
        ));
    }
}
