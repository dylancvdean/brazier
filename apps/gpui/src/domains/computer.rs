pub(super) mod requests;

use crate::*;
use crate::workspace::Action as A;
use crate::panels::{entries, form, heading_role};

pub(super) fn render(view: &Desktop, pane: Div, _window: &Window, cx: &Context<Desktop>) -> Div {
    pane.child(view.workspace_panel(cx, |body| match &view.page {
        Page::Control => view.control_panel(body, cx),
        Page::Computer => view.computer_panel(body, cx),
        Page::Steps(id) => view.steps_panel(body, id, cx),
        _ => unreachable!(),
    }))
}

impl Desktop {
    fn control_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        body = body.child(
            control("end-control", "Stop desktop control", true, cx).on_click(cx.listener(
                |v, _, _, cx| {
                    v.decision = None;
                    let _ = v.jobs.send(Job::Stop);
                    cx.notify()
                },
            )),
        );
        if self.decision.is_some() {
            body = body
                .child(text(&self.panel["goal"]))
                .child(caption(
                    format!("Execution host · {}", self.panel["location"]),
                    cx,
                ))
                .child(format_computer_action(&self.panel["action"], cx));
            if let Some((_, image)) = &self.preview {
                body = body.child(
                    img(image.clone())
                        .w_full()
                        .h(px(280.))
                        .flex_shrink_0()
                        .object_fit(ObjectFit::Contain),
                );
            }
            body=body.child("After approving, switch to the intended window within four seconds. The action uses the current screen and focus.");
            let mut line = row().gap_2();
            for (label, allow) in [("Deny and stop", false), ("Approve once", true)] {
                line = line.child(control(label, label, false, cx).on_click(cx.listener(
                    move |v, _, _, cx| {
                        if let Some(sender) = v.decision.take() {
                            let _ = sender.send(allow);
                        }
                        v.preview = None;
                        cx.notify()
                    },
                )));
            }
            body = body.child(line);
        }
        body
    }

    fn computer_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        let start_browser = form(
            &self.fields.browser,
            "Start session",
            |v, goal, _| A::StartBrowser(goal, v.model.clone()),
            cx,
        );
        let help = "Each suggestion sends a screenshot to the selected vision model. Review one step at a time.";
        body = body.child(
            section_card(cx)
                .child(heading("Supervised browser").mt_0())
                .child(
                    row()
                        .gap_2()
                        .child("Vision model")
                        .child(div().flex_1().min_w_0().child(self.model_button(cx))),
                )
                .child(caption(
                    format!("Execution host · {}", self.host_name()),
                    cx,
                ))
                .child(
                    div()
                        .text_color(cx.theme().secondary_foreground)
                        .child(help),
                )
                .child(start_browser),
        );
        let permissions = &data["permissions"];
        if permissions.is_object() {
            let start_desktop = form(
                &self.fields.desktop,
                "Start desktop task",
                |v, goal, _| A::Desktop(goal, v.model.clone()),
                cx,
            );
            let warning = "Your model receives screenshots of the whole desktop. Hide sensitive windows. Review each input. Esc stops the run. Limit of 12 steps or 10 minutes.";
            body = body.child(
                section_card(cx)
                    .child(heading("Control this desktop").mt_0())
                    .child(format!(
                        "Screen capture · {}    Input · {}",
                        text(&permissions["screen_capture"]),
                        text(&permissions["input_injection"])
                    ))
                    .child(text(&permissions["detail"]))
                    .child(task(
                        "permissions",
                        "Request OS permissions",
                        A::Permissions,
                        cx,
                    ))
                    .child(
                        div()
                            .rounded(px(8.))
                            .p_3()
                            .bg(cx.theme().accent)
                            .child(warning),
                    )
                    .child(start_desktop),
            );
        }
        let mut sessions = section_card(cx).child(heading("Computer sessions").mt_0());
        for (i, item) in entries(&data["sessions"]).iter().enumerate() {
            let id = text(&item["id"]);
            sessions = sessions.child(
                row()
                    .gap_2()
                    .justify_between()
                    .child(task(
                        ("session", i),
                        format!("{} · {}", text(&item["target"]), text(&item["title"])),
                        A::Visit(Page::Steps(id.clone())),
                        cx,
                    ))
                    .child(task(("stop", i), "Stop", A::StopComputer(id), cx)),
            );
        }
        if entries(&data["sessions"]).is_empty() {
            sessions = sessions.child("No saved sessions on this host.")
        };
        body.child(sessions)
    }

    fn steps_panel(&self, mut body: Stateful<Div>, id: &str, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        let session = &data["session"];
        body = body.child(
            row()
                .gap_2()
                .child(task(
                    "sessions",
                    "All sessions",
                    A::Visit(Page::Computer),
                    cx,
                ))
                .child(task(
                    "stop-session",
                    "Stop session",
                    A::StopComputer(id.to_owned()),
                    cx,
                )),
        );
        if session["target"] == "browser" && session["permission_mode"] == "ask" {
            body = body.child(format!(
                "{} · {} on {}",
                text(&session["title"]),
                text(&session["model_id"]),
                self.host
            ));
            if let Some((key, image)) = &self.preview
                && key == id
            {
                body = body.child(text(&data["url"])).child(
                    img(image.clone())
                        .w_full()
                        .h(px(320.))
                        .flex_shrink_0()
                        .object_fit(ObjectFit::Contain),
                );
            }
            if !data["proposal"].is_null() {
                body = body
                    .child(heading("Proposed step"))
                    .child(format_computer_action(&data["proposal"], cx));
            }
            let nav_id = id.to_owned();
            body = body.child(form(
                &self.fields.browser,
                "Navigate URL",
                move |_, url, _| {
                    A::Submit(
                        nav_id.clone(),
                        serde_json::json!({"action": "navigate", "url": url}),
                    )
                },
                cx,
            ));
            let pending = &data["pending"];
            if !pending.is_null() {
                body = body
                    .child(heading("Execution location"))
                    .child(pending["execution_location"].to_string())
                    .child(
                        row()
                            .gap_2()
                            .child(task(
                                "deny",
                                "Deny",
                                A::Review(id.to_owned(), pending.clone(), false),
                                cx,
                            ))
                            .child(task(
                                "approve",
                                "Approve once",
                                A::Review(id.to_owned(), pending.clone(), true),
                                cx,
                            )),
                    );
            } else {
                if !data["proposal"].is_null() {
                    body = body.child(task(
                        "submit",
                        "Submit step to host",
                        A::Submit(id.to_owned(), data["proposal"].clone()),
                        cx,
                    ));
                }
                body = body.child(task(
                    "suggest",
                    "Capture and suggest next step",
                    A::Suggest(id.to_owned()),
                    cx,
                ));
                let session_id = id.to_owned();
                body = body.child(form(
                    &self.fields.browser,
                    "Set new task",
                    move |_, goal, _| A::BrowserTask(session_id.clone(), goal),
                    cx,
                ));
            }
        }
        body = body.child(heading("History"));
        for step in entries(&data["steps"]) {
            body = body
                .child(heading_role(text(&step["role"])))
                .child(text(&step["content"]))
                .child(text(&step["result"]["message"]))
        }
        body
    }
}

