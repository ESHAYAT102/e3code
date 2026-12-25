#![cfg(unix)]

//! Run with `cargo test -p e3-core --test server -- --ignored`.
//! Requires T3 Code, Git, and Python 3. Uses a free loopback port, private temporary state,
//! a disposable Git repository, and an offline Codex fixture.
use e3_core::*;
use serde_json::{Value, json};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, Instant};

struct Server(Child);

impl Server {
    fn start(t3: &std::ffi::OsStr, base: &str, port: u16) -> Self {
        Self(
            Process::new(t3)
                .args([
                    "serve",
                    "--base-dir",
                    base,
                    "--host",
                    "127.0.0.1",
                    "--port",
                    &port.to_string(),
                    "--no-browser",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn receive<T>(client: &Client, expected: &str, mut filter: impl FnMut(Event) -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let event = client
            .events
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|_| panic!("Timed out waiting for {expected}"));
        if let Event::Notice {
            error: true,
            message,
        } = &event
        {
            panic!("Expected {expected}. Client reported {message}");
        }
        if let Some(value) = filter(event) {
            return value;
        }
    }
}

fn submission(client: &Client, wanted: u64) -> Result<(), String> {
    receive(client, "submission result", |event| match event {
        Event::Submission { req, result } if req == wanted => Some(result),
        _ => None,
    })
}

fn query(client: &Client, query: Query) -> Reply {
    client
        .commands
        .send(Command::Query { req: 1, query })
        .unwrap();
    receive(client, "query reply", |event| match event {
        Event::Reply { req: 1, result } => Some(result.expect("query succeeds")),
        _ => None,
    })
}

fn thread(client: &Client, id: &str, action: ThreadAction) {
    client
        .commands
        .send(Command::Thread {
            thread_id: id.into(),
            action,
        })
        .unwrap();
}

fn sidebar(client: &Client, expected: &str, test: impl Fn(&Sidebar) -> bool) {
    receive(client, expected, |event| match event {
        Event::Sidebar(sidebar) if test(&sidebar) => Some(()),
        _ => None,
    })
}

fn view<T>(client: &Client, expected: &str, mut test: impl FnMut(&ThreadView) -> Option<T>) -> T {
    receive(client, expected, |event| match event {
        Event::Thread(view) => test(&view),
        _ => None,
    })
}

fn git(path: &Path, args: &[&str]) {
    let status = Process::new("git")
        .current_dir(path)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "Git fixture setup failed");
}

fn pairing_code(t3: &std::ffi::OsStr, base: &str) -> String {
    let minted = Process::new(t3)
        .args(["auth", "pairing", "create", "--base-dir", base, "--json"])
        .stderr(Stdio::null())
        .output()
        .unwrap();
    assert!(
        minted.status.success(),
        "Could not mint isolated pairing code"
    );
    let pair: Value = serde_json::from_slice(&minted.stdout).expect("pairing JSON");
    ["credential", "token", "pairingToken", "code"]
        .iter()
        .find_map(|field| pair[*field].as_str())
        .expect("isolated pairing code")
        .to_owned()
}

#[test]
#[ignore = "requires the T3 Code CLI, Git, Python 3, and an available loopback port"]
fn isolated_server_round_trip() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let data = tempfile::tempdir().unwrap();
    let credential = tempfile::tempdir().unwrap();
    std::fs::set_permissions(credential.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let t3 = std::env::var_os("E3_TEST_T3").unwrap_or_else(|| "t3".into());
    let base = data.path().to_str().unwrap();
    let mut server = Server::start(&t3, base, port);
    let runtime = data.path().join("userdata/server-runtime.json");
    let until = Instant::now() + Duration::from_secs(30);
    while !runtime.exists() {
        assert!(
            Instant::now() < until && server.0.try_wait().unwrap().is_none(),
            "Isolated server failed to start"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
    let runtime: Value = serde_json::from_slice(&std::fs::read(runtime).unwrap()).unwrap();
    let origin = format!("http://127.0.0.1:{port}");
    assert_eq!(runtime["origin"], origin);
    let options = Options {
        url: Some(origin),
        directory: Some(credential.path().to_path_buf()),
        base_dir: Some(data.path().to_path_buf()),
        ..Options::default()
    };
    match connect(options.clone()) {
        Err(ConnectError::PairingRequired) => {}
        Err(error) => panic!("Expected pairing required, got {error:?}"),
        Ok(_) => panic!("Missing credential was unexpectedly accepted"),
    }
    let local = connect_with_status(
        Options {
            url: None,
            ..options.clone()
        },
        |_| panic!("Local discovery should reuse the running server"),
    )
    .expect("pair automatically with the existing local server");
    receive(&local, "local connection", |event| {
        matches!(
            event,
            Event::Connection {
                connected: true,
                ..
            }
        )
        .then_some(())
    });
    let client = connect(Options {
        pair: Some(pairing_code(&t3, base)),
        ..options.clone()
    })
    .expect("pair isolated server");
    receive(&client, "server info", |event| {
        matches!(event, Event::Server { .. }).then_some(())
    });
    let providers = receive(&client, "providers", |event| match event {
        Event::Providers(providers) if providers.iter().any(|p| !p.models.is_empty()) => {
            Some(providers)
        }
        _ => None,
    });
    let provider = providers
        .iter()
        .find(|p| p.driver == "codex" && !p.models.is_empty())
        .or_else(|| providers.iter().find(|p| !p.models.is_empty()))
        .unwrap();
    let model = ModelSelection {
        instance_id: provider.instance_id.clone(),
        model: provider.models[0].slug.clone(),
        ..ModelSelection::default()
    };
    let file = workspace.path().join("example.txt");
    std::fs::write(&file, "isolated upload fixture\n").unwrap();
    git(workspace.path(), &["init", "-q", "-b", "main"]);
    git(workspace.path(), &["add", "example.txt"]);
    git(
        workspace.path(),
        &[
            "-c",
            "user.name=e3code Test",
            "-c",
            "user.email=e3code@example.invalid",
            "commit",
            "-qm",
            "test fixture",
        ],
    );
    let cwd = workspace.path().to_str().unwrap().to_owned();
    client
        .commands
        .send(Command::AddProject { path: cwd.clone() })
        .unwrap();
    let project_id = receive(&client, "new project", |event| match event {
        Event::Projects(projects) => projects.into_iter().find(|p| p.root == cwd).map(|p| p.id),
        _ => None,
    });
    client
        .commands
        .send(Command::RenameProject {
            project_id: project_id.clone(),
            title: "Isolated project".into(),
        })
        .unwrap();
    receive(&client, "project rename", |event| match event {
        Event::Projects(projects)
            if projects
                .iter()
                .any(|project| project.title == "Isolated project") =>
        {
            Some(())
        }
        _ => None,
    });
    let draft_id = uuid::Uuid::new_v4().to_string();
    terminal(
        &client,
        &draft_id,
        TerminalAction::OpenDraft {
            project_id: project_id.clone(),
            worktree_path: None,
            cols: 80,
            rows: 24,
        },
    );
    running(&client, &draft_id);
    terminal(&client, &draft_id, TerminalAction::Detach);
    client
        .commands
        .send(Command::CreateThread {
            req: None,
            new: NewThread {
                id: Some(draft_id.clone()),
                project_id: project_id.clone(),
                model: model.clone(),
                runtime_mode: RuntimeMode::ApprovalRequired,
                plan_mode: false,
                branch: None,
                new_worktree: false,
            },
            first: None,
        })
        .unwrap();
    let id = receive(&client, "thread creation", |event| match event {
        Event::ThreadCreated { thread_id } => Some(thread_id),
        _ => None,
    });
    assert_eq!(id, draft_id);
    // Trying again with the same id must not create a second thread.
    client
        .commands
        .send(Command::CreateThread {
            req: Some(77),
            new: NewThread {
                id: Some(draft_id.clone()),
                project_id: project_id.clone(),
                model: model.clone(),
                runtime_mode: RuntimeMode::ApprovalRequired,
                plan_mode: false,
                branch: None,
                new_worktree: false,
            },
            first: None,
        })
        .unwrap();
    submission(&client, 77).expect_err("a repeated id is refused");
    sidebar(&local, "same thread through local discovery", |s| {
        s.active.iter().any(|row| row.id == id)
    });
    drop(local);
    receive(&client, "thread projection", |event| match event {
        Event::Thread(view) if view.thread_id == id && !view.loading => {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert_eq!(view.summary.model, model);
            Some(())
        }
        _ => None,
    });
    terminal(&client, &id, TerminalAction::Open { cols: 80, rows: 24 });
    running(&client, &id);
    terminal(&client, &id, TerminalAction::Close);
    terminal_event(&client, &id, "persisted thread terminal close", |update| {
        matches!(update, TerminalUpdate::Closed).then_some(())
    });
    thread(&client, &id, ThreadAction::Rename("Isolated test".into()));
    sidebar(&client, "thread rename", |s| {
        s.active.iter().any(|row| row.title == "Isolated test")
    });
    thread(&client, &id, ThreadAction::Pin);
    sidebar(&client, "pin", |s| s.pinned.iter().any(|row| row.id == id));
    thread(&client, &id, ThreadAction::Unpin);
    sidebar(&client, "unpin", |s| {
        s.active.iter().any(|row| row.id == id)
    });
    thread(
        &client,
        &id,
        ThreadAction::Snooze {
            until: chrono::Utc::now().timestamp_millis() + 60_000,
        },
    );
    sidebar(&client, "snooze", |s| {
        s.snoozed.iter().any(|row| row.id == id)
    });
    thread(&client, &id, ThreadAction::Unsnooze);
    sidebar(&client, "unsnooze", |s| {
        s.active.iter().any(|row| row.id == id)
    });
    thread(&client, &id, ThreadAction::AutoSettle(false));
    sidebar(&client, "auto-settle disabled", |s| {
        s.active.iter().any(|row| row.id == id && !row.auto_settle)
    });
    thread(&client, &id, ThreadAction::Settle);
    sidebar(&client, "settle", |s| {
        s.settled.iter().any(|row| row.id == id)
    });
    thread(&client, &id, ThreadAction::Unsettle);
    sidebar(&client, "unsettle", |s| {
        s.active.iter().any(|row| row.id == id)
    });
    thread(&client, &id, ThreadAction::Archive);
    sidebar(&client, "archive", |s| {
        !s.active.iter().any(|row| row.id == id)
    });
    assert!(
        matches!(query(&client, Query::ArchivedThreads), Reply::Threads(threads) if threads.iter().any(|row| row.thread_id == id))
    );
    thread(&client, &id, ThreadAction::Unarchive);
    sidebar(&client, "unarchive", |s| {
        s.active.iter().any(|row| row.id == id)
    });
    thread(&client, &id, ThreadAction::SetPlanMode(true));
    sidebar(&client, "plan mode", |s| {
        s.active.iter().any(|row| row.id == id && row.plan_mode)
    });
    thread(
        &client,
        &id,
        ThreadAction::SetRuntimeMode(RuntimeMode::FullAccess),
    );
    sidebar(&client, "runtime mode", |s| {
        s.active
            .iter()
            .any(|row| row.id == id && row.runtime_mode == RuntimeMode::FullAccess)
    });

    assert!(
        matches!(query(&client, Query::SearchThreads { text:"Isolated test".into() }), Reply::Threads(threads) if threads.iter().any(|row| row.thread_id == id))
    );
    assert!(
        matches!(query(&client, Query::SearchFiles { cwd:cwd.clone(),text:"example".into() }), Reply::Files(files) if files.iter().any(|file| file.ends_with("example.txt")))
    );
    assert!(
        matches!(query(&client, Query::Branches { cwd:cwd.clone() }), Reply::Branches(branches) if branches.contains(&("main".into(),true)))
    );
    assert!(matches!(
        query(
            &client,
            Query::CreateBranch {
                cwd: cwd.clone(),
                name: "test-branch".into()
            }
        ),
        Reply::Done
    ));
    assert!(
        matches!(query(&client, Query::GitStatus { cwd:cwd.clone() }), Reply::Text(status) if status.starts_with("test-branch"))
    );
    assert!(matches!(
        query(
            &client,
            Query::SwitchBranch {
                cwd: cwd.clone(),
                name: "main".into()
            }
        ),
        Reply::Done
    ));
    assert!(matches!(
        query(&client, Query::PullRequests),
        Reply::PullRequests(_)
    ));
    let settings = query(&client, Query::Settings);
    assert!(matches!(settings, Reply::Settings(_)));
    assert!(
        matches!(query(&client, Query::UpdateSettings(json!({"sidebarAutoSettleAfterDays":7}))), Reply::Settings(settings) if settings["sidebarAutoSettleAfterDays"] == 7)
    );

    client
        .commands
        .send(Command::Upload {
            req: 2,
            path: file.clone(),
        })
        .unwrap();
    let attachment = receive(&client, "file upload", |event| match event {
        Event::Reply { req: 2, result } => match result.expect("upload succeeds") {
            Reply::Uploaded(attachment) => Some(attachment),
            _ => panic!("Expected uploaded attachment"),
        },
        _ => None,
    });
    assert_eq!(attachment.name, "example.txt");
    let fixture = data.path().join("codex-fixture");
    std::fs::write(&fixture, include_str!("fixtures/codex.py")).unwrap();
    std::fs::set_permissions(&fixture, std::fs::Permissions::from_mode(0o700)).unwrap();
    let fixture_home = data.path().join("codex-home");
    std::fs::create_dir(&fixture_home).unwrap();
    let fixture_model = ModelSelection {
        instance_id: "fixture".into(),
        model: "gpt-5.4".into(),
        ..ModelSelection::default()
    };
    query(
        &client,
        Query::UpdateSettings(json!({
            "providerInstances": {"fixture": {"driver":"codex","enabled":true,"usageAccess":"denied",
                "config":{"setupMode":"existing","binaryPath":fixture,"homePath":fixture_home,
                    "customModels":["gpt-5.4"]}}},
            "textGenerationModelSelection":{"instanceId":"fixture","model":"gpt-5.4"}
        })),
    );
    receive(&client, "fixture provider", |event| match event {
        Event::Providers(providers)
            if providers
                .iter()
                .any(|p| p.instance_id == "fixture" && p.status == "ready") =>
        {
            Some(())
        }
        _ => None,
    });
    thread(&client, &id, ThreadAction::SetModel(fixture_model.clone()));
    sidebar(&client, "model selection", |s| {
        s.active
            .iter()
            .any(|row| row.id == id && row.model == fixture_model)
    });
    thread(
        &client,
        &id,
        ThreadAction::SetRuntimeMode(RuntimeMode::ApprovalRequired),
    );
    sidebar(&client, "approval-required mode", |s| {
        s.active
            .iter()
            .any(|row| row.id == id && row.runtime_mode == RuntimeMode::ApprovalRequired)
    });
    client
        .commands
        .send(Command::Send {
            req: None,
            thread_id: id.clone(),
            draft: Draft {
                text: "hold for approval".into(),
                attachments: vec![attachment.clone()],
                ..Draft::default()
            },
            mode: SendMode::Auto,
        })
        .unwrap();
    let approval = view(&client, "pending approval", |view| {
        view.approvals
            .first()
            .map(|approval| approval.request_id.clone())
    });
    client
        .commands
        .send(Command::Upload { req: 3, path: file })
        .unwrap();
    let queued_attachment = receive(&client, "queued file upload", |event| match event {
        Event::Reply { req: 3, result } => match result.expect("upload succeeds") {
            Reply::Uploaded(attachment) => Some(attachment),
            _ => panic!("Expected uploaded attachment"),
        },
        _ => None,
    });
    let name = queued_attachment.name.clone();
    let queued_prefix = format!("queued [{name}](t3-context://v1/file/");
    let edited_prefix = format!("edited [{name}](t3-context://v1/file/");
    client
        .commands
        .send(Command::Send {
            req: None,
            thread_id: id.clone(),
            draft: Draft {
                text: format!("queued [{name}] fixture message"),
                attachments: vec![queued_attachment],
                ..Draft::default()
            },
            mode: SendMode::Queue,
        })
        .unwrap();
    let run = view(&client, "queued message", |view| {
        view.queued
            .first()
            .filter(|queued| {
                queued.text.starts_with(&queued_prefix)
                    && queued.text.ends_with(") fixture message")
            })
            .map(|queued| queued.run_id.clone())
    });
    thread(
        &client,
        &id,
        ThreadAction::EditQueued {
            run_id: run.clone(),
            text: format!("edited [{name}] fixture message"),
        },
    );
    view(&client, "queued edit", |view| {
        view.queued
            .iter()
            .any(|queued| {
                queued.text.starts_with(&edited_prefix)
                    && queued.text.ends_with(") fixture message")
            })
            .then_some(())
    });
    thread(&client, &id, ThreadAction::CancelQueued { run_id: run });
    view(&client, "queued cancellation", |view| {
        view.queued.is_empty().then_some(())
    });
    thread(
        &client,
        &id,
        ThreadAction::Respond {
            request_id: approval,
            decision: Decision::Accept,
        },
    );
    let request_id = view(&client, "pending question", |view| {
        view.questions
            .first()
            .map(|question| question.request_id.clone())
    });
    thread(
        &client,
        &id,
        ThreadAction::Answer {
            request_id,
            answers: vec![("choice".into(), vec!["A".into()])],
        },
    );
    let (citation, fork_point) = view(
        &client,
        "completed assistant response and context usage",
        |view| {
            if view.usage?.used_tokens != 236_000 {
                return None;
            }
            view.items.iter().find_map(|item| match &item.kind {
                ItemKind::Assistant {
                    text,
                    streaming: false,
                } if text == "Isolated response" => {
                    let response = item.response.as_ref()?;
                    assert!(response.completed_at > 0);
                    Some((
                        Citation {
                            thread_id: id.clone(),
                            message_id: item.message_id.clone()?,
                            item_id: item.id.clone(),
                            message_text: text.clone(),
                            quote: "Isolated response".into(),
                            comment: Some("fixture reply".into()),
                        },
                        response.fork.clone().expect("forkable response"),
                    ))
                }
                _ => None,
            })
        },
    );
    let response_ref = ResponseRef {
        thread_id: citation.thread_id.clone(),
        message_id: citation.message_id.clone(),
        item_id: citation.item_id.clone(),
        message_text: citation.message_text.clone(),
    };
    client
        .commands
        .send(Command::Fork {
            thread_id: id.clone(),
            point: fork_point.clone(),
        })
        .unwrap();
    let fork_id = receive(&client, "fork creation", |event| match event {
        Event::ThreadCreated { thread_id } => Some(thread_id),
        _ => None,
    });
    assert_ne!(fork_id, id);
    let inherited = view(&client, "inherited response in selected fork", |view| {
        if view.thread_id != fork_id || view.loading {
            return None;
        }
        assert_eq!(view.summary.title, "Isolated test fork");
        view.items
            .iter()
            .find(|item| item.message_id.as_ref() == Some(&response_ref.message_id))?
            .response
            .as_ref()?
            .fork
            .clone()
    });
    assert_eq!(inherited, fork_point);
    client
        .commands
        .send(Command::SelectThread(Some(id.clone())))
        .unwrap();
    client
        .commands
        .send(Command::Send {
            req: None,
            thread_id: id.clone(),
            draft: Draft {
                text: "Reply to the quote".into(),
                citations: vec![citation],
                responses: vec![response_ref.clone()],
                ..Draft::default()
            },
            mode: SendMode::Auto,
        })
        .unwrap();
    view(&client, "round-tripped reply and citation", |view| {
        view.items
            .iter()
            .any(|item| match &item.kind {
                ItemKind::User { segments, .. } => matches!(
                    segments.as_slice(),
                    [Segment::Citation { quote, comment: None }, Segment::Text(text),
                        Segment::Citation { quote: selection, comment: Some(comment) }]
                        if quote == "Isolated response" && text.starts_with(" Reply to the quote")
                            && selection == "Isolated response" && comment == "fixture reply"
                ),
                _ => false,
            })
            .then_some(())
    });
    thread(&client, &id, ThreadAction::RegenerateTitle);
    sidebar(&client, "title regeneration", |s| {
        s.active
            .iter()
            .any(|row| row.id == id && row.title == "Generated isolated title")
    });
    thread(&client, &id, ThreadAction::Compact);
    view(&client, "native context compaction", |view| {
        view.usage
            .is_some_and(|usage| usage.used_tokens == 2000)
            .then_some(())
    });
    assert!(matches!(
        query(
            &client,
            Query::Diff {
                thread_id: id.clone()
            }
        ),
        Reply::Diff(_)
    ));
    assert!(matches!(
        query(&client, Query::RefreshUsageLimits),
        Reply::LimitsRefreshed
    ));

    git(workspace.path(), &["config", "user.name", "e3code Test"]);
    git(
        workspace.path(),
        &["config", "user.email", "e3code@example.invalid"],
    );
    std::fs::write(
        workspace.path().join("example.txt"),
        "changed in disposable repository
",
    )
    .unwrap();
    assert!(matches!(
        query(
            &client,
            Query::GitAction {
                cwd: cwd.clone(),
                thread_id: Some(id.clone()),
                action: "commit".into()
            }
        ),
        Reply::Text(_)
    ));
    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "--bare", "-q"]);
    git(
        workspace.path(),
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    git(workspace.path(), &["push", "-qu", "origin", "main"]);
    assert!(matches!(
        query(&client, Query::GitPull { cwd: cwd.clone() }),
        Reply::Text(_)
    ));

    client
        .commands
        .send(Command::StashPush(Draft {
            text: "stash fixture".into(),
            attachments: vec![attachment],
            responses: vec![response_ref.clone()],
            ..Draft::default()
        }))
        .unwrap();
    let stash_id = receive(&client, "stash update", |event| match event {
        Event::Stash(entries) if !entries.is_empty() => {
            assert_eq!(
                entries[0].draft.responses[0].message_id,
                response_ref.message_id
            );
            Some(entries[0].id.clone())
        }
        _ => None,
    });
    let stash_path = credential.path().join("stash.json");
    assert_eq!(
        std::fs::metadata(stash_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    client
        .commands
        .send(Command::StashRemove(stash_id))
        .unwrap();
    receive(&client, "stash removal", |event| {
        matches!(event, Event::Stash(entries) if entries.is_empty()).then_some(())
    });
    client.commands.send(Command::Reconnect).unwrap();
    receive(&client, "disconnect", |event| {
        matches!(
            event,
            Event::Connection {
                connected: false,
                ..
            }
        )
        .then_some(())
    });
    receive(&client, "reconnect", |event| {
        matches!(
            event,
            Event::Connection {
                connected: true,
                ..
            }
        )
        .then_some(())
    });
    receive(&client, "selected thread after reconnect", |event| {
        matches!(event, Event::Thread(view) if !view.loading && view.error.is_none() && view.thread_id == id).then_some(())
    });
    drop(server);
    receive(&client, "lost server connection", |event| {
        matches!(
            event,
            Event::Connection {
                connected: false,
                ..
            }
        )
        .then_some(())
    });
    let _replacement = Server::start(&t3, base, port);
    receive(
        &client,
        "automatic reconnect after server restart",
        |event| {
            matches!(
                event,
                Event::Connection {
                    connected: true,
                    ..
                }
            )
            .then_some(())
        },
    );
    assert!(matches!(
        query(&client, Query::Settings),
        Reply::Settings(_)
    ));
    thread(&client, &fork_id, ThreadAction::Delete);
    sidebar(&client, "fork deletion", |s| {
        !s.active.iter().any(|row| row.id == fork_id)
    });
    thread(&client, &id, ThreadAction::Delete);
    sidebar(&client, "thread deletion", |s| {
        !s.active.iter().any(|row| row.id == id)
    });
    client
        .commands
        .send(Command::RemoveProject {
            project_id: project_id.clone(),
        })
        .unwrap();
    receive(&client, "project removal", |event| {
        matches!(event, Event::Projects(projects) if !projects.iter().any(|project| project.id == project_id)).then_some(())
    });
    drop(client);
    let saved = connect(options).expect("reuse stored bearer credential");
    receive(&saved, "shell with stored credential", |event| {
        matches!(event, Event::Projects(_)).then_some(())
    });
}

const TEST_TERMINAL: &str = "term-1";

fn terminal(client: &Client, thread_id: &str, action: TerminalAction) {
    client
        .commands
        .send(Command::Terminal {
            thread_id: thread_id.into(),
            terminal_id: TEST_TERMINAL.into(),
            action,
        })
        .unwrap();
}

fn terminal_event<T>(
    client: &Client,
    id: &str,
    expected: &str,
    mut filter: impl FnMut(TerminalUpdate) -> Option<T>,
) -> T {
    receive(client, expected, |event| match event {
        Event::Terminal {
            thread_id,
            terminal_id,
            update,
        } if thread_id == id && terminal_id == TEST_TERMINAL => {
            if let TerminalUpdate::Error(message) = &update {
                panic!("Expected {expected}. Terminal reported {message}");
            }
            filter(update)
        }
        _ => None,
    })
}

fn running(client: &Client, id: &str) -> TerminalSnapshot {
    terminal_event(
        client,
        id,
        "running terminal snapshot",
        |update| match update {
            TerminalUpdate::Snapshot(snapshot) => {
                assert_eq!(
                    snapshot.status,
                    TerminalStatus::Running,
                    "{:?}",
                    snapshot.error
                );
                Some(snapshot)
            }
            _ => None,
        },
    )
}

#[test]
#[ignore = "requires the T3 Code CLI and an available loopback port"]
fn isolated_terminal_round_trip() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let data = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let credentials = tempfile::tempdir().unwrap();
    let other_credentials = tempfile::tempdir().unwrap();
    for directory in [&credentials, &other_credentials] {
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let t3 = std::env::var_os("E3_TEST_T3").unwrap_or_else(|| "t3".into());
    let base = data.path().to_str().unwrap();
    let mut server = Server::start(&t3, base, port);
    let until = Instant::now() + Duration::from_secs(30);
    while !data.path().join("userdata/server-runtime.json").exists() {
        assert!(Instant::now() < until && server.0.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(40));
    }
    let options = Options {
        url: Some(format!("http://127.0.0.1:{port}")),
        base_dir: Some(data.path().to_path_buf()),
        directory: Some(credentials.path().to_path_buf()),
        ..Options::default()
    };
    let client = connect(Options {
        pair: Some(pairing_code(&t3, base)),
        ..options.clone()
    })
    .expect("isolated terminal client");
    let observer = connect(Options {
        pair: Some(pairing_code(&t3, base)),
        directory: Some(other_credentials.path().to_path_buf()),
        ..options
    })
    .expect("second isolated terminal client");
    let root = cwd.path().to_str().unwrap().to_owned();
    client
        .commands
        .send(Command::AddProject { path: root.clone() })
        .unwrap();
    let project_id = receive(&client, "terminal project", |event| match event {
        Event::Projects(projects) => projects.into_iter().find(|p| p.root == root).map(|p| p.id),
        _ => None,
    });
    let id = uuid::Uuid::new_v4().to_string();
    terminal(
        &client,
        &id,
        TerminalAction::OpenDraft {
            project_id,
            worktree_path: None,
            cols: 79,
            rows: 21,
        },
    );
    let snapshot = running(&client, &id);
    assert_eq!((snapshot.cols, snapshot.rows), (Some(79), Some(21)));
    receive(
        &observer,
        "terminal metadata on the second connection",
        |event| match event {
            Event::Terminals {
                thread_id,
                terminals,
            } if thread_id == id => {
                assert_eq!(terminals[0].id, TEST_TERMINAL);
                assert_eq!(terminals[0].cwd, root);
                Some(())
            }
            _ => None,
        },
    );
    // Separate writes must arrive in order to form one command. Shell echo does not contain the result.
    terminal(
        &client,
        &id,
        TerminalAction::Write(" printf 'e3_%s\\n%s\\n' ".into()),
    );
    terminal(
        &client,
        &id,
        TerminalAction::Write("ordered \"$T3CODE_PROJECT_ROOT\"\r".into()),
    );
    let mut output = String::new();
    terminal_event(
        &client,
        &id,
        "ordered terminal output with project environment",
        |update| {
            if let TerminalUpdate::Output(data) = update {
                output.push_str(&data);
            }
            (output.contains("e3_ordered") && output.contains(&root)).then_some(())
        },
    );
    terminal(
        &client,
        &id,
        TerminalAction::Write(
            " awk 'BEGIN {for (i = 0; i < 10000; i++) print \"e3_flood_line\"}'; sleep 1; awk 'BEGIN {for (i = 0; i < 10000; i++) print \"e3_flood_line\"}'; printf 'e3_%s\\n' flood_end\r"
                .into(),
        ),
    );
    terminal_event(&client, &id, "first bulk terminal output", |update| {
        if let TerminalUpdate::Output(data) = update {
            output.push_str(&data);
        }
        output.contains("e3_flood_line\r\n").then_some(())
    });
    client
        .commands
        .send(Command::Query {
            req: 42,
            query: Query::Settings,
        })
        .unwrap();
    let mut query_completed = false;
    let mut flood_completed = false;
    receive(&client, "query reply and bulk terminal output", |event| {
        match event {
            Event::Reply { req: 42, result } => {
                assert!(matches!(result, Ok(Reply::Settings(_))));
                query_completed = true;
            }
            Event::Terminal {
                update: TerminalUpdate::Output(data),
                ..
            } => {
                output.push_str(&data);
                flood_completed |= output.contains("e3_flood_end");
            }
            _ => {}
        }
        (query_completed && flood_completed).then_some(())
    });
    assert_eq!(output.matches("e3_flood_line\r\n").count(), 20_000);
    terminal(&observer, &id, TerminalAction::Open { cols: 80, rows: 22 });
    assert!(running(&observer, &id).history.contains("e3_flood_end"));
    terminal(&observer, &id, TerminalAction::Detach);
    terminal(&client, &id, TerminalAction::Resize { cols: 76, rows: 20 });
    terminal_event(&client, &id, "updated terminal grid", |update| {
        matches!(update, TerminalUpdate::Resized { cols: 76, rows: 20 }).then_some(())
    });

    client.commands.send(Command::Reconnect).unwrap();
    assert!(running(&client, &id).history.contains("e3_flood_end"));
    terminal(&client, &id, TerminalAction::Clear);
    terminal_event(&client, &id, "clear event", |update| {
        matches!(update, TerminalUpdate::Cleared { .. }).then_some(())
    });
    terminal(&client, &id, TerminalAction::Write(" exit 17\r".into()));
    terminal_event(&client, &id, "shell exit", |update| {
        matches!(update, TerminalUpdate::Exited { code: Some(17), .. }).then_some(())
    });
    client.commands.send(Command::Reconnect).unwrap();
    terminal_event(&client, &id, "stopped terminal after reconnect", |update| {
        matches!(update, TerminalUpdate::Snapshot(snapshot) if snapshot.status == TerminalStatus::Exited && snapshot.exit_code == Some(17)).then_some(())
    });
    terminal(&client, &id, TerminalAction::Restart { cols: 76, rows: 20 });
    running(&client, &id);
    terminal(&client, &id, TerminalAction::Close);
    terminal_event(&client, &id, "terminal close", |update| {
        matches!(update, TerminalUpdate::Closed).then_some(())
    });
    receive(
        &observer,
        "terminal removal on the second connection",
        |event| {
            matches!(event, Event::Terminals { thread_id, terminals } if thread_id == id && terminals.is_empty()).then_some(())
        },
    );
}

/// A server on its own port and data directory, and the address it answers at.
fn spawn_isolated(t3: &std::ffi::OsStr, data: &Path) -> (Server, String) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut server = Server::start(t3, data.to_str().unwrap(), port);
    let until = Instant::now() + Duration::from_secs(30);
    while !data.join("userdata/server-runtime.json").exists() {
        assert!(Instant::now() < until && server.0.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(40));
    }
    (server, format!("http://127.0.0.1:{port}"))
}

#[test]
#[ignore = "requires the T3 Code CLI and two available loopback ports"]
fn two_isolated_machines_share_one_client() {
    let t3 = std::env::var_os("E3_TEST_T3").unwrap_or_else(|| "t3".into());
    let here = tempfile::tempdir().unwrap();
    let there = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let credentials = tempfile::tempdir().unwrap();
    std::fs::set_permissions(credentials.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (_first, first) = spawn_isolated(&t3, here.path());
    let (_second, second) = spawn_isolated(&t3, there.path());
    let options = Options {
        url: Some(first),
        directory: Some(credentials.path().to_path_buf()),
        pair: Some(pairing_code(&t3, here.path().to_str().unwrap())),
        ..Options::default()
    };
    let client = connect_hub(options, |_| {}).expect("first machine");
    let code = pairing_code(&t3, there.path().to_str().unwrap());
    client
        .commands
        .send(Command::AddEnvironment(EnvironmentTarget::Link(format!(
            "{second}/pair#token={code}"
        ))))
        .unwrap();
    let key = receive(&client, "second machine", |event| match event {
        Event::Environments(list) if list.len() == 2 && list[1].connected => {
            Some(list[1].key.clone())
        }
        _ => None,
    });
    let saved = std::fs::read_to_string(credentials.path().join("environments.json"));
    let until = Instant::now() + Duration::from_secs(10);
    let mut saved = saved.unwrap_or_default();
    while !saved.contains(&key) && Instant::now() < until {
        let _ = client.events.recv_timeout(Duration::from_millis(100));
        saved = std::fs::read_to_string(credentials.path().join("environments.json"))
            .unwrap_or_default();
    }
    assert!(saved.contains(&key) && !saved.contains(&code), "{saved}");

    // Everything about the second machine goes to it.
    client.commands.send(Command::Focus(key.clone())).unwrap();
    let providers = receive(&client, "its providers", |event| match event {
        Event::Providers(providers) if providers.iter().any(|p| !p.models.is_empty()) => {
            Some(providers)
        }
        _ => None,
    });
    std::fs::create_dir(workspace.path().join("inner")).unwrap();
    let root = workspace.path().to_str().unwrap().to_owned();
    let listed = query(
        &client,
        Query::BrowseFolders {
            path: format!("{root}/"),
        },
    );
    assert!(
        matches!(&listed, Reply::Folders { folders, .. } if folders.iter().any(|f| f.0 == "inner")),
        "{listed:?}"
    );
    client
        .commands
        .send(Command::AddProject { path: root.clone() })
        .unwrap();
    let project = receive(&client, "project there", |event| match event {
        Event::Projects(projects) => projects.into_iter().find(|p| p.root == root),
        _ => None,
    });
    assert_eq!(project.environment, key);

    // From the first machine's focus, the project still says where the thread belongs.
    client.commands.send(Command::Focus(String::new())).unwrap();
    let provider = providers.iter().find(|p| !p.models.is_empty()).unwrap();
    client
        .commands
        .send(Command::CreateThread {
            req: None,
            new: NewThread {
                id: None,
                project_id: project.id.clone(),
                model: ModelSelection {
                    instance_id: provider.instance_id.clone(),
                    model: provider.models[0].slug.clone(),
                    ..ModelSelection::default()
                },
                runtime_mode: RuntimeMode::default(),
                plan_mode: false,
                branch: None,
                new_worktree: false,
            },
            first: None,
        })
        .unwrap();
    let id = receive(&client, "thread there", |event| match event {
        Event::ThreadCreated { thread_id } => Some(thread_id),
        _ => None,
    });
    sidebar(&client, "the thread in the merged list", |s| {
        s.active.iter().any(|t| t.id == id)
    });
    thread(&client, &id, ThreadAction::Rename("Over there".into()));
    sidebar(&client, "its rename", |s| {
        s.active.iter().any(|t| t.title == "Over there")
    });

    client
        .commands
        .send(Command::RemoveEnvironment(key))
        .unwrap();
    sidebar(&client, "its threads leaving", |s| {
        s.active.iter().all(|t| t.id != id)
    });
}

#[test]
#[ignore = "requires the T3 Code CLI and an available loopback port"]
fn every_submission_is_answered_when_the_server_stops() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let data = tempfile::tempdir().unwrap();
    let credential = tempfile::tempdir().unwrap();
    std::fs::set_permissions(credential.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let t3 = std::env::var_os("E3_TEST_T3").unwrap_or_else(|| "t3".into());
    let base = data.path().to_str().unwrap();
    let server = Server::start(&t3, base, port);
    let runtime = data.path().join("userdata/server-runtime.json");
    let until = Instant::now() + Duration::from_secs(30);
    while !runtime.exists() {
        assert!(Instant::now() < until, "Isolated server failed to start");
        std::thread::sleep(Duration::from_millis(40));
    }
    let client = connect_hub(
        Options {
            url: Some(format!("http://127.0.0.1:{port}")),
            pair: Some(pairing_code(&t3, base)),
            directory: Some(credential.path().to_path_buf()),
            base_dir: Some(data.path().to_path_buf()),
            ..Options::default()
        },
        |_| {},
    )
    .expect("pair isolated server");
    let providers = receive(&client, "providers", |event| match event {
        Event::Providers(providers) if providers.iter().any(|p| !p.models.is_empty()) => {
            Some(providers)
        }
        _ => None,
    });
    let provider = providers.iter().find(|p| !p.models.is_empty()).unwrap();
    let cwd = workspace.path().to_str().unwrap().to_owned();
    client
        .commands
        .send(Command::AddProject { path: cwd.clone() })
        .unwrap();
    let project_id = receive(&client, "new project", |event| match event {
        Event::Projects(projects) => projects.into_iter().find(|p| p.root == cwd).map(|p| p.id),
        _ => None,
    });
    let id = uuid::Uuid::new_v4().to_string();
    let create = |req, thread: &str| {
        let draft = Draft {
            text: "hello".into(),
            ..Draft::default()
        };
        client
            .commands
            .send(Command::CreateThread {
                req: Some(req),
                new: NewThread {
                    id: Some(thread.into()),
                    project_id: project_id.clone(),
                    model: ModelSelection {
                        instance_id: provider.instance_id.clone(),
                        model: provider.models[0].slug.clone(),
                        ..ModelSelection::default()
                    },
                    runtime_mode: RuntimeMode::ApprovalRequired,
                    plan_mode: false,
                    branch: None,
                    new_worktree: false,
                },
                first: Some(draft),
            })
            .unwrap();
    };
    let send = |req| {
        client
            .commands
            .send(Command::Send {
                req: Some(req),
                thread_id: id.clone(),
                draft: Draft {
                    text: "more".into(),
                    ..Draft::default()
                },
                mode: SendMode::Queue,
            })
            .unwrap();
    };
    create(1, &id);
    submission(&client, 1).expect("the thread and its first message are accepted");
    create(2, &id);
    submission(&client, 2).expect_err("a repeated id is refused");
    send(3);
    submission(&client, 3).expect("a message is accepted");

    // One can be in progress, the rest wait behind it.
    for req in 10..20 {
        send(req);
    }
    std::thread::sleep(Duration::from_millis(20));
    drop(server);
    std::thread::sleep(Duration::from_millis(200));
    send(20);
    let mut answered = Vec::new();
    let until = Instant::now() + Duration::from_secs(10);
    while let Ok(event) = client
        .events
        .recv_timeout(until.saturating_duration_since(Instant::now()))
    {
        if let Event::Submission { req, result } = event {
            assert!(req < 20 || result.is_err());
            answered.push(req);
        }
    }
    answered.sort();
    assert_eq!(answered, (10..=20).collect::<Vec<_>>());
}
