pub(crate) mod requests;
mod commands;
mod editor;
pub(crate) use editor::Editor;

use crate::*;
use crate::workspace::Action as A;
use crate::panels::{entries, heading_role};

pub(super) fn render(view: &Desktop, pane: Div, _window: &Window, cx: &Context<Desktop>) -> Div {
    match &view.page {
        Page::Agents => pane.child(view.workspace_scroll().child(view.new_agent(cx))),
        Page::Zots => pane.child(view.workspace_scroll().child(view.zots_workspace(cx))),
        Page::Agent(_) => pane.child(view.workspace_panel(cx, |body| view.agents_panel(body, cx)))
            .child(view.agent_composer(cx)),
        _ => unreachable!(),
    }
}

impl Desktop {
    pub(crate) fn queue_agent(
        &mut self,
        key: String,
        interrupt: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let p = self.fields.agent.read(cx).value().trim().to_string();
        if self.busy || p.is_empty() {
            return;
        }
        let q = self.followups.entry(key.clone()).or_default();
        if let Some(run_id) = interrupt {
            q.push_front((uuid::Uuid::new_v4(), p));
            self.start(Job::Work(A::CancelRun(key, run_id)))
        } else {
            q.push_back((uuid::Uuid::new_v4(), p))
        }
        self.fields.agent.update(cx, |s, cx| s.set_value("", w, cx));
        cx.notify()
    }

