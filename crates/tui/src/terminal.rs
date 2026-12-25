//! The terminal pane under the chat, as in the app. The shells run on the T3 Code
//! server; this draws their output and sends them keys.
use crate::app::{Act, App, Hit};
use crate::text::{one_line, width};
use e3_core::{
    Command, DEFAULT_TERMINAL_ID, TerminalAction, TerminalSummary, TerminalUpdate, next_terminal_id,
};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::collections::{HashMap, HashSet};

const SCROLLBACK: usize = 5_000;

/// The shell being shown: only its output is streamed.
struct Attached {
    thread: String,
    id: String,
    parser: vt100::Parser,
    /// The pane's size, as last told to the server.
    size: (u16, u16),
    exited: bool,
    /// A shell found already dead is restarted once, not over and over.
    restarted: bool,
    note: Option<String>,
    scroll: usize,
}

#[derive(Default)]
pub struct Pane {
    /// Threads whose pane is open.
    open: HashSet<String>,
    chosen: HashMap<String, String>,
    lists: HashMap<String, Vec<TerminalSummary>>,
    /// Thread ids set aside for new-thread composers, by project.
    drafts: HashMap<String, String>,
    /// Those of `drafts` that the server has listed as threads.
    created: HashSet<String>,
    attached: Option<Attached>,
    /// A command waiting for its thread's shell to be ready.
    queued: Option<(String, String)>,
    /// Keys go to the shell.
    pub focused: bool,
    /// Where the shell's screen was last drawn.
    pub area: Rect,
}

/// What the shell is asking the terminal, which a terminal has to answer.
pub(crate) fn replies(output: &str, cursor: (u16, u16)) -> Vec<String> {
    let mut out = Vec::new();
    if output.contains("\x1b[6n") {
        out.push(format!("\x1b[{};{}R", cursor.0 + 1, cursor.1 + 1));
    }
    if output.contains("\x1b[c") || output.contains("\x1b[0c") {
        out.push("\x1b[?1;2c".into());
    }
    out
}

/// The bytes a terminal sends for a key.
pub fn encode(key: KeyEvent, application_cursor: bool) -> Option<String> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let cursor = |end: char| {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{end}")
        } else if application_cursor {
            format!("\x1bO{end}")
        } else {
            format!("\x1b[{end}")
        }
    };
    let tilde = |code: u8| {
        if modifier > 1 {
            format!("\x1b[{code};{modifier}~")
        } else {
            format!("\x1b[{code}~")
        }
    };
    let escaped = |text: String| if alt { format!("\x1b{text}") } else { text };
    Some(match key.code {
        KeyCode::Char(c) if ctrl => {
            let byte = match c.to_ascii_lowercase() {
                letter @ 'a'..='z' => letter as u8 - b'a' + 1,
                ' ' | '@' => 0,
                '[' => 27,
                '\\' => 28,
                ']' => 29,
                '^' => 30,
                '_' | '/' => 31,
                _ => return None,
            };
            escaped(char::from(byte).to_string())
        }
        KeyCode::Char(c) => escaped(c.to_string()),
        KeyCode::Enter => escaped("\r".into()),
        // ctrl+backspace deletes a word in most shells as ctrl+h or ctrl+w.
        KeyCode::Backspace if ctrl => "\x08".into(),
        KeyCode::Backspace => escaped("\x7f".into()),
        KeyCode::Tab => "\t".into(),
        KeyCode::BackTab => "\x1b[Z".into(),
        KeyCode::Esc => "\x1b".into(),
        KeyCode::Up => cursor('A'),
        KeyCode::Down => cursor('B'),
        KeyCode::Right => cursor('C'),
        KeyCode::Left => cursor('D'),
        KeyCode::Home => cursor('H'),
        KeyCode::End => cursor('F'),
        KeyCode::Insert => tilde(2),
        KeyCode::Delete => tilde(3),
        KeyCode::PageUp => tilde(5),
        KeyCode::PageDown => tilde(6),
        KeyCode::F(n @ 1..=4) => format!("\x1bO{}", char::from(b'P' + n - 1)),
        KeyCode::F(n @ 5..=12) => tilde([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)]),
        _ => return None,
    })
}

/// The key that opens and closes the pane, even from inside it.
pub fn is_toggle(key: KeyEvent) -> bool {
    // Terminals without the keyboard protocol send ctrl+` as ctrl+space.
    key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('`' | ' '))
}

