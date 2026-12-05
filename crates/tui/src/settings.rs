//! The settings window, laid out like the app's: pages on the left, cards on the right.
//! Only settings that do something from a terminal are listed: the server's, which are
//! shared with the app, and e3code's own.
use crate::app::{Act, App, Config, MenuItem, Overlay, item};
use crate::editor::Editor;
use crate::text::{one_line, sanitize, truncate, width, wrap};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use serde_json::{Value, json};

/// Nav entries; a `None` page is a group heading.
const NAV: [(&str, Option<Page>); 10] = [
    ("General", Some(Page::General)),
    ("Appearance", Some(Page::Appearance)),
    ("Chat", Some(Page::Chat)),
    ("Diffs & pull requests", Some(Page::Diffs)),
    ("Keybindings", Some(Page::Keybindings)),
    ("Agents", None),
    ("Providers", Some(Page::Providers)),
    ("Threads", Some(Page::Threads)),
    ("Browser", Some(Page::Browser)),
    ("Devices", Some(Page::Devices)),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    #[default]
    General,
    Appearance,
    Chat,
    Diffs,
    Keybindings,
    Providers,
    Threads,
    Browser,
    Devices,
}

#[derive(Debug, Clone)]
pub enum Target {
    Page(Page),
    Search,
    Row(usize),
    Restore,
    Close,
}

#[derive(Debug, Default)]
pub struct State {
    pub page: Page,
    cursor: usize,
    scroll: usize,
    /// The cursor `scroll` was last adjusted to keep in view.
    followed: Option<usize>,
    search: Editor,
    searching: bool,
    hits: Vec<(Rect, Target)>,
}

enum Control {
    Toggle(bool, Act),
    /// The current value and what can be chosen instead.
    Select(String, Vec<MenuItem>),
    Info(String),
}

struct Setting {
    page: Page,
    section: &'static str,
    title: String,
    description: String,
    control: Control,
}

fn server(patch: Value) -> Act {
    Act::ServerSetting(patch)
}

fn choices(key: &str, current: &Value, options: &[(Value, &str)]) -> Control {
    let label = options
        .iter()
        .find(|o| o.0 == *current)
        .map_or_else(|| sanitize(&current.to_string()), |o| o.1.to_string());
    let items = options
        .iter()
        .map(|(value, name)| item(*name, server(json!({ key: value }))).checked(value == current))
        .collect();
    Control::Select(label, items)
}

