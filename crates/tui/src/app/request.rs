//! The card an agent is waiting on: a secret, a link, a move or a feedback report. It
//! takes the composer's place until it is answered or put aside.
use super::*;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

pub struct Input {
    /// The field name sent with the value.
    pub name: String,
    pub label: String,
    pub placeholder: String,
    pub masked: bool,
    pub editor: Editor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    Submit,
    Decline,
    /// Shows or hides masked values.
    Reveal,
    /// Whether a feedback report carries the conversation.
    Include,
    OpenLink,
}

pub struct Form {
    pub thread: String,
    pub request: InputRequest,
    pub inputs: Vec<Input>,
    /// An input, or after them a button.
    pub focus: usize,
    pub reveal: bool,
    pub include: bool,
    /// Put aside to use the composer.
    pub hidden: bool,
}

impl Form {
    fn new(thread: String, request: InputRequest) -> Self {
        let input = |name: &str, label: &str, placeholder: &str, masked| Input {
            name: name.into(),
            label: sanitize(label),
            placeholder: sanitize(placeholder),
            masked,
            editor: Editor::default(),
        };
        let inputs = match &request.kind {
            RequestKind::Secret { fields, .. } => fields
                .iter()
                .map(|f| input(&f.name, &f.label, &f.placeholder, f.secret))
                .collect(),
            RequestKind::Link { url, .. } => {
                let hint = if url.is_some() {
                    "Pairing code, or the whole pairing link"
                } else {
                    "Pairing link (run `t3 pair` on that machine)"
                };
                vec![input("", "Pairing", hint, true)]
            }
            _ => Vec::new(),
        };
        Self {
            thread,
            request,
            inputs,
            focus: 0,
            reveal: false,
            include: false,
            hidden: false,
        }
    }

    /// The buttons, in the order tab reaches them after the inputs.
    pub fn buttons(&self) -> Vec<(String, Press)> {
        let button = |label: &str, press| (label.to_string(), press);
        let reveal = if self.reveal { "Hide" } else { "Show" };
        match &self.request.kind {
            RequestKind::Secret { url, .. } => {
                let mut buttons = vec![
                    button("Save securely", Press::Submit),
                    button("Decline", Press::Decline),
                    button(reveal, Press::Reveal),
                ];
                if url.as_deref().is_some_and(web) {
                    buttons.push(button("Copy link", Press::OpenLink));
                }
                buttons
            }
            RequestKind::Link { .. } => vec![
                button("Link", Press::Submit),
                button("Decline", Press::Decline),
                button(reveal, Press::Reveal),
            ],
            RequestKind::Handoff { .. } => vec![button("Decline", Press::Decline)],
            RequestKind::Feedback {
                has_conversation, ..
            } => {
                let mut buttons = vec![
                    button("Send", Press::Submit),
                    button("Don't send", Press::Decline),
                ];
                if *has_conversation {
                    let mark = if self.include { "☑" } else { "☐" };
                    buttons.push((format!("{mark} Include conversation"), Press::Include));
                }
                buttons
            }
        }
    }
}

/// Only web addresses, so an agent cannot hand over anything else.
pub fn web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

impl App {
    /// Follows the thread on screen: a form appears with its request and goes with it.
    pub fn sync_form(&mut self) {
        let wanted = self.view().and_then(|view| {
            let request = view.requests.first()?;
            Some((view.thread_id.clone(), request.clone()))
        });
        match wanted {
            None => self.form = None,
            Some((thread, request)) => {
                let same = self
                    .form
                    .as_ref()
                    .is_some_and(|f| f.thread == thread && f.request == request);
                if !same {
                    self.form = Some(Form::new(thread, request));
                }
            }
        }
    }

    /// The form that is taking the keyboard.
    pub fn form_shown(&self) -> bool {
        self.form.as_ref().is_some_and(|f| !f.hidden)
    }