impl App {
    /// The thread the pane belongs to: for a new thread, the id it will be created with.
    fn terminal_thread(&self) -> Option<String> {
        match &self.pending {
            Some(p) => self.terminal.drafts.get(&p.project_id).cloned(),
            None => self.selected.clone(),
        }
    }

    /// The id a new thread must be created with to keep the terminal opened for it.
    pub fn draft_thread_id(&self) -> Option<String> {
        let project = &self.pending.as_ref()?.project_id;
        self.terminal.drafts.get(project).cloned()
    }

    pub fn finish_draft_thread(&mut self, id: &str) {
        self.terminal.drafts.retain(|_, draft| draft != id);
        self.terminal.created.remove(id);
    }

    /// The id for the thread about to be created. Trying again uses the same one, so the
    /// server refuses to create a second thread if the first attempt did get through.
    pub fn reserve_draft_thread(&mut self) -> Option<String> {
        let project = self.pending.as_ref()?.project_id.clone();
        if let Some(id) = self.draft_thread_id()
            && self.terminal.created.contains(&id)
            && self.summary(&id).is_none()
        {
            // Created, then deleted or archived: the id can never be used again.
            self.finish_draft_thread(&id);
        }
        let id = self
            .terminal
            .drafts
            .entry(project)
            .or_insert_with(|| uuid::Uuid::new_v4().to_string());
        Some(id.clone())
    }

    pub fn note_created_drafts(&mut self) {
        let created: Vec<String> = self
            .terminal
            .drafts
            .values()
            .filter(|id| self.threads().any(|thread| thread.id == **id))
            .cloned()
            .collect();
        self.terminal.created.extend(created);
    }

    pub fn terminal_open(&self) -> bool {
        self.terminal_thread()
            .is_some_and(|t| self.terminal.open.contains(&t))
    }

    pub fn toggle_terminal(&mut self) {
        if let Some(project) = self.pending.as_ref().map(|p| p.project_id.clone()) {
            self.terminal
                .drafts
                .entry(project)
                .or_insert_with(|| uuid::Uuid::new_v4().to_string());
        }
        let Some(thread) = self.terminal_thread() else {
            return self.notify("Open a thread to use its terminal.", false);
        };
        let opening = !self.terminal.open.remove(&thread);
        if opening {
            self.terminal.open.insert(thread);
        } else {
            self.detach_terminal();
        }
        self.terminal.focused = opening;
    }

    /// Shows the thread's terminal and runs `command` there. A shell that is busy with
    /// something is left alone, and a new one opened instead.
    pub fn run_in_terminal(&mut self, command: String) {
        if !self.terminal_open() {
            self.toggle_terminal();
        }
        let Some(thread) = self.terminal_thread() else {
            return;
        };
        self.terminal.focused = true;
        let chosen = self.terminal.chosen.get(&thread);
        let busy = self.terminal.lists.get(&thread).is_some_and(|list| {
            let shown = chosen.or_else(|| list.first().map(|t| &t.id));
            list.iter()
                .any(|t| Some(&t.id) == shown && t.has_running_subprocess)
        });
        if busy {
            self.new_terminal();
        }
        let chosen = self.terminal.chosen.get(&thread);
        let ready = !busy
            && self.terminal.attached.as_ref().is_some_and(|a| {
                a.thread == thread && Some(&a.id) == chosen && a.note.is_none() && !a.exited
            });
        self.terminal.queued = Some((thread, command));
        if ready {
            self.run_queued();
        }
    }

    fn run_queued(&mut self) {
        let attached = self.terminal.attached.as_ref();
        let here = self
            .terminal
            .queued
            .as_ref()
            .is_some_and(|(thread, _)| attached.is_some_and(|a| a.thread == *thread));
        if here && let Some((_, command)) = self.terminal.queued.take() {
            self.terminal_paste(&command);
            self.terminal_write("\r".into());
        }
    }

    fn terminal_command(&mut self, thread: String, id: String, action: TerminalAction) {
        self.send(Command::Terminal {
            thread_id: thread,
            terminal_id: id,
            action,
        });
    }

    fn detach_terminal(&mut self) {
        if let Some(old) = self.terminal.attached.take() {
            self.terminal_command(old.thread, old.id, TerminalAction::Detach);
        }
    }

