//! Whole-screen tests against sample data.
use crate::app::{Act, App, Overlay};
use crate::paste::Clip;
use e3_core::*;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::style::Color;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};

fn thread(id: &str, title: &str, settled: bool) -> ThreadSummary {
    ThreadSummary {
        id: id.into(),
        project_id: "p".into(),
        title: title.into(),
        settled,
        activity_at: crate::app::now_ms() - 6 * 3_600_000,
        model: ModelSelection {
            instance_id: "claude".into(),
            model: "sonnet".into(),
            options: vec![],
        },
        has_completed_run: true,
        auto_settle: true,
        ..Default::default()
    }
}

fn sample() -> (App, Receiver<Command>) {
    let (sender, receiver) = channel();
    // Each app gets its own settings, so a test that saves them cannot affect another.
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("e3-ui-{}-{next}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut app = App::new(sender, dir);
    app.event(Event::Connection {
        connected: true,
        detail: "connected".into(),
    });
    app.event(Event::Server {
        label: "ESH".into(),
        version: String::new(),
        environment_id: "e".into(),
    });
    app.event(Event::Projects(vec![Project {
        environment: String::new(),
        id: "p".into(),
        title: "t1code".into(),
        root: "/tmp".into(),
        default_model: None,
    }]));
    app.event(Event::Providers(vec![Provider {
        instance_id: "claude".into(),
        driver: "claudeAgent".into(),
        name: "Claude".into(),
        models: vec![Model {
            slug: "sonnet".into(),
            name: "Sonnet 5.5".into(),
            options: vec![],
        }],
        ..Default::default()
    }]));
    app.event(Event::Sidebar(Sidebar {
        active: vec![thread("a", "Build Full Terminal Chat Client", false)],
        settled: vec![thread("s", "Homelab", true)],
        ..Default::default()
    }));
    app.event(Event::Thread(Box::new(ThreadView {
        thread_id: "a".into(),
        summary: thread("a", "Build Full Terminal Chat Client", false),
        usage: Some(ContextUsage {
            used_tokens: 236_000,
            max_tokens: None,
        }),
        items: vec![
            Item {
                id: "u".into(),
                kind: ItemKind::User {
                    segments: vec![Segment::Text("make it work".into())],
                    attachments: vec![],
                },
                ..Default::default()
            },
            Item {
                id: "m".into(),
                message_id: Some("msg".into()),
                kind: ItemKind::Assistant {
                    text: "It **works** now.".into(),
                    streaming: false,
                },
                ..Default::default()
            },
        ],
        ..Default::default()
    })));
    app.event(Event::Stash(vec![StashEntry {
        id: "x".into(),
        created_at: crate::app::now_ms(),
        draft: Draft {
            text: "later".into(),
            ..Default::default()
        },
    }]));
    while receiver.try_recv().is_ok() {}
    (app, receiver)
}

fn screen(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
    terminal.draw(|f| crate::view::draw(f, app)).unwrap();
    let buffer = terminal.backend().buffer();
    let area = buffer.area;
    let text: String = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                + "\n"
        })
        .collect();
    if std::env::var_os("E3_SHOW").is_some() {
        println!("{text}");
    }
    text
}

fn find(text: &str, needle: &str) -> (u16, u16) {
    for (y, line) in text.lines().enumerate() {
        if let Some(at) = line.find(needle) {
            return (line[..at].chars().count() as u16, y as u16);
        }
    }
    panic!("{needle} not on screen:\n{text}");
}

fn mouse(app: &mut App, kind: MouseEventKind, at: (u16, u16)) {
    app.mouse(MouseEvent {
        kind,
        column: at.0,
        row: at.1,
        modifiers: KeyModifiers::NONE,
    });
}

fn large() -> Terminal<TestBackend> {
    Terminal::new(TestBackend::new(140, 40)).unwrap()
}

#[test]
fn draws_without_backgrounds_until_a_menu_opens() {
    let (mut app, _commands) = sample();
    let mut terminal = large();
    let text = screen(&mut app, &mut terminal);
    for expected in [
        "E3 Code",
        "Settled",
        "Homelab",
        "Compact 236k",
        "Stash 1",
        "Sonnet 5.5",
    ] {
        assert!(text.contains(expected), "{expected}:\n{text}");
    }
    assert!(
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            // Only the user's own messages are filled.
            .all(|c| c.bg == Color::Reset || c.bg == app.theme.bubble)
    );
    let at = find(&text, "Build Full");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Right), at);
    let text = screen(&mut app, &mut terminal);
    assert!(
        text.contains("Settle thread") && text.contains("Snooze"),
        "{text}"
    );
    assert!(
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .any(|c| c.bg == app.theme.popup)
    );
}

#[test]
fn right_click_settles_a_thread() {
    let (mut app, commands) = sample();
    let mut terminal = large();
    let text = screen(&mut app, &mut terminal);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Right),
        find(&text, "Build Full"),
    );
    let text = screen(&mut app, &mut terminal);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        find(&text, "Settle thread"),
    );
    assert!(matches!(
        commands.try_recv(),
        Ok(Command::Thread {
            action: ThreadAction::Settle,
            ..
        })
    ));
    assert!(app.overlays.is_empty());
}

#[test]
fn dragging_over_a_reply_offers_a_citation_that_is_sent() {
    let (mut app, commands) = sample();
    let mut terminal = large();
    let text = screen(&mut app, &mut terminal);
    let from = find(&text, "It works now.");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), from);
    mouse(
        &mut app,
        MouseEventKind::Drag(MouseButton::Left),
        (from.0 + 7, from.1),
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        (from.0 + 7, from.1),
    );
    let text = screen(&mut app, &mut terminal);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        find(&text, "❝ Cite"),
    );
    assert_eq!(app.citations.len(), 1);
    assert_eq!(app.citations[0].quote, "It works");
    screen(&mut app, &mut terminal);
    app.key(KeyEvent::from(KeyCode::Enter));
    match commands.try_recv() {
        Ok(Command::Send { draft, .. }) => assert_eq!(draft.citations.len(), 1),
        other => panic!("{other:?}"),
    }
}

#[test]
fn stash_shortcut_saves_the_prompt_and_new_thread_creates_on_send() {
    let (mut app, commands) = sample();
    app.paste("remember this");
    app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(matches!(commands.try_recv(), Ok(Command::StashPush(d)) if d.text == "remember this"));
    assert!(app.editor.is_empty());
    app.key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
    let text = screen(&mut app, &mut large());
    assert!(text.contains("What should we build in t1code?"), "{text}");
    app.paste("hello");
    app.key(KeyEvent::from(KeyCode::Enter));
    let sent: Vec<Command> = commands.try_iter().collect();
    assert!(
        sent.iter()
            .any(|c| matches!(c, Command::CreateThread { first: Some(_), .. })),
        "{sent:?}"
    );
}

#[test]
fn popovers_and_small_terminals_render() {
    let (mut app, _commands) = sample();
    app.run(Act::Settings);
    screen(&mut app, &mut large());
    app.run(Act::Usage);
    screen(&mut app, &mut large());
    app.run(Act::Palette);
    assert!(matches!(app.overlays.last(), Some(Overlay::Picker { .. })));
    for (width, height) in [(140, 40), (80, 12), (60, 20), (30, 10), (10, 3)] {
        screen(
            &mut app,
            &mut Terminal::new(TestBackend::new(width, height)).unwrap(),
        );
    }
}

