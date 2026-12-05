//! The model picker, as the app has it: favourites and providers down the side, a
//! searchable list in the middle and the chosen model's options on the right.
//! Favourites are a server setting, so they are shared with the app.
use crate::app::{Act, App, Overlay};
use crate::editor::Editor;
use crate::text::{one_line, sanitize, truncate, width};
use e3_core::ModelSelection;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use serde_json::{Value, json};

const RAIL: u16 = 5;
const OPTIONS: u16 = 26;
const HEIGHT: u16 = 22;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tab {
    Favorites,
    Provider(String),
}

#[derive(Debug, Clone)]
pub enum Target {
    Tab(Tab),
    Model(usize),
    Star(usize),
    Option(ModelSelection),
    Access,
}

#[derive(Debug)]
pub struct State {
    /// The composer button the picker rises from.
    at: Position,
    tab: Tab,
    search: Editor,
    cursor: usize,
    scroll: usize,
    followed: Option<usize>,
    hits: Vec<(Rect, Target)>,
}

/// A model on offer.
#[derive(Clone)]
struct Choice {
    instance: String,
    slug: String,
    name: String,
}

fn favorites(app: &App) -> Vec<(String, String)> {
    let list = app
        .server_settings
        .as_ref()
        .and_then(|s| s["favorites"].as_array());
    list.into_iter()
        .flatten()
        .filter_map(|f| Some((f["provider"].as_str()?.into(), f["model"].as_str()?.into())))
        .collect()
}

/// Models of the tab, or every match while searching. Provider order, then model order.
fn choices(app: &App, state: &State) -> Vec<Choice> {
    let query = state.search.text().to_lowercase();
    let starred = favorites(app);
    app.providers
        .iter()
        .flat_map(|p| p.models.iter().map(move |m| (p, m)))
        .filter(|(p, m)| {
            if !query.is_empty() {
                let text = format!("{} {} {}", m.name, m.slug, p.name).to_lowercase();
                query.split_whitespace().all(|word| text.contains(word))
            } else {
                match &state.tab {
                    Tab::Favorites => starred
                        .iter()
                        .any(|f| f.0 == p.instance_id && f.1 == m.slug),
                    Tab::Provider(id) => *id == p.instance_id,
                }
            }
        })
        .map(|(p, m)| Choice {
            instance: p.instance_id.clone(),
            slug: m.slug.clone(),
            name: sanitize(&m.name),
        })
        .collect()
}

fn selection(choice: &Choice) -> ModelSelection {
    ModelSelection {
        instance_id: choice.instance.clone(),
        model: choice.slug.clone(),
        options: Vec::new(),
    }
}

fn tabs(app: &App) -> Vec<Tab> {
    std::iter::once(Tab::Favorites)
        .chain(
            app.providers
                .iter()
                .filter(|p| !p.models.is_empty())
                .map(|p| Tab::Provider(p.instance_id.clone())),
        )
        .collect()
}

