//! The sidebar's project menu, as in the app: search, add, and which project to show.
use crate::app::{Act, App, Overlay};
use crate::editor::Editor;
use crate::popup::panel;
use crate::text::{one_line, truncate, width};
use crate::view::badge;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

pub struct State {
    /// Where the button that opened the menu is.
    at: Position,
    filter: Editor,
    cursor: usize,
    scroll: usize,
    followed: Option<usize>,
    hits: Vec<(Rect, usize)>,
}

#[derive(Clone)]
enum Entry {
    Add,
    All,
    Project(String, String),
}

fn entries(app: &App, state: &State) -> Vec<Entry> {
    let filter = state.filter.text().to_lowercase();
    let projects = app
        .projects
        .iter()
        .filter(|p| p.title.to_lowercase().contains(&filter))
        .map(|p| {
            let title = match app.remote_label(&p.id) {
                Some(host) => format!("{} ({host})", p.title),
                None => p.title.clone(),
            };
            Entry::Project(p.id.clone(), title)
        });
    // A search is for a project, so the two actions step aside.
    let fixed = if filter.is_empty() {
        vec![Entry::Add, Entry::All]
    } else {
        Vec::new()
    };
    fixed.into_iter().chain(projects).collect()
}

pub fn draw(frame: &mut Frame, app: &App, state: &mut State) -> Rect {
    let theme = &app.theme;
    let area = frame.area();
    let all = entries(app, state);
    let w = 46.min(area.width.saturating_sub(2));
    // Border, search, rule, then one row each.
    let y = state.at.y + 1;
    let h = (all.len().max(1) as u16 + 4).min(area.height.saturating_sub(y + 1));
    let x = state
        .at
        .x
        .saturating_sub(1)
        .min(area.width.saturating_sub(w));
    let rect = Rect::new(x, y, w, h);
    let inner = panel(frame, app, rect, "");
    state.hits.clear();
    let max = usize::from(inner.width.saturating_sub(2));
    let line =
        |y: u16| Rect::new(inner.x + 1, y, inner.width.saturating_sub(2), 1).intersection(rect);
    let mut put = |at: Rect, content: Line| frame.render_widget(Paragraph::new(content), at);

    let typed = state.filter.text();
    let content = if typed.is_empty() {
        Span::styled("Search projects…", theme.faint())
    } else {
        Span::styled(truncate(typed, max.saturating_sub(3)), theme.text())
    };
    put(
        line(inner.y),
        Line::from(vec![Span::styled("⌕ ", theme.muted()), content]),
    );
    put(
        line(inner.y + 1),
        Line::styled("─".repeat(max), theme.accent()),
    );

    state.cursor = state.cursor.min(all.len().saturating_sub(1));
    let room = usize::from(inner.height.saturating_sub(2));
    if state.followed != Some(state.cursor) {
        state.followed = Some(state.cursor);
        state.scroll = state
            .scroll
            .clamp((state.cursor + 1).saturating_sub(room), state.cursor);
    }
    state.scroll = state.scroll.min(all.len().saturating_sub(room));
    for (row, (index, entry)) in all
        .iter()
        .enumerate()
        .skip(state.scroll)
        .take(room)
        .enumerate()
    {
        let at = line(inner.y + 2 + row as u16);
        let (mark, label, checked) = match entry {
            Entry::Add => (
                Span::styled("⊞ ", theme.muted()),
                "Add project".to_string(),
                false,
            ),
            Entry::All => (
                Span::styled("▭ ", theme.muted()),
                "All projects".to_string(),
                app.project_scope.is_none(),
            ),
            Entry::Project(id, title) => (
                badge(theme, title),
                one_line(title, max.saturating_sub(7)),
                app.project_scope.as_ref() == Some(id),
            ),
        };
        let check = if checked { "✓" } else { " " };
        let used = width(&mark.content) + width(&label);
        let pad = " ".repeat(3usize.saturating_sub(width(&mark.content)));
        let gap = max.saturating_sub(used + pad.len() + 1);
        let mut content = Line::from(vec![
            mark,
            Span::raw(pad),
            Span::styled(label, theme.text()),
            Span::raw(" ".repeat(gap)),
            Span::styled(check, theme.accent()),
        ]);
        if index == state.cursor {
            content = content.style(Style::new().bg(theme.popup_active));
        }
        put(at, content);
        state.hits.push((at, index));
    }
    if all.is_empty() {
        put(
            line(inner.y + 2),
            Line::styled("No projects", theme.muted()),
        );
    }
    let column = inner.x + 3 + width(state.filter.text()) as u16;
    frame.set_cursor_position(Position::new(column.min(inner.right()), inner.y));
    rect
}

impl App {
    pub fn open_project_menu(&mut self, at: Position) {
        // The cursor starts on what is showing now.
        let cursor = self
            .project_scope
            .as_ref()
            .and_then(|id| self.projects.iter().position(|p| p.id == *id))
            .map_or(1, |i| i + 2);
        let state = State {
            at,
            filter: Editor::default(),
            cursor,
            scroll: 0,
            followed: None,
            hits: Vec::new(),
        };
        self.overlays.push(Overlay::Projects {
            state,
            rect: Rect::default(),
        });
    }

    fn project_chosen(&mut self, index: usize) {
        let Some(Overlay::Projects { state, .. }) = self.overlays.last() else {
            return;
        };
        let Some(entry) = entries(self, state).get(index).cloned() else {
            return;
        };
        self.overlays.pop();
        self.sidebar_scroll = 0;
        match entry {
            Entry::Add => self.run(Act::AddProject),
            Entry::All => self.project_scope = None,
            Entry::Project(id, _) => self.project_scope = Some(id),
        }
    }

    pub fn project_paste(&mut self, text: &str) {
        if let Some(Overlay::Projects { state, .. }) = self.overlays.last_mut() {
            state.filter.insert(text.trim());
            state.cursor = 0;
        }
    }

    pub fn project_key(&mut self, key: KeyEvent) {
        let Some(Overlay::Projects { state, .. }) = self.overlays.last() else {
            return;
        };
        let last = entries(self, state).len().saturating_sub(1);
        let cursor = state.cursor;
        if key.code == KeyCode::Enter {
            return self.project_chosen(cursor);
        }
        let Some(Overlay::Projects { state, .. }) = self.overlays.last_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => {
                self.overlays.pop();
            }
            KeyCode::Up => state.cursor = cursor.saturating_sub(1),
            KeyCode::Down => state.cursor = (cursor + 1).min(last),
            _ => {
                if state.filter.key(key) {
                    (state.cursor, state.followed) = (0, None);
                }
            }
        }
    }

    pub fn project_mouse(&mut self, at: Position, kind: MouseEventKind) {
        let Some(Overlay::Projects { state, rect }) = self.overlays.last_mut() else {
            return;
        };
        match kind {
            MouseEventKind::ScrollUp => state.scroll = state.scroll.saturating_sub(3),
            // Drawing clamps this to the end of the list.
            MouseEventKind::ScrollDown => state.scroll += 3,
            MouseEventKind::Moved => {
                if let Some(hit) = state.hits.iter().find(|h| h.0.contains(at)) {
                    state.cursor = hit.1;
                    state.followed = Some(hit.1);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let hit = state.hits.iter().find(|h| h.0.contains(at)).map(|h| h.1);
                if let Some(index) = hit {
                    self.project_chosen(index);
                } else if !rect.contains(at) {
                    self.overlays.pop();
                }
            }
            _ => {}
        }
    }
}
