//! Markdown to wrapped terminal lines. Code keeps its own colour and no background.
use crate::text::{sanitize, truncate, width, wrap_tagged};
use crate::theme::Theme;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

#[derive(Default)]
struct Out {
    lines: Vec<Line<'static>>,
    spans: Vec<(String, Style, Option<usize>)>,
    links: Vec<Link>,
    destinations: Vec<String>,
    active_link: Option<usize>,
    lists: Vec<Option<u64>>,
    quote: usize,
    marker: String,
}

impl Out {
    fn push(&mut self, text: String, style: Style) {
        self.spans.push((text, style, self.active_link));
    }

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
            spans.insert(0, (format!("{depth}{marker}"), theme.accent(), None));
        } else if !hang.is_empty() {
            spans.insert(0, (hang.clone(), Style::new(), None));
        }
        for line in wrap_tagged(
            spans
                .iter()
                .map(|(text, style, link)| (text.as_str(), *style, *link)),
            max.saturating_sub(width(&bar)),
            &hang,
        ) {
            let mut column = width(&bar);
            let mut rendered = Vec::new();
            if !bar.is_empty() {
                rendered.push(Span::styled(bar.clone(), theme.faint()));
            }
            for (text, style, link) in line {
                let cells = width(&text);
                if let Some(link) = link
                    && cells > 0
                {
                    self.links.push(Link {
                        line: self.lines.len(),
                        column,
                        width: cells,
                        destination: self.destinations[link].clone(),
                    });
                }
                column += cells;
                rendered.push(Span::styled(text, style));
            }
            self.lines.push(Line::from(rendered));
        }
    }

    fn gap(&mut self) {
        if self.lines.last().is_some_and(|l| l.width() > 0) {
            self.lines.push(Line::default());
        }
    }
}

/// A code block and the buttons on its top edge.
pub struct Code {
    /// The line of the rendered text the buttons are on.
    pub line: usize,
    pub text: String,
    /// Where each button starts and how wide it is.
    pub copy: (u16, u16),
    /// Only blocks that read as shell commands can be run.
    pub run: Option<(u16, u16)>,
    pub command: Option<String>,
}

const COPY: &str = " ⧉ Copy ";
const RUN: &str = " ▷ Run ";

/// The commands in a block of this language, if it is one a shell takes.
fn command(language: &str, text: &str) -> Option<String> {
    let language = language.split_whitespace().next().unwrap_or("");
    let text = text.trim_end();
    let run = match language {
        "" | "bash" | "sh" | "shell" | "zsh" | "fish" => text.to_string(),
        // A console session: only the lines behind a prompt were typed.
        "console" | "shellsession" => {
            let typed: Vec<&str> = text.lines().filter_map(|l| l.strip_prefix("$ ")).collect();
            typed.join("\n")
        }
        _ => return None,
    };
    (!run.trim().is_empty()).then_some(run)
}

pub struct Link {
    pub line: usize,
    pub column: usize,
    pub width: usize,
    pub destination: String,
}

pub struct Rendered {
    pub lines: Vec<Line<'static>>,
    pub code: Vec<Code>,
    pub links: Vec<Link>,
}

pub fn render(source: &str, max: usize, theme: &Theme) -> Rendered {
    let mut blocks = Vec::new();
    let mut open: Option<(usize, String)> = None;
    let source = sanitize(source);
    let mut out = Out::default();
    let mut style = vec![theme.text()];
    let mut code: Option<String> = None;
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
                    out.active_link = Some(out.destinations.len());
                    out.destinations.push(dest_url.to_string());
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
                    open = Some((out.lines.len(), language.clone()));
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
                    out.active_link = None;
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
                    let text = code.take().unwrap_or_default();
                    if let Some((line, language)) = open.take() {
                        let run = command(&language, &text);
                        let name = truncate(&language, max.saturating_sub(24));
                        let head = if name.is_empty() {
                            "╭─".to_string()
                        } else {
                            format!("╭─ {name}")
                        };
                        let at = width(&head) as u16 + 2;
                        let copy = (at, width(COPY) as u16);
                        let run_at = run.as_ref().map(|_| (at + copy.1 + 1, width(RUN) as u16));
                        let mut spans = vec![
                            Span::styled(head, theme.faint()),
                            Span::raw("  "),
                            Span::styled(COPY, theme.muted()),
                        ];
                        if run_at.is_some() {
                            spans.push(Span::raw(" "));
                            spans.push(Span::styled(RUN, theme.accent()));
                        }
                        out.lines[line] = Line::from(spans);
                        blocks.push(Code {
                            line,
                            text: text.trim_end_matches('\n').to_string(),
                            copy,
                            run: run_at,
                            command: run,
                        });
                    }
                    for line in text.lines() {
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
                TagEnd::TableCell => out.push(" │ ".into(), theme.faint()),
                _ => {}
            },
            Event::Text(text) => match code.as_mut() {
                Some(buffer) => buffer.push_str(&text),
                None => out.push(text.to_string(), current),
            },
            Event::Code(text) => {
                let style = if out.active_link.is_some() {
                    current
                } else {
                    theme.color(theme.yellow)
                };
                out.push(text.to_string(), style);
            }
            Event::SoftBreak => out.push(" ".into(), current),
            Event::HardBreak => out.push("\n".into(), current),
            Event::TaskListMarker(done) => {
                out.push(if done { "☑ " } else { "☐ " }.into(), theme.accent())
            }
            Event::Rule => out
                .lines
                .push(Line::styled("─".repeat(max.min(40)), theme.faint())),
            Event::Html(text) | Event::InlineHtml(text) => {
                out.push(text.to_string(), theme.muted())
            }
            _ => {}
        }
    }
    out.flush(max, theme);
    while out.lines.last().is_some_and(|l| l.width() == 0) {
        out.lines.pop();
    }
    Rendered {
        lines: out.lines,
        code: blocks,
        links: out.links,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapped_link_tracks_display_cells_and_keeps_its_destination() {
        let theme = crate::theme::load_all(std::path::Path::new("/nonexistent")).remove(0);
        let output = render("> [界界界界界界界](../README.md)", 10, &theme);
        let ranges: Vec<_> = output
            .links
            .iter()
            .map(|link| {
                (
                    link.line,
                    link.column,
                    link.width,
                    link.destination.as_str(),
                )
            })
            .collect();
        assert_eq!(
            ranges,
            [(0, 2, 8, "../README.md"), (1, 2, 6, "../README.md")]
        );
    }

    #[test]
    fn renders_lists_code_and_quotes() {
        let theme = crate::theme::load_all(std::path::Path::new("/nonexistent")).remove(0);
        let text: Vec<String> = render("# T\n\n- a\n- b\n\n```rs\nx\n```\n> q", 40, &theme)
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect();
        for expected in ["T", "• a", "• b", "╭─ rs   ⧉ Copy", "│ x", "▎ q"] {
            assert!(
                text.iter().any(|l| l.trim_end() == expected),
                "{expected}: {text:?}"
            );
        }
    }
}
