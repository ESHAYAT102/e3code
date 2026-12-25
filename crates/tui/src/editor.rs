//! A small multi-line text editor for the composer and one-line inputs.
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::cell::Cell;
use unicode_width::UnicodeWidthChar;

#[derive(Debug, Default, Clone)]
pub struct Editor {
    text: String,
    /// Byte offset, always on a char boundary.
    cursor: usize,
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    /// The last change was typing inside a word, which one undo takes back whole.
    typing: bool,
    /// Inline tokens, such as a pasted image's, that the cursor steps over and
    /// backspace removes as one.
    pub atoms: Vec<String>,
    /// The width the text was last wrapped to, so up and down move by the rows on screen.
    wrap: Cell<usize>,
}

fn columns(c: char) -> usize {
    c.width().unwrap_or(0)
}

impl Editor {
    pub fn with(text: &str) -> Self {
        Self {
            text: text.to_string(),
            cursor: text.len(),
            ..Self::default()
        }
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
    pub fn set(&mut self, text: &str) {
        self.checkpoint();
        self.text = text.to_string();
        self.cursor = text.len();
    }
    /// Sets a stored prompt, showing its file links as `@path` tokens again.
    pub fn load(&mut self, text: &str) {
        let (text, mentions) = crate::mentions::collapse(text);
        self.set(&text);
        self.atoms.extend(mentions);
    }
    pub fn take(&mut self) -> String {
        self.checkpoint();
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }
    /// Remembers the text before a change.
    fn checkpoint(&mut self) {
        const LIMIT: usize = 200;
        if self.undo.len() == LIMIT {
            self.undo.remove(0);
        }
        self.undo.push((self.text.clone(), self.cursor));
        self.redo.clear();
        self.typing = false;
    }
    fn undo(&mut self, redo: bool) {
        let (from, to) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        if let Some((text, cursor)) = from.pop() {
            to.push((std::mem::replace(&mut self.text, text), self.cursor));
            self.cursor = cursor;
            self.typing = false;
        }
    }
    pub fn insert(&mut self, value: &str) {
        let letter = value.chars().count() == 1 && !value.contains(char::is_whitespace);
        if !(letter && self.typing) {
            self.checkpoint();
        }
        self.typing = letter;
        let value = value.replace("\r\n", "\n").replace('\r', "\n");
        self.text.insert_str(self.cursor, &value);
        self.cursor += value.len();
    }
    /// Drops the first `len` bytes, leaving the cursor where it was in the rest.
    pub fn drop_prefix(&mut self, len: usize) {
        self.checkpoint();
        self.text.drain(..len);
        self.cursor = self.cursor.saturating_sub(len);
    }
    /// Puts an inline token at the cursor.
    pub fn insert_atom(&mut self, atom: String) {
        self.insert(&atom);
        self.atoms.push(atom);
    }
    pub fn remove_atom(&mut self, atom: &str) {
        if let Some(start) = self.text.find(atom) {
            let end = start + atom.len();
            let cursor = self.cursor;
            self.remove(start, end);
            self.cursor = if cursor >= end {
                cursor - atom.len()
            } else {
                cursor.min(start)
            };
        }
    }
    /// The whitespace-delimited word ending at the cursor.
    pub fn word(&self) -> &str {
        let head = &self.text[..self.cursor];
        let start = head
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(i, c)| i + c.len_utf8());
        &head[start..]
    }
    pub fn replace_word(&mut self, with: &str) {
        self.checkpoint();
        let start = self.cursor - self.word().len();
        self.text.replace_range(start..self.cursor, with);
        self.cursor = start + with.len();
    }

