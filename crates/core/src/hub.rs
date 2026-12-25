//! One client over several machines. Each machine keeps its own connection; this merges
//! what they report and sends every command to the machine it concerns.
use crate::auth::{pair_input, read_private, save_private};
use crate::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, Instant};

const FILE: &str = "environments.json";
const TICK: Duration = Duration::from_millis(10);
/// This client's own server.
const PRIMARY: &str = "";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    key: String,
    /// `ssh` or `link`.
    kind: String,
    /// The SSH destination or server origin. Credentials are kept elsewhere.
    address: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    insecure: bool,
}

type Connecting = Receiver<Result<Client, ConnectError>>;

#[derive(Default)]
struct Machine {
    key: String,
    saved: Option<Saved>,
    options: Options,
    client: Option<Client>,
    connecting: Option<Connecting>,
    retry_at: Option<Instant>,
    backoff: u64,
    /// Added just now: kept only if it connects.
    adding: bool,
    label: String,
    connected: bool,
    detail: String,
    server: Option<(String, String)>,
    environment_id: String,
    projects: Option<Vec<Project>>,
    sidebar: Sidebar,
    providers: Vec<Provider>,
    usage: Option<Vec<UsageWindow>>,
}

impl Machine {
    fn name(&self) -> String {
        if !self.label.is_empty() {
            return self.label.clone();
        }
        self.saved
            .as_ref()
            .map_or_else(|| "This machine".into(), |saved| saved.address.clone())
    }

    fn start(&mut self) {
        let (send, receive) = mpsc::channel();
        let options = self.options.clone();
        let spawned = std::thread::Builder::new()
            .name("e3code-connect".into())
            .spawn(move || {
                let _ = send.send(crate::connect(options));
            });
        self.retry_at = None;
        self.connected = false;
        self.detail = "Connecting…".into();
        self.connecting = spawned.is_ok().then_some(receive);
    }

    fn has_thread(&self, id: &str) -> bool {
        let s = &self.sidebar;
        [&s.pinned, &s.active, &s.snoozed, &s.settled]
            .into_iter()
            .any(|list| list.iter().any(|thread| thread.id == id))
    }
}

struct Hub {
    events: Sender<Event>,
    machines: Vec<Machine>,
    /// Threads known only from having been created or drafted here.
    owners: HashMap<String, String>,
    /// The machine each unanswered submission went to.
    submissions: HashMap<u64, String>,
    focus: String,
    selected: String,
    base: Options,
    file: Option<PathBuf>,
}

/// Connects this machine as `connect_with_status` does, then every saved one behind it.
pub fn connect_hub(
    options: Options,
    status: impl Fn(&str) + Send + 'static,
) -> Result<Client, ConnectError> {
    let primary = crate::connect_with_status(options.clone(), status)?;
    let directory = options
        .directory
        .clone()
        .or_else(|| std::env::home_dir().map(|home| home.join(".e3code")));
    let file = directory.map(|directory| directory.join(FILE));
    let (commands, receive) = mpsc::channel();
    let (events, emitted) = mpsc::channel();
    let mut hub = Hub {
        events,
        machines: vec![Machine {
            client: Some(primary),
            connected: true,
            ..Default::default()
        }],
        owners: HashMap::new(),
        submissions: HashMap::new(),
        focus: PRIMARY.into(),
        selected: PRIMARY.into(),
        base: Options {
            directory: options.directory.clone(),
            ..Default::default()
        },
        file,
    };
    let saved: Vec<Saved> = match hub.file.as_ref().map(|file| read_private(file)) {
        Some(Ok(saved)) => saved,
        Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => {
            let _ = hub.events.send(Event::Notice {
                error: true,
                message: "Could not read the saved machines".into(),
            });
            // Writing now would lose the ones that could not be read.
            hub.file = None;
            Vec::new()
        }
        _ => Vec::new(),
    };
    for saved in saved {
        hub.add(saved, None, false);
    }
    std::thread::Builder::new()
        .name("e3code-hub".into())
        .spawn(move || hub.run(receive))
        .map_err(|_| ConnectError::Failed("Could not start the connection thread".into()))?;
    Ok(Client {
        commands,
        events: emitted,
    })
}

