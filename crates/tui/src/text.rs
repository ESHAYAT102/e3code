//! Server text handling: sanitising, truncation, wrapping and small formatting helpers.
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Removes control characters so server text cannot drive the terminal. Tabs become spaces.
pub fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub fn width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// One sanitised line of at most `max` columns.
pub fn one_line(text: &str, max: usize) -> String {
    let flat = sanitize(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    truncate(&flat, max)
}

pub fn truncate(text: &str, max: usize) -> String {
    if width(text) <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        used += w;
        out.push(c);
    }
    if max > 0 {
        out.push('…');
    }
    out
}

/// Word wraps styled spans. `indent` prefixes continuation lines.
/// Byte ranges of `backticked` text, ticks included. A pair never spans lines.
pub fn code_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut open = None;
    for (i, c) in text.char_indices() {
        match (c, open) {
            ('`', None) => open = Some(i),
            // Empty pairs are the start of a fence, not code.
            ('`', Some(start)) if i > start + 1 => {
                out.push(start..i + 1);
                open = None;
            }
            ('`', Some(_)) => open = Some(i),
            ('\n', _) => open = None,
            _ => {}
        }
    }
    out
}

pub fn wrap(spans: &[(String, Style)], max: usize, indent: &str) -> Vec<Line<'static>> {
    wrap_tagged(
        spans
            .iter()
            .map(|(text, style)| (text.as_str(), *style, ())),
        max,
        indent,
    )
    .into_iter()
    .map(|spans| {
        Line::from(
            spans
                .into_iter()
                .map(|(text, style, ())| Span::styled(text, style))
                .collect::<Vec<_>>(),
        )
    })
    .collect()
}

pub fn wrap_tagged<'a, T: Copy + Default + PartialEq>(
    spans: impl IntoIterator<Item = (&'a str, Style, T)>,
    max: usize,
    indent: &str,
) -> Vec<Vec<(String, Style, T)>> {
    let max = max.max(width(indent) + 4);
    let mut lines: Vec<Vec<(String, Style, T)>> = vec![Vec::new()];
    let mut used = 0;
    let push = |lines: &mut Vec<Vec<(String, Style, T)>>, text: &str, style: Style, tag: T| {
        let line = lines.last_mut().expect("at least one line");
        match line.last_mut() {
            Some((last, s, t)) if *s == style && *t == tag => last.push_str(text),
            _ => line.push((text.to_string(), style, tag)),
        }
    };
    for (text, style, tag) in spans {
        for (index, part) in text.split('\n').enumerate() {
            if index > 0 {
                lines.push(Vec::new());
                used = 0;
            }
            for word in part.split_inclusive(' ') {
                let w = width(word.trim_end());
                if used + w > max && used > width(indent) {
                    lines.push(vec![(indent.to_string(), Style::new(), T::default())]);
                    used = width(indent);
                }
                // A word wider than the line is split by columns.
                for c in word.chars() {
                    let w = c.width().unwrap_or(0);
                    if used + w > max {
                        if c == ' ' {
                            continue;
                        }
                        lines.push(vec![(indent.to_string(), Style::new(), T::default())]);
                        used = width(indent);
                    }
                    push(&mut lines, c.encode_utf8(&mut [0; 4]), style, tag);
                    used += w;
                }
            }
        }
    }
    lines
}

pub fn relative_time(then: i64, now: i64) -> String {
    let seconds = ((now - then) / 1000).max(0);
    match seconds {
        0..60 => "now".into(),
        60..3600 => format!("{}m", seconds / 60),
        3600..86400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86400),
    }
}

/// "2:34 PM" local time, with the date when it is not today.
pub fn clock_time(then: i64) -> String {
    let Some(then) = chrono::DateTime::from_timestamp_millis(then) else {
        return String::new();
    };
    let then = then.with_timezone(&chrono::Local);
    let format = if then.date_naive() == chrono::Local::now().date_naive() {
        "%-I:%M %p"
    } else {
        "%b %-d, %-I:%M %p"
    };
    then.format(format).to_string()
}

pub fn tokens(count: u64) -> String {
    match count {
        0..1000 => count.to_string(),
        1000..1_000_000 => format!("{}k", count / 1000),
        _ => format!("{:.1}M", count as f64 / 1_000_000.0),
    }
}

/// OSC 52 puts text on the clipboard of whichever machine runs the terminal.
#[cfg(any(unix, test))]
pub fn osc52(text: &str) -> String {
    format!("\u{1b}]52;c;{}\u{7}", base64(text))
}

pub fn base64(text: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::new();
    for chunk in text.as_bytes().chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                encoded.push(TABLE[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                encoded.push('=');
            }
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_paired_backticks_only() {
        let found = code_ranges("a `b` c `d\ne ``");
        assert_eq!((found.len(), found[0].clone()), (1, 2..5));
    }

    #[test]
    fn sanitizes_wraps_and_encodes() {
        assert_eq!(sanitize("a\u{1b}[31mb\u{1b}]0;t\u{7}c\r\n"), "abc\n");
        assert_eq!(truncate("abcdef", 4), "abc…");
        let lines = wrap(&[("hello wide world".into(), Style::new())], 8, "");
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        assert_eq!(text, ["hello ", "wide ", "world"]);
        assert_eq!(osc52("hi"), "\u{1b}]52;c;aGk=\u{7}");
    }
}