pub fn draw(frame: &mut Frame, app: &App, state: &mut State) -> Rect {
    let theme = &app.theme;
    let area = frame.area();
    let current = app.selection_model().cloned().unwrap_or_default();
    let options = app
        .model(&current)
        .map(|m| m.options.clone())
        .unwrap_or_default();
    let side = if area.width >= 80 && !options.is_empty() {
        OPTIONS
    } else {
        0
    };
    let w = (RAIL + 46 + side).min(area.width);
    // Above the button when there is room, never past the screen.
    let h = HEIGHT.min(area.height);
    let h = if state.at.y >= 10 {
        h.min(state.at.y)
    } else {
        h
    };
    let x = (state.at.x + 12)
        .saturating_sub(w)
        .min(area.width.saturating_sub(w));
    let y = state.at.y.saturating_sub(h);
    let rect = Rect::new(x, y, w, h);
    let base = Style::new().fg(theme.text).bg(theme.popup);
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme.color(theme.border).bg(theme.popup))
        .style(base);
    let inside = block.inner(rect);
    frame.render_widget(block, rect);
    state.hits.clear();
    if inside.height < 5 || inside.width < 24 {
        return rect;
    }
    let border = theme.color(theme.border);
    let mut put = |r: Rect, line: Line| {
        frame.render_widget(Paragraph::new(line).style(base), r.intersection(inside));
    };

    // Rail.
    let searching = !state.search.is_empty();
    for (y, tab) in (inside.y..inside.bottom()).step_by(2).zip(tabs(app)) {
        let active = !searching && tab == state.tab;
        let mark = match &tab {
            Tab::Favorites => Span::styled("★", theme.color(theme.yellow)),
            Tab::Provider(id) => crate::view::provider_mark(app, id),
        };
        let bar = if active { "▐" } else { " " };
        let at = Rect::new(inside.x, y, RAIL - 1, 1);
        put(
            at,
            Line::from(vec![
                Span::raw(" "),
                mark,
                Span::styled(format!(" {bar}"), theme.accent()),
            ]),
        );
        state.hits.push((at, Target::Tab(tab)));
    }
    for y in inside.y..inside.bottom() {
        put(
            Rect::new(inside.x + RAIL - 1, y, 1, 1),
            Line::styled("│", border),
        );
    }

    // Search and list.
    let x = inside.x + RAIL;
    let right = if side > 0 { side + 1 } else { 0 };
    let list_width = inside.width.saturating_sub(RAIL + right);
    let query = if searching {
        Span::styled(
            one_line(state.search.text(), usize::from(list_width) - 3),
            theme.text(),
        )
    } else {
        Span::styled("Search models…", theme.faint())
    };
    put(
        Rect::new(x, inside.y, list_width, 1),
        Line::from(vec![Span::styled("⌕ ", theme.muted()), query]),
    );
    put(
        Rect::new(x, inside.y + 1, list_width, 1),
        Line::styled("─".repeat(list_width.into()), theme.accent()),
    );
    let list = Rect::new(x, inside.y + 2, list_width, inside.height - 3);
    let rows = choices(app, state);
    state.cursor = state.cursor.min(rows.len().saturating_sub(1));
    let height = usize::from(list.height);
    if state.followed != Some(state.cursor) {
        state.scroll = state
            .scroll
            .clamp((state.cursor + 1).saturating_sub(height), state.cursor);
        state.followed = Some(state.cursor);
    }
    state.scroll = state.scroll.min(rows.len().saturating_sub(height));
    let starred = favorites(app);
    if rows.is_empty() {
        let text = match state.tab {
            Tab::Favorites if !searching => "No favorites yet. Press ☆ on a model.",
            _ => "No models found.",
        };
        put(
            Rect::new(list.x, list.y, list.width, 1),
            Line::styled(truncate(text, list.width.into()), theme.muted()),
        );
    }
    // Everything under the favorites tab is one, so its rows need no star to say so.
    let stars = searching || !matches!(state.tab, Tab::Favorites);
    for (row, (index, choice)) in rows
        .iter()
        .enumerate()
        .skip(state.scroll)
        .take(height)
        .enumerate()
    {
        let y = list.y + row as u16;
        let active = index == state.cursor;
        let fill = if active {
            Style::new().bg(theme.popup_active)
        } else {
            Style::new()
        };
        let chosen = current.instance_id == choice.instance && current.model == choice.slug;
        let star = starred
            .iter()
            .any(|f| f.0 == choice.instance && f.1 == choice.slug);
        let hint = if index < 9 {
            format!("ctrl+{}", index + 1)
        } else {
            String::new()
        };
        let room = usize::from(list.width).saturating_sub(18);
        let name = truncate(&choice.name, room);
        let check = if chosen { " ✓" } else { "  " };
        let gap = usize::from(list.width).saturating_sub(width(&name) + 16);
        let mark = crate::view::provider_mark(app, &choice.instance);
        let line = Line::from(vec![
            Span::raw(" "),
            mark,
            Span::raw(" "),
            Span::styled(name, theme.text()),
            Span::styled(check, theme.accent()),
            Span::raw(" ".repeat(gap)),
            Span::styled(
                match (stars, star) {
                    (false, _) => "   ",
                    (true, true) => " ★ ",
                    (true, false) => " ☆ ",
                },
                if star {
                    theme.color(theme.yellow)
                } else {
                    theme.faint()
                },
            ),
            Span::styled(format!("{hint:>6} "), theme.faint()),
        ])
        .style(fill);
        put(Rect::new(list.x, y, list.width, 1), line);
        let star_at = Rect::new(list.right().saturating_sub(10), y, 3, 1);
        state
            .hits
            .push((Rect::new(list.x, y, list.width, 1), Target::Model(index)));
        if stars {
            state.hits.push((star_at, Target::Star(index)));
        }
    }
    put(
        Rect::new(x, inside.bottom() - 1, list_width, 1),
        Line::styled(
            truncate(
                "ctrl+s favorite · tab list · enter choose",
                list_width.into(),
            ),
            theme.faint(),
        ),
    );

    // The chosen model's options.
    if side > 0 {
        let x = inside.right() - side;
        for y in inside.y..inside.bottom() {
            put(Rect::new(x - 1, y, 1, 1), Line::styled("│", border));
        }
        let mut y = inside.y;
        let end = inside.bottom() - 1;
        for option in &options {
            if y >= end {
                break;
            }
            let heading = one_line(&option.label, usize::from(side) - 2);
            put(
                Rect::new(x + 1, y, side - 1, 1),
                Line::styled(heading, theme.muted()),
            );
            y += 1;
            let chosen = current
                .options
                .iter()
                .find(|o| o.0 == option.id)
                .map(|o| &o.1);
            for (value, label, default) in &option.choices {
                if y >= end {
                    break;
                }
                let on = chosen.map_or(*default, |c| c == value);
                let note = if on {
                    "✓"
                } else if *default {
                    "Default"
                } else {
                    ""
                };
                let label = one_line(label, usize::from(side).saturating_sub(12));
                let gap = usize::from(side).saturating_sub(width(&label) + width(note) + 3);
                let at = Rect::new(x + 1, y, side - 1, 1);
                put(
                    at,
                    Line::from(vec![
                        Span::styled(label, theme.text()),
                        Span::raw(" ".repeat(gap)),
                        Span::styled(note, if on { theme.accent() } else { theme.faint() }),
                    ]),
                );
                let mut next = current.clone();
                next.options.retain(|o| o.0 != option.id);
                next.options.push((option.id.clone(), value.clone()));
                state.hits.push((at, Target::Option(next)));
                y += 1;
            }
            y += 1;
        }
        let access = format!("⛨ {} ⌃", crate::view::runtime_label(app.runtime()));
        let at = Rect::new(x + 1, inside.bottom() - 1, width(&access) as u16, 1);
        put(at, Line::styled(access, theme.muted()));
        state.hits.push((at, Target::Access));
    }
    rect
}