fn settings(app: &App) -> Vec<Setting> {
    let mut out = Vec::new();
    let mut add = |page, section, title: &str, description: &str, control| {
        out.push(Setting {
            page,
            section,
            title: title.into(),
            description: description.into(),
            control,
        })
    };
    use Page::*;
    add(
        General,
        "Sidebar",
        "Show sidebar",
        "The thread list on the left. This terminal only.",
        Control::Toggle(app.config.sidebar, Act::ToggleSidebar),
    );
    add(
        Appearance,
        "Theme",
        "Theme",
        "Colours for this terminal. Add your own in ~/.config/e3code/themes/.",
        Control::Select(
            app.theme.name.clone(),
            app.themes
                .iter()
                .map(|t| {
                    item(t.name.clone(), Act::SetTheme(t.name.clone()))
                        .checked(t.name == app.theme.name)
                })
                .collect(),
        ),
    );
    add(
        Chat,
        "Messages",
        "Show reasoning",
        "Keep the agent's thoughts open. This terminal only.",
        Control::Toggle(app.config.reasoning, Act::ToggleReasoning),
    );

    // Everything below lives on the server and is shared with the app.
    if let Some(values) = app.server_settings.as_ref().filter(|v| v.is_object()) {
        let toggle = |key: &str| {
            let on = values[key].as_bool()?;
            Some(Control::Toggle(on, server(json!({ key: !on }))))
        };
        for (page, section, key, title, description) in [
            (
                General,
                "Sidebar",
                "sidebarAutoSettleOnMerge",
                "Auto-settle merged threads",
                "Settle a thread when its pull request merges. Closed pull requests still settle automatically.",
            ),
            (
                General,
                "Sidebar",
                "sidebarAutoSettleKeepPullRequests",
                "Keep threads with a PR",
                "Inactivity does not settle threads with a pull request. Merge and close still do.",
            ),
            (
                General,
                "Behavior",
                "keepAwakeWhileAgentsWork",
                "Keep awake while agents work",
                "Stop the computer from going to sleep while agents are working. Closing a laptop lid still puts it to sleep.",
            ),
            (
                General,
                "Behavior",
                "enableProviderUpdateChecks",
                "Provider update checks",
                "Check provider CLIs for newer versions and fetch model catalog updates.",
            ),
            (
                General,
                "Behavior",
                "continueThreadsAfterServerUpdate",
                "Continue threads after restarts",
                "Resume interrupted threads after an update, crash or machine restart.",
            ),
            (
                Diffs,
                "Pull requests",
                "removeAgentCreditsOnMerge",
                "Remove agent credits when merging",
                "Remove recognized agent credit lines from merge and squash messages, keeping human co-authors.",
            ),
            (
                Diffs,
                "Pull requests",
                "reviewGuidesEnabled",
                "Review guides",
                "Add a Guide tab to pull requests. An agent explains the changes.",
            ),
            (
                Threads,
                "New threads",
                "newWorktreesStartFromOrigin",
                "New worktrees start from remote",
                "Use the latest commit of the base branch's tracked remote branch.",
            ),
            (
                Threads,
                "New threads",
                "defaultAutoPull",
                "Automatically pull",
                "Keep the default branch current when the checkout has no local changes or commits.",
            ),
            (
                Threads,
                "Usage limits",
                "autoResumeLimitedThreads",
                "Resume after usage limits",
                "Resume threads when their usage limits reset.",
            ),
            (
                Threads,
                "Usage limits",
                "snoozeLimitedThreads",
                "Snooze until limits reset",
                "Snooze threads until their usage limits reset.",
            ),
            (
                Threads,
                "Beta",
                "promptSuggestionsEnabled",
                "Suggest next prompt",
                "Predict the next message after a Claude or Codex turn.",
            ),
            (
                Browser,
                "Agents",
                "enableAgentBrowserAccess",
                "Agent browser access",
                "Allow agents to use the shared browser. Projects can override it.",
            ),
            (
                Devices,
                "Agents",
                "enableDeviceSupport",
                "Device support",
                "Turn on the Device panel.",
            ),
            (
                Devices,
                "Agents",
                "enableAgentDeviceAccess",
                "Agent device access",
                "Allow agents to control devices.",
            ),
        ] {
            if let Some(control) = toggle(key) {
                add(page, section, title, description, control);
            }
        }
        if let Some(days) = values.get("sidebarAutoSettleAfterDays") {
            let mut options = vec![(Value::Null, "Never")];
            for (days, name) in [
                (1, "1 day"),
                (3, "3 days"),
                (7, "7 days"),
                (14, "14 days"),
                (30, "30 days"),
                (90, "90 days"),
            ] {
                options.push((json!(days), name));
            }
            add(
                General,
                "Sidebar",
                "Auto-settle inactive threads",
                "Settle threads with no activity for this long.",
                choices("sidebarAutoSettleAfterDays", days, &options),
            );
        }
        if let Some(mode) = values.get("responseStreamingMode") {
            add(
                Chat,
                "Messages",
                "Response streaming",
                "When replies appear as they are written.",
                choices(
                    "responseStreamingMode",
                    mode,
                    &[
                        (json!("paragraph"), "By paragraph"),
                        (json!("turn"), "When the turn ends"),
                    ],
                ),
            );
        }
        // Newer servers keep the mode in `idleCompaction`; older ones in the other field.
        let key = if values.get("idleCompaction").is_some() {
            "idleCompaction"
        } else {
            "compactIdleThreads"
        };
        if let Some(mode) = values.get(key).filter(|v| v.is_string()) {
            add(
                Chat,
                "Context",
                "Compact idle threads",
                "When to compact an idle Claude thread over 200,000 tokens.",
                choices(
                    key,
                    mode,
                    &[
                        (json!("onReturn"), "When you return"),
                        (
                            json!("beforeCacheExpires"),
                            "Before the cache expires (beta)",
                        ),
                        (json!("off"), "Never"),
                    ],
                ),
            );
        }
        let method = &values["pullRequestMergeMethod"];
        add(
            Diffs,
            "Pull requests",
            "Default merge method",
            "Pull requests start with this method.",
            choices(
                "pullRequestMergeMethod",
                method,
                &[
                    (Value::Null, "Last selected"),
                    (json!("merge"), "Merge"),
                    (json!("squash"), "Squash"),
                    (json!("rebase"), "Rebase"),
                    (json!("fast-forward"), "Fast-forward"),
                ],
            ),
        );
        if let Some(mode) = values.get("branchNamingMode") {
            add(
                Diffs,
                "Branches",
                "Worktree branch naming",
                "How new worktree branches are named from your first message.",
                choices(
                    "branchNamingMode",
                    mode,
                    &[
                        (json!("static"), "Prefix"),
                        (json!("semantic"), "Semantic"),
                        (json!("custom"), "Custom"),
                    ],
                ),
            );
        }
        if let Some(mode) = values.get("defaultRuntimeMode") {
            add(
                Threads,
                "New threads",
                "Default permissions",
                "Permissions for new threads. Projects can override them.",
                choices(
                    "defaultRuntimeMode",
                    mode,
                    &[
                        (json!("approval-required"), "Supervised"),
                        (json!("auto-accept-edits"), "Auto-accept edits"),
                        (json!("auto"), "Auto"),
                        (json!("full-access"), "Full access"),
                    ],
                ),
            );
        }
        let place = &values["defaultThreadEnvMode"];
        let mut control = choices(
            "defaultThreadEnvMode",
            place,
            &[
                (json!("local"), "Current checkout"),
                (json!("worktree"), "New worktree"),
            ],
        );
        if place.is_null()
            && let Control::Select(label, _) = &mut control
        {
            *label = "Automatic".into();
        }
        add(
            Threads,
            "New threads",
            "Workspace",
            "Where new threads start.",
            control,
        );
    }

    for (key, title) in [
        ("ctrl+k", "Command palette"),
        ("ctrl+p", "Switch thread"),
        ("ctrl+tab / ctrl+shift+tab", "Next / previous thread"),
        ("ctrl+n", "New thread"),
        ("ctrl+f", "Search threads"),
        ("ctrl+o", "Choose model"),
        ("ctrl+q / ctrl+b", "Toggle sidebar"),
        ("ctrl+s", "Stash prompt"),
        ("ctrl+shift+s", "Settle or un-settle thread"),
        ("ctrl+enter", "Send now to the running agent"),
        ("shift+tab", "Plan or build mode"),
        ("ctrl+v", "Paste text or an image"),
        ("ctrl+z / ctrl+y", "Undo / redo"),
        ("ctrl+backspace", "Delete word"),
        ("ctrl+d", "View changes"),
        ("ctrl+t", "Local shell"),
        ("ctrl+`", "Toggle terminal"),
        ("ctrl+r", "Show reasoning"),
        ("ctrl+u", "Load earlier messages"),
        ("esc", "Interrupt"),
        ("ctrl+c ctrl+c", "Quit"),
    ] {
        add(
            Keybindings,
            "Shortcuts",
            title,
            "",
            Control::Info(key.into()),
        );
    }
    for p in &app.providers {
        add(
            Providers,
            "Providers",
            &sanitize(&p.name),
            &sanitize(&p.version),
            Control::Info(sanitize(&p.status)),
        );
    }
    out
}