    pub(crate) fn form_paste(&mut self, text: &str) {
        if let Some(form) = &mut self.form
            && let Some(input) = form.inputs.get_mut(form.focus)
        {
            input.editor.insert(text.trim_end_matches(['\r', '\n']));
        }
    }

    /// `false` leaves a shortcut to act as it always does.
    pub(crate) fn form_key(&mut self, key: KeyEvent) -> bool {
        let Some(form) = &mut self.form else {
            return false;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let buttons = form.buttons();
        let count = form.inputs.len() + buttons.len();
        match key.code {
            // Sending the hidden draft would be a surprise.
            KeyCode::Enter | KeyCode::Char('g') if ctrl => {}
            _ if ctrl && form.focus >= form.inputs.len() => return false,
            KeyCode::Esc => form.hidden = true,
            KeyCode::Tab | KeyCode::Down => form.focus = (form.focus + 1) % count,
            KeyCode::BackTab | KeyCode::Up => form.focus = (form.focus + count - 1) % count,
            KeyCode::Right if form.focus >= form.inputs.len() => {
                form.focus = (form.focus + 1) % count;
            }
            KeyCode::Left if form.focus >= form.inputs.len() => {
                form.focus = (form.focus + count - 1) % count;
            }
            KeyCode::Enter => match form.focus.checked_sub(form.inputs.len()) {
                Some(button) => {
                    let press = buttons[button].1;
                    self.press(press);
                }
                // On to the next empty input; with none left, submit.
                None => match form.inputs.iter().position(|i| i.editor.is_empty()) {
                    Some(empty) => form.focus = empty,
                    None => self.press(Press::Submit),
                },
            },
            _ => match form.inputs.get_mut(form.focus) {
                Some(input) => {
                    input.editor.key(key);
                }
                None => return key.code != KeyCode::Char(' '),
            },
        }
        true
    }

    pub(crate) fn press(&mut self, press: Press) {
        let Some(form) = &mut self.form else {
            return;
        };
        let answer = match (press, &form.request.kind) {
            (Press::Reveal, _) => {
                form.reveal = !form.reveal;
                return;
            }
            (Press::Include, _) => {
                form.include = !form.include;
                return;
            }
            (Press::OpenLink, RequestKind::Secret { url: Some(url), .. }) => {
                let url = url.clone();
                return self.run(Act::Copy(url));
            }
            (Press::OpenLink, _) => return,
            (Press::Decline, RequestKind::Secret { .. }) => RequestAnswer::DeclineSecret,
            (Press::Decline, RequestKind::Link { .. }) => RequestAnswer::DeclineLink,
            (Press::Decline, RequestKind::Handoff { .. }) => RequestAnswer::DeclineHandoff,
            (Press::Decline, RequestKind::Feedback { .. }) => RequestAnswer::DeclineFeedback,
            (Press::Submit, RequestKind::Handoff { .. }) => return,
            (Press::Submit, RequestKind::Feedback { .. }) => RequestAnswer::Feedback {
                include_conversation: form.include,
            },
            (Press::Submit, kind) => {
                if let Some(empty) = form
                    .inputs
                    .iter()
                    .position(|i| i.editor.text().trim().is_empty())
                {
                    form.focus = empty;
                    return self.notify("Fill in every field first.", true);
                }
                let value = |i: &Input| Secret(i.editor.text().to_string());
                match kind {
                    RequestKind::Link { url, access, .. } => RequestAnswer::Link {
                        code: value(&form.inputs[0]),
                        url: url.clone(),
                        access: access.clone(),
                    },
                    _ => RequestAnswer::Save(
                        form.inputs
                            .iter()
                            .map(|i| (i.name.clone(), value(i)))
                            .collect(),
                    ),
                }
            }
        };
        let (thread, item_id) = (form.thread.clone(), form.request.id.clone());
        self.thread_action(thread, ThreadAction::Request { item_id, answer });
        self.notify("Sending your answer…", false);
    }
}