impl App {
    pub fn open_model_picker(&mut self, at: Position) {
        let current = self.selection_model().cloned().unwrap_or_default();
        let starred = favorites(self);
        // Favourites first, as long as one of them can be chosen.
        let usable = self.providers.iter().any(|p| {
            p.models.iter().any(|m| {
                starred
                    .iter()
                    .any(|f| f.0 == p.instance_id && f.1 == m.slug)
            })
        });
        let tab = if usable {
            Tab::Favorites
        } else {
            Tab::Provider(current.instance_id.clone())
        };
        let mut state = State {
            at,
            tab,
            search: Editor::default(),
            cursor: 0,
            scroll: 0,
            followed: None,
            hits: Vec::new(),
        };
        state.cursor = choices(self, &state)
            .iter()
            .position(|c| c.instance == current.instance_id && c.slug == current.model)
            .unwrap_or(0);
        self.overlays.push(Overlay::Models {
            state,
            rect: Rect::default(),
        });
    }

    fn toggle_favorite(&mut self, choice: &Choice) {
        // Writing a list built without the saved one would erase it.
        let Some(settings) = &self.server_settings else {
            return self.notify("Favorites are still loading.", false);
        };
        let mut list = settings["favorites"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let same = |f: &Value| f["provider"] == choice.instance && f["model"] == choice.slug;
        if list.iter().any(same) {
            list.retain(|f| !same(f));
        } else {
            list.push(json!({"provider": choice.instance, "model": choice.slug}));
        }
        self.run(Act::ServerSetting(json!({ "favorites": list })));
    }

    fn picker_target(&mut self, target: Target) {
        let Some(Overlay::Models { state, .. }) = self.overlays.last_mut() else {
            return;
        };
        match target {
            Target::Tab(tab) => {
                state.tab = tab;
                state.search = Editor::default();
                state.cursor = 0;
                state.scroll = 0;
                state.followed = None;
            }
            Target::Model(index) | Target::Star(index) => {
                let star = matches!(target, Target::Star(_));
                let Some(Overlay::Models { state, .. }) = self.overlays.last() else {
                    return;
                };
                let Some(choice) = choices(self, state).get(index).cloned() else {
                    return;
                };
                if star {
                    self.toggle_favorite(&choice);
                } else {
                    if let Some(Overlay::Models { state, .. }) = self.overlays.last_mut() {
                        state.cursor = index;
                    }
                    if self.selection_model().is_none_or(|current| {
                        current.instance_id != choice.instance || current.model != choice.slug
                    }) {
                        self.run(Act::SetModel(selection(&choice)));
                    }
                }
            }
            Target::Option(next) => self.run(Act::SetModel(next)),
            Target::Access => self.run(Act::AccessMenu),
        }
    }

    pub fn picker_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let all = tabs(self);
        let Some(Overlay::Models { state, .. }) = self.overlays.last() else {
            return;
        };
        let count = choices(self, state).len();
        let (cursor, tab) = (state.cursor, state.tab.clone());
        let at = all.iter().position(|t| *t == tab).unwrap_or(0);
        let target = match key.code {
            KeyCode::Enter => Target::Model(cursor),
            KeyCode::Char('s') if ctrl => Target::Star(cursor),
            KeyCode::Char(c @ '1'..='9') if ctrl => Target::Model(c as usize - '1' as usize),
            KeyCode::Tab | KeyCode::Right => Target::Tab(all[(at + 1) % all.len()].clone()),
            KeyCode::BackTab | KeyCode::Left => {
                Target::Tab(all[(at + all.len() - 1) % all.len()].clone())
            }
            code => {
                let Some(Overlay::Models { state, .. }) = self.overlays.last_mut() else {
                    return;
                };
                match code {
                    KeyCode::Up => state.cursor = cursor.saturating_sub(1),
                    KeyCode::Down => state.cursor = (cursor + 1).min(count.saturating_sub(1)),
                    _ => {
                        if state.search.key(key) {
                            state.cursor = 0;
                            state.followed = None;
                        }
                    }
                }
                return;
            }
        };
        self.picker_target(target);
    }

    pub fn picker_mouse(&mut self, at: Position, kind: MouseEventKind) {
        let Some(Overlay::Models { state, rect }) = self.overlays.last_mut() else {
            return;
        };
        match kind {
            MouseEventKind::ScrollUp => state.scroll = state.scroll.saturating_sub(3),
            // Drawing clamps this to the end of the list.
            MouseEventKind::ScrollDown => state.scroll += 3,
            MouseEventKind::Down(MouseButton::Left) => {
                // The star sits on top of its row, so the later hit wins.
                let hit = state.hits.iter().rev().find(|h| h.0.contains(at)).cloned();
                if let Some((_, target)) = hit {
                    self.picker_target(target);
                } else if !rect.contains(at) {
                    self.overlays.pop();
                }
            }
            _ => {}
        }
    }
}
