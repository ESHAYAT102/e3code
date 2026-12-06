//! The main screen: sidebar, header, transcript and composer. Nothing here sets a background.
use crate::anim;
use crate::app::{Act, App, Context, Hit};
use crate::markdown;
use crate::text::{
    clock_time, code_ranges, one_line, relative_time, sanitize, tokens, truncate, width, wrap,
};
use crate::theme::Theme;
use crate::timeline::{self, Row as Entry};
use e3_core::*;
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};

/// The sidebar's configured width, kept wide enough to read and narrow enough to leave
/// room for the chat.
pub fn sidebar_width(wanted: u16, screen: u16) -> u16 {
    const MIN: u16 = 26;
    const CHAT: u16 = 50;
    wanted.clamp(MIN, screen.saturating_sub(CHAT).max(MIN))
}

// Only the newest rows are laid out; `ctrl+u` asks the server for older history.
const MAX_ITEMS: usize = 400;

pub fn runtime_label(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::ApprovalRequired => "Supervised",
        RuntimeMode::AutoAcceptEdits => "Auto-accept edits",
        RuntimeMode::Auto => "Auto",
        RuntimeMode::FullAccess => "Full access",
    }
}

pub fn plain_item(item: &Item) -> String {
    match &item.kind {
        ItemKind::User { segments, .. } => segments
            .iter()
            .map(|s| match s {
                Segment::Text(t) => t.clone(),
                Segment::Citation { quote, .. } => format!("> {quote}\n"),
                Segment::Chip(label) => format!("[{label}]"),
            })
            .collect(),
        ItemKind::Assistant { text, .. } | ItemKind::Reasoning { text } => text.clone(),
        ItemKind::Command { input, output, .. } => format!("$ {input}\n{output}"),
        ItemKind::FileChange { path, diff, .. } => format!("{path}\n{diff}"),
        ItemKind::Tool { label, detail } => format!("{label}\n{detail}"),
        ItemKind::Todo { steps } => steps.iter().map(|s| format!("- {}\n", s.0)).collect(),
        ItemKind::Plan { markdown } => markdown.clone(),
        ItemKind::Error { message } | ItemKind::Notice { message } => message.clone(),
        ItemKind::Subagent(subagent) => subagent.title.clone(),
        ItemKind::ContextHandoff { from, to } => {
            handoff_label("Context handoff", from, to, |selection| {
                if selection.model.is_empty() {
                    selection.instance_id.clone()
                } else {
                    selection.model.clone()
                }
            })
        }
        ItemKind::ModelSwitch { from, to } => {
            format!("Model changed · {} → {}", from.model, to.model)
        }
        ItemKind::Divider => String::new(),
    }
}

pub fn plain_transcript(view: &ThreadView) -> String {
    view.items
        .iter()
        .filter_map(|i| match i.kind {
            ItemKind::User { .. } => Some(format!("## User\n\n{}", plain_item(i))),
            ItemKind::Assistant { .. } => Some(format!("## Assistant\n\n{}", plain_item(i))),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn diff_lines(diff: &str, theme: &Theme) -> Vec<Line<'static>> {
    sanitize(diff)
        .lines()
        .map(|line| {
            let style = if line.starts_with("diff --git") {
                theme.accent().add_modifier(Modifier::BOLD)
            } else if line.starts_with("@@") {
                theme.color(theme.blue)
            } else if line.starts_with('+') {
                theme.color(theme.green)
            } else if line.starts_with('-') {
                theme.color(theme.red)
            } else {
                theme.muted()
            };
            Line::styled(line.to_string(), style)
        })
        .collect()
}

pub(crate) fn hit(app: &mut App, rect: Rect, left: Option<Act>, right: Option<Context>) {
    app.hits.push(Hit { rect, left, right });
}

fn put(frame: &mut Frame, rect: Rect, line: Line) {
    let rect = rect.intersection(frame.area());
    frame.render_widget(Paragraph::new(line), rect);
}

/// Draws a clickable label and returns the column after it.
fn button(
    frame: &mut Frame,
    app: &mut App,
    x: u16,
    y: u16,
    spans: Vec<Span<'static>>,
    act: Act,
) -> u16 {
    let line = Line::from(spans);
    let rect = Rect::new(x, y, line.width() as u16, 1).intersection(frame.area());
    let hovered = rect.contains(app.mouse) && app.overlays.is_empty();
    let line = if hovered {
        line.style(Style::new().add_modifier(Modifier::UNDERLINED))
    } else {
        line
    };
    put(frame, rect, line);
    hit(app, rect, Some(act), None);
    x + rect.width
}

pub fn badge(theme: &Theme, name: &str) -> Span<'static> {
    let words: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let initials: String = match words.as_slice() {
        [first, second, ..] => first
            .chars()
            .take(1)
            .chain(second.chars().take(1))
            .collect(),
        [only] => only.chars().take(2).collect(),
        [] => "··".into(),
    };
    let colors = [
        theme.accent,
        theme.green,
        theme.blue,
        theme.yellow,
        theme.orange,
    ];
    let hash = name
        .bytes()
        .fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(b.into()));
    Span::styled(
        initials.to_uppercase(),
        theme
            .color(colors[hash % colors.len()])
            .add_modifier(Modifier::BOLD),
    )
}

pub fn provider_mark(app: &App, instance: &str) -> Span<'static> {
    let theme = &app.theme;
    let driver = app
        .provider(instance)
        .map_or(instance, |p| p.driver.as_str())
        .to_lowercase();
    if driver.contains("claude") {
        Span::styled("✻", theme.color(theme.orange))
    } else if driver.contains("codex") {
        Span::styled("❂", theme.text())
    } else {
        Span::styled("◇", theme.muted())
    }
}

/// Below this many columns the sidebar and the chat take turns at the whole window.
const NARROW: u16 = 100;

pub fn draw(frame: &mut Frame, app: &mut App) {
    app.hits.clear();
    let area = frame.area();
    app.narrow = area.width < NARROW;
    if !app.narrow {
        // Narrowing a wide window stays with the chat that was on screen.
        app.listing = false;
    } else if !app.listing {
        app.sidebar_focus = false;
    }
    let list = app.list_shown();
    let fits = area.height >= 12 && area.width >= 20;
    app.side = if !fits {
        0
    } else if list {
        area.width
    } else if !app.narrow && app.config.sidebar {
        sidebar_width(app.config.sidebar_width, area.width)
    } else {
        0
    };
    app.screen_width = area.width;
    app.rendered.area = Rect::default();
    app.terminal.area = Rect::default();
    app.files.area = Rect::default();
    let files = fits && !list && app.files.open;
    let remaining = area.width - app.side;
    if files && remaining < 66 {
        crate::file_pane::draw(frame, app, area);
        crate::popup::draw(frame, app);
        return;
    }
    if app.side > 0 {
        sidebar(frame, app, Rect::new(0, 0, app.side, area.height));
    }
    let files_width = if files {
        (remaining / 2).clamp(30, 62)
    } else {
        0
    };
    let main = Rect::new(app.side, 0, remaining - files_width, area.height);
    if !fits || (!list && main.width < 20) {
        put(frame, main, Line::raw("Make the terminal larger."));
    } else if !list {
        main_pane(frame, app, main);
    }
    if files {
        crate::file_pane::draw(
            frame,
            app,
            Rect::new(main.right(), area.y, files_width, area.height),
        );
    }
    crate::popup::draw(frame, app);
}

// ---- sidebar ----

