//! Draws the waiting request's card where the composer is.
use crate::app::{Act, App, Press};
use crate::text::{sanitize, width, wrap};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};

enum Row {
    Text(Line<'static>),
    Input(usize),
    Buttons,
}

fn rows(app: &App, max: usize) -> Vec<Row> {
    use e3_core::RequestKind::*;
    let theme = &app.theme;
    let Some(form) = &app.form else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    let text = |rows: &mut Vec<Row>, content: &str, style: Style| {
        for line in sanitize(content).lines() {
            for wrapped in wrap(&[(line.to_string(), style)], max, "") {
                rows.push(Row::Text(wrapped));
            }
        }
    };
    let (title, reason, note) = match &form.request.kind {
        Secret {
            label,
            reason,
            file,
            url,
            ..
        } => {
            let note = if *file {
                "Kept out of chat, in a private file this agent's commands can read for 24 hours"
            } else {
                "Stored securely, never shown to the agent"
            };
            let reason = match url.as_deref().filter(|url| crate::app::web(url)) {
                Some(url) => format!("{reason}\n{url}"),
                None => reason.clone(),
            };
            (label.clone(), reason, note.to_string())
        }
        Link {
            url,
            reason,
            access,
        } => (
            format!("Link {}", url.as_deref().unwrap_or("another environment")),
            reason.clone(),
            format!("Its agents get {access} access there"),
        ),
        Handoff { label } => (
            format!("Move this thread to {label}").trim().to_string(),
            String::new(),
            "Accept a move in the T3 Code app; e3code can only decline it.".into(),
        ),
        Feedback { report, .. } => (
            "Send this report to the T3 team?".into(),
            report
                .iter()
                .map(|(name, value)| format!("{name}: {value}"))
                .collect::<Vec<_>>()
                .join("\n"),
            String::new(),
        ),
    };
    text(&mut rows, &title, theme.bold());
    text(&mut rows, &reason, theme.muted());
    for (index, input) in form.inputs.iter().enumerate() {
        // A single secret's label is the title already.
        if input.label != title {
            text(&mut rows, &input.label, theme.text());
        }
        rows.push(Row::Input(index));
    }
    text(&mut rows, &note, theme.faint());
    rows.push(Row::Buttons);
    text(
        &mut rows,
        "tab move · enter confirm · esc back to chat",
        theme.faint(),
    );
    rows
}

pub fn height(app: &App, column: u16) -> u16 {
    rows(app, usize::from(column.saturating_sub(4))).len() as u16 + 2
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme.clone();
    frame.render_widget(
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme.color(theme.accent)),
        area,
    );
    let max = usize::from(area.width.saturating_sub(4));
    let mut rows = rows(app, max);
    // Short windows lose the top of a long reason, never the inputs or buttons.
    let room = usize::from(area.height.saturating_sub(2));
    rows.drain(..rows.len().saturating_sub(room));
    let typing = app.overlays.is_empty() && !(app.terminal.focused && app.terminal_open());
    for (y, row) in (area.y + 1..).zip(rows) {
        let rect = Rect::new(area.x + 2, y, area.width.saturating_sub(4), 1);
        let Some(form) = &app.form else {
            return;
        };
        match row {
            Row::Text(line) => frame.render_widget(Paragraph::new(line), rect),
            Row::Input(index) => {
                let input = &form.inputs[index];
                let focused = form.focus == index;
                let room = max.saturating_sub(3);
                let value: String = if input.masked && !form.reveal {
                    "•".repeat(input.editor.text().chars().count())
                } else {
                    sanitize(input.editor.text())
                };
                // The end stays in view: that is where typing goes.
                let skip = value.chars().count().saturating_sub(room);
                let value: String = value.chars().skip(skip).collect();
                let shown = if value.is_empty() {
                    Span::styled(input.placeholder.clone(), theme.faint())
                } else {
                    Span::styled(value.clone(), theme.text())
                };
                let mark = if focused {
                    theme.accent()
                } else {
                    theme.faint()
                };
                frame.render_widget(
                    Paragraph::new(Line::from(vec![Span::styled("▏ ", mark), shown])),
                    rect,
                );
                if focused && typing {
                    let x = rect.x + 2 + width(&value) as u16;
                    frame.set_cursor_position(Position::new(x.min(rect.right()), y));
                }
                app.click(rect, Act::FormFocus(index));
            }
            Row::Buttons => {
                let inputs = form.inputs.len();
                let focus = form.focus;
                let mut x = rect.x;
                for (i, (label, press)) in form.buttons().into_iter().enumerate() {
                    let label = format!("[ {label} ]");
                    let w = width(&label) as u16;
                    if x + w > rect.right() {
                        break;
                    }
                    let mut style = match press {
                        Press::Submit => theme.accent(),
                        _ => theme.muted(),
                    };
                    if focus == inputs + i {
                        style = style.add_modifier(Modifier::REVERSED);
                    }
                    let at = Rect::new(x, y, w, 1);
                    frame.render_widget(Paragraph::new(Span::styled(label, style)), at);
                    app.click(at, Act::FormPress(press));
                    x += w + 1;
                }
            }
        }
    }
}