#[test]
fn the_first_project_opens_the_empty_composer_in_either_event_order() {
    let (sender, _commands) = channel();
    let mut app = App::new(sender, std::env::temp_dir().join("e3-ui-empty"));
    app.event(Event::Sidebar(Sidebar::default()));
    assert!(app.pending.is_none());
    app.event(Event::Projects(vec![Project {
        environment: String::new(),
        id: "p".into(),
        title: "demo".into(),
        ..Default::default()
    }]));
    assert!(app.pending.is_some());
}

#[test]
fn a_pasted_image_stays_with_its_draft_and_is_sent_with_it() {
    let (mut app, commands) = sample();
    app.key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL));
    assert!(app.paste_requested);
    let path = std::env::temp_dir().join(format!("e3-paste-{}.png", std::process::id()));
    std::fs::write(&path, b"png").unwrap();
    app.pasted(Ok(crate::paste::Clip::Image(path.clone())));
    let Ok(Command::Upload { req, .. }) = commands.try_recv() else {
        panic!("no upload");
    };
    // Enter waits for the upload.
    app.paste("look");
    app.key(KeyEvent::from(KeyCode::Enter));
    assert!(commands.try_recv().is_err());
    app.select("s".into());
    app.event(Event::Reply {
        req,
        result: Ok(Reply::Uploaded(Attachment {
            name: "shot.png".into(),
            wire: Default::default(),
        })),
    });
    assert!(app.attachments.is_empty() && !path.exists());
    app.select("a".into());
    while commands.try_recv().is_ok() {}
    app.key(KeyEvent::from(KeyCode::Enter));
    assert!(
        matches!(commands.try_recv(), Ok(Command::Send { draft, .. }) if draft.attachments.len() == 1)
    );
}

#[test]
fn control_shift_s_settles_instead_of_stashing() {
    for code in [KeyCode::Char('s'), KeyCode::Char('S')] {
        let (mut app, commands) = sample();
        app.paste("keep me");
        let modifiers = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        app.key(KeyEvent::new(code, modifiers));
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::Thread {
                action: ThreadAction::Settle,
                ..
            })
        ));
        // The draft stays with the thread that was settled.
        app.select("a".into());
        assert_eq!(app.editor.text(), "keep me");
    }
}

#[test]
fn every_response_has_copy_fork_and_reply_buttons() {
    let (mut app, commands) = sample();
    let mut view = app.view.clone().unwrap();
    view.items[1].response = Some(ResponseMeta {
        completed_at: crate::app::now_ms(),
        fork: Some(ForkPoint {
            source_thread_id: "a".into(),
            run_id: "run".into(),
        }),
    });
    app.event(Event::Thread(Box::new(view)));
    let mut terminal = large();
    let text = screen(&mut app, &mut terminal);
    let click = |app: &mut App, icon: &str| {
        mouse(
            app,
            MouseEventKind::Down(MouseButton::Left),
            find(&text, icon),
        );
    };
    click(&mut app, "⧉");
    assert!(app.clipboard.take().is_some());
    click(&mut app, "⑂ ");
    assert!(
        commands
            .try_iter()
            .any(|c| matches!(c, Command::Fork { .. }))
    );
    click(&mut app, "↩");
    assert_eq!(app.responses.len(), 1);
    mouse(&mut app, MouseEventKind::Moved, find(&text, "↩"));
    let hovered = screen(&mut app, &mut terminal);
    assert!(hovered.contains("Reply to this response"), "{hovered}");
}

#[test]
fn model_switch_shows_the_pending_and_recorded_handoff_in_the_transcript() {
    let (mut app, _) = sample();
    let mut view = app.view.clone().unwrap();
    let from = ModelSelection {
        instance_id: "codex".into(),
        model: "gpt-6.2-sol".into(),
        ..Default::default()
    };
    let to = view.summary.model.clone();
    view.last_run_model = Some(from.clone());
    app.event(Event::Thread(Box::new(view.clone())));
    let mut terminal = large();
    assert!(
        screen(&mut app, &mut terminal)
            .contains("Context handoff pending · gpt-6.2-sol → Sonnet 5.5")
    );

    view.last_run_model = Some(to.clone());
    view.items.push(Item {
        id: "handoff".into(),
        kind: ItemKind::ContextHandoff {
            from: vec![from],
            to,
        },
        ..Default::default()
    });
    app.event(Event::Thread(Box::new(view)));
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("Context handoff · gpt-6.2-sol → Sonnet 5.5"));
    assert!(!text.contains("Context handoff pending"));
}

#[test]
fn hovering_markdown_links_shows_the_destination_under_the_pointer() {
    let (mut app, _) = sample();
    let mut view = app.view.clone().unwrap();
    view.items[0].kind = ItemKind::User {
        segments: vec![Segment::Text("See (http://example.org/prompt).".into())],
        attachments: vec![],
    };
    view.items[1].kind = ItemKind::Assistant {
        text: "Open [the binary](/home/esh/bin/e3code) or [the README](https://example.org/docs). See https://example.org/more."
            .into(),
        streaming: false,
    };
    view.items.push(Item {
        id: "usage-error".into(),
        kind: ItemKind::Error {
            message: "Spend limit · https://example.org/usage".into(),
        },
        ..Default::default()
    });
    app.event(Event::Thread(Box::new(view)));
    let mut terminal = large();
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains("/home/esh/bin/e3code") && !text.contains("https://example.org/docs"));

    let (x, y) = find(&text, "the binary");
    assert!(app.hits.iter().any(|hit| {
        hit.rect.contains(ratatui::layout::Position::new(x, y))
            && matches!(&hit.left, Some(Act::OpenLocalLink(path)) if path == "/home/esh/bin/e3code")
    }));
    for (label, url) in [
        ("the README", "https://example.org/docs"),
        ("https://example.org/more", "https://example.org/more"),
        ("https://example.org/usage", "https://example.org/usage"),
        ("http://example.org/prompt", "http://example.org/prompt"),
    ] {
        let (x, y) = find(&text, label);
        assert!(app.hits.iter().any(|hit| {
            hit.rect.contains(ratatui::layout::Position::new(x, y))
                && matches!(&hit.left, Some(Act::OpenWebLink(destination)) if destination == url)
        }), "{label} must open {url}");
    }

    for (label, destination) in [
        ("the binary", "/home/esh/bin/e3code"),
        ("the README", "https://example.org/docs"),
    ] {
        mouse(&mut app, MouseEventKind::Moved, find(&text, label));
        assert!(screen(&mut app, &mut terminal).contains(destination));
    }
    mouse(&mut app, MouseEventKind::Moved, find(&text, "Open"));
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains("/home/esh/bin/e3code") && !text.contains("https://example.org/docs"));
}

