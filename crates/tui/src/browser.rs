//! The "Attach file" window: walks the folders of the machine e3code runs on.
use crate::app::{App, Overlay};
use crate::editor::Editor;
use crate::popup::panel;
use crate::text::{truncate, width};
use e3_core::Command;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::path::{Path, PathBuf};

pub struct Entry {
    name: String,
    folder: bool,
    size: u64,
}

pub struct State {
    folder: PathBuf,
    entries: Vec<Entry>,
    /// Choosing a project's folder rather than a file.
    folders_only: bool,
    /// Why the folder could not be listed.
    error: Option<String>,
    filter: Editor,
    cursor: usize,
    scroll: usize,
    /// The cursor `scroll` was last adjusted to keep in view.
    followed: Option<usize>,
    hits: Vec<(Rect, Target)>,
}

/// Stands in the list for the folder being shown.
const THIS: usize = usize::MAX;

#[derive(Clone, Copy)]
enum Target {
    Up,
    Entry(usize),
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Folders first, each group by name.
fn list(folder: &Path) -> std::io::Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = std::fs::read_dir(folder)?
        .filter_map(Result::ok)
        .map(|found| {
            // Follows links, so a linked folder opens like a folder.
            let data = std::fs::metadata(found.path()).ok();
            Entry {
                name: found.file_name().to_string_lossy().into_owned(),
                folder: data.as_ref().is_some_and(|d| d.is_dir()),
                size: data.map_or(0, |d| d.len()),
            }
        })
        .collect();
    entries.sort_by_cached_key(|e| (!e.folder, e.name.to_lowercase()));
    Ok(entries)
}

impl State {
    pub fn new(folder: Option<PathBuf>, folders_only: bool) -> Self {
        let folder = folder
            .filter(|f| f.is_dir())
            .or_else(home)
            .unwrap_or_else(|| "/".into());
        let mut state = Self {
            folder: PathBuf::new(),
            entries: Vec::new(),
            folders_only,
            error: None,
            filter: Editor::default(),
            cursor: 0,
            scroll: 0,
            followed: None,
            hits: Vec::new(),
        };
        state.open(folder);
        state
    }

    fn open(&mut self, folder: PathBuf) {
        (self.entries, self.error) = match list(&folder) {
            Ok(entries) => (entries, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        self.folder = folder;
        self.filter = Editor::default();
        (self.cursor, self.scroll, self.followed) = (0, 0, None);
    }

    /// Opens the parent, leaving the folder just left under the cursor.
    fn up(&mut self) {
        let Some(parent) = self.folder.parent().map(Path::to_path_buf) else {
            return;
        };
        let left = self
            .folder
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        self.open(parent);
        if let Some(left) = left {
            self.cursor = self
                .matches()
                .iter()
                .position(|&i| i != THIS && self.entries[i].name == left)
                .unwrap_or(0);
        }
    }

    /// Entries the filter lets through. Hidden ones show once it starts with a dot.
    fn matches(&self) -> Vec<usize> {
        let filter = self.filter.text().to_lowercase();
        // Choosing a folder starts with the one on screen.
        let this = (self.folders_only && filter.is_empty()).then_some(THIS);
        this.into_iter()
            .chain((0..self.entries.len()).filter(|&i| {
                if self.folders_only && !self.entries[i].folder {
                    return false;
                }
                let name = self.entries[i].name.to_lowercase();
                (filter.starts_with('.') || !name.starts_with('.')) && name.contains(&filter)
            }))
            .collect()
    }

    /// A typed or pasted path jumps there; returns the file it names, if it names one.
    pub fn follow(&mut self) -> Option<PathBuf> {
        let typed = self
            .filter
            .text()
            .trim()
            .trim_matches(['\'', '"'])
            .to_string();
        let path = match typed.strip_prefix("~/") {
            Some(rest) => home()?.join(rest),
            None if typed == "~" => home()?,
            None if typed.starts_with('/') => PathBuf::from(&typed),
            None => return None,
        };
        if path.is_file() && !self.folders_only {
            return Some(path);
        }
        // A folder is entered once its slash is typed, so names can still be completed.
        if (typed.ends_with('/') || typed == "~") && path.is_dir() {
            self.open(path.components().collect());
        }
        None
    }

    pub fn insert(&mut self, text: &str) {
        self.filter.insert(text.trim());
        (self.cursor, self.followed) = (0, None);
    }

    /// A project's folder is on the server, which may have one this machine does not.
    fn remote_path(&self) -> Option<PathBuf> {
        let typed = self.filter.text().trim();
        (self.folders_only && typed.starts_with('/') && !Path::new(typed).exists())
            .then(|| typed.into())
    }

    /// Enters the folder under `index`, or returns the file there.
    fn choose(&mut self, index: usize) -> Option<PathBuf> {
        let found = *self.matches().get(index)?;
        if found == THIS {
            return Some(self.folder.clone());
        }
        let entry = &self.entries[found];
        let path = self.folder.join(&entry.name);
        if entry.folder {
            self.open(path);
            return None;
        }
        Some(path)
    }
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.0} kB", bytes as f64 / 1e3),
        _ => format!("{:.1} MB", bytes as f64 / 1e6),
    }
}

