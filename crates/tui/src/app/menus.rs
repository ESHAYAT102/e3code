//! Menu contents and the action dispatcher.
use super::*;
use ratatui::layout::Position;

impl App {
    pub fn thread_menu(&self, id: &str) -> Vec<MenuItem> {
        let Some(t) = self.summary(id).cloned() else {
            return Vec::new();
        };
        let act = |a: ThreadAction| Act::Thread(t.id.clone(), a);
        let running = matches!(t.status, ThreadStatus::Working | ThreadStatus::Queued);
        let hour = 3_600_000;
        let mut items = Vec::new();
        items.push(if t.pinned {
            item("Unpin thread", act(ThreadAction::Unpin))
        } else {
            item("Pin thread", act(ThreadAction::Pin))
        });
        items.push(if t.settled {
            item("Un-settle thread", act(ThreadAction::Unsettle)).detail("ctrl+shift+s")
        } else {
            item("Settle thread", act(ThreadAction::Settle)).detail("ctrl+shift+s")
        });
        items.push(if t.snoozed_until.is_some() {
            item("Wake thread", act(ThreadAction::Unsnooze))
        } else {
            let mut presets: Vec<MenuItem> = [
                ("1 hour", 1),
                ("4 hours", 4),
                ("24 hours", 24),
                ("1 week", 168),
            ]
            .into_iter()
            .map(|(label, hours)| {
                let until = now_ms() + hours * hour;
                item(label, act(ThreadAction::Snooze { until }))
            })
            .collect();
            presets.push(item("Custom…", Act::SnoozeCustom(t.id.clone())).separated());
            MenuItem::submenu("Snooze", presets)
        });
        items.push(item("Rename thread", Act::RenameThread(t.id.clone())).separated());
        items.push(item("Regenerate title", act(ThreadAction::RegenerateTitle)));
        if t.has_completed_run && !running {
            items.push(item("Mark unread", act(ThreadAction::MarkUnread)));
        }
        items.push(MenuItem::submenu(
            "Auto-settle behavior",
            vec![
                item("Follow settings", act(ThreadAction::AutoSettle(true))).checked(t.auto_settle),
                item("Never", act(ThreadAction::AutoSettle(false))).checked(!t.auto_settle),
            ],
        ));
        let root = t
            .worktree_path
            .clone()
            .or_else(|| self.project(&t.project_id).map(|p| p.root.clone()))
            .unwrap_or_default();
        let mut copy = vec![item("Path", Act::Copy(root))];
        if let Some(branch) = &t.branch {
            copy.push(item("Branch", Act::Copy(branch.clone())));
        }
        if let Some(view) = self.view.as_ref().filter(|v| v.thread_id == t.id) {
            copy.push(item(
                "Thread",
                Act::Copy(crate::view::plain_transcript(view)),
            ));
        }
        copy.push(item("Thread ID", Act::Copy(t.id.clone())));
        items.push(MenuItem::submenu("Copy", copy).separated());
        items.push(item(
            "Rename project",
            Act::RenameProject(t.project_id.clone()),
        ));
        items.push(if t.archived {
            item("Unarchive thread", act(ThreadAction::Unarchive)).separated()
        } else {
            item("Archive thread", act(ThreadAction::Archive))
                .disabled(running)
                .separated()
        });
        items.push(item("Delete", Act::ConfirmDelete(t.id.clone())).destructive());
        items
    }

