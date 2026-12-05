//! Reports e3code to Herdr: with OSC 7501 for terminals run by `herdr-core`, and through
//! the `herdr` command when it runs in a pane of the older terminal manager. The agents themselves live
//! in the T3 Code server, so Herdr cannot detect them. One pane holds one entry, which
//! therefore sums up every thread: blocked beats working beats idle.
use crate::app::App;
use crate::text::{base64, one_line};
use e3_core::{ThreadStatus, ThreadSummary};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

const NAME: &str = "e3code";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// `idle`, `working`, `blocked` or `unknown`, as Herdr names them.
    pub state: &'static str,
    /// The thread that matters most, and how many others share its state.
    pub title: String,
}

pub fn summarize<'a>(
    threads: impl Iterator<Item = &'a ThreadSummary>,
    open: Option<&ThreadSummary>,
) -> Report {
    let (mut blocked, mut working) = (Vec::new(), Vec::new());
    for thread in threads {
        match thread.status {
            ThreadStatus::NeedsApproval | ThreadStatus::NeedsInput => blocked.push(thread),
            ThreadStatus::Working | ThreadStatus::Queued => working.push(thread),
            ThreadStatus::Idle | ThreadStatus::Failed => {}
        }
    }
    let (state, group) = if !blocked.is_empty() {
        ("blocked", blocked)
    } else if !working.is_empty() {
        ("working", working)
    } else {
        ("idle", Vec::new())
    };
    // Name the thread on screen if it is one of them, else the most recently active.
    let named = open
        .filter(|o| group.iter().any(|t| t.id == o.id))
        .or_else(|| group.iter().copied().max_by_key(|t| t.activity_at))
        .or(open);
    let mut title = named.map_or_else(String::new, |t| one_line(&t.title, 60));
    if group.len() > 1 {
        title.push_str(&format!(" +{}", group.len() - 1));
    }
    Report { state, title }
}

pub fn report(app: &App) -> Report {
    let sidebar = &app.sidebar;
    let threads = [
        &sidebar.pinned,
        &sidebar.active,
        &sidebar.snoozed,
        &sidebar.settled,
    ];
    let mut report = summarize(threads.into_iter().flatten(), app.current());
    if !app.connected {
        report.state = "unknown";
    }
    report
}

/// The Program Status Protocol (OSC 7501). Terminals that don't know it ignore it.
pub fn status(report: &Report) -> String {
    let state = match report.state {
        "unknown" => return CLEAR.into(),
        state => state,
    };
    let mut pairs = format!("state={state}:app={NAME}");
    if !report.title.is_empty() {
        // The protocol caps a message at 2048 bytes; titles are cut far shorter.
        pairs.push_str(&format!(":msg={}", base64(&report.title)));
    }
    format!("\u{1b}]7501;{pairs}\u{1b}\\")
}

pub const CLEAR: &str = "\u{1b}]7501;state=clear\u{1b}\\";

pub struct Herdr {
    reports: Sender<Report>,
    worker: JoinHandle<()>,
    last: Option<Report>,
}

impl Herdr {
    /// `None` outside Herdr.
    pub fn detect() -> Option<Self> {
        if std::env::var("HERDR_ENV").ok()? != "1" {
            return None;
        }
        let pane = std::env::var("HERDR_PANE_ID").ok()?;
        let (reports, queue) = channel::<Report>();
        // One thread keeps the reports in order without ever stalling the screen.
        let worker = std::thread::spawn(move || {
            // Herdr drops reports older than the last one, even from an earlier run.
            let mut seq = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64);
            let mut send = |action: &str, args: &[String]| {
                seq += 1;
                let _ = Command::new("herdr")
                    .args(["pane", action, &pane, "--source", NAME])
                    .args(["--seq", &seq.to_string()])
                    .args(args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            };
            // Some of these commands reject `--flag=value`, so values go separately.
            let flag = |name: &str, value: &str| [name.to_string(), value.to_string()];
            let agent = flag("--agent", NAME);
            for report in queue {
                let args = [
                    agent.clone(),
                    flag("--state", report.state),
                    flag("--message", &report.title),
                ];
                send("report-agent", &args.concat());
                if report.title.is_empty() {
                    send("report-metadata", &["--clear-title".to_string()]);
                } else {
                    send("report-metadata", &flag("--title", &report.title));
                }
            }
            send("report-metadata", &["--clear-title".to_string()]);
            send("release-agent", &agent);
        });
        Some(Self {
            reports,
            worker,
            last: None,
        })
    }

    pub fn update(&mut self, app: &App) {
        let next = report(app);
        if self.last.as_ref() != Some(&next) {
            let _ = self.reports.send(next.clone());
            self.last = Some(next);
        }
    }

    /// Removes the entry, waiting for Herdr to hear about it.
    pub fn close(self) {
        drop(self.reports);
        let _ = self.worker.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_is_a_program_status_sequence() {
        let report = |state| Report {
            state,
            title: "hi".into(),
        };
        assert_eq!(
            status(&report("blocked")),
            "\u{1b}]7501;state=blocked:app=e3code:msg=aGk=\u{1b}\\"
        );
        assert_eq!(status(&report("unknown")), CLEAR);
    }

    #[test]
    fn one_entry_sums_up_every_thread() {
        let thread = |id: &str, status, activity_at| ThreadSummary {
            id: id.into(),
            title: id.into(),
            status,
            activity_at,
            ..ThreadSummary::default()
        };
        let mut threads = vec![
            thread("open", ThreadStatus::Idle, 3),
            thread("old", ThreadStatus::Working, 1),
            thread("new", ThreadStatus::Working, 2),
        ];
        let check = |threads: &[ThreadSummary], state, title: &str| {
            let report = summarize(threads.iter(), threads.first());
            assert_eq!((report.state, report.title.as_str()), (state, title));
        };
        check(&threads, "working", "new +1");
        threads[1].status = ThreadStatus::NeedsApproval;
        check(&threads, "blocked", "old");
        threads[1].status = ThreadStatus::Idle;
        threads[2].status = ThreadStatus::Idle;
        check(&threads, "idle", "open");
    }
}
