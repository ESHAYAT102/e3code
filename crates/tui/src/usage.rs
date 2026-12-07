//! The Usage window, laid out like the app's: range and view tabs, the total beside a
//! daily chart, totals, cost by type and a breakdown table.
use crate::app::{Act, App, Overlay, item, now_ms};
use crate::text::{one_line, relative_time, truncate, width};
use crate::theme::Theme;
use e3_core::{UsageBucket, UsageSummary, UsageWindow};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use std::collections::BTreeMap;

const RANGES: [(u32, &str); 4] = [
    (1, "Past 24h"),
    (7, "7 days"),
    (30, "30 days"),
    (90, "90 days"),
];
const VIEWS: [(View, &str); 3] = [
    (View::Cost, "Cost"),
    (View::Tokens, "Tokens"),
    (View::Limits, "Limits"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Cost,
    Tokens,
    Limits,
}

#[derive(Debug, Clone)]
pub enum Target {
    Range(u32),
    View(View),
    Providers,
    ByDay(bool),
    Refresh,
    Close,
}

#[derive(Debug)]
pub struct State {
    pub days: u32,
    pub view: View,
    pub provider: Option<String>,
    by_day: bool,
    scroll: usize,
    hits: Vec<(Rect, Target)>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            days: 30,
            view: View::Cost,
            provider: None,
            by_day: false,
            scroll: 0,
            hits: Vec::new(),
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Sum {
    uncached: u64,
    cached: u64,
    written: u64,
    output: u64,
    cost: f64,
    savings: f64,
    kinds: [f64; 4],
}

impl Sum {
    fn add(&mut self, b: &UsageBucket) {
        self.uncached += b.uncached_input;
        self.cached += b.cached_input;
        self.written += b.cache_write;
        self.output += b.output;
        self.cost += b.cost_usd;
        self.savings += b.cache_savings_usd;
        for (total, kind) in self.kinds.iter_mut().zip(b.category_cost_usd) {
            *total += kind;
        }
    }
    fn tokens(&self) -> u64 {
        self.uncached + self.cached + self.written + self.output
    }
    fn value(&self, view: View) -> f64 {
        match view {
            View::Tokens => self.tokens() as f64,
            _ => self.cost,
        }
    }
}

fn group<'a>(
    buckets: impl Iterator<Item = &'a UsageBucket>,
    key: impl Fn(&UsageBucket) -> String,
) -> BTreeMap<String, Sum> {
    let mut out: BTreeMap<String, Sum> = BTreeMap::new();
    for bucket in buckets {
        out.entry(key(bucket)).or_default().add(bucket);
    }
    out
}

fn money(value: f64) -> String {
    let cents = (value * 100.0).round() as u64;
    format!("${}.{:02}", thousands(cents / 100), cents % 100)
}

fn thousands(value: u64) -> String {
    if value < 1000 {
        value.to_string()
    } else {
        format!("{},{:03}", thousands(value / 1000), value % 1000)
    }
}

fn count(value: u64) -> String {
    let scaled = |unit: f64, suffix: &str| {
        let n = value as f64 / unit;
        let places = if n < 10.0 {
            2
        } else if n < 100.0 {
            1
        } else {
            0
        };
        format!("{n:.places$}{suffix}")
    };
    match value {
        0..1_000 => value.to_string(),
        1_000..1_000_000 => scaled(1e3, "k"),
        1_000_000..1_000_000_000 => scaled(1e6, "M"),
        _ => scaled(1e9, "B"),
    }
}

fn shown(view: View, value: f64) -> String {
    match view {
        View::Tokens => count(value as u64),
        _ => money(value),
    }
}

fn provider_name(kind: &str) -> String {
    match kind {
        "claude" => "Claude Code".into(),
        "codex" => "Codex".into(),
        other => {
            let mut chars = other.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
    }
}

fn provider_color(app: &App, kind: &str) -> Color {
    let theme = &app.theme;
    match kind {
        "claude" => theme.orange,
        "codex" => theme.text,
        "cursor" => theme.blue,
        "opencode" => theme.green,
        _ => theme.accent,
    }
}

/// `2026-12-05` or an RFC 3339 hour, as an axis label.
fn slot_label(slot: &str) -> String {
    if let Ok(time) = chrono::DateTime::parse_from_rfc3339(slot) {
        return time
            .with_timezone(&chrono::Local)
            .format("%-I %p")
            .to_string();
    }
    chrono::NaiveDate::parse_from_str(slot, "%Y-%m-%d")
        .map(|d| d.format("%b %-d").to_string().to_uppercase())
        .unwrap_or_else(|_| slot.to_string())
}

/// Large figures from half blocks, for the headline number.
fn big(text: &str) -> [String; 3] {
    let mut rows = [String::new(), String::new(), String::new()];
    for c in text.chars() {
        let glyph = match c {
            '0' => ["█▀█", "█ █", "▀▀▀"],
            '1' => ["▄█ ", " █ ", "▀▀▀"],
            '2' => ["▀▀█", "█▀▀", "▀▀▀"],
            '3' => ["▀▀█", " ▀█", "▀▀▀"],
            '4' => ["█ █", "▀▀█", "  ▀"],
            '5' => ["█▀▀", "▀▀█", "▀▀▀"],
            '6' => ["█▀▀", "█▀█", "▀▀▀"],
            '7' => ["▀▀█", "  █", "  ▀"],
            '8' => ["█▀█", "█▀█", "▀▀▀"],
            '9' => ["█▀█", "▀▀█", "▀▀▀"],
            '$' => ["▄█▀", "▀█▄", "▄█▀"],
            '.' => [" ", " ", "▀"],
            ',' => [" ", " ", "▞"],
            'k' => ["█ ▄", "██ ", "▀ ▀"],
            'M' => ["█▄█", "█▀█", "▀ ▀"],
            'B' => ["█▀▄", "█▀▄", "▀▀ "],
            _ => [" ", " ", " "],
        };
        for (row, part) in rows.iter_mut().zip(glyph) {
            row.push_str(part);
            row.push(' ');
        }
    }
    rows
}

/// One line per provider over time, drawn with braille dots.
fn chart(
    app: &App,
    slots: &[String],
    series: &[(Color, Vec<f64>)],
    view: View,
    w: usize,
    rows: usize,
) -> Vec<Line<'static>> {
    let theme = &app.theme;
    let peak = series
        .iter()
        .flat_map(|s| s.1.iter().copied())
        .fold(0.0, f64::max);
    // Round the top of the axis up to 1, 2 or 5 times a power of ten.
    let top = if peak <= 0.0 {
        1.0
    } else {
        let unit = 10f64.powf(peak.log10().floor());
        [1.0, 2.0, 5.0, 10.0]
            .iter()
            .map(|n| n * unit)
            .find(|v| *v >= peak)
            .unwrap_or(peak)
    };
    let axis = width(&shown(view, top)) + 1;
    let plot = w.saturating_sub(axis).max(8);
    let (dots_x, dots_y) = (plot * 2, rows * 4);
    let mut cells = vec![(0u8, theme.faint); plot * rows];
    let mut dot = |x: usize, y: usize, color: Color| {
        const BITS: [[u8; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];
        let cell = &mut cells[y / 4 * plot + x / 2];
        cell.0 |= BITS[x % 2][y % 4];
        cell.1 = color;
    };
    for (color, values) in series {
        let mut previous = None;
        for x in 0..dots_x {
            let at = x as f64 / (dots_x - 1) as f64 * values.len().saturating_sub(1) as f64;
            let (low, part) = (at.floor() as usize, at.fract());
            let a = values.get(low).copied().unwrap_or(0.0);
            let b = values.get(low + 1).copied().unwrap_or(a);
            let value = a + (b - a) * part;
            let y = ((1.0 - value / top) * (dots_y - 1) as f64).round() as usize;
            let from = previous.unwrap_or(y);
            for step in y.min(from)..=y.max(from) {
                dot(x, step.min(dots_y - 1), *color);
            }
            previous = Some(y);
        }
    }
    let mut out = Vec::new();
    for row in 0..rows {
        let label = if row == 0 {
            shown(view, top)
        } else if row == rows / 2 {
            shown(view, top / 2.0)
        } else if row == rows - 1 {
            "0".into()
        } else {
            String::new()
        };
        let grid = row == 0 || row == rows / 2;
        let mut spans = vec![Span::styled(
            format!("{label:>0$} ", axis - 1),
            theme.faint(),
        )];
        for (bits, color) in &cells[row * plot..(row + 1) * plot] {
            let (glyph, color) = match bits {
                0 if grid => ('─', theme.border),
                0 => (' ', theme.faint),
                bits => (
                    char::from_u32(0x2800 + u32::from(*bits)).unwrap_or(' '),
                    *color,
                ),
            };
            spans.push(Span::styled(glyph.to_string(), theme.color(color)));
        }
        out.push(Line::from(spans));
    }
    if let (Some(first), Some(last)) = (slots.first(), slots.last()) {
        let middle = slot_label(&slots[slots.len() / 2]);
        let (first, last) = (slot_label(first), slot_label(last));
        let left = (plot / 2).saturating_sub(width(&first) + width(&middle) / 2);
        let right = plot.saturating_sub(width(&first) + left + width(&middle) + width(&last));
        out.push(Line::styled(
            format!(
                "{}{first}{}{middle}{}{last}",
                " ".repeat(axis),
                " ".repeat(left),
                " ".repeat(right)
            ),
            theme.faint(),
        ));
    }
    out
}

fn pad(line: Line<'static>, w: usize) -> Vec<Span<'static>> {
    let used = line.width();
    let mut spans = line.spans;
    spans.push(Span::raw(" ".repeat(w.saturating_sub(used))));
    spans
}

/// The body below the tabs, and the buttons inside it as (line, column, width, target).
type Body = (Vec<Line<'static>>, Vec<(usize, u16, u16, Target)>);

fn history(app: &App, state: &State, data: &UsageSummary, w: usize) -> Body {
    let theme = &app.theme;
    let view = state.view;
    let wanted = |b: &&UsageBucket| state.provider.as_ref().is_none_or(|p| *p == b.provider);
    let buckets: Vec<&UsageBucket> = data.buckets.iter().filter(wanted).collect();
    let mut total = Sum::default();
    buckets.iter().for_each(|b| total.add(b));
    let providers = group(buckets.iter().copied(), |b| b.provider.clone());
    let sessions = |kind: &str| {
        data.sessions
            .iter()
            .filter(|s| s.0 == kind)
            .map(|s| s.1)
            .sum::<u64>()
    };
    let session_total: u64 = providers.keys().map(|k| sessions(k)).sum();

    // Headline and providers.
    let left_width = 40.min(w);
    let mut left: Vec<Line<'static>> = big(shown(view, total.value(view)).trim_start_matches('$'))
        .into_iter()
        .map(|row| Line::styled(truncate(&row, left_width), theme.bold()))
        .collect();
    let unit = if view == View::Tokens {
        "tokens"
    } else {
        "API estimate"
    };
    left.push(Line::styled(
        format!("{session_total} sessions · {unit}"),
        theme.muted(),
    ));
    let mut ordered: Vec<(&String, &Sum)> = providers.iter().collect();
    ordered.sort_by(|a, b| b.1.value(view).total_cmp(&a.1.value(view)));
    for (kind, sum) in &ordered {
        let name = provider_name(kind);
        let note = format!(" {} sessions", sessions(kind));
        let value = shown(view, sum.value(view));
        let gap = left_width.saturating_sub(2 + width(&name) + width(&note) + width(&value) + 2);
        left.push(Line::default());
        left.push(Line::from(vec![
            Span::styled("● ", theme.color(provider_color(app, kind))),
            Span::styled(name, theme.text()),
            Span::styled(note, theme.faint()),
            Span::raw(" ".repeat(gap)),
            Span::styled(value, theme.bold()),
        ]));
        let share = 100.0 * sum.value(view) / total.value(view).max(f64::MIN_POSITIVE);
        let detail = if view == View::Tokens {
            format!("{share:.1}% of tokens · {}", money(sum.cost))
        } else {
            format!("{share:.1}% of cost · {} tokens", count(sum.tokens()))
        };
        left.push(Line::styled(detail, theme.muted()));
    }

    // Chart beside the headline when there is room, below it otherwise.
    let side = w >= left_width + 44;
    let chart_width = if side { w - left_width - 4 } else { w };
    let series: Vec<(Color, Vec<f64>)> = ordered
        .iter()
        .rev()
        .map(|(kind, _)| {
            let by_slot = group(
                buckets.iter().copied().filter(|b| b.provider == **kind),
                |b| b.slot.clone(),
            );
            let values = data
                .slots
                .iter()
                .map(|s| by_slot.get(s).map_or(0.0, |sum| sum.value(view)))
                .collect();
            (provider_color(app, kind), values)
        })
        .collect();
    let period = if state.days == 1 { "Hourly" } else { "Daily" };
    let what = if view == View::Tokens {
        "tokens"
    } else {
        "cost"
    };
    let mut right = vec![Line::styled(format!("{period} {what}"), theme.bold())];
    right.extend(chart(app, &data.slots, &series, view, chart_width, 11));

    let mut out: Vec<Line<'static>> = Vec::new();
    if side {
        for i in 0..left.len().max(right.len()) {
            let mut spans = pad(left.get(i).cloned().unwrap_or_default(), left_width + 4);
            spans.extend(right.get(i).cloned().unwrap_or_default().spans);
            out.push(Line::from(spans));
        }
    } else {
        out.append(&mut left);
        out.push(Line::default());
        out.append(&mut right);
    }

    // Totals.
    out.push(Line::default());
    out.push(Line::styled("Totals", theme.bold()));
    let totals = [
        ("Processed tokens", count(total.tokens())),
        ("Cached input", count(total.cached)),
        ("Uncached input", count(total.uncached)),
        ("Output", count(total.output)),
        ("Cache savings", money(total.savings)),
    ];
    let columns = (w / 20).clamp(1, totals.len());
    for chunk in totals.chunks(columns) {
        let cell = w / columns;
        let row = |value: bool| {
            Line::from(
                chunk
                    .iter()
                    .map(|(label, figure)| {
                        let text = if value { figure.as_str() } else { label };
                        let style = if value { theme.bold() } else { theme.muted() };
                        Span::styled(format!("{:<cell$}", truncate(text, cell)), style)
                    })
                    .collect::<Vec<_>>(),
            )
        };
        out.push(row(false));
        out.push(row(true));
    }

    // Cost by type.
    let spent: f64 = total.kinds.iter().sum();
    if spent > 0.0 {
        out.push(Line::default());
        out.push(Line::styled("Cost by type", theme.bold()));
        let kinds = [
            ("Input", theme.muted),
            ("Cache read", theme.faint),
            ("Cache write", theme.accent),
            ("Output", theme.text),
        ];
        let bar = w.min(80);
        let mut spans = Vec::new();
        for ((_, color), amount) in kinds.iter().zip(total.kinds) {
            let length = ((amount / spent) * bar as f64).round() as usize;
            if length > 0 {
                spans.push(Span::styled(
                    "━".repeat(length.saturating_sub(1).max(1)),
                    theme.color(*color),
                ));
                spans.push(Span::raw(" "));
            }
        }
        out.push(Line::from(spans));
        let mut legend = Vec::new();
        for ((name, color), amount) in kinds.iter().zip(total.kinds) {
            legend.push(Span::styled("■ ", theme.color(*color)));
            legend.push(Span::styled(format!("{name} "), theme.muted()));
            legend.push(Span::styled(format!("{}   ", money(amount)), theme.text()));
        }
        out.push(Line::from(legend));
    }

    // Breakdown table.
    let mut buttons = Vec::new();
    out.push(Line::default());
    let table = w;
    let tabs = table.saturating_sub(width("Breakdown") + 14);
    let tab = |on: bool| {
        if on {
            theme.bold().bg(theme.popup_active)
        } else {
            theme.muted()
        }
    };
    let column = (width("Breakdown") + tabs) as u16;
    buttons.push((out.len(), column, 7, Target::ByDay(false)));
    buttons.push((out.len(), column + 8, 5, Target::ByDay(true)));
    out.push(Line::from(vec![
        Span::styled("Breakdown", theme.bold()),
        Span::raw(" ".repeat(tabs)),
        Span::styled(" Model ", tab(!state.by_day)),
        Span::raw(" "),
        Span::styled(" Day ", tab(state.by_day)),
    ]));
    let rows = if state.by_day {
        group(buckets.iter().copied(), |b| b.slot.clone())
    } else {
        group(buckets.iter().copied(), |b| b.model.clone())
    };
    let mut rows: Vec<(String, Sum)> = rows.into_iter().collect();
    if state.by_day {
        rows.reverse();
    } else {
        rows.sort_by(|a, b| b.1.value(view).total_cmp(&a.1.value(view)));
    }
    // As in the app: rank, name over a bar of its share, then the figures at the right.
    let name = table.saturating_sub(4 + 36);
    let head = if state.by_day { "Day" } else { "Model" };
    out.push(Line::styled(
        format!(
            "#   {head:<name$}{:>14}{:>10}{:>12}",
            "Cost", "Share", "Tokens"
        ),
        theme.faint(),
    ));
    let rule = Line::styled("─".repeat(table), theme.color(theme.border));
    out.push(rule.clone());
    for (rank, (key, sum)) in rows.into_iter().enumerate() {
        let share = sum.value(view) / total.value(view).max(f64::MIN_POSITIVE);
        let percent = match share * 100.0 {
            p if p > 0.0 && p < 0.1 => "<0.1%".to_string(),
            p => format!("{p:.1}%"),
        };
        let kind = buckets
            .iter()
            .find(|b| !state.by_day && b.model == key)
            .map(|b| b.provider.as_str());
        let (mark, label) = match kind {
            Some(kind) => {
                let glyph = match kind {
                    "claude" => "✻ ",
                    "codex" => "❂ ",
                    _ => "◇ ",
                };
                (
                    Span::styled(glyph, theme.color(provider_color(app, kind))),
                    one_line(&key, name.saturating_sub(3)),
                )
            }
            None => (Span::raw(""), slot_label(&key)),
        };
        let room = name.saturating_sub(width(&mark.content));
        out.push(Line::from(vec![
            Span::styled(format!("{:<4}", rank + 1), theme.faint()),
            mark,
            Span::styled(format!("{:<room$}", truncate(&label, room)), theme.text()),
            Span::styled(format!("{:>14}", money(sum.cost)), theme.text()),
            Span::styled(format!("{percent:>10}"), theme.muted()),
            Span::styled(format!("{:>12}", count(sum.tokens())), theme.muted()),
        ]));
        if let Some(kind) = kind {
            let length = ((share * name as f64 * 0.7).round() as usize).clamp(1, name);
            out.push(Line::from(vec![
                Span::raw("      "),
                Span::styled("▔".repeat(length), theme.color(provider_color(app, kind))),
            ]));
        }
        out.push(rule.clone());
    }
    for note in &data.notes {
        out.push(Line::default());
        out.push(Line::styled(one_line(note, w), theme.color(theme.yellow)));
    }
    (out, buttons)
}

fn limits(app: &App, w: usize) -> Vec<Line<'static>> {
    let theme = &app.theme;
    let windows = match &app.usage {
        None => return vec![Line::styled("Loading…", theme.muted())],
        // Entries with neither a percentage nor banked resets have nothing to draw.
        Some(windows) => windows
            .iter()
            .filter(|w| w.used_percent.is_some() || w.banked.is_some()),
    };
    let bar = w.saturating_sub(36).min(60);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut provider = "";
    for window in windows {
        if window.provider != provider {
            provider = &window.provider;
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(Line::styled(one_line(provider, w), theme.bold()));
        }
        if let Some(count) = window.banked {
            lines.extend(banked_lines(theme, window, count, w));
            continue;
        }
        // What is left, as the app shows it.
        let percent = 100.0 - window.used_percent.unwrap_or_default().clamp(0.0, 100.0);
        let filled = ((percent / 100.0) * bar as f64)
            .round()
            .clamp(0.0, bar as f64) as usize;
        let color = if percent < 15.0 {
            theme.red
        } else {
            theme.accent
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!("  {:<18}", one_line(&window.label, 18)),
                theme.muted(),
            ),
            Span::styled("━".repeat(filled), theme.color(color)),
            Span::styled("─".repeat(bar - filled), theme.faint()),
            Span::styled(
                format!(" {percent:>3.0}% left"),
                // An empty bar has no color of its own to warn with.
                if percent < 15.0 {
                    theme.color(theme.red)
                } else {
                    theme.text()
                },
            ),
        ]));
        if let Some(at) = window.resets_at {
            let left = relative_time(now_ms(), at);
            if left != "now" {
                lines.push(Line::styled(format!("  resets in {left}"), theme.faint()));
            }
        }
    }
    if lines.is_empty() {
        lines.push(Line::styled(
            "No provider reports a limit yet.",
            theme.muted(),
        ));
    }
    lines
}