/// The rows on screen: the current page's, or every match while searching.
fn visible(app: &App, state: &State) -> Vec<Setting> {
    let query = state.search.text().to_lowercase();
    let mut rows: Vec<Setting> = settings(app)
        .into_iter()
        .filter(|s| {
            if query.is_empty() {
                s.page == state.page
            } else {
                format!("{} {}", s.title, s.description)
                    .to_lowercase()
                    .contains(&query)
            }
        })
        .collect();
    // Keep each section's rows together.
    let order: Vec<&str> = rows.iter().map(|s| s.section).collect();
    rows.sort_by_key(|s| order.iter().position(|o| *o == s.section));
    rows
}

fn title_of(page: Page) -> &'static str {
    NAV.iter().find(|n| n.1 == Some(page)).map_or("", |n| n.0)
}

fn control_span(app: &App, control: &Control) -> Span<'static> {
    let theme = &app.theme;
    match control {
        Control::Toggle(true, _) => Span::styled("━━● on ", theme.accent()),
        Control::Toggle(false, _) => Span::styled("●━━ off", theme.faint()),
        Control::Select(value, _) => {
            Span::styled(format!("[ {} ⌄ ]", one_line(value, 32)), theme.text())
        }
        Control::Info(value) => Span::styled(one_line(value, 32), theme.muted()),
    }
}