    /// Attaches the shell the pane should show, at the size it has room for.
    fn sync_terminal(&mut self, cols: u16, rows: u16) {
        let Some(thread) = self.terminal_thread() else {
            return;
        };
        let id = self
            .terminal
            .chosen
            .get(&thread)
            .cloned()
            .or_else(|| Some(self.terminal.lists.get(&thread)?.first()?.id.clone()))
            .unwrap_or_else(|| DEFAULT_TERMINAL_ID.to_string());
        let same = self
            .terminal
            .attached
            .as_ref()
            .is_some_and(|a| a.thread == thread && a.id == id);
        if !same {
            self.detach_terminal();
            let action = match &self.pending {
                Some(p) => TerminalAction::OpenDraft {
                    project_id: p.project_id.clone(),
                    worktree_path: None,
                    cols,
                    rows,
                },
                None => TerminalAction::Open { cols, rows },
            };
            self.terminal.chosen.insert(thread.clone(), id.clone());
            self.terminal.attached = Some(Attached {
                thread: thread.clone(),
                id: id.clone(),
                parser: vt100::Parser::new(rows, cols, SCROLLBACK),
                size: (cols, rows),
                exited: false,
                restarted: false,
                note: Some("Starting terminal…".into()),
                scroll: 0,
            });
            self.terminal_command(thread, id, action);
        } else if let Some(attached) = &mut self.terminal.attached
            && attached.size != (cols, rows)
        {
            attached.size = (cols, rows);
            attached.parser.set_size(rows, cols);
            self.terminal_command(thread, id, TerminalAction::Resize { cols, rows });
        }
    }

    pub fn terminal_list(&mut self, thread: String, terminals: Vec<TerminalSummary>) {
        self.terminal.lists.insert(thread, terminals);
    }

    pub fn terminal_update(&mut self, thread: String, id: String, update: TerminalUpdate) {
        let Some(attached) = self
            .terminal
            .attached
            .as_mut()
            .filter(|a| a.thread == thread && a.id == id)
        else {
            return;
        };
        let (cols, rows) = attached.size;
        let fresh = || vt100::Parser::new(rows, cols, SCROLLBACK);
        let mut answers = Vec::new();
        match update {
            TerminalUpdate::Snapshot(snapshot) => {
                attached.parser = fresh();
                attached.parser.process(snapshot.history.as_bytes());
                attached.note = snapshot.error;
                attached.exited = snapshot.exit_code.is_some() || snapshot.exit_signal.is_some();
                // It ended while nobody was watching, so opening it gives a new shell.
                if attached.exited && !attached.restarted {
                    attached.restarted = true;
                    attached.exited = false;
                    let action = TerminalAction::Restart { cols, rows };
                    return self.terminal_command(thread, id, action);
                }
                let attached_failed = attached.note.is_some();
                // The server may still hold the size another viewer gave it.
                if (snapshot.cols, snapshot.rows) != (Some(cols), Some(rows)) {
                    self.terminal_command(thread, id, TerminalAction::Resize { cols, rows });
                }
                // A shell that could not start must not run this later by surprise.
                if attached_failed {
                    self.terminal.queued = None;
                }
                self.run_queued();
                return;
            }
            TerminalUpdate::Output(output) => {
                attached.note = None;
                attached.parser.process(output.as_bytes());
                answers = replies(&output, attached.parser.screen().cursor_position());
            }
            TerminalUpdate::Cleared {
                pending_control_sequence,
            } => {
                attached.parser = fresh();
                attached.parser.process(pending_control_sequence.as_bytes());
            }
            // The pane keeps its own size.
            TerminalUpdate::Resized { .. } => {}
            // As in the app, a shell that ends takes its tab with it.
            TerminalUpdate::Exited { .. } => return self.end_terminal(thread, id),
            TerminalUpdate::Closed => {
                self.terminal.attached = None;
                return self.forget_terminal(&thread, &id);
            }
            TerminalUpdate::Error(error) => attached.note = Some(error),
        }
        for answer in answers {
            let action = TerminalAction::WriteReply(answer);
            self.terminal_command(thread.clone(), id.clone(), action);
        }
    }

    /// Drops a closed shell, moving to another or closing the pane with the last one.
    fn forget_terminal(&mut self, thread: &str, id: &str) {
        let list = self.terminal.lists.entry(thread.to_string()).or_default();
        list.retain(|t| t.id != id);
        match list.first().map(|t| t.id.clone()) {
            Some(next) => {
                self.terminal.chosen.insert(thread.to_string(), next);
            }
            None => {
                self.terminal.chosen.remove(thread);
                self.terminal.open.remove(thread);
                self.terminal.focused = false;
            }
        }
    }

