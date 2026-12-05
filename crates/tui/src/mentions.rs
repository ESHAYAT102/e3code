//! `@file` mentions and `$skill` calls. The composer shows a file as `@path`, while the
//! message carries the Markdown link the app writes, `[name](path)`.

use std::ops::Range;

fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The same escaping as the app's `serializeComposerFileLink`.
pub fn link(path: &str) -> String {
    let mut label = String::new();
    for c in basename(path).chars() {
        match c {
            '[' => label.push_str("&#91;"),
            ']' => label.push_str("&#93;"),
            '\\' | '*' | '_' | '~' | '&' | '`' | '<' => label.extend(['\\', c]),
            c => label.push(c),
        }
    }
    let mut destination = String::new();
    for c in path.chars() {
        let keep = c.is_ascii_alphanumeric() || "-._~/!$'*+,;=:@".contains(c);
        if keep {
            destination.push(c);
        } else {
            for byte in c.to_string().bytes() {
                destination.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    // A colon would make the first segment read as a URL scheme.
    let dot = if path.split('/').next().is_some_and(|s| s.contains(':')) {
        "./"
    } else {
        ""
    };
    format!("[{label}]({dot}{destination})")
}

fn decode(destination: &str) -> Option<String> {
    let mut bytes = Vec::new();
    let mut rest = destination.bytes();
    while let Some(b) = rest.next() {
        if b == b'%' {
            let hex = [rest.next()?, rest.next()?];
            bytes.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            bytes.push(b);
        }
    }
    String::from_utf8(bytes).ok()
}

/// Whether `range` stands alone, with space or an end of the text on both sides.
fn alone(text: &str, range: &Range<usize>) -> bool {
    let space = |c: Option<char>| c.is_none_or(char::is_whitespace);
    space(text[..range.start].chars().next_back()) && space(text[range.end..].chars().next())
}

/// Turns file links back into `@path`, returning the text and its mentions.
pub fn collapse(text: &str) -> (String, Vec<String>) {
    let (mut out, mut mentions, mut done) = (String::new(), Vec::new(), 0);
    for (start, _) in text.match_indices('[') {
        if start < done {
            continue;
        }
        let Some((label, tail)) = text[start + 1..].split_once("](") else {
            break;
        };
        let Some((destination, _)) = tail.split_once(')') else {
            break;
        };
        let end = start + 1 + label.len() + 2 + destination.len() + 1;
        let path = destination.strip_prefix("./").unwrap_or(destination);
        // Only what `link` itself would write, so ordinary links stay as they are.
        let Some(path) = decode(path).filter(|p| link(p) == text[start..end]) else {
            continue;
        };
        if !alone(text, &(start..end)) {
            continue;
        }
        let mention = format!("@{path}");
        out.push_str(&text[done..start]);
        out.push_str(&mention);
        mentions.push(mention);
        done = end;
    }
    out.push_str(&text[done..]);
    (out, mentions)
}

/// Writes the composer's `mentions` as links.
pub fn expand(text: &str, mentions: &[String]) -> String {
    let mut found: Vec<Range<usize>> = mentions
        .iter()
        .filter(|m| m.starts_with('@'))
        .flat_map(|m| text.match_indices(m.as_str()))
        .map(|(at, m)| at..at + m.len())
        .filter(|range| alone(text, range))
        .collect();
    found.sort_by_key(|r| r.start);
    found.dedup();
    let mut out = text.to_string();
    for range in found.into_iter().rev() {
        let path = &text[range.start + 1..range.end];
        out.replace_range(range, &link(path));
    }
    out
}

/// Where `$skill` calls are. Amounts such as `$5` are not.
pub fn skill_ranges(text: &str) -> Vec<Range<usize>> {
    text.split_inclusive(char::is_whitespace)
        .scan(0, |at, piece| {
            let start = *at;
            *at += piece.len();
            Some((start, piece.trim_end()))
        })
        .filter(|(_, word)| {
            word.strip_prefix('$').is_some_and(|name| {
                let amount = name
                    .trim_end_matches(['k', 'K', 'm', 'M', 'b', 'B', 't', 'T'])
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '_');
                !amount
                    && name.starts_with(|c: char| c.is_ascii_alphanumeric())
                    && name.contains(|c: char| c.is_ascii_alphabetic())
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || ":_-".contains(c))
            })
        })
        .map(|(start, word)| start..start + word.len())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_travel_as_links_and_read_as_mentions() {
        let typed = "read @src/my file_a.rs and @src/m";
        let mentions = vec!["@src/my file_a.rs".to_string(), "@src/m".to_string()];
        let sent = expand(typed, &mentions);
        assert_eq!(
            sent,
            "read [my file\\_a.rs](src/my%20file_a.rs) and [m](src/m)"
        );
        assert_eq!(collapse(&sent), (typed.to_string(), mentions));
        let web = "see [docs](https://example.com) now";
        assert_eq!(collapse(web).0, web);
    }

    #[test]
    fn amounts_are_not_skills() {
        let text = "$review costs $5 or $10k";
        assert_eq!(skill_ranges(text), vec![0..7]);
    }
}