/// The cards, with the row each line belongs to.
fn cards(
    app: &App,
    rows: &[Setting],
    cursor: usize,
    w: usize,
) -> Vec<(Line<'static>, Option<usize>)> {
    let theme = &app.theme;
    let border = theme.color(theme.border);
    let inner = w.saturating_sub(4);
    let mut out: Vec<(Line<'static>, Option<usize>)> = Vec::new();
    let rule = |left: char, right: char| {
        Line::styled(
            format!("{left}{}{right}", "─".repeat(w.saturating_sub(2))),
            border,
        )
    };
    let boxed = |spans: Vec<Span<'static>>, style: Style| {
        let used: usize = spans.iter().map(Span::width).sum();
        let mut line = vec![Span::styled("│ ", border)];
        line.extend(
            spans
                .into_iter()
                .map(|s| Span::styled(s.content, style.patch(s.style))),
        );
        line.push(Span::styled(" ".repeat(inner.saturating_sub(used)), style));
        line.push(Span::styled(" │", border));
        Line::from(line)
    };
    for (index, setting) in rows.iter().enumerate() {
        let first = index == 0 || rows[index - 1].section != setting.section;
        let last = rows
            .get(index + 1)
            .is_none_or(|n| n.section != setting.section);
        if first {
            if index > 0 {
                out.push((Line::default(), None));
            }
            out.push((Line::styled(setting.section, theme.bold()), None));
            out.push((rule('╭', '╮'), None));
        }
        let control = control_span(app, &setting.control);
        let title = truncate(&setting.title, inner.saturating_sub(control.width() + 2));
        let gap = inner.saturating_sub(width(&title) + control.width());
        let style = if index == cursor {
            Style::new().bg(theme.popup_active)
        } else {
            Style::new()
        };
        let spans = vec![
            Span::styled(title, theme.bold()),
            Span::raw(" ".repeat(gap)),
            control,
        ];
        out.push((boxed(spans, style), Some(index)));
        if !setting.description.is_empty() {
            for line in wrap(&[(setting.description.clone(), theme.muted())], inner, "") {
                out.push((boxed(line.spans, Style::new()), Some(index)));
            }
        }
        out.push((
            if last {
                rule('╰', '╯')
            } else {
                rule('├', '┤')
            },
            None,
        ));
    }
    out
}