/// The end of a long path says more than its start.
fn shown(folder: &Path, max: usize) -> String {
    let text = match home().and_then(|h| folder.strip_prefix(h).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => folder.display().to_string(),
    };
    let count = text.chars().count();
    if count <= max {
        return text;
    }
    let tail: String = text.chars().skip(count - max.saturating_sub(1)).collect();
    format!("…{tail}")
}

pub fn draw(frame: &mut Frame, app: &App, state: &mut State) -> Rect {
    let theme = &app.theme;
    let area = frame.area();
    let w = 72.min(area.width.saturating_sub(2));
    let h = 22.min(area.height.saturating_sub(2));
    let rect = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);
    let title = if state.folders_only {
        "Add project"
    } else {
        "Attach a file"
    };
    let inner = panel(frame, app, rect, title);
    state.hits.clear();
    let max = usize::from(inner.width.saturating_sub(2));
    let line =
        |y: u16| Rect::new(inner.x + 1, y, inner.width.saturating_sub(2), 1).intersection(rect);
    let mut put = |at: Rect, content: Line| frame.render_widget(Paragraph::new(content), at);

    let up = line(inner.y);
    let path = shown(&state.folder, max.saturating_sub(3));
    put(
        up,
        Line::from(vec![
            Span::styled("‹ ", theme.accent()),
            Span::styled(path, theme.bold()),
        ]),
    );
    state.hits.push((up, Target::Up));

    let search = line(inner.y + 1);
    let typed = state.filter.text();
    let content = if typed.is_empty() {
        Span::styled("Type to filter, or paste a path", theme.faint())
    } else {
        Span::styled(truncate(typed, max.saturating_sub(3)), theme.text())
    };
    put(
        search,
        Line::from(vec![Span::styled("⌕ ", theme.muted()), content]),
    );

    let matches = state.matches();
    state.cursor = state.cursor.min(matches.len().saturating_sub(1));
    let room = usize::from(inner.height.saturating_sub(4));
    if state.followed != Some(state.cursor) {
        state.followed = Some(state.cursor);
        state.scroll = state
            .scroll
            .clamp((state.cursor + 1).saturating_sub(room), state.cursor);
    }
    state.scroll = state.scroll.min(matches.len().saturating_sub(room));
    let top = inner.y + 3;
    for (row, (index, &i)) in matches
        .iter()
        .enumerate()
        .skip(state.scroll)
        .take(room)
        .enumerate()
    {
        let at = line(top + row as u16);
        let (mark, label, detail) = if i == THIS {
            ("✓ ", "Add this folder".to_string(), String::new())
        } else if let entry = &state.entries[i]
            && entry.folder
        {
            ("▸ ", format!("{}/", entry.name), String::new())
        } else {
            let entry = &state.entries[i];
            ("▤ ", entry.name.clone(), size(entry.size))
        };
        let label = truncate(&label, max.saturating_sub(width(&detail) + 4));
        let gap = max.saturating_sub(width(mark) + width(&label) + width(&detail));
        let mut content = Line::from(vec![
            Span::styled(mark, theme.muted()),
            Span::styled(label, theme.text()),
            Span::raw(" ".repeat(gap)),
            Span::styled(detail, theme.faint()),
        ]);
        if index == state.cursor {
            content = content.style(ratatui::style::Style::new().bg(theme.popup_active));
        }
        put(at, content);
        state.hits.push((at, Target::Entry(index)));
    }
    if matches.is_empty() {
        let text = state.error.as_deref().unwrap_or("Nothing here");
        put(line(top), Line::styled(truncate(text, max), theme.muted()));
    }
    put(
        line(inner.bottom().saturating_sub(1)),
        Line::styled(
            if state.folders_only {
                "enter open/add · ← up · . hidden · esc close"
            } else {
                "enter open/attach · ← up · . hidden · esc close"
            },
            theme.faint(),
        ),
    );
    let column = search.x + 2 + width(state.filter.text()) as u16;
    frame.set_cursor_position(Position::new(column.min(search.right()), search.y));
    rect
}

