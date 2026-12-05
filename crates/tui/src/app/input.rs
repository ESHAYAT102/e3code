//! Keyboard, mouse and paste handling.
use super::*;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

impl App {
    pub fn paste(&mut self, text: &str) {
        if self.files.focused && self.files.open && self.overlays.is_empty() {
            return self.files.paste(text);
        }
        if self.terminal.focused && self.overlays.is_empty() && self.terminal_open() {
            return self.terminal_paste(text);
        }
        if self.list_shown() && self.overlays.is_empty() {
            return;
        }
        if self.form_shown() && self.overlays.is_empty() {
            return self.form_paste(text);
        }
        // Some terminals send an empty paste when the clipboard holds only an image.
        if text.is_empty() {
            self.paste_requested = true;
            return;
        }
        match self.overlays.last_mut() {
            Some(Overlay::Files { .. }) => self.browser_paste(text),
            Some(Overlay::Projects { .. }) => self.project_paste(text),
            Some(Overlay::Prompt { editor, .. }) => editor.insert(text.trim_end_matches('\n')),
            Some(Overlay::Picker { filter, cursor, .. }) => {
                filter.insert(text.trim());
                *cursor = 0;
            }
            Some(_) => {}
            None => {
                self.editor.insert(text);
                self.refresh_completion();
            }
        }
    }