    pub(super) fn context_menu(&self, context: &Context) -> Vec<MenuItem> {
        match context {
            Context::Thread(id) => self.thread_menu(id),
            Context::Project(id) => {
                let root = self.project(id).map(|p| p.root.clone()).unwrap_or_default();
                vec![
                    item("New thread here", Act::NewThreadIn(id.clone())),
                    item("Rename project", Act::RenameProject(id.clone())),
                    item("Copy path", Act::Copy(root)),
                    item("Remove project", Act::ConfirmRemoveProject(id.clone()))
                        .destructive()
                        .separated(),
                ]
            }
            Context::Transcript { item: index } => {
                let citable = self.citation(*index).is_some();
                let selected = self.selection.is_some_and(|s| !s.is_empty());
                let cite = if selected {
                    "Cite selection"
                } else {
                    "Cite message"
                };
                let mut items = vec![
                    item(cite, Act::Cite { comment: false }).disabled(!citable),
                    item("Cite with comment…", Act::Cite { comment: true }).disabled(!citable),
                ];
                if selected {
                    items.push(item("Copy selection", Act::CopySelection));
                }
                if let Some(source) = index.and_then(|i| self.view()?.items.get(i)) {
                    let text = crate::view::plain_item(source);
                    items.push(item("Copy message", Act::Copy(text)).separated());
                    if let Some(response) = index.and_then(|i| self.response_ending(i)) {
                        let id = response.id.clone();
                        let can_fork = response.response.as_ref().is_some_and(|r| r.fork.is_some());
                        if can_fork {
                            let act = Act::ForkResponse(id.clone());
                            items.push(item("Fork from this response", act));
                        }
                        items.push(item("Reply to this response", Act::ReplyResponse(id)));
                    }
                    items.push(item(
                        "Expand / collapse",
                        Act::ToggleExpand(source.id.clone()),
                    ));
                }
                items.push(item("Revert to checkpoint…", Act::RevertMenu).separated());
                items.push(item("View changes", Act::Diff));
                items
            }
            Context::Composer => {
                let plan = if self.plan_mode() {
                    "Switch to build mode"
                } else {
                    "Switch to plan mode"
                };
                vec![
                    item("Stash prompt", Act::StashDraft)
                        .detail("ctrl+s")
                        .disabled(!self.has_draft()),
                    item("Restore from stash…", Act::StashMenu).disabled(self.stash.is_empty()),
                    item("Attach file…", Act::Attach),
                    item("Queue message", Act::Send(SendMode::Queue))
                        .separated()
                        .disabled(!self.has_draft()),
                    item("Steer running turn", Act::Send(SendMode::Steer))
                        .detail("ctrl+enter")
                        .disabled(!self.has_draft() || !self.busy()),
                    item(plan, Act::TogglePlan).detail("shift+tab"),
                ]
            }
        }
    }

    fn palette(&mut self) {
        let mut items = vec![
            item("New thread", Act::NewThread).detail("ctrl+n"),
            item("Switch thread", Act::Switcher).detail("ctrl+p"),
            item("Search all messages", Act::Search).detail("ctrl+f"),
            item("Archived threads", Act::Archived),
            item("Add project", Act::AddProject),
            item("Machines (environments)", Act::Environments),
        ];
        if let Some(id) = self.current().map(|t| t.id.clone()) {
            let act = |a| Act::Thread(id.clone(), a);
            // Flat entries so that typing "pin" or "settle" finds them.
            for mut entry in self.thread_menu(&id) {
                entry.label = format!("Thread: {}", entry.label);
                entry.separator = false;
                items.push(entry);
            }
            items.push(item("Interrupt agent", act(ThreadAction::Interrupt)).detail("esc"));
            items.push(item("Stop agent session", act(ThreadAction::StopSession)));
            items.push(item("Compact context", act(ThreadAction::Compact)));
            items.push(item("Resume queue", act(ThreadAction::ResumeQueue)));
        }
        items.extend([
            item("Model", Act::ModelMenu).detail("ctrl+o"),
            item("Model options (effort, speed)", Act::EffortMenu).detail("ctrl+e"),
            item("Access mode", Act::AccessMenu),
            item("Toggle plan mode", Act::TogglePlan).detail("shift+tab"),
            item("Attach file", Act::Attach),
            item("Stash prompt", Act::StashDraft).detail("ctrl+s"),
            item("Prompt stash", Act::StashMenu),
            item("View changes", Act::Diff).detail("ctrl+d"),
            item("Revert to checkpoint", Act::RevertMenu),
            item("Toggle terminal", Act::ToggleTerminal).detail("ctrl+`"),
            item("Open local shell", Act::Shell).detail("ctrl+t"),
            item("Toggle file sidebar", Act::ToggleFiles).detail("F7"),
            item("Git: status", Act::GitStatus),
            item("Git: pull", Act::GitPull),
            item("Git: branches", Act::BranchMenu),
        ]);
        if self.pending.is_some() {
            items.push(item("New thread checkout", Act::CheckoutMenu));
        }
        for action in [
            "commit",
            "push",
            "commit_push",
            "create_pr",
            "commit_push_pr",
        ] {
            let label = format!("Git: {}", action.replace('_', " + "));
            items.push(item(label, Act::ConfirmGit(action.into())));
        }
        items.extend([
            item("Pull requests", Act::PullRequests),
            item("Usage", Act::Usage),
            item("Settings", Act::Settings),
            item("Theme", Act::ThemeMenu),
            item(
                if self.narrow {
                    "Threads / chat"
                } else {
                    "Toggle sidebar"
                },
                Act::ToggleSidebar,
            )
            .detail("ctrl+q"),
            item("Toggle reasoning", Act::ToggleReasoning).detail("ctrl+r"),
            item("Reconnect", Act::Reconnect),
            item("Quit", Act::Quit).detail("ctrl+c ctrl+c"),
        ]);
        self.pick("Commands", items);
    }

