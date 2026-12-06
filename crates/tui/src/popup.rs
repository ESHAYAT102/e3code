//! Menus and popovers: the only things drawn with a background.
use crate::app::{App, MenuItem, Overlay, filtered};
use crate::text::{truncate, width};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
};

/// Which entry sits on content row `row`, accounting for separator lines.
pub fn menu_row(items: &[MenuItem], row: usize) -> Option<usize> {
    let mut at = 0;
    for (index, entry) in items.iter().enumerate() {
        at += usize::from(entry.separator && index > 0);
        if at == row {
            return Some(index);
        }
        at += 1;
    }
    None
}

/// The content row entry `index` is drawn on.
fn row_of(items: &[MenuItem], index: usize) -> usize {
    rows_of(&items[..index.min(items.len())])
        + usize::from(index > 0 && items.get(index).is_some_and(|i| i.separator))
}

fn rows_of(items: &[MenuItem]) -> usize {
    items.len() + items.iter().skip(1).filter(|i| i.separator).count()
}

pub fn panel(frame: &mut Frame, app: &App, rect: Rect, title: &str) -> Rect {
    let theme = &app.theme;
    frame.render_widget(Clear, rect);
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme.color(theme.border).bg(theme.popup))
        .style(Style::new().fg(theme.text).bg(theme.popup));
    if !title.is_empty() {
        block = block.title(Span::styled(
            format!(" {title} "),
            theme.bold().bg(theme.popup),
        ));
    }
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    inner
}

/// A list row: label on the left, detail on the right.
fn row(
    app: &App,
    entry: &MenuItem,
    active: bool,
    max: usize,
    status: Option<Span<'static>>,
) -> Line<'static> {
    let theme = &app.theme;
    let color = if entry.disabled {
        theme.faint
    } else if entry.destructive {
        theme.red
    } else {
        theme.text
    };
    // A thread's status sits in the same two columns as the check mark, so no title moves.
    let mark = match (&status, entry.checked) {
        (_, true) => Span::styled("✓ ", theme.accent()),
        (Some(status), false) => {
            let glyph: String = status.content.chars().take(1).collect();
            Span::styled(format!("{glyph} "), status.style)
        }
        (None, false) => Span::raw("  "),
    };
    let arrow = if entry.children.is_empty() {
        " "
    } else {
        "›"
    };
    let reserved = 0;
    let detail = truncate(&entry.detail, (max / 2).saturating_sub(reserved));
    let label = truncate(
        &entry.label,
        max.saturating_sub(width(&detail) + reserved + 5),
    );
    let gap = max.saturating_sub(width(&label) + width(&detail) + reserved + 4);
    let mut spans = vec![
        mark,
        Span::styled(label, theme.color(color)),
        Span::raw(" ".repeat(gap)),
        Span::styled(detail, theme.muted()),
    ];
    spans.push(Span::styled(format!(" {arrow}"), theme.muted()));
    let line = Line::from(spans);
    if active && !entry.disabled {
        line.style(
            Style::new()
                .bg(theme.popup_active)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        line
    }
}

fn list(app: &App, items: &[MenuItem], cursor: usize, max: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (index, entry) in items.iter().enumerate() {
        if entry.separator && index > 0 {
            lines.push(Line::styled(
                "─".repeat(max),
                app.theme.color(app.theme.border),
            ));
        }
        lines.push(row(app, entry, index == cursor, max, None));
    }
    lines
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width.saturating_sub(2));
    let h = h.min(area.height.saturating_sub(2));
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 3,
        w,
        h,
    )
}