impl App {
    pub fn open_browser(&mut self) {
        let folder = self.cwd().map(PathBuf::from);
        self.overlays.push(Overlay::Files {
            state: State::new(folder, false),
            rect: Rect::default(),
        });
    }

    pub fn open_folder_browser(&mut self) {
        self.overlays.push(Overlay::Files {
            state: State::new(None, true),
            rect: Rect::default(),
        });
    }

    fn attach_chosen(&mut self, chosen: Option<PathBuf>) {
        let Some(path) = chosen else {
            return;
        };
        let folder = matches!(
            self.overlays.pop(),
            Some(Overlay::Files { state, .. }) if state.folders_only
        );
        if folder {
            self.send(Command::AddProject {
                path: path.display().to_string(),
            });
        } else {
            self.upload(path, false);
        }
    }

    pub fn browser_paste(&mut self, text: &str) {
        let Some(Overlay::Files { state, .. }) = self.overlays.last_mut() else {
            return;
        };
        state.insert(text);
        // A pasted folder opens; a pasted file waits for enter.
        state.follow();
    }

    pub fn browser_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let Some(Overlay::Files { state, .. }) = self.overlays.last_mut() else {
            return;
        };
        let last = state.matches().len().saturating_sub(1);
        let empty = state.filter.is_empty();
        let chosen = match key.code {
            KeyCode::Esc => {
                self.overlays.pop();
                return;
            }
            KeyCode::Up => {
                state.cursor = state.cursor.saturating_sub(1);
                None
            }
            KeyCode::Down => {
                state.cursor = (state.cursor + 1).min(last);
                None
            }
            KeyCode::PageUp => {
                state.cursor = state.cursor.saturating_sub(10);
                None
            }
            KeyCode::PageDown => {
                state.cursor = (state.cursor + 10).min(last);
                None
            }
            KeyCode::Left | KeyCode::Backspace if empty && !ctrl => {
                state.up();
                None
            }
            KeyCode::Right if empty => {
                let folder = state
                    .matches()
                    .get(state.cursor)
                    .is_some_and(|&i| i != THIS && state.entries[i].folder);
                if folder {
                    state.choose(state.cursor);
                }
                None
            }
            KeyCode::Enter | KeyCode::Tab => state
                .follow()
                .or_else(|| state.choose(state.cursor))
                .or_else(|| state.remote_path()),
            _ => {
                if state.filter.key(key) {
                    (state.cursor, state.followed) = (0, None);
                    state.follow();
                }
                None
            }
        };
        self.attach_chosen(chosen);
    }

    pub fn browser_mouse(&mut self, at: Position, kind: MouseEventKind) {
        let Some(Overlay::Files { state, rect }) = self.overlays.last_mut() else {
            return;
        };
        match kind {
            MouseEventKind::ScrollUp => state.scroll = state.scroll.saturating_sub(3),
            // Drawing clamps this to the end of the list.
            MouseEventKind::ScrollDown => state.scroll += 3,
            MouseEventKind::Down(MouseButton::Left) => {
                let hit = state.hits.iter().find(|h| h.0.contains(at)).map(|h| h.1);
                let chosen = match hit {
                    Some(Target::Up) => {
                        state.up();
                        None
                    }
                    Some(Target::Entry(index)) => state.choose(index),
                    None if !rect.contains(at) => {
                        self.overlays.pop();
                        return;
                    }
                    None => None,
                };
                self.attach_chosen(chosen);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_folders_and_filters() {
        let root = std::env::temp_dir().join(format!("e3-browse-{}", std::process::id()));
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/note.txt"), "hi").unwrap();
        std::fs::write(root.join("alpha.txt"), "hi").unwrap();
        std::fs::write(root.join(".secret"), "hi").unwrap();
        let mut state = State::new(Some(root.clone()), false);
        let names = |s: &State| -> Vec<String> {
            s.matches()
                .iter()
                .map(|&i| s.entries[i].name.clone())
                .collect()
        };
        assert_eq!(names(&state), ["sub", "alpha.txt"]);
        state.insert(".s");
        assert_eq!(names(&state), [".secret"]);
        state.filter = Editor::default();
        assert_eq!(state.choose(0), None);
        assert_eq!(state.choose(0), Some(root.join("sub/note.txt")));
        state.up();
        assert_eq!((state.folder.clone(), state.cursor), (root.clone(), 0));
        state.insert(&format!("{}/sub/note.txt", root.display()));
        assert_eq!(state.follow(), Some(root.join("sub/note.txt")));
        std::fs::remove_dir_all(root).unwrap();
    }
}