/// Banked resets and when the first of them expires.
fn banked_lines(theme: &Theme, window: &UsageWindow, count: u64, w: usize) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(vec![
        Span::styled(
            format!("  {:<18}", one_line(&window.label, 18)),
            theme.muted(),
        ),
        Span::styled(format!("{count} available"), theme.text()),
    ])];
    if let Some(at) = window.expires_at {
        let left = relative_time(now_ms(), at);
        let date = chrono::DateTime::from_timestamp_millis(at).map(|date| {
            date.with_timezone(&chrono::Local)
                .format("%b %-d, %-I:%M %p")
        });
        if let Some(date) = date.filter(|_| left != "now") {
            let text = format!("expires in {left} · {date}");
            let text = one_line(&text, w.saturating_sub(2));
            lines.push(Line::styled(format!("  {text}"), theme.faint()));
        }
    }
    lines
}

/// Moves lines to the middle of the space as one block, keeping their left edges.
fn centered_block(lines: Vec<Line<'static>>, w: usize, height: usize) -> Vec<Line<'static>> {
    let widest = lines.iter().map(Line::width).max().unwrap_or(0);
    let left = " ".repeat(w.saturating_sub(widest) / 2);
    let top = height.saturating_sub(lines.len()) / 2;
    std::iter::repeat_n(Line::default(), top)
        .chain(lines.into_iter().map(|mut line| {
            line.spans.insert(0, Span::raw(left.clone()));
            line
        }))
        .collect()
}

pub fn draw(frame: &mut Frame, app: &App, state: &mut State) -> Rect {
    let theme = &app.theme;
    let area = frame.area();
    let (dx, dy) = (
        if area.width > 90 { 5 } else { 0 },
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
    if inside.height < 5 || inside.width < 30 {
        return rect;
    }
    let mut put = |r: Rect, line: Line| {
        frame.render_widget(Paragraph::new(line).style(base), r.intersection(inside));
    };
    let mut hits = Vec::new();
    // Writes a clickable label and returns the column after it.
    let mut button =
        |put: &mut dyn FnMut(Rect, Line), x: u16, y: u16, text: String, style: Style, target| {
            let rect = Rect::new(x, y, width(&text) as u16, 1);
            put(rect, Line::styled(text, style));
            hits.push((rect, target));
            rect.right()
        };

    let y = inside.y;
    let provider = state
        .provider
        .as_deref()
        .map_or_else(|| "All providers".into(), provider_name);
    put(
        Rect::new(inside.x + 1, y, 8, 1),
        Line::styled("Usage / ", theme.muted()),
    );
    let end = button(
        &mut put,
        inside.x + 9,
        y,
        format!("{provider} ⌄"),
        theme.bold(),
        Target::Providers,
    );
    let tab = |on: bool| {
        if on {
            theme.bold().bg(theme.popup_active)
        } else {
            theme.muted()
        }
    };
    let tabs: usize = RANGES.iter().map(|r| r.1.len() + 2).sum::<usize>()
        + VIEWS.iter().map(|v| v.1.len() + 2).sum::<usize>()
        + 2;
    // The tabs drop to their own row when they do not fit beside the title.
    let wide = usize::from(inside.right().saturating_sub(end + 10)) >= tabs;
    let (mut x, row) = if wide {
        (inside.right() - 8 - tabs as u16, y)
    } else {
        (inside.x + 1, y + 1)
    };
    for (days, label) in RANGES {
        x = button(
            &mut put,
            x,
            row,
            format!(" {label} "),
            tab(state.days == days),
            Target::Range(days),
        );
    }
    x += 2;
    for (view, label) in VIEWS {
        x = button(
            &mut put,
            x,
            row,
            format!(" {label} "),
            tab(state.view == view),
            Target::View(view),
        );
    }
    button(
        &mut put,
        inside.right() - 7,
        y,
        " ↻ ".into(),
        theme.muted(),
        Target::Refresh,
    );
    button(
        &mut put,
        inside.right() - 4,
        y,
        " ✕ ".into(),
        theme.muted(),
        Target::Close,
    );
    let top = row + 1;
    put(
        Rect::new(inside.x, top, inside.width, 1),
        Line::styled("─".repeat(inside.width.into()), theme.color(theme.border)),
    );

    let body = Rect::new(
        inside.x + 3,
        top + 1,
        inside.width.saturating_sub(6),
        inside.bottom().saturating_sub(top + 1),
    );
    let w = usize::from(body.width);
    let (lines, buttons) = match (state.view, &app.usage_history) {
        (View::Limits, _) => (
            centered_block(limits(app, w), w, body.height.into()),
            Vec::new(),
        ),
        (_, Some(Ok(data))) if data.buckets.is_empty() => {
            let mut lines = vec![Line::styled("No usage in this period.", theme.muted())];
            lines.extend(
                data.notes
                    .iter()
                    .map(|n| Line::styled(one_line(n, w), theme.color(theme.yellow))),
            );
            (lines, Vec::new())
        }
        (_, Some(Ok(data))) => history(app, state, data, w),
        (_, Some(Err(error))) => (
            vec![Line::styled(one_line(error, w), theme.color(theme.red))],
            Vec::new(),
        ),
        (_, None) => (
            vec![Line::styled(
                "Reading usage… this can take a moment.",
                theme.muted(),
            )],
            Vec::new(),
        ),
    };
    let height = usize::from(body.height);
    state.scroll = state.scroll.min(lines.len().saturating_sub(height));
    for (i, line) in lines
        .into_iter()
        .skip(state.scroll)
        .take(height)
        .enumerate()
    {
        put(Rect::new(body.x, body.y + i as u16, body.width, 1), line);
    }
    for (line, column, w, target) in buttons {
        if let Some(row) = line.checked_sub(state.scroll).filter(|r| *r < height) {
            hits.push((
                Rect::new(body.x + column, body.y + row as u16, w, 1),
                target,
            ));
        }
    }
    state.hits = hits;
    rect
}

impl App {
    pub fn limits_shown(&self) -> bool {
        self.overlays
            .iter()
            .any(|o| matches!(o, Overlay::Usage { state, .. } if state.view == View::Limits))
    }

    /// Reads the history for the chosen range and the current limits.
    pub fn load_usage(&mut self) {
        let Some(days) = self.overlays.iter().find_map(|o| match o {
            Overlay::Usage { state, .. } => Some(state.days),
            _ => None,
        }) else {
            return;
        };
        self.usage_history = None;
        self.query_usage(days);
    }

    pub fn set_usage_provider(&mut self, provider: Option<String>) {
        for overlay in &mut self.overlays {
            if let Overlay::Usage { state, .. } = overlay {
                state.provider = provider.clone();
                state.scroll = 0;
            }
        }
    }

    fn usage_target(&mut self, target: Target, at: Position) {
        let Some(Overlay::Usage { state, .. }) = self.overlays.last_mut() else {
            return;
        };
        match target {
            Target::Range(days) if days != state.days => {
                state.days = days;
                state.scroll = 0;
                self.load_usage();
            }
            Target::Range(_) => {}
            Target::View(view) => {
                if view == View::Limits {
                    self.limits_asked = None;
                }
                state.view = view;
                state.scroll = 0;
            }
            Target::ByDay(by_day) => state.by_day = by_day,
            Target::Refresh => self.load_usage(),
            Target::Close => {
                self.overlays.pop();
            }
            Target::Providers => {
                let current = state.provider.clone();
                let mut kinds: Vec<String> = match &self.usage_history {
                    Some(Ok(data)) => data.buckets.iter().map(|b| b.provider.clone()).collect(),
                    _ => Vec::new(),
                };
                kinds.sort();
                kinds.dedup();
                let mut items = vec![
                    item("All providers", Act::UsageProvider(None)).checked(current.is_none()),
                ];
                items.extend(kinds.into_iter().map(|k| {
                    item(provider_name(&k), Act::UsageProvider(Some(k.clone())))
                        .checked(current.as_ref() == Some(&k))
                }));
                self.menu(Position::new(at.x, at.y + 1), items);
            }
        }
    }

    pub fn usage_key(&mut self, key: KeyEvent) {
        let Some(Overlay::Usage { state, .. }) = self.overlays.last_mut() else {
            return;
        };
        let range = RANGES.iter().position(|r| r.0 == state.days).unwrap_or(0);
        let view = VIEWS.iter().position(|v| v.0 == state.view).unwrap_or(0);
        let target = match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                state.scroll = state.scroll.saturating_sub(1);
                return;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                state.scroll += 1;
                return;
            }
            KeyCode::PageUp => {
                state.scroll = state.scroll.saturating_sub(15);
                return;
            }
            KeyCode::PageDown | KeyCode::Char(' ') => {
                state.scroll += 15;
                return;
            }
            KeyCode::Left => Target::Range(RANGES[range.saturating_sub(1)].0),
            KeyCode::Right => Target::Range(RANGES[(range + 1).min(RANGES.len() - 1)].0),
            KeyCode::Tab => Target::View(VIEWS[(view + 1) % VIEWS.len()].0),
            KeyCode::Char('r') => Target::Refresh,
            KeyCode::Char('q') => Target::Close,
            _ => return,
        };
        self.usage_target(target, Position::default());
    }

    pub fn usage_mouse(&mut self, at: Position, kind: MouseEventKind) {
        let Some(Overlay::Usage { state, rect }) = self.overlays.last_mut() else {
            return;
        };
        match kind {
            MouseEventKind::ScrollUp => state.scroll = state.scroll.saturating_sub(3),
            MouseEventKind::ScrollDown => state.scroll += 3,
            MouseEventKind::Down(MouseButton::Left) => {
                let hit = state.hits.iter().find(|h| h.0.contains(at)).cloned();
                if let Some((area, target)) = hit {
                    self.usage_target(target, Position::new(area.x, area.y));
                } else if !rect.contains(at) {
                    self.overlays.pop();
                }
            }
            _ => {}
        }
    }
}
