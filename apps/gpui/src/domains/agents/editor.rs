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
    pub(crate) tools: Option<AgentTools>,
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

/// The tool list of the open task, or of the task being set up.
#[derive(Default)]
pub(crate) struct AgentTools {
    pub(crate) heavy: bool,
    pub(crate) catalog: Vec<Value>,
    pub(crate) selected: Vec<String>,
    /// What the task has now, to go back to when a change is refused.
    pub(crate) saved: Vec<String>,
    /// Enabled Computer Use subcategories (`browser`, `android`, `ios_simulator`, `isolated`).
    pub(crate) computer_targets: Vec<String>,
    /// Absent for older hosts. The client's OS does not determine remote support.
    pub(crate) supported_targets: Option<Vec<String>>,
    pub(crate) saved_computer_targets: Vec<String>,
    pub(crate) computer_blocked: Option<&'static str>,
    pub(crate) error: Option<String>,
}

struct WorktreeReview {
    /// Older hosts only return worktree status, even with the review flag.
    revision: Option<Value>,
    paths: Vec<String>,
    blocked: Option<&'static str>,
}

impl WorktreeReview {
    fn read(response: &Value, expected: &Value) -> Result<Self> {
        let review = &response["review"];
        let legacy = response.get("review").is_none();
        let revision = &review["revision"];
        let target = if legacy { &response["worktree"] } else { &revision["worktree"] };
        anyhow::ensure!(
            ["path", "source_path", "branch"].iter().all(|&key|
                target[key].as_str().is_some_and(|s| !s.is_empty()) && target[key] == expected[key]),
            "The task’s worktree has changed. Reopen the task to check its folders."
        );
        if legacy {
            anyhow::ensure!(
                target["exists"] == true && target["ahead_of_source"].is_boolean()
                    && response["live"]["running"].is_boolean(),
                "The host could not verify this worktree."
            );
            let blocked = if response["live"]["running"] == true {
                Some("Wait for the task to finish, then refresh.")
            } else if target["ahead_of_source"] == false {
                Some("No changes to apply.")
            } else {
                None
            };
            return Ok(Self { revision: None, paths: Vec::new(), blocked });
        }
        anyhow::ensure!(
            ["base", "tree", "source_head"].iter().all(|&key|
                revision[key].as_str().is_some_and(|s| !s.is_empty()))
                && response["running"].is_boolean() && review["source_clean"].is_boolean(),
            "The host could not verify the worktree revision."
        );
        let paths: Vec<String> = serde_json::from_value(review["changed_paths"].clone())?;
        let blocked = if response["running"] == true {
            Some("Wait for the task to finish, then refresh.")
        } else if paths.is_empty() {
            Some("No changes to apply.")
        } else if review["source_clean"] == false {
            Some("Commit or stash local changes in the source checkout, then refresh.")
        } else {
            None
        };
        Ok(Self { revision: Some(revision.clone()), paths, blocked })
    }
}