    fn set_model(&mut self, model: ModelSelection) {
        match (&mut self.pending, self.selected.clone()) {
            (Some(p), _) => p.model = model,
            (None, Some(id)) => self.thread_action(id, ThreadAction::SetModel(model)),
            _ => {}
        }
    }

    pub fn run(&mut self, act: Act) {
        let at = self.mouse;
        match act {
            Act::ToggleFiles => self.toggle_files(),
            Act::OpenLocalLink(destination) => self.open_local_link(&destination),
            Act::OpenWebLink(destination) => {
                if let Some(url) = crate::markdown::web_url(&destination)
                    && let Err(error) = open::that_detached(url.as_str())
                {
                    self.notify(format!("Could not open the browser: {error}"), true);
                }
            }
            Act::Nothing => {}
            Act::Quit => self.quit = true,
            Act::ToggleTerminal => self.toggle_terminal(),
            Act::NewTerminal => self.new_terminal(),
            Act::ChooseTerminal(id) => self.choose_terminal(id),
            Act::CloseTerminal(id) => self.close_terminal(id),
            Act::Select(id) => {
                self.select(id);
                self.show_chat();
            }
            Act::NewThread => {
                self.new_thread(None);
                self.show_chat();
            }
            Act::NewThreadIn(project) => {
                self.new_thread(Some(project));
                self.show_chat();
            }
            Act::PickProject => {
                let mut items: Vec<MenuItem> = self
                    .projects
                    .iter()
                    .map(|p| {
                        let detail = match self.remote_label(&p.id) {
                            Some(host) => format!("{host} · {}", sanitize(&p.root)),
                            None => sanitize(&p.root),
                        };
                        item(sanitize(&p.title), Act::NewThreadIn(p.id.clone())).detail(detail)
                    })
                    .collect();
                items.push(item("+ Add project…", Act::AddProject));
                items.push(item("+ Add a machine…", Act::Environments));
                self.pick("New thread in", items);
            }
            // From settings this stays the wide layout's preference in a narrow window too.
            Act::ToggleSidebar if self.narrow && self.overlays.is_empty() => {
                if self.listing {
                    self.show_chat();
                } else {
                    self.show_list();
                }
            }
            Act::ToggleSidebar => {
                self.config.sidebar = !self.config.sidebar;
                self.sidebar_focus = false;
                self.save_config();
            }
            Act::ToggleSettled => {
                self.config.settled_open = !self.config.settled_open;
                self.save_config();
            }
            Act::ToggleSnoozed => self.snoozed_open = !self.snoozed_open,
            Act::ToggleReasoning => {
                self.config.reasoning = !self.config.reasoning;
                self.save_config();
            }
            Act::Search => self.open_search(),
            Act::Palette => self.palette(),
            Act::Switcher => {
                let current = self.current();
                let item_for = |t: &ThreadSummary| {
                    let project = self.project(&t.project_id).map_or("", |p| &p.title);
                    item(one_line(&t.title, 60), Act::Select(t.id.clone()))
                        .detail(sanitize(project))
                };
                let mut items: Vec<_> = self.threads().map(item_for).collect();
                let cursor =
                    current.map_or(0, |thread| {
                        items.iter().position(|entry| {
                        matches!(&entry.act, Some(Act::Select(id)) if *id == thread.id)
                    }).unwrap_or_else(|| {
                        // An open archived thread may be absent from the sidebar.
                        items.push(item_for(thread));
                        items.len() - 1
                    })
                    });
                self.pick("Threads", items);
                if let Some(Overlay::Picker {
                    cursor: selected, ..
                }) = self.overlays.last_mut()
                {
                    *selected = cursor;
                }
            }
            Act::Archived => self.query(Request::Archived, Query::ArchivedThreads),
            Act::Diff => {
                if let Some(thread_id) = self.current().map(|t| t.id.clone()) {
                    self.query(Request::Diff, Query::Diff { thread_id });
                }
            }
            Act::Shell if !self.current_environment().is_empty() => {
                self.notify(
                    "That folder is on another machine. Use the terminal pane instead.",
                    true,
                );
            }
            Act::Shell => match self.cwd().map(PathBuf::from) {
                Some(path) if path.is_dir() => self.shell = Some(path),
                Some(_) => self.notify("That folder is on another machine.", true),
                None => self.notify("Select a thread first.", true),
            },
            Act::Settings => {
                self.query(Request::Settings, Query::Settings);
                self.overlays.push(Overlay::Settings {
                    state: Default::default(),
                    rect: Rect::default(),
                });
            }
            Act::Usage => {
                self.overlays.push(Overlay::Usage {
                    state: Default::default(),
                    rect: Rect::default(),
                });
                self.load_usage();
            }
            Act::UsageProvider(provider) => self.set_usage_provider(provider),
            Act::PullRequests => self.query(Request::PullRequests, Query::PullRequests),
            Act::OpenPullRequest(pr) => self.query(
                Request::Text(format!("#{}", pr.number)),
                Query::PullRequest {
                    project_id: pr.project_id,
                    repository: pr.repository,
                    host: pr.host,
                    number: pr.number,
                },
            ),
            Act::Reconnect => self.send(Command::Reconnect),
            Act::ModelMenu => {
                // Rise from the composer's model button, however it was opened.
                let button = self
                    .hits
                    .iter()
                    .find(|h| matches!(h.left, Some(Act::ModelMenu)));
                let at = button.map_or(at, |h| Position::new(h.rect.x, h.rect.y));
                self.open_model_picker(at);
            }
            Act::EffortMenu => {
                let Some(current) = self.selection_model().cloned() else {
                    return;
                };
                let mut items: Vec<MenuItem> = Vec::new();
                for option in self
                    .model(&current)
                    .map(|m| m.options.clone())
                    .unwrap_or_default()
                {
                    let chosen = current
                        .options
                        .iter()
                        .find(|o| o.0 == option.id)
                        .map(|o| o.1.clone());
                    // The option's name heads its group once instead of repeating on every row.
                    items.push(MenuItem {
                        label: sanitize(&option.label),
                        disabled: true,
                        separator: !items.is_empty(),
                        ..Default::default()
                    });
                    for (value, label, default) in &option.choices {
                        let mut next = current.clone();
                        next.options.retain(|o| o.0 != option.id);
                        next.options.push((option.id.clone(), value.clone()));
                        items.push(
                            item(sanitize(label), Act::SetModel(next))
                                .checked(chosen.as_ref().map_or(*default, |c| c == value)),
                        );
                    }
                }
                if items.is_empty() {
                    return self.notify("This model has no options.", false);
                }
                self.menu(at, items);
            }
            Act::AccessMenu => {
                let current = self.runtime();
                let items = [
                    RuntimeMode::ApprovalRequired,
                    RuntimeMode::AutoAcceptEdits,
                    RuntimeMode::Auto,
                    RuntimeMode::FullAccess,
                ]
                .into_iter()
                .map(|m| {
                    item(crate::view::runtime_label(m), Act::SetRuntime(m)).checked(m == current)
                })
                .collect();
                self.menu(at, items);
            }
            Act::BranchMenu => {
                if let Some(cwd) = self.cwd() {
                    self.query(Request::Branches(cwd.clone()), Query::Branches { cwd });
                }
            }
            Act::CheckoutMenu => {
                if let Some(worktree) = self.pending.as_ref().map(|p| p.worktree) {
                    let items = vec![
                        item("Current checkout", Act::SetWorktree(false)).checked(!worktree),
                        item("New worktree", Act::SetWorktree(true)).checked(worktree),
                    ];
                    self.menu(at, items);
                }
            }
            Act::SetModel(model) => self.set_model(model),
            Act::SetRuntime(mode) => match (&mut self.pending, self.selected.clone()) {
                (Some(p), _) => p.runtime = mode,
                (None, Some(id)) => self.thread_action(id, ThreadAction::SetRuntimeMode(mode)),
                _ => {}
            },
            Act::TogglePlan => {
                let plan = !self.plan_mode();
                match (&mut self.pending, self.selected.clone()) {
                    (Some(p), _) => p.plan = plan,
                    (None, Some(id)) => self.thread_action(id, ThreadAction::SetPlanMode(plan)),
                    _ => {}
                }
            }
            Act::SetWorktree(on) => {
                if let Some(p) = &mut self.pending {
                    p.worktree = on;
                }
            }
            Act::SwitchBranch(cwd, name) => self.query(
                Request::Text("Switch branch".into()),
                Query::SwitchBranch { cwd, name },
            ),
            Act::NewBranch(cwd) => self.prompt("New branch name", "", PromptKind::Branch(cwd)),
            Act::Attach => self.open_browser(),
            Act::StashDraft => {
                if self.has_draft() {
                    let draft = self.draft();
                    self.send(Command::StashPush(draft));
                    self.clear_draft();
                    self.notify("Stashed.", false);
                } else if let [only] = self.stash.as_slice() {
                    // Nothing to choose between.
                    self.run(Act::StashRestore(only.id.clone()));
                } else {
                    self.run(Act::StashMenu);
                }
            }
            Act::StashMenu => {
                if self.stash.is_empty() {
                    return self.notify(
                        "The stash is empty. ctrl+s stashes the current prompt.",
                        false,
                    );
                }
                let now = now_ms();
                let items = self
                    .stash
                    .iter()
                    .map(|e| {
                        let extra = e.draft.attachments.len()
                            + e.draft.citations.len()
                            + e.draft.responses.len();
                        let label = if e.draft.text.is_empty() {
                            format!("({extra} attachments or quotes)")
                        } else {
                            one_line(&e.draft.text, 60)
                        };
                        MenuItem::submenu(
                            label,
                            vec![
                                item("Restore", Act::StashRestore(e.id.clone())),
                                item("Delete", Act::StashDelete(e.id.clone())).destructive(),
                            ],
                        )
                        .detail(crate::text::relative_time(e.created_at, now))
                    })
                    .collect();
                self.pick("Prompt stash", items);
            }
            Act::StashRestore(id) => {
                if let Some(entry) = self.stash.iter().find(|e| e.id == id).cloned() {
                    // Whatever is in the composer goes to the stash instead of being lost.
                    if self.has_draft() {
                        let draft = self.draft();
                        self.send(Command::StashPush(draft));
                    }
                    self.editor.load(&entry.draft.text);
                    self.attachments = entry.draft.attachments;
                    self.responses = entry.draft.responses;
                    self.citations = entry.draft.citations;
                    self.send(Command::StashRemove(id));
                }
            }
            Act::StashDelete(id) => self.send(Command::StashRemove(id)),
            Act::Send(mode) => self.submit(mode),
            Act::ResumeLimited => {
                if let Some((thread, resume)) = self.resumable_limit() {
                    self.thread_action(
                        thread.to_owned(),
                        ThreadAction::ResumeLimitedRun {
                            run_id: resume.run_id.clone(),
                            held_queue: resume.held_queue,
                        },
                    );
                }
            }
            Act::Thread(id, action) => self.thread_action(id, action),
            Act::ThreadMenu(id) => {
                let items = self.thread_menu(&id);
                self.menu(at, items);
            }
            Act::ConfirmDelete(id) => self.menu(
                at,
                vec![
                    item("Cancel", Act::Nothing),
                    item("Delete this thread", Act::Thread(id, ThreadAction::Delete)).destructive(),
                ],
            ),
            Act::RenameThread(id) => {
                let title = self
                    .summary(&id)
                    .map(|t| sanitize(&t.title))
                    .unwrap_or_default();
                self.prompt("Rename thread", &title, PromptKind::Rename(id));
            }
            Act::SnoozeCustom(id) => {
                self.prompt("Snooze for how many hours?", "", PromptKind::Snooze(id))
            }
            Act::ProjectMenu => {
                // Opened from the folder button, which anchors it.
                let button = self
                    .hits
                    .iter()
                    .find(|h| matches!(h.left, Some(Act::ProjectMenu)))
                    .map_or(at, |h| Position::new(h.rect.x, h.rect.y));
                self.open_project_menu(button);
            }
            Act::AddProject => self.add_project(),
            Act::Environments => self.environment_list(),
            Act::EnvironmentMenu(key) => self.environment_menu(key),
            Act::AddSsh => self.prompt("SSH destination, e.g. user@host", "", PromptKind::AddSsh),
            Act::AddLink => self.prompt(
                "Pairing link (run `t3 pair` on that machine)",
                "",
                PromptKind::AddLink,
            ),
            Act::RemoveEnvironment(key) => self.remove_environment(key),
            Act::AddProjectOn(key) => self.add_project_on(key),
            Act::Browse { environment, path } => self.browse(environment, path),
            Act::AddProjectAt { environment, path } => self.add_project_at(&environment, path),
            Act::TypeProjectPath(environment) => self.prompt(
                "Project folder (full path on that machine)",
                "",
                PromptKind::ProjectPath(environment),
            ),
            Act::RenameProject(id) => {
                let title = self
                    .project(&id)
                    .map(|p| sanitize(&p.title))
                    .unwrap_or_default();
                self.prompt("Project name", &title, PromptKind::RenameProject(id));
            }
            Act::ConfirmRemoveProject(id) => {
                let title = self
                    .project(&id)
                    .map(|p| one_line(&p.title, 30))
                    .unwrap_or_default();
                let items = vec![
                    item("Cancel", Act::Nothing),
                    item(format!("Remove {title}"), Act::RemoveProject(id)).destructive(),
                ];
                self.menu(at, items);
            }
            // Commits and pushes are visible to others, so they are confirmed first.
            Act::ConfirmGit(action) => {
                let Some(cwd) = self.cwd() else { return };
                let label = format!(
                    "Run {} in {}",
                    action.replace('_', " + "),
                    one_line(&cwd, 30)
                );
                let items = vec![item("Cancel", Act::Nothing), item(label, Act::Git(action))];
                self.menu(at, items);
            }
            Act::RemoveProject(project_id) => self.send(Command::RemoveProject { project_id }),
            Act::QueueMenu(run_id, text) => {
                let Some(id) = self.selected.clone() else {
                    return;
                };
                let promote = ThreadAction::PromoteQueued {
                    run_id: run_id.clone(),
                };
                let cancel = ThreadAction::CancelQueued {
                    run_id: run_id.clone(),
                };
                let items = vec![
                    item("Send now", Act::Thread(id.clone(), promote)),
                    item("Edit…", Act::EditQueued(run_id, text)),
                    item("Remove", Act::Thread(id, cancel)).destructive(),
                ];
                self.menu(at, items);
            }
            Act::EditQueued(run_id, text) => {
                if let Some(id) = self.selected.clone() {
                    self.prompt(
                        "Edit queued message",
                        &text,
                        PromptKind::EditQueued(id, run_id),
                    );
                }
            }
            Act::RevertMenu => {
                let Some(view) = self.view() else { return };
                let id = view.thread_id.clone();
                let items: Vec<MenuItem> = view
                    .checkpoints
                    .iter()
                    .rev()
                    .map(|c| {
                        let action = ThreadAction::Revert {
                            checkpoint_id: c.checkpoint_id.clone(),
                            scope_id: c.scope_id.clone(),
                        };
                        MenuItem::submenu(
                            format!("Turn {} · {} files", c.turn, c.files),
                            vec![
                                item(
                                    "Revert, discarding later work",
                                    Act::Thread(id.clone(), action),
                                )
                                .destructive(),
                            ],
                        )
                    })
                    .collect();
                if items.is_empty() {
                    return self.notify("No checkpoints yet.", false);
                }
                self.pick("Revert conversation and files to", items);
            }
            Act::Git(action) => {
                if let Some(cwd) = self.cwd() {
                    let thread_id = self.current().map(|t| t.id.clone());
                    let title = format!("Git {}", action.replace('_', " + "));
                    self.notify(format!("{title}…"), false);
                    self.query(
                        Request::Text(title),
                        Query::GitAction {
                            cwd,
                            thread_id,
                            action,
                        },
                    );
                }
            }
            Act::GitStatus => {
                if let Some(cwd) = self.cwd() {
                    self.query(Request::Text("Git status".into()), Query::GitStatus { cwd });
                }
            }
            Act::GitPull => {
                if let Some(cwd) = self.cwd() {
                    self.query(Request::Text("Git pull".into()), Query::GitPull { cwd });
                }
            }
            Act::Copy(text) => {
                self.clipboard = Some(text);
                self.notify("Copied.", false);
            }
            Act::RunCode(command) => self.run_in_terminal(command),
            Act::FormFocus(index) => {
                if let Some(form) = &mut self.form {
                    form.focus = index;
                }
            }
            Act::FormPress(press) => self.press(press),
            Act::FormShow => {
                if let Some(form) = &mut self.form {
                    form.hidden = false;
                }
            }
            Act::CopyResponse(id) => {
                if let Some((_, text)) = self.response(&id) {
                    let text = text.to_string();
                    self.run(Act::Copy(text));
                }
            }
            Act::ForkResponse(id) => {
                let point = self
                    .response(&id)
                    .and_then(|(item, _)| item.response.as_ref()?.fork.clone());
                if let (Some(point), Some(thread_id)) = (point, self.selected.clone()) {
                    self.notify("Forking…", false);
                    self.send(Command::Fork { thread_id, point });
                }
            }
            Act::ReplyResponse(id) => {
                let reply = self.response(&id).and_then(|(item, text)| {
                    Some(ResponseRef {
                        thread_id: self.view()?.thread_id.clone(),
                        message_id: item.message_id.clone().unwrap_or_else(|| item.id.clone()),
                        item_id: item.id.clone(),
                        message_text: text.to_string(),
                    })
                });
                if let Some(reply) = reply {
                    self.sidebar_focus = false;
                    if !self.responses.iter().any(|r| r.item_id == reply.item_id) {
                        self.responses.push(reply);
                    }
                }
            }
            Act::RemoveResponse(i) => {
                if i < self.responses.len() {
                    self.responses.remove(i);
                }
            }
            Act::CopySelection => {
                let text = self.selected_text();
                self.selection = None;
                self.run(Act::Copy(text));
            }
            Act::Cite { comment } => {
                let fallback = self
                    .selection
                    .and_then(|s| self.rendered.owners.get(s.anchor.line).copied().flatten());
                let Some(citation) = self.citation(fallback) else {
                    return self.notify("Select text within one agent reply to cite it.", true);
                };
                self.selection = None;
                self.sidebar_focus = false;
                if comment {
                    self.prompt("Comment on this quote", "", PromptKind::Comment(citation));
                } else {
                    self.citations.push(citation);
                }
            }
            Act::RemoveCitation(i) => {
                if i < self.citations.len() {
                    self.citations.remove(i);
                }
            }
            Act::RemoveAttachment(i) => {
                if i < self.attachments.len() {
                    self.attachments.remove(i);
                }
            }
            Act::ToggleExpand(id) => {
                if !self.expanded.remove(&id) {
                    self.expanded.insert(id);
                }
            }
            Act::SetTheme(name) => {
                if let Some(theme) = self.themes.iter().find(|t| t.name == name) {
                    self.theme = theme.clone();
                    self.config.theme = name;
                    self.save_config();
                }
            }
            Act::ThemeMenu => {
                self.themes = theme::load_all(&self.config_dir);
                let items = self
                    .themes
                    .iter()
                    .map(|t| {
                        item(t.name.clone(), Act::SetTheme(t.name.clone()))
                            .checked(t.name == self.theme.name)
                    })
                    .collect();
                self.pick("Theme", items);
            }
            Act::ServerSetting(patch) => {
                if let Some(settings) = self.server_settings.as_mut()
                    && let Some(changes) = patch.as_object()
                {
                    for (key, value) in changes {
                        settings[key] = value.clone();
                    }
                }
                self.query(
                    Request::Text("Setting".into()),
                    Query::UpdateSettings(patch),
                );
            }
            Act::LoadEarlier => self.send(Command::LoadEarlier),
            Act::Complete(index) => {
                if let Some(completion) = self.completion.take()
                    && let Some(entry) = completion.entries.get(index)
                {
                    // Files and skills become tokens, edited as one thing.
                    let token = entry.0.trim_end();
                    if token == "/q" {
                        self.quit = true;
                    } else if token.starts_with(['@', '$']) {
                        self.editor.replace_word("");
                        self.editor.insert_atom(token.to_string());
                        self.editor.insert(" ");
                    } else {
                        self.editor.replace_word(&entry.0);
                    }
                }
            }
            Act::ScrollBottom => self.scroll = 0,
        }
    }
}