#[test]
fn both_paste_shortcuts_and_an_empty_terminal_paste_read_the_clipboard() {
    let (mut app, _commands) = sample();
    let both = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    for (code, modifiers) in [
        (KeyCode::Char('v'), KeyModifiers::CONTROL),
        (KeyCode::Char('v'), both),
        (KeyCode::Char('V'), both),
    ] {
        app.key(KeyEvent::new(code, modifiers));
        assert!(std::mem::take(&mut app.paste_requested), "{code:?}");
    }
    app.paste("");
    assert!(app.paste_requested);
}

#[test]
fn compact_is_offered_only_when_a_large_claude_thread_has_gone_cold() {
    let (mut app, _commands) = sample();
    assert!(app.compact_offer().is_some());
    let mut view = app.view.clone().unwrap();
    view.usage = Some(ContextUsage {
        used_tokens: 150_000,
        max_tokens: None,
    });
    app.event(Event::Thread(Box::new(view)));
    assert!(app.compact_offer().is_none());
    assert!(!screen(&mut app, &mut large()).contains("Compact"));
}

#[test]
fn selecting_a_model_keeps_the_picker_open() {
    let (mut app, commands) = sample();
    let mut provider = app.providers[0].clone();
    provider.models.push(Model {
        slug: "opus".into(),
        name: "Opus".into(),
        ..Default::default()
    });
    provider.models.push(Model {
        slug: "haiku".into(),
        name: "Haiku".into(),
        ..Default::default()
    });
    app.event(Event::Providers(vec![provider]));
    let mut terminal = large();
    screen(&mut app, &mut terminal);
    app.run(Act::ModelMenu);
    let text = screen(&mut app, &mut terminal);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        find(&text, "Opus"),
    );
    assert!(matches!(app.overlays.last(), Some(Overlay::Models { .. })));
    app.key(KeyEvent::from(KeyCode::Down));
    app.key(KeyEvent::from(KeyCode::Enter));
    assert!(matches!(app.overlays.last(), Some(Overlay::Models { .. })));
    let models: Vec<_> = commands
        .try_iter()
        .filter_map(|command| match command {
            Command::Thread {
                action: ThreadAction::SetModel(model),
                ..
            } => Some(model.model),
            _ => None,
        })
        .collect();
    assert_eq!(models, ["opus", "haiku"]);
    app.key(KeyEvent::from(KeyCode::Esc));
    assert!(app.overlays.is_empty());
}

#[test]
fn the_model_picker_opens_on_favorites_and_toggles_them() {
    let (mut app, commands) = sample();
    let mut provider = app.providers[0].clone();
    provider.models = (0..40)
        .map(|n| Model {
            slug: format!("m{n}"),
            name: format!("Model {n:02}"),
            options: vec![],
        })
        .collect();
    app.event(Event::Providers(vec![provider]));
    app.server_settings = Some(serde_json::json!({"favorites": [
        {"provider": "claude", "model": "m7"},
        {"provider": "gone", "model": "kept"},
    ]}));
    let mut terminal = Terminal::new(TestBackend::new(140, 20)).unwrap();
    screen(&mut app, &mut terminal);
    app.run(Act::ModelMenu);
    let text = screen(&mut app, &mut terminal);
    assert!(
        text.contains("Model 07") && !text.contains("Model 00"),
        "{text}"
    );
    // The provider's own list scrolls inside the screen.
    app.key(KeyEvent::from(KeyCode::Tab));
    let text = screen(&mut app, &mut terminal);
    assert!(
        text.contains("Model 00") && !text.contains("Model 39"),
        "{text}"
    );
    while commands.try_recv().is_ok() {}
    let row = find(&text, "Model 00");
    let line = text.lines().nth(row.1.into()).unwrap();
    let star = line.chars().position(|c| c == '☆').unwrap() as u16;
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        (star, row.1),
    );
    let saved = commands.try_iter().find_map(|c| match c {
        Command::Query {
            query: Query::UpdateSettings(patch),
            ..
        } => patch["favorites"].as_array().cloned(),
        _ => None,
    });
    assert_eq!(saved.unwrap().len(), 3);
    for _ in 0..20 {
        mouse(&mut app, MouseEventKind::ScrollDown, row);
    }
    let text = screen(&mut app, &mut terminal);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        find(&text, "Model 39"),
    );
    assert!(commands.try_iter().any(
        |c| matches!(c, Command::Thread { action: ThreadAction::SetModel(m), .. } if m.model == "m39")
    ));
    assert!(matches!(app.overlays.last(), Some(Overlay::Models { .. })));
}

#[test]
fn older_responses_keep_their_buttons_and_offer_them_on_right_click() {
    let (mut app, _commands) = sample();
    let mut view = app.view.clone().unwrap();
    let meta = Some(ResponseMeta {
        completed_at: crate::app::now_ms(),
        fork: Some(ForkPoint {
            source_thread_id: "a".into(),
            run_id: "run".into(),
        }),
    });
    view.items[1].response = meta.clone();
    let mut question = view.items[0].clone();
    question.id = "u2".into();
    let mut answer = view.items[1].clone();
    answer.id = "m2".into();
    answer.kind = ItemKind::Assistant {
        text: "Second answer".into(),
        streaming: false,
    };
    view.items.extend([question, answer]);
    app.event(Event::Thread(Box::new(view)));
    let mut terminal = large();
    let text = screen(&mut app, &mut terminal);
    assert_eq!(text.matches('↩').count(), 2, "{text}");
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Right),
        find(&text, "It works now."),
    );
    let text = screen(&mut app, &mut terminal);
    for expected in [
        "Copy message",
        "Fork from this response",
        "Reply to this response",
    ] {
        assert!(text.contains(expected), "{expected}:\n{text}");
    }
}

#[test]
fn work_is_folded_and_a_running_turn_shows_only_the_latest_step() {
    let (mut app, _commands) = sample();
    let mut view = app.view.clone().unwrap();
    let command = |id: &str, input: &str| Item {
        id: id.into(),
        kind: ItemKind::Command {
            input: input.into(),
            output: String::new(),
            exit_code: Some(0),
        },
        ..Default::default()
    };
    let answer = view.items.pop().unwrap();
    view.items.extend([
        command("c1", "cd /x; grep -rn secret ."),
        command("c2", "cd /x; python3 - <<EOF"),
        answer,
    ]);
    app.event(Event::Thread(Box::new(view)));
    let mut terminal = large();
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("Worked · 2 steps ›"), "{text}");
    assert!(
        !text.contains("python3") && text.contains("It works now."),
        "{text}"
    );
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        find(&text, "Worked"),
    );
    let text = screen(&mut app, &mut terminal);
    assert!(
        text.contains("Ran grep") && !text.contains("secret"),
        "{text}"
    );

    let mut thread = thread("a", "Build Full Terminal Chat Client", false);
    thread.status = ThreadStatus::Working;
    app.expanded.clear();
    app.event(Event::Sidebar(Sidebar {
        active: vec![thread],
        ..Default::default()
    }));
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("Ran python3  +1 ›"), "{text}");
    assert!(text.contains("Working…"), "{text}");
    assert!(!text.contains("Ran grep"), "{text}");
}