    pub fn key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.overlays.is_empty() {
            if key.code == KeyCode::F(7) {
                return self.toggle_files();
            }
            if self.files.focused && self.files.open {
                return self.files.key(key);
            }
            if crate::terminal::is_toggle(key) && !self.list_shown() {
                return self.toggle_terminal();
            }
            // Works from the terminal and with suggestions open too. With shift, tab
            // arrives as either key.
            if ctrl && matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
                let back =
                    key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT);
                return self.cycle_thread(back);
            }
            // A focused terminal gets everything else, ctrl+c included.
            if self.terminal.focused && self.terminal_open() {
                return self.terminal_key(key);
            }
        }
        if ctrl && key.code == KeyCode::Char('c') {
            if self.selection.is_some_and(|s| !s.is_empty()) {
                return self.run(Act::CopySelection);
            }
            if !self.overlays.is_empty() {
                self.overlays.clear();
            } else if !self.editor.is_empty() && !self.list_shown() {
                self.editor.take();
                self.completion = None;
            } else if self
                .armed_quit
                .is_some_and(|t| t.elapsed().as_millis() < 1500)
            {
                self.quit = true;
            } else {
                self.armed_quit = Some(Instant::now());
                self.notify("Press ctrl+c again to quit.", false);
            }
            return;
        }
        // ctrl+shift+v too, for terminals that keep ctrl+v for themselves.
        let hidden = self.list_shown() && self.overlays.is_empty();
        if ctrl && matches!(key.code, KeyCode::Char('v' | 'V')) && !hidden {
            self.paste_requested = true;
            return;
        }
        if !self.overlays.is_empty() {
            return self.overlay_key(key);
        }
        // The composer is off screen with the list, so only keys that act on the list or
        // open something get through.
        if self.list_shown() {
            let shift = key.modifiers.contains(KeyModifiers::SHIFT);
            let global = ctrl
                && matches!(key.code, KeyCode::Char(c)
                    if matches!(c.to_ascii_lowercase(), 'k' | 'p' | 'n' | 'f' | 'q' | 'x')
                        || c == 'S'
                        || (c == 's' && shift));
            if !global {
                if !ctrl {
                    self.list_key(key.code);
                }
                return;
            }
        }
        if self.form_shown() && self.form_key(key) {
            return;
        }
        // ctrl+enter sends even with suggestions open.
        if self.completion.is_some()
            && !(ctrl && key.code == KeyCode::Enter)
            && self.completion_key(key)
        {
            return;
        }
        if ctrl {
            let shift = key.modifiers.contains(KeyModifiers::SHIFT);
            // With shift held, terminals report the letter in either case.
            let code = match key.code {
                KeyCode::Char(c) => KeyCode::Char(c.to_ascii_lowercase()),
                code => code,
            };
            let shift = shift || matches!(key.code, KeyCode::Char('S'));
            let act = match code {
                KeyCode::Char('k') => Act::Palette,
                KeyCode::Char('p') => Act::Switcher,
                KeyCode::Char('n') => Act::NewThread,
                KeyCode::Char('f') => Act::Search,
                KeyCode::Char('o') => Act::ModelMenu,
                KeyCode::Char('e') if self.editor.is_empty() => Act::EffortMenu,
                KeyCode::Char('d') => Act::Diff,
                KeyCode::Char('t') => Act::Shell,
                KeyCode::Char('q' | 'b') => Act::ToggleSidebar,
                KeyCode::Char('s') if !shift => Act::StashDraft,
                // ctrl+g too, for terminals that cannot tell ctrl+enter from enter.
                KeyCode::Enter | KeyCode::Char('g') => Act::Send(SendMode::Steer),
                KeyCode::Char('r') => Act::ToggleReasoning,
                KeyCode::Char('u') => Act::LoadEarlier,
                // ctrl+x also settles, for terminals that cannot tell ctrl+shift+s from ctrl+s.
                KeyCode::Char('s' | 'x') => {
                    if let Some(t) = self.current() {
                        let action = if t.settled {
                            ThreadAction::Unsettle
                        } else {
                            ThreadAction::Settle
                        };
                        let id = t.id.clone();
                        self.thread_action(id, action);
                    }
                    return;
                }
                _ => {
                    self.editor.key(key);
                    self.refresh_completion();
                    return;
                }
            };
            return self.run(act);
        }
        match key.code {
            KeyCode::Esc => {
                if self.selection.take().is_some() {
                } else if self.sidebar_focus {
                    self.sidebar_focus = false;
                } else if self.busy()
                    && let Some(id) = self.selected.clone()
                {
                    self.thread_action(id, ThreadAction::Interrupt);
                } else {
                    self.scroll = 0;
                }
            }
            KeyCode::BackTab => self.run(Act::TogglePlan),
            KeyCode::Tab => {
                self.sidebar_focus = !self.sidebar_focus && self.config.sidebar && !self.narrow;
            }
            KeyCode::PageUp => self.scroll += usize::from(self.rendered.area.height.max(2) / 2),
            KeyCode::PageDown => {
                let page = usize::from(self.rendered.area.height.max(2) / 2);
                self.scroll = self.scroll.saturating_sub(page);
            }
            KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k') if self.sidebar_focus => {
                self.step(matches!(key.code, KeyCode::Up | KeyCode::Char('k')));
            }
            KeyCode::Enter if self.sidebar_focus => self.sidebar_focus = false,
            KeyCode::Char('m') | KeyCode::Menu if self.sidebar_focus => {
                if let Some(id) = self.selected.clone() {
                    let items = self.thread_menu(&id);
                    self.menu(Position::new(8, 6), items);
                }
            }
            KeyCode::Enter
                if !key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
            {
                self.submit(SendMode::Auto)
            }
            KeyCode::Char(c) if self.approval_key(c) => {}
            _ => {
                self.sidebar_focus = false;
                // Past the first or last line, the arrows walk earlier prompts.
                if !self.editor.key(key)
                    && key.modifiers.is_empty()
                    && matches!(key.code, KeyCode::Up | KeyCode::Down)
                {
                    return self.recall(key.code == KeyCode::Up);
                }
                self.refresh_completion();
            }
        }
    }

    /// Single letters answer an approval only while nothing is typed.
    fn approval_key(&mut self, c: char) -> bool {
        if !self.editor.is_empty() {
            return false;
        }
        let decision = match c {
            'y' => Decision::Accept,
            'a' => Decision::AcceptForSession,
            'n' => Decision::Decline,
            'x' => Decision::Cancel,
            _ => return false,
        };
        let Some(request_id) = self
            .view()
            .and_then(|v| v.approvals.first())
            .map(|a| a.request_id.clone())
        else {
            return false;
        };
        if let Some(id) = self.selected.clone() {
            self.thread_action(
                id,
                ThreadAction::Respond {
                    request_id,
                    decision,
                },
            );
        }
        true
    }

    fn list_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.step(true),
            KeyCode::Down | KeyCode::Char('j') => self.step(false),
            KeyCode::Enter if self.selected.is_some() || self.pending.is_some() => self.show_chat(),
            KeyCode::Char('m') | KeyCode::Menu => {
                if let Some(id) = self.selected.clone() {
                    let items = self.thread_menu(&id);
                    self.menu(Position::new(8, 6), items);
                }
            }
            _ => {}
        }
    }

    fn step(&mut self, up: bool) {
        let ids = self.listed_ids();
        if ids.is_empty() {
            return;
        }
        let next = match ids.iter().position(|id| Some(id) == self.selected.as_ref()) {
            Some(at) if up => at.saturating_sub(1),
            Some(at) => (at + 1).min(ids.len() - 1),
            None => 0,
        };
        self.select(ids[next].clone());
        self.sidebar_focus = true;
        self.reveal = true;
    }

    fn completion_key(&mut self, key: KeyEvent) -> bool {
        let Some(completion) = self.completion.as_mut() else {
            return false;
        };
        let count = completion.entries.len();
        if count == 0 || (completion.is_note() && key.code != KeyCode::Esc) {
            return false;
        }
        match key.code {
            KeyCode::Up => completion.cursor = (completion.cursor + count - 1) % count,
            KeyCode::Down => completion.cursor = (completion.cursor + 1) % count,
            KeyCode::Tab | KeyCode::Enter => {
                let cursor = completion.cursor;
                // A fully typed command sends on Enter.
                if key.code == KeyCode::Enter
                    && completion.entries[cursor].0.trim_end() == completion.word
                {
                    self.completion = None;
                    return false;
                }
                self.run(Act::Complete(cursor));
            }
            KeyCode::Esc => {
                self.dismissed_completion = completion.word.clone();
                self.completion = None;
            }
            _ => return false,
        }
        true
    }

    fn overlay_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Esc {
            self.overlays.pop();
            return;
        }
        match self.overlays.last_mut() {
            Some(Overlay::Menu { items, cursor, .. }) => match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    *cursor = move_cursor(items, *cursor, items.len().saturating_sub(1))
                }
                KeyCode::Down | KeyCode::Char('j') => *cursor = move_cursor(items, *cursor, 1),
                KeyCode::Enter | KeyCode::Right => self.choose(),
                KeyCode::Left => {
                    self.overlays.pop();
                }
                _ => {}
            },
            Some(Overlay::Picker {
                items,
                filter,
                cursor,
                live,
                ..
            }) => {
                let last = filtered(items, if *live { "" } else { filter.text() })
                    .len()
                    .saturating_sub(1);
                match key.code {
                    KeyCode::Up => *cursor = cursor.saturating_sub(1),
                    KeyCode::Down => *cursor = (*cursor + 1).min(last),
                    KeyCode::Char('p') if ctrl => *cursor = cursor.saturating_sub(1),
                    KeyCode::Char('n') if ctrl => *cursor = (*cursor + 1).min(last),
                    KeyCode::Enter => self.choose(),
                    _ => {
                        if filter.key(key) {
                            *cursor = 0;
                        }
                    }
                }
            }
            Some(Overlay::Models { .. }) => self.picker_key(key),
            Some(Overlay::Files { .. }) => self.browser_key(key),
            Some(Overlay::Projects { .. }) => self.project_key(key),
            Some(Overlay::Prompt { editor, .. }) => match key.code {
                KeyCode::Enter => self.submit_prompt(),
                _ => {
                    editor.key(key);
                }
            },
            Some(Overlay::Text { scroll, lines, .. }) => {
                let last = lines.len().saturating_sub(1);
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => *scroll = (*scroll + 1).min(last),
                    KeyCode::PageUp => *scroll = scroll.saturating_sub(20),
                    KeyCode::PageDown | KeyCode::Char(' ') => *scroll = (*scroll + 20).min(last),
                    KeyCode::Char('q') => {
                        self.overlays.pop();
                    }
                    _ => {}
                }
            }
            Some(Overlay::Settings { .. }) => self.settings_key(key),
            Some(Overlay::Usage { .. }) => self.usage_key(key),
            None => {}
        }
    }

    fn hit(&self, at: Position) -> Option<Hit> {
        self.hits
            .iter()
            .rev()
            .find(|h| h.rect.contains(at))
            .cloned()
    }

    fn text_point(&self, at: Position, clamp: bool) -> Option<Point> {
        let area = self.rendered.area;
        if area.is_empty() || (!clamp && !area.contains(at)) {
            return None;
        }
        let row = at.y.clamp(area.y, area.bottom() - 1) - area.y;
        let line = self.rendered.top + usize::from(row);
        Some(Point {
            line: line.min(self.rendered.lines.len().saturating_sub(1)),
            column: usize::from(at.x.saturating_sub(area.x)),
        })
    }

    fn owner(&self, at: Position) -> Option<usize> {
        let point = self.text_point(at, false)?;
        self.rendered.owners.get(point.line).copied().flatten()
    }

    pub fn mouse(&mut self, event: MouseEvent) {
        let at = Position::new(event.column, event.row);
        self.mouse = at;
        // A press ends any drag whose release never arrived.
        if matches!(event.kind, MouseEventKind::Down(_)) {
            self.resizing = false;
        }
        if !self.overlays.is_empty() {
            return self.overlay_mouse(at, event.kind);
        }
        match event.kind {
            MouseEventKind::Down(MouseButton::Left)
                if !self.narrow && self.side > 0 && at.x + 1 == self.side =>
            {
                self.resizing = true;
                self.selection = None;
                return;
            }
            MouseEventKind::Drag(MouseButton::Left) if self.resizing => {
                self.config.sidebar_width = crate::view::sidebar_width(at.x + 1, self.screen_width);
                return;
            }
            MouseEventKind::Up(MouseButton::Left) if self.resizing => {
                self.resizing = false;
                return self.save_config();
            }
            _ => {}
        }
        let in_files = self.files.open && self.files.area.contains(at);
        if matches!(event.kind, MouseEventKind::Down(_)) {
            self.files.focused = in_files;
            if in_files {
                self.selection = None;
                self.sidebar_focus = false;
                self.terminal.focused = false;
            }
        }
        if in_files {
            return self.files.mouse(event);
        }
        let in_terminal = self.terminal_open() && self.terminal.area.contains(at);
        if matches!(event.kind, MouseEventKind::Down(_)) {
            self.terminal.focused = in_terminal;
        }
        if in_terminal {
            match event.kind {
                MouseEventKind::ScrollUp => return self.terminal_scroll(true),
                MouseEventKind::ScrollDown => return self.terminal_scroll(false),
                MouseEventKind::Down(_) => return,
                _ => {}
            }
        }
        match event.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = event.kind == MouseEventKind::ScrollUp;
                if at.x < self.side {
                    // The sidebar offset grows downwards, the transcript's grows upwards.
                    self.sidebar_scroll = if up {
                        self.sidebar_scroll.saturating_sub(1)
                    } else {
                        self.sidebar_scroll + 1
                    };
                } else {
                    self.scroll = if up {
                        self.scroll + 3
                    } else {
                        self.scroll.saturating_sub(3)
                    };
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.sidebar_focus = false;
                match self.hit(at).and_then(|h| h.left) {
                    Some(act) => self.run(act),
                    None => {
                        self.selection = self.text_point(at, false).map(|p| Selection {
                            anchor: p,
                            head: p,
                            dragging: true,
                        });
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(point) = self.text_point(at, true)
                    && let Some(selection) = self.selection.as_mut().filter(|s| s.dragging)
                {
                    selection.head = point;
                    if at.y <= self.rendered.area.y {
                        self.scroll += 1;
                    } else if at.y + 1 >= self.rendered.area.bottom() {
                        self.scroll = self.scroll.saturating_sub(1);
                    }
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(selection) = self.selection.as_mut() else {
                    return;
                };
                if !selection.dragging {
                    return;
                }
                selection.dragging = false;
                if !selection.is_empty() {
                    return;
                }
                self.selection = None;
                // A plain click on a tool row opens it.
                let tool = self
                    .owner(at)
                    .and_then(|i| self.view()?.items.get(i))
                    .filter(|i| {
                        matches!(
                            i.kind,
                            ItemKind::Command { .. }
                                | ItemKind::FileChange { .. }
                                | ItemKind::Tool { .. }
                                | ItemKind::Reasoning { .. }
                        )
                    })
                    .map(|i| i.id.clone());
                if let Some(id) = tool {
                    self.run(Act::ToggleExpand(id));
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                let context = self.hit(at).and_then(|h| h.right).or_else(|| {
                    self.text_point(at, false)?;
                    Some(Context::Transcript {
                        item: self.owner(at),
                    })
                });
                if let Some(context) = context {
                    let items = self.context_menu(&context);
                    if !items.is_empty() {
                        // Remember which message was clicked for "Cite message".
                        if matches!(context, Context::Transcript { .. }) && self.selection.is_none()
                        {
                            self.selection = self.text_point(at, false).map(|p| Selection {
                                anchor: p,
                                head: p,
                                dragging: false,
                            });
                        }
                        self.menu(at, items);
                    }
                }
            }
            _ => {}
        }
    }

    fn overlay_mouse(&mut self, at: Position, kind: MouseEventKind) {
        if matches!(self.overlays.last(), Some(Overlay::Projects { .. })) {
            return self.project_mouse(at, kind);
        }
        if matches!(self.overlays.last(), Some(Overlay::Files { .. })) {
            return self.browser_mouse(at, kind);
        }
        if matches!(self.overlays.last(), Some(Overlay::Models { .. })) {
            return self.picker_mouse(at, kind);
        }
        if matches!(self.overlays.last(), Some(Overlay::Usage { .. })) {
            return self.usage_mouse(at, kind);
        }
        if matches!(self.overlays.last(), Some(Overlay::Settings { .. })) {
            return self.settings_mouse(at, kind);
        }
        let Some(top) = self.overlays.last_mut() else {
            return;
        };
        let rect = top.rect();
        let inside = rect.contains(at);
        // Row under the pointer, counted from the first content line.
        let row = usize::from(at.y.saturating_sub(rect.y + 1));
        match kind {
            MouseEventKind::Moved | MouseEventKind::Down(_) if inside => {
                let click = matches!(kind, MouseEventKind::Down(_));
                let mut choose = false;
                match top {
                    Overlay::Menu {
                        items,
                        cursor,
                        first,
                        followed,
                        ..
                    } => {
                        if let Some(index) = crate::popup::menu_row(items, row + *first) {
                            *cursor = index;
                            // Hovering must not scroll the list under the pointer.
                            *followed = Some(index);
                            choose = click;
                        }
                    }
                    Overlay::Picker {
                        items,
                        filter,
                        cursor,
                        live,
                        ..
                    } => {
                        let count = filtered(items, if *live { "" } else { filter.text() }).len();
                        let height = usize::from(rect.height.saturating_sub(4));
                        let first = cursor.saturating_sub(height.saturating_sub(1));
                        let index = row.checked_sub(2).map(|r| r + first).filter(|i| *i < count);
                        if let Some(index) = index.filter(|_| click) {
                            *cursor = index;
                            choose = true;
                        }
                    }
                    _ => {}
                }
                if choose {
                    self.choose();
                }
            }
            MouseEventKind::Down(_) => {
                self.overlays.pop();
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = kind == MouseEventKind::ScrollUp;
                match top {
                    Overlay::Menu { first, .. } => {
                        // Drawing clamps this to the end of the list.
                        *first = if up {
                            first.saturating_sub(3)
                        } else {
                            *first + 3
                        };
                    }
                    Overlay::Text { scroll, lines, .. } => {
                        *scroll = if up {
                            scroll.saturating_sub(3)
                        } else {
                            (*scroll + 3).min(lines.len().saturating_sub(1))
                        };
                    }
                    Overlay::Picker {
                        items,
                        filter,
                        cursor,
                        live,
                        ..
                    } => {
                        let last = filtered(items, if *live { "" } else { filter.text() })
                            .len()
                            .saturating_sub(1);
                        *cursor = if up {
                            cursor.saturating_sub(1)
                        } else {
                            (*cursor + 1).min(last)
                        };
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// The next enabled entry `step` places on, wrapping around.
fn move_cursor(items: &[MenuItem], from: usize, step: usize) -> usize {
    let mut at = from;
    for _ in 0..items.len() {
        at = (at + step) % items.len();
        if !items[at].disabled {
            break;
        }
    }
    at
}