fn anchored(area: Rect, at: Position, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let x = at.x.min(area.right().saturating_sub(w));
    // Below the pointer if it fits, else on the roomier side, shortened to fit there.
    let below = area.bottom().saturating_sub(at.y);
    let above = at.y.saturating_sub(area.y);
    if h > below && above > below {
        let h = h.min(above);
        Rect::new(x, at.y - h, w, h)
    } else {
        Rect::new(x, at.y, w, h.min(below))
    }
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let mut overlays = std::mem::take(&mut app.overlays);
    for overlay in &mut overlays {
        match overlay {
            Overlay::Menu {
                at,
                items,
                cursor,
                first,
                followed,
                rect,
            } => {
                let widest = items
                    .iter()
                    .map(|i| width(&i.label) + width(&i.detail))
                    .max()
                    .unwrap_or(0);
                let w = (widest + 10).clamp(22, 60) as u16;
                *rect = anchored(area, *at, w, rows_of(items) as u16 + 2);
                let inner = panel(frame, app, *rect, "");
                let lines = list(app, items, *cursor, inner.width.into());
                let (total, height) = (lines.len(), usize::from(inner.height));
                // Follow the cursor when it moves; the wheel may scroll away from it.
                if *followed != Some(*cursor) {
                    let row = row_of(items, *cursor);
                    // The first entry brings any heading above it into view.
                    let top = if row <= 1 { 0 } else { row };
                    *first = (*first).clamp((row + 1).saturating_sub(height), top);
                    *followed = Some(*cursor);
                }
                *first = (*first).min(total.saturating_sub(height));
                let shown: Vec<Line> = lines.into_iter().skip(*first).take(height).collect();
                frame.render_widget(Paragraph::new(shown), inner);
                if total > height {
                    let mut state = ScrollbarState::new(total - height + 1).position(*first);
                    let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
                        .begin_symbol(None)
                        .end_symbol(None)
                        .track_symbol(Some("│"))
                        .thumb_symbol("┃")
                        .style(app.theme.color(app.theme.muted).bg(app.theme.popup));
                    let track = Rect::new(rect.x, inner.y, rect.width, inner.height);
                    frame.render_stateful_widget(bar, track, &mut state);
                }
            }
            Overlay::Picker {
                title,
                items,
                filter,
                cursor,
                live,
                rect,
            } => {
                let matches = filtered(items, if *live { "" } else { filter.text() });
                *rect = centered(area, 84, (matches.len() as u16 + 4).clamp(6, 22));
                let inner = panel(frame, app, *rect, title);
                let height = usize::from(inner.height.saturating_sub(2));
                *cursor = (*cursor).min(matches.len().saturating_sub(1));
                let first = cursor.saturating_sub(height.saturating_sub(1));
                let query = if filter.is_empty() {
                    let hint = if *live {
                        "Type to search…"
                    } else {
                        "Type to filter…"
                    };
                    Span::styled(hint, app.theme.faint())
                } else {
                    Span::styled(filter.text().to_string(), app.theme.text())
                };
                let mut lines = vec![
                    Line::from(vec![Span::styled("⌕ ", app.theme.muted()), query]),
                    Line::styled(
                        "─".repeat(inner.width.into()),
                        app.theme.color(app.theme.border),
                    ),
                ];
                for (index, entry) in matches.iter().enumerate().skip(first).take(height) {
                    let status = match &entry.act {
                        Some(crate::app::Act::Select(id)) => app
                            .summary(id)
                            .and_then(|thread| crate::view::status_mark(&app.theme, thread)),
                        _ => None,
                    };
                    lines.push(row(
                        app,
                        entry,
                        index == *cursor,
                        inner.width.into(),
                        status,
                    ));
                }
                if matches.is_empty() {
                    lines.push(Line::styled("  No matches", app.theme.muted()));
                }
                frame.render_widget(Paragraph::new(lines), inner);
                let column = inner.x + 2 + width(filter.text()) as u16;
                frame.set_cursor_position(Position::new(column.min(inner.right()), inner.y));
            }
            Overlay::Models { state, rect } => {
                *rect = crate::picker::draw(frame, app, state);
            }
            Overlay::Projects { state, rect } => {
                *rect = crate::projects::draw(frame, app, state);
            }
            Overlay::Files { state, rect } => {
                *rect = crate::browser::draw(frame, app, state);
            }
            Overlay::Prompt {
                title,
                editor,
                rect,
                ..
            } => {
                let w = 72.min(area.width.saturating_sub(2));
                let (rows, cursor) = editor.layout(usize::from(w.saturating_sub(4)));
                *rect = centered(area, w, rows.len() as u16 + 4);
                let inner = panel(frame, app, *rect, title);
                let mut lines: Vec<Line> = rows
                    .into_iter()
                    .map(|r| Line::raw(format!(" {r}")))
                    .collect();
                lines.push(Line::default());
                lines.push(Line::styled(
                    " enter confirm · esc cancel",
                    app.theme.faint(),
                ));
                frame.render_widget(Paragraph::new(lines), inner);
                frame
                    .set_cursor_position(Position::new(inner.x + 1 + cursor.0, inner.y + cursor.1));
            }
            Overlay::Text {
                title,
                lines,
                scroll,
                rect,
            } => {
                *rect = centered(
                    area,
                    area.width.saturating_sub(8),
                    area.height.saturating_sub(4),
                );
                let inner = panel(frame, app, *rect, title);
                let visible: Vec<Line> = if lines.is_empty() {
                    vec![Line::styled("Nothing to show.", app.theme.muted())]
                } else {
                    lines
                        .iter()
                        .skip(*scroll)
                        .take(inner.height.into())
                        .cloned()
                        .collect()
                };
                frame.render_widget(Paragraph::new(visible), inner);
            }
            Overlay::Settings { state, rect } => {
                *rect = crate::settings::draw(frame, app, state);
            }
            Overlay::Usage { state, rect } => {
                *rect = crate::usage::draw(frame, app, state);
            }
        }
    }
    app.overlays = overlays;
}
