use super::*;
use serde_json::json;

const COMMANDS: [(&str, &str); 14] = [
    ("/new", "Start a new task"),
    ("/goal", "Set a goal with /goal <objective>, show it with /goal, or use /goal clear"),
    ("/plan", "Plan the work without changing anything (Heavy)"),
    ("/review", "Review uncommitted changes, or what you name after it (Heavy)"),
    ("/undo", "Undo the file changes of the last turn (Heavy)"),
    ("/redo", "Restore the changes you undid (Heavy)"),
    ("/compact", "Compact the session context"),
    ("/fork", "Continue from here in a copy of this task"),
    ("/prompt", "Open the workspace system prompt"),
    ("/worktree", "Inspect or isolate the workspace"),
    ("/ask", "Ask before actions"),
    ("/approve", "Approve safe actions for me"),
    ("/sandbox", "Sandbox only"),
    ("/skip", "Requires elevated-permission confirmation"),
];

fn completions(input: &str) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
    COMMANDS.into_iter().filter(move |(command, _)| {
        input.starts_with('/') && command.starts_with(input)
    })
}

impl Desktop {
    fn fill_agent_command(&self, name: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.fields.agent.update(cx, |field, cx| {
            field.set_value(name, window, cx);
            field.set_selected_range(name.len()..name.len(), cx);
        });
        self.fields.agent.read(cx).focus_handle(cx).focus(window, cx);
    }

    pub(crate) fn agent_key_down(
        &mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(self.page, Page::Agents | Page::Agent(_))
            || !matches!(key.key.as_str(), "enter" | "tab")
            || key.modifiers.shift
            || key.modifiers.alt
            || self.picker.is_some()
            || self.after_discard.is_some()
            || !self.fields.agent.read(cx).focus_handle(cx).is_focused(window)
            || self.fields.agent.read(cx).is_composing()
        {
            return false;
        }
        if key.key == "tab" {
            let input = self.fields.agent.read(cx).value().to_ascii_lowercase();
            let Some((command, _)) = completions(&input).next() else { return false };
            self.fill_agent_command(command, window, cx);
        } else {
            self.send_agent_input(
                key.modifiers.control || key.modifiers.platform,
                window,
                cx,
            );
        }
        window.prevent_default();
        cx.stop_propagation();
        true
    }