#[test]
fn hovering_a_settled_thread_replaces_its_whole_time() {
    let (mut app, _commands) = sample();
    app.config.settled_open = true;
    let mut terminal = large();
    let text = screen(&mut app, &mut terminal);
    let at = find(&text, "Homelab");
    let row = |text: &str| text.lines().nth(at.1.into()).unwrap().to_string();
    assert!(row(&text).contains("6h"), "{text}");
    mouse(&mut app, MouseEventKind::Moved, at);
    let text = screen(&mut app, &mut terminal);
    let sidebar: String = row(&text).chars().take(36).collect();
    assert!(
        sidebar.contains('↺') && !sidebar.contains(['6', 'h']),
        "{sidebar}"
    );
}

#[test]
fn settings_look_like_the_app_and_change_server_values() {
    let (mut app, commands) = sample();
    app.server_settings = Some(serde_json::json!({
        "keepAwakeWhileAgentsWork": true,
        "sidebarAutoSettleAfterDays": 7,
    }));
    app.run(Act::Settings);
    let mut terminal = large();
    let text = screen(&mut app, &mut terminal);
    for expected in [
        "Appearance",
        "Settings / General",
        "Restore device defaults",
        "Keep awake while agents work",
        "[ 7 days ⌄ ]",
    ] {
        assert!(text.contains(expected), "{expected}:\n{text}");
    }
    while commands.try_recv().is_ok() {}
    let click = |app: &mut App, text: &str, needle: &str| {
        mouse(
            app,
            MouseEventKind::Down(MouseButton::Left),
            find(text, needle),
        );
    };
    click(&mut app, &text, "Keep awake");
    assert!(commands.try_iter().any(|c| matches!(
        c,
        Command::Query { query: Query::UpdateSettings(p), .. } if p["keepAwakeWhileAgentsWork"] == false
    )));
    click(&mut app, &text, "[ 7 days");
    let text = screen(&mut app, &mut terminal);
    click(&mut app, &text, "14 days");
    // Choosing from a dropdown leaves settings open.
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("[ 14 days ⌄ ]"), "{text}");
    click(&mut app, &text, "Appearance");
    assert!(screen(&mut app, &mut terminal).contains("Settings / Appearance"));
}

#[test]
fn usage_shows_cost_chart_totals_and_switches_range_and_view() {
    let (mut app, commands) = sample();
    app.run(Act::Usage);
    let req = commands
        .try_iter()
        .find_map(|c| match c {
            Command::Query {
                req,
                query: Query::UsageSummary { days: 30 },
            } => Some(req),
            _ => None,
        })
        .expect("usage query");
    app.event(Event::Reply {
        req,
        result: Ok(Reply::UsageSummary(Box::new(UsageSummary {
            slots: vec!["2026-12-04".into(), "2026-12-05".into()],
            buckets: vec![UsageBucket {
                slot: "2026-12-05".into(),
                provider: "claude".into(),
                model: "claude-sonnet".into(),
                output: 1_760_000,
                cost_usd: 213.02,
                category_cost_usd: [10.0, 100.0, 80.0, 23.02],
                ..Default::default()
            }],
            sessions: vec![("claude".into(), 7)],
            notes: vec![],
        }))),
    });
    let mut terminal = large();
    let text = screen(&mut app, &mut terminal);
    for expected in [
        "All providers",
        "90 days",
        "Limits",
        "7 sessions · API estimate",
        "Claude Code",
        "$213.02",
        "Daily cost",
        "Processed tokens",
        "Cost by type",
        "Breakdown",
    ] {
        assert!(text.contains(expected), "{expected}:\n{text}");
    }
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        find(&text, "90 days"),
    );
    assert!(commands.try_iter().any(|c| matches!(
        c,
        Command::Query {
            query: Query::UsageSummary { days: 90 },
            ..
        }
    )));
    app.key(KeyEvent::from(KeyCode::Tab));
    app.key(KeyEvent::from(KeyCode::Tab));
    screen(&mut app, &mut terminal);
    for (width, height) in [(80, 20), (40, 10), (12, 4)] {
        screen(
            &mut app,
            &mut Terminal::new(TestBackend::new(width, height)).unwrap(),
        );
    }
}

#[test]
fn a_running_subagent_is_shown_with_its_card_and_waiting_banner() {
    let (mut app, commands) = sample();
    let subagent = Subagent {
        id: "n".into(),
        title: "e3-core: usage history".into(),
        driver: "codex".into(),
        status: ItemStatus::Running,
        started_at: Some(crate::app::now_ms() - 98_000),
        completed_at: None,
        thread_id: Some("child".into()),
    };
    let mut view = app.view.clone().unwrap();
    view.items.push(Item {
        id: "sub".into(),
        kind: ItemKind::Subagent(subagent.clone()),
        ..Default::default()
    });
    view.subagents = vec![subagent];
    app.event(Event::Thread(Box::new(view)));
    assert!(app.animating());
    let mut terminal = large();
    let text = screen(&mut app, &mut terminal);
    for expected in ["Codex · Running", "Waiting · e3-core", "1m 38s", "Details"] {
        assert!(text.contains(expected), "{expected}:\n{text}");
    }
    while commands.try_recv().is_ok() {}
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        find(&text, "Stop"),
    );
    assert!(commands.try_iter().any(|c| matches!(
        c,
        Command::Thread { thread_id, action: ThreadAction::Interrupt } if thread_id == "child"
    )));
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        find(&text, "Details"),
    );
    assert_eq!(app.selected.as_deref(), Some("child"));
}