/// Plain HTTP is only for addresses that do not cross the open internet.
fn private_host(host: &str) -> bool {
    let bare = host.trim_matches(['[', ']']);
    match bare.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            let [a, b, ..] = ip.octets();
            // 100.64/10 is where Tailscale puts its machines.
            ip.is_private() || ip.is_loopback() || (a == 100 && (64..128).contains(&b))
        }
        Ok(IpAddr::V6(ip)) => ip.is_loopback() || ip.segments()[0] & 0xfe00 == 0xfc00,
        Err(_) => {
            !bare.contains('.')
                || [".ts.net", ".local", ".lan", ".internal"]
                    .iter()
                    .any(|end| bare.ends_with(end))
        }
    }
}

/// What to remember about a machine, and its one-time pairing credential if it has one.
fn parse(target: &EnvironmentTarget, key: String) -> Result<(Saved, Option<String>), String> {
    let mut saved = Saved {
        key,
        kind: "ssh".into(),
        address: String::new(),
        label: String::new(),
        insecure: false,
    };
    match target {
        EnvironmentTarget::Ssh(host) => {
            let host = host.trim();
            let host = host.strip_prefix("ssh ").unwrap_or(host).trim();
            if !crate::ssh::valid_host(host) {
                return Err("Enter an SSH destination such as user@host".into());
            }
            saved.address = host.into();
            Ok((saved, None))
        }
        EnvironmentTarget::Link(link) => {
            let whole = "Paste the whole pairing link from that machine (run `t3 pair` there)";
            let Ok((Some(origin), token)) = pair_input(link) else {
                return Err(whole.into());
            };
            let host = origin.host_str().ok_or(whole)?;
            if origin.scheme() == "http" {
                if !private_host(host) {
                    return Err("That link is unencrypted and not on a private network".into());
                }
                saved.insecure = true;
            }
            saved.kind = "link".into();
            saved.address = origin.origin().ascii_serialization();
            Ok((saved, Some(token)))
        }
    }
}

impl Hub {
    fn add(&mut self, saved: Saved, pair: Option<String>, adding: bool) {
        let mut options = self.base.clone();
        if saved.kind == "ssh" {
            options.ssh = Some(saved.address.clone());
        } else {
            options.url = Some(saved.address.clone());
            options.allow_insecure_http = saved.insecure;
            options.pair = pair;
        }
        let mut machine = Machine {
            key: saved.key.clone(),
            label: saved.label.clone(),
            options,
            saved: Some(saved),
            adding,
            ..Default::default()
        };
        machine.start();
        self.machines.push(machine);
    }

