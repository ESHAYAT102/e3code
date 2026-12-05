//! Local file tools run in a PTY and share the same screen renderer as the chat terminal.
use crate::app::{Act, App};
use crate::text::one_line;
use percent_encoding::percent_decode_str;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, sync_channel};
use url::Url;

#[derive(Debug, PartialEq, Eq)]
struct Target {
    path: PathBuf,
    directory: bool,
    line: Option<u32>,
}

impl Target {
    fn program(&self) -> &'static str {
        if self.directory { "yazi" } else { "nvim" }
    }

    fn command(&self) -> CommandBuilder {
        let mut command = CommandBuilder::new(self.program());
        if self.directory {
            command.cwd(&self.path);
        } else {
            command.args(["-R", "-n"]);
            if let Some(line) = self.line {
                command.arg(format!("+{line}"));
            }
            if let Some(parent) = self.path.parent() {
                command.cwd(parent);
            }
        }
        command.arg("--");
        command.arg(&self.path);
        command.env("TERM", "xterm-256color");
        for name in [
            "TERM_PROGRAM",
            "KITTY_WINDOW_ID",
            "WEZTERM_PANE",
            "ITERM_SESSION_ID",
        ] {
            command.env_remove(name);
        }
        command
    }
}

fn line_suffix(path: &str) -> (&str, Option<u32>) {
    if let Some((file, fragment)) = path.rsplit_once('#')
        && let Some(line) = fragment.strip_prefix('L').and_then(|n| n.split('-').next())
        && let Ok(line) = line.parse::<u32>()
        && line > 0
    {
        return (file, Some(line));
    }
    if let Some((file, number)) = path.rsplit_once(':')
        && let Ok(line) = number.parse::<u32>()
        && line > 0
    {
        // The final component can be a column on links such as app.rs:23:8.
        if let Some((file, number)) = file.rsplit_once(':')
            && let Ok(row) = number.parse::<u32>()
            && row > 0
        {
            return (file, Some(row));
        }
        return (file, Some(line));
    }
    (path, None)
}

pub fn is_local_link(destination: &str) -> bool {
    if destination.is_empty() || destination.starts_with('#') || destination.starts_with("//") {
        return false;
    }
    if destination.starts_with("file:") {
        return Url::parse(destination).is_ok_and(|url| {
            url.to_file_path().is_ok() && url.host_str().is_none_or(|host| host == "localhost")
        });
    }
    let (path, _) = line_suffix(destination);
    Path::new(path).is_absolute() || Url::parse(path).is_err()
}

fn resolve(destination: &str, cwd: Option<&Path>) -> Option<Target> {
    if !is_local_link(destination) {
        return None;
    }
    let inspect = |path: PathBuf, line| {
        let metadata = path.metadata().ok()?;
        (metadata.is_dir() || metadata.is_file()).then_some(Target {
            path,
            directory: metadata.is_dir(),
            line,
        })
    };
    if destination.starts_with("file:") {
        let url = Url::parse(destination).ok()?;
        let line = url
            .fragment()
            .and_then(|fragment| line_suffix(&format!("#{fragment}")).1);
        return inspect(url.to_file_path().ok()?, line);
    }
    let absolute = |raw: &str| {
        let path = Path::new(raw);
        if let Ok(relative) = path.strip_prefix("~") {
            return Some(std::env::home_dir()?.join(relative));
        }
        if path.is_absolute() {
            return Some(path.to_path_buf());
        }
        let base = cwd
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())?;
        std::path::absolute(base.join(path)).ok()
    };
    // An existing file with a literal '#' or ':' takes priority over line notation.
    if let Some(target) = absolute(destination).and_then(|path| inspect(path, None)) {
        return Some(target);
    }
    let (raw, line) = line_suffix(destination);
    let decoded = percent_decode_str(raw).decode_utf8().ok()?;
    inspect(absolute(&decoded)?, line)
}

struct Session {
    target: Target,
    output: Receiver<Vec<u8>>,
    writer: Box<dyn Write + Send>,
    master: Box<dyn MasterPty + Send>,
    child: Option<Box<dyn Child + Send + Sync>>,
    parser: vt100::Parser,
    size: (u16, u16),
}