enum Row {
    Card(ThreadSummary),
    Header(&'static str, usize, bool, Act),
    Short(ThreadSummary),
    Gap,
}

impl Row {
    fn height(&self) -> u16 {
        match self {
            Row::Card(_) => 5,
            Row::Header(..) | Row::Short(_) => 2,
            Row::Gap => 1,
        }
    }
}

fn sidebar(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme.clone();
    let name = Line::from(vec![
        Span::styled("E3", theme.bold()),
        Span::styled(" Code", theme.muted()),
    ]);
    // A narrow window's list has nothing beside it: no edge to drag, nothing to toggle.
    let inner_width = if app.narrow {
        put(frame, Rect::new(2, 0, 14, 1), name);
        area.width
    } else {
        // The edge lights up under the mouse to show that it can be dragged.
        let grabbed = app.resizing || (app.overlays.is_empty() && app.mouse.x == area.right() - 1);
        let edge = if grabbed { theme.accent } else { theme.border };
        frame.render_widget(
            Block::new()
                .borders(Borders::RIGHT)
                .border_style(theme.color(edge)),
            area,
        );
        let toggle = vec![Span::styled("◧ ", theme.muted())];
        let x = button(frame, app, 1, 0, toggle, Act::ToggleSidebar);
        put(frame, Rect::new(x + 1, 0, 14, 1), name);
        area.width - 1
    };
    let muted = |text: &'static str| vec![Span::styled(text, theme.muted())];
    button(frame, app, 1, 2, muted("⌕ Search"), Act::Search);
    button(
        frame,
        app,
        inner_width - 8,
        2,
        muted(" ▭ "),
        Act::ProjectMenu,
    );
    button(frame, app, inner_width - 4, 2, muted(" ✎ "), Act::NewThread);

    let footer = area.height - 1;
    let mut x = 1;
    for (glyph, act) in [
        (" ⚙ ", Act::Settings),
        (" ⑂ ", Act::PullRequests),
        (" ▥ ", Act::Usage),
        (" ⌘ ", Act::Palette),
    ] {
        x = button(frame, app, x, footer, muted(glyph), act) + 1;
    }
    let (label, color) = if app.connected {
        ("↻ ", theme.muted)
    } else {
        ("↻ offline ", theme.red)
    };
    let at = inner_width.saturating_sub(width(label) as u16 + 1);
    button(
        frame,
        app,
        at,
        footer,
        vec![Span::styled(label, theme.color(color))],
        Act::Reconnect,
    );

    let mut rows: Vec<Row> = Vec::new();
    rows.extend(
        app.in_scope(&app.sidebar.pinned)
            .chain(app.in_scope(&app.sidebar.active))
            .cloned()
            .map(Row::Card),
    );
    let mut tail: Vec<Row> = Vec::new();
    let snoozed: Vec<_> = app.in_scope(&app.sidebar.snoozed).cloned().collect();
    if !snoozed.is_empty() {
        tail.push(Row::Header(
            "Snoozed",
            snoozed.len(),
            app.snoozed_open,
            Act::ToggleSnoozed,
        ));
        if app.snoozed_open {
            tail.extend(snoozed.into_iter().map(Row::Short));
        }
    }
    let settled: Vec<_> = app.in_scope(&app.sidebar.settled).cloned().collect();
    if !settled.is_empty() {
        let open = app.config.settled_open;
        tail.push(Row::Header(
            "Settled",
            settled.len(),
            open,
            Act::ToggleSettled,
        ));
        if open {
            tail.extend(settled.into_iter().map(Row::Short));
        }
    }
    let top = 4;
    let bottom = footer - 1;
    let used: u16 = rows
        .iter()
        .chain(&tail)
        .map(Row::height)
        .fold(0, u16::saturating_add);
    // Settled threads rest against the bottom while everything fits.
    for _ in used..bottom.saturating_sub(top) {
        rows.push(Row::Gap);
    }
    rows.extend(tail);
    app.sidebar_scroll = app.sidebar_scroll.min(rows.len().saturating_sub(1));
    if std::mem::take(&mut app.reveal)
        && let Some(at) = rows.iter().position(|row| {
            matches!(row, Row::Card(t) | Row::Short(t) if app.selected.as_ref() == Some(&t.id))
        })
    {
        app.sidebar_scroll = app.sidebar_scroll.min(at);
        let room = (bottom + 1).saturating_sub(top);
        while app.sidebar_scroll < at
            && rows[app.sidebar_scroll..=at]
                .iter()
                .map(Row::height)
                .sum::<u16>()
                > room
        {
            app.sidebar_scroll += 1;
        }
    }
    let mut y = top;
    for row in rows.iter().skip(app.sidebar_scroll) {
        let h = row.height();
        if y + h > bottom + 1 {
            break;
        }
        match row {
            Row::Card(t) => card(frame, app, t, Rect::new(0, y, inner_width, h)),
            Row::Short(t) => short(frame, app, t, Rect::new(0, y, inner_width, 1)),
            Row::Header(label, count, open, act) => {
                let rect = Rect::new(2, y, inner_width - 4, 1);
                let right = format!("{count} {}", if *open { "⌄" } else { "›" });
                let gap = usize::from(rect.width).saturating_sub(width(label) + width(&right));
                let text = format!("{label}{}{right}", " ".repeat(gap));
                put(frame, rect, Line::styled(text, theme.muted()));
                hit(app, rect, Some(act.clone()), None);
            }
            Row::Gap => {}
        }
        y += h;
    }
}

pub(crate) fn status_mark(theme: &Theme, t: &ThreadSummary) -> Option<Span<'static>> {
    let (text, color) = match t.status {
        ThreadStatus::Working => ("● Working", theme.blue),
        ThreadStatus::Queued => ("◌ Queued", theme.muted),
        ThreadStatus::NeedsApproval => ("◆ Approval", theme.yellow),
        ThreadStatus::NeedsInput => ("◆ Input", theme.accent),
        ThreadStatus::Failed => ("✕ Failed", theme.red),
        ThreadStatus::Idle if t.unread => ("● Done", theme.green),
        ThreadStatus::Idle => return None,
    };
    Some(Span::styled(text, theme.color(color)))
}

fn card(frame: &mut Frame, app: &mut App, t: &ThreadSummary, rect: Rect) {
    let theme = app.theme.clone();
    let selected = app.pending.is_none() && app.selected.as_deref() == Some(t.id.as_str());
    let hovered = rect.contains(app.mouse) && app.overlays.is_empty();
    // Selection is an outline, not a fill: the terminal's own background stays.
    if selected || hovered {
        let color = match (selected, app.sidebar_focus) {
            (true, true) => theme.text,
            (true, false) => theme.accent,
            _ => theme.border,
        };
        frame.render_widget(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(theme.color(color)),
            rect,
        );
    }
    let inner = Rect::new(rect.x + 2, rect.y + 1, rect.width - 4, 3);
    let w = usize::from(inner.width);
    let project = app
        .project(&t.project_id)
        .map(|p| sanitize(&p.title))
        .unwrap_or_default();
    let right = status_mark(&theme, t).unwrap_or_else(|| {
        Span::styled(
            relative_time(t.activity_at, crate::app::now_ms()),
            theme.muted(),
        )
    });
    let name = truncate(&project, w.saturating_sub(right.width() + 5));
    let mark = badge(&theme, &project);
    let gap = w.saturating_sub(width(&name) + right.width() + mark.width() + 1);
    let first = vec![
        mark,
        Span::raw(" "),
        Span::styled(name, theme.muted()),
        Span::raw(" ".repeat(gap)),
        right,
    ];
    put(frame, Rect { height: 1, ..inner }, Line::from(first));
    let pin = if t.pinned { "⌃ " } else { "" };
    let style = if selected || t.unread {
        theme.bold()
    } else {
        theme.text()
    };
    put(
        frame,
        Rect::new(inner.x, inner.y + 1, inner.width, 1),
        Line::styled(one_line(&format!("{pin}{}", t.title), w), style),
    );
    let host = format!(
        "▭ {}",
        one_line(
            &sanitize(app.host_label(&t.project_id)),
            w.saturating_sub(8)
        )
    );
    let gap = w.saturating_sub(width(&host) + 1);
    let provider = provider_mark(app, &t.model.instance_id);
    put(
        frame,
        Rect::new(inner.x, inner.y + 2, inner.width, 1),
        Line::from(vec![
            Span::styled(host, theme.muted()),
            Span::raw(" ".repeat(gap)),
            provider,
        ]),
    );
    hit(
        app,
        rect,
        Some(Act::Select(t.id.clone())),
        Some(Context::Thread(t.id.clone())),
    );
    if hovered {
        let x = rect.right().saturating_sub(10);
        let settle = Act::Thread(t.id.clone(), ThreadAction::Settle);
        button(
            frame,
            app,
            x,
            rect.y,
            vec![Span::styled(" ✓ ", theme.color(theme.green))],
            settle,
        );
        let menu = Act::ThreadMenu(t.id.clone());
        button(
            frame,
            app,
            x + 4,
            rect.y,
            vec![Span::styled(" ⋯ ", theme.text())],
            menu,
        );
    }
}

