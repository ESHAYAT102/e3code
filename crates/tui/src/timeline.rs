//! Decides what the transcript shows, so a turn's work does not bury what the agent said.
//! As in the app: a finished turn folds its work into one row, and a running turn shows
//! only the latest thought and step of each burst of work.
use e3_core::{Item, ItemKind, ItemStatus};
use std::collections::HashSet;

#[derive(Debug, PartialEq, Eq)]
pub enum Row {
    /// The item at this index, drawn in full.
    Item(usize),
    /// A collapsed work item: one line, with how many more are folded behind it.
    Latest {
        index: usize,
        key: String,
        more: usize,
    },
    /// The row that opens and closes folded work.
    Fold {
        key: String,
        steps: usize,
        open: bool,
    },
}

fn is_work(item: &Item) -> bool {
    matches!(
        item.kind,
        ItemKind::Command { .. }
            | ItemKind::FileChange { .. }
            | ItemKind::Tool { .. }
            | ItemKind::Reasoning { .. }
    )
}

/// Whether the current turn already shows an animated running step.
pub fn step_running(items: &[Item]) -> bool {
    items
        .iter()
        .rev()
        .take_while(|i| !matches!(i.kind, ItemKind::User { .. }))
        .any(|i| {
            i.status == ItemStatus::Running
                && (is_work(i) || matches!(i.kind, ItemKind::Subagent(_)))
        })
}

pub fn rows(items: &[Item], skip: usize, busy: bool, expanded: &HashSet<String>) -> Vec<Row> {
    let mut out = Vec::new();
    let mut start = skip;
    while start < items.len() {
        let user = |i: &Item| matches!(i.kind, ItemKind::User { .. });
        if user(&items[start]) {
            out.push(Row::Item(start));
            start += 1;
            continue;
        }
        let end = items[start..]
            .iter()
            .position(user)
            .map_or(items.len(), |n| start + n);
        if busy && end == items.len() {
            running(items, start..end, expanded, &mut out);
        } else {
            finished(items, start..end, expanded, &mut out);
        }
        start = end;
    }
    out
}

fn finished(
    items: &[Item],
    turn: std::ops::Range<usize>,
    expanded: &HashSet<String>,
    out: &mut Vec<Row>,
) {
    let assistant = |i: &usize| matches!(items[*i].kind, ItemKind::Assistant { .. });
    let answer = turn
        .clone()
        .rev()
        .find(|i| items[*i].response.is_some())
        .or_else(|| turn.clone().rev().find(assistant));
    // Plans, errors and notices stay: the user has to see them.
    let folds = |i: usize| {
        Some(i) != answer
            && (is_work(&items[i])
                || matches!(items[i].kind, ItemKind::Todo { .. })
                || (assistant(&i) && items[i].response.is_none()))
    };
    let steps = turn.clone().filter(|i| folds(*i)).count();
    let mut header = false;
    let mut open = false;
    for index in turn.clone() {
        if !folds(index) {
            out.push(Row::Item(index));
            continue;
        }
        if !header {
            header = true;
            let key = format!("turn:{}", items[index].id);
            open = expanded.contains(&key);
            out.push(Row::Fold { key, steps, open });
        }
        if open {
            out.push(Row::Item(index));
        }
    }
}

fn running(
    items: &[Item],
    turn: std::ops::Range<usize>,
    expanded: &HashSet<String>,
    out: &mut Vec<Row>,
) {
    let mut start = turn.start;
    while start < turn.end {
        if !is_work(&items[start]) {
            out.push(Row::Item(start));
            start += 1;
            continue;
        }
        let end = (start..turn.end)
            .find(|i| !is_work(&items[*i]))
            .unwrap_or(turn.end);
        let key = format!("group:{}", items[start].id);
        let thought = |i: &usize| matches!(items[*i].kind, ItemKind::Reasoning { .. });
        let mut latest: Vec<usize> = [
            (start..end).rev().find(thought),
            (start..end).rev().find(|i| !thought(i)),
        ]
        .into_iter()
        .flatten()
        .collect();
        // A step still running stays in view even when a newer one has finished.
        latest.extend(
            (start..end)
                .filter(|i| items[*i].status == ItemStatus::Running && !latest.contains(i))
                .collect::<Vec<_>>(),
        );
        latest.sort_unstable();
        let more = end - start - latest.len();
        if expanded.contains(&key) {
            out.push(Row::Fold {
                key,
                steps: end - start,
                open: true,
            });
            out.extend((start..end).map(Row::Item));
        } else {
            let last = latest.len().saturating_sub(1);
            out.extend(
                latest
                    .into_iter()
                    .enumerate()
                    .map(|(n, index)| Row::Latest {
                        index,
                        key: key.clone(),
                        more: if n == last { more } else { 0 },
                    }),
            );
        }
        start = end;
    }
}

/// The program a shell command is about, skipping the setup in front of it.
pub fn program(command: &str) -> String {
    let words = command
        .split(['\n', ';', '&', '|'])
        .filter_map(|part| {
            part.split_whitespace()
                .find(|w| !w.contains('=') && !matches!(*w, "(" | "{" | "then" | "do"))
        })
        .collect::<Vec<_>>();
    let word = words
        .iter()
        .find(|w| !matches!(**w, "cd" | "export" | "set" | "source" | "."))
        .or_else(|| words.first())
        .copied()
        .unwrap_or("command");
    let word = word.trim_matches(['"', '\'', '(']);
    word.rsplit('/').next().unwrap_or(word).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_program_behind_shell_setup() {
        for (command, name) in [
            ("cd /a/b; python3 - <<'EOF'", "python3"),
            ("export PATH=$HOME/bin:$PATH && cargo build", "cargo"),
            ("S=/tmp/x\n/usr/bin/grep -n a b | head", "grep"),
            ("cd /tmp", "cd"),
        ] {
            assert_eq!(program(command), name, "{command}");
        }
    }
}