#[test]
fn a_pasted_image_lands_at_the_cursor_and_only_once() {
    let (mut app, _commands) = sample();
    app.editor.set("look  here");
    for _ in 0..5 {
        app.key(KeyEvent::from(KeyCode::Left));
    }
    // As the clipboard reader does: each image alone in a folder of its own.
    let clip = |folder: &str, bytes: &str| {
        let folder =
            std::env::temp_dir().join(format!("e3code-paste-{}-{folder}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("image.png");
        std::fs::write(&path, bytes).unwrap();
        path
    };
    app.pasted(Ok(Clip::Image(clip("a", "one"))));
    assert_eq!(app.editor.text(), "look [image-1.png] here");
    let again = clip("b", "one");
    app.pasted(Ok(Clip::Image(again.clone())));
    assert_eq!(app.editor.text(), "look [image-1.png] here");
    assert!(!again.parent().unwrap().exists());
    app.pasted(Ok(Clip::Image(clip("c", "two"))));
    assert_eq!(app.editor.text(), "look [image-1.png][image-2.png] here");
    // Once deleted, it can be pasted again, under a new number.
    app.key(KeyEvent::from(KeyCode::Backspace));
    app.key(KeyEvent::from(KeyCode::Backspace));
    assert_eq!(app.editor.text(), "look  here");
    app.pasted(Ok(Clip::Image(clip("d", "one"))));
    assert_eq!(app.editor.text(), "look [image-3.png] here");
}

#[test]
fn enter_queues_and_control_enter_sends_to_a_busy_agent() {
    let (mut app, commands) = sample();
    let selected = app.selected.clone();
    let sidebar = &mut app.sidebar;
    for thread in sidebar.pinned.iter_mut().chain(&mut sidebar.active) {
        if Some(&thread.id) == selected.as_ref() {
            thread.status = ThreadStatus::Working;
        }
    }
    assert!(app.busy());
    let mut sent = |modifiers| {
        app.editor.set("hello");
        app.key(KeyEvent::new(KeyCode::Enter, modifiers));
        let (req, mode) = commands.try_iter().find_map(|c| match c {
            Command::Send {
                req: Some(req),
                mode,
                ..
            } => Some((req, mode)),
            _ => None,
        })?;
        app.event(Event::Submission {
            req,
            result: Ok(()),
        });
        Some(mode)
    };
    assert_eq!(sent(KeyModifiers::NONE), Some(SendMode::Queue));
    assert_eq!(sent(KeyModifiers::CONTROL), Some(SendMode::Steer));
}

#[test]
fn rejected_submission_preserves_the_draft_and_can_be_retried() {
    let (mut app, commands) = sample();
    app.paste("Keep this prompt");
    app.attachments.push(Attachment {
        name: "notes.txt".into(),
        wire: Default::default(),
    });
    app.key(KeyEvent::from(KeyCode::Enter));
    let Ok(Command::Send { req: Some(req), .. }) = commands.try_recv() else {
        panic!("missing first submission");
    };
    assert_eq!(app.editor.text(), "Keep this prompt");
    app.key(KeyEvent::from(KeyCode::Enter));
    assert!(commands.try_recv().is_err());

    app.event(Event::Submission {
        req,
        result: Err("The server is disconnected".into()),
    });
    assert_eq!(app.editor.text(), "Keep this prompt");
    assert_eq!(app.attachments.len(), 1);
    app.key(KeyEvent::from(KeyCode::Enter));
    let Ok(Command::Send {
        req: Some(retry),
        draft,
        ..
    }) = commands.try_recv()
    else {
        panic!("missing retry");
    };
    assert_eq!(draft.attachments.len(), 1);
    app.event(Event::Submission {
        req: retry,
        result: Ok(()),
    });
    assert!(app.editor.is_empty());
    assert!(app.attachments.is_empty());
}

#[test]
fn acknowledging_an_offscreen_draft_preserves_new_edits() {
    let (mut app, commands) = sample();
    app.paste("first draft");
    app.key(KeyEvent::from(KeyCode::Enter));
    let Ok(Command::Send { req: Some(req), .. }) = commands.try_recv() else {
        panic!("missing submission");
    };
    app.editor.set("a new edit");
    app.select("s".into());
    app.paste("another thread");
    app.event(Event::Submission {
        req,
        result: Ok(()),
    });
    assert_eq!(app.editor.text(), "another thread");
    app.select("a".into());
    assert_eq!(app.editor.text(), "a new edit");
}

#[test]
fn text_typed_while_sending_is_all_that_is_left() {
    let (mut app, commands) = sample();
    let note = |name: &str| Attachment {
        name: name.into(),
        wire: Default::default(),
    };
    app.paste("first");
    app.attachments.push(note("sent.txt"));
    app.key(KeyEvent::from(KeyCode::Enter));
    let Ok(Command::Send { req: Some(req), .. }) = commands.try_recv() else {
        panic!("missing submission");
    };
    app.paste("second");
    app.attachments.push(note("new.txt"));
    app.event(Event::Submission {
        req,
        result: Ok(()),
    });
    assert_eq!(app.editor.text(), "second");
    assert_eq!(app.attachments, [note("new.txt")]);
}

#[test]
fn a_stopped_core_releases_the_draft() {
    let (mut app, commands) = sample();
    app.paste("Keep this prompt");
    app.key(KeyEvent::from(KeyCode::Enter));
    drop(commands);
    assert!(app.core_stopped());
    assert!(!app.core_stopped());
    assert_eq!(app.editor.text(), "Keep this prompt");
    app.key(KeyEvent::from(KeyCode::Enter));
    let (message, error, _) = app.status.clone().unwrap();
    assert!(error && message.contains("has stopped"), "{message}");
}

/// Sends the new-thread composer and returns the request and the thread id it asked for.
fn create(app: &mut App, commands: &Receiver<Command>) -> Option<(u64, String)> {
    app.key(KeyEvent::from(KeyCode::Enter));
    commands.try_iter().find_map(|command| match command {
        Command::CreateThread {
            req: Some(req),
            new,
            ..
        } => Some((req, new.id.expect("a stable id"))),
        _ => None,
    })
}

#[test]
fn an_unconfirmed_new_thread_is_not_created_twice() {
    let (mut app, commands) = sample();
    app.new_thread(Some("p".into()));
    app.paste("start this");
    let (req, id) = create(&mut app, &commands).unwrap();
    let lost = |req| Event::Submission {
        req,
        result: Err("Delivery is unknown".into()),
    };
    app.event(lost(req));
    let (req, again) = create(&mut app, &commands).unwrap();
    assert_eq!(id, again);
    app.event(lost(req));

    // The first attempt did get through.
    let listed = |id: &str| {
        Event::Sidebar(Sidebar {
            active: vec![thread("a", "Other", false), thread(id, "start this", false)],
            ..Default::default()
        })
    };
    app.event(listed(&id));
    assert!(create(&mut app, &commands).is_none());
    assert_eq!(app.selected.as_deref(), Some(id.as_str()));
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), "start this");

    app.new_thread(Some("p".into()));
    assert!(app.editor.is_empty());
    app.paste("another");
    let (req, next) = create(&mut app, &commands).unwrap();
    assert_ne!(id, next);
    app.event(lost(req));

    // Created and then deleted: its id is spent.
    app.event(listed(&next));
    app.event(listed("a2"));
    let (_, fresh) = create(&mut app, &commands).unwrap();
    assert_ne!(next, fresh);
}

#[test]
fn a_follow_up_typed_during_creation_goes_to_the_new_thread() {
    let (mut app, commands) = sample();
    app.new_thread(Some("p".into()));
    app.paste("start this");
    let (req, id) = create(&mut app, &commands).unwrap();
    app.paste("and then that");
    app.event(Event::Submission {
        req,
        result: Ok(()),
    });
    app.event(Event::ThreadCreated {
        thread_id: id.clone(),
    });
    assert_eq!(app.selected, Some(id));
    assert_eq!(app.editor.text(), "and then that");
    app.new_thread(Some("p".into()));
    assert!(app.editor.is_empty());

    // Somewhere else by then: what was being written there stays there.
    app.paste("start more");
    let (req, id) = create(&mut app, &commands).unwrap();
    app.select("a".into());
    app.paste("for a");
    app.event(Event::Submission {
        req,
        result: Ok(()),
    });
    app.event(Event::ThreadCreated { thread_id: id });
    assert!(app.editor.is_empty());
    app.select("a".into());
    assert_eq!(app.editor.text(), "for a");
}

#[test]
fn the_arrows_walk_earlier_prompts_and_return_to_the_draft() {
    let (mut app, _commands) = sample();
    app.editor.set("unsent");
    app.key(KeyEvent::from(KeyCode::Up));
    let latest = app.editor.text().to_string();
    assert!(latest != "unsent" && !latest.is_empty());
    app.key(KeyEvent::from(KeyCode::Down));
    assert_eq!(app.editor.text(), "unsent");
    app.key(KeyEvent::from(KeyCode::Down));
    assert_eq!(app.editor.text(), "unsent");
}

