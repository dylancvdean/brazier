use super::*;
use crate::daemon::{Daemon, checked};
use crate::workspace::{AGENTS, segment as path_segment};
use anyhow::Result;
use reqwest::Method;
use serde_json::json;
use std::{future::Future, sync::Arc};

const WORKSPACE_PROMPT: &str = "/api/v1/agent/workspaces/prompt";
const WORKSPACE_CHECK: &str = "/api/v1/agent/workspaces/check";
pub(super) const SKIP_PERMISSIONS_WARNING: &str =
    "No prompts for sandboxed work. Host actions still need the separate opt-in.";
const SKIP_PERMISSIONS_PROMPT: &str =
    "No prompts for sandboxed work.\nHost actions still need\nthe separate opt-in.";

pub(super) const PERMISSIONS: [(&str, &str); 4] = [
    ("ask", "Ask first"),
    ("approve-for-me", "Approve for me"),
    ("sandbox-only", "Sandbox only"),
    ("skip-permissions", "Skip permissions"),
];

pub(super) fn permission_help(mode: &str) -> &'static str {
    match mode {
        "ask" => "Ask before actions that need approval, including sandboxed commands and host access.",
        "approve-for-me" => "Run offline sandbox actions automatically. A reviewer checks network and host requests against your instructions. You decide destructive tools and computer use.",
        "sandbox-only" => "Run only inside the OS sandbox. Commands cannot access the host and network access is blocked.",
        "skip-permissions" => SKIP_PERMISSIONS_WARNING,
        _ => "Choose how this task asks for approval.",
    }
}

#[derive(Default)]
pub(crate) struct Editor {
    pub(crate) scroll: ScrollHandle,
    pub(crate) expanded_tool: Option<String>,
    scope: Option<Scope>,
    content: Option<Content>,
    pending: bool,
    error: Option<String>,
}

struct Scope {
    api: Arc<Daemon>,
    page: Page,
    workspace: String,
}

enum Content {
    /// The workspace's prompt and the command that checks finished work.
    Prompt(Value, Entity<TextareaState>, Entity<InputState>),
    Tools(Vec<Value>, Vec<String>),
    Artifact(String),
    Worktree(Value, bool),
}

pub(super) fn session_patch(id: &str, patch: Value, api: &Daemon) -> Result<reqwest::RequestBuilder> {
    permission_request(api, Method::PATCH, &format!("{AGENTS}/{}", path_segment(id)?), patch)
}

pub(super) fn session_title_patch(
    id: &str,
    title: &str,
    api: &Daemon,
) -> Result<reqwest::RequestBuilder> {
    Ok(api
        .request(Method::PATCH, &format!("{AGENTS}/{}", path_segment(id)?))
        .json(&json!({"title": title})))
}

pub(super) fn permission_request(api: &Daemon, method: Method, path: &str, mut body: Value) -> Result<reqwest::RequestBuilder> {
    if body["permission_mode"] == "skip-permissions" {
        body["confirm_elevated_permissions"] = json!(true);
        return Ok(api.local_control_request(method, path)?.json(&body));
    }
    Ok(api.request(method, path).json(&body))
}

fn workspace(view: &Desktop, cx: &App) -> String {
    match &view.page {
        Page::Agents => view.fields.folder.read(cx).value().trim().to_string(),
        Page::Agent(_) => {
            let session = &view.panel["session"];
            text(
                session["runtime_metadata"]["worktree"]
                    .get("source_path")
                    .unwrap_or(&session["workspace_path"]),
            )
        }
        _ => String::new(),
    }
}

impl Scope {
    fn current(&self, view: &Desktop, cx: &App) -> bool {
        view.page == self.page
            && view
                .queue_client
                .as_ref()
                .is_some_and(|client| client.api().generation == self.api.generation)
            && workspace(view, cx) == self.workspace
    }
}

impl Desktop {
    pub(super) fn can_skip_agent_permissions(&self) -> bool {
        self.queue_client.as_ref().is_some_and(|client| client.local_control)
    }