fn short(frame: &mut Frame, app: &mut App, t: &ThreadSummary, rect: Rect) {
    let theme = app.theme.clone();
    let selected = app.pending.is_none() && app.selected.as_deref() == Some(t.id.as_str());
    let hovered = rect.contains(app.mouse) && app.overlays.is_empty();
    let project = app
        .project(&t.project_id)
        .map(|p| sanitize(&p.title))
        .unwrap_or_default();
    let w = usize::from(rect.width.saturating_sub(4));
    // The hover button takes the time's place, so none of the time shows around it.
    let time = if hovered {
        " ".repeat(4)
    } else {
        relative_time(t.activity_at, crate::app::now_ms())
    };
    let title = one_line(&t.title, w.saturating_sub(width(&time) + 5));
    let mut mark = badge(&theme, &project);
    mark.style = theme.faint();
    let gap = w.saturating_sub(width(&title) + width(&time) + mark.width() + 1);
    let style = if selected {
        theme.bold()
    } else {
        theme.muted()
    };
    put(
        frame,
        Rect::new(rect.x + 1, rect.y, rect.width - 1, 1),
        Line::from(vec![
            Span::styled(if selected { "▌" } else { " " }, theme.accent()),
            mark,
            Span::raw(" "),
            Span::styled(title, style),
            Span::raw(" ".repeat(gap)),
            Span::styled(time, theme.faint()),
        ]),
    );
    hit(
        app,
        rect,
        Some(Act::Select(t.id.clone())),
        Some(Context::Thread(t.id.clone())),
    );
    if hovered {
        let action = if t.settled {
            ThreadAction::Unsettle
        } else {
            ThreadAction::Unsnooze
        };
        let x = rect.right().saturating_sub(4);
        let act = Act::Thread(t.id.clone(), action);
        button(
            frame,
            app,
            x,
            rect.y,
            vec![Span::styled(" ↺ ", theme.accent())],
            act,
        );
    }
}

// ---- main pane ----

fn main_pane(frame: &mut Frame, app: &mut App, mut area: Rect) {
    header(frame, app, Rect { height: 1, ..area });
    // The terminal takes the bottom of the pane; the chat lays itself out above it.
    app.terminal.area = Rect::default();
    if app.terminal_open() && area.height >= 18 {
        let height = (area.height * 2 / 5).clamp(8, area.height - 12);
        area.height -= height;
        let pane = Rect::new(area.x, area.bottom(), area.width, height);
        crate::terminal::draw(frame, app, pane);
    }
    let column = area.width.saturating_sub(4).min(110);
    let x = area.x + (area.width - column) / 2;
    let hero = app.pending.is_some();

    let (rows, _) = app.editor.layout(usize::from(column.saturating_sub(4)));
    let chips = u16::from(
        app.attachments.iter().any(|a| !app.is_inline(a))
            || !app.citations.is_empty()
            || !app.responses.is_empty(),
    );
    // Top border, text, chips, spacer, controls, bottom border.
    let form = app.form_shown() && !hero;
    let height = if form {
        crate::request_card::height(app, column).min(area.height.saturating_sub(4))
    } else {
        (rows.len() as u16).clamp(1, 8) + chips + 4
    };
    let lowest = area.bottom().saturating_sub(height + 1);
    let composer_y = if hero {
        (area.y + area.height / 2).min(lowest)
    } else {
        lowest
    };
    let composer_rect = Rect::new(x, composer_y.max(area.y + 2), column, height);

    if hero {
        draw_hero(
            frame,
            app,
            Rect::new(x, area.y, column, composer_rect.y - area.y),
        );
    } else {
        let docked = docked_lines(app, usize::from(column));
        let room = composer_rect.y.saturating_sub(area.y + 5);
        let docked_height = (docked.len() as u16).min(room);
        let top = area.y + 2;
        let waiting = app.view().map_or(0, |v| v.subagents.len().min(4)) as u16;
        let waiting = waiting.min(room.saturating_sub(docked_height));
        let transcript_height = composer_rect
            .y
            .saturating_sub(top + docked_height + waiting + 1);
        transcript(frame, app, Rect::new(x, top, column, transcript_height));
        let first = composer_rect.y.saturating_sub(docked_height);
        let banners = Rect::new(x, first.saturating_sub(waiting), column, waiting);
        waiting_banners(frame, app, banners);
        for (y, (line, act)) in (first..).zip(docked.into_iter().take(docked_height.into())) {
            let rect = Rect::new(x, y, column, 1);
            put(frame, rect, line);
            if let Some(act) = act {
                hit(app, rect, Some(act), None);
            }
        }
    }
    if form {
        crate::request_card::draw(frame, app, composer_rect);
    } else {
        composer(frame, app, composer_rect, chips > 0);
    }
    status(frame, app, Rect::new(x, area.bottom() - 1, column, 1));
    if let Some(last) = app
        .selection
        .filter(|s| !s.dragging && !s.is_empty())
        .map(|s| s.range().1.line)
    {
        selection_toolbar(frame, app, last);
    }
    completion(frame, app, composer_rect);
}

fn header(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme.clone();
    let mut x = area.x + 2;
    if area.x == 0 {
        let glyph = if app.narrow { "← " } else { "◧ " };
        let spans = vec![Span::styled(glyph, theme.muted())];
        x = button(frame, app, x, area.y, spans, Act::ToggleSidebar) + 1;
    }
    if let Some((id, name)) = app.current_project().map(|p| {
        let title = sanitize(&p.title);
        let name = match app.remote_label(&p.id) {
            Some(host) => format!("{title} ({host})"),
            None => title,
        };
        (p.id.clone(), name)
    }) {
        let start = x;
        let spans = vec![
            badge(&theme, &name),
            Span::styled(format!(" {name}"), theme.muted()),
        ];
        x = button(frame, app, x, area.y, spans, Act::PickProject);
        let rect = Rect::new(start, area.y, x - start, 1);
        hit(
            app,
            rect,
            Some(Act::PickProject),
            Some(Context::Project(id)),
        );
        put(
            frame,
            Rect::new(x, area.y, 3, 1),
            Line::styled(" / ", theme.faint()),
        );
        x += 3;
    }
    let thread = app.current().map(|t| (t.id.clone(), t.title.clone()));
    let title = thread
        .as_ref()
        .map_or("New thread".to_string(), |t| t.1.clone());
    let room = area.right().saturating_sub(x + 20);
    let title = one_line(&title, room.into());
    let rect = Rect::new(x, area.y, width(&title) as u16, 1);
    put(frame, rect, Line::styled(title, theme.bold()));
    if let Some((id, _)) = thread {
        hit(
            app,
            rect,
            Some(Act::RenameThread(id.clone())),
            Some(Context::Thread(id)),
        );
        let mut x = area.right().saturating_sub(17);
        for (glyph, act) in [
            (" ≡ ", Act::Diff),
            (" ⬓ ", Act::ToggleTerminal),
            (" ◨ ", Act::ToggleFiles),
            (" ⋯ ", Act::Palette),
        ] {
            let spans = vec![Span::styled(glyph, theme.muted())];
            x = button(frame, app, x, area.y, spans, act) + 1;
        }
    }
}

fn draw_hero(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme.clone();
    if area.height < 5 {
        return;
    }
    let y = area.bottom() - 4;
    let name = app
        .current_project()
        .map(|p| one_line(&p.title, 40))
        .unwrap_or_default();
    let line = Line::from(vec![
        Span::styled("What should we build in ", theme.text()),
        Span::styled(name, theme.bold()),
        Span::styled("?", theme.text()),
    ]);
    let w = line.width() as u16;
    put(
        frame,
        Rect::new(area.x + area.width.saturating_sub(w) / 2, y, w, 1),
        line,
    );
    let sub = "or pick another project";
    let at = area.x + area.width.saturating_sub(width(sub) as u16) / 2;
    button(
        frame,
        app,
        at,
        y + 2,
        vec![Span::styled(sub, theme.muted())],
        Act::PickProject,
    );
}

/// "Waiting · title 7m 54s  Details  Stop", one per running subagent.
fn waiting_banners(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme.clone();
    let running = app.view().map(|v| v.subagents.clone()).unwrap_or_default();
    for (y, subagent) in (area.y..area.bottom()).zip(running) {
        let time = elapsed(&subagent);
        let room = usize::from(area.width).saturating_sub(width(&time) + 30);
        let line = Line::from(vec![
            anim::waiting(&theme),
            Span::styled("Waiting · ", theme.faint()),
            Span::styled(one_line(&subagent.title, room.max(8)), theme.faint()),
            Span::styled(format!("   {time}   "), theme.faint()),
        ]);
        let mut x = area.x + line.width() as u16;
        put(frame, Rect::new(area.x, y, area.width, 1), line);
        let Some(thread_id) = subagent.thread_id else {
            continue;
        };
        let details = vec![Span::styled("Details", theme.muted())];
        x = button(frame, app, x, y, details, Act::Select(thread_id.clone())) + 3;
        let stop = vec![Span::styled("Stop", theme.faint())];
        let act = Act::Thread(thread_id, ThreadAction::Interrupt);
        button(frame, app, x, y, stop, act);
    }
}