    fn agents_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        let rows = entries(&self.panel["data"]);
        if let Page::Agent(id) = &self.page {
            body = body.child(
                row()
                    .justify_between()
                    .gap_2()
                    .child(task("back", "All sessions", A::Visit(Page::Agents), cx))
                    .child(
                        row()
                            .gap_2()
                            .child(task(
                                "compact-agent",
                                "Compact context",
                                A::CompactAgent(id.clone()),
                                cx,
                            ))
                            .child(task(
                                "delete-agent",
                                "Delete session",
                                A::DeleteAgent(id.clone()),
                                cx,
                            )),
                    ),
            );
            body = body.child(self.agent_session_options(id, cx));
            if let Some(editor) = self.agent_editor_panel(cx) {
                body = body.child(editor);
            }
            for (i, run) in entries(&data["runs"]).iter().enumerate() {
                let status = text(&run["status"]);
                if run["canResume"] == true {
                    body = body.child(task(
                        ("resume", i),
                        "Resume run",
                        A::Resume(id.clone(), text(&run["id"])),
                        cx,
                    ));
                }
                if let Some(approval_id) = run["approvalId"].as_str()
                    && let Some(approval) = data["approvals"].get(approval_id)
                {
                    let cmd_preview = approval["arguments"]["command"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            serde_json::to_string_pretty(&approval["arguments"])
                                .unwrap_or_else(|_| approval["arguments"].to_string())
                        });
                    body = body.child(
                        card(cx, 10.)
                            .p_3()
                            .border_color(cx.theme().primary.opacity(0.5))
                            .bg(cx.theme().primary.opacity(0.06))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(heading("Approval required"))
                            .child(text(&approval["summary"]))
                            .child(caption(
                                format!(
                                    "Host: {} · Risk: {}",
                                    approval["execution_location"],
                                    text(&approval["risk"])
                                ),
                                cx,
                            ))
                            .child(
                                card(cx, 6.)
                                    .p_2()
                                    .text_size(px(12.))
                                    .text_color(cx.theme().secondary_foreground)
                                    .child(cmd_preview),
                            )
                            .child(
                                row()
                                    .gap_2()
                                    .child(task(
                                        ("decision-deny", i),
                                        "Deny",
                                        A::Decide(
                                            id.clone(),
                                            text(&run["id"]),
                                            approval.clone(),
                                            false,
                                            "once",
                                        ),
                                        cx,
                                    ))
                                    .child(task(
                                        ("decision-session", i),
                                        "Allow for session",
                                        A::Decide(
                                            id.clone(),
                                            text(&run["id"]),
                                            approval.clone(),
                                            true,
                                            "session",
                                        ),
                                        cx,
                                    ))
                                    .child(
                                        task(
                                            ("decision-once", i),
                                            "Allow once",
                                            A::Decide(
                                                id.clone(),
                                                text(&run["id"]),
                                                approval.clone(),
                                                true,
                                                "once",
                                            ),
                                            cx,
                                        )
                                        .primary(),
                                    ),
                            ),
                    );
                }
                if matches!(status.as_str(), "running" | "awaiting-approval") {
                    body = body.child(
                        row()
                            .gap_2()
                            .child(
                                caption(status, cx)
                                    .rounded(px(4.))
                                    .bg(cx.theme().accent)
                                    .text_color(cx.theme().primary)
                                    .px_2()
                                    .py(px(2.)),
                            )
                            .child(task(
                                ("cancel", i),
                                "Cancel run",
                                A::CancelRun(id.clone(), text(&run["id"])),
                                cx,
                            )),
                    );
                } else if let Some(error) = run["error"].as_str() {
                    body = body.child(notice(error, cx))
                }
            }
            for (mi, msg) in rows.iter().enumerate() {
                let role = text(&msg["role"]);
                let content = {
                    let c = text(&msg["payload"]["content"]);
                    if c.is_empty() {
                        text(&msg["payload"]["text"])
                    } else {
                        c
                    }
                };
                if role == "tool" {
                    let tool_name = text(&msg["payload"]["tool_name"]);
                    let preview: String = content.chars().take(900).collect();
                    body = body.child(
                        card(cx, 8.)
                            .p_3()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                row()
                                    .gap_2()
                                    .child(
                                        Icon::new(Glyph::Wrench)
                                            .small()
                                            .text_color(cx.theme().primary),
                                    )
                                    .child(caption(
                                        if tool_name.is_empty() {
                                            "Tool output".into()
                                        } else {
                                            tool_name
                                        },
                                        cx,
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(cx.theme().secondary_foreground)
                                    .child(preview),
                            ),
                    );
                } else {
                    let user = role == "user";
                    let mut card_div =
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(heading_role(if role == "user" {
                                "You".into()
                            } else if role == "assistant" {
                                "Agent".into()
                            } else {
                                role
                            }));
                    if let Some(calls) = msg["payload"]["tool_calls"].as_array() {
                        for call in calls {
                            let name = text(&call["function"]["name"]);
                            let is_sub = name.contains("subagent");
                            card_div = card_div.child(
                                row()
                                    .gap_2()
                                    .child(
                                        Icon::new(if is_sub {
                                            Glyph::GitBranch
                                        } else {
                                            Glyph::Wrench
                                        })
                                        .small()
                                        .text_color(cx.theme().primary),
                                    )
                                    .child(caption(
                                        format!(
                                            "{} {}",
                                            name,
                                            text(&call["function"]["arguments"])
                                                .chars()
                                                .take(120)
                                                .collect::<String>()
                                        ),
                                        cx,
                                    )),
                            );
                        }
                    }
                    if !content.is_empty() {
                        card_div = card_div.child(markdown(("agent-msg", mi), &content));
                    }
                    body = body.child(
                        row()
                            .items_start()
                            .gap_3()
                            .py_2()
                            .child(avatar(user, cx))
                            .child(card_div),
                    );
                }
            }
            for (index, output) in entries(&data["tool_executions"]).iter().enumerate() {
                if let Some(artifact) = output["artifact_id"].as_str() {
                    let artifact = artifact.to_owned();
                    body = body.child(
                        control(
                            ("agent-artifact", index),
                            format!("Full output · {}", text(&output["tool"])),
                            false,
                            cx,
                        )
                        .on_click(cx.listener(move |v, _, window, cx| {
                            v.open_agent_artifact(artifact.clone(), window, cx);
                        })),
                    );
                }
            }
            if let Some(q) = self.followups.get(id).filter(|q| !q.is_empty()) {
                if self.paused_queues.contains(id) {
                    let key = id.clone();
                    body = body
                        .child("Send was interrupted. Check the transcript before retrying.")
                        .child(control("resume-queue", "Retry queue", false, cx).on_click(
                            cx.listener(move |v, _, _, cx| {
                                if !v.busy {
                                    v.paused_queues.remove(&key);
                                    v.start(Job::Work(A::Visit(Page::Agent(key.clone()))));
                                    cx.notify()
                                }
                            }),
                        ));
                }
                let k = id.clone();
                body =
                    body.child(format!("{} queued · Sends in the background", q.len()))
                        .child(control("clear-queue", "Clear queue", false, cx).on_click(
                            cx.listener(move |v, _, _, cx| {
                                if v.busy {
                                    return;
                                }
                                v.paused_queues.remove(&k);
                                if let Some((_, task)) = v.queued_in_flight.remove(&k) {
                                    task.abort();
                                }
                                v.followups.remove(&k);
                                cx.notify()
                            }),
                        ));
            }
        }
        body
    }

    fn agent_composer(&self, cx: &Context<Self>) -> Div {
        let active = entries(&self.panel["runs"])
            .iter()
            .find(|r| session::active_run(r));
        let mut actions = row().gap_2().child(
            icon_button("dictate-task", Glyph::Mic, "Dictate follow-up").on_click(cx.listener(
                |v, _, _, cx| {
                    v.start(Job::Work(A::Dictate(TranscriptTarget::Agent)));
                    cx.notify()
                },
            )),
        );
        if active.is_some() {
            for interrupt in [true, false] {
                let label = if interrupt {
                    "Interrupt and send"
                } else {
                    "Queue follow-up"
                };
                actions = actions.child(control(label, label, !interrupt, cx).on_click(
                    cx.listener(move |v, _, w, cx| v.send_agent_input(interrupt, w, cx)),
                ));
            }
        } else {
            actions = actions.child(control("continue-agent", "Continue", true, cx)
                .disabled(self.busy || self.agent_options_pending())
                .on_click(cx.listener(|v, _, window, cx| v.send_agent_input(false, window, cx))));
        }
        row().justify_center().px_4().pb_4().flex_shrink_0().child(
            section_card(cx)
                .w_full()
                .max_w(px(820.))
                .border_color(cx.theme().input)
                .p_3()
                .child(Input::new(&self.fields.agent).appearance(false).bordered(false))
                .child(self.agent_command_suggestions(cx))
                .child(actions),
        )
    }

    pub(crate) fn submit_agent(&mut self, cx: &mut Context<Self>) {
        let task = self.fields.agent.read(cx).value().trim().to_owned();
        if !self.busy && !self.agent_options_pending() && !task.is_empty() && !self.model.is_empty() {
            self.start(Job::Work(A::CreateAgent(
                self.model.clone(),
                task,
                self.fields.folder.read(cx).value().trim().to_owned(),
                self.fields.agent_settings.clone(),
            )));
            cx.notify()
        }
    }

    fn new_agent(&self, cx: &Context<Self>) -> Div {
        let settings = &self.fields.agent_settings;
        let mode = control(
            "runtime",
            if settings.powerful {
                "Powerful"
            } else {
                "Default"
            },
            false,
            cx,
        )
        .tooltip("Toggle powerful runtime")
        .disabled(self.busy || self.agent_options_pending())
        .toggled(settings.powerful)
        .on_click(cx.listener(|v, _, _, cx| {
            let s = &mut v.fields.agent_settings;
            s.powerful = !s.powerful;
            s.enabled_tools = None;
            v.agent_editor = Editor::default();
            cx.notify()
        }));
        let mut perm_row = row().gap_2().flex_wrap();
        for (idx, (mode_id, label)) in editor::PERMISSIONS.into_iter().enumerate() {
            perm_row = perm_row.child(
                control(
                    ("perm-mode", idx),
                    label,
                    settings.permission_mode == mode_id,
                    cx,
                )
                .disabled(self.busy || mode_id == "skip-permissions")
                .when(mode_id == "skip-permissions", |button| button.tooltip(
                    "This mode needs an elevated-permission confirmation that this client does not support."
                ))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.fields.agent_settings.permission_mode = mode_id;
                    cx.notify();
                })),
            );
        }
        let tree = control("worktree", match settings.worktree {
            None => "Worktree · Auto",
            Some(true) => "Worktree · Isolated",
            Some(false) => "Worktree · Source",
        }, settings.worktree == Some(true), cx)
            .tooltip("Auto isolates Git folders. Click to cycle automatic, isolated, and source checkout.")
            .on_click(cx.listener(|v, _, _, cx| {
                let s = &mut v.fields.agent_settings;
                s.worktree = match s.worktree {
                    None => Some(true),
                    Some(true) => Some(false),
                    Some(false) => None,
                };
                cx.notify()
            }));
        let local_host = self.hosts.current.is_none();
        let browse = control("browse-folder", "Browse…", false, cx).on_click(cx.listener(
            |_v, _, window, cx| {
                let picker = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: None,
                });
                cx.spawn_in(window, async move |this, cx| {
                    if let Ok(Ok(Some(paths))) = picker.await
                        && let Some(dir) = paths.into_iter().next()
                    {
                        let _ = this.update_in(cx, |v, window, cx| {
                            v.fields.folder.update(cx, |s, cx| {
                                s.set_value(dir.display().to_string(), window, cx)
                            });
                            cx.notify();
                        });
                    }
                })
                .detach();
            },
        ));
        let settings = section_card(cx)
            .w_full()
            .max_w(px(820.))
            .gap(px(space::SM))
            .flex_shrink_0()
            .child(heading("Task workspace"))
            .child(
                row()
                    .gap(px(space::SM))
                    .flex_wrap()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.fields.folder).small()),
                    )
                    .when(local_host, |r| r.child(browse))
            )
            .child(
                row().gap(px(space::SM)).flex_wrap()
                    .child(tree)
                    .child(mode)
                    .child(control("new-agent-prompt", "System prompt", false, cx)
                        .disabled(self.busy || self.agent_options_pending())
                        .on_click(cx.listener(|v, _, window, cx| v.open_agent_prompt(window, cx))))
                    .child(control("new-agent-tools", "Session tools", false, cx)
                        .disabled(self.busy || self.agent_options_pending())
                        .on_click(cx.listener(|v, _, window, cx| v.open_agent_tools(window, cx)))),
            )
            .child(perm_row);
        let mut prompts = row().justify_center().flex_wrap().gap_2().mt_2();
        for (i, (title, prompt, needs_source)) in [
            (
                "Explore the repository",
                "Summarize this repository: layout, build commands, and test entry points.",
                false,
            ),
            ("Run the tests", "Run the test suite and report what fails.", false),
            (
                "Review my changes",
                "Show me the uncommitted changes and explain them.",
                true,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            prompts = prompts.child(control(("agent-suggestion", i), title, false, cx).on_click(
                cx.listener(move |v, _, w, cx| {
                    if needs_source && v.fields.agent_settings.worktree.is_none() {
                        v.fields.agent_settings.worktree = Some(false);
                    }
                    v.fields
                        .agent
                        .update(cx, |s, cx| s.set_value(prompt, w, cx));
                    v.fields.agent.read(cx).focus_handle(cx).focus(w, cx);
                }),
            ));
        }
        let folder = self.fields.folder.read(cx).value();
        let location = if folder.trim().is_empty() {
            "a folder you choose"
        } else {
            folder.trim()
        };
        let disabled = self.busy
            || self.agent_options_pending()
            || self.model.is_empty()
            || self.fields.agent.read(cx).value().trim().is_empty();
        let run = control("run-agent", "Run", true, cx)
            .icon(Glyph::ArrowUp)
            .disabled(disabled)
            .when(disabled, |b| {
                b.bg(cx.theme().muted)
                    .text_color(cx.theme().muted_foreground)
            })
            .on_click(cx.listener(|v, _, window, cx| {
                v.send_agent_input(false, window, cx);
            }));
        column()
            .w_full()
            .h_full()
            .child(row().justify_center().p(px(space::LG)).child(settings))
            .when_some(self.agent_editor_panel(cx), |body, panel| {
                body.child(row().justify_center().px(px(space::LG)).child(
                    div().w_full().max_w(px(820.)).child(panel),
                ))
            })
            .child(
                column()
                    .flex_1()
                    .min_h(px(210.))
                    .px_4()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(
                        row()
                            .justify_center()
                            .size(px(54.))
                            .rounded(px(radius::CARD))
                            .bg(cx.theme().accent)
                            .text_color(cx.theme().primary)
                            .text_size(px(type_scale::TITLE))
                            .font_weight(FontWeight::BOLD)
                            .child(">_"),
                    )
                    .child(page_title("Give the agent a task"))
                    .child(
                        div()
                            .max_w_full()
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!(
                                "It can read, edit, and run commands in {location}."
                            )),
                    )
                    .when(self.model.is_empty(), |d| {
                        d.child(row().justify_center().child(
                            control("agent-choose-model", "Choose a model", true, cx).on_click(
                                cx.listener(|v, _, w, cx| v.show_picker(Picker::Models, w, cx)),
                            ),
                        ))
                    })
                    .child(prompts),
            )
            .child(
                row().justify_center().px_4().pb_4().child(
                    card(cx, radius::CARD)
                        .border_color(cx.theme().input)
                        .p(px(space::MD))
                        .flex()
                        .gap_2()
                        .w_full()
                        .max_w(px(820.))
                        .flex_col()
                        .items_start()
                        .child(
                            div().w_full().child(
                                Input::new(&self.fields.agent)
                                    .appearance(false)
                                    .bordered(false),
                            ),
                        )
                        .child(self.agent_command_suggestions(cx))
                        .child(
                            row()
                                .w_full()
                                .gap_2()
                                .child(div().flex_1().min_w_0().child(self.model_button(cx)))
                                .child(
                                    icon_button("dictate-task", Glyph::Mic, "Dictate task")
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            v.start(Job::Work(A::Dictate(TranscriptTarget::Agent)));
                                            cx.notify()
                                        })),
                                )
                                .child(run),
                        ),
                ),
            )
    }
}