fn format_computer_action(action: &Value, cx: &App) -> Div {
    let kind = action["action"]
        .as_str()
        .or_else(|| action["type"].as_str())
        .unwrap_or("action");
    let mut details = Vec::new();
    if let Some(url) = action["url"].as_str() {
        details.push(format!("URL: {url}"));
    }
    if let (Some(x), Some(y)) = (action["x"].as_f64(), action["y"].as_f64()) {
        details.push(format!("Position: ({x:.0}, {y:.0})"));
    }
    if let Some(t) = action["text"].as_str() {
        details.push(format!("Text: \"{t}\""));
    }
    if let Some(key) = action["key"].as_str() {
        details.push(format!("Key: {key}"));
    }
    if let Some(reason) = action["reason"]
        .as_str()
        .or_else(|| action["thought"].as_str())
    {
        details.push(reason.to_owned());
    }
    let summary = if details.is_empty() {
        serde_json::to_string_pretty(action).unwrap_or_else(|_| action.to_string())
    } else {
        details.join("\n")
    };
    card(cx, 9.)
        .p_3()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            row().gap_2().child(
                caption(kind.to_uppercase(), cx)
                    .rounded(px(4.))
                    .bg(cx.theme().accent)
                    .text_color(cx.theme().primary)
                    .px_2()
                    .py(px(2.)),
            ),
        )
        .child(
            div()
                .text_size(px(12.5))
                .text_color(cx.theme().secondary_foreground)
                .child(summary),
        )
}