/// Approvals, questions and queued messages, pinned above the composer.
fn docked_lines(app: &App, max: usize) -> Vec<(Line<'static>, Option<Act>)> {
    let theme = &app.theme;
    let mut out: Vec<(Line<'static>, Option<Act>)> = Vec::new();
    let Some(view) = app.view() else { return out };
    let plain = |out: &mut Vec<(Line<'static>, Option<Act>)>, text: &str, style, limit| {
        let lines = wrap(&[(sanitize(text), style)], max, "");
        out.extend(lines.into_iter().take(limit).map(|l| (l, None)));
    };
    if let Some(approval) = view.approvals.first() {
        let head = format!("◆ Approval needed · {}", one_line(&approval.kind, 40));
        out.push((Line::styled(head, theme.color(theme.yellow)), None));
        plain(&mut out, &approval.detail, theme.text(), 8);
        if let Some(reason) = &approval.reason {
            plain(&mut out, reason, theme.muted(), 2);
        }
        for (key, label, decision) in [
            ("y", "Allow once", Decision::Accept),
            ("a", "Allow for this session", Decision::AcceptForSession),
            ("n", "Deny", Decision::Decline),
            ("x", "Cancel turn", Decision::Cancel),
        ] {
            let action = ThreadAction::Respond {
                request_id: approval.request_id.clone(),
                decision,
            };
            let line = Line::from(vec![
                Span::styled(format!("  [{key}] "), theme.accent()),
                Span::styled(label, theme.text()),
            ]);
            out.push((line, Some(Act::Thread(view.thread_id.clone(), action))));
        }
    } else if let Some((request, question)) = app.question() {
        let progress = format!(
            "◆ Question {}/{}",
            app.answers.len() + 1,
            request.questions.len()
        );
        out.push((Line::styled(progress, theme.accent()), None));
        plain(&mut out, &question.question, theme.bold(), 6);
        for (index, (_, label, description)) in question.options.iter().enumerate() {
            let line = Line::from(vec![
                Span::styled(format!("  {}. ", index + 1), theme.accent()),
                Span::styled(one_line(label, 40), theme.text()),
                Span::styled(
                    format!("  {}", one_line(description, max.saturating_sub(50))),
                    theme.muted(),
                ),
            ]);
            out.push((line, None));
        }
        let hint = if question.multi_select {
            "  Type numbers like 1,3 or an answer, then enter"
        } else {
            "  Type a number or an answer, then enter"
        };
        out.push((Line::styled(hint, theme.faint()), None));
    }
    if app.form.as_ref().is_some_and(|form| form.hidden) {
        out.push((
            Line::styled(
                "◆ Input needed · click here to answer",
                theme.color(theme.yellow),
            ),
            Some(Act::FormShow),
        ));
    }
    for queued in view.queued.iter().take(4) {
        let text = format!(
            "↳ Queued  {}",
            one_line(&without_links(&queued.text), max.saturating_sub(14))
        );
        let act = Act::QueueMenu(queued.run_id.clone(), sanitize(&queued.text));
        out.push((Line::styled(text, theme.muted()), Some(act)));
    }
    out
}

/// A step of the running turn, as one line.
fn latest_line(app: &App, item: &Item, more: usize, max: usize) -> Line<'static> {
    let theme = &app.theme;
    let running = item.status == ItemStatus::Running;
    let (mark, label) = match &item.kind {
        ItemKind::Reasoning { text } => {
            let first = text.lines().find(|l| !l.trim().is_empty());
            let first = first.map(|l| l.trim_matches(['*', '#', ' ']));
            ("✦ ", first.unwrap_or("Thinking").to_string())
        }
        ItemKind::Command { input, .. } => {
            let verb = if running { "Running" } else { "Ran" };
            (">_ ", format!("{verb} {}", timeline::program(input)))
        }
        ItemKind::FileChange { path, .. } => {
            let verb = if running { "Editing" } else { "Edited" };
            let name = path.rsplit('/').next().unwrap_or(path);
            ("✎ ", format!("{verb} {name}"))
        }
        ItemKind::Tool { label, .. } => ("⚒ ", short_tool(label).to_string()),
        _ => ("· ", String::new()),
    };
    let color = match item.status {
        ItemStatus::Running => theme.blue,
        ItemStatus::Failed => theme.red,
        ItemStatus::Done => theme.muted,
    };
    let more = if more > 0 {
        format!("  +{more} ›")
    } else {
        String::new()
    };
    let room = max.saturating_sub(width(mark) + width(&more));
    let label = one_line(&label, room);
    let mut spans = if running {
        let mut spans = vec![anim::spinner(theme)];
        spans.extend(anim::shimmer(&label, theme));
        spans
    } else {
        vec![
            Span::styled(mark, theme.color(color)),
            Span::styled(label, theme.muted()),
        ]
    };
    spans.push(Span::styled(more, theme.faint()));
    Line::from(spans)
}

/// `mcp__server__tool` reads as `tool`.
fn short_tool(label: &str) -> &str {
    match label.strip_prefix("mcp__") {
        Some(rest) => rest.rsplit("__").next().unwrap_or(rest),
        None => label,
    }
}

/// Context references travel as `[label](t3-…://…)`; only the label is worth showing.
fn without_links(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("](t3-") {
        let Some(end) = rest[at..].find(')') else {
            break;
        };
        out.push_str(&rest[..=at]);
        rest = &rest[at + end + 1..];
    }
    out + rest
}

fn agent_name(driver: &str) -> &str {
    match driver {
        "codex" => "Codex",
        "claudeAgent" => "Claude",
        "" => "Agent",
        other => other,
    }
}

/// `7m 54s`, up to now while it is still running.
fn elapsed(subagent: &Subagent) -> String {
    let Some(start) = subagent.started_at else {
        return String::new();
    };
    let end = subagent.completed_at.unwrap_or_else(crate::app::now_ms);
    let seconds = ((end - start) / 1000).max(0);
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, seconds / 60 % 60),
    }
}

/// A subagent in the timeline: who is doing what, for how long.
fn subagent_card(app: &App, subagent: &Subagent, max: usize) -> Vec<Line<'static>> {
    let theme = &app.theme;
    let (mark, state, color) = match subagent.status {
        ItemStatus::Running => (anim::spinner(theme), "Running", theme.blue),
        ItemStatus::Done => (
            Span::styled("✓ ", theme.color(theme.green)),
            "Completed",
            theme.muted,
        ),
        ItemStatus::Failed => (
            Span::styled("✕ ", theme.color(theme.red)),
            "Failed",
            theme.red,
        ),
    };
    let time = elapsed(subagent);
    let open = if subagent.thread_id.is_some() {
        " ›"
    } else {
        ""
    };
    let right = format!("{time}{open}");
    let title = one_line(&subagent.title, max.saturating_sub(width(&right) + 4));
    let gap = max.saturating_sub(width(&title) + width(&right) + 2);
    vec![
        Line::from(vec![
            mark,
            Span::styled(title, theme.bold()),
            Span::raw(" ".repeat(gap)),
            Span::styled(right, theme.muted()),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                format!("{} · {state}", agent_name(&subagent.driver)),
                theme.color(color),
            ),
        ]),
    ]
}

fn handoff_label(
    title: &str,
    from: &[ModelSelection],
    to: &ModelSelection,
    name: impl Fn(&ModelSelection) -> String,
) -> String {
    let mut sources: Vec<_> = from
        .iter()
        .map(&name)
        .filter(|name| !name.is_empty())
        .collect();
    let mut seen = std::collections::HashSet::new();
    sources.retain(|name| seen.insert(name.clone()));
    let target = name(to);
    match (sources.is_empty(), target.is_empty()) {
        (false, false) => format!("{title} · {} → {target}", sources.join(", ")),
        (true, false) => format!("{title} · {target}"),
        _ => title.to_owned(),
    }
}