    pub(crate) fn change_agent_permission(
        &mut self,
        mode: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_change_agent_model() {
            return;
        }
        if mode != "skip-permissions" {
            self.set_agent_permission(mode, window, cx);
            return;
        }
        let Some(api) = self.queue_client.as_ref().filter(|client| client.local_control).map(|client| client.api()) else {
            self.notice = "Skip permissions requires the local desktop.".into();
            cx.notify();
            return;
        };
        let scope = Scope { api, page: self.page.clone(), workspace: workspace(self, cx) };
        let answer = window.prompt(PromptLevel::Warning, "Skip permissions?", Some(SKIP_PERMISSIONS_PROMPT),
            &[PromptButton::Cancel("Cancel".into()), PromptButton::Other("Skip permissions".into())], cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update_in(cx, |view, window, cx| {
                    if scope.current(view, cx) && view.can_change_agent_model() {
                        view.set_agent_permission(mode, window, cx);
                    }
                });
            }
        }).detach();
    }

    fn set_agent_permission(&mut self, mode: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        match &self.page {
            Page::Agents => {
                self.fields.agent_settings.permission_mode = mode;
                cx.notify();
            }
            Page::Agent(id) if mode == "skip-permissions" => self.start(Job::Work(A::AgentPermission(id.clone(), mode))),
            Page::Agent(id) => self.patch_agent_session(id.clone(), json!({"permission_mode":mode}), window, cx),
            _ => {}
        }
    }

    fn agent_request<T: Send + 'static, F: Future<Output = Result<T>> + Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        request: impl FnOnce(Arc<Daemon>) -> F,
        handler: impl FnOnce(&mut Desktop, T, &mut Window, &mut Context<Desktop>) + 'static,
    ) {
        let Some(api) = self.queue_client.as_ref().map(|client| client.api()) else {
            return;
        };
        if self.busy || self.agent_editor.pending {
            return;
        }
        let scope = Scope {
            api: api.clone(),
            page: self.page.clone(),
            workspace: workspace(self, cx),
        };
        self.agent_editor.pending = true;
        self.agent_editor.error = None;
        self.agent_editor.scope = None;
        let handle = self.runtime.spawn(request(api));
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update_in(cx, |view, window, cx| {
                if view.connection_generation != scope.api.generation {
                    return;
                }
                view.agent_editor.pending = false;
                if scope.current(view, cx) {
                    view.agent_editor.scope = Some(scope);
                    match result {
                        Ok(result) => handler(view, result, window, cx),
                        Err(error) => view.agent_editor.error = Some(format!("{error:#}")),
                    }
                } else {
                    view.agent_editor = Editor::default();
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn agent_options_pending(&self) -> bool {
        self.agent_editor.pending
    }

    pub(super) fn open_agent_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = workspace(self, cx);
        let id = match &self.page {
            Page::Agent(id) => Some(id.clone()),
            _ => None,
        };
        if path.is_empty() {
            self.notice = "Choose a workspace folder before opening its system prompt.".into();
            cx.notify();
            return;
        }
        self.agent_editor.content = None;
        self.agent_request(
            window,
            cx,
            move |api| async move {
                let mut request = api
                    .request(Method::GET, WORKSPACE_PROMPT)
                    .query(&[("workspace_path", path)]);
                if let Some(id) = id {
                    request = request.query(&[("session_id", id)]);
                }
                Ok(checked(request).await?.json::<Value>().await?)
            },
            Desktop::show_agent_prompt,
        );
    }

    fn show_agent_prompt(&mut self, prompt: Value, window: &mut Window, cx: &mut Context<Self>) {
        let area = cx.new(|cx| TextareaState::new(window, cx).rows(9));
        area.update(cx, |state, cx| {
            state.set_value(text(&prompt["system_prompt"]), window, cx)
        });
        let check = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. cargo check"));
        check.update(cx, |state, cx| state.set_value(text(&prompt["check_command"]), window, cx));
        cx.subscribe(&check, |_, _, _: &InputEvent, cx| cx.notify()).detach();
        self.agent_editor.content = Some(Content::Prompt(prompt, area, check));
    }

    fn save_agent_prompt(&mut self, prompt: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let workspace_path = workspace(self, cx);
        self.agent_request(
            window,
            cx,
            move |api| async move {
                let response = checked(
                    api.request(Method::PUT, WORKSPACE_PROMPT)
                        .json(&json!({"workspace_path":workspace_path,"system_prompt":prompt})),
                )
                .await?;
                Ok(response.json::<Value>().await?)
            },
            Desktop::show_agent_prompt,
        );
    }

    fn save_agent_check(&mut self, command: String, window: &mut Window, cx: &mut Context<Self>) {
        let workspace_path = workspace(self, cx);
        let content = self.agent_editor.content.take();
        self.agent_request(
            window,
            cx,
            move |api| async move {
                let response = checked(
                    api.request(Method::PUT, WORKSPACE_CHECK)
                        .json(&json!({"workspace_path":workspace_path,"command":command})),
                )
                .await?;
                Ok(response.json::<Value>().await?)
            },
            |view, saved, _, _| {
                if let Some(Content::Prompt(prompt, ..)) = &mut view.agent_editor.content {
                    prompt["check_command"] = saved["check_command"].clone();
                }
            },
        );
        // Unsaved prompt edits stay in the editor.
        self.agent_editor.content = content;
    }

    pub(super) fn open_agent_artifact(&mut self, artifact: String, window: &mut Window, cx: &mut Context<Self>) {
        self.agent_editor.content = None;
        self.agent_request(
            window,
            cx,
            move |api| async move {
                let path = format!("/api/v1/agent/artifacts/{}", path_segment(&artifact)?);
                Ok(checked(api.request(Method::GET, &path)).await?.text().await?)
            },
            |view, output, _, _| view.agent_editor.content = Some(Content::Artifact(output)),
        );
        self.agent_editor.scroll.set_offset(Point::default());
    }

    pub(super) fn patch_agent_session(&mut self, id: String, patch: Value, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_change_agent_model() {
            return;
        }
        self.agent_request(
            window,
            cx,
            move |api| async move {
                Ok(checked(session_patch(&id, patch, &api)?).await?.json::<Value>().await?)
            },
            |view, session, _, _| {
                view.panel["session"] = session;
                view.agent_editor.content = None;
            },
        );
    }

    pub(super) fn inspect_agent_worktree(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.agent_editor.content = None;
        self.agent_request(
            window,
            cx,
            move |api| async move {
                let path = format!("{AGENTS}/{}/worktree", path_segment(&id)?);
                Ok(checked(api.request(Method::GET, &path)).await?.json::<Value>().await?)
            },
            |view, response, _, _| view.agent_editor.content = Some(Content::Worktree(response["worktree"].clone(), false)),
        );
    }

    pub(super) fn open_agent_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let new = self.page == Page::Agents;
        let model_id = if new { self.model.clone() } else { text(&self.panel["session"]["model"]) };
        let heavy = if new {
            self.fields.agent_settings.heavy
        } else {
            matches!(
                self.panel["session"]["runtime_id"].as_str(),
                Some("heavy" | "powerful")
            )
        };
        let vision = self.models.iter().any(|m| {
            m["id"] == model_id
                && entries(&m["capabilities"]["input_modalities"]).iter().any(|mode| mode == "image")
        });
        let selection = if new {
            self.fields.agent_settings.enabled_tools.clone()
        } else {
            self.panel["session"]["enabled_tools"].as_array().map(|items| items.iter().map(text).collect())
        };
        self.agent_editor.content = None;
        self.agent_request(window, cx, move |api| async move {
                let catalog = api.list("/api/v1/agent/tools").await?;
                let selection = if heavy && selection.is_none() {
                    let pref = crate::workspace::get(&api, crate::workspace::preferences::AGENT).await?;
                    let host_tools = entries(&pref["power_tools"]);
                    Some(catalog.iter().filter(|tool| tool["opt_in"] != true &&
                        (tool["power_tool"] != true || host_tools.contains(&tool["name"])))
                        .map(|tool| text(&tool["name"])).collect())
                } else {
                    selection
                };
                Ok(tool_selection(catalog, selection, heavy, vision))
            },
            move |view, (tools, selected), _, _| {
                view.agent_editor.content = Some(Content::Tools(tools, selected));
            },
        );
    }

    pub(super) fn permission_selector(&self, mode: &str, cx: &Context<Self>) -> Div {
        use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
        let weak = cx.weak_entity();
        let current = PERMISSIONS
            .iter()
            .find(|p| p.0 == mode)
            .copied()
            .unwrap_or(("", "Permissions"));
        let skip = self.can_skip_agent_permissions();
        let sandbox = self.panel["sandbox"]["sandboxed_execution"] == true;
        let disabled = if matches!(self.page, Page::Agent(_)) {
            !self.can_change_agent_model()
        } else {
            self.busy
        };
        row().child(crate::ember::select("permission-selector", current.1, Some(Glyph::ShieldAlert), cx)
            .tooltip(permission_help(current.0))
            .disabled(disabled)
            .dropdown_menu(move |mut menu, _, _| {
                for (value, label) in PERMISSIONS {
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new(label)
                        .checked(value == current.0)
                        .disabled((value == "skip-permissions" && !skip) || (value == "sandbox-only" && !sandbox))
                        .on_click(move |_, window, cx| {
                            let _ = weak.update(cx, |v, cx| v.change_agent_permission(value, window, cx));
                        }));
                }
                menu
            }))
    }

    pub(super) fn agent_session_options(&self, id: &str, compact: bool, actions: Div, cx: &Context<Self>) -> Div {
        let session = &self.panel["session"];
        if session.is_null() {
            return row().justify_end().child(actions);
        }
        let busy = !self.can_change_agent_model();
        let is_subagent = self.agent_is_subagent();
        let worktree = &session["runtime_metadata"]["worktree"];
        let source = worktree["source_path"].as_str().or_else(|| session["workspace_path"].as_str());
        let mut permissions = row().when(compact, |r| r.w_full()).items_center().gap(px(space::XS)).flex_wrap();
        if let Some(mode) = session["permission_mode"].as_str() {
            if is_subagent {
                permissions = permissions.child(caption(
                    format!("Subagent · {} permissions (inherited)", mode),
                    cx,
                ));
            } else {
                permissions = permissions.child(self.permission_selector(mode, cx));
            }
        }
        permissions = permissions
            .when(compact, |r| r.child(div().flex_1()))
            .child(self.agent_team_toggle(cx));
        let key = id.to_owned();
        let mut workspace_controls = row().w_full().min_w_0().gap(px(space::SM));
        if !is_subagent {
            workspace_controls = workspace_controls.child(
                control("agent-session-prompt", "System prompt", false, cx)
                    .disabled(busy || source.is_none())
                    .on_click(cx.listener(|view, _, window, cx| view.open_agent_prompt(window, cx))),
            );
        }
        if let Some(source) = source {
            if !is_subagent {
                workspace_controls = workspace_controls.child(
                    control("agent-session-worktree", if worktree.is_object() { "Worktree details" } else { "Isolate in a worktree" }, false, cx)
                        .disabled(busy)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if view.panel["session"]["runtime_metadata"]["worktree"].is_object() {
                                view.inspect_agent_worktree(key.clone(), window, cx);
                            } else {
                                view.patch_agent_session(key.clone(), json!({"confine_to_worktree":true}), window, cx);
                            }
                        })),
                );
            }
            workspace_controls = workspace_controls.child(
                ember::middle_ellipsis("agent-source-path", source.to_owned(), cx)
                    .flex_1().text_size(px(type_scale::CAPTION)).text_color(cx.theme().muted_foreground),
            );
        }
        let grant_values = entries(&self.panel["grants"]);
        let grants = grant_values.len();
        let grant_tooltip = grant_values
            .iter()
            .map(|grant| {
                let mut parts = Vec::new();
                for key in ["tool", "scope", "path", "reason", "summary", "environment"] {
                    if let Some(value) = grant[key].as_str().filter(|value| !value.is_empty()) {
                        parts.push(value.to_owned());
                    }
                }
                if parts.is_empty() {
                    grant.to_string()
                } else {
                    parts.join(" · ")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let sandbox = &self.panel["sandbox"];
        let sandbox_label = if sandbox["isolated"] == true {
            format!("Sandbox · {}", text(&sandbox["backend"]))
        } else {
            "Unsandboxed".to_owned()
        };
        let title_text = ember::ellipsis("agent-session-title", text(&session["title"]), cx)
            .flex_1().text_size(px(type_scale::HEADING)).font_weight(FontWeight::SEMIBOLD);
        let model = ember::ellipsis("agent-session-model", model_name(&text(&session["model"])), cx)
            .flex_1().text_size(px(type_scale::CAPTION)).text_color(cx.theme().muted_foreground);
        #[cfg(test)]
        let (title_text, model) = {
            use gpui_kit::TestSupportExt as _;
            (title_text.test_support(), model.test_support())
        };
        let title = row().min_w_0().gap(px(space::SM))
            .child(Icon::new(Glyph::Bot).small().text_color(cx.theme().primary))
            .child(title_text);
        let status = row().min_w_0().gap(px(space::SM))
            .child(model)
            .child(crate::ember::badge(
                sandbox_label,
                if sandbox["isolated"] == true {
                    crate::ember::Tone::Success
                } else {
                    crate::ember::Tone::Warning
                },
                cx,
            ))
            .when(grants > 0, |r| {
                let label = format!(
                    "{grants} session {}",
                    if grants == 1 { "grant" } else { "grants" }
                );
                let tip = if grant_tooltip.is_empty() {
                    label.clone()
                } else {
                    format!("Session grants:\n{grant_tooltip}")
                };
                r.child(
                    crate::ember::button("session-grants-badge")
                        .ghost()
                        .p_0()
                        .rounded_full()
                        .accessibility_label(tip.clone())
                        .tooltip(tip)
                        .child(crate::ember::badge(
                            label,
                            crate::ember::Tone::Accent,
                            cx,
                        )),
                )
            });
        let options = column().w_full().min_w_0().gap(px(space::SM))
            .child(row().w_full().min_w_0().gap(px(space::SM))
                .child(title.flex_1()).child(actions))
            .child(status.w_full());
        if compact {
            options.child(workspace_controls).child(permissions)
        } else {
            options.child(workspace_controls.child(permissions.flex_shrink_0()))
        }
    }

    pub(super) fn agent_editor_panel(&self, cx: &Context<Self>) -> Option<Div> {
        if self.agent_editor.pending {
            return Some(
                section_card(cx)
                    .max_w(px(820.))
                    .child(row().gap(px(space::SM)).child(crate::ember::spinner(cx)).child(caption("Loading agent options…", cx))),
            );
        }
        let state = &self.agent_editor;
        if !state.scope.as_ref().is_some_and(|scope| scope.current(self, cx)) {
            return None;
        }
        let mut header = row().w_full().gap(px(space::SM)).items_center();
        if let Some(error) = &state.error {
            header = header.child(
                div().flex_1().min_w_0().child(notice(error, cx)),
            );
        } else {
            header = header.child(div().flex_1());
        }
        header = header.child(
            control("close-agent-editor", "Close", false, cx).on_click(cx.listener(
                |view, _, _, cx| {
                    view.agent_editor = Editor::default();
                    cx.notify();
                },
            )),
        );
        let mut body = column().id("agent-editor-scroll").gap(px(space::SM)).min_w_0();
        match state.content.as_ref() {
            None => {}
            Some(Content::Prompt(prompt, area, check)) => {
                let input = area.clone();
                let command = check.clone();
                let prompt_text = text(&prompt["system_prompt"]);
                header = header.child(crate::ember::copy_button(
                    "copy-agent-prompt",
                    "copy-agent-prompt",
                    "Copy prompt",
                    prompt_text.clone(),
                    self.copy_feedback_is_copied("copy-agent-prompt"),
                    cx,
                ));
                body = body
                    .child(heading("Check before finishing"))
                    .child(caption("Runs in this folder when the agent has edited files and is about to finish. If it fails, the agent gets the output and keeps working. It uses the task's sandbox and approvals.", cx))
                    .child(row().gap(px(space::SM)).items_center()
                        .child(div().flex_1().min_w_0().child(crate::ember::field(check, cx)))
                        .child(control("save-agent-check", "Save check", false, cx)
                            .disabled(check.read(cx).value().trim() == text(&prompt["check_command"]))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.save_agent_check(command.read(cx).value().to_string(), window, cx)
                            }))))
                    .child(heading("Workspace system prompt"))
                    .child(caption(if prompt["customized"] == true {
                        "Workspace override · shared by agent tasks in this folder"
                    } else {
                        "Generated default · shared by agent tasks in this folder"
                    }, cx))
                    .child(crate::ember::text_area(area, cx))
                    .child(Self::prompt_options(self.busy, area, true, cx))
                    .child(row().gap(px(space::SM)).flex_wrap()
                        .child(control("save-agent-prompt", "Save workspace prompt", true, cx)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.save_agent_prompt(Some(input.read(cx).value().to_string()), window, cx)
                            })))
                        .child(control("reset-agent-prompt", "Reset to default", false, cx)
                            .disabled(prompt["customized"] != true)
                            .on_click(cx.listener(|view, _, window, cx| view.save_agent_prompt(None, window, cx)))))
                    .children(entries(&prompt["components"]).iter().map(|part| {
                        column().gap(px(space::XS))
                            .child(heading(text(&part["placeholder"])))
                            .child(caption(text(&part["name"]), cx))
                            .child(div().text_size(px(type_scale::BODY)).child(text(&part["content"])))
                    }));
            }
            Some(Content::Tools(catalog, selected)) => {
                let all_names: Vec<String> = catalog.iter().map(|tool| text(&tool["name"])).collect();
                let all_selected = !all_names.is_empty()
                    && all_names.iter().all(|name| selected.contains(name));
                header = header.child(heading("Agent tools"));
                body = body
                    .child(caption("Changes apply to this task only. Tool approvals still follow its permission policy.", cx))
                    .child(
                        row().gap(px(space::SM)).flex_wrap()
                            .child(control("agent-tools-all", "All", all_selected, cx)
                                .disabled(all_selected)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if let Some(Content::Tools(_, tools)) = &mut view.agent_editor.content {
                                        *tools = all_names.clone();
                                        cx.notify();
                                    }
                                })))
                            .child(control("agent-tools-none", "None", selected.is_empty(), cx)
                                .disabled(selected.is_empty())
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if let Some(Content::Tools(_, tools)) = &mut view.agent_editor.content {
                                        tools.clear();
                                        cx.notify();
                                    }
                                })))
                            .child(caption(format!("{} of {} selected", selected.len(), catalog.len()), cx)),
                    );
                for group in ["Bundled", "This computer", "MCP"] {
                    let mut group_rows = column().gap(px(space::SM));
                    let mut any = false;
                    for (index, tool) in catalog.iter().enumerate() {
                        if tool_group(tool) != group {
                            continue;
                        }
                        any = true;
                        let name = text(&tool["name"]);
                        let enabled = selected.contains(&name);
                        let label = format!("{} · {}", text(&tool["label"]), text(&tool["risk"]));
                        let description = text(&tool["description"]);
                        let server = text(&tool["server_name"]);
                        group_rows = group_rows.child(
                            column().gap(px(space::XS)).child(
                                row().gap(px(space::SM)).flex_wrap().min_w_0()
                                    .child(
                                        control(("agent-tool-toggle", index), label, enabled, cx)
                                            .toggled(enabled)
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                if let Some(Content::Tools(_, tools)) = &mut view.agent_editor.content {
                                                    if let Some(position) = tools.iter().position(|tool| tool == &name) {
                                                        tools.remove(position);
                                                    } else {
                                                        tools.push(name.clone());
                                                    }
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                    .when(tool_is_network(tool), |r| {
                                        r.child(crate::ember::badge("Network", crate::ember::Tone::Info, cx))
                                    })
                                    .when(tool["default_environment"] == "host" && group != "This computer", |r| {
                                        r.child(crate::ember::badge("Host", crate::ember::Tone::Warning, cx))
                                    })
                                    .when(tool["source"] == "mcp", |r| {
                                        r.child(crate::ember::badge(
                                            if server.is_empty() { "MCP".to_owned() } else { format!("MCP · {server}") },
                                            crate::ember::Tone::Neutral,
                                            cx,
                                        ))
                                    }),
                            )
                            .when(!description.is_empty(), |d| d.child(hint(description, cx))),
                        );
                    }
                    if any {
                        body = body
                            .child(crate::ember::section_label(group, cx).pt_2())
                            .child(group_rows);
                    }
                }
                body = body.child(
                    control("save-agent-tools", "Save tool selection", true, cx).on_click(
                        cx.listener(|view, _, window, cx| {
                            if let Some(Content::Tools(_, tools)) = &view.agent_editor.content {
                                let tools = tools.clone();
                                match view.page.clone() {
                                    Page::Agent(id) => view.patch_agent_session(id, json!({"enabled_tools":tools}), window, cx),
                                    Page::Agents => {
                                        view.fields.agent_settings.enabled_tools = Some(tools);
                                        view.agent_editor = Editor::default();
                                        cx.notify();
                                    }
                                    _ => {}
                                }
                            }
                        }),
                    ),
                );
            }
            Some(Content::Artifact(output)) => {
                header = header
                    .child(heading("Full tool output"))
                    .child(crate::ember::copy_button(
                        "copy-agent-artifact",
                        "copy-agent-artifact",
                        "Copy output",
                        output.clone(),
                        self.copy_feedback_is_copied("copy-agent-artifact"),
                        cx,
                    ));
                let escaped = output
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                body = body.child(
                    div()
                        .id("agent-artifact-scroll")
                        .max_h(px(340.))
                        .overflow_y_scroll()
                        .rounded(px(radius::GROUP))
                        .bg(cx.theme().background.opacity(0.55))
                        .p_2()
                        .child(
                            gpui_kit::component::text::TextView::html(
                                "agent-artifact-text",
                                format!("<pre>{escaped}</pre>"),
                            )
                            .selectable(true)
                            .text_size(px(12.)),
                        ),
                );
            }
            Some(Content::Worktree(tree, confirm_discard)) => {
                let Page::Agent(key) = &self.page else { return None };
                let key = key.clone();
                let discard_key = key.clone();
                let exists = tree["exists"] != false;
                let dirty = tree["dirty"] == true;
                let ahead = tree["ahead_of_source"] == true;
                let discardable = tree["has_discardable_changes"] == true;
                let branch = text(&tree["branch"]);
                body = body
                    .child(heading(branch.clone()))
                    .child(caption(format!("Source: {}", text(&tree["source_path"])), cx))
                    .child(caption(format!("Worktree: {}", text(&tree["path"])), cx))
                    .child(caption(if !exists {
                        "The managed worktree checkout no longer exists.".to_owned()
                    } else if dirty && ahead {
                        format!("This worktree has uncommitted changes not yet reflected in the source checkout. Committed work stays on branch {branch}.")
                    } else if ahead {
                        format!("The worktree has committed work not yet applied to the source checkout. It stays recoverable on branch {branch}.")
                    } else if dirty {
                        "The worktree has changes already reflected in the source checkout.".to_owned()
                    } else {
                        "No unapplied changes.".to_owned()
                    }, cx))
                    .child(row().gap(px(space::SM)).flex_wrap()
                        .child(control("apply-worktree-details", "Apply to source checkout", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.agent_editor.content = None;
                                view.start(Job::Work(A::ApplyAgentWorktree(key.clone())));
                                cx.notify();
                            })))
                        .child(control("leave-agent-worktree", if *confirm_discard {
                            "Discard unapplied changes and switch"
                        } else if discardable {
                            "Continue to discard confirmation"
                        } else {
                            "Switch to source checkout"
                        }, false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if let Some(Content::Worktree(tree, confirm)) = &mut view.agent_editor.content {
                                    let dirty = tree["has_discardable_changes"] == true;
                                    if dirty && !*confirm {
                                        *confirm = true;
                                        cx.notify();
                                    } else {
                                        view.patch_agent_session(discard_key.clone(), json!({"confine_to_worktree":false,"discard_unapplied":dirty}), window, cx);
                                    }
                                }
                            }))));
            }
        }
        Some(
            section_card(cx)
                .w_full()
                .max_w(px(820.))
                .max_h(px(540.))
                .gap(px(space::SM))
                .child(header)
                .child(
                    div()
                        .id("agent-editor-body")
                        .max_h(px(430.))
                        .overflow_y_scroll()
                        .child(body),
                ),
        )
    }
}