    fn previous(&self) -> usize {
        let head = &self.text[..self.cursor];
        if let Some(atom) = self.atoms.iter().find(|a| head.ends_with(a.as_str())) {
            return self.cursor - atom.len();
        }
        self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }
    fn next(&self) -> usize {
        let tail = &self.text[self.cursor..];
        if let Some(atom) = self.atoms.iter().find(|a| tail.starts_with(a.as_str())) {
            return self.cursor + atom.len();
        }
        self.text[self.cursor..]
            .chars()
            .next()
            .map_or(self.cursor, |c| self.cursor + c.len_utf8())
    }
    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
    }
    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |i| self.cursor + i)
    }
    fn word_start(&self) -> usize {
        let head = self.text[..self.cursor].trim_end();
        head.char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(i, c)| i + c.len_utf8())
    }

    fn word_end(&self) -> usize {
        let tail = &self.text[self.cursor..];
        let skipped = tail.len() - tail.trim_start().len();
        let word = &tail[skipped..];
        self.cursor + skipped + word.find(char::is_whitespace).unwrap_or(word.len())
    }
    fn delete_word_back(&mut self) {
        let start = self.word_start();
        self.remove(start, self.cursor);
    }
    fn remove(&mut self, start: usize, end: usize) {
        if start < end {
            self.checkpoint();
            self.text.replace_range(start..end, "");
            self.cursor = start;
        }
    }

    /// Moves one visual row, keeping the column. False on the first or last row.
    fn vertical(&mut self, up: bool) -> bool {
        let max = match self.wrap.get() {
            // Not drawn yet, so only real line breaks count.
            0 => usize::MAX,
            max => max,
        };
        let starts = self.starts(max);
        let mut row = starts.partition_point(|&s| s <= self.cursor) - 1;
        let mut column: usize = self.text[starts[row]..self.cursor]
            .chars()
            .map(columns)
            .sum();
        // Past the end of a full row the cursor is drawn at the start of a further one.
        if column >= max && self.cursor == self.text.len() {
            (row, column) = (row + 1, 0);
        }
        let target = match up {
            true if row > 0 => row - 1,
            false if row + 1 < starts.len() => row + 1,
            _ => return false,
        };
        let start = starts[target];
        let next = starts.get(target + 1).copied();
        let line = &self.text[start..next.unwrap_or(self.text.len())];
        // The end of a wrapped row is already the next row, so stop one short of it.
        let limit = match (line.strip_suffix('\n'), next) {
            (Some(line), _) => line.len(),
            (None, Some(_)) => line.char_indices().next_back().map_or(0, |(i, _)| i),
            (None, None) => line.len(),
        };
        let mut used = 0;
        let offset = line[..limit]
            .char_indices()
            .find(|(_, c)| {
                used += columns(*c);
                used > column
            })
            .map_or(limit, |(i, _)| i);
        self.cursor = start + offset;
        // Never come to rest inside an inline token.
        for atom in &self.atoms {
            for (at, _) in self.text.match_indices(atom.as_str()) {
                if at < self.cursor && self.cursor < at + atom.len() {
                    self.cursor = at;
                }
            }
        }
        true
    }

    /// Returns false for keys the editor does not own.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        // Moving the cursor ends a run of typing.
        if ctrl || alt || !matches!(key.code, KeyCode::Char(_)) {
            self.typing = false;
        }
        match key.code {
            // Word movement: ctrl or alt with the arrows, or the readline
            // alt+b / alt+f that some terminals send for them.
            KeyCode::Left if ctrl || alt => self.cursor = self.word_start(),
            KeyCode::Right if ctrl || alt => self.cursor = self.word_end(),
            KeyCode::Char('b') if alt => self.cursor = self.word_start(),
            KeyCode::Char('f') if alt => self.cursor = self.word_end(),
            KeyCode::Char('z') if ctrl && !shift => self.undo(false),
            KeyCode::Char('y') if ctrl => self.undo(true),
            KeyCode::Char('z' | 'Z') if ctrl => self.undo(true),
            KeyCode::Char('a') if ctrl => self.cursor = self.line_start(),
            KeyCode::Char('e') if ctrl => self.cursor = self.line_end(),
            // Most terminals send ctrl+backspace as the ctrl+h byte.
            KeyCode::Char('w' | 'h') if ctrl => self.delete_word_back(),
            KeyCode::Char('j') if ctrl => self.insert("\n"),
            KeyCode::Char(c) if !ctrl && !alt => self.insert(c.encode_utf8(&mut [0; 4])),
            KeyCode::Enter if alt || key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.insert("\n")
            }
            KeyCode::Backspace if ctrl || alt => self.delete_word_back(),
            KeyCode::Backspace => self.remove(self.previous(), self.cursor),
            KeyCode::Delete => {
                let end = if ctrl || alt {
                    self.word_end()
                } else {
                    self.next()
                };
                self.remove(self.cursor, end);
            }
            KeyCode::Char('d') if alt => self.remove(self.cursor, self.word_end()),
            KeyCode::Left => self.cursor = self.previous(),
            KeyCode::Right => self.cursor = self.next(),
            KeyCode::Home => self.cursor = self.line_start(),
            KeyCode::End => self.cursor = self.line_end(),
            KeyCode::Up | KeyCode::Down => return self.vertical(key.code == KeyCode::Up),
            _ => return false,
        }
        true
    }

    /// Byte offset at which each visual row starts. Rows break after the last space that
    /// fits; only a word wider than the box is split.
    fn starts(&self, max: usize) -> Vec<usize> {
        let mut starts = vec![0];
        let (mut column, mut word) = (0, None);
        for (offset, c) in self.text.char_indices() {
            if c == '\n' {
                starts.push(offset + 1);
                (column, word) = (0, None);
                continue;
            }
            let w = columns(c);
            if column + w > max {
                let start = word.take().unwrap_or(offset);
                column = self.text[start..offset].chars().map(columns).sum();
                starts.push(start);
                // The carried word can still leave no room for this character.
                if column + w > max {
                    starts.push(offset);
                    column = 0;
                }
            }
            column += w;
            if c == ' ' {
                word = Some(offset + 1);
            }
        }
        starts
    }

    /// Hard-wraps by columns and returns the visual rows plus the cursor's (column, row).
    pub fn layout(&self, max: usize) -> (Vec<String>, (u16, u16)) {
        let max = max.max(2);
        self.wrap.set(max);
        let starts = self.starts(max);
        let ends = starts.iter().skip(1).copied().chain([self.text.len()]);
        let mut rows: Vec<String> = starts
            .iter()
            .zip(ends)
            .map(|(&start, end)| self.text[start..end].trim_end_matches('\n').to_string())
            .collect();
        let row = starts.partition_point(|&s| s <= self.cursor) - 1;
        let column: usize = self.text[starts[row]..self.cursor]
            .chars()
            .map(columns)
            .sum();
        // Past the end of a full row, the cursor waits at the start of the next.
        let cursor = if column >= max && self.cursor == self.text.len() {
            (0, row as u16 + 1)
        } else {
            (column as u16, row as u16)
        };
        if usize::from(cursor.1) == rows.len() {
            rows.push(String::new());
        }
        (rows, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_backspace_and_delete_remove_whole_words() {
        let ctrl = |code| KeyEvent::new(code, KeyModifiers::CONTROL);
        for backspace in [KeyCode::Backspace, KeyCode::Char('h')] {
            let mut editor = Editor::with("one two three");
            editor.key(ctrl(backspace));
            assert_eq!(editor.text(), "one two ");
        }
        let mut editor = Editor::with("one two three");
        editor.key(KeyEvent::from(KeyCode::Home));
        editor.key(ctrl(KeyCode::Delete));
        assert_eq!(editor.text(), " two three");
        editor.key(ctrl(KeyCode::Delete));
        assert_eq!(editor.text(), " three");
    }

    #[test]
    fn wraps_between_words_and_splits_only_long_ones() {
        let rows = |text: &str| Editor::with(text).layout(10).0;
        assert_eq!(rows("only one should"), ["only one ", "should"]);
        assert_eq!(rows("abcdefghijkl"), ["abcdefghij", "kl"]);
        assert_eq!(rows("a abcdefghijkl"), ["a ", "abcdefghij", "kl"]);
        assert_eq!(rows("abcdefghij"), ["abcdefghij", ""]);
        assert_eq!(Editor::with("only one should").layout(10).1, (6, 1));
    }

    #[test]
    fn inline_tokens_move_and_delete_as_one() {
        let mut editor = Editor::with("see  now");
        editor.cursor = 4;
        editor.insert_atom("[a.png]".into());
        assert_eq!(editor.text(), "see [a.png] now");
        editor.key(KeyEvent::from(KeyCode::Left));
        assert_eq!(editor.cursor, 4);
        editor.key(KeyEvent::from(KeyCode::Right));
        editor.key(KeyEvent::from(KeyCode::Backspace));
        assert_eq!(editor.text(), "see  now");
    }

    #[test]
    fn modified_arrows_move_word_by_word() {
        for modifier in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            let mut editor = Editor::with("one two three");
            let mut press = |code| {
                editor.key(KeyEvent::new(code, modifier));
                editor.cursor
            };
            assert_eq!(press(KeyCode::Left), 8);
            assert_eq!(press(KeyCode::Left), 4);
            assert_eq!(press(KeyCode::Right), 7);
        }
    }

    #[test]
    fn undo_takes_back_words_and_redo_restores_them() {
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        let mut editor = Editor::default();
        for c in "one two".chars() {
            editor.key(KeyEvent::from(KeyCode::Char(c)));
        }
        editor.key(ctrl('z'));
        assert_eq!(editor.text(), "one ");
        editor.key(ctrl('z'));
        assert_eq!(editor.text(), "one");
        editor.key(ctrl('y'));
        editor.key(ctrl('y'));
        assert_eq!(editor.text(), "one two");
        editor.take();
        editor.key(ctrl('z'));
        assert_eq!(editor.text(), "one two");
    }

    #[test]
    fn up_and_down_move_by_the_rows_on_screen() {
        let mut editor = Editor::with("only one should\nok");
        editor.layout(10); // "only one ", "should", "ok"
        let mut press = |code| {
            let moved = editor.key(KeyEvent::from(code));
            (moved, editor.cursor)
        };
        assert_eq!(press(KeyCode::Up), (true, 11));
        assert_eq!(press(KeyCode::Up), (true, 2));
        assert_eq!(press(KeyCode::Up), (false, 2));
        assert_eq!(press(KeyCode::Down), (true, 11));
        assert_eq!(press(KeyCode::Down), (true, 18));
        assert_eq!(press(KeyCode::Down), (false, 18));
        // The end of a wrapped row stays on that row.
        let mut editor = Editor::with("only one should");
        editor.layout(10);
        editor.cursor = 15;
        editor.key(KeyEvent::from(KeyCode::Up));
        assert_eq!(editor.cursor, 6);
    }

    #[test]
    fn edits_words_lines_and_layout() {
        let mut editor = Editor::with("see @src/ma");
        assert_eq!(editor.word(), "@src/ma");
        editor.replace_word("@src/main.rs ");
        assert_eq!(editor.text(), "see @src/main.rs ");
        editor.set("é\nab");
        let (rows, cursor) = editor.layout(10);
        assert_eq!((rows.len(), cursor), (2, (2, 1)));
        editor.key(KeyEvent::from(KeyCode::Up));
        editor.key(KeyEvent::from(KeyCode::Backspace));
        assert_eq!(editor.text(), "\nab");
    }
}
