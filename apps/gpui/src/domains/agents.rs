pub(crate) mod requests;
mod commands;
mod editor;
pub(crate) use editor::Editor;

use crate::*;
use crate::workspace::Action as A;
use crate::panels::{entries, heading_role};
use gpui_kit::component::scroll::ScrollableElement as _;
use std::collections::HashSet;

const WORKSPACE_WIDTH: f32 = 820.;

pub(super) fn render(view: &Desktop, pane: Div, window: &Window, cx: &Context<Desktop>) -> Div {
    match &view.page {
        Page::Agents => pane.child(view.workspace_scroll().child(view.new_agent(cx))),
        Page::Zots => pane.child(view.workspace_scroll().child(view.zots_workspace(window, cx))),
        Page::Agent(id) => pane.child(view.agent_header(id, cx))
            .child(view.workspace_scroll().child(view.agents_panel(
                column().id("agent-timeline").w_full().max_w(px(WORKSPACE_WIDTH)).p(px(space::LG)).gap(px(space::MD)).flex_shrink_0(), cx,
            )))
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

    fn agent_header(&self, id: &str, cx: &Context<Self>) -> Div {
        let active = entries(&self.panel["runs"]).iter().any(session::occupied_run);
        let has_messages = !entries(&self.panel["data"]).is_empty();
        let delete_id = id.to_owned();
        let sandbox = &self.panel["sandbox"];
        let unsandboxed = sandbox["isolated"] == false && sandbox["sandboxed_execution"] != true;
        row().justify_center().px(px(space::LG)).pt(px(space::LG)).flex_shrink_0().child(
            section_card(cx).w_full().max_w(px(WORKSPACE_WIDTH)).gap(px(space::SM))
                .child(row().flex_wrap().gap(px(space::SM))
                    .child(
                        task("back", "New task", A::Visit(Page::Agents), cx)
                            .disabled(self.busy || active)
                            .tooltip("Stop the running task before starting a new task."),
                    )
                    .child(div().flex_1())
                    .when(has_messages, |r| r.child(
                        task("compact-agent", "Compact context", A::CompactAgent(id.to_owned()), cx)
                            .disabled(self.busy || active)
                    ))
                    .child(
                        control("delete-agent", "Delete session", false, cx)
                            .danger()
                            .disabled(self.busy || active)
                            .tooltip("Stop the running task before deleting this session.")
                            .on_click(cx.listener(move |v, _, window, cx| {
                                v.confirm_delete_agent(delete_id.clone(), window, cx);
                            })),
                    ))
                .when(unsandboxed, |c| {
                    c.child(
                        row()
                            .gap_2()
                            .px_3()
                            .py_2()
                            .rounded(px(8.))
                            .bg(cx.theme().warning.opacity(0.10))
                            .border_1()
                            .border_color(cx.theme().warning.opacity(0.32))
                            .child(Icon::new(Glyph::TriangleAlert).small().text_color(cx.theme().warning))
                            .child(caption(
                                "This host has no OS sandbox. Commands run unsandboxed with your privileges and ask first.",
                                cx,
                            )),
                    )
                })
                .child(self.agent_session_options(id, cx)),
        )
    }

    pub(crate) fn confirm_delete_agent(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let worktree = self.panel["session"]["runtime_metadata"]["worktree"].clone();
        let message = if worktree.is_object() {
            format!(
                "This task uses a managed worktree{} at {}. Deleting it removes the worktree and discards unapplied changes. This cannot be undone.",
                worktree["branch"]
                    .as_str()
                    .filter(|branch| !branch.is_empty())
                    .map(|branch| format!(" on branch {branch}"))
                    .unwrap_or_default(),
                text(&worktree["path"])
            )
        } else {
            "Delete this task and its transcript? This cannot be undone.".to_owned()
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            "Delete session?",
            Some(&message),
            &[
                PromptButton::Cancel("Cancel".into()),
                PromptButton::Other("Delete session".into()),
            ],
            cx,
        );
        let discard = worktree.is_object();
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update_in(cx, |v, _, cx| {
                    if !v.busy {
                        v.start(Job::Work(A::DeleteAgent(id.clone(), discard)));
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn agent_approval_card(
        &self,
        session_id: &str,
        run_id: &str,
        approval: &Value,
        index: usize,
        cx: &Context<Self>,
    ) -> Div {
        let host = approval["environment"] == "host"
            || approval["elevation"]["requested_host_execution"] == true;
        let computer = approval["tool"] == "computer_use";
        let tint = if host { cx.theme().danger } else { cx.theme().warning };
        let location = &approval["execution_location"];
        let elevation = &approval["elevation"];
        let paths = entries(&elevation["requested_filesystem_paths"])
            .iter()
            .map(|entry| {
                format!(
                    "{} ({})",
                    text(&entry["path"]),
                    if entry["write"] == true { "write" } else { "read" }
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let environment = if host {
            "Host — no sandbox, full user privileges".to_owned()
        } else {
            format!("Sandbox · {}", text(&approval["sandbox"]["backend"]))
        };
        let facts = [
            (
                "Tool",
                format!(
                    "{} · {}",
                    text(&approval["tool"]).replace('_', " "),
                    text(&approval["risk"])
                ),
            ),
            ("Environment", environment),
            (
                "Runs on",
                format!(
                    "{} · {}/{} · daemon {}",
                    text(&location["daemon_display_name"]),
                    text(&location["platform"]),
                    text(&location["arch"]),
                    text(&location["daemon_instance_id"])
                ),
            ),
            (
                "Filesystem",
                if paths.is_empty() {
                    "Inside the workspace only".into()
                } else {
                    paths
                },
            ),
            (
                "Network",
                if elevation["requested_network_access"] == true {
                    "Outbound access requested".into()
                } else {
                    "Blocked".into()
                },
            ),
            (
                "Host execution",
                if elevation["requested_host_execution"] == true {
                    "Yes".into()
                } else {
                    "No".into()
                },
            ),
        ];
        let decide_session = session_id.to_owned();
        let decide_run = run_id.to_owned();
        let decide_approval = approval.clone();
        let mut card_div = card(cx, radius::CARD)
            .p_3()
            .flex()
            .flex_col()
            .gap_3()
            .bg(tint.opacity(0.08))
            .border_color(tint.opacity(0.42));
        card_div = card_div
            .child(
                row()
                    .gap_2()
                    .child(Icon::new(Glyph::TriangleAlert).small().text_color(tint))
                    .child(
                        column()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(text(&approval["summary"])),
                            )
                            .when(
                                elevation["reason"].as_str().is_some_and(|r| !r.is_empty()),
                                |c| c.child(caption(text(&elevation["reason"]), cx)),
                            ),
                    ),
            );
        for (label, value) in facts {
            card_div = card_div.child(
                row()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .w(px(98.))
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .text_color(cx.theme().muted_foreground)
                            .child(label),
                    )
                    .child(div().flex_1().min_w_0().text_size(px(12.)).child(value)),
            );
        }
        if let Some(command) = elevation["proposed_command"].as_str().filter(|c| !c.is_empty()) {
            card_div = card_div.child(
                div()
                    .rounded(px(7.))
                    .bg(cx.theme().background.opacity(0.6))
                    .p_2()
                    .font_family("monospace")
                    .text_size(px(11.))
                    .child(command.to_owned()),
            );
        }
        if approval["sandbox"]["isolated"] == false {
            card_div = card_div.child(
                row()
                    .gap_2()
                    .child(Icon::new(Glyph::TriangleAlert).small().text_color(tint))
                    .child(caption(text(&approval["sandbox"]["detail"]), cx)),
            );
        }
        card_div = card_div.child(crate::ember::field(&self.fields.agent_note, cx));
        let mut actions = row().gap_2().flex_wrap().child(
            control(("decision-deny", index), "Deny", false, cx)
                .danger()
                .disabled(self.busy)
                .on_click(cx.listener({
                    let session = decide_session.clone();
                    let run = decide_run.clone();
                    let approval = decide_approval.clone();
                    move |v, _, _, cx| {
                        let note = v.fields.agent_note.read(cx).value().trim().to_owned();
                        let note = (!note.is_empty()).then_some(note);
                        v.start(Job::Work(A::Decide(
                            session.clone(),
                            run.clone(),
                            approval.clone(),
                            false,
                            "once",
                            note,
                        )));
                        cx.notify();
                    }
                })),
        );
        actions = actions.child(div().flex_1());
        if approval["allow_session_scope"] == true {
            actions = actions.child(
                control(
                    ("decision-session", index),
                    if computer {
                        "Allow for this session"
                    } else {
                        "Allow for session"
                    },
                    false,
                    cx,
                )
                .disabled(self.busy)
                .on_click(cx.listener({
                    let session = decide_session.clone();
                    let run = decide_run.clone();
                    let approval = decide_approval.clone();
                    move |v, _, _, cx| {
                        v.start(Job::Work(A::Decide(
                            session.clone(),
                            run.clone(),
                            approval.clone(),
                            true,
                            "session",
                            None,
                        )));
                        cx.notify();
                    }
                })),
            );
        }
        actions = actions.child(
            control(
                ("decision-once", index),
                if computer {
                    "Allow this action"
                } else {
                    "Allow once"
                },
                true,
                cx,
            )
            .disabled(self.busy)
            .on_click(cx.listener({
                let session = decide_session.clone();
                let run = decide_run.clone();
                let approval = decide_approval.clone();
                move |v, _, _, cx| {
                    v.start(Job::Work(A::Decide(
                        session.clone(),
                        run.clone(),
                        approval.clone(),
                        true,
                        "once",
                        None,
                    )));
                    cx.notify();
                }
            })),
        );
        card_div.child(actions)
    }

    fn agents_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        let rows = entries(&data["data"]);
        let outputs = entries(&data["tool_executions"]);
        if let Page::Agent(id) = &self.page {
            if let Some(editor) = self.agent_editor_panel(cx) {
                body = body.child(editor);
            }
            let mut live = column().gap(px(space::SM));
            for (i, run) in entries(&data["runs"]).iter().enumerate() {
                let status = text(&run["status"]);
                let interrupted = session::interrupted_run(run);
                if interrupted && run["canResume"] == true {
                    live = live.child(task(
                        ("resume", i),
                        "Resume run",
                        A::Resume(id.clone(), text(&run["id"])),
                        cx,
                    ));
                }
                if let Some(approval_id) = run["approvalId"].as_str()
                    && run["status"] == "awaiting-approval"
                    && let Some(approval) = data["approvals"].get(approval_id)
                {
                    live = live.child(self.agent_approval_card(id, &text(&run["id"]), approval, i, cx));
                }
                if session::occupied_run(run) {
                    let cancel_session = id.clone();
                    let cancel_run = text(&run["id"]);
                    live = live.child(
                        row()
                            .gap_2()
                            .child(
                                        caption(if interrupted { "Interrupted" } else if status == "running" { "Running" } else { "Waiting for approval" }, cx)
                                    .rounded(px(4.))
                                    .bg(cx.theme().accent)
                                    .text_color(cx.theme().primary)
                                    .px_2()
                                    .py(px(2.)),
                            )
                            .child(
                                control(
                                    ("cancel", i),
                                    if interrupted { "Discard run" } else { "Stop run" },
                                    false,
                                    cx,
                                )
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(queue) = v.followups.get_mut(&cancel_session) {
                                        queue.clear();
                                    }
                                    v.paused_queues.remove(&cancel_session);
                                    v.start(Job::Work(A::CancelRun(
                                        cancel_session.clone(),
                                        cancel_run.clone(),
                                    )));
                                    cx.notify();
                                })),
                            ),
                    );
                }
                if !session::active_run(run) && let Some(error) = run["error"].as_str() {
                    live = live.child(notice(error, cx))
                }
            }
            let mut placed_outputs = HashSet::new();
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
                if content == "null" || content == "undefined" {
                    continue;
                }
                if role == "system" {
                    body = body.child(
                        row()
                            .w_full()
                            .justify_center()
                            .gap_2()
                            .py_2()
                            .child(Icon::new(Glyph::Box).small().text_color(cx.theme().muted_foreground))
                            .child(caption(
                                if content.is_empty() {
                                    "Context compacted".to_owned()
                                } else {
                                    content
                                },
                                cx,
                            )),
                    );
                    continue;
                }
                if role == "tool" {
                    let (call_id, tool_name, preview) = tool_result(&msg["payload"], &content);
                    if let Some((index, output)) = next_tool_execution(outputs, call_id, &placed_outputs) {
                        placed_outputs.insert(index);
                        body = body.child(self.agent_tool_card(index, output, preview, cx));
                        continue;
                    }
                    let preview: String = preview.chars().take(900).collect();
                    body = body.child(
                        card(cx, radius::GROUP)
                            .p(px(space::MD))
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
                                        tool_name.to_owned(),
                                        cx,
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(type_scale::LABEL))
                                    .text_color(cx.theme().secondary_foreground)
                                    .child(preview),
                            ),
                    );
                } else {
                    let user = role == "user";
                    let reasoning = text(&msg["payload"]["reasoning"]);
                    let has_calls = msg["payload"]["tool_calls"].as_array().is_some_and(|a| !a.is_empty());
                    if !user && content.trim().is_empty() && reasoning.trim().is_empty() && !has_calls {
                        continue;
                    }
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
                    if !reasoning.trim().is_empty() {
                        card_div = card_div.child(
                            card(cx, radius::GROUP)
                                .p_2()
                                .child(caption("Reasoning", cx))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(cx.theme().muted_foreground)
                                        .child(reasoning),
                                ),
                        );
                    }
                    if let Some(calls) = msg["payload"]["tool_calls"].as_array() {
                        for call in calls {
                            if next_tool_execution(outputs, call["id"].as_str(), &placed_outputs).is_some() {
                                continue;
                            }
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
                    if let Some(error) = msg["payload"]["error"].as_str().filter(|e| !e.is_empty()) {
                        card_div = card_div.child(crate::ember::notice_kind(
                            error.to_owned(),
                            crate::ember::NoticeKind::Error,
                            cx,
                        ));
                    }
                    body = body.child(row()
                            .items_start()
                            .gap(px(space::MD))
                            .py(px(space::SM))
                            .when(user, |row| row.rounded(px(radius::CARD)).bg(cx.theme().muted).px(px(space::MD)))
                            .child(avatar(user, cx))
                            .child(card_div),
                    );
                }
            }
            for (index, output) in outputs.iter().enumerate() {
                if !placed_outputs.contains(&index) {
                    body = body.child(self.agent_tool_card(index, output, "", cx));
                }
            }
            if !self.agent_live_text.trim().is_empty()
                || !self.agent_live_reasoning.trim().is_empty()
                || self.agent_progress.is_some()
            {
                let mut live_card = card(cx, radius::CARD)
                    .p(px(space::MD))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        row()
                            .gap_2()
                            .child(Icon::new(Glyph::Bot).small().text_color(cx.theme().primary))
                            .child(div().font_weight(FontWeight::SEMIBOLD).child("Brazier"))
                            .child(crate::ember::spinner(cx))
                            .when_some(self.agent_progress.as_ref(), |r, progress| {
                                r.child(caption(progress.clone(), cx))
                            }),
                    );
                if !self.agent_live_reasoning.trim().is_empty() {
                    live_card = live_card.child(
                        card(cx, radius::GROUP)
                            .p_2()
                            .child(caption("Reasoning", cx))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(self.agent_live_reasoning.clone()),
                            ),
                    );
                }
                if !self.agent_live_text.trim().is_empty() {
                    live_card = live_card
                        .child(markdown("agent-live-stream", self.agent_live_text.trim()));
                }
                body = body.child(live_card);
            }
            if let Some(outcome) = self.agent_outcome.as_deref() {
                let is_error = !matches!(outcome, "Run completed");
                body = body.child(crate::ember::notice_kind(
                    outcome.to_owned(),
                    if is_error {
                        crate::ember::NoticeKind::Error
                    } else {
                        crate::ember::NoticeKind::Success
                    },
                    cx,
                ));
            }
            body = body.child(live);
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
                body = body.child(section_card(cx).gap(px(space::SM))
                        .child(caption(format!("{} queued · {}", q.len(), if self.agent_options_pending() {
                            "Waiting for session settings"
                        } else if entries(&self.panel["runs"]).iter().any(session::interrupted_run) {
                            "Resume or discard the interrupted run first"
                        } else {
                            "Sends when the session is available"
                        }), cx))
                        .children(q.iter().map(|(_, text)| div().text_size(px(type_scale::BODY)).child(text.clone())))
                        .child(control("clear-queue", "Clear queue", false, cx).on_click(
                            cx.listener(move |v, _, _, cx| {
                                if v.busy || v.queued_in_flight.contains_key(&k) {
                                    return;
                                }
                                v.paused_queues.remove(&k);
                                v.followups.remove(&k);
                                cx.notify()
                            }),
                        )));
            }
        }
        body
    }

    fn agent_tool_card(&self, index: usize, output: &Value, fallback: &str, cx: &Context<Self>) -> Div {
        let id = text(&output["id"]);
        let expanded = self.agent_editor.expanded_tool.as_ref() == Some(&id);
        let status = text(&output["status"]);
        let failed = matches!(status.as_str(), "failed" | "denied" | "rejected" | "error")
            || output["error"].as_str().is_some_and(|e| !e.is_empty());
        let running = matches!(status.as_str(), "running" | "reviewing" | "awaiting-approval" | "pending");
        let tint = if failed {
            cx.theme().danger
        } else if running {
            cx.theme().warning
        } else {
            cx.theme().primary
        };
        let preview: String = output["error"].as_str()
            .or_else(|| output["output_preview"].as_str())
            .unwrap_or(fallback).chars().take(4000).collect();
        let arguments = text(&output["arguments"]);
        let args_preview: String = arguments.chars().take(100).collect();
        let artifact = output["artifact_id"].as_str().map(str::to_owned);
        let truncated = output["truncated"] == true;
        let changed = entries(&output["changed_paths"]).iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
        let meta = ["environment", "status"].into_iter().filter_map(|key| output[key].as_str()).filter(|v| !v.is_empty()).collect::<Vec<_>>().join(" · ");
        let location = output["execution_location"]["daemon_display_name"].as_str().unwrap_or_default();
        let mut card_div = card(cx, 10.)
            .when(failed, |c| c.border_color(cx.theme().danger.opacity(0.4)))
            .flex()
            .flex_col()
            .gap_2()
            .p(px(space::SM))
            .child(crate::ember::button(("agent-tool-card", index)).ghost().w_full().cursor_pointer()
                .accessibility_label(format!("Toggle {} output", text(&output["tool"])))
                .child(row().w_full().gap(px(space::SM))
                    .when(running, |r| r.child(crate::ember::spinner(cx)))
                    .when(!running, |r| r.child(
                        Icon::new(if failed { Glyph::CircleAlert } else { Glyph::Wrench })
                            .small()
                            .text_color(tint)
                    ))
                    .child(
                        div()
                            .text_size(px(type_scale::BODY))
                            .font_weight(FontWeight::MEDIUM)
                            .child(output["tool"].as_str().unwrap_or("Tool output").to_owned()),
                    )
                    .when(!args_preview.is_empty() && args_preview != "{}", |r| {
                        r.child(
                            caption(args_preview, cx)
                                .max_w(px(280.))
                                .truncate(),
                        )
                    })
                    .child(div().flex_1())
                    .when(!meta.is_empty(), |r| r.child(caption(meta.clone(), cx)))
                    .child(Icon::new(if expanded { Glyph::ChevronDown } else { Glyph::ChevronRight }).small()))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.agent_editor.expanded_tool = (!expanded).then(|| id.clone());
                    cx.notify();
                })));
        if expanded {
            if !arguments.is_empty() && arguments != "{}" {
                card_div = card_div.child(
                    column().gap_1().child(caption("Arguments", cx)).child(
                        div()
                            .max_h(px(140.))
                            .overflow_y_scrollbar()
                            .rounded(px(6.))
                            .bg(cx.theme().background.opacity(0.55))
                            .p_2()
                            .font_family("monospace")
                            .text_size(px(11.))
                            .child(arguments),
                    ),
                );
            }
            if !preview.is_empty() {
                card_div = card_div.child(
                    column().gap_1().child(caption("Output", cx)).child(
                        div()
                            .max_h(px(260.))
                            .overflow_y_scrollbar()
                            .rounded(px(6.))
                            .bg(cx.theme().background.opacity(0.55))
                            .p_2()
                            .font_family("monospace")
                            .text_size(px(11.))
                            .when(failed, |d| d.text_color(cx.theme().danger))
                            .child(preview),
                    ),
                );
            }
            if let Some(detail) = output["sandbox"]["detail"].as_str().filter(|_| output["sandbox"]["isolated"] == false) {
                card_div = card_div.child(caption(detail.to_owned(), cx).text_color(cx.theme().warning));
            }
            if !changed.is_empty() {
                card_div = card_div.child(caption(format!("Changed: {changed}"), cx));
            }
            let mut meta_parts = Vec::new();
            if let Some(exit) = output["exit_code"].as_i64() {
                meta_parts.push(format!("exit {exit}"));
            }
            if let Some(ms) = output["duration_ms"].as_u64() {
                meta_parts.push(format!("{:.1}s", ms as f64 / 1000.));
            }
            if !location.is_empty() {
                meta_parts.push(format!("on {location}"));
            }
            if !meta_parts.is_empty() {
                card_div = card_div.child(caption(meta_parts.join(" · "), cx));
            }
            if let Some(artifact) = artifact.filter(|_| truncated) {
                card_div = card_div.child(
                    control(("agent-artifact", index), "Show full output", false, cx)
                        .on_click(cx.listener(move |v, _, window, cx| {
                            v.open_agent_artifact(artifact.clone(), window, cx);
                        })),
                );
            }
        }
        card_div
    }

    pub(crate) fn can_change_agent_model(&self) -> bool {
        !self.busy && !self.agent_options_pending()
            && !self.agent_dispatching()
            && !entries(&self.panel["runs"]).iter().any(session::occupied_run)
    }

    fn agent_dispatching(&self) -> bool {
        matches!(&self.page, Page::Agent(id) if self.queued_in_flight.contains_key(id))
    }

    fn agent_model_settings(&self, cx: &Context<Self>) -> Div {
        self.composer_trigger(Picker::Inference,
            icon_button("agent-model-settings", Glyph::SlidersHorizontal, "Inference settings")
                .disabled(!self.can_change_agent_model())
                .on_click(cx.listener(|v, _, w, cx| {
                    if v.can_change_agent_model() {
                        v.open_inference(w, cx);
                    }
                })))
    }

    fn agent_composer(&self, cx: &Context<Self>) -> Div {
        let active = entries(&self.panel["runs"])
            .iter()
            .find(|r| session::occupied_run(r));
        let ready = !self.busy
            && !self.agent_options_pending()
            && !self.agent_dispatching()
            && !self.fields.agent.read(cx).value().trim().is_empty();
        let mut actions = row().w_full().gap(px(space::SM)).flex_wrap()
            .child(self.composer_trigger(Picker::Models, self.model_button(cx)))
            .child(self.agent_model_settings(cx))
            .child(
            icon_button("dictate-task", Glyph::Mic, "Dictate follow-up").on_click(cx.listener(
                |v, _, _, cx| {
                    v.start(Job::Work(A::Dictate(TranscriptTarget::Agent)));
                    cx.notify()
                },
            )),
        ).child(div().flex_1());
        if active.is_some_and(session::interrupted_run) {
            actions = actions.child(caption("Resume or discard the interrupted run first.", cx));
        } else if active.is_some() {
            for interrupt in [true, false] {
                let label = if interrupt {
                    "Interrupt and send"
                } else {
                    "Queue follow-up"
                };
                actions = actions.child(control(label, label, !interrupt, cx).disabled(!ready).on_click(
                    cx.listener(move |v, _, w, cx| v.send_agent_input(interrupt, w, cx)),
                ));
            }
        } else {
            actions = actions.child(control("continue-agent", "Run", true, cx)
                .icon(Glyph::ArrowUp)
                .disabled(!ready)
                .on_click(cx.listener(|v, _, window, cx| v.send_agent_input(false, window, cx))));
        }
        self.agent_compose_box(actions, cx)
    }

    fn agent_compose_box(&self, actions: Div, cx: &Context<Self>) -> Div {
        row().justify_center().px(px(space::LG)).pb(px(space::LG)).flex_shrink_0()
            .child(section_card(cx)
                .w_full().max_w(px(WORKSPACE_WIDTH))
                .gap(px(space::SM)).border_color(cx.theme().input).p(px(space::MD))
                .child(Textarea::new(&self.fields.agent).appearance(false).bordered(false).p_0().min_h(px(44.)).text_size(px(type_scale::BODY)).line_height(relative(1.5)))
                .child(self.agent_command_suggestions(cx))
                .child(actions))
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
                .disabled(
                    self.busy
                        || (mode_id == "skip-permissions" && !self.can_skip_agent_permissions())
                        || (mode_id == "sandbox-only"
                            && self.panel["sandbox"]["sandboxed_execution"] != true),
                )
                .when(mode_id == "skip-permissions", |button| button.tooltip(
                    editor::SKIP_PERMISSIONS_WARNING
                ))
                .when(mode_id == "sandbox-only", |button| button.tooltip(
                    if self.panel["sandbox"]["sandboxed_execution"] == true {
                        "Run only inside the OS sandbox"
                    } else {
                        "No OS sandbox is available on this host"
                    }
                ))
                .on_click(cx.listener(move |v, _, window, cx| {
                    v.change_agent_permission(mode_id, window, cx);
                })),
            );
        }
        let tree = control("worktree", match settings.worktree {
            None => "Worktree · Auto",
            Some(true) => "Worktree · Isolated",
            Some(false) => "Worktree · Source",
        }, settings.worktree == Some(true), cx)
            .tooltip("Auto uses the folder’s last choice or isolates Git folders by default. Click to cycle automatic, isolated, and source checkout.")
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
            .max_w(px(WORKSPACE_WIDTH))
            .gap(px(space::SM))
            .flex_shrink_0()
            .child(row().gap(px(space::SM))
                .child(Icon::new(Glyph::Bot).small().text_color(cx.theme().primary))
                .child(heading("New task"))
                .child(div().flex_1())
                .child(caption(self.host_name(), cx)))
            .child(
                row()
                    .gap(px(space::SM))
                    .flex_wrap()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(crate::ember::field(&self.fields.folder, cx).small()),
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
                    div().w_full().max_w(px(WORKSPACE_WIDTH)).child(panel),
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
                self.agent_compose_box(
                            row()
                                .w_full()
                                .gap_2()
                                .child(div().flex_1().min_w_0().child(self.composer_trigger(Picker::Models, self.model_button(cx))))
                                .child(self.agent_model_settings(cx))
                                .child(
                                    icon_button("dictate-task", Glyph::Mic, "Dictate task")
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            v.start(Job::Work(A::Dictate(TranscriptTarget::Agent)));
                                            cx.notify()
                                        })),
                                )
                                .child(run),
                        cx,
                ),
            )
    }
}