impl Session {
    fn start(target: Target, size: (u16, u16)) -> Result<Self, String> {
        let fail = |error: &dyn std::fmt::Display| {
            format!("Could not start {}: {error}", target.program())
        };
        let pair = native_pty_system()
            .openpty(pty_size(size))
            .map_err(|e| fail(&e))?;
        let mut reader = pair.master.try_clone_reader().map_err(|e| fail(&e))?;
        let writer = pair.master.take_writer().map_err(|e| fail(&e))?;
        let child = pair
            .slave
            .spawn_command(target.command())
            .map_err(|e| fail(&e))?;
        drop(pair.slave);
        let (send, output) = sync_channel(32);
        std::thread::spawn(move || {
            let mut bytes = [0; 8192];
            while let Ok(count) = reader.read(&mut bytes) {
                if count == 0 || send.send(bytes[..count].to_vec()).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            target,
            output,
            writer,
            master: pair.master,
            child: Some(child),
            parser: vt100::Parser::new(size.0, size.1, 0),
            size,
        })
    }

    fn resize(&mut self, size: (u16, u16)) {
        if size != self.size && self.master.resize(pty_size(size)).is_ok() {
            self.parser.set_size(size.0, size.1);
            self.size = size;
        }
    }

    fn drain(&mut self) -> bool {
        let mut changed = false;
        for _ in 0..32 {
            let Ok(bytes) = self.output.try_recv() else {
                break;
            };
            self.parser.process(&bytes);
            for response in crate::terminal::replies(
                &String::from_utf8_lossy(&bytes),
                self.parser.screen().cursor_position(),
            ) {
                let _ = self.writer.write_all(response.as_bytes());
            }
            changed = true;
        }
        changed
    }

    fn key(&mut self, key: KeyEvent) {
        if let Some(bytes) = crate::terminal::encode(key, self.parser.screen().application_cursor())
        {
            let _ = self.writer.write_all(bytes.as_bytes());
        }
    }

    fn mouse(&mut self, event: MouseEvent, area: Rect) {
        use vt100::{MouseProtocolEncoding, MouseProtocolMode};
        let screen = self.parser.screen();
        if screen.mouse_protocol_encoding() == MouseProtocolEncoding::Sgr
            && screen.mouse_protocol_mode() != MouseProtocolMode::None
        {
            let button = |button| match button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
            };
            let (code, end) = match event.kind {
                MouseEventKind::Down(b) => (button(b), 'M'),
                MouseEventKind::Up(b) => (button(b), 'm'),
                MouseEventKind::Drag(b) => (32 + button(b), 'M'),
                MouseEventKind::ScrollUp => (64, 'M'),
                MouseEventKind::ScrollDown => (65, 'M'),
                _ => return,
            };
            let x = event.column - area.x + 1;
            let y = event.row - area.y + 1;
            let _ = write!(self.writer, "\x1b[<{code};{x};{y}{end}");
        } else if matches!(
            event.kind,
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp
        ) {
            let key = if event.kind == MouseEventKind::ScrollUp {
                KeyCode::Up
            } else {
                KeyCode::Down
            };
            for _ in 0..3 {
                self.key(KeyEvent::from(key));
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

fn pty_size((rows, cols): (u16, u16)) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

#[derive(Default)]
pub struct Pane {
    // Keep Yazi alive underneath Neovim so quitting the viewer returns to the same folder.
    sessions: Vec<Session>,
    pub open: bool,
    pub focused: bool,
    pub area: Rect,
}

impl Pane {
    fn launch(&mut self, target: Target) -> Result<(), String> {
        if self
            .sessions
            .last()
            .is_none_or(|session| session.target != target)
        {
            let size = if self.area.is_empty() {
                (24, 44)
            } else {
                (self.area.height, self.area.width)
            };
            let session = Session::start(target, size)?;
            if session.target.directory
                && self
                    .sessions
                    .last()
                    .is_some_and(|last| last.target.directory)
            {
                self.sessions.pop();
            }
            self.sessions.push(session);
        }
        self.open = true;
        self.focused = true;
        Ok(())
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        let before = self.sessions.len();
        self.sessions.retain_mut(|session| {
            changed |= session.drain();
            let exited = session
                .child
                .as_mut()
                .is_some_and(|child| child.try_wait().is_ok_and(|status| status.is_some()));
            if exited {
                session.child = None;
            }
            !exited
        });
        if self.sessions.is_empty() {
            self.open = false;
            self.focused = false;
        }
        changed || self.sessions.len() != before
    }

    pub fn key(&mut self, key: KeyEvent) {
        if let Some(session) = self.sessions.last_mut() {
            session.key(key);
        }
    }

    pub fn paste(&mut self, text: &str) {
        if let Some(session) = self.sessions.last_mut() {
            let text = text
                .replace('\x1b', "")
                .replace("\r\n", "\r")
                .replace('\n', "\r");
            if session.parser.screen().bracketed_paste() {
                let _ = write!(session.writer, "\x1b[200~{text}\x1b[201~");
            } else {
                let _ = session.writer.write_all(text.as_bytes());
            }
        }
    }

    pub fn mouse(&mut self, event: MouseEvent) {
        if let Some(session) = self.sessions.last_mut() {
            session.mouse(event, self.area);
        }
    }
}

impl App {
    pub fn toggle_files(&mut self) {
        if !self.files.sessions.is_empty() {
            self.files.open = !self.files.open;
            self.files.focused = self.files.open;
            self.terminal.focused = false;
            self.listing = false;
            return;
        }
        let cwd = self
            .current_environment()
            .is_empty()
            .then(|| self.cwd())
            .flatten();
        let directory = cwd
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
            .or_else(std::env::home_dir);
        if let Some(path) = directory {
            self.show_file_target(Target {
                path,
                directory: true,
                line: None,
            });
        }
    }

    pub fn open_local_link(&mut self, destination: &str) {
        if !self.current_environment().is_empty() {
            self.notify("This thread is on another machine.", true);
            return;
        }
        let cwd = self.cwd().map(PathBuf::from);
        if let Some(target) = resolve(destination, cwd.as_deref()) {
            self.show_file_target(target);
        } else {
            self.notify(
                format!("Local path not found: {}", one_line(destination, 90)),
                true,
            );
        }
    }

    fn show_file_target(&mut self, target: Target) {
        match self.files.launch(target) {
            Ok(()) => {
                self.listing = false;
                self.sidebar_focus = false;
                self.terminal.focused = false;
                self.selection = None;
            }
            Err(error) => self.notify(error, true),
        }
    }
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    let body = Rect::new(area.x + 1, area.y + 1, area.width - 1, area.height - 1);
    app.files.area = body;
    let Some(session) = app.files.sessions.last_mut() else {
        return;
    };
    let title = format!(
        "{} · {}",
        session.target.program(),
        session.target.path.display()
    );
    let close = " F7 ";
    let width = area.width.saturating_sub(1 + close.len() as u16);
    let header = Rect::new(body.x, area.y, width, 1);
    frame.render_widget(
        Paragraph::new(Line::styled(
            one_line(&title, width.into()),
            app.theme.accent(),
        )),
        header,
    );
    let button = Rect::new(header.right(), area.y, close.len() as u16, 1);
    frame.render_widget(
        Paragraph::new(Line::styled(close, app.theme.muted())),
        button,
    );
    crate::view::hit(app, button, Some(Act::ToggleFiles), None);
    let border = Line::styled("│", app.theme.faint());
    for y in area.y..area.bottom() {
        frame.render_widget(Paragraph::new(border.clone()), Rect::new(area.x, y, 1, 1));
    }
    let session = app.files.sessions.last_mut().expect("file session");
    session.resize((body.height, body.width));
    let screen = session.parser.screen();
    let rows: Vec<_> = (0..body.height)
        .map(|y| crate::terminal::row(screen, y, body.width))
        .collect();
    frame.render_widget(Paragraph::new(rows), body);
    if app.files.focused && app.overlays.is_empty() && !screen.hide_cursor() {
        let (y, x) = screen.cursor_position();
        if x < body.width && y < body.height {
            frame.set_cursor_position(Position::new(body.x + x, body.y + y));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_links_pick_the_viewer_and_resolve_against_the_checkout() {
        let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
        let file = resolve("../../README.md#L12", Some(cwd)).unwrap();
        assert_eq!(file.path, cwd.join("../../README.md"));
        assert_eq!(file.program(), "nvim");
        assert_eq!(file.line, Some(12));
        assert_eq!(file.command().get_argv()[3], "+12");
        let uri = Url::from_file_path(cwd.join("Cargo.toml")).unwrap();
        assert_eq!(
            resolve(uri.as_str(), None).unwrap().path,
            cwd.join("Cargo.toml")
        );
        assert_eq!(resolve("src", Some(cwd)).unwrap().program(), "yazi");
        for link in [
            "https://example.org/docs",
            "file://another-host/file",
            "t3-context://link",
            "#section",
        ] {
            assert!(!is_local_link(link), "{link}");
        }
    }

    #[test]
    #[ignore = "requires yazi and nvim on PATH"]
    fn local_file_tools_render_through_the_pty() {
        use std::time::{Duration, Instant};

        let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut pane = Pane::default();
        pane.launch(resolve("../../README.md", Some(cwd)).unwrap())
            .unwrap();
        let visible = |pane: &Pane, text: &str| {
            pane.sessions
                .last()
                .is_some_and(|session| session.parser.screen().contents().contains(text))
        };
        let wait_for = |pane: &mut Pane, text| {
            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline {
                pane.poll();
                if visible(pane, text) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(35));
            }
            panic!("PTY output did not contain {text:?}");
        };
        wait_for(&mut pane, "# e3code");
        pane.launch(resolve(".", Some(cwd)).unwrap()).unwrap();
        wait_for(&mut pane, "Cargo.toml");
    }
}