enum Content {
    /// The workspace's prompt and the command that checks finished work.
    Prompt(Value, Entity<TextareaState>, Entity<InputState>),
    Artifact(String),
    Worktree(Value, bool),
    Review(WorktreeReview),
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
    let host_auto = body["permission_settings"]["auto_approve_host_actions"] == true;
    if body["permission_mode"] == "skip-permissions" || host_auto {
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
                if let Some(id) = session["id"].as_str()
                    && let Some(existing) = view
                        .agent_sessions
                        .iter_mut()
                        .find(|entry| entry["id"] == id)
                {
                    *existing = session.clone();
                }
                view.panel["session"] = session;
                view.agent_editor.content = None;
            },
        );
    }

    pub(super) fn review_agent_worktree(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_change_agent_model() || self.agent_session_running(&id) || self.agent_is_subagent() {
            return;
        }
        let expected = self.panel["session"]["runtime_metadata"]["worktree"].clone();
        self.agent_editor.content = None;
        self.agent_request(
            window,
            cx,
            move |api| async move {
                let path = format!("{AGENTS}/{}/worktree?review=true", path_segment(&id)?);
                let response = checked(api.request(Method::GET, &path).timeout(std::time::Duration::from_secs(60)))
                    .await?.json::<Value>().await?;
                WorktreeReview::read(&response, &expected)
            },
            |view, review, _, _| view.agent_editor.content = Some(Content::Review(review)),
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
        if !self.can_change_agent_model() {
            return;
        }
        let new = self.page == Page::Agents;
        let heavy = if new {
            self.fields.agent_settings.heavy
        } else {
            matches!(
                self.panel["session"]["runtime_id"].as_str(),
                Some("heavy" | "powerful")
            )
        };
        let selection = if new {
            self.fields.agent_settings.enabled_tools.clone()
        } else {
            self.panel["session"]["enabled_tools"].as_array().map(|items| items.iter().map(text).collect())
        };
        let agent_config = self.computer.agent_config.clone();
        let sandbox_only = if new {
            self.fields.agent_settings.permission_mode == "sandbox-only"
        } else {
            self.panel["session"]["permission_mode"] == "sandbox-only"
        };
        let initial_targets = if new {
            self.fields.agent_settings.computer_use_targets.clone().or_else(|| {
                agent_config.targets_explicit.then(|| agent_config.ordered_targets())
            })
        } else {
            self.panel["session"]["runtime_metadata"]["computer_use_targets"]
                .as_array().map(|items| items.iter().map(text).collect::<Vec<_>>())
                .filter(|items| !items.is_empty())
        };
        self.agent_editor.content = None;
        self.agent_editor.tools = None;
        if self.picker.is_none() {
            self.picker_return = window.focused(cx);
        }
        self.picker = Some(crate::shell::Picker::AgentTools);
        self.overlay_focus.focus(window, cx);
        self.agent_request(window, cx, move |api| async move {
                Ok(async {
                    let (catalog, caps) = tokio::join!(
                        api.list("/api/v1/agent/tools"),
                        crate::workspace::get(&api, "/api/v1/agent/capabilities")
                    );
                    let catalog = catalog?;
                    let mut pref = caps.unwrap_or(Value::Null);
                    if !pref["power_tools"].is_array()
                        && let Ok(legacy) = crate::workspace::get(&api, crate::workspace::preferences::AGENT).await
                    {
                        pref = legacy;
                    }
                    let blocked = if pref["can_use_computer"] == false {
                        Some("Ask the host owner to allow Remote Computer Use for your account.")
                    } else if sandbox_only {
                        Some("Choose a permission mode with host access to use screens.")
                    } else {
                        None
                    };
                    let supported = pref["computer_use_supported_targets"].as_array()
                        .map(|items| items.iter().map(text).collect::<Vec<_>>());
                    let mut initial_targets = initial_targets
                        .or_else(|| pref["computer_use_targets"].as_array()
                            .map(|items| items.iter().map(text).collect::<Vec<_>>())
                            .filter(|items| !items.is_empty()))
                        .unwrap_or_else(|| agent_config.ordered_targets());
                    if let Some(host) = &supported {
                        initial_targets.retain(|target| host.contains(target));
                    }
                    let selection = if selection.is_none() {
                        let host_tools = entries(&pref["power_tools"]);
                        let sandbox_trusted = pref["sandbox_trusted"] == true;
                        let cu_enabled = blocked.is_none() && agent_config.enabled_for(
                            heavy,
                            sandbox_trusted && host_tools.iter().any(|t| t == "computer_use"),
                        );
                        let (visible, mut defaults) = tool_selection(catalog.clone(), None, heavy);
                        if heavy {
                            defaults = visible
                                .iter()
                                .filter(|tool| {
                                    let name = text(&tool["name"]);
                                    if name == "computer_use" {
                                        cu_enabled
                                    } else {
                                        tool["opt_in"] != true
                                            && (tool["power_tool"] != true
                                                || host_tools.contains(&tool["name"]))
                                    }
                                })
                                .map(|tool| text(&tool["name"]))
                                .collect();
                        } else if cu_enabled
                            && visible.iter().any(|tool| tool["name"] == "computer_use")
                            && !defaults.iter().any(|name| name == "computer_use")
                        {
                            defaults.push("computer_use".to_owned());
                        }
                        Some(defaults)
                    } else {
                        selection
                    };
                    let (catalog, selected) = tool_selection(catalog, selection, heavy);
                    anyhow::Ok((catalog, selected, initial_targets, supported, blocked))
                }.await)
            },
            move |view, result, _, _| {
                if view.picker != Some(crate::shell::Picker::AgentTools) {
                    return;
                }
                view.agent_editor.tools = Some(match result {
                    Ok((catalog, selected, computer_targets, supported_targets, computer_blocked)) => AgentTools {
                        heavy,
                        computer_blocked,
                        supported_targets,
                        catalog,
                        saved: selected.clone(),
                        selected,
                        saved_computer_targets: computer_targets.clone(),
                        computer_targets,
                        error: None,
                    },
                    Err(error) => AgentTools {
                        heavy,
                        error: Some(format!("The tools could not be loaded: {error:#}")),
                        ..Default::default()
                    },
                });
            },
        );
    }

    /// Forget the tool list once its popover is closed and its last change is saved.
    pub(crate) fn close_agent_tools(&mut self) {
        if self.picker != Some(crate::shell::Picker::AgentTools) && !self.agent_editor.pending {
            self.agent_editor.tools = None;
        }
    }

    /// Change the tool selection and save it.
    pub(crate) fn change_agent_tools(
        &mut self,
        change: impl FnOnce(&mut Vec<String>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_tools_locked() {
            return;
        }
        if let Some(tools) = &mut self.agent_editor.tools {
            change(&mut tools.selected);
            tools.error = None;
            self.save_agent_tools(window, cx);
            cx.notify();
        }
    }

    /// A run keeps the tools it started with. A change still being saved locks
    /// nothing: the next one is sent when that answer arrives.
    fn agent_tools_locked(&self) -> bool {
        self.busy
            || self.agent_dispatching()
            || entries(&self.panel["runs"]).iter().any(session::occupied_run)
    }

    fn save_agent_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pending = self.agent_editor.pending;
        let locked = self.agent_tools_locked();
        let Some(tools) = &mut self.agent_editor.tools else { return };
        let tools_changed = tools.selected != tools.saved;
        let targets_changed = tools.computer_targets != tools.saved_computer_targets;
        if !tools_changed && !targets_changed {
            return;
        }
        let selected = tools.selected.clone();
        let targets = tools.computer_targets.clone();
        let id = match &self.page {
            Page::Agents => {
                tools.saved = selected.clone();
                tools.saved_computer_targets = targets.clone();
                self.fields.agent_settings.enabled_tools = Some(selected);
                if !targets.is_empty() {
                    self.fields.agent_settings.computer_use_targets = Some(targets);
                }
                return;
            }
            Page::Agent(id) => id.clone(),
            _ => return,
        };
        if pending {
            return;
        }
        if locked {
            tools.selected = tools.saved.clone();
            tools.computer_targets = tools.saved_computer_targets.clone();
            return;
        }
        let mut patch = json!({});
        if tools_changed { patch["enabled_tools"] = json!(&selected); }
        if targets_changed { patch["computer_use_targets"] = json!(&targets); }
        self.agent_request(
            window,
            cx,
            move |api| async move {
                Ok(async {
                    anyhow::Ok(checked(session_patch(&id, patch, &api)?).await?.json::<Value>().await?)
                }.await)
            },
            move |view, result, window, cx| {
                match result {
                    Ok(session) => {
                        view.panel["session"] = session;
                        if let Some(tools) = &mut view.agent_editor.tools {
                            tools.saved = selected;
                            tools.saved_computer_targets = targets;
                        }
                        view.save_agent_tools(window, cx);
                    }
                    Err(error) => {
                        let error = format!("The tool change was not saved: {error:#}");
                        if view.picker == Some(crate::shell::Picker::AgentTools) {
                            if let Some(tools) = &mut view.agent_editor.tools {
                                tools.selected = tools.saved.clone();
                                tools.computer_targets = tools.saved_computer_targets.clone();
                                tools.error = Some(error);
                            }
                        } else {
                            view.notice = error;
                        }
                    }
                }
                view.close_agent_tools();
            },
        );
    }

    pub(crate) fn toggle_agent_computer_target(
        &mut self,
        target: &'static str,
        on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_tools_locked() {
            return;
        }
        let Some(tools) = &self.agent_editor.tools else { return };
        if tools.computer_blocked.is_some() { return }
        // A task may have been configured on another client, with a different
        // subset of targets than this desktop remembers for new tasks.
        let mut current = self.computer.agent_config.clone();
        current.targets = tools.computer_targets.iter().cloned().collect();
        let (next_cfg, still_enabled) = current.with_target(tools.heavy, target, on);
        let ordered = next_cfg.ordered_targets();
        if self.page == Page::Agents && let Err(error) = self.computer.set_agent_config(next_cfg) {
            self.notice = format!("Could not remember Computer Use settings · {error:#}");
        }
        if let Some(tools) = &mut self.agent_editor.tools {
            tools.computer_targets = ordered;
            if !still_enabled {
                tools.selected.retain(|name| name != "computer_use");
            }
            tools.error = None;
            self.save_agent_tools(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn agent_tools_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        use crate::domains::chat::{NEEDS_VISION, tool_group_label, tool_row};
        let Some(tools) = &self.agent_editor.tools else {
            return body.child(match &self.agent_editor.error {
                Some(error) => notice(error, cx).into_any_element(),
                None => caption("Loading tools…", cx).into_any_element(),
            });
        };
        if let Some(error) = &tools.error {
            body = body.child(notice(error, cx));
        }
        if tools.catalog.is_empty() {
            return body;
        }
        let model = if self.page == Page::Agents { json!(self.model) } else { self.panel["session"]["model"].clone() };
        let vision = self.models.iter().any(|m| {
            m["id"] == model
                && entries(&m["capabilities"]["input_modalities"]).iter().any(|mode| mode == "image")
        });
        let locked = self.agent_tools_locked();
        // Tools that are off until asked for stay out of "All", as in chat.
        let regular: Vec<String> = tools.catalog.iter()
            .filter(|tool| tool["opt_in"] != true)
            .map(|tool| text(&tool["name"]))
            .collect();
        let all_selected = regular.iter().all(|name| tools.selected.contains(name));
        let none_selected = tools.selected.is_empty();
        body = body
            .child(row().gap_2()
                .child(control("agent-tools-all", "All", all_selected, cx)
                    .disabled(locked || all_selected)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.change_agent_tools(|selected| {
                            for name in &regular {
                                if !selected.contains(name) {
                                    selected.push(name.clone());
                                }
                            }
                        }, window, cx);
                    })))
                .child(control("agent-tools-none", "None", none_selected, cx)
                    .disabled(locked || none_selected)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.change_agent_tools(Vec::clear, window, cx);
                    }))))
            .child(hint(
                "For this task only. The task's permissions still decide what needs approval.",
                cx,
            ));
        let mut groups: Vec<(String, Vec<(usize, &Value)>)> = Vec::new();
        for (index, tool) in tools.catalog.iter().enumerate() {
            let group = tool_group(tool);
            match groups.iter_mut().find(|(title, _)| *title == group) {
                Some((_, rows)) => rows.push((index, tool)),
                None => groups.push((group, vec![(index, tool)])),
            }
        }
        groups.sort_by_key(|(title, _)| match title.as_str() {
            COMPUTER_GROUP => 0,
            BUNDLED_GROUP => 1,
            HOST_GROUP => 2,
            _ => 3,
        });
        for (title, rows) in groups {
            body = body.child(tool_group_label(title, cx));
            for (index, tool) in rows {
                let name = text(&tool["name"]);
                let is_computer = name == "computer_use";
                let blocked = tools.computer_blocked.filter(|_| is_computer);
                let enabled = tools.selected.contains(&name) && blocked.is_none();
                let blind = tool["needs_vision"] == true && !vision;
                let description = if let Some(reason) = blocked {
                    reason.to_owned()
                } else if blind { NEEDS_VISION.to_owned() } else { tool_summary(tool) };
                let heavy = tools.heavy;
                let toggle = crate::ember::toggle(("agent-tool-toggle", index))
                    .label(tool_label(tool))
                    .checked(enabled)
                    // A tool the model cannot use can still be turned off.
                    .disabled(locked || blocked.is_some() || (blind && !enabled))
                    .tooltip(if locked {
                        "Wait for the current run to finish.".to_owned()
                    } else {
                        format!("{} {name}", if enabled { "Disable" } else { "Enable" })
                    })
                    .on_change(cx.listener(move |view, on: &bool, window, cx| {
                        let on = *on;
                        if is_computer && view.page == Page::Agents {
                            let next_cfg = view.computer.agent_config.with_enabled(heavy, on);
                            if let Err(error) = view.computer.set_agent_config(next_cfg) {
                                view.notice = format!("Could not remember Computer Use settings · {error:#}");
                            }
                        }
                        view.change_agent_tools(|selected| {
                            selected.retain(|tool| *tool != name);
                            if on {
                                selected.push(name.clone());
                            }
                        }, window, cx);
                    }));
                body = body.child(tool_row(
                    toggle,
                    tool_is_network(tool).then_some(index),
                    description,
                    cx,
                ));
                if is_computer && enabled {
                    let local_linux = cfg!(target_os = "linux")
                        && self.queue_client.as_ref().is_some_and(|c| c.local_control);
                    let active_targets = tools.computer_targets.clone();
                    let sub_toggles = [
                        ("browser", "Browser"),
                        ("android", "Android"),
                        ("ios_simulator", "iOS Simulator"),
                    ]
                    .into_iter()
                    .chain(local_linux.then_some(("isolated", "Isolated Desktop")))
                    .filter(|(target, _)| tools.supported_targets.as_ref()
                        .is_none_or(|host| host.iter().any(|name| name == target)))
                    .map(|(target, label)| {
                        crate::ember::toggle(format!("agent-computer-{target}"))
                            .label(label)
                            .checked(active_targets.iter().any(|t| t == target))
                            .disabled(locked)
                            .on_change(cx.listener(move |view, on: &bool, window, cx| {
                                view.toggle_agent_computer_target(target, *on, window, cx);
                            }))
                    });
                    body = body.child(
                        column()
                            .pl_4()
                            .pt_1()
                            .gap(px(space::XS))
                            .child(row().gap(px(space::MD)).flex_wrap().children(sub_toggles))
                            .child(
                                crate::ember::toggle("agent-computer-without-asking")
                                    .label("Allow without asking on this host")
                                    .checked(self.computer.agent_without_asking)
                                    .disabled(locked)
                                    .on_change(cx.listener(|view, on: &bool, _, cx| {
                                        if let Err(error) =
                                            view.computer.set_agent_without_asking(*on)
                                        {
                                            view.notice = format!(
                                                "Could not save computer use preference · {error:#}"
                                            );
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(hint(
                                if active_targets.is_empty() {
                                    "The saved screens are unavailable on this host. Choose a supported screen."
                                } else if self.page == Page::Agents {
                                    "These screen choices are remembered for new tasks on this host."
                                } else {
                                    "Screen choices apply to this task. Automatic approvals apply to all tasks on this host."
                                },
                                cx,
                            )),
                    );
                }
            }
        }
        body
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
                if mode == "skip-permissions" && self.can_skip_agent_permissions() {
                    let host_auto =
                        session["permission_settings"]["auto_approve_host_actions"] == true;
                    let host_session = id.to_owned();
                    let current_settings = session["permission_settings"].clone();
                    permissions = permissions.child(
                        crate::ember::toggle("agent-auto-approve-host")
                            .label("Auto-approve host actions")
                            .checked(host_auto)
                            .disabled(busy)
                            .tooltip(
                                "Allow Skip permissions to auto-approve unsandboxed host actions in this session.",
                            )
                            .on_change(cx.listener(move |v, on: &bool, window, cx| {
                                let mut next = if current_settings.is_object() {
                                    current_settings.clone()
                                } else {
                                    json!({})
                                };
                                next["auto_approve_host_actions"] = json!(*on);
                                v.patch_agent_session(
                                    host_session.clone(),
                                    json!({"permission_settings": next}),
                                    window,
                                    cx,
                                );
                            })),
                    );
                }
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
                if let Some(raw) = grant.as_str() {
                    return raw.to_owned();
                }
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
        // The tool list has its own popover, so it shows and saves nothing here.
        if self.picker == Some(crate::shell::Picker::AgentTools)
            || (self.agent_editor.pending && self.agent_editor.tools.is_some())
        {
            return None;
        }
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
        if state.content.is_none() && state.error.is_none() {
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
            Some(Content::Review(review)) => {
                let Page::Agent(id) = &self.page else { return None };
                let key = id.clone();
                let refresh = key.clone();
                let worktree = &self.panel["session"]["runtime_metadata"]["worktree"];
                let count = review.paths.len();
                let files = if count == 1 { "1 file".to_owned() } else { format!("{count} files") };
                let disabled = !self.can_change_agent_model() || self.agent_session_running(id);
                body = body
                    .child(heading(format!("Changes on {}", text(&worktree["branch"]))))
                    .child(caption(format!("Apply to {} on {}. Files stay unstaged. The task keeps its separate checkout.",
                        text(&worktree["source_path"]), self.host_name()), cx));
                if review.revision.is_some() && count > 0 {
                    body = body.child(
                        div().id("worktree-file-list").max_h(px(210.)).overflow_y_scroll()
                            .rounded(px(radius::GROUP)).bg(cx.theme().background.opacity(0.55)).p_2()
                            .child(review.paths.join("\n"))
                    );
                } else if review.revision.is_none() {
                    body = body.child(notice("This older host applies the latest changes without verifying a file list. Update Brazier on the host for revision checks.", cx));
                }
                if let Some(message) = review.blocked {
                    body = body.child(caption(message, cx));
                }
                let label = if review.revision.is_some() { format!("Apply {files}") } else { "Apply latest changes".into() };
                body = body.child(row().gap(px(space::SM)).flex_wrap()
                    .when(review.blocked.is_none(), |row| row.child(
                        control("confirm-apply-agent-worktree", label, false, cx)
                            .disabled(disabled)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if !view.can_change_agent_model() || view.agent_session_running(&key)
                                    || !view.agent_editor.scope.as_ref().is_some_and(|scope| scope.current(view, cx))
                                {
                                    return;
                                }
                                let Some(Content::Review(review)) = &view.agent_editor.content else { return };
                                if review.blocked.is_some() { return }
                                let revision = review.revision.clone();
                                view.agent_editor = Editor::default();
                                view.start(Job::Work(A::ApplyAgentWorktree(key.clone(), revision)));
                                cx.notify();
                            }))))
                    .child(control("refresh-agent-worktree", "Refresh", false, cx)
                        .disabled(disabled)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.review_agent_worktree(refresh.clone(), window, cx);
                        }))));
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
                    } else if discardable {
                        format!("Removing this worktree will discard unapplied changes, including any staged versions. Commits stay on branch {branch}.")
                    } else if ahead {
                        format!("The worktree has committed work not yet applied to the source checkout. It stays recoverable on branch {branch}.")
                    } else if dirty {
                        "The files match the last version applied to the source checkout.".to_owned()
                    } else {
                        "No unapplied changes.".to_owned()
                    }, cx))
                    .child(row().gap(px(space::SM)).flex_wrap()
                        .child(control("apply-worktree-details", "Review changes", false, cx)
                            .disabled(!exists || !self.can_change_agent_model() || self.agent_session_running(&key))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.review_agent_worktree(key.clone(), window, cx);
                            })))
                        .child(control("leave-agent-worktree", if *confirm_discard {
                            "Discard unapplied changes and switch"
                        } else if discardable {
                            "Continue to discard confirmation"
                        } else {
                            "Switch to source checkout"
                        }, false, cx)
                            .disabled(self.busy || self.agent_session_running(&discard_key))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if let Some(Content::Worktree(tree, confirm)) = &mut view.agent_editor.content {
                                    let dirty = tree["has_discardable_changes"] == true;
                                    if dirty && !*confirm {
                                        *confirm = true;
                                        cx.notify();
                                    } else {
                                        let mut patch = json!({"confine_to_worktree":false,"discard_unapplied":dirty});
                                        if tree["cleanup_revision"].is_string() {
                                            patch["expected_cleanup_revision"] = tree["cleanup_revision"].clone();
                                        }
                                        view.patch_agent_session(discard_key.clone(), patch, window, cx);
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

const COMPUTER_GROUP: &str = "Computer Use";
const BUNDLED_GROUP: &str = "Bundled";
const HOST_GROUP: &str = "Outside the sandbox";

fn tool_group(tool: &Value) -> String {
    if tool["source"] == "mcp" {
        match tool["server_name"].as_str().filter(|server| !server.is_empty()) {
            Some(server) => format!("MCP server · {server}"),
            None => "MCP".into(),
        }
    } else if tool["name"] == "computer_use" {
        COMPUTER_GROUP.into()
    } else if tool["default_environment"] == "host" {
        HOST_GROUP.into()
    } else {
        BUNDLED_GROUP.into()
    }
}

/// The group already names an MCP tool's server, so its label need not.
fn tool_label(tool: &Value) -> String {
    let label = text(&tool["label"]);
    match tool["server_name"].as_str() {
        Some(server) => label
            .strip_prefix(server)
            .and_then(|rest| rest.strip_prefix(" · "))
            .map_or(label.clone(), str::to_owned),
        None => label,
    }
}

/// What a tool does, for people. A daemon from before summaries only has the
/// text written for the model, whose first sentence says it.
fn tool_summary(tool: &Value) -> String {
    if let Some(summary) = tool["summary"].as_str().filter(|summary| !summary.is_empty()) {
        return summary.to_owned();
    }
    let description = text(&tool["description"]);
    if tool["source"] == "mcp" {
        return description;
    }
    match description.split_once(". ") {
        Some((first, _)) => format!("{first}."),
        None => description,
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

fn tool_selection(catalog: Vec<Value>, selection: Option<Vec<String>>, heavy: bool) -> (Vec<Value>, Vec<String>) {
    let has_light = catalog
        .iter()
        .any(|tool| tool["light_tool"] == true || tool["simple_tool"] == true);
    let tools: Vec<_> = catalog.into_iter().filter(|tool| {
        let name = text(&tool["name"]);
        heavy || (if has_light {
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
        assert_eq!(super::tool_group(&host), "Outside the sandbox");
        assert_eq!(super::tool_group(&json!({"name":"computer_use"})), "Computer Use");
        assert_eq!(super::tool_group(&mcp), "MCP");
        assert!(super::tool_is_network(&json!({"name":"web_search"})));
        assert!(super::tool_is_network(&json!({"name":"custom","network":true})));
        assert!(!super::tool_is_network(&json!({"name":"read","network":false})));
        assert!(super::permission_help("approve-for-me").contains("instructions"));
    }

    #[::core::prelude::v1::test]
    fn tool_rows_are_written_for_people() {
        let read = json!({"name":"read","summary":"Read file contents","description":"Read a file. Long."});
        assert_eq!(super::tool_summary(&read), "Read file contents");
        assert_eq!(super::tool_summary(&json!({"description":"Read a file. Long."})), "Read a file.");
        let mcp = json!({"source":"mcp","server_name":"Math","label":"Math · add","description":"Adds. Fast."});
        assert_eq!(super::tool_label(&mcp), "add");
        assert_eq!(super::tool_group(&mcp), "MCP server · Math");
        assert_eq!(super::tool_summary(&mcp), "Adds. Fast.");
    }

    #[::core::prelude::v1::test]
    fn computer_use_is_listed_in_both_modes_and_never_on_by_default() {
        let catalog = vec![
            json!({"name":"read","light_tool":true}),
            json!({"name":"git_log","power_tool":true}),
            json!({"name":"computer_use","opt_in":true,"needs_vision":true}),
        ];
        for heavy in [false, true] {
            let (tools, selected) = super::tool_selection(catalog.clone(), None, heavy);
            assert!(tools.iter().any(|tool| tool["name"] == "computer_use"));
            assert!(!selected.contains(&"computer_use".to_owned()));
        }
    }

    #[::core::prelude::v1::test]
    fn worktree_review_checks_the_source_and_carries_only_the_reviewed_revision() -> Result<()> {
        let expected = json!({"path":"/task","branch":"fix","source_path":"/repo"});
        let revision = json!({"worktree":expected,"tree":"tree","base":"base","source_head":"head"});
        let mut response = json!({"running":false, "review":{
            "revision": revision, "changed_paths":["one", "two"], "source_clean":true
        }});
        let ready = WorktreeReview::read(&response, &expected)?;
        assert_eq!(ready.paths, ["one", "two"]);
        assert!(ready.blocked.is_none());
        assert_eq!(ready.revision, Some(revision));
        response["review"]["source_clean"] = json!(false);
        assert!(WorktreeReview::read(&response, &expected)?.blocked.is_some());
        response["review"]["revision"]["worktree"]["path"] = json!("/elsewhere");
        assert!(WorktreeReview::read(&response, &expected).is_err());
        let legacy = json!({"worktree":{"path":"/task","branch":"fix","source_path":"/repo",
            "exists":true,"ahead_of_source":true},"live":{"running":false}});
        assert!(WorktreeReview::read(&legacy, &expected)?.revision.is_none());
        assert!(WorktreeReview::read(&json!({"review":null}), &expected).is_err());
        Ok(())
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