pub fn draw(frame: &mut Frame, app: &App, state: &mut State) -> Rect {
    let theme = &app.theme;
    let area = frame.area();
    let (dx, dy) = (
        if area.width > 90 { 6 } else { 0 },
        if area.height > 24 { 2 } else { 0 },
    );
    let rect = Rect::new(
        area.x + dx,
        area.y + dy,
        area.width - 2 * dx,
        area.height - 2 * dy,
    );
    let base = Style::new().fg(theme.text).bg(theme.popup);
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme.color(theme.border).bg(theme.popup))
        .style(base);
    let inside = block.inner(rect);
    frame.render_widget(block, rect);
    state.hits.clear();
    if inside.height < 4 || inside.width < 24 {
        return rect;
    }
    let put = |frame: &mut Frame, r: Rect, line: Line| {
        frame.render_widget(Paragraph::new(line).style(base), r.intersection(inside));
    };

    let nav = if inside.width >= 70 { 26 } else { 0 };
    if nav > 0 {
        let w = nav - 2;
        let search = if state.search.is_empty() && !state.searching {
            Span::styled("Search            /", theme.faint())
        } else {
            Span::styled(
                one_line(state.search.text(), usize::from(w) - 3),
                theme.text(),
            )
        };
        let at = Rect::new(inside.x + 1, inside.y, w, 1);
        put(
            frame,
            at,
            Line::from(vec![Span::styled("⌕ ", theme.muted()), search]),
        );
        state.hits.push((at, Target::Search));
        if state.searching {
            let column = at.x + 2 + width(state.search.text()) as u16;
            frame.set_cursor_position(Position::new(column.min(at.right()), at.y));
        }
        for (y, (label, page)) in (inside.y + 2..).zip(NAV) {
            if y >= inside.bottom() {
                break;
            }
            let at = Rect::new(inside.x + 1, y, w, 1);
            match page {
                Some(page) => {
                    let active = page == state.page && state.search.is_empty();
                    let style = if active {
                        theme.bold().bg(theme.popup_active)
                    } else {
                        theme.muted()
                    };
                    let text = format!(" {label:<0$}", usize::from(w) - 1);
                    put(frame, at, Line::styled(text, style));
                    state.hits.push((at, Target::Page(page)));
                }
                None => put(frame, at, Line::styled(format!(" {label}"), theme.faint())),
            }
        }
        for y in inside.y..inside.bottom() {
            let at = Rect::new(inside.x + nav, y, 1, 1);
            put(frame, at, Line::styled("│", theme.color(theme.border)));
        }
    }

    let x = inside.x + nav + u16::from(nav > 0) + 1;
    let w = inside.right().saturating_sub(x + 1);
    let heading = if state.search.is_empty() {
        title_of(state.page)
    } else {
        "Search results"
    };
    let crumb = vec![
        Span::styled("Settings / ", theme.muted()),
        Span::styled(heading, theme.bold()),
    ];
    put(frame, Rect::new(x, inside.y, w, 1), Line::from(crumb));
    let close = Rect::new(inside.right().saturating_sub(4), inside.y, 3, 1);
    put(frame, close, Line::styled(" ✕ ", theme.muted()));
    state.hits.push((close, Target::Close));
    let restore = "↺ Restore device defaults";
    if w > 50 {
        let at = Rect::new(close.x.saturating_sub(27), inside.y, 25, 1);
        put(frame, at, Line::styled(restore, theme.muted()));
        state.hits.push((at, Target::Restore));
    }
    let rule = Line::styled("─".repeat(usize::from(w + 1)), theme.color(theme.border));
    put(frame, Rect::new(x - 1, inside.y + 1, w + 2, 1), rule);

    let body = Rect::new(x, inside.y + 2, w.min(100), inside.height - 2);
    let rows = visible(app, state);
    state.cursor = state.cursor.min(rows.len().saturating_sub(1));
    let mut lines = cards(app, &rows, state.cursor, usize::from(body.width));
    if rows.is_empty() {
        let text = if app.server_settings.is_none() {
            "Loading…"
        } else {
            "Nothing to set from the terminal here."
        };
        lines.push((Line::styled(text, theme.muted()), None));
    }
    let height = usize::from(body.height);
    if state.followed != Some(state.cursor) {
        let own = |l: &(Line, Option<usize>)| l.1 == Some(state.cursor);
        if let Some(start) = lines.iter().position(own) {
            let end = lines.iter().rposition(own).unwrap_or(start);
            // The first row brings its section heading into view.
            let start = if state.cursor == 0 { 0 } else { start };
            state.scroll = state
                .scroll
                .max((end + 2).saturating_sub(height))
                .min(start);
        }
        state.followed = Some(state.cursor);
    }
    state.scroll = state.scroll.min(lines.len().saturating_sub(height));
    for (i, (line, row)) in lines
        .into_iter()
        .skip(state.scroll)
        .take(height)
        .enumerate()
    {
        let at = Rect::new(body.x, body.y + i as u16, body.width, 1);
        put(frame, at, line);
        if let Some(row) = row {
            state.hits.push((at, Target::Row(row)));
        }
    }
    rect
}

