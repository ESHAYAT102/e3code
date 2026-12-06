//! Markdown to wrapped terminal lines. Code keeps its own colour and no background.
use crate::text::{sanitize, truncate, width, wrap_tagged};
use crate::theme::Theme;
use pulldown_cmark::{
    Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd, TextMergeStream,
};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

type StyledText = (String, Style, Option<usize>);
type Cell = Vec<StyledText>;

#[derive(Default)]
struct Out {
    lines: Vec<Line<'static>>,
    spans: Cell,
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

    fn push_prose(&mut self, text: &str, style: Style, theme: &Theme) {
        if self.active_link.is_some() || !text.contains("://") {
            self.push(text.into(), style);
            return;
        }
        let mut finder = linkify::LinkFinder::new();
        finder.kinds(&[linkify::LinkKind::Url]);
        for span in finder.spans(text) {
            let value = span.as_str();
            if span.kind().is_some() && web_url(value).is_some() {
                let index = self.destinations.len();
                self.destinations.push(value.into());
                let style = style.patch(theme.color(theme.blue).add_modifier(Modifier::UNDERLINED));
                self.spans.push((value.into(), style, Some(index)));
            } else {
                self.push(value.into(), style);
            }
        }
    }

    fn flush(&mut self, max: usize, theme: &Theme) {
        self.flush_with_indent(max, theme, "");
    }

    fn flush_with_indent(&mut self, max: usize, theme: &Theme, indent: &str) {
        if self.spans.is_empty() && self.marker.is_empty() {
            return;
        }
        let bar = "▎ ".repeat(self.quote);
        let depth = "  ".repeat(self.lists.len().saturating_sub(1));
        let marker = std::mem::take(&mut self.marker);
        let hang = if self.lists.is_empty() {
            indent.to_owned()
        } else {
            " ".repeat(depth.len() + width(&marker).max(2))
        };
        let mut spans = std::mem::take(&mut self.spans);
        if !marker.is_empty() {
            spans.insert(0, (format!("{depth}{marker}"), theme.accent(), None));
        } else if !self.lists.is_empty() {
            spans.insert(0, (hang.clone(), Style::new(), None));
        }
        for line in wrap_tagged(
            spans
                .iter()
                .map(|(text, style, link)| (text.as_str(), *style, *link)),
            max.saturating_sub(width(&bar)),
            &hang,
        ) {
            let prefix = (!bar.is_empty()).then(|| (bar.clone(), theme.faint(), None));
            self.push_line(prefix.into_iter().chain(line));
        }
    }