    pub fn new_terminal(&mut self) {
        let Some(thread) = self.terminal_thread() else {
            return;
        };
        let mut list = self
            .terminal
            .lists
            .get(&thread)
            .cloned()
            .unwrap_or_default();
        // The one on screen may not be listed yet.
        if let Some(attached) = &self.terminal.attached
            && !list.iter().any(|t| t.id == attached.id)
        {
            list.push(summary(&attached.id));
        }
        let id = next_terminal_id(Some(&list));
        list.push(summary(&id));
        self.terminal.lists.insert(thread.clone(), list);
        self.terminal.chosen.insert(thread, id);
        self.terminal.focused = true;
    }

    pub fn choose_terminal(&mut self, id: String) {
        if let Some(thread) = self.terminal_thread() {
            self.terminal.chosen.insert(thread, id);
            self.terminal.focused = true;
        }
    }

    /// Ends the shell and deletes its history, as the app's close button does.
    pub fn close_terminal(&mut self, id: String) {
        if let Some(thread) = self.terminal_thread() {
            self.end_terminal(thread, id);
        }
    }

    fn end_terminal(&mut self, thread: String, id: String) {
        self.terminal_command(thread.clone(), id.clone(), TerminalAction::Close);
        let shown = |a: &Attached| a.thread == thread && a.id == id;
        if self.terminal.attached.as_ref().is_some_and(shown) {
            self.terminal.attached = None;
            self.forget_terminal(&thread, &id);
        } else if let Some(list) = self.terminal.lists.get_mut(&thread) {
            list.retain(|t| t.id != id);
        }
    }

    fn terminal_write(&mut self, data: String) {
        let Some(attached) = &mut self.terminal.attached else {
            return;
        };
        // Typing returns to the live screen.
        attached.scroll = 0;
        attached.parser.set_scrollback(0);
        let (thread, id, size) = (attached.thread.clone(), attached.id.clone(), attached.size);
        let action = if !attached.exited {
            TerminalAction::Write(data)
        } else if data == "\r" {
            attached.exited = false;
            TerminalAction::Restart {
                cols: size.0,
                rows: size.1,
            }
        } else {
            return;
        };
        self.terminal_command(thread, id, action);
    }

    pub fn terminal_key(&mut self, key: KeyEvent) {
        let application = self
            .terminal
            .attached
            .as_ref()
            .is_some_and(|a| a.parser.screen().application_cursor());
        if let Some(data) = encode(key, application) {
            self.terminal_write(data);
        }
    }

    pub fn terminal_paste(&mut self, text: &str) {
        let bracketed = self
            .terminal
            .attached
            .as_ref()
            .is_some_and(|a| a.parser.screen().bracketed_paste());
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        self.terminal_write(if bracketed {
            // A paste must not be able to end itself early and run what follows.
            format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', ""))
        } else {
            text
        });
    }

    pub fn terminal_scroll(&mut self, up: bool) {
        let Some(attached) = &mut self.terminal.attached else {
            return;
        };
        // Full-screen programs scroll themselves with the arrows.
        if attached.parser.screen().alternate_screen() {
            let arrow = if up { KeyCode::Up } else { KeyCode::Down };
            for _ in 0..3 {
                self.terminal_key(KeyEvent::from(arrow));
            }
            return;
        }
        let rows = usize::from(attached.size.1);
        attached.scroll = if up {
            // vt100 cannot show further back than one screen.
            (attached.scroll + 3).min(rows)
        } else {
            attached.scroll.saturating_sub(3)
        };
        attached.parser.set_scrollback(attached.scroll);
        attached.scroll = attached.parser.screen().scrollback();
    }
}

fn summary(id: &str) -> TerminalSummary {
    TerminalSummary {
        id: id.to_string(),
        label: String::new(),
        status: e3_core::TerminalStatus::Starting,
        has_running_subprocess: false,
        cwd: String::new(),
        worktree_path: None,
    }
}

