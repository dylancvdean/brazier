//! The task composer is shared by the new-task screen and every session.
//! Keep the text and attachments together until the host accepts the run.
use super::*;
use std::collections::HashMap;

#[derive(Default)]
struct Draft {
    text: String,
    images: Vec<AgentImage>,
    audio: Vec<std::path::PathBuf>,
}

#[derive(Default)]
pub(crate) struct AgentDrafts {
    // An empty session ID is the unsent new task.
    current: String,
    saved: HashMap<String, Draft>,
    pending: Option<(String, Draft)>,
}

impl Desktop {
    fn take_agent_draft(&mut self, cx: &App) -> Draft {
        Draft {
            text: self.fields.agent.read(cx).value().to_string(),
            images: std::mem::take(&mut self.agent_images),
            audio: std::mem::take(&mut self.agent_audio),
        }
    }

    fn apply_agent_draft(&mut self, draft: Draft, window: &mut Window, cx: &mut Context<Self>) {
        self.agent_images = draft.images;
        self.agent_audio = draft.audio;
        self.fields
            .agent
            .update(cx, |field, cx| field.set_value(draft.text, window, cx));
    }

    pub(crate) fn select_agent_draft(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_drafts.current == id {
            return;
        }
        let old = self.take_agent_draft(cx);
        let key = std::mem::replace(&mut self.agent_drafts.current, id.to_owned());
        if !old.text.is_empty() || !old.images.is_empty() || !old.audio.is_empty() {
            self.agent_drafts.saved.insert(key, old);
        }
        let next = self.agent_drafts.saved.remove(id).unwrap_or_default();
        self.apply_agent_draft(next, window, cx);
    }

    pub(super) fn submit_agent_job(
        &mut self,
        action: A,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_busy() || self.agent_drafts.pending.is_some() {
            return;
        }
        let id = match &action {
            A::CreateAgent(..) => String::new(),
            A::Run(id, ..) => id.clone(),
            _ => return,
        };
        self.start(Job::Work(action));
        if self.agent_in_flight > 0 {
            self.agent_drafts.current = id.clone();
            // WAV files are waiting for transcription. The run takes only images.
            let draft = Draft {
                text: self.fields.agent.read(cx).value().to_string(),
                images: std::mem::take(&mut self.agent_images),
                audio: Vec::new(),
            };
            self.agent_drafts.pending = Some((id, draft));
            self.fields
                .agent
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    pub(crate) fn bind_new_agent_draft(&mut self, id: &str, selected: bool) {
        if let Some((pending, _)) = &mut self.agent_drafts.pending
            && pending.is_empty()
        {
            *pending = id.to_owned();
        }
        if selected {
            self.agent_drafts.current = id.to_owned();
        }
    }

    pub(crate) fn agent_run_accepted(&mut self, id: &str) {
        if self
            .agent_drafts
            .pending
            .as_ref()
            .is_some_and(|(pending, _)| pending == id)
        {
            self.agent_drafts.pending = None;
        }
    }

    /// A created session may be followed by a rejected first run. Only
    /// AgentSent acknowledges the prompt, even if the session request succeeded.
    pub(crate) fn recover_agent_submission(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, mut draft)) = self.agent_drafts.pending.take() else {
            return;
        };
        let selected = id == self.agent_drafts.current;
        let current = if selected {
            self.take_agent_draft(cx)
        } else {
            self.agent_drafts.saved.remove(&id).unwrap_or_default()
        };
        if !current.text.is_empty() {
            if !draft.text.is_empty() {
                draft.text.push('\n');
            }
            draft.text.push_str(&current.text);
        }
        draft.images.extend(current.images);
        draft.audio = current.audio;
        if selected {
            self.apply_agent_draft(draft, window, cx);
        } else {
            self.agent_drafts.saved.insert(id, draft);
        }
    }
}

impl AgentDrafts {
    pub(crate) fn forget(&mut self, id: &str) {
        self.saved.remove(id);
        if self
            .pending
            .as_ref()
            .is_some_and(|(pending, _)| pending == id)
        {
            self.pending = None;
        }
    }
}