    fn run(mut self, commands: Receiver<Command>) {
        self.environments();
        loop {
            match commands.recv_timeout(TICK) {
                Ok(command) => {
                    self.command(command);
                    while let Ok(command) = commands.try_recv() {
                        self.command(command);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.connections();
            if !self.receive() {
                return;
            }
        }
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    fn notice(&self, error: bool, message: impl Into<String>) {
        self.emit(Event::Notice {
            error,
            message: message.into(),
        });
    }

    fn index(&self, key: &str) -> usize {
        self.machines.iter().position(|m| m.key == key).unwrap_or(0)
    }

    fn environments(&self) {
        let list = self
            .machines
            .iter()
            .map(|m| Environment {
                key: m.key.clone(),
                label: m.name(),
                address: m
                    .saved
                    .as_ref()
                    .map_or_else(String::new, |s| s.address.clone()),
                connected: m.connected,
                detail: if m.connected {
                    String::new()
                } else {
                    m.detail.clone()
                },
            })
            .collect();
        self.emit(Event::Environments(list));
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        let saved: Vec<&Saved> = self
            .machines
            .iter()
            .filter(|m| !m.adding)
            .filter_map(|m| m.saved.as_ref())
            .collect();
        if save_private(file, &saved).is_err() {
            self.notice(true, "Could not save the list of machines");
        }
    }

    /// Takes up connections that finished, and retries ones that failed.
    fn connections(&mut self) {
        let mut i = 0;
        while i < self.machines.len() {
            let machine = &mut self.machines[i];
            if machine.retry_at.is_some_and(|at| Instant::now() >= at) {
                machine.start();
                self.environments();
                i += 1;
                continue;
            }
            let result = match machine.connecting.as_ref().map(Receiver::try_recv) {
                Some(Ok(result)) => result,
                Some(Err(TryRecvError::Disconnected)) => Err(ConnectError::Failed(
                    "The connection attempt stopped".into(),
                )),
                _ => {
                    i += 1;
                    continue;
                }
            };
            machine.connecting = None;
            match result {
                Ok(client) => {
                    // The pairing credential works only once.
                    machine.options.pair = None;
                    machine.client = Some(client);
                    machine.backoff = 0;
                    machine.connected = true;
                    self.environments();
                }
                Err(error) => {
                    let detail = match error {
                        ConnectError::PairingRequired => {
                            "Pairing expired. Remove it and add it again.".to_string()
                        }
                        ConnectError::Failed(detail) => detail,
                    };
                    if machine.adding {
                        let name = machine.name();
                        self.machines.remove(i);
                        self.notice(true, format!("Could not add {name}: {detail}"));
                        self.environments();
                        continue;
                    }
                    machine.detail = detail;
                    machine.backoff = (machine.backoff * 2).clamp(5, 60);
                    machine.retry_at = Some(Instant::now() + Duration::from_secs(machine.backoff));
                    self.environments();
                }
            }
            i += 1;
        }
    }

    fn receive(&mut self) -> bool {
        let mut i = 0;
        while i < self.machines.len() {
            let key = self.machines[i].key.clone();
            for _ in 0..256 {
                let Some(client) = &self.machines[i].client else {
                    break;
                };
                match client.events.try_recv() {
                    Ok(event) => {
                        if !self.event(&key, event) {
                            break;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        // Its engine is gone; this machine's own cannot be replaced.
                        if i == 0 {
                            return false;
                        }
                        let machine = &mut self.machines[i];
                        machine.client = None;
                        machine.connected = false;
                        machine.retry_at = Some(Instant::now() + Duration::from_secs(5));
                        self.abandon_submissions(&key);
                        self.environments();
                        break;
                    }
                }
            }
            i += 1;
        }
        true
    }

    /// Handles one machine's event; `false` once that machine is gone.
    fn event(&mut self, key: &str, event: Event) -> bool {
        let i = self.index(key);
        let focused = key == self.focus;
        match event {
            Event::Connection { connected, detail } => {
                let machine = &mut self.machines[i];
                let changed = machine.connected != connected || machine.detail != detail;
                machine.connected = connected;
                machine.detail.clone_from(&detail);
                if focused {
                    self.emit(Event::Connection { connected, detail });
                }
                if changed {
                    self.environments();
                }
            }
            Event::Server {
                label,
                version,
                environment_id,
            } => {
                let twin = self
                    .machines
                    .iter()
                    .find(|m| m.key != key && m.environment_id == environment_id)
                    .map(Machine::name);
                if let Some(twin) = twin
                    && self.machines[i].adding
                {
                    self.machines.remove(i);
                    self.notice(true, format!("That machine is already here as {twin}"));
                    self.environments();
                    return false;
                }
                let machine = &mut self.machines[i];
                machine.label.clone_from(&label);
                machine.environment_id.clone_from(&environment_id);
                machine.server = Some((label.clone(), version.clone()));
                if let Some(saved) = &mut machine.saved {
                    saved.label.clone_from(&label);
                }
                let added = std::mem::take(&mut machine.adding);
                if key != PRIMARY {
                    self.save();
                }
                if added {
                    self.notice(false, format!("Added {label}"));
                }
                if focused {
                    self.emit(Event::Server {
                        label,
                        version,
                        environment_id,
                    });
                }
                self.environments();
            }
            Event::Projects(mut projects) => {
                for project in &mut projects {
                    project.environment = key.into();
                }
                self.machines[i].projects = Some(projects);
                self.projects();
            }
            Event::Sidebar(sidebar) => {
                self.machines[i].sidebar = sidebar;
                self.sidebar();
            }
            Event::Providers(providers) => {
                self.machines[i].providers.clone_from(&providers);
                if focused {
                    self.emit(Event::Providers(providers));
                }
            }
            Event::UsageLimits(windows) => {
                self.machines[i].usage = Some(windows.clone());
                if focused {
                    self.emit(Event::UsageLimits(windows));
                }
            }
            // The stash is this client's own, kept by its first connection.
            Event::Stash(stash) => {
                if key == PRIMARY {
                    self.emit(Event::Stash(stash));
                }
            }
            Event::ThreadCreated { thread_id } => {
                self.owners.insert(thread_id.clone(), key.into());
                self.select(key);
                self.emit(Event::ThreadCreated { thread_id });
            }
            Event::Submission { req, result } => {
                self.submissions.remove(&req);
                self.emit(Event::Submission { req, result });
            }
            Event::Notice { error, message } => {
                let message = match &self.machines[i] {
                    m if m.key == PRIMARY => message,
                    m => format!("{}: {message}", m.name()),
                };
                self.notice(error, message);
            }
            event => self.emit(event),
        }
        true
    }

    fn projects(&self) {
        // Nothing to show until this machine's own have arrived.
        if self.machines[0].projects.is_none() {
            return;
        }
        let projects = self
            .machines
            .iter()
            .filter_map(|m| m.projects.as_ref())
            .flatten()
            .cloned()
            .collect();
        self.emit(Event::Projects(projects));
    }

    fn sidebar(&self) {
        let each = |pick: fn(&Sidebar) -> &Vec<ThreadSummary>| {
            self.machines
                .iter()
                .map(|m| pick(&m.sidebar).as_slice())
                .collect::<Vec<_>>()
        };
        let newest = |a: &ThreadSummary, b: &ThreadSummary| a.activity_at > b.activity_at;
        let soonest = |a: &ThreadSummary, b: &ThreadSummary| a.snoozed_until < b.snoozed_until;
        self.emit(Event::Sidebar(Sidebar {
            pinned: merge(&each(|s| &s.pinned), |_, _| false),
            active: merge(&each(|s| &s.active), newest),
            snoozed: merge(&each(|s| &s.snoozed), soonest),
            settled: merge(&each(|s| &s.settled), newest),
        }));
    }

    /// The machine a thread lives on; the focused one if no list has it.
    fn thread_owner(&self, id: &str) -> String {
        self.machines
            .iter()
            .find(|m| m.has_thread(id))
            .map(|m| m.key.clone())
            .or_else(|| self.owners.get(id).cloned())
            .unwrap_or_else(|| self.focus.clone())
    }

    fn project_owner(&self, id: &str) -> String {
        self.machines
            .iter()
            .find(|m| m.projects.iter().flatten().any(|p| p.id == id))
            .map_or_else(|| self.focus.clone(), |m| m.key.clone())
    }

    /// Only one machine has a thread open at a time.
    fn select(&mut self, key: &str) {
        if self.selected != key {
            let old = self.index(&self.selected);
            if let Some(client) = &self.machines[old].client
                && self.machines[old].key == self.selected
            {
                let _ = client.commands.send(Command::SelectThread(None));
            }
            self.selected = key.into();
        }
    }

    /// Answers for a machine that no longer can.
    fn abandon_submissions(&mut self, key: &str) {
        let lost: Vec<u64> = self
            .submissions
            .iter()
            .filter(|(_, machine)| *machine == key)
            .map(|(req, _)| *req)
            .collect();
        for req in lost {
            self.submissions.remove(&req);
            self.emit(Event::Submission {
                req,
                result: Err("The machine went away while sending. Delivery is unknown; check the thread before resending.".into()),
            });
        }
    }

    fn forward(&mut self, key: &str, command: Command) {
        let machine = &self.machines[self.index(key)];
        let submission_request = command.submission_request();
        let message = || format!("{} is not connected", machine.name());
        match &machine.client {
            Some(client) => {
                let sent = client.commands.send(command).is_ok();
                if let Some(req) = submission_request {
                    if sent {
                        let machine = machine.key.clone();
                        self.submissions.insert(req, machine);
                    } else {
                        self.emit(Event::Submission {
                            req,
                            result: Err(message()),
                        });
                    }
                }
            }
            None => {
                let message = message();
                if let Some(req) = submission_request {
                    self.emit(Event::Submission {
                        req,
                        result: Err(message),
                    });
                    return;
                }
                match command {
                    Command::Query { req, .. } | Command::Upload { req, .. } => {
                        self.emit(Event::Reply {
                            req,
                            result: Err(message),
                        });
                    }
                    Command::SelectThread(_) => {}
                    _ => self.notice(true, message),
                }
            }
        }
    }

    /// Repeats what the newly focused machine last said about itself.
    fn refocus(&self) {
        let machine = &self.machines[self.index(&self.focus)];
        self.emit(Event::Providers(machine.providers.clone()));
        self.emit(Event::UsageLimits(
            machine.usage.clone().unwrap_or_default(),
        ));
        self.emit(Event::Connection {
            connected: machine.connected,
            detail: machine.detail.clone(),
        });
        if let Some((label, version)) = &machine.server {
            self.emit(Event::Server {
                label: label.clone(),
                version: version.clone(),
                environment_id: machine.environment_id.clone(),
            });
        }
    }

    fn command(&mut self, command: Command) {
        let key = match &command {
            Command::Focus(key) => {
                let key = self.machines[self.index(key)].key.clone();
                if key != self.focus {
                    self.focus = key;
                    self.refocus();
                }
                return;
            }
            Command::AddEnvironment(target) => {
                let key = uuid::Uuid::new_v4().to_string();
                match parse(target, key) {
                    Ok((saved, _))
                        if saved.kind == "ssh"
                            && self.machines.iter().any(|m| {
                                m.options.ssh.as_deref() == Some(saved.address.as_str())
                            }) =>
                    {
                        self.notice(true, format!("{} is already added", saved.address));
                    }
                    Ok((saved, pair)) => {
                        self.notice(false, format!("Connecting to {}…", saved.address));
                        self.add(saved, pair, true);
                        self.environments();
                    }
                    Err(message) => self.notice(true, message),
                }
                return;
            }
            Command::RemoveEnvironment(key) => return self.remove(&key.clone()),
            Command::SelectThread(Some(id)) => {
                let key = self.thread_owner(id);
                self.select(&key);
                key
            }
            Command::SelectThread(None) | Command::LoadEarlier => self.selected.clone(),
            Command::Terminal {
                thread_id,
                action: TerminalAction::OpenDraft { project_id, .. },
                ..
            } => {
                let key = self.project_owner(project_id);
                self.owners.insert(thread_id.clone(), key.clone());
                key
            }
            Command::Terminal { thread_id, .. }
            | Command::Send { thread_id, .. }
            | Command::Thread { thread_id, .. } => self.thread_owner(thread_id),
            Command::Fork { thread_id, .. } => {
                let key = self.thread_owner(thread_id);
                self.select(&key);
                key
            }
            Command::CreateThread { new, .. } => {
                let key = self.project_owner(&new.project_id);
                if let Some(id) = &new.id {
                    self.owners.insert(id.clone(), key.clone());
                }
                self.select(&key);
                key
            }
            Command::RenameProject { project_id, .. } | Command::RemoveProject { project_id } => {
                self.project_owner(project_id)
            }
            Command::Query { query, .. } => match query {
                Query::Diff { thread_id } => self.thread_owner(thread_id),
                Query::GitAction {
                    thread_id: Some(id),
                    ..
                } => self.thread_owner(id),
                Query::PullRequest { project_id, .. } => self.project_owner(project_id),
                _ => self.focus.clone(),
            },
            Command::StashPush(_) | Command::StashRemove(_) => PRIMARY.into(),
            Command::Reconnect => {
                let i = self.index(&self.focus);
                if self.machines[i].client.is_none() {
                    if self.machines[i].connecting.is_none() {
                        self.machines[i].start();
                        self.environments();
                    }
                    return;
                }
                self.focus.clone()
            }
            Command::AddProject { .. } | Command::Upload { .. } => self.focus.clone(),
        };
        self.forward(&key, command);
    }

    fn remove(&mut self, key: &str) {
        let i = self.index(key);
        if i == 0 {
            return;
        }
        let name = self.machines.remove(i).name();
        self.owners.retain(|_, owner| owner != key);
        self.abandon_submissions(key);
        if self.selected == key {
            self.selected = PRIMARY.into();
        }
        if self.focus == key {
            self.focus = PRIMARY.into();
            self.refocus();
        }
        self.save();
        self.environments();
        self.projects();
        self.sidebar();
        self.notice(false, format!("Removed {name}"));
    }
}

/// Interleaves lists that each have their own order already, taking whichever head
/// `first` puts ahead. Within one list nothing moves.
fn merge(
    lists: &[&[ThreadSummary]],
    first: impl Fn(&ThreadSummary, &ThreadSummary) -> bool,
) -> Vec<ThreadSummary> {
    let mut at = vec![0; lists.len()];
    let mut merged = Vec::new();
    loop {
        let mut best: Option<usize> = None;
        for (list, rows) in lists.iter().enumerate() {
            let Some(row) = rows.get(at[list]) else {
                continue;
            };
            if best.is_none_or(|b| first(row, &lists[b][at[b]])) {
                best = Some(list);
            }
        }
        let Some(best) = best else {
            return merged;
        };
        merged.push(lists[best][at[best]].clone());
        at[best] += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_submission_is_answered_when_its_machine_goes_away() {
        let (events, emitted) = mpsc::channel();
        let machine = |key: &str| {
            let (commands, receive) = mpsc::channel();
            let (emit, events) = mpsc::channel();
            let machine = Machine {
                key: key.into(),
                client: Some(Client { commands, events }),
                ..Default::default()
            };
            (machine, receive, emit)
        };
        let (primary, _primary_commands, _primary_events) = machine(PRIMARY);
        let (stopped, _stopped_commands, stopped_events) = machine("stopped");
        let (removed, _removed_commands, _removed_events) = machine("removed");
        let mut hub = Hub {
            events,
            machines: vec![primary, stopped, removed],
            owners: [("a", PRIMARY), ("b", "stopped"), ("c", "removed")]
                .map(|(thread, key)| (thread.into(), key.into()))
                .into(),
            submissions: HashMap::new(),
            focus: PRIMARY.into(),
            selected: PRIMARY.into(),
            base: Options::default(),
            file: None,
        };
        for (req, thread) in [(1, "a"), (2, "b"), (3, "b"), (4, "c")] {
            hub.command(Command::Send {
                req: Some(req),
                thread_id: thread.into(),
                draft: Draft::default(),
                mode: SendMode::Auto,
            });
        }
        let answers = || {
            let mut answers: Vec<_> = emitted
                .try_iter()
                .filter_map(|event| match event {
                    Event::Submission { req, result } => Some((req, result.is_ok())),
                    _ => None,
                })
                .collect();
            answers.sort();
            answers
        };
        assert!(answers().is_empty());
        // An answer that arrived before the engine stopped is not given twice.
        stopped_events
            .send(Event::Submission {
                req: 2,
                result: Ok(()),
            })
            .unwrap();
        drop(stopped_events);
        assert!(hub.receive());
        assert_eq!(answers(), [(2, true), (3, false)]);
        hub.command(Command::RemoveEnvironment("removed".into()));
        assert_eq!(answers(), [(4, false)]);
        assert_eq!(hub.submissions.len(), 1);
    }

    #[test]
    fn links_are_taken_apart_and_open_http_is_refused() {
        let link = |text: &str| parse(&EnvironmentTarget::Link(text.into()), "k".into());
        let (saved, pair) = link("http://100.100.1.2:3773/pair#token=abc").unwrap();
        assert_eq!(saved.address, "http://100.100.1.2:3773");
        assert!(saved.insecure);
        assert_eq!(pair.as_deref(), Some("abc"));
        let (saved, _) = link("https://box.example.com/pair#token=abc").unwrap();
        assert!(!saved.insecure);
        assert!(link("http://example.com/pair#token=abc").is_err());
        assert!(link("http://100.200.1.1/pair#token=abc").is_err());
        assert!(link("abc").is_err());
        let ssh = |text: &str| parse(&EnvironmentTarget::Ssh(text.into()), "k".into());
        assert_eq!(ssh(" ssh me@box ").unwrap().0.address, "me@box");
        assert!(ssh("-oProxyCommand=x").is_err());
    }
}