fn tool_group(tool: &Value) -> &'static str {
    if tool["source"] == "mcp" {
        "MCP"
    } else if tool["default_environment"] == "host" {
        "This computer"
    } else {
        "Bundled"
    }
}

fn tool_is_network(tool: &Value) -> bool {
    if tool["network"] == true {
        return true;
    }
    let name = text(&tool["name"]).to_ascii_lowercase();
    name.starts_with("web")
        || name.starts_with("fetch")
        || name.starts_with("browser")
        || name.starts_with("http")
        || name == "computer_use"
}

fn tool_selection(catalog: Vec<Value>, selection: Option<Vec<String>>, heavy: bool, vision: bool) -> (Vec<Value>, Vec<String>) {
    let has_light = catalog
        .iter()
        .any(|tool| tool["light_tool"] == true || tool["simple_tool"] == true);
    let tools: Vec<_> = catalog.into_iter().filter(|tool| {
        let name = text(&tool["name"]);
        (tool["needs_vision"] != true || vision)
            && (heavy || if has_light {
                tool["light_tool"] == true || tool["simple_tool"] == true || tool["opt_in"] == true || name.starts_with("mcp/")
                    || selection.as_ref().is_some_and(|tools| tools.contains(&name))
            } else {
                tool["power_tool"] != true
            })
    }).collect();
    let selected = selection.unwrap_or_else(|| tools.iter()
        .filter(|tool| tool["opt_in"] != true)
        .map(|tool| text(&tool["name"])).collect());
    (tools, selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn tool_catalog_groups_bundled_host_and_mcp_tools_with_network_badges() {
        let bundled = json!({"name":"read","default_environment":"sandbox"});
        let host = json!({"name":"bash","default_environment":"host"});
        let mcp = json!({"name":"mcp/github/issues","source":"mcp","default_environment":"host"});
        assert_eq!(super::tool_group(&bundled), "Bundled");
        assert_eq!(super::tool_group(&host), "This computer");
        assert_eq!(super::tool_group(&mcp), "MCP");
        assert!(super::tool_is_network(&json!({"name":"web_search"})));
        assert!(super::tool_is_network(&json!({"name":"custom","network":true})));
        assert!(!super::tool_is_network(&json!({"name":"read","network":false})));
        assert!(super::permission_help("approve-for-me").contains("instructions"));
    }

    #[::core::prelude::v1::test]
    fn session_rename_uses_the_daemon_title_patch_contract() -> Result<()> {
        let api = Daemon::test_daemon(None);
        let request = session_title_patch("task-1", "Renamed task", &api)?.build()?;
        assert_eq!(request.method(), reqwest::Method::PATCH);
        assert_eq!(request.url().path(), "/api/v1/agent/sessions/task-1");
        let body: Value = serde_json::from_slice(
            request.body().and_then(reqwest::Body::as_bytes).unwrap(),
        )?;
        assert_eq!(body, json!({"title": "Renamed task"}));
        assert!(session_title_patch("../escape", "x", &api).is_err());
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn skip_permissions_requires_local_desktop_authority() -> Result<()> {
        let api = Daemon::test_daemon(None);
        assert!(session_patch("task", json!({"permission_mode":"skip-permissions"}), &api).is_err());
        let normal = session_patch("task", json!({"permission_mode":"ask"}), &api)?.build()?;
        assert!(!normal.headers().contains_key("x-brazier-local-control"));
        let local = Daemon::test_daemon(Some("fixture-proof"));
        let elevated = session_patch("task", json!({"permission_mode":"skip-permissions"}), &local)?.build()?;
        assert_eq!(elevated.headers()["x-brazier-local-control"], "fixture-proof");
        let body: Value = serde_json::from_slice(elevated.body().and_then(reqwest::Body::as_bytes).unwrap())?;
        assert_eq!(body["confirm_elevated_permissions"], true);
        Ok(())
    }
}
