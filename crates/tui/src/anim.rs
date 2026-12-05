//! Motion for work in progress, so a quiet agent does not look like a frozen program.
use crate::theme::Theme;
use ratatui::text::Span;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// How often the screen is redrawn while something is moving.
pub const FRAME: Duration = Duration::from_millis(100);

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn frame() -> usize {
    static START: OnceLock<Instant> = OnceLock::new();
    (START.get_or_init(Instant::now).elapsed().as_millis() / FRAME.as_millis()) as usize
}

pub fn spinner(theme: &Theme) -> Span<'static> {
    let glyph = SPINNER[frame() % SPINNER.len()];
    Span::styled(format!("{glyph} "), theme.color(theme.blue))
}

/// A slow grey pulse: nothing to do here but wait for someone else.
pub fn waiting(theme: &Theme) -> Span<'static> {
    const PULSE: [&str; 4] = ["·", "∙", "●", "∙"];
    let glyph = PULSE[(frame() / 4) % PULSE.len()];
    Span::styled(format!("{glyph} "), theme.faint())
}

/// Muted text with a brighter band sweeping across it.
pub fn shimmer(text: &str, theme: &Theme) -> Vec<Span<'static>> {
    const BAND: usize = 5;
    // The pause between sweeps is the part of the cycle past the end of the text.
    let head = (frame() * 2) % (text.chars().count() + 3 * BAND);
    let (mut before, mut lit, mut after) = (String::new(), String::new(), String::new());
    for (i, c) in text.chars().enumerate() {
        if i + BAND <= head {
            before.push(c);
        } else if i <= head {
            lit.push(c);
        } else {
            after.push(c);
        }
    }
    vec![
        Span::styled(before, theme.muted()),
        Span::styled(lit, theme.bold()),
        Span::styled(after, theme.muted()),
    ]
}