fn handoff_lines(
    app: &App,
    title: &str,
    from: &[ModelSelection],
    to: &ModelSelection,
    max: usize,
) -> Vec<Line<'static>> {
    let label = handoff_label(title, from, to, |selection| {
        if let Some(model) = app.model(selection) {
            model.name.clone()
        } else if !selection.model.is_empty() {
            selection.model.clone()
        } else {
            app.provider(&selection.instance_id).map_or_else(
                || selection.instance_id.clone(),
                |provider| provider.name.clone(),
            )
        }
    });
    centered_rule(&sanitize(&label), max, app.theme.faint())
}

/// `──── label ────` across the whole column, with the label in the middle.
fn centered_rule(label: &str, max: usize, style: Style) -> Vec<Line<'static>> {
    let room = max.saturating_sub(width(label) + 2);
    if room < 4 {
        return wrap(&[(label.to_owned(), style)], max, "")
            .into_iter()
            .map(Line::centered)
            .collect();
    }
    let left = room / 2;
    let text = format!("{} {label} {}", "─".repeat(left), "─".repeat(room - left));
    vec![Line::styled(text, style)]
}

fn item_lines(
    app: &App,
    item: &Item,
    max: usize,
    links: &mut Vec<markdown::Link>,
) -> Vec<Line<'static>> {
    let theme = &app.theme;
    let open = app.expanded.contains(&item.id);
    let mark = match item.status {
        ItemStatus::Running => Span::styled("● ", theme.color(theme.blue)),
        ItemStatus::Done => Span::styled("✓ ", theme.color(theme.green)),
        ItemStatus::Failed => Span::styled("✕ ", theme.color(theme.red)),
    };
    let tool = |label: String, detail: Vec<Line<'static>>| {
        let arrow = match (detail.is_empty(), open) {
            (true, _) => "",
            (false, true) => " ⌄",
            (false, false) => " ›",
        };
        let mut lines = vec![Line::from(vec![
            mark.clone(),
            Span::styled(one_line(&label, max.saturating_sub(4)), theme.muted()),
            Span::styled(arrow, theme.faint()),
        ])];
        if open {
            let skip = detail.len().saturating_sub(200);
            lines.extend(detail.into_iter().skip(skip).map(|mut l| {
                l.spans.insert(0, Span::styled("  │ ", theme.faint()));
                l
            }));
        }
        lines
    };
    let muted = |text: &str| -> Vec<Line<'static>> {
        if text.trim().is_empty() {
            return Vec::new();
        }
        wrap(
            &[(sanitize(text.trim_end()), theme.muted())],
            max.saturating_sub(4),
            "",
        )
    };
    match &item.kind {
        ItemKind::User {
            segments,
            attachments,
        } => {
            let inner_max = max.saturating_sub(8);
            let mut lines = Vec::new();
            let mut prompt_links = Vec::new();
            let mut text = String::new();
            for segment in segments {
                match segment {
                    Segment::Text(t) => text.push_str(t),
                    Segment::Chip(label) => text.push_str(&format!("[{label}]")),
                    Segment::Citation { quote, comment } => {
                        let quoted = format!("❝ {}", one_line(quote, inner_max.saturating_sub(2)));
                        lines.push(Line::styled(
                            quoted,
                            theme.accent().add_modifier(Modifier::ITALIC),
                        ));
                        if let Some(comment) = comment {
                            let note = one_line(comment, inner_max.saturating_sub(4));
                            lines.push(Line::styled(format!("  ↳ {note}"), theme.muted()));
                        }
                    }
                }
            }
            if !text.trim().is_empty() {
                let (text, mentions) = crate::mentions::collapse(&sanitize(text.trim()));
                let mut marked: Vec<_> = crate::mentions::skill_ranges(&text)
                    .into_iter()
                    .chain(
                        mentions
                            .iter()
                            .flat_map(|m| text.match_indices(m.as_str()))
                            .map(|(at, m)| at..at + m.len()),
                    )
                    .map(|r| (r, theme.accent()))
                    .chain(
                        code_ranges(&text)
                            .into_iter()
                            .map(|r| (r, theme.color(theme.yellow))),
                    )
                    .collect();
                marked.sort_by_key(|m| m.0.start);
                let mut pieces = Vec::new();
                let mut end = 0;
                for (range, style) in marked {
                    if range.start >= end {
                        pieces.push((text[end..range.start].to_string(), theme.text(), true));
                        end = range.end;
                        // The colour marks code, so a sent message drops its backticks.
                        let shown = &text[range];
                        let shown = shown
                            .strip_prefix('`')
                            .and_then(|s| s.strip_suffix('`'))
                            .unwrap_or(shown);
                        pieces.push((shown.to_string(), style, false));
                    }
                }
                pieces.push((text[end..].to_string(), theme.text(), true));
                let (body, web_links) = markdown::render_prose(&pieces, inner_max, "", theme);
                prompt_links.extend(web_links.into_iter().map(|mut link| {
                    link.line += lines.len() + 1;
                    link
                }));
                lines.extend(body);
            }
            for name in attachments {
                let name = one_line(name, inner_max.saturating_sub(2));
                lines.push(Line::styled(format!("▤ {name}"), theme.muted()));
            }
            // A right-aligned filled bubble, like the app.
            let inner = lines.iter().map(Line::width).max().unwrap_or(0);
            let pad = " ".repeat(max.saturating_sub(inner + 4));
            links.extend(prompt_links.into_iter().map(|mut link| {
                link.column += pad.len() + 2;
                link
            }));
            let fill = Style::new().bg(theme.bubble);
            let blank = Line::from(vec![
                Span::raw(pad.clone()),
                Span::styled(" ".repeat(inner + 4), fill),
            ]);
            let mut out = vec![blank.clone()];
            for line in lines {
                let rest = " ".repeat(inner - line.width() + 2);
                let mut spans = vec![Span::raw(pad.clone()), Span::styled("  ", fill)];
                let base = line.style.patch(fill);
                spans.extend(
                    line.spans
                        .into_iter()
                        .map(|s| Span::styled(s.content, base.patch(s.style))),
                );
                spans.push(Span::styled(rest, fill));
                out.push(Line::from(spans));
            }
            out.push(blank);
            out
        }
        ItemKind::Assistant { text, .. } => markdown::render(text, max, theme).lines,
        ItemKind::Reasoning { text } => {
            if app.config.reasoning || open {
                muted(text)
                    .into_iter()
                    .map(|l| l.style(Style::new().add_modifier(Modifier::ITALIC)))
                    .collect()
            } else {
                vec![Line::styled("✦ Thought ›", theme.faint())]
            }
        }
        ItemKind::Command {
            input,
            output,
            exit_code,
        } => {
            let code = exit_code
                .filter(|c| *c != 0)
                .map(|c| format!("  (exit {c})"))
                .unwrap_or_default();
            let verb = if item.status == ItemStatus::Running {
                "Running"
            } else {
                "Ran"
            };
            let mut detail = muted(&format!("$ {input}"));
            detail.extend(muted(output));
            tool(format!("{verb} {}{code}", timeline::program(input)), detail)
        }
        ItemKind::FileChange {
            path,
            additions,
            deletions,
            diff,
        } => tool(
            format!("Edited {path}  +{additions} −{deletions}"),
            diff_lines(diff, theme),
        ),
        ItemKind::Tool { label, detail } => tool(short_tool(label).to_string(), muted(detail)),
        ItemKind::Todo { steps } => steps
            .iter()
            .map(|(text, status, done)| {
                let (glyph, style) = match (done, status) {
                    (true, _) => ("☑", theme.faint().add_modifier(Modifier::CROSSED_OUT)),
                    (_, ItemStatus::Running) => ("◐", theme.accent()),
                    _ => ("☐", theme.text()),
                };
                let text = one_line(text, max.saturating_sub(3));
                Line::styled(format!("{glyph} {text}"), style)
            })
            .collect(),
        ItemKind::Plan { markdown: plan } => {
            let body = markdown::render(plan, max.saturating_sub(2), theme);
            links.extend(body.links.into_iter().map(|mut link| {
                link.line += 1;
                link.column += 2;
                link
            }));
            plan_lines(body.lines, theme)
        }
        ItemKind::Error { message } | ItemKind::Notice { message } => {
            let (text, style, indent) = if matches!(item.kind, ItemKind::Error { .. }) {
                (
                    format!("✕ {}", sanitize(message)),
                    theme.color(theme.red),
                    "  ",
                )
            } else {
                (sanitize(message), theme.muted(), "")
            };
            let (lines, web_links) =
                markdown::render_prose(&[(text, style, true)], max, indent, theme);
            links.extend(web_links);
            lines
        }
        ItemKind::ContextHandoff { from, to } => {
            handoff_lines(app, "Context handoff", from, to, max)
        }
        ItemKind::ModelSwitch { from, to } => {
            handoff_lines(app, "Model changed", std::slice::from_ref(from), to, max)
        }
        ItemKind::Divider => vec![Line::styled("── context compacted ──", theme.faint())],
        ItemKind::Subagent(subagent) => subagent_card(app, subagent, max),
    }
}