impl App {
    /// Runs `f` on the open settings window, which may sit under one of its dropdowns.
    fn with_settings<T>(&mut self, f: impl FnOnce(&mut State) -> T) -> Option<T> {
        let state = self.overlays.iter_mut().rev().find_map(|o| match o {
            Overlay::Settings { state, .. } => Some(state),
            _ => None,
        });
        state.map(f)
    }

    /// Flips or opens the control of row `index`.
    fn activate_setting(&mut self, index: usize) {
        let Some(Overlay::Settings { state, .. }) = self.overlays.last() else {
            return;
        };
        let Some(setting) = visible(self, state).into_iter().nth(index) else {
            return;
        };
        // Drop the choices below the row that was used.
        let at = state
            .hits
            .iter()
            .find(|h| matches!(h.1, Target::Row(i) if i == index))
            .map_or(self.mouse, |(r, _)| {
                let w = match &setting.control {
                    Control::Select(value, _) => width(value) as u16 + 8,
                    _ => 0,
                };
                Position::new(r.right().saturating_sub(w), r.y + 1)
            });
        match setting.control {
            Control::Toggle(_, act) => self.run(act),
            Control::Select(_, items) => self.menu(at, items),
            Control::Info(_) => {}
        }
    }

    pub fn settings_key(&mut self, key: KeyEvent) {
        let Some(Overlay::Settings { state, .. }) = self.overlays.last() else {
            return;
        };
        let count = visible(self, state).len();
        let cursor = state.cursor;
        let searching = state.searching;
        let mut activate = false;
        self.with_settings(|s| match key.code {
            KeyCode::Up => s.cursor = s.cursor.saturating_sub(1),
            KeyCode::Down => s.cursor = (s.cursor + 1).min(count.saturating_sub(1)),
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right if !searching => {
                let pages: Vec<Page> = NAV.iter().filter_map(|n| n.1).collect();
                let at = pages.iter().position(|p| *p == s.page).unwrap_or(0);
                let back = matches!(key.code, KeyCode::BackTab | KeyCode::Left);
                let step = if back { pages.len() - 1 } else { 1 };
                s.show(pages[(at + step) % pages.len()]);
            }
            KeyCode::Enter => activate = true,
            KeyCode::Char(' ') if !searching => activate = true,
            KeyCode::Char('/') if !searching => s.searching = true,
            _ if searching && s.search.key(key) => {
                s.cursor = 0;
                s.followed = None;
            }
            _ => {}
        });
        if activate {
            self.activate_setting(cursor);
        }
    }

    pub fn settings_mouse(&mut self, at: Position, kind: MouseEventKind) {
        let Some(Overlay::Settings { state, rect }) = self.overlays.last_mut() else {
            return;
        };
        let target = state
            .hits
            .iter()
            .find(|h| h.0.contains(at))
            .map(|h| h.1.clone());
        let inside = rect.contains(at);
        match kind {
            MouseEventKind::ScrollUp => state.scroll = state.scroll.saturating_sub(3),
            // Drawing clamps this to the end of the page.
            MouseEventKind::ScrollDown => state.scroll += 3,
            MouseEventKind::Down(MouseButton::Left) => match target {
                Some(Target::Page(page)) => state.show(page),
                Some(Target::Search) => state.searching = true,
                Some(Target::Row(index)) => {
                    state.cursor = index;
                    state.followed = Some(index);
                    self.activate_setting(index);
                }
                Some(Target::Restore) => self.restore_device_defaults(),
                Some(Target::Close) => {
                    self.overlays.pop();
                }
                None if !inside => {
                    self.overlays.pop();
                }
                None => {}
            },
            _ => {}
        }
    }

    fn restore_device_defaults(&mut self) {
        let defaults = Config::default();
        if self.config.sidebar != defaults.sidebar {
            self.run(Act::ToggleSidebar);
        }
        if self.config.reasoning != defaults.reasoning {
            self.run(Act::ToggleReasoning);
        }
        self.run(Act::SetTheme(defaults.theme));
    }
}

impl State {
    fn show(&mut self, page: Page) {
        *self = State {
            page,
            hits: std::mem::take(&mut self.hits),
            ..State::default()
        };
    }
}