#[test]
fn control_backtick_opens_a_terminal_under_the_chat() {
    let (mut app, commands) = sample();
    let mut terminal = large();
    let toggle = KeyEvent::new(KeyCode::Char('`'), KeyModifiers::CONTROL);
    app.key(toggle);
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("Terminal 1"), "{text}");
    let sent = |commands: &Receiver<Command>| -> Vec<TerminalAction> {
        commands
            .try_iter()
            .filter_map(|c| match c {
                Command::Terminal { action, .. } => Some(action),
                _ => None,
            })
            .collect()
    };
    assert!(matches!(sent(&commands)[..], [TerminalAction::Open { .. }]));
    // Keys go to the shell, not the prompt.
    app.key(KeyEvent::from(KeyCode::Char('l')));
    app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(matches!(&sent(&commands)[..],
        [TerminalAction::Write(a), TerminalAction::Write(b)] if a == "l" && b == "\x03"));
    assert!(app.editor.is_empty() && !app.quit);
    app.key(toggle);
    assert!(matches!(sent(&commands)[..], [TerminalAction::Detach]));
    assert!(!screen(&mut app, &mut terminal).contains("Terminal 1"));
}

#[test]
fn a_bare_at_sign_searches_files_at_once() {
    let (mut app, commands) = sample();
    app.key(KeyEvent::from(KeyCode::Char('@')));
    assert!(commands.try_iter().any(|c| matches!(
        c,
        Command::Query { query: Query::SearchFiles { text, .. }, .. } if text.is_empty()
    )));
    assert!(screen(&mut app, &mut large()).contains("Searching files"));
}

#[test]
fn a_chosen_skill_comes_from_the_folder_and_is_one_token() {
    let (mut app, commands) = sample();
    app.key(KeyEvent::from(KeyCode::Char('$')));
    let req = commands
        .try_iter()
        .find_map(|c| match c {
            Command::Query {
                req,
                query: Query::ProviderCatalog { .. },
            } => Some(req),
            _ => None,
        })
        .expect("asks for the folder's skills");
    app.event(Event::Reply {
        req,
        result: Ok(Reply::Catalog {
            skills: vec![Named {
                name: "review".into(),
                description: "Review changes".into(),
            }],
            slash_commands: Vec::new(),
        }),
    });
    app.key(KeyEvent::from(KeyCode::Tab));
    assert_eq!(app.editor.text(), "$review ");
    app.key(KeyEvent::from(KeyCode::Backspace));
    app.key(KeyEvent::from(KeyCode::Backspace));
    assert_eq!(app.editor.text(), "");
}

#[test]
fn slash_q_quits_without_sending() {
    let (mut app, commands) = sample();
    for c in "/q".chars() {
        app.key(KeyEvent::from(KeyCode::Char(c)));
    }
    app.key(KeyEvent::from(KeyCode::Enter));
    assert!(app.quit);
    assert!(
        !commands
            .try_iter()
            .any(|c| matches!(c, Command::Send { .. }))
    );
}

#[test]
fn dragging_the_sidebar_edge_resizes_it_within_limits() {
    let (mut app, _commands) = sample();
    let mut terminal = large();
    screen(&mut app, &mut terminal);
    let left = MouseButton::Left;
    assert_eq!(app.side, 36);
    for (to, width) in [(49, 50), (2, 26), (139, 90)] {
        let edge = app.side - 1;
        mouse(&mut app, MouseEventKind::Down(left), (edge, 10));
        mouse(&mut app, MouseEventKind::Drag(left), (to, 12));
        mouse(&mut app, MouseEventKind::Up(left), (to, 12));
        screen(&mut app, &mut terminal);
        assert_eq!(app.side, width);
        assert_eq!(app.config.sidebar_width, width);
    }
    assert!(app.selection.is_none());
}

#[test]
fn a_shell_that_exits_takes_its_tab_and_the_pane_with_it() {
    let (mut app, commands) = sample();
    let mut terminal = large();
    app.toggle_terminal();
    screen(&mut app, &mut terminal);
    let (thread_id, terminal_id) = commands
        .try_iter()
        .find_map(|c| match c {
            Command::Terminal {
                thread_id,
                terminal_id,
                ..
            } => Some((thread_id, terminal_id)),
            _ => None,
        })
        .expect("opens a shell");
    app.event(Event::Terminal {
        thread_id,
        terminal_id,
        update: TerminalUpdate::Exited {
            code: Some(0),
            signal: None,
        },
    });
    assert!(!app.terminal_open());
    assert!(!app.terminal.focused);
    assert!(commands.try_iter().any(|c| matches!(
        c,
        Command::Terminal {
            action: TerminalAction::Close,
            ..
        }
    )));
}