fn color(color: vt100::Color) -> Color {
    match color {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

pub(crate) fn row(screen: &vt100::Screen, y: u16, cols: u16) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for x in 0..cols {
        let Some(cell) = screen.cell(y, x) else {
            break;
        };
        if cell.is_wide_continuation() {
            continue;
        }
        let mut style = Style::new()
            .fg(color(cell.fgcolor()))
            .bg(color(cell.bgcolor()));
        for (on, modifier) in [
            (cell.bold(), Modifier::BOLD),
            (cell.italic(), Modifier::ITALIC),
            (cell.underline(), Modifier::UNDERLINED),
            (cell.inverse(), Modifier::REVERSED),
        ] {
            if on {
                style = style.add_modifier(modifier);
            }
        }
        let text = cell.contents();
        let text = if text.is_empty() { " " } else { &text };
        match spans.last_mut() {
            Some(last) if last.style == style => last.content.to_mut().push_str(text),
            _ => spans.push(Span::styled(text.to_string(), style)),
        }
    }
    Line::from(spans)
}

/// Draws the pane: a rule with the shells' tabs, then the chosen shell's screen.
pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme.clone();
    let body = Rect::new(
        area.x + 1,
        area.y + 1,
        area.width.saturating_sub(2),
        area.height - 1,
    );
    app.terminal.area = body;
    app.sync_terminal(body.width.max(2), body.height.max(1));
    let Some(thread) = app.terminal_thread() else {
        return;
    };
    let focused = app.terminal.focused;
    let rule = if focused { theme.accent } else { theme.border };
    let put = |frame: &mut Frame, rect: Rect, line: Line| {
        frame.render_widget(Paragraph::new(line), rect.intersection(frame.area()));
    };
    put(
        frame,
        Rect::new(area.x, area.y, area.width, 1),
        Line::styled("─".repeat(area.width.into()), theme.color(rule)),
    );

    let chosen = app
        .terminal
        .attached
        .as_ref()
        .map(|a| a.id.clone())
        .unwrap_or_default();
    let mut ids: Vec<(String, String)> = app
        .terminal
        .lists
        .get(&thread)
        .into_iter()
        .flatten()
        .map(|t| (t.id.clone(), t.label.clone()))
        .collect();
    if !ids.iter().any(|t| t.0 == chosen) {
        ids.push((chosen.clone(), String::new()));
    }
    let mut x = area.x + 1;
    let tab = |frame: &mut Frame, app: &mut App, x: u16, text: String, style: Style, act| {
        let rect = Rect::new(x, area.y, width(&text) as u16, 1).intersection(area);
        let hovered = rect.contains(app.mouse);
        let style = if hovered {
            style.add_modifier(Modifier::UNDERLINED)
        } else {
            style
        };
        put(frame, rect, Line::styled(text, style));
        app.hits.push(Hit {
            rect,
            left: Some(act),
            right: None,
        });
        x + rect.width
    };
    for (index, (id, label)) in ids.into_iter().enumerate() {
        if x + 20 > area.right() {
            break;
        }
        let label = if label.is_empty() {
            format!("Terminal {}", index + 1)
        } else {
            one_line(&label, 20)
        };
        let style = if id == chosen {
            theme.bold()
        } else {
            theme.muted()
        };
        let act = Act::ChooseTerminal(id.clone());
        x = tab(frame, app, x, format!(" {label} "), style, act);
        x = tab(
            frame,
            app,
            x,
            "✕ ".into(),
            theme.faint(),
            Act::CloseTerminal(id),
        );
    }
    tab(
        frame,
        app,
        x,
        " ＋ ".into(),
        theme.muted(),
        Act::NewTerminal,
    );
    let hide = area.right().saturating_sub(5);
    tab(
        frame,
        app,
        hide,
        " ⌄ ".into(),
        theme.muted(),
        Act::ToggleTerminal,
    );

    let Some(attached) = &app.terminal.attached else {
        return;
    };
    let screen = attached.parser.screen();
    for y in 0..body.height {
        let rect = Rect::new(body.x, body.y + y, body.width, 1);
        put(frame, rect, row(screen, y, body.width));
    }
    let note = if attached.exited {
        Some("Process exited. Press enter to restart.".to_string())
    } else {
        attached.note.clone()
    };
    if let Some(note) = note {
        let rect = Rect::new(body.x, body.bottom().saturating_sub(1), body.width, 1);
        put(frame, rect, Line::styled(note, theme.muted()));
    }
    if focused && attached.scroll == 0 && !screen.hide_cursor() && app.overlays.is_empty() {
        let (y, x) = screen.cursor_position();
        if y < body.height && x < body.width {
            frame.set_cursor_position(Position::new(body.x + x, body.y + y));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_become_the_bytes_a_shell_expects() {
        let key = |code, modifiers| encode(KeyEvent::new(code, modifiers), false).unwrap();
        let none = KeyModifiers::NONE;
        assert_eq!(key(KeyCode::Char('c'), KeyModifiers::CONTROL), "\x03");
        assert_eq!(key(KeyCode::Enter, none), "\r");
        assert_eq!(key(KeyCode::Up, none), "\x1b[A");
        assert_eq!(key(KeyCode::Left, KeyModifiers::CONTROL), "\x1b[1;5D");
        assert_eq!(key(KeyCode::Char('b'), KeyModifiers::ALT), "\x1bb");
        assert_eq!(key(KeyCode::F(5), none), "\x1b[15~");
    }
}