/// A button inside the transcript, which scrolls.
struct MetaButton {
    line: usize,
    column: u16,
    width: u16,
    tooltip: &'static str,
    act: Act,
}

/// The row under a finished response: copy, fork, reply and the time.
fn response_meta(
    app: &App,
    item: &Item,
    line: usize,
    buttons: &mut Vec<MetaButton>,
) -> Option<Line<'static>> {
    let meta = item.response.as_ref()?;
    let theme = &app.theme;
    let id = item.id.clone();
    let mut actions = vec![("⧉", "Copy message", Act::CopyResponse(id.clone()))];
    if meta.fork.is_some() {
        actions.push((
            "⑂",
            "Fork from this response",
            Act::ForkResponse(id.clone()),
        ));
    }
    actions.push(("↩", "Reply to this response", Act::ReplyResponse(id)));
    let mut spans = Vec::new();
    let mut column = 0;
    for (icon, tooltip, act) in actions {
        let label = format!(" {icon} ");
        let w = width(&label) as u16;
        buttons.push(MetaButton {
            line,
            column,
            width: w,
            tooltip,
            act,
        });
        spans.push(Span::styled(label, theme.muted()));
        spans.push(Span::raw(" "));
        column += w + 1;
    }
    spans.push(Span::styled(
        format!(" {}", clock_time(meta.completed_at)),
        theme.faint(),
    ));
    Some(Line::from(spans))
}

/// Makes the buttons in view clickable, with the app's tooltip on hover.
fn meta_hits(frame: &mut Frame, app: &mut App, area: Rect, top: usize, buttons: Vec<MetaButton>) {
    let theme = app.theme.clone();
    for button in buttons {
        let Some(row) = button.line.checked_sub(top) else {
            continue;
        };
        if row >= usize::from(area.height) {
            continue;
        }
        let y = area.y + row as u16;
        let rect = Rect::new(area.x + button.column, y, button.width, 1).intersection(area);
        hit(app, rect, Some(button.act), None);
        if !button.tooltip.is_empty() && rect.contains(app.mouse) && app.overlays.is_empty() {
            let style = theme.text().bg(theme.popup_active);
            frame.buffer_mut().set_style(rect, style);
            let label = format!(" {} ", button.tooltip);
            let w = width(&label) as u16;
            // Below the button, unless that is off the screen.
            let below = if y + 1 < frame.area().bottom() {
                y + 1
            } else {
                y.saturating_sub(1)
            };
            let tip = Rect::new(rect.x, below, w, 1).intersection(frame.area());
            frame.render_widget(Clear, tip);
            put(
                frame,
                tip,
                Line::styled(label, theme.text().bg(theme.popup)),
            );
        }
    }
}

/// The Copy and Run buttons of code blocks in a message starting at line `first`.
fn code_buttons(blocks: Vec<markdown::Code>, first: usize, buttons: &mut Vec<MetaButton>) {
    for block in blocks {
        let line = first + block.line;
        if let (Some((column, width)), Some(command)) = (block.run, block.command) {
            buttons.push(MetaButton {
                line,
                column,
                width,
                tooltip: "Run in this thread's terminal",
                act: Act::RunCode(command),
            });
        }
        buttons.push(MetaButton {
            line,
            column: block.copy.0,
            width: block.copy.1,
            tooltip: "Copy code",
            act: Act::Copy(block.text),
        });
    }
}

fn plan_lines(body: Vec<Line<'static>>, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = vec![Line::styled("╭─ Proposed plan", theme.accent())];
    lines.extend(body.into_iter().map(|mut line| {
        line.spans.insert(0, Span::styled("│ ", theme.accent()));
        line
    }));
    lines.push(Line::styled("╰─", theme.accent()));
    lines
}

fn link_tooltip(frame: &mut Frame, app: &App, area: Rect, top: usize, links: &[markdown::Link]) {
    if !area.contains(app.mouse)
        || !app.overlays.is_empty()
        || app.selection.is_some_and(|selection| selection.dragging)
    {
        return;
    }
    let line = top + usize::from(app.mouse.y - area.y);
    let column = usize::from(app.mouse.x - area.x);
    let Some(link) = links.iter().find(|link| {
        link.line == line && (link.column..link.column + link.width).contains(&column)
    }) else {
        return;
    };
    let bounds = frame.area();
    if bounds.width < 6 || area.height < 2 {
        return;
    }
    let style = app.theme.text().bg(app.theme.popup);
    let destination = sanitize(&link.destination).replace('\n', " ");
    let rows = wrap(&[(destination, style)], usize::from(bounds.width - 2), "");
    let above = app.mouse.y - area.y;
    let below = area.bottom() - app.mouse.y - 1;
    let height = rows.len().min(usize::from(above.max(below))) as u16;
    let width = rows.iter().map(Line::width).max().unwrap_or(0) as u16 + 2;
    let x = app.mouse.x.min(bounds.right() - width);
    let y = if height <= below {
        app.mouse.y + 1
    } else {
        app.mouse.y - height
    };
    let tip = Rect::new(x, y, width, height);
    frame.render_widget(Clear, tip);
    let rows = rows
        .into_iter()
        .take(usize::from(height))
        .map(|mut line| {
            line.spans.insert(0, Span::styled(" ", style));
            line
        })
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(rows).style(style), tip);
}