#[test]
fn control_tab_loops_over_the_threads_on_show() {
    let (mut app, _commands) = sample();
    app.event(Event::Sidebar(Sidebar {
        active: vec![thread("a", "One", false), thread("b", "Two", false)],
        settled: vec![thread("s", "Done", true)],
        ..Default::default()
    }));
    screen(&mut app, &mut large());
    app.config.settled_open = true;
    let press = |app: &mut App, code, modifiers| {
        app.key(KeyEvent::new(code, modifiers));
        app.selected.clone().unwrap()
    };
    let next = (KeyCode::Tab, KeyModifiers::CONTROL);
    let back = (
        KeyCode::BackTab,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    assert_eq!(app.selected.as_deref(), Some("a"));
    for expected in ["b", "s", "a"] {
        assert_eq!(press(&mut app, next.0, next.1), expected);
    }
    assert_eq!(press(&mut app, back.0, back.1), "s");
    app.config.settled_open = false;
    for expected in ["a", "b", "a"] {
        assert_eq!(press(&mut app, next.0, next.1), expected);
    }
    assert_eq!(press(&mut app, back.0, back.1), "b");
}

#[test]
fn deleting_the_open_thread_closes_it() {
    let (mut app, _commands) = sample();
    app.event(Event::Sidebar(Sidebar {
        active: vec![thread("a", "One", false), thread("b", "Two", false)],
        ..Default::default()
    }));
    screen(&mut app, &mut large());
    let delete = |app: &mut App, id: &str| app.run(Act::Thread(id.into(), ThreadAction::Delete));
    delete(&mut app, "b");
    assert_eq!(app.selected.as_deref(), Some("a"));
    delete(&mut app, "a");
    assert_eq!(app.selected.as_deref(), Some("b"));
    app.event(Event::Sidebar(Sidebar {
        active: vec![thread("b", "Two", false)],
        ..Default::default()
    }));
    delete(&mut app, "b");
    assert!(app.selected.is_none() && app.pending.is_some());
}

#[test]
fn settling_the_open_thread_closes_it() {
    let (mut app, _commands) = sample();
    app.event(Event::Sidebar(Sidebar {
        active: vec![thread("a", "One", false), thread("b", "Two", false)],
        settled: vec![thread("s", "Done", true)],
        ..Default::default()
    }));
    screen(&mut app, &mut large());
    app.config.settled_open = true;
    app.select("b".into());
    app.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    // The settled thread below is passed over.
    assert_eq!(app.selected.as_deref(), Some("a"));
}

#[test]
fn limits_are_refreshed_while_shown_and_read_as_left() {
    let (mut app, commands) = sample();
    let window = |used| UsageWindow {
        provider: "Claude".into(),
        label: "Session".into(),
        used_percent: Some(used),
        ..Default::default()
    };
    app.event(Event::UsageLimits(vec![window(68.0)]));
    app.run(Act::Usage);
    if let Some(Overlay::Usage { state, .. }) = app.overlays.last_mut() {
        state.view = crate::usage::View::Limits;
    }
    let refreshes = |commands: &Receiver<Command>| {
        commands
            .try_iter()
            .filter(|c| {
                matches!(
                    c,
                    Command::Query {
                        query: Query::RefreshUsageLimits,
                        ..
                    }
                )
            })
            .count()
    };
    app.tick();
    app.tick();
    assert_eq!(refreshes(&commands), 1);
    assert!(screen(&mut app, &mut large()).contains("32% left"));
    // The server's answer arrives on its own and replaces what is drawn.
    app.event(Event::UsageLimits(vec![window(76.0)]));
    assert!(screen(&mut app, &mut large()).contains("24% left"));
    app.event(Event::UsageLimits(vec![UsageWindow {
        provider: "Codex".into(),
        label: "Banked resets".into(),
        banked: Some(2),
        expires_at: Some(crate::app::now_ms() + 3 * 86_400_000 + 60_000),
        ..Default::default()
    }]));
    let text = screen(&mut app, &mut large());
    assert!(text.contains("2 available") && text.contains("expires in 3d"));
    assert_eq!(
        find(&text, "Banked resets").0,
        find(&text, "expires in 3d").0
    );
    app.load_usage();
    app.tick();
    assert_eq!(refreshes(&commands), 1);
}

#[test]
fn a_narrow_window_shows_the_list_or_the_chat() {
    let (mut app, commands) = sample();
    let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
    let text = screen(&mut app, &mut terminal);
    assert!(
        text.contains("Settled") && !text.contains("Sonnet 5.5"),
        "{text}"
    );
    assert!(!text.contains('◧'), "{text}");

    // Nothing typed here reaches the hidden composer.
    app.paste("lost");
    app.key(KeyCode::Char('z').into());
    assert!(app.editor.is_empty());

    // Opening the thread that is already highlighted reads it.
    while commands.try_recv().is_ok() {}
    let at = find(&text, "Build Full");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), at);
    assert!(commands.try_iter().any(|c| matches!(
        c,
        Command::Thread {
            action: ThreadAction::MarkRead,
            ..
        }
    )));
    let text = screen(&mut app, &mut terminal);
    assert!(
        text.contains("Sonnet 5.5") && !text.contains("Settled"),
        "{text}"
    );

    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        find(&text, "←"),
    );
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("Settled"), "{text}");

    // The keyboard moves the highlight without opening or reading anything.
    while commands.try_recv().is_ok() {}
    app.key(KeyCode::Down.into());
    assert!(app.list_shown());
    assert!(!commands.try_iter().any(|c| matches!(
        c,
        Command::Thread {
            action: ThreadAction::MarkRead,
            ..
        }
    )));
    app.key(KeyCode::Enter.into());
    assert!(!app.list_shown());

    // Widening brings both back, and narrowing again stays in the chat.
    let text = screen(&mut app, &mut large());
    assert!(
        text.contains("Settled") && text.contains('◧') && !text.contains('←'),
        "{text}"
    );
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains('←') && !text.contains("Settled"), "{text}");

    // Even a very narrow composer keeps its send button.
    let mut tiny = Terminal::new(TestBackend::new(40, 24)).unwrap();
    let text = screen(&mut app, &mut tiny);
    assert!(text.contains('↑'), "{text}");
}

#[test]
fn another_machine_has_its_own_projects_models_and_folders() {
    let (mut app, commands) = sample();
    let mut terminal = large();
    let machine = |key: &str, label: &str| Environment {
        key: key.into(),
        label: label.into(),
        connected: true,
        ..Default::default()
    };
    app.event(Event::Environments(vec![
        machine("", "ESH"),
        machine("h", "homelab"),
    ]));
    let project = |id: &str, environment: &str, title: &str| Project {
        id: id.into(),
        environment: environment.into(),
        title: title.into(),
        root: "/srv/site".into(),
        default_model: None,
    };
    app.event(Event::Projects(vec![
        project("p", "", "t1code"),
        project("r", "h", "site"),
    ]));
    let sent = |commands: &Receiver<Command>| commands.try_iter().collect::<Vec<_>>();

    app.run(Act::PickProject);
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("homelab · /srv/site"), "{text}");
    app.overlays.clear();
    sent(&commands);

    // A draft there moves the focus, and takes a model that machine has.
    app.run(Act::NewThreadIn("r".into()));
    assert!(
        sent(&commands)
            .iter()
            .any(|c| matches!(c, Command::Focus(key) if key == "h"))
    );
    app.event(Event::Providers(vec![Provider {
        instance_id: "codex".into(),
        name: "Codex".into(),
        models: vec![Model {
            slug: "gpt".into(),
            name: "GPT there".into(),
            options: vec![],
        }],
        ..Default::default()
    }]));
    let text = screen(&mut app, &mut terminal);
    assert!(
        text.contains("GPT there") && text.contains("site (homelab)"),
        "{text}"
    );

    // Adding a project asks which machine, then walks that machine's folders.
    app.run(Act::AddProject);
    let text = screen(&mut app, &mut terminal);
    assert!(
        text.contains("Add a project on") && text.contains("homelab"),
        "{text}"
    );
    app.overlays.clear();
    sent(&commands);
    app.run(Act::AddProjectOn("h".into()));
    let req = sent(&commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Query {
                req,
                query: Query::BrowseFolders { path },
            } if path == "~/" => Some(req),
            _ => None,
        })
        .expect("asks the machine for its folders");
    app.event(Event::Reply {
        req,
        result: Ok(Reply::Folders {
            path: "/home/me".into(),
            folders: vec![
                ("code".into(), "/home/me/code".into()),
                (".cache".into(), "/home/me/.cache".into()),
            ],
        }),
    });
    let text = screen(&mut app, &mut terminal);
    assert!(
        text.contains("homelab · /home/me") && text.contains("code/") && !text.contains(".cache"),
        "{text}"
    );
    app.key(KeyCode::Enter.into());
    assert!(
        sent(&commands)
            .iter()
            .any(|c| matches!(c, Command::AddProject { path } if path == "/home/me"))
    );

    // The machines list offers both ways of adding one.
    app.run(Act::Environments);
    let text = screen(&mut app, &mut terminal);
    assert!(
        text.contains("over SSH") && text.contains("pairing link"),
        "{text}"
    );
}