    pub(crate) fn send_agent_input(&mut self, interrupt: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.agent_options_pending() || self.agent_dispatching() {
            return;
        }
        let prompt = self.fields.agent.read(cx).value().trim().to_string();
        let has_images = !self.agent_images.is_empty();
        if prompt.is_empty() && !has_images {
            return;
        }
        let active = entries(&self.panel["runs"]).iter()
            .find(|run| session::occupied_run(run));
        let typed_command = prompt.to_ascii_lowercase();
        let first = typed_command.split_whitespace().next().unwrap_or_default();
        let goal = first == "/goal";
        let turn = matches!(first, "/plan" | "/review");
        if (goal || turn) && (self.agent_is_subagent() || active.is_some()) {
            self.notice = format!("Use {first} on the main task after finishing or stopping the current run.");
            cx.notify();
            return;
        }
        if turn {
            let heavy = match self.page {
                Page::Agent(_) => matches!(
                    self.panel["session"]["runtime_id"].as_str(),
                    Some("heavy" | "powerful")
                ),
                _ => self.fields.agent_settings.heavy,
            };
            let problem = if !heavy {
                Some(format!("{first} needs a Heavy agent. Start a new Heavy task to use it."))
            } else if typed_command == "/plan" {
                Some("Write /plan followed by the task.".into())
            } else {
                None
            };
            if let Some(problem) = problem {
                self.notice = problem;
                cx.notify();
                return;
            }
        }
        if goal && matches!(self.page, Page::Agents)
            && matches!(typed_command["/goal".len()..].trim(), "" | "clear")
        {
            self.notice = "Start a task with /goal followed by your objective.".into();
            cx.notify();
            return;
        }
        if let Some((command, _)) = COMMANDS.into_iter().find(|(name, _)| !goal && !turn && typed_command == *name) {
            if self.agent_is_subagent() {
                self.notice = "Slash commands are only available on the main task.".into();
                cx.notify();
                return;
            }
            if active.is_some() {
                self.notice = "Finish or discard the current run before using an agent command.".into();
                cx.notify();
                return;
            }
            let permission = match command {
                "/ask" => Some("ask"),
                "/approve" => Some("approve-for-me"),
                "/sandbox" => Some("sandbox-only"),
                "/skip" => Some("skip-permissions"),
                _ => None,
            };
            match (command, self.page.clone()) {
                ("/prompt", _) => self.open_agent_prompt(window, cx),
                ("/new", Page::Agent(_)) => self.start(Job::Work(A::Visit(Page::Agents))),
                ("/compact", Page::Agent(id)) => self.start(Job::Work(A::CompactAgent(id))),
                ("/fork", Page::Agent(id)) => self.start(Job::Work(A::ForkAgent(id))),
                ("/undo", Page::Agent(id)) => self.start(Job::Work(A::UndoAgent(id, true))),
                ("/redo", Page::Agent(id)) => self.start(Job::Work(A::UndoAgent(id, false))),
                ("/worktree", Page::Agent(id)) => {
                    if self.panel["session"]["runtime_metadata"]["worktree"].is_object() {
                        self.inspect_agent_worktree(id, window, cx);
                    } else {
                        self.patch_agent_session(id, json!({"confine_to_worktree":true}), window, cx);
                    }
                }
                ("/worktree", Page::Agents) => {
                    let settings = &mut self.fields.agent_settings;
                    settings.worktree = Some(!settings.worktree.unwrap_or(true));
                }
                (_, Page::Agent(_) | Page::Agents) if let Some(permission) = permission => {
                    self.change_agent_permission(permission, window, cx);
                }
                _ => self.notice = "This command requires an existing agent session.".into(),
            }
            self.fields.agent.update(cx, |field, cx| field.set_value("", window, cx));
        } else if !interrupt && self.agent_question().is_some() {
            if prompt.is_empty() {
                self.notice = "Type an answer. Photos stay in your draft for the next message.".into();
                cx.notify();
                return;
            }
            self.answer_agent_question(prompt, cx);
            self.fields.agent.update(cx, |field, cx| field.set_value("", window, cx));
        } else if let Page::Agent(id) = self.page.clone() {
            if !super::agent_input_fits(&prompt, &self.agent_images) {
                self.notice = "This message exceeds 20 MB. Shorten it or send fewer images.".into();
                cx.notify();
                return;
            }
            if self.agent_is_subagent() {
                if let Some((parent_session, parent_run, child_run, true)) =
                    self.agent_subagent_context(&id)
                {
                    if prompt.is_empty() || has_images {
                        self.notice = "Subagent guidance carries text only. Remove images before sending.".into();
                        cx.notify();
                        return;
                    }
                    self.fields
                        .agent
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    self.agent_images.clear();
                    self.agent_audio.clear();
                    self.status.clear();
                    self.start(Job::Work(A::ManageSubagent {
                        parent_session,
                        parent_run,
                        child_session: id,
                        child_run,
                        message: Some(prompt),
                    }));
                } else {
                    self.notice =
                        "This subagent is no longer active. Continue from the parent task.".into();
                }
            } else if let Some(run) = active {
                if session::interrupted_run(run) {
                    self.notice = "Resume or discard the interrupted run first.".into();
                } else {
                    self.queue_agent(id, interrupt.then(|| text(&run["id"])), window, cx);
                }
            } else {
                if self.agent_busy() || self.model_operation.is_some() {
                    return;
                }
                self.status.clear();
                let images = self
                    .agent_images
                    .iter()
                    .map(|image| image.data_url.clone())
                    .collect();
                self.submit_agent_job(A::Run(id, prompt, images), window, cx);
                self.agent_scroll_to_bottom();
            }
        } else {
            self.submit_agent(window, cx);
        }
        cx.notify();
    }

    pub(super) fn agent_command_suggestions(&self, cx: &Context<Self>) -> Div {
        let value = self.fields.agent.read(cx).value().to_ascii_lowercase();
        row().gap(px(space::XS)).flex_wrap().children(completions(&value).map(|(name, detail)| {
            control(name, name, false, cx).tooltip(detail).on_click(cx.listener(
                move |view, _, window, cx| {
                    view.fill_agent_command(name, window, cx);
                },
            ))
        }))
    }
}
