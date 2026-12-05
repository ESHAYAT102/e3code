//! The machines e3code works with: which one is being looked at, adding and removing
//! them, and choosing a project folder on one that is not this one.
use super::*;
use crate::text::sanitize;
use e3_core::{Environment, EnvironmentTarget};

/// A folder with a trailing separator is listed; without one the server only matches
/// names. Windows takes `/` as well as its own.
fn inside(folder: &str) -> String {
    if folder.ends_with(['/', '\\']) {
        folder.to_string()
    } else {
        format!("{folder}/")
    }
}

impl App {
    pub fn environment(&self, key: &str) -> Option<&Environment> {
        self.environments.iter().find(|e| e.key == key)
    }

    /// The machine a project is on.
    pub fn project_environment(&self, project_id: &str) -> &str {
        self.project(project_id).map_or("", |p| &p.environment)
    }

    /// The name of the machine a project is on, for rows that show one.
    pub fn host_label(&self, project_id: &str) -> &str {
        self.environment(self.project_environment(project_id))
            .map_or(&self.server_label, |e| &e.label)
    }

    /// The machine's name when a project is somewhere other than here.
    pub fn remote_label(&self, project_id: &str) -> Option<String> {
        let key = self.project_environment(project_id);
        if key.is_empty() {
            return None;
        }
        self.environment(key).map(|e| sanitize(&e.label))
    }

    /// The machine of the thread or draft on screen.
    pub fn current_environment(&self) -> String {
        self.current_project()
            .map_or_else(String::new, |p| p.environment.clone())
    }

    pub(crate) fn focus_on(&mut self, key: &str) {
        if self.focus != key {
            self.focus = key.to_string();
            // Folders are spelled alike on different machines.
            self.catalogs.clear();
            self.send(Command::Focus(key.to_string()));
        }
    }

    /// Keeps providers, queries and uploads on the machine being looked at.
    pub fn sync_focus(&mut self) {
        let key = self.current_environment();
        self.focus_on(&key);
    }

    /// A draft started on one machine may name a model another does not have.
    pub(crate) fn fit_pending_model(&mut self) {
        if self.environments.len() < 2 || self.providers.is_empty() {
            return;
        }
        let providers = &self.providers;
        let has = |m: &ModelSelection| {
            providers.iter().any(|p| {
                p.instance_id == m.instance_id && p.models.iter().any(|o| o.slug == m.model)
            })
        };
        let Some(pending) = &self.pending else { return };
        if has(&pending.model) || self.project_environment(&pending.project_id) != self.focus {
            return;
        }
        let fallback = self
            .project(&pending.project_id)
            .and_then(|p| p.default_model.clone())
            .filter(has)
            .or_else(|| {
                providers.iter().find_map(|p| {
                    p.models.first().map(|m| ModelSelection {
                        instance_id: p.instance_id.clone(),
                        model: m.slug.clone(),
                        options: Vec::new(),
                    })
                })
            });
        if let (Some(model), Some(pending)) = (fallback, &mut self.pending) {
            pending.model = model;
        }
    }

    pub(crate) fn environment_list(&mut self) {
        let mut items: Vec<MenuItem> = self
            .environments
            .iter()
            .map(|e| {
                let state = if e.connected {
                    "connected".to_string()
                } else {
                    sanitize(&e.detail)
                };
                let act = if e.key.is_empty() {
                    Act::Nothing
                } else {
                    Act::EnvironmentMenu(e.key.clone())
                };
                let here = if e.key.is_empty() { " (this one)" } else { "" };
                item(format!("{}{here}", sanitize(&e.label)), act).detail(one_line(&state, 60))
            })
            .collect();
        items.push(item("+ Add a machine over SSH…", Act::AddSsh));
        items.push(item("+ Add a machine with a pairing link…", Act::AddLink));
        self.pick("Machines", items);
    }

    pub(crate) fn environment_menu(&mut self, key: String) {
        let Some(environment) = self.environment(&key) else {
            return;
        };
        let title = format!(
            "{} · {}",
            sanitize(&environment.label),
            sanitize(&environment.address)
        );
        let mut items = Vec::new();
        if environment.connected {
            items.push(item("Add a project there…", Act::AddProjectOn(key.clone())));
        }
        items.push(item("Cancel", Act::Nothing));
        items.push(item(
            "Remove from e3code (its threads stay on it)",
            Act::RemoveEnvironment(key),
        ));
        self.pick(title, items);
    }

    pub(crate) fn add_environment(&mut self, target: EnvironmentTarget) {
        self.send(Command::AddEnvironment(target));
    }

    pub(crate) fn remove_environment(&mut self, key: String) {
        // Nothing of that machine stays on screen.
        if self.current_environment() == key {
            self.focus_on("");
            self.selected = None;
            self.pending = None;
            self.view = None;
            self.send(Command::SelectThread(None));
        }
        self.send(Command::RemoveEnvironment(key));
    }

    /// With more than one machine, a new project first needs to know where it is.
    pub(crate) fn add_project(&mut self) {
        if self.environments.len() < 2 {
            return self.open_folder_browser();
        }
        let mut items: Vec<MenuItem> = self
            .environments
            .iter()
            .filter(|e| e.connected || e.key.is_empty())
            .map(|e| item(sanitize(&e.label), Act::AddProjectOn(e.key.clone())))
            .collect();
        items.push(item("Manage machines…", Act::Environments));
        self.pick("Add a project on", items);
    }

    pub(crate) fn add_project_on(&mut self, key: String) {
        self.focus_on(&key);
        if key.is_empty() {
            self.open_folder_browser();
        } else {
            self.browse(key, "~/".into());
        }
    }

    pub(crate) fn browse(&mut self, key: String, path: String) {
        self.focus_on(&key);
        self.query(Request::Folders(key), Query::BrowseFolders { path });
    }

    pub(crate) fn folder_list(
        &mut self,
        key: String,
        path: String,
        folders: Vec<(String, String)>,
    ) {
        let at = |path: String| Act::Browse {
            environment: key.clone(),
            path,
        };
        let mut items = vec![
            item(
                "✓ Add this folder",
                Act::AddProjectAt {
                    environment: key.clone(),
                    path: path.clone(),
                },
            ),
            item("‹ Up", at(format!("{}../", inside(&path)))),
            item("Type a path…", Act::TypeProjectPath(key.clone())),
        ];
        // As in the local browser, hidden folders stay out of the way; type their path.
        items.extend(
            folders
                .into_iter()
                .filter(|(name, _)| !name.starts_with('.'))
                .map(|(name, full)| item(format!("{}/", sanitize(&name)), at(inside(&full)))),
        );
        let host = self
            .environment(&key)
            .map_or_else(String::new, |e| sanitize(&e.label));
        self.pick(
            format!("{host} · {}", one_line(&sanitize(&path), 50)),
            items,
        );
    }

    pub(crate) fn add_project_at(&mut self, key: &str, path: String) {
        self.focus_on(key);
        self.send(Command::AddProject { path });
    }
}