fn transcript(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.height == 0 {
        return;
    }
    let theme = app.theme.clone();
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut owners: Vec<Option<usize>> = Vec::new();
    let mut buttons = Vec::new();
    let mut links = Vec::new();
    match app.view() {
        None => {
            let text = if app.selected.is_none() && app.connected {
                "No projects yet. Press ctrl+k and choose Add project."
            } else {
                "Loading thread…"
            };
            lines.push(Line::styled(text, theme.muted()));
        }
        Some(view) => {
            if let Some(error) = &view.error {
                let error = one_line(error, area.width.into());
                lines.push(Line::styled(error, theme.color(theme.red)));
            }
            let skip = view.items.len().saturating_sub(MAX_ITEMS);
            if view.has_earlier {
                lines.push(Line::styled(
                    "↑ Earlier messages · ctrl+u to load",
                    theme.faint(),
                ));
            }
            owners.resize(lines.len(), None);
            let mut previous_tool = false;
            for row in timeline::rows(&view.items, skip, app.busy(), &app.expanded) {
                let mut row_links = Vec::new();
                let (index, rendered, is_tool) = match &row {
                    Entry::Item(index) => {
                        let entry = &view.items[*index];
                        let rendered = match &entry.kind {
                            ItemKind::Assistant { text, .. } => {
                                let rendered = markdown::render(text, area.width.into(), &theme);
                                let offset = lines.len() + usize::from(!lines.is_empty());
                                code_buttons(rendered.code, offset, &mut buttons);
                                row_links = rendered.links;
                                rendered.lines
                            }
                            _ => item_lines(app, entry, area.width.into(), &mut row_links),
                        };
                        let is_tool = matches!(
                            entry.kind,
                            ItemKind::Command { .. }
                                | ItemKind::FileChange { .. }
                                | ItemKind::Tool { .. }
                                | ItemKind::Reasoning { .. }
                        );
                        (Some(*index), rendered, is_tool)
                    }
                    Entry::Latest { index, more, .. } => {
                        let entry = &view.items[*index];
                        let line = latest_line(app, entry, *more, area.width.into());
                        (Some(*index), vec![line], true)
                    }
                    Entry::Fold { steps, open, .. } => {
                        let arrow = if *open { "⌄" } else { "›" };
                        let s = if *steps == 1 { "" } else { "s" };
                        let text = format!("Worked · {steps} step{s} {arrow}");
                        (None, vec![Line::styled(text, theme.muted())], false)
                    }
                };
                if rendered.is_empty() {
                    continue;
                }
                if !lines.is_empty() && !(is_tool && previous_tool) {
                    lines.push(Line::default());
                    owners.push(None);
                }
                links.extend(row_links.into_iter().map(|mut link| {
                    link.line += lines.len();
                    link
                }));
                previous_tool = is_tool;
                // Folded rows open on click.
                if let Entry::Latest { key, .. } | Entry::Fold { key, .. } = &row {
                    buttons.push(MetaButton {
                        line: lines.len(),
                        column: 0,
                        width: rendered[0].width() as u16,
                        tooltip: "",
                        act: Act::ToggleExpand(key.clone()),
                    });
                }
                if let Some(ItemKind::Subagent(subagent)) = index.map(|i| &view.items[i].kind)
                    && let Some(thread_id) = &subagent.thread_id
                {
                    for (offset, line) in rendered.iter().enumerate() {
                        buttons.push(MetaButton {
                            line: lines.len() + offset,
                            column: 0,
                            width: line.width() as u16,
                            tooltip: "",
                            act: Act::Select(thread_id.clone()),
                        });
                    }
                }
                owners.resize(owners.len() + rendered.len(), index);
                lines.extend(rendered);
                if let Entry::Item(index) = row
                    && let Some(line) =
                        response_meta(app, &view.items[index], lines.len(), &mut buttons)
                {
                    // Right-clicking the buttons' row opens the response's menu.
                    owners.push(Some(index));
                    lines.push(line);
                }
            }
            if let (Some(from), Some(to)) = (&view.last_run_model, app.selection_model())
                && !to.model.is_empty()
                && (from.instance_id != to.instance_id || from.model != to.model)
            {
                let label = if from.instance_id == to.instance_id {
                    "Model change on next run"
                } else {
                    "Context handoff pending"
                };
                lines.push(Line::default());
                lines.extend(handoff_lines(
                    app,
                    label,
                    std::slice::from_ref(from),
                    to,
                    area.width.into(),
                ));
            }
            // Between steps the agent is thinking and nothing else on screen moves.
            // A running step already animates, and one indicator is enough.
            if app.busy()
                && !timeline::step_running(&view.items)
                && view.approvals.is_empty()
                && view.questions.is_empty()
            {
                let mut spans = vec![anim::spinner(&theme)];
                spans.extend(anim::shimmer("Working…", &theme));
                lines.push(Line::default());
                lines.push(Line::from(spans));
            }
            if lines.is_empty() {
                let text = if view.loading {
                    "Loading thread…"
                } else {
                    "No messages yet."
                };
                lines.push(Line::styled(text, theme.muted()));
            }
        }
    }
    owners.resize(lines.len(), None);
    let height = usize::from(area.height);
    let max_scroll = lines.len().saturating_sub(height);
    // Keep the reading position when text arrives below it.
    if app.scroll > 0 && app.selection.is_none() {
        app.scroll += lines.len().saturating_sub(app.rendered.lines.len().max(1))
            * usize::from(!app.rendered.lines.is_empty());
    }
    app.scroll = app.scroll.min(max_scroll);
    let top = max_scroll - app.scroll;
    let selection = app.selection.filter(|s| !s.is_empty()).map(|s| s.range());
    let visible: Vec<Line> = lines
        .iter()
        .enumerate()
        .skip(top)
        .take(height)
        .map(|(index, line)| match selection {
            Some((from, to)) if index >= from.line && index <= to.line => {
                let start = if index == from.line { from.column } else { 0 };
                let end = if index == to.line {
                    to.column + 1
                } else {
                    usize::MAX
                };
                highlight(line, start, end)
            }
            _ => line.clone(),
        })
        .collect();
    frame.render_widget(Paragraph::new(visible), area);
    app.rendered.lines = lines;
    app.rendered.owners = owners;
    app.rendered.area = area;
    app.rendered.top = top;
    meta_hits(frame, app, area, top, buttons);
    for link in &links {
        let Some(row) = link.line.checked_sub(top).filter(|row| *row < height) else {
            continue;
        };
        let action = if markdown::web_url(&link.destination).is_some() {
            Act::OpenWebLink(link.destination.clone())
        } else if app.current_environment().is_empty()
            && crate::file_pane::is_local_link(&link.destination)
        {
            Act::OpenLocalLink(link.destination.clone())
        } else {
            continue;
        };
        let rect = Rect::new(
            area.x + link.column as u16,
            area.y + row as u16,
            link.width as u16,
            1,
        )
        .intersection(area);
        hit(app, rect, Some(action), None);
    }
    if app.scroll > 0 {
        let label = " ↓ Latest ";
        let x = area.x + area.width.saturating_sub(width(label) as u16) / 2;
        let spans = vec![Span::styled(label, theme.text().bg(theme.popup))];
        button(frame, app, x, area.bottom() - 1, spans, Act::ScrollBottom);
    }
    link_tooltip(frame, app, area, top, &links);
}

fn highlight(line: &Line<'static>, start: usize, end: usize) -> Line<'static> {
    let mut column = 0;
    let mut spans = Vec::new();
    for span in &line.spans {
        for c in span.content.chars() {
            let mut style = line.style.patch(span.style);
            if column >= start && column < end {
                style = style.add_modifier(Modifier::REVERSED);
            }
            column += unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
            spans.push(Span::styled(c.to_string(), style));
        }
    }
    Line::from(spans)
}

/// The small popup offering to cite or copy the selected text.
fn selection_toolbar(frame: &mut Frame, app: &mut App, last_line: usize) {
    let area = app.rendered.area;
    if !app.overlays.is_empty() || area.is_empty() {
        return;
    }
    let theme = app.theme.clone();
    let row = last_line.saturating_sub(app.rendered.top) as u16 + 1;
    let y = area.y + row.min(area.height - 1);
    let mut buttons = Vec::new();
    if app.citation(None).is_some() {
        buttons.push((" ❝ Cite ", Act::Cite { comment: false }));
        buttons.push((" Comment ", Act::Cite { comment: true }));
    }
    buttons.push((" Copy ", Act::CopySelection));
    let total: u16 = buttons.iter().map(|b| width(b.0) as u16).sum();
    let mut x = area.x + area.width.saturating_sub(total) / 3;
    frame.render_widget(Clear, Rect::new(x, y, total, 1).intersection(frame.area()));
    for (label, act) in buttons {
        let style = theme.text().bg(theme.popup_active);
        x = button(frame, app, x, y, vec![Span::styled(label, style)], act);
    }
}

/// Typed text in pieces: `code` in yellow, as in a response, and inline tokens in the
/// accent. `rows` are consecutive slices of `text`, split where it wraps or breaks.
fn styled_rows(text: &str, rows: &[String], atoms: &[String], theme: &Theme) -> Vec<Line<'static>> {
    let code = code_ranges(text);
    let tokens: Vec<_> = atoms
        .iter()
        .flat_map(|a| text.match_indices(a.as_str()))
        .map(|(at, found)| at..at + found.len())
        .collect();
    let style = |at: usize| {
        if tokens.iter().any(|r| r.contains(&at)) {
            theme.accent()
        } else if code.iter().any(|r| r.contains(&at)) {
            theme.color(theme.yellow)
        } else {
            theme.text()
        }
    };
    let mut offset = 0;
    rows.iter()
        .map(|row| {
            let mut spans: Vec<Span<'static>> = Vec::new();
            for (i, c) in row.char_indices() {
                let next = style(offset + i);
                match spans.last_mut() {
                    Some(last) if last.style == next => last.content.to_mut().push(c),
                    _ => spans.push(Span::styled(c.to_string(), next)),
                }
            }
            offset += row.len();
            offset += usize::from(text[offset..].starts_with('\n'));
            Line::from(spans)
        })
        .collect()
}

/// The chosen label for the model's first multi-choice option, usually effort.
fn effort_label<'a>(model: &'a Model, chosen: &ModelSelection) -> Option<&'a str> {
    let option = model
        .options
        .iter()
        .find(|option| option.choices.len() > 2)?;
    let value = chosen.options.iter().find(|entry| entry.0 == option.id);
    option
        .choices
        .iter()
        .find(|(choice, _, default)| value.map_or(*default, |entry| entry.1 == *choice))
        .map(|(_, label, _)| label.as_str())
}

impl App {
    /// Makes `rect` clickable.
    pub(crate) fn click(&mut self, rect: Rect, act: Act) {
        hit(self, rect, Some(act), None);
    }
}