    fn push_line(&mut self, spans: impl IntoIterator<Item = StyledText>) {
        let mut column = 0;
        let mut rendered = Vec::new();
        for (text, style, link) in spans {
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

    fn gap(&mut self) {
        if self.lines.last().is_some_and(|l| l.width() > 0) {
            self.lines.push(Line::default());
        }
    }
}

struct Table {
    alignments: Vec<Alignment>,
    rows: Vec<Vec<Cell>>,
    row: Vec<Cell>,
    prefix: String,
}

impl Table {
    fn draw(self, out: &mut Out, max: usize, theme: &Theme) {
        let columns = self.alignments.len();
        if columns == 0 || self.rows.is_empty() {
            return;
        }
        let available = max.saturating_sub(width(&self.prefix));
        let borders = 3 * columns + 1;
        // The text wrapper needs at least four columns. On narrow screens,
        // stack each record under its field names to keep all cells readable.
        if available < borders + 4 * columns {
            self.draw_stacked(out, available, theme);
            return;
        }

        let natural: Vec<_> = (0..columns)
            .map(|column| {
                self.rows
                    .iter()
                    .filter_map(|row| row.get(column))
                    .map(|cell| cell.iter().map(|(text, _, _)| width(text)).sum::<usize>())
                    .max()
                    .unwrap_or_default()
            })
            .collect();
        let mut widths = vec![4; columns];
        let mut extra = available - borders - 4 * columns;
        while extra > 0 {
            let mut grew = false;
            for (size, wanted) in widths.iter_mut().zip(&natural) {
                if *size < *wanted {
                    *size += 1;
                    extra -= 1;
                    grew = true;
                    if extra == 0 {
                        break;
                    }
                }
            }
            if !grew {
                break;
            }
        }

        let border = theme.faint();
        let rule = |out: &mut Out, left: &str, joint: &str, right: &str| {
            let middle = widths
                .iter()
                .map(|size| "─".repeat(size + 2))
                .collect::<Vec<_>>()
                .join(joint);
            out.push_line([
                (self.prefix.clone(), border, None),
                (format!("{left}{middle}{right}"), border, None),
            ]);
        };
        rule(out, "┌", "┬", "┐");
        for (index, row) in self.rows.iter().enumerate() {
            if index > 0 {
                rule(out, "├", "┼", "┤");
            }
            let mut cells: Vec<_> = widths
                .iter()
                .enumerate()
                .map(|(column, &size)| {
                    wrap_tagged(
                        row.get(column)
                            .into_iter()
                            .flatten()
                            .map(|(text, style, link)| {
                                let style = if index == 0 {
                                    style.add_modifier(Modifier::BOLD)
                                } else {
                                    *style
                                };
                                (text.as_str(), style, *link)
                            }),
                        size,
                        "",
                    )
                    .into_iter()
                })
                .collect();
            let height = cells.iter().map(ExactSizeIterator::len).max().unwrap_or(0);
            for _ in 0..height {
                let mut line = vec![
                    (self.prefix.clone(), border, None),
                    ("│".into(), border, None),
                ];
                for ((cell, &size), alignment) in
                    cells.iter_mut().zip(&widths).zip(&self.alignments)
                {
                    let text = cell.next().unwrap_or_default();
                    let used: usize = text.iter().map(|(text, _, _)| width(text)).sum();
                    let space = size.saturating_sub(used);
                    let left = match alignment {
                        Alignment::Right => space,
                        Alignment::Center => space / 2,
                        _ => 0,
                    };
                    line.push((" ".repeat(left + 1), border, None));
                    line.extend(text);
                    line.push((format!("{}│", " ".repeat(space - left + 1)), border, None));
                }
                out.push_line(line);
            }
        }
        rule(out, "└", "┴", "┘");
    }

    fn draw_stacked(self, out: &mut Out, max: usize, theme: &Theme) {
        let mut rows = self.rows.into_iter();
        let Some(headers) = rows.next() else { return };
        let draw = |out: &mut Out, cell: &Cell| {
            for line in wrap_tagged(
                cell.iter()
                    .map(|(text, style, link)| (text.as_str(), *style, *link)),
                max,
                "",
            ) {
                out.push_line(
                    std::iter::once((self.prefix.clone(), theme.faint(), None)).chain(line),
                );
            }
        };
        if rows.len() == 0 {
            for header in &headers {
                draw(out, header);
            }
        }
        for (index, row) in rows.enumerate() {
            if index > 0 {
                out.gap();
            }
            for (header, cell) in headers.iter().zip(row) {
                let mut field = header.clone();
                if !field.is_empty() {
                    field.push((": ".into(), theme.faint(), None));
                }
                field.extend(cell);
                draw(out, &field);
            }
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

pub fn web_url(destination: &str) -> Option<url::Url> {
    let url = url::Url::parse(destination).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.has_host()).then_some(url)
}

/// Adds web links to plain chat text while preserving its inline styles.
pub fn render_prose(
    spans: &[(String, Style, bool)],
    max: usize,
    indent: &str,
    theme: &Theme,
) -> (Vec<Line<'static>>, Vec<Link>) {
    let mut out = Out::default();
    for (text, style, prose) in spans {
        if *prose {
            out.push_prose(text, *style, theme);
        } else {
            out.push(text.clone(), *style);
        }
    }
    out.flush_with_indent(max, theme, indent);
    (out.lines, out.links)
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
    let mut table: Option<Table> = None;
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for event in TextMergeStream::new(Parser::new_ext(&source, options)) {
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
                Tag::Table(alignments) => {
                    out.flush(max, theme);
                    out.gap();
                    table = Some(Table {
                        alignments,
                        rows: Vec::new(),
                        row: Vec::new(),
                        prefix: format!(
                            "{}{}",
                            "▎ ".repeat(out.quote),
                            "  ".repeat(out.lists.len())
                        ),
                    });
                }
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
                TagEnd::Item => out.flush(max, theme),
                TagEnd::TableHead | TagEnd::TableRow => {
                    if let Some(table) = &mut table {
                        table.rows.push(std::mem::take(&mut table.row));
                    }
                }
                TagEnd::Table => {
                    if let Some(table) = table.take() {
                        table.draw(&mut out, max, theme);
                        out.gap();
                    }
                }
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
                TagEnd::TableCell => {
                    if let Some(table) = &mut table {
                        table.row.push(std::mem::take(&mut out.spans));
                    }
                }
                _ => {}
            },
            Event::Text(text) => match code.as_mut() {
                Some(buffer) => buffer.push_str(&text),
                None => out.push_prose(&text, current, theme),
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
    fn tables_wrap_cells_and_keep_link_coordinates() {
        let theme = crate::theme::load_all(std::path::Path::new("/nonexistent")).remove(0);
        let source = "| Provider | Cost | Notes |\n| --- | ---: | --- |\n| ZendSMS | ৳9 | Long text that wraps before [Pricing](https://example.org). |";
        let output = render(source, 36, &theme);
        let rows: Vec<_> = output.lines.iter().map(Line::to_string).collect();
        assert!(rows[0].starts_with('┌') && rows.last().unwrap().starts_with('└'));
        let boundaries = |line: &str| {
            line.char_indices()
                .filter(|(_, ch)| *ch == '│')
                .map(|(byte, _)| width(&line[..byte]))
                .collect::<Vec<_>>()
        };
        let header = boundaries(&rows[1]);
        assert_eq!(header.len(), 4);
        assert!(
            rows.iter()
                .filter(|line| line.starts_with('│'))
                .all(|line| boundaries(line) == header)
        );
        assert!(rows.iter().all(|line| width(line) <= 36));
        assert!(rows.iter().any(|line| line.contains("│   ৳9 │")));
        let link = &output.links[0];
        assert_eq!(link.destination, "https://example.org");
        assert!(link.column > header[2] && link.column + link.width < header[3]);
        assert!(rows[link.line].contains("Pricing"));
        let narrow = render(source, 18, &theme);
        assert!(
            narrow
                .lines
                .iter()
                .any(|line| line.to_string().contains("Provider: ZendSMS"))
        );
        assert!(narrow.lines.iter().all(|line| line.width() <= 18));
        assert_eq!(narrow.links[0].destination, "https://example.org");
    }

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