fn tool_result<'a>(payload: &'a Value, content: &'a str) -> (Option<&'a str>, &'a str, &'a str) {
    let id = payload["toolCallId"].as_str().or_else(|| payload["tool_call_id"].as_str());
    let name = payload["tool"].as_str().or_else(|| payload["tool_name"].as_str())
        .filter(|name| !name.is_empty()).unwrap_or("Tool output");
    let output = payload["output"].as_str().unwrap_or(content);
    let denied = payload["isError"] == true
        && output.lines().next() == Some("The user denied this action.");
    (id.filter(|_| !denied), name, output)
}

fn next_tool_execution<'a>(
    outputs: &'a [Value],
    call_id: Option<&str>,
    placed: &HashSet<usize>,
) -> Option<(usize, &'a Value)> {
    let call_id = call_id?;
    outputs.iter().enumerate().find(|(index, output)| {
        !placed.contains(index) && output["tool_call_id"] == call_id
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn timeline_associates_outputs_with_their_tool_call_not_the_tool_name() {
        let outputs = [
            json!({"tool":"read_file","tool_call_id":"first"}),
            json!({"tool":"read_file","tool_call_id":"second","artifact_id":"artifact"}),
            json!({"tool":"read_file"}),
        ];
        let payload = json!({"role":"tool","tool":"read_file","toolCallId":"second","output":"file contents","isError":false});
        let (id, name, preview) = tool_result(&payload, "");
        assert_eq!((name, preview), ("read_file", "file contents"));
        let placed = HashSet::new();
        let (index, output) = next_tool_execution(&outputs, id, &placed).unwrap();
        assert_eq!(index, 1);
        assert_eq!(output["artifact_id"], "artifact");
        let legacy = json!({"tool_call_id":"first","tool_name":"read_file"});
        let (id, name, preview) = tool_result(&legacy, "legacy contents");
        assert_eq!((name, preview), ("read_file", "legacy contents"));
        assert_eq!(next_tool_execution(&outputs, id, &placed).unwrap().0, 0);
        assert!(next_tool_execution(&outputs, None, &placed).is_none());
    }

    #[::core::prelude::v1::test]
    fn timeline_consumes_executions_in_order_when_turns_reuse_tool_call_ids() {
        let outputs = [
            json!({"tool_call_id":"call_1","artifact_id":"first"}),
            json!({"tool_call_id":"call_2","artifact_id":"other"}),
            json!({"tool_call_id":"call_1","artifact_id":"second"}),
        ];
        let mut placed = HashSet::new();
        for (call_id, artifact) in [("call_1", "first"), ("call_1", "second"), ("call_2", "other")] {
            let (index, output) = next_tool_execution(&outputs, Some(call_id), &placed).unwrap();
            assert_eq!(output["artifact_id"], artifact);
            assert!(placed.insert(index));
        }
        assert!(next_tool_execution(&outputs, Some("call_1"), &placed).is_none());
    }

    #[::core::prelude::v1::test]
    fn denied_result_does_not_take_a_later_execution_with_the_same_call_id() {
        let outputs = [
            json!({"status":"denied"}),
            json!({"tool_call_id":"call_1","artifact_id":"completed-output"}),
        ];
        let mut placed = HashSet::new();
        let denied = json!({
            "role":"tool","tool":"shell_run","toolCallId":"call_1","isError":true,
            "output":"The user denied this action.\n\n[harness notice: repeated error]"
        });
        let (id, _, preview) = tool_result(&denied, "");
        assert!(next_tool_execution(&outputs, id, &placed).is_none());
        assert!(preview.starts_with("The user denied this action."));

        let completed = json!({
            "role":"tool","tool":"shell_run","toolCallId":"call_1","isError":false,
            "output":"The user denied this action."
        });
        let (id, _, _) = tool_result(&completed, "");
        let (index, output) = next_tool_execution(&outputs, id, &placed).unwrap();
        assert_eq!(output["artifact_id"], "completed-output");
        assert!(placed.insert(index));
        assert!(next_tool_execution(&outputs, id, &placed).is_none());
    }
}