#[test]
fn search_shows_results_as_it_is_typed() {
    let (mut app, commands) = sample();
    let mut terminal = large();
    let asked = |commands: &Receiver<Command>| {
        commands.try_iter().find_map(|c| match c {
            Command::Query {
                req,
                query: Query::SearchThreads { text },
            } => Some((req, text)),
            _ => None,
        })
    };
    let hit = |title: &str| {
        Ok(Reply::Threads(vec![SearchHit {
            thread_id: "a".into(),
            title: title.into(),
            snippet: String::new(),
        }]))
    };
    app.run(Act::Search);
    let (req, text) = asked(&commands).expect("lists threads on opening");
    assert_eq!(text, "");
    // Typed while the first answer is still due: asked once it arrives.
    app.key(KeyCode::Char('z').into());
    app.tick();
    assert!(asked(&commands).is_none());
    app.event(Event::Reply {
        req,
        result: hit("Recent one"),
    });
    let (req, text) = asked(&commands).expect("asks for the new text");
    assert_eq!(text, "z");
    app.event(Event::Reply {
        req,
        result: hit("Matched in a message"),
    });
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("Matched in a message"), "{text}");
}

#[test]
fn code_blocks_copy_and_run_in_the_thread_terminal() {
    let (mut app, commands) = sample();
    let mut terminal = large();
    app.event(Event::Thread(Box::new(ThreadView {
        thread_id: "a".into(),
        summary: thread("a", "Build", false),
        items: vec![Item {
            id: "m".into(),
            kind: ItemKind::Assistant {
                text: "Run:\n\n```bash\necho one\n```\n\n```rs\nfn x() {}\n```".into(),
                streaming: false,
            },
            ..Default::default()
        }],
        ..Default::default()
    })));
    let text = screen(&mut app, &mut terminal);
    assert_eq!(text.matches("⧉ Copy").count(), 2, "{text}");
    assert_eq!(text.matches("▷ Run").count(), 1, "{text}");
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        find(&text, "⧉ Copy"),
    );
    assert!(app.clipboard.is_some());
    while commands.try_recv().is_ok() {}
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        find(&text, "▷ Run"),
    );
    assert!(app.terminal_open());
    // Nothing is typed until the shell has arrived.
    screen(&mut app, &mut terminal);
    let writes = |commands: &Receiver<Command>| {
        commands
            .try_iter()
            .filter_map(|c| match c {
                Command::Terminal {
                    terminal_id,
                    action: TerminalAction::Write(data),
                    ..
                } => Some((terminal_id, data)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(writes(&commands).is_empty());
    app.event(Event::Terminal {
        thread_id: "a".into(),
        terminal_id: DEFAULT_TERMINAL_ID.into(),
        update: TerminalUpdate::Snapshot(TerminalSnapshot {
            history: "$ ".into(),
            status: TerminalStatus::Running,
            exit_code: None,
            exit_signal: None,
            error: None,
            cols: Some(80),
            rows: Some(10),
        }),
    });
    let data: String = writes(&commands).into_iter().map(|w| w.1).collect();
    assert_eq!(data, "echo one\r");
}

#[test]
fn a_secret_request_gets_a_masked_input() {
    use e3_core::{InputRequest, RequestAnswer, RequestKind, SecretField};
    let (mut app, commands) = sample();
    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    app.view.as_mut().unwrap().requests = vec![InputRequest {
        id: "item".into(),
        kind: RequestKind::Secret {
            label: "Sudo password".into(),
            reason: "Install a package".into(),
            url: None,
            file: true,
            fields: vec![SecretField {
                name: String::new(),
                label: "Sudo password".into(),
                placeholder: "password".into(),
                secret: true,
            }],
        },
    }];
    app.sync_form();
    let shown = screen(&mut app, &mut terminal);
    assert!(
        shown.contains("Sudo password") && shown.contains("Save securely"),
        "{shown}"
    );
    for c in "hunter2".chars() {
        app.key(KeyCode::Char(c).into());
    }
    let shown = screen(&mut app, &mut terminal);
    assert!(
        shown.contains("•••••••") && !shown.contains("hunter2"),
        "{shown}"
    );
    app.key(KeyCode::Esc.into());
    assert!(screen(&mut app, &mut terminal).contains("click here to answer"));
    app.press(crate::app::Press::Reveal);
    app.form.as_mut().unwrap().hidden = false;
    assert!(screen(&mut app, &mut terminal).contains("hunter2"));
    app.key(KeyCode::Enter.into());
    let sent: Vec<_> = commands.try_iter().collect();
    assert!(
        format!("{sent:?}").contains("Request") && !format!("{sent:?}").contains("hunter2"),
        "{sent:?}"
    );
    let _ = RequestAnswer::DeclineSecret;
}

#[test]
fn thread_switcher_preselects_the_open_chat() {
    let (mut app, _) = sample();
    app.sidebar
        .active
        .insert(0, thread("other", "Other chat", false));
    app.run(Act::Switcher);
    assert!(matches!(
        app.overlays.last(),
        Some(Overlay::Picker { cursor: 1, .. })
    ));
    app.key(KeyCode::Enter.into());
    assert_eq!(app.selected.as_deref(), Some("a"));
}

#[test]
fn thread_switcher_shows_live_running_status() {
    let (mut app, _) = sample();
    app.run(Act::Switcher);
    let mut terminal = large();
    let show = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
        let text = screen(app, terminal);
        let line = text
            .lines()
            .find(|line| {
                line.contains("Build Full Terminal Chat Client")
                    && line.contains("t1code")
                    && !line.contains('/')
            })
            .unwrap()
            .to_owned();
        let title = line.find("Build Full").unwrap();
        (line.contains('●'), line[..title].chars().count())
    };
    let (running, column) = show(&mut app, &mut terminal);
    assert!(!running);
    app.sidebar.active[0].status = ThreadStatus::Working;
    // The dot takes the check mark's column: the title does not move.
    assert_eq!(show(&mut app, &mut terminal), (true, column));
    app.sidebar.active[0].status = ThreadStatus::Idle;
    assert_eq!(show(&mut app, &mut terminal), (false, column));
}

#[test]
fn play_resumes_a_usage_limited_thread_only_after_reset_with_an_empty_composer() {
    let (mut app, commands) = sample();
    let mut terminal = large();
    app.sidebar.active[0].status = ThreadStatus::Failed;
    let mut view = app.view.clone().unwrap();
    let now = crate::app::now_ms();
    view.usage_limit_resume = Some(UsageLimitResume {
        run_id: "limited".into(),
        resets_at: now + 60_000,
        held_queue: true,
    });
    app.event(Event::Thread(Box::new(view.clone())));
    assert!(!screen(&mut app, &mut terminal).contains("▶"));
    view.usage_limit_resume.as_mut().unwrap().resets_at = now - 1;
    app.event(Event::Thread(Box::new(view)));
    app.paste("continue");
    assert!(!screen(&mut app, &mut terminal).contains("▶"));
    app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    let text = screen(&mut app, &mut terminal);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        find(&text, "▶"),
    );
    assert!(commands.try_iter().any(|command| matches!(command,
        Command::Thread { thread_id, action: ThreadAction::ResumeLimitedRun { run_id, held_queue: true } }
        if thread_id == "a" && run_id == "limited"
    )));
}
