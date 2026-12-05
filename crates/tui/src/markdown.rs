//! Markdown to wrapped terminal lines. Code keeps its own colour and no background.
use crate::text::{sanitize, truncate, width, wrap};
use crate::theme::Theme;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

#[derive(Default)]
struct Out {
    lines: Vec<Line<'static>>,
    spans: Vec<(String, Style)>,
    lists: Vec<Option<u64>>,
    quote: usize,
    marker: String,
}

impl Out {
    fn flush(&mut self, max: usize, theme: &Theme) {
        if self.spans.is_empty() && self.marker.is_empty() {
            return;
        }
        let bar = "▎ ".repeat(self.quote);
        let depth = "  ".repeat(self.lists.len().saturating_sub(1));
        let marker = std::mem::take(&mut self.marker);
        let hang = if self.lists.is_empty() {
            String::new()
        } else {
            " ".repeat(depth.len() + width(&marker).max(2))
        };
        let mut spans = std::mem::take(&mut self.spans);
        if !marker.is_empty() {
            spans.insert(0, (format!("{depth}{marker}"), theme.accent()));
        } else if !hang.is_empty() {
            spans.insert(0, (hang.clone(), Style::new()));
        }
        for mut line in wrap(&spans, max.saturating_sub(width(&bar)), &hang) {
            if !bar.is_empty() {
                line.spans
                    .insert(0, Span::styled(bar.clone(), theme.faint()));
            }
            self.lines.push(line);
        }
    }

    fn gap(&mut self) {
        if self.lines.last().is_some_and(|l| l.width() > 0) {
            self.lines.push(Line::default());
        }
    }
}

pub fn render(source: &str, max: usize, theme: &Theme) -> Vec<Line<'static>> {
    let source = sanitize(source);
    let mut out = Out::default();
    let mut style = vec![theme.text()];
    let mut code: Option<String> = None;
    let mut link: Option<String> = None;
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for event in Parser::new_ext(&source, options) {
        let current = *style.last().expect("base style");
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { .. } => {
                    out.gap();
                    style.push(theme.accent().add_modifier(Modifier::BOLD));
                }
                Tag::Strong => style.push(current.add_modifier(Modifier::BOLD)),
                Tag::Emphasis => style.push(current.add_modifier(Modifier::ITALIC)),
                Tag::Strikethrough => style.push(current.add_modifier(Modifier::CROSSED_OUT)),
                Tag::Link { dest_url, .. } => {
                    link = Some(dest_url.to_string());
                    style.push(theme.color(theme.blue).add_modifier(Modifier::UNDERLINED));
                }
                Tag::BlockQuote(_) => {
                    out.flush(max, theme);
                    out.quote += 1;
                }
                Tag::List(start) => {
                    out.flush(max, theme);
                    out.lists.push(start);
                }
                Tag::Item => {
                    out.flush(max, theme);
                    out.marker = match out.lists.last_mut() {
                        Some(Some(n)) => {
                            *n += 1;
                            format!("{}. ", *n - 1)
                        }
                        _ => "• ".into(),
                    };
                }
                Tag::CodeBlock(kind) => {
                    out.flush(max, theme);
                    out.gap();
                    let language = match kind {
                        CodeBlockKind::Fenced(name) => name.to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    out.lines
                        .push(Line::styled(format!("╭─ {language}"), theme.faint()));
                    code = Some(String::new());
                }
                Tag::Table(_) | Tag::TableHead | Tag::TableRow => out.flush(max, theme),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => {
                    out.flush(max, theme);
                    if out.lists.is_empty() {
                        out.gap();
                    }
                }
                TagEnd::Heading(_) => {
                    out.flush(max, theme);
                    style.pop();
                }
                TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough => {
                    style.pop();
                }
                TagEnd::Link => {
                    style.pop();
                    if let Some(url) = link.take()
                        && url.starts_with("http")
                        && out.spans.last().is_some_and(|(t, _)| *t != url)
                    {
                        out.spans.push((format!(" ({url})"), theme.faint()));
                    }
                }
                TagEnd::BlockQuote(_) => {
                    out.flush(max, theme);
                    out.quote = out.quote.saturating_sub(1);
                }
                TagEnd::List(_) => {
                    out.flush(max, theme);
                    out.lists.pop();
                    if out.lists.is_empty() {
                        out.gap();
                    }
                }
                TagEnd::Item | TagEnd::TableHead | TagEnd::TableRow => out.flush(max, theme),
                TagEnd::CodeBlock => {
                    for line in code.take().unwrap_or_default().lines() {
                        out.lines.push(Line::from(vec![
                            Span::styled("│ ", theme.faint()),
                            Span::styled(
                                truncate(line, max.saturating_sub(2)),
                                theme.color(theme.yellow),
                            ),
                        ]));
                    }
                    out.lines.push(Line::styled("╰─", theme.faint()));
                    out.gap();
                }
                TagEnd::TableCell => out.spans.push((" │ ".into(), theme.faint())),
                _ => {}
            },
            Event::Text(text) => match code.as_mut() {
                Some(buffer) => buffer.push_str(&text),
                None => out.spans.push((text.to_string(), current)),
            },
            Event::Code(text) => out
                .spans
                .push((text.to_string(), theme.color(theme.yellow))),
            Event::SoftBreak => out.spans.push((" ".into(), current)),
            Event::HardBreak => out.spans.push(("\n".into(), current)),
            Event::TaskListMarker(done) => out
                .spans
                .push((if done { "☑ " } else { "☐ " }.into(), theme.accent())),
            Event::Rule => out
                .lines
                .push(Line::styled("─".repeat(max.min(40)), theme.faint())),
            Event::Html(text) | Event::InlineHtml(text) => {
                out.spans.push((text.to_string(), theme.muted()))
            }
            _ => {}
        }
    }
    out.flush(max, theme);
    while out.lines.last().is_some_and(|l| l.width() == 0) {
        out.lines.pop();
    }
    out.lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_lists_code_and_quotes() {
        let theme = crate::theme::load_all(std::path::Path::new("/nonexistent")).remove(0);
        let text: Vec<String> = render("# T\n\n- a\n- b\n\n```rs\nx\n```\n> q", 40, &theme)
            .iter()
            .map(|l| l.to_string())
            .collect();
        for expected in ["T", "• a", "• b", "╭─ rs", "│ x", "▎ q"] {
            assert!(
                text.iter().any(|l| l.trim_end() == expected),
                "{expected}: {text:?}"
            );
        }
    }
}