fn composer(frame: &mut Frame, app: &mut App, area: Rect, chips: bool) {
    let theme = app.theme.clone();
    let focused = app.overlays.is_empty() && !app.sidebar_focus;
    let border = if app.plan_mode() {
        theme.blue
    } else if focused {
        theme.accent
    } else {
        theme.border
    };
    frame.render_widget(
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme.color(border)),
        area,
    );
    hit(app, area, None, Some(Context::Composer));

    // The stash tab sits on the composer's top edge.
    if !app.stash.is_empty() {
        let label = format!("┤ ⚑ Stash {} ├", app.stash.len());
        let x = area.right().saturating_sub(width(&label) as u16 + 3);
        let spans = vec![Span::styled(label, theme.muted())];
        button(frame, app, x, area.y, spans, Act::StashMenu);
    }
    let x = area.x + 2;
    let w = area.width.saturating_sub(4);
    let mut y = area.y + 1;
    if chips {
        let mut at = x;
        let citations: Vec<String> = app
            .citations
            .iter()
            .map(|c| one_line(c.comment.as_ref().unwrap_or(&c.quote), 24))
            .collect();
        for (i, label) in citations.into_iter().enumerate() {
            let spans = vec![Span::styled(format!("❝ {label} ✕"), theme.accent())];
            at = button(frame, app, at, y, spans, Act::RemoveCitation(i)) + 2;
        }
        let replies: Vec<String> = app
            .responses
            .iter()
            .map(|r| one_line(&r.message_text, 24))
            .collect();
        for (i, label) in replies.into_iter().enumerate() {
            let spans = vec![Span::styled(format!("↩ {label} ✕"), theme.accent())];
            at = button(frame, app, at, y, spans, Act::RemoveResponse(i)) + 2;
        }
        let files: Vec<(usize, String)> = app
            .attachments
            .iter()
            .enumerate()
            .filter(|(_, a)| !app.is_inline(a))
            .map(|(i, a)| (i, one_line(&a.name, 24)))
            .collect();
        for (i, label) in files {
            let spans = vec![Span::styled(format!("▤ {label} ✕"), theme.muted())];
            at = button(frame, app, at, y, spans, Act::RemoveAttachment(i)) + 2;
        }
        y += 1;
    }
    let (rows, cursor) = app.editor.layout(usize::from(w));
    let height = area.height.saturating_sub(4 + u16::from(chips)).max(1);
    let first = cursor.1.saturating_sub(height - 1);
    if app.editor.is_empty() {
        let placeholder = if app.question().is_some() {
            "Answer the question above"
        } else {
            "Ask anything. @ files, $ skills, / commands"
        };
        let placeholder = truncate(placeholder, w.into());
        put(
            frame,
            Rect::new(x, y, w, 1),
            Line::styled(placeholder, theme.faint()),
        );
    } else {
        for (i, row) in styled_rows(app.editor.text(), &rows, &app.editor.atoms, &theme)
            .into_iter()
            .skip(first.into())
            .take(height.into())
            .enumerate()
        {
            let rect = Rect::new(x, y + i as u16, w, 1);
            put(frame, rect, row);
        }
    }
    if focused && !(app.terminal.focused && app.terminal_open()) {
        frame.set_cursor_position(Position::new(x + cursor.0, y + cursor.1 - first));
    }

    // Controls.
    let y = area.bottom() - 2;
    let attach = vec![Span::styled("＋ Attach", theme.muted())];
    button(frame, app, x, y, attach, Act::Attach);
    let mut right: Vec<(Vec<Span<'static>>, Act)> = Vec::new();
    if let Some(selection) = app.selection_model().cloned() {
        let model = app.model(&selection);
        let name = model.map_or_else(|| selection.model.clone(), |m| m.name.clone());
        // The mark beside it already says whose model this is.
        let name = name.strip_prefix("Claude ").unwrap_or(&name);
        let mut spans = vec![
            provider_mark(app, &selection.instance_id),
            Span::styled(format!(" {}", one_line(name, 24)), theme.bold()),
        ];
        // One button for the model and its effort: the picker offers both.
        if let Some(label) = model.and_then(|model| effort_label(model, &selection)) {
            spans.push(Span::styled(
                format!(" {}", one_line(label, 16)),
                theme.accent(),
            ));
        }
        right.push((spans, Act::ModelMenu));
    }
    if app.plan_mode() {
        right.push((
            vec![Span::styled("Plan", theme.color(theme.blue))],
            Act::TogglePlan,
        ));
    }
    if let Some((usage, id)) = app.compact_offer().zip(app.selected.clone()) {
        let spans = vec![
            Span::styled("⤡ Compact ", theme.accent()),
            Span::styled(tokens(usage.used_tokens), theme.muted()),
        ];
        right.push((spans, Act::Thread(id, ThreadAction::Compact)));
    }
    let stop = app
        .selected
        .clone()
        .filter(|_| app.busy() && app.editor.is_empty())
        .map(|id| (" ■ ", Act::Thread(id, ThreadAction::Interrupt)));
    let (glyph, act) = stop
        .or_else(|| app.resumable_limit().map(|_| (" ▶ ", Act::ResumeLimited)))
        .unwrap_or((" ↑ ", Act::Send(SendMode::Auto)));
    right.push((
        vec![Span::styled(
            glyph,
            theme.accent().add_modifier(Modifier::BOLD),
        )],
        act,
    ));
    let span = |right: &[(Vec<Span<'static>>, Act)]| -> usize {
        right
            .iter()
            .map(|r| r.0.iter().map(Span::width).sum::<usize>() + 3)
            .sum()
    };
    // In a very narrow composer the extras make way, so that send never drops off.
    let extras: [fn(&Act) -> bool; 3] = [
        |act| matches!(act, Act::Thread(_, ThreadAction::Compact)),
        |act| matches!(act, Act::TogglePlan),
        |act| matches!(act, Act::ModelMenu),
    ];
    for extra in extras {
        if usize::from(x + 11) + span(&right) >= usize::from(area.right()) + 3 {
            right.retain(|(_, act)| !extra(act));
        }
    }
    let total = span(&right);
    // The last gap is a cell short, so the send arrow sits as far from the side border
    // as it looks to sit from the bottom one.
    let mut at = area.right().saturating_sub(total as u16 - 1).max(x + 11);
    for (spans, act) in right {
        let needed: usize = spans.iter().map(Span::width).sum();
        if usize::from(at) + needed >= usize::from(area.right()) {
            break;
        }
        at = button(frame, app, at, y, spans, act) + 3;
    }
}

fn status(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = &app.theme;
    let fresh = app
        .status
        .as_ref()
        .filter(|(_, error, at)| at.elapsed().as_secs() < if *error { 20 } else { 6 });
    let line = match fresh {
        _ if !app.connected => {
            let text = one_line(&format!("◌ {}", app.connection), area.width.into());
            Line::styled(text, theme.color(theme.yellow))
        }
        Some((message, error, _)) => {
            let color = if *error { theme.red } else { theme.yellow };
            Line::styled(one_line(message, area.width.into()), theme.color(color))
        }
        None => Line::default(),
    };
    put(frame, area, line);
}

fn completion(frame: &mut Frame, app: &mut App, composer: Rect) {
    if !app.overlays.is_empty() {
        return;
    }
    let Some(completion) = app.completion.as_ref().filter(|c| !c.entries.is_empty()) else {
        return;
    };
    let theme = app.theme.clone();
    let entries = completion.entries.clone();
    let cursor = completion.cursor;
    let height = (entries.len().min(10) as u16 + 2).min(composer.y);
    let rect = Rect::new(
        composer.x,
        composer.y - height,
        composer.width.min(76),
        height,
    );
    let inner = crate::popup::panel(frame, app, rect, "");
    // The list follows the cursor.
    let first = (cursor + 1).saturating_sub(inner.height.into());
    for (offset, (_, label, description)) in entries
        .iter()
        .skip(first)
        .take(inner.height.into())
        .enumerate()
    {
        let i = first + offset;
        let row = Rect::new(inner.x, inner.y + offset as u16, inner.width, 1);
        let label = one_line(label, usize::from(inner.width).saturating_sub(2));
        let room = usize::from(inner.width).saturating_sub(width(&label) + 3);
        let mut line = Line::from(vec![
            Span::styled(format!(" {label}  "), theme.text()),
            Span::styled(truncate(description, room), theme.muted()),
        ]);
        if i == cursor {
            line = line.style(Style::new().bg(theme.popup_active));
        }
        put(frame, row, line);
        hit(app, row, Some(Act::Complete(i)), None);
    }
}
