use super::*;
use crate::daemon::checked;
use brazier_protocol::automations::DEFAULT_ZOT_TOOLS;
use gpui_kit::component::menu::{ContextMenuExt, PopupMenuItem};
use reqwest::Method;
use serde_json::json;
use std::collections::HashMap;

/// Best-effort local IANA time zone and UTC offset for scheduling.
pub(crate) fn local_timezone() -> (String, i64) {
    let offset = (chrono::Local::now().offset().local_minus_utc() / 60) as i64;
    let name = std::env::var("TZ")
        .ok()
        .filter(|tz| !tz.trim().is_empty())
        .map(|tz| tz.trim_start_matches(':').to_owned())
        .or_else(|| {
            std::fs::read_link("/etc/localtime")
                .ok()
                .and_then(|path| path.to_str().map(str::to_owned))
                .and_then(|path| {
                    path.split_once("zoneinfo/")
                        .map(|(_, zone)| zone.to_owned())
                })
        })
        .filter(|zone| !zone.is_empty())
        .unwrap_or_else(|| "UTC".to_owned());
    (name, offset)
}

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ZotStreamEvent {
    Delta {
        content: String,
    },
    Tool {
        #[serde(default, alias = "name")]
        tool: String,
        #[serde(default)]
        status: String,
    },
    Error {
        message: String,
    },
    Done,
    #[serde(other)]
    Other,
}

#[derive(Debug, PartialEq, Eq)]
enum ZotStreamChunk {
    Delta(String),
    Tool { tool: String, status: String },
}

async fn read_zot_stream(
    mut response: reqwest::Response,
    deltas: futures::channel::mpsc::UnboundedSender<ZotStreamChunk>,
) -> anyhow::Result<()> {
    let mut pending = Vec::new();
    while let Some(bytes) = response.chunk().await? {
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            pending.extend_from_slice(part);
            if part.ends_with(b"\n") {
                if let Some(data) = std::str::from_utf8(&pending)?.strip_prefix("data:") {
                    match serde_json::from_str(data.trim())? {
                        ZotStreamEvent::Delta { content } => {
                            deltas.unbounded_send(ZotStreamChunk::Delta(content))?;
                        }
                        ZotStreamEvent::Tool { tool, status } => {
                            deltas.unbounded_send(ZotStreamChunk::Tool { tool, status })?;
                        }
                        ZotStreamEvent::Error { message } => anyhow::bail!("{message}"),
                        ZotStreamEvent::Done => return Ok(()),
                        ZotStreamEvent::Other => {}
                    }
                }
                pending.clear();
            }
        }
    }
    anyhow::bail!("Zot reply stream ended before completion")
}

#[derive(Default)]
struct ZotTurn {
    prompt: String,
    reply: String,
    active_tool: Option<String>,
}

#[cfg(test)]
mod stream_tests {
    use super::read_zot_stream;
    #[cfg(not(sparkle))]
    use super::{Page, ZotTurn};
    #[cfg(not(sparkle))]
    use gpui_kit::TestAppContext;
    #[cfg(not(sparkle))]
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn zot_stream_distinguishes_done_error_and_early_eof() -> anyhow::Result<()> {
        for (body, expected_error) in [
            ("data: {\"type\":\"done\"}\n\n", None),
            (
                "data: {\"type\":\"error\",\"message\":\"Model failed\"}\n\ndata: {\"type\":\"done\"}\n\n",
                Some("Model failed"),
            ),
            ("", Some("Zot reply stream ended before completion")),
        ] {
            let body = format!("data: {{\"type\":\"delta\",\"content\":\"Hello\"}}\n\n{body}");
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let url = format!("http://{}", listener.local_addr()?);
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await?;
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                while socket.read_line(&mut line).await? != 0 && line != "\r\n" {
                    line.clear();
                }
                socket.get_mut().write_all(format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len(),
                ).as_bytes()).await
            });
            let (tx, mut rx) = futures::channel::mpsc::unbounded();
            let result = read_zot_stream(reqwest::get(url).await?, tx).await;
            assert_eq!(rx.try_recv()?, super::ZotStreamChunk::Delta("Hello".into()));
            assert_eq!(
                result.err().map(|err| err.to_string()).as_deref(),
                expected_error
            );
            server.await??;
        }
        Ok(())
    }

    #[cfg(not(sparkle))]
    #[gpui_kit::test]
    async fn zot_selection_and_detail_generation_reject_late_results(cx: &mut TestAppContext) {
        crate::interactions::in_workspace(cx, |view, _, w, cx| {
            view.update(cx, |v, cx| {
                v.page = Page::Zots;
                v.queue_client = Some(crate::session::QueueClient::fixture(0, v.runtime.clone()));
                v.select_zot("a".into(), w, cx);
                let a_request = v.zots.detail_request;
                v.zots
                    .draft
                    .update(cx, |draft, cx| draft.set_value("Unsent draft", w, cx));
                v.zots.messages = vec![json!({"content":"A only"})];
                v.zots.turns.insert(
                    "a".into(),
                    ZotTurn {
                        prompt: "A prompt".into(),
                        reply: "A reply".into(),
                        active_tool: None,
                    },
                );
                v.select_zot("b".into(), w, cx);
                assert_eq!(v.zots.draft.read(cx).value(), "Unsent draft");
                assert!(v.zots.messages.is_empty());
                assert!(!v.zots.turns.contains_key("b"));
                assert!(v.zots.loading);
                assert!(!v.zot_detail_current(0, a_request, Some("a")));
                let b_request = v.zots.detail_request;
                v.zots.turns.remove("a");
                v.select_zot("a".into(), w, cx);
                assert_eq!(v.zots.draft.read(cx).value(), "Unsent draft");
                assert!(!v.zot_detail_current(0, a_request, Some("a")));
                assert!(!v.zot_detail_current(0, b_request, Some("b")));
                assert!(v.zot_detail_current(0, v.zots.detail_request, Some("a")));
                assert!(!v.zot_detail_current(1, v.zots.detail_request, Some("a")));
            });
        })
        .await;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ZotTab {
    Chat,
    Tasks,
    Settings,
}

pub struct ZotsState {
    pub selected_id: Option<String>,
    pub tab: ZotTab,
    pub messages: Vec<Value>,
    pub activity: Vec<Value>,
    pub loading: bool,
    pub messages_total: i64,
    pub messages_has_more: bool,
    pub messages_loading_more: bool,
    pub activity_total: i64,
    pub activity_has_more: bool,
    pub activity_offset: i64,
    pub activity_loading_more: bool,
    turns: HashMap<String, ZotTurn>,
    stream_generation: u64,
    stream_aborts: HashMap<String, (u64, tokio::task::AbortHandle)>,
    detail_request: u64,
    pub error: Option<String>,
    pub show_quiet: bool,
    expanded_report: Option<String>,
    show_models: bool,
    pub(crate) creating: bool,
    create_role: Entity<InputState>,
    create_instructions: Entity<TextareaState>,
    create_model: Option<String>,
    create_shared_memory: bool,
    pub draft: Entity<TextareaState>,
    pub goal_title: Entity<InputState>,
    pub goal_prompt: Entity<InputState>,
    goal_criteria: Entity<InputState>,
    pub goal_cadence_mins: u64,
    pub creating_goal: bool,
    pub onboarding_name: Entity<InputState>,
    pub confirm_action: Option<String>,
    pub steer_goal: Option<String>,
    pub steer_input: Entity<InputState>,
    pub edit_name: Entity<InputState>,
    pub edit_role: Entity<InputState>,
    pub edit_instructions: Entity<TextareaState>,
    pub model_filter: Entity<InputState>,
    pub scroll: ScrollHandle,
}

impl ZotsState {
    pub(crate) fn streaming(&self) -> bool {
        !self.turns.is_empty()
    }

    pub fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let draft = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(2)
                .submit_on_enter(true)
                .placeholder("Message this Zot…")
        });
        cx.subscribe(&draft, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        Self {
            selected_id: None,
            tab: ZotTab::Chat,
            messages: Vec::new(),
            activity: Vec::new(),
            loading: false,
            messages_total: 0,
            messages_has_more: false,
            messages_loading_more: false,
            activity_total: 0,
            activity_has_more: false,
            activity_offset: 0,
            activity_loading_more: false,
            turns: HashMap::new(),
            stream_generation: 0,
            stream_aborts: HashMap::new(),
            detail_request: 0,
            error: None,
            show_quiet: false,
            expanded_report: None,
            show_models: false,
            creating: false,
            create_role: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Follows local AI papers and release notes")
            }),
            create_instructions: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(3)
                    .placeholder("Optional standing instructions")
            }),
            create_model: None,
            create_shared_memory: true,
            draft,
            goal_title: cx.new(|cx| InputState::new(window, cx).placeholder("Task title")),
            goal_prompt: cx.new(|cx| {
                InputState::new(window, cx).placeholder("What should this Zot monitor or work on?")
            }),
            goal_criteria: cx
                .new(|cx| InputState::new(window, cx).placeholder("Success criteria (optional)")),
            goal_cadence_mins: 720,
            creating_goal: false,
            onboarding_name: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Optional custom name for your primary Zot")
            }),
            confirm_action: None,
            steer_goal: None,
            steer_input: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Steering note for next review…")
            }),
            edit_name: cx.new(|cx| InputState::new(window, cx).placeholder("Zot name")),
            edit_role: cx.new(|cx| InputState::new(window, cx).placeholder("Role (optional)")),
            edit_instructions: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(4)
                    .placeholder("Standing instructions for this Zot…")
            }),
            model_filter: cx.new(|cx| InputState::new(window, cx).placeholder("Search models")),
            scroll: ScrollHandle::new(),
        }
    }
}

impl Desktop {
    fn can_create_zot(&self) -> bool {
        let access = &self.panel["access"];
        self.panel["settings"]["persistent_agent_enabled"] == true
            && access["additional_agents_allowed"] == true
            && access["available_additional_slots"]
                .as_u64()
                .unwrap_or_default()
                > 0
            && access["over_quota"] != true
    }

    pub(crate) fn zot_created(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.zots.creating = false;
        self.zots.tab = ZotTab::Chat;
        self.select_zot(id, window, cx);
        self.zots.create_model = None;
        self.zots.show_models = false;
        self.zots.create_shared_memory = true;
        self.fields
            .zot
            .update(cx, |field, cx| field.set_value("", window, cx));
        self.zots
            .create_role
            .update(cx, |field, cx| field.set_value("", window, cx));
        self.zots
            .create_instructions
            .update(cx, |field, cx| field.set_value("", window, cx));
    }

    pub fn select_zot(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.zots.creating = false;
        self.zots.creating_goal = false;
        self.zots.confirm_action = None;
        if self.zots.selected_id.as_deref() != Some(&id) {
            self.zots.messages.clear();
            self.zots.activity.clear();
            self.zots.messages_total = 0;
            self.zots.messages_has_more = false;
            self.zots.messages_loading_more = false;
            self.zots.activity_total = 0;
            self.zots.activity_has_more = false;
            self.zots.activity_offset = 0;
            self.zots.activity_loading_more = false;
            self.zots.loading = false;
            self.zots.error = None;
            self.zots.detail_request = self.zots.detail_request.wrapping_add(1);
        }
        self.zots
            .model_filter
            .update(cx, |field, cx| field.set_value("", window, cx));
        self.zots.selected_id = Some(id.clone());
        self.zots.steer_goal = None;
        self.zots.expanded_report = None;
        self.zots.show_models = false;
        if let Some(agent) = self.panel["agents"]
            .as_array()
            .and_then(|list| list.iter().find(|a| a["id"] == id))
            .cloned()
        {
            self.zots
                .edit_name
                .update(cx, |s, cx| s.set_value(text(&agent["name"]), window, cx));
            self.zots.edit_role.update(cx, |s, cx| {
                s.set_value(text(&agent["role_description"]), window, cx)
            });
            self.zots.edit_instructions.update(cx, |s, cx| {
                s.set_value(text(&agent["instructions"]), window, cx)
            });
        }
        self.zot_load_detail(&id, cx);
        cx.notify();
    }

    pub(crate) fn zot_load_detail(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.zots.selected_id.as_deref() != Some(id) || self.zots.turns.contains_key(id) {
            return;
        }
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let current = client.clone();
        let agent_id = id.to_owned();
        let selected = agent_id.clone();
        let request = self.zots.detail_request.wrapping_add(1);
        self.zots.detail_request = request;
        self.zots.loading = true;
        let handle = self.runtime.spawn(async move {
            let msgs_resp = checked(
                client
                    .request(
                        Method::GET,
                        &format!("/api/v1/automations/agents/{agent_id}/messages"),
                    )
                    .query(&[("limit", "120"), ("offset", "0")]),
            )
            .await?
            .json::<Value>()
            .await?;
            let act_resp = checked(
                client
                    .request(Method::GET, "/api/v1/automations/activity")
                    .query(&[("limit", "50"), ("offset", "0")]),
            )
            .await
            .ok();
            let activity_value = match act_resp {
                Some(r) => r.json::<Value>().await.ok().unwrap_or(Value::Null),
                None => Value::Null,
            };
            let activity = activity_value["data"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let messages = msgs_resp["data"]
                .as_array()
                .or_else(|| msgs_resp["messages"].as_array())
                .cloned()
                .unwrap_or_default();
            let messages_total = msgs_resp["total"].as_i64().unwrap_or(messages.len() as i64);
            let messages_has_more = msgs_resp["has_more"]
                .as_bool()
                .unwrap_or(messages_total > messages.len() as i64);
            let activity_total = activity_value["total"]
                .as_i64()
                .unwrap_or(activity.len() as i64);
            let activity_has_more = activity_value["has_more"]
                .as_bool()
                .unwrap_or(activity_total > activity.len() as i64);
            anyhow::Ok((
                agent_id,
                messages,
                activity,
                messages_total,
                messages_has_more,
                activity_total,
                activity_has_more,
            ))
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if !v.zot_detail_current(current.generation, request, Some(&selected)) {
                    return;
                }
                v.zots.loading = false;
                match result {
                    Ok((
                        agent_id,
                        messages,
                        activity,
                        messages_total,
                        messages_has_more,
                        activity_total,
                        activity_has_more,
                    )) => {
                        if v.zot_detail_loaded_page(
                            &agent_id,
                            messages,
                            activity,
                            messages_total,
                            messages_has_more,
                            activity_total,
                            activity_has_more,
                        ) {
                            v.runtime.spawn(async move {
                                let _ = current
                                    .request(
                                        Method::POST,
                                        &format!(
                                            "/api/v1/automations/agents/{agent_id}/messages/read"
                                        ),
                                    )
                                    .json(&json!({}))
                                    .send()
                                    .await;
                            });
                        }
                    }
                    Err(e) if v.zots.error.is_none() => v.zots.error = Some(format!("{e:#}")),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn zot_detail_current(&self, host: u64, request: u64, selected: Option<&str>) -> bool {
        self.connection_generation == host
            && self.zots.detail_request == request
            && self.zots.selected_id.as_deref() == selected
    }

    #[allow(dead_code)]
    pub(crate) fn zot_detail_loaded(
        &mut self,
        id: &str,
        messages: Vec<Value>,
        activity: Vec<Value>,
    ) -> bool {
        let messages_total = messages.len() as i64;
        let activity_total = activity.len() as i64;
        self.zot_detail_loaded_page(
            id,
            messages,
            activity,
            messages_total,
            false,
            activity_total,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn zot_detail_loaded_page(
        &mut self,
        id: &str,
        messages: Vec<Value>,
        activity: Vec<Value>,
        messages_total: i64,
        messages_has_more: bool,
        activity_total: i64,
        activity_has_more: bool,
    ) -> bool {
        if self.zots.selected_id.as_deref() != Some(id) {
            return false;
        }
        self.zots.messages = messages;
        self.zots.messages_total = messages_total;
        self.zots.messages_has_more = messages_has_more;
        self.zots.activity = activity;
        self.zots.activity_total = activity_total;
        self.zots.activity_has_more = activity_has_more;
        self.zots.activity_offset = self.zots.activity.len() as i64;
        self.zots.scroll.scroll_to_bottom();
        self.page == Page::Zots
            && self.zots.tab == ZotTab::Chat
            && self.panel["settings"]["persistent_agent_enabled"] == true
            && !self.zots.creating
    }

    pub(crate) fn zot_is_near_bottom(&self) -> bool {
        let max = self.zots.scroll.max_offset().y;
        if max <= px(0.) {
            return true;
        }
        let offset = self.zots.scroll.offset().y;
        (max + offset) <= px(72.)
    }

    pub(crate) fn load_older_zot_messages(&mut self, cx: &mut Context<Self>) {
        if self.zots.messages_loading_more
            || !self.zots.messages_has_more
            || self.zots.selected_id.is_none()
        {
            return;
        }
        let Some(agent_id) = self.zots.selected_id.clone() else {
            return;
        };
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let host = client.generation;
        let offset = self.zots.messages.len();
        self.zots.messages_loading_more = true;
        let request_agent = agent_id.clone();
        let handle = self.runtime.spawn(async move {
            let value = checked(
                client
                    .request(
                        Method::GET,
                        &format!("/api/v1/automations/agents/{agent_id}/messages"),
                    )
                    .query(&[("limit", "120".to_owned()), ("offset", offset.to_string())]),
            )
            .await?
            .json::<Value>()
            .await?;
            let older = value["data"]
                .as_array()
                .or_else(|| value["messages"].as_array())
                .cloned()
                .unwrap_or_default();
            let total = value["total"].as_i64().unwrap_or_default();
            let has_more = value["has_more"].as_bool().unwrap_or(false);
            Ok::<(Vec<Value>, i64, bool), anyhow::Error>((older, total, has_more))
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |view, cx| {
                if view.connection_generation != host
                    || view.zots.selected_id.as_deref() != Some(request_agent.as_str())
                {
                    return;
                }
                view.zots.messages_loading_more = false;
                match result {
                    Ok((older, total, has_more)) => {
                        let mut merged = older;
                        merged.extend(std::mem::take(&mut view.zots.messages));
                        view.zots.messages = merged;
                        view.zots.messages_total = total;
                        view.zots.messages_has_more =
                            has_more || view.zots.messages.len() < total as usize;
                    }
                    Err(error) => view.zots.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn load_more_zot_activity(&mut self, cx: &mut Context<Self>) {
        if self.zots.activity_loading_more || !self.zots.activity_has_more {
            return;
        }
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let host = client.generation;
        let offset = self.zots.activity.len() as i64;
        let selected = self.zots.selected_id.clone();
        self.zots.activity_loading_more = true;
        let handle = self.runtime.spawn(async move {
            let value = checked(
                client
                    .request(Method::GET, "/api/v1/automations/activity")
                    .query(&[("limit", "50".to_owned()), ("offset", offset.to_string())]),
            )
            .await?
            .json::<Value>()
            .await?;
            let data = value["data"].as_array().cloned().unwrap_or_default();
            let total = value["total"].as_i64().unwrap_or_default();
            let has_more = value["has_more"].as_bool().unwrap_or(false);
            Ok::<(Vec<Value>, i64, bool), anyhow::Error>((data, total, has_more))
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |view, cx| {
                if view.connection_generation != host || view.zots.selected_id != selected {
                    return;
                }
                view.zots.activity_loading_more = false;
                match result {
                    Ok((data, total, has_more)) => {
                        view.zots.activity.extend(data);
                        view.zots.activity_total = total;
                        view.zots.activity_offset = view.zots.activity.len() as i64;
                        view.zots.activity_has_more = has_more;
                    }
                    Err(error) => view.zots.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn reload_selected_zot(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.zots.selected_id.clone() {
            self.zot_load_detail(&id, cx);
        }
    }

    pub fn stop_zot_stream(&mut self, cx: &mut Context<Self>) {
        let Some(selected) = self.zots.selected_id.clone() else {
            return;
        };
        if let Some((_, abort)) = self.zots.stream_aborts.remove(&selected) {
            abort.abort();
        }
        let had_turn = self.zots.turns.remove(&selected).is_some();
        if had_turn {
            self.zots.error = None;
            self.zot_load_detail(&selected, cx);
        }
        cx.notify();
    }

    pub fn zot_send_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent_id) = self.zots.selected_id.clone() else {
            return;
        };
        if self.zots.turns.contains_key(&agent_id) {
            return;
        }
        let content = self.zots.draft.read(cx).value().trim().to_owned();
        if content.is_empty() {
            return;
        }
        self.zot_send_prompt(agent_id, content, window, cx);
    }

    fn zot_send_prompt(
        &mut self,
        agent_id: String,
        content: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.zots.selected_id.as_deref() != Some(&agent_id)
            || self.zots.turns.contains_key(&agent_id)
        {
            return;
        }
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        self.zots
            .draft
            .update(cx, |s, cx| s.set_value("", window, cx));
        let host = client.generation;
        let stream = self.zots.stream_generation.wrapping_add(1);
        self.zots.stream_generation = stream;
        self.zots.detail_request = self.zots.detail_request.wrapping_add(1);
        self.zots.loading = false;
        self.zots.turns.insert(
            agent_id.clone(),
            ZotTurn {
                prompt: content.clone(),
                reply: String::new(),
                active_tool: None,
            },
        );
        self.zots.error = None;
        self.zots.scroll.scroll_to_bottom();

        let (tx, mut rx) = futures::channel::mpsc::unbounded::<ZotStreamChunk>();
        let aid = agent_id.clone();
        let overview_client = client.clone();
        let handle = self.runtime.spawn(async move {
            let resp = checked(
                client
                    .request(
                        Method::POST,
                        &format!("/api/v1/automations/agents/{aid}/messages/stream"),
                    )
                    .header("accept", "text/event-stream")
                    .json(&json!({"content": content})),
            )
            .await?;
            read_zot_stream(resp, tx).await?;
            let overview = crate::domains::agents::requests::zot_overview(&overview_client)
                .await
                .ok();
            anyhow::Ok(overview)
        });
        self.zots
            .stream_aborts
            .insert(agent_id.clone(), (stream, handle.abort_handle()));

        cx.spawn(async move |this, cx| {
            while let Some(chunk) = rx.next().await {
                if this
                    .update(cx, |v, cx| {
                        let current_stream = v
                            .zots
                            .stream_aborts
                            .get(&agent_id)
                            .is_some_and(|(gen_id, _)| *gen_id == stream);
                        if v.connection_generation == host && current_stream {
                            let selected = v.zots.selected_id.as_deref() == Some(&agent_id);
                            let follow = selected && v.zot_is_near_bottom();
                            if let Some(turn) = v.zots.turns.get_mut(&agent_id) {
                                match chunk {
                                    ZotStreamChunk::Delta(delta) => {
                                        turn.active_tool = None;
                                        turn.reply.push_str(&delta);
                                    }
                                    ZotStreamChunk::Tool { tool, status } => {
                                        if matches!(
                                            status.as_str(),
                                            "completed" | "failed" | "done"
                                        ) {
                                            turn.active_tool = None;
                                        } else if !tool.trim().is_empty() {
                                            turn.active_tool = Some(tool);
                                        }
                                    }
                                }
                            }
                            if selected {
                                if follow {
                                    v.zots.scroll.scroll_to_bottom();
                                }
                                cx.notify();
                            }
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                let current_stream = v
                    .zots
                    .stream_aborts
                    .get(&agent_id)
                    .is_some_and(|(gen_id, _)| *gen_id == stream);
                if v.connection_generation != host || !current_stream {
                    return;
                }
                v.zots.stream_aborts.remove(&agent_id);
                v.zots.turns.remove(&agent_id);
                match result {
                    Ok(Some(overview)) if v.page == Page::Zots => {
                        v.panel = overview;
                    }
                    Ok(None) | Ok(Some(_)) => {}
                    Err(e) if v.zots.selected_id.as_deref() == Some(&agent_id) => {
                        v.zots.error = Some(format!("{e:#}"));
                    }
                    Err(_) => {}
                }
                if v.zots.selected_id.as_deref() != Some(&agent_id) {
                    cx.notify();
                    return;
                }
                v.zot_load_detail(&agent_id, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn zot_mutate(&mut self, method: Method, path: String, body: Value, cx: &mut Context<Self>) {
        if self.zots.loading {
            self.zots.error = Some("Wait for the current Zot action to finish.".into());
            cx.notify();
            return;
        }
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let selected = self.zots.selected_id.clone();
        let host = client.generation;
        let request = self.zots.detail_request.wrapping_add(1);
        self.zots.detail_request = request;
        self.zots.loading = true;
        self.zots.error = None;
        let handle = self.runtime.spawn(async move {
            let req = client.request(method, &path);
            let req = if body.is_null() { req } else { req.json(&body) };
            let response = checked(req).await?;
            let result = response.json::<Value>().await.unwrap_or(Value::Null);
            let overview = crate::domains::agents::requests::zot_overview(&client).await?;
            anyhow::Ok((overview, result))
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if !v.zot_detail_current(host, request, selected.as_deref()) {
                    return;
                }
                v.zots.loading = false;
                if v.page != Page::Zots {
                    return;
                }
                match result {
                    Ok((overview, result)) => {
                        v.panel = overview;
                        if let Some(summary) = result["summary"]
                            .as_str()
                            .or_else(|| result["summary_text"].as_str())
                            .filter(|summary| !summary.is_empty())
                        {
                            v.notice = summary.to_owned();
                        }
                        if let Some(id) =
                            selected.filter(|id| v.zots.selected_id.as_ref() == Some(id))
                        {
                            v.zot_load_detail(&id, cx);
                        }
                    }
                    Err(e) => v.zots.error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn zots_sidebar_head(
        &self,
        area: Stateful<Div>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        if self.panel["settings"]["persistent_agent_enabled"] != true {
            return area.pt(px(space::SM));
        }
        let slots = self.panel["access"]["available_additional_slots"]
            .as_i64()
            .unwrap_or(0);
        let can_add = self.can_create_zot();
        area.child(
            crate::ember::sidebar_head().child(
                row().child(
                    crate::ember::sidebar_new("new-zot-workspace", "New Zot", cx)
                        .disabled(!can_add || self.zots.loading)
                        .tooltip(match slots {
                            _ if !can_add => "This host has no room for another Zot".to_owned(),
                            1 => "Create a named Zot. This host has room for 1 more.".to_owned(),
                            _ => {
                                format!("Create a named Zot. This host has room for {slots} more.")
                            }
                        })
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.zots.creating = true;
                            cx.notify();
                        })),
                ),
            ),
        )
        .child(
            crate::ember::sidebar_label("Zots", cx)
                .when(self.zots.loading, |r| r.child(crate::ember::spinner(cx))),
        )
    }

    pub fn zots_sidebar_list(&self, cx: &Context<Self>) -> Div {
        if self.panel["settings"]["persistent_agent_enabled"] != true {
            return column();
        }
        let mut agents: Vec<&Value> = self.panel["agents"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[])
            .iter()
            .collect();
        agents.sort_by_key(|agent| {
            (
                agent["is_primary"] != true,
                agent["status"] == "retired",
                agent["created_at"].as_str().unwrap_or_default().to_owned(),
            )
        });
        let can_add = self.can_create_zot();
        let mut active_list = column().gap(px(2.));
        let mut retired_list = column().gap(px(2.));
        let mut has_active = false;
        let mut has_retired = false;
        let goals = panels::entries(&self.panel["goals"]);
        for (i, agent) in agents.iter().enumerate() {
            let id = text(&agent["id"]);
            let name = text(&agent["name"]);
            let status = text(&agent["status"]);
            let unread = self.panel["unread_counts"][&id]
                .as_u64()
                .or_else(|| agent["unread_count"].as_u64())
                .unwrap_or(0);
            let selected = self.zots.selected_id.as_deref() == Some(id.as_str());
            if status == "retired" {
                has_retired = true;
                let restore_id = id.clone();
                retired_list = retired_list.child(
                    row()
                        .w_full()
                        .px_2()
                        .py_1()
                        .gap_2()
                        .justify_between()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(cx.theme().muted_foreground)
                                .child(name),
                        )
                        .child(
                            icon_button(("restore-zot", i), Glyph::RotateCcw, "Restore Zot")
                                .ghost()
                                .size(px(ember::size::ICON_TARGET))
                                .text_color(cx.theme().muted_foreground)
                                .disabled(!can_add || self.zots.loading)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.zot_mutate(
                                        Method::POST,
                                        format!("/api/v1/automations/agents/{restore_id}/restore"),
                                        json!({}),
                                        cx,
                                    );
                                })),
                        ),
                );
                continue;
            }
            let click_id = id.clone();
            let menu_id = id.clone();
            let menu_name = name.clone();
            let is_primary = agent["is_primary"] == true;
            let weak = cx.weak_entity();
            let goal_count = goals
                .iter()
                .filter(|goal| goal["agent_id"] == id && goal["status"] == "active")
                .count();
            let host_off = self.panel["settings"]["enabled"] == false;
            let subtitle = if host_off {
                "Automations are off".to_owned()
            } else if status == "paused" {
                "Paused".to_owned()
            } else if goal_count > 0 {
                format!(
                    "{goal_count} active {}",
                    if goal_count == 1 { "task" } else { "tasks" }
                )
            } else {
                "Ready to chat".to_owned()
            };
            let dot = if status == "active" && !host_off {
                cx.theme().success
            } else {
                cx.theme().warning
            };
            let active = selected;
            has_active = true;
            let nav_button = crate::ember::button(("zot-nav", i))
                .ghost()
                .cursor_pointer()
                .w_full()
                .h(px(46.))
                .px(px(8.))
                .rounded(px(radius::CONTROL))
                .when(active, |b| {
                    b.bg(cx.theme().accent).text_color(cx.theme().primary)
                })
                .toggled(active)
                .accessibility_label(name.clone())
                .tooltip(name.clone())
                .child(
                    row()
                        .w_full()
                        .gap_2()
                        .min_w_0()
                        .child(div().size(px(8.)).rounded_full().bg(dot).flex_shrink_0())
                        .child(
                            column()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    row()
                                        .gap_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(type_scale::BODY))
                                                .font_weight(if active {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .child(name.clone()),
                                        )
                                        .when(agent["is_primary"] == true, |r| {
                                            r.child(crate::ember::badge(
                                                "Primary",
                                                crate::ember::Tone::Accent,
                                                cx,
                                            ))
                                        })
                                        .when(unread > 0, |r| {
                                            r.child(crate::ember::badge(
                                                unread.to_string(),
                                                crate::ember::Tone::Accent,
                                                cx,
                                            ))
                                        }),
                                )
                                .child(caption(subtitle, cx)),
                        ),
                )
                .on_click(cx.listener(move |v, _, window, cx| {
                    v.select_zot(click_id.clone(), window, cx);
                }));
            active_list =
                active_list.child(div().child(nav_button.context_menu(move |mut menu, _, _| {
                    let rename_id = menu_id.clone();
                    let rename_name = menu_name.clone();
                    let rename_weak = weak.clone();
                    let retire_id = menu_id.clone();
                    let retire_weak = weak.clone();
                    let retire_name = menu_name.clone();
                    menu =
                        menu.item(PopupMenuItem::new("Rename").on_click(move |_, window, cx| {
                            let id = rename_id.clone();
                            let _ = rename_weak.update(cx, |v, cx| {
                                v.select_zot(id.clone(), window, cx);
                                v.zots.tab = ZotTab::Settings;
                                v.zots.edit_name.update(cx, |field, cx| {
                                    field.set_value(rename_name.clone(), window, cx);
                                });
                                v.zots.edit_name.read(cx).focus_handle(cx).focus(window, cx);
                                cx.notify();
                            });
                        }));
                    if !is_primary {
                        menu = menu.separator().item(
                            PopupMenuItem::new("Retire Zot").danger().on_click(
                                move |_, window, cx| {
                                    let id = retire_id.clone();
                                    let _ = retire_weak.update(cx, |v, cx| {
                                        v.select_zot(id.clone(), window, cx);
                                        v.zots.tab = ZotTab::Settings;
                                        v.zots.confirm_action = Some(format!("retire-{id}"));
                                        cx.notify();
                                    });
                                },
                            ),
                        );
                    }
                    let _ = &retire_name;
                    menu
                })));
        }
        column()
            .gap_2()
            .when(!has_active && !has_retired, |body| {
                body.child(crate::ember::empty_state(
                    Glyph::Sparkles,
                    "No Zots yet",
                    "Create a named Zot to give it its own role, tasks, and tools.",
                    cx,
                ))
            })
            .child(active_list)
            .when(has_retired, |d| {
                d.child(caption("Retired Zots", cx).px(px(10.)).pt_2())
                    .child(retired_list)
            })
    }

    pub fn zots_workspace(&self, window: &Window, cx: &Context<Self>) -> Div {
        if self.panel["settings"]["persistent_agent_enabled"] == false {
            return column().items_center().p(px(space::LG)).child(
                section_card(cx)
                    .w_full()
                    .max_w(px(640.))
                    .child(panel_title(Glyph::Sparkles, "Meet Zot", cx))
                    .child(hint(
                        "Zot is a persistent assistant that chats with you, watches ongoing tasks, and posts proactive updates when something changes.",
                        cx,
                    ))
                    .child(caption(
                        format!(
                            "Enable persistent Zots on {} to get started.",
                            self.host_name()
                        ),
                        cx,
                    ))
                    .child(crate::ember::field_label("Optional custom name for your primary Zot", cx))
                    .child(crate::ember::field(&self.zots.onboarding_name, cx))
                    .child(
                        row()
                            .gap_2()
                            .child(
                                task(
                                    "zot-enable",
                                    "Enable Zot",
                                    Command::EnableZot(
                                        self.zots.onboarding_name.read(cx).value().trim().to_owned(),
                                    ),
                                    cx,
                                )
                                .map(|b| crate::ember::accent_tint(b, cx))
                                .disabled(
                                    self.busy
                                        || self.panel["access"]["persistent_agent_allowed"]
                                            == false,
                                ),
                            )
                            .child(task(
                                "zot-setup-automations",
                                "Automations settings…",
                                Command::Visit(Page::Preferences(settings::Section::Automations)),
                                cx,
                            )),
                    )
                    .when(
                        self.panel["access"]["persistent_agent_allowed"] == false,
                        |d| {
                            d.child(caption(
                                self.panel["access"]["reason"].as_str().unwrap_or(
                                    "An administrator has not enabled Zot for this account.",
                                ),
                                cx,
                            ))
                        },
                    ),
            );
        }
        let agents = self.panel["agents"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let selected_agent = self
            .zots
            .selected_id
            .as_ref()
            .and_then(|id| agents.iter().find(|a| a["id"] == *id))
            .or_else(|| agents.iter().find(|a| a["status"] != "retired"));

        let Some(agent) = selected_agent.filter(|_| !self.zots.creating) else {
            return self.zot_creation_form(selected_agent.is_some(), cx);
        };

        let agent_id = text(&agent["id"]);
        let name = text(&agent["name"]);
        let status = text(&agent["status"]);
        let settings = &self.panel["settings"];
        let stopped = !settings["stopped_at"].is_null();
        let paused_global = settings["paused"] == true;
        let disabled_host = settings["enabled"] == false;
        let launch_blocked = self.panel["host_resources"]["launch_blocked_reason"]
            .as_str()
            .filter(|reason| !reason.is_empty())
            .map(str::to_owned);

        let tab_bar = group(cx)
            .child(
                segment("zot-tab-chat", "Chat", self.zots.tab == ZotTab::Chat, cx).on_click(
                    cx.listener(|v, _, _, cx| {
                        v.zots.tab = ZotTab::Chat;
                        v.reload_selected_zot(cx);
                        cx.notify();
                    }),
                ),
            )
            .child(
                segment("zot-tab-tasks", "Tasks", self.zots.tab == ZotTab::Tasks, cx).on_click(
                    cx.listener(|v, _, _, cx| {
                        v.zots.tab = ZotTab::Tasks;
                        cx.notify();
                    }),
                ),
            )
            .child(
                segment(
                    "zot-tab-settings",
                    "Settings",
                    self.zots.tab == ZotTab::Settings,
                    cx,
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    v.zots.tab = ZotTab::Settings;
                    cx.notify();
                })),
            );

        let header = row()
            .flex_shrink_0()
            .gap_3()
            .flex_wrap()
            .px_5()
            .py_3()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                row()
                    .gap_2()
                    .min_w_0()
                    .flex_1()
                    .child(div().size(px(9.)).flex_shrink_0().rounded_full().bg(
                        if status == "active" && !disabled_host {
                            cx.theme().success
                        } else {
                            cx.theme().warning
                        },
                    ))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(name.clone()),
                    )
                    .when(agent["is_primary"] == true, |d| {
                        d.child(
                            caption("Primary", cx)
                                .bg(cx.theme().muted)
                                .rounded(px(5.))
                                .px_2()
                                .py_1(),
                        )
                    })
                    .when(status != "active" && !status.is_empty(), |r| {
                        r.child(
                            caption(goal_status_label(&status), cx)
                                .rounded(px(4.))
                                .bg(cx.theme().accent)
                                .text_color(cx.theme().primary)
                                .px_2()
                                .py(px(2.)),
                        )
                    })
                    .child({
                        let rename_val = name.clone();
                        icon_button("zot-rename-header", Glyph::Pencil, "Rename Zot")
                            .ghost()
                            .tooltip("Rename Zot in Settings")
                            .on_click(cx.listener(move |v, _, window, cx| {
                                v.zots.tab = ZotTab::Settings;
                                v.zots.edit_name.update(cx, |field, cx| {
                                    field.set_value(rename_val.clone(), window, cx);
                                });
                                v.zots.edit_name.read(cx).focus_handle(cx).focus(window, cx);
                                cx.notify();
                            }))
                    }),
            )
            .child(tab_bar);

        let content = match self.zots.tab {
            ZotTab::Chat => self.zot_chat_pane(&agent_id, &name, window, cx),
            ZotTab::Tasks => self.zot_tasks_pane(&agent_id, cx),
            ZotTab::Settings => self.zot_settings_pane(agent, cx),
        };

        let host_banner = if stopped {
            Some((
                format!(
                    "Zot is stopped on {}. Resume background work to run tasks and chat.",
                    self.host_name()
                ),
                "Resume",
                json!({"enabled": true, "paused": false, "onboarding_completed": true}),
            ))
        } else if disabled_host {
            Some((
                format!(
                    "Automations are disabled on {}. Enable them to use Zot.",
                    self.host_name()
                ),
                "Enable",
                json!({"enabled": true, "paused": false, "onboarding_completed": true}),
            ))
        } else if paused_global {
            Some((
                "Host automations are paused. Resume them to continue background work.".into(),
                "Resume",
                Value::Null,
            ))
        } else {
            None
        };
        let allowed_tools_empty = agent["allowed_tools"].as_array().is_none_or(Vec::is_empty);
        let enable_tools_id = agent_id.clone();
        let host_banner = host_banner.map(|(message, action_label, patch)| {
            row()
                .mx_5()
                .my_3()
                .gap_2()
                .items_center()
                .px_3()
                .py_2()
                .rounded(px(9.))
                .bg(cx.theme().warning.opacity(0.10))
                .border_1()
                .border_color(cx.theme().warning.opacity(0.32))
                .child(
                    Icon::new(Glyph::TriangleAlert)
                        .small()
                        .text_color(cx.theme().warning),
                )
                .child(div().flex_1().min_w_0().text_size(px(12.)).child(message))
                .child(
                    control("zot-host-recover", action_label, true, cx)
                        .disabled(self.busy || self.zots.loading)
                        .on_click(cx.listener({
                            let patch = patch.clone();
                            let system_timezone = self.panel["system_timezone"]
                                .as_str()
                                .filter(|zone| !zone.is_empty())
                                .map(str::to_owned);
                            let system_offset = self.panel["system_utc_offset_minutes"].as_i64();
                            move |v, _, _, cx| {
                                if patch.is_null() {
                                    v.zot_mutate(
                                        Method::POST,
                                        "/api/v1/automations/resume".into(),
                                        json!({}),
                                        cx,
                                    );
                                } else {
                                    let (fallback_timezone, fallback_offset) = local_timezone();
                                    let timezone =
                                        system_timezone.clone().unwrap_or(fallback_timezone);
                                    let offset = system_offset.unwrap_or(fallback_offset);
                                    let mut body = patch.clone();
                                    body["timezone"] = json!(timezone);
                                    body["utc_offset_minutes"] = json!(offset);
                                    v.zot_mutate(
                                        Method::PUT,
                                        "/api/v1/automations/settings".into(),
                                        body,
                                        cx,
                                    );
                                }
                            }
                        })),
                )
                .child(task(
                    "zot-host-automations",
                    "Automations…",
                    Command::Visit(Page::Preferences(settings::Section::Automations)),
                    cx,
                ))
        });
        column()
            .size_full()
            .min_h_0()
            .child(header)
            .when_some(host_banner, |d, banner| d.child(banner))
            .when_some(launch_blocked, |d, reason| {
                d.child(
                    crate::ember::notice_kind(reason, crate::ember::NoticeKind::Warning, cx)
                        .mx_5()
                        .my_3(),
                )
            })
            .when(allowed_tools_empty && self.zots.tab != ZotTab::Settings, |d| {
                d.child(
                    row()
                        .id("zot-no-tools-warning")
                        .mx_5()
                        .my_3()
                        .gap_2()
                        .items_center()
                        .px_3()
                        .py_2()
                        .rounded(px(9.))
                        .bg(cx.theme().warning.opacity(0.10))
                        .border_1()
                        .border_color(cx.theme().warning.opacity(0.32))
                        .child(
                            Icon::new(Glyph::TriangleAlert)
                                .small()
                                .text_color(cx.theme().warning),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.))
                                .child("No web or extra tools are enabled for this Zot. It can still manage its own tasks, but cannot browse or use host tools."),
                        )
                        .child(
                            control("zot-enable-web-tools", "Enable web access", true, cx)
                                .disabled(self.busy || self.zots.loading)
                                .on_click(cx.listener({
                                    let enable_tools_id = enable_tools_id.clone();
                                    move |v, _, _, cx| {
                                        v.zot_mutate(
                                            Method::PATCH,
                                            format!(
                                                "/api/v1/automations/agents/{enable_tools_id}"
                                            ),
                                            json!({"allowed_tools": DEFAULT_ZOT_TOOLS}),
                                            cx,
                                        );
                                    }
                                })),
                        )
                        .child(
                            control("zot-choose-tools", "Choose tools", false, cx).on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.zots.tab = ZotTab::Settings;
                                    cx.notify();
                                }),
                            ),
                        ),
                )
            })
            .when_some(self.zots.error.as_ref(), |d, err| {
                d.child(
                    crate::ember::notice_kind(err.clone(), crate::ember::NoticeKind::Error, cx)
                        .mx_5()
                        .my_3(),
                )
            })
            .child(content)
    }

    fn zot_avatar(user: bool, cx: &App) -> Div {
        if user {
            return avatar(true, cx);
        }
        card(cx, 8.)
            .flex()
            .items_center()
            .justify_center()
            .size(px(28.))
            .flex_shrink_0()
            .bg(cx.theme().accent)
            .border_color(cx.theme().primary.opacity(0.3))
            .child(
                Icon::new(Glyph::Sparkles)
                    .with_size(px(14.))
                    .text_color(cx.theme().primary),
            )
    }

    fn zot_chat_pane(
        &self,
        agent_id: &str,
        name: &str,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let turn = self.zots.turns.get(agent_id);
        let mut thread = column()
            .id("zot-chat-scroll")
            .track_scroll(&self.zots.scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .items_center()
            .gap(px(space::LG + space::SM))
            .px(px(space::LG + space::SM))
            .py(px(space::LG));

        let goals = panels::entries(&self.panel["goals"]);
        if self.zots.messages_has_more || self.zots.messages_loading_more {
            let remaining = (self.zots.messages_total - self.zots.messages.len() as i64).max(0);
            thread = thread.child(
                row().justify_center().child(
                    control(
                        "zot-load-older",
                        if self.zots.messages_loading_more {
                            "Loading older messages…".to_owned()
                        } else if remaining > 0 {
                            format!("Load older messages ({remaining})")
                        } else {
                            "Load older messages".to_owned()
                        },
                        false,
                        cx,
                    )
                    .disabled(self.zots.messages_loading_more)
                    .on_click(cx.listener(|v, _, _, cx| v.load_older_zot_messages(cx))),
                ),
            );
        }
        if self.zots.loading && self.zots.messages.is_empty() {
            thread = thread.child(caption("Loading messages…", cx));
        } else if self.zots.messages.is_empty() && turn.is_none() {
            let description = format!(
                "Message {name} directly, ask it to add or update ongoing tasks, and receive proactive updates here when something changes."
            );
            let intro = column()
                .flex_1()
                .items_center()
                .justify_center()
                .text_center()
                .gap(px(space::MD))
                .py(px(48.))
                .flex_shrink_0()
                .child(
                    Icon::new(Glyph::Sparkles)
                        .with_size(px(32.))
                        .text_color(cx.theme().primary),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(type_scale::TITLE))
                        .line_height(relative(1.2))
                        .child(format!("Chat with {name}")),
                )
                .child(
                    div()
                        .max_w(px(440.))
                        .text_color(cx.theme().secondary_foreground.opacity(0.8))
                        .child(description),
                )
                .child(
                    row().gap_2().flex_wrap().justify_center().children(
                        [
                            "Add a daily task to prepare a morning briefing on my active goals",
                            if goals.iter().any(|g| g["agent_id"] == agent_id) {
                                "Summarize the tasks you are currently tracking"
                            } else {
                                "Help me set up my first ongoing task"
                            },
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(i, prompt)| {
                            let aid = agent_id.to_owned();
                            control(("zot-starter", i), prompt, false, cx).on_click(cx.listener(
                                move |v, _, w, cx| {
                                    v.zot_send_prompt(aid.clone(), prompt.to_owned(), w, cx)
                                },
                            ))
                        }),
                    ),
                );
            thread = thread.child(intro);
        }
        for (i, msg) in self.zots.messages.iter().enumerate() {
            let user = msg["role"] == "user";
            let kind = text(&msg["kind"]);
            let request = kind == "needs_input" || msg["needs_input"] == true;
            let pending_goal = goals.iter().find(|goal| {
                request && goal["id"] == msg["goal_id"] && goal["status"] == "needs_input"
            });
            let needs_input = pending_goal.is_some();
            let proactive = matches!(kind.as_str(), "proactive" | "task_update");
            let body = text(&msg["content"]);
            let label = if user {
                "You".to_owned()
            } else {
                name.to_owned()
            };
            let badge = if user {
                ""
            } else if needs_input {
                "Needs your input"
            } else if request {
                "Input resolved"
            } else if proactive {
                "Proactive update"
            } else {
                ""
            };
            let msg_time = msg["created_at_ms"]
                .as_i64()
                .filter(|ms| *ms > 0)
                .map(crate::ember::format_datetime_millis)
                .unwrap_or_else(|| crate::ember::humanize_timestamp(&text(&msg["created_at"])));
            let msg_model = msg["model"]
                .as_str()
                .filter(|model| !model.is_empty())
                .map(crate::ember::model_name);
            let header = row()
                .gap_2()
                .flex_wrap()
                .h(px(26.))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(13.))
                        .child(label),
                )
                .when(!badge.is_empty(), |r| {
                    r.child(
                        caption(badge, cx).when(needs_input, |c| c.text_color(cx.theme().primary)),
                    )
                })
                .when_some(msg_model, |r, model| r.child(caption(model, cx)))
                .when(!msg_time.is_empty(), |r| r.child(caption(msg_time, cx)));
            let tool_events = panels::entries(&msg["tool_events"]);
            let mut content = column().min_w_0().flex_1().gap(px(space::XS)).child(header);
            if !tool_events.is_empty() {
                let mut events = column().gap(px(2.));
                for event in tool_events {
                    events = events.child(caption(
                        format!(
                            "{} {}",
                            if event["ok"] == true { "✓" } else { "×" },
                            text(&event["summary"])
                        ),
                        cx,
                    ));
                }
                content = content.child(events);
            }
            content = content
                .when(!body.is_empty(), |d| {
                    d.child(markdown(("zot-msg", i), &body))
                })
                .when(request, |d| {
                    d.child(
                        control(("zot-msg-settings", i), "Open settings", false, cx).on_click(
                            cx.listener(|v, _, _, cx| {
                                v.zots.tab = ZotTab::Settings;
                                cx.notify();
                            }),
                        ),
                    )
                })
                .when_some(pending_goal, |d, goal| {
                    d.child(div().pt_1().child(self.zot_review_response(i, goal, cx)))
                });
            thread = thread.child(
                row()
                    .id(("zot-row", i))
                    .w_full()
                    .max_w(px(780.))
                    .flex_shrink_0()
                    .items_start()
                    .gap_3()
                    .child(Self::zot_avatar(user, cx))
                    .child(content),
            );
        }

        if let Some(turn) = turn {
            thread = thread.child(
                row()
                    .w_full()
                    .max_w(px(780.))
                    .flex_shrink_0()
                    .items_start()
                    .gap_3()
                    .child(Self::zot_avatar(true, cx))
                    .child(
                        column()
                            .min_w_0()
                            .flex_1()
                            .gap(px(space::XS))
                            .child(caption("You", cx))
                            .child(markdown("zot-stream-prompt", &turn.prompt)),
                    ),
            );
            thread = thread.child(
                row()
                    .w_full()
                    .max_w(px(780.))
                    .flex_shrink_0()
                    .items_start()
                    .gap_3()
                    .child(Self::zot_avatar(false, cx))
                    .child(
                        column()
                            .min_w_0()
                            .flex_1()
                            .gap(px(space::XS))
                            .child(
                                row()
                                    .gap_2()
                                    .h(px(26.))
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_size(px(13.))
                                            .child(name.to_owned()),
                                    )
                                    .child(caption(
                                        turn.active_tool
                                            .as_deref()
                                            .map(|tool| {
                                                format!("Using {}…", tool.replace('_', " "))
                                            })
                                            .unwrap_or_else(|| "Replying…".to_owned()),
                                        cx,
                                    )),
                            )
                            .when(!turn.reply.is_empty(), |d| {
                                d.child(markdown("zot-stream", &turn.reply))
                            }),
                    ),
            );
        }

        let focused = self.zots.draft.read(cx).focus_handle(cx).is_focused(window);
        let send_disabled = turn.is_some() || self.zots.draft.read(cx).value().trim().is_empty();
        let composer = column()
            .w_full()
            .items_center()
            .px(px(space::LG + space::SM))
            .pt(px(space::SM))
            .pb(px(space::MD))
            .flex_shrink_0()
            .child(
                card(cx, radius::CARD)
                    .flex()
                    .w_full()
                    .max_w(px(780.))
                    .px(px(space::MD))
                    .py(px(space::SM))
                    .border_color(if focused {
                        cx.theme().primary.opacity(0.45)
                    } else {
                        cx.theme().input
                    })
                    .gap_2()
                    .items_end()
                    .child(
                        div().flex_1().child(
                            Textarea::new(&self.zots.draft)
                                .appearance(false)
                                .p_0()
                                .bordered(false)
                                .text_size(px(type_scale::BODY)),
                        ),
                    )
                    .when(turn.is_some(), |row| {
                        row.child(
                            icon_button("zot-stop", Glyph::Square, "Stop reply")
                                .danger()
                                .tooltip("Stop replying")
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.stop_zot_stream(cx);
                                })),
                        )
                    })
                    .child(
                        icon_button("zot-send", Glyph::ArrowUp, "Send")
                            .primary()
                            .tooltip("Send (Return) · Shift+Return for a new line")
                            .disabled(send_disabled)
                            .when(send_disabled, |b| {
                                b.bg(cx.theme().muted)
                                    .text_color(cx.theme().muted_foreground)
                            })
                            .on_click(cx.listener(|v, _, window, cx| {
                                v.zot_send_message(window, cx);
                            })),
                    ),
            );

        column().flex_1().min_h_0().child(thread).child(composer)
    }

    fn zot_review_response(&self, index: usize, goal: &Value, cx: &Context<Self>) -> Div {
        let goal_id = text(&goal["id"]);
        let responding = self.zots.steer_goal.as_deref() == Some(goal_id.as_str());
        let toggle_id = goal_id.clone();
        let resume_id = goal_id.clone();
        let note = text(&goal["steering_note"]);
        let steer_path = format!("/api/v1/automations/goals/{goal_id}/steer");
        column()
            .gap(px(space::SM))
            .child(
                row()
                    .gap(px(space::SM))
                    .flex_wrap()
                    .child(
                        control(
                            ("zot-respond", index),
                            if responding {
                                "Cancel"
                            } else {
                                "Respond & resume"
                            },
                            !responding,
                            cx,
                        )
                        .disabled(self.zots.loading)
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.zots.steer_goal = (!responding).then(|| toggle_id.clone());
                                view.zots.steer_input.update(cx, |field, cx| {
                                    field.set_value(note.clone(), window, cx)
                                });
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        control(("zot-resume", index), "Run review now", false, cx)
                            .disabled(self.zots.loading)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.zot_mutate(
                                    Method::POST,
                                    format!("/api/v1/automations/goals/{resume_id}/run"),
                                    json!({}),
                                    cx,
                                );
                            })),
                    ),
            )
            .when(responding, |body| {
                body.child(
                    row()
                        .gap(px(space::SM))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(crate::ember::field(&self.zots.steer_input, cx)),
                        )
                        .child(
                            control(("zot-response-send", index), "Send & resume", true, cx)
                                .disabled(self.zots.loading)
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    let note =
                                        view.zots.steer_input.read(cx).value().trim().to_owned();
                                    if !note.is_empty() && !view.zots.loading {
                                        view.zots.steer_goal = None;
                                        view.zots
                                            .steer_input
                                            .update(cx, |s, cx| s.set_value("", window, cx));
                                        view.zot_mutate(
                                            Method::POST,
                                            steer_path.clone(),
                                            json!({"note":note}),
                                            cx,
                                        );
                                    }
                                })),
                        ),
                )
            })
    }

    fn zot_tasks_pane(&self, agent_id: &str, cx: &Context<Self>) -> Div {
        let mut body = column()
            .id("zot-tasks-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_5()
            .gap_3();

        let aid_create = agent_id.to_owned();
        let mut cadence_row = row().gap_2().flex_wrap();
        for (label, mins) in [
            ("4h", 240u64),
            ("6h", 360),
            ("8h", 480),
            ("10h", 600),
            ("12h", 720),
            ("16h", 960),
            ("20h", 1200),
            ("Daily", 1440),
            ("2 days", 2880),
            ("3 days", 4320),
            ("4 days", 5760),
            ("5 days", 7200),
            ("6 days", 8640),
            ("Weekly", 10080),
            ("2 weeks", 20160),
            ("3 weeks", 30240),
            ("4 weeks", 40320),
        ] {
            cadence_row = cadence_row.child(
                control(
                    ("cadence", mins as usize),
                    label,
                    self.zots.goal_cadence_mins == mins,
                    cx,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.zots.goal_cadence_mins = mins;
                    cx.notify();
                })),
            );
        }
        if !self.zots.creating_goal {
            body = body.child(
                row().justify_end().child(
                    control("zot-show-goal-form", "Add Task…", false, cx)
                        .disabled(self.zots.loading)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.zots.creating_goal = true;
                            cx.notify();
                        })),
                ),
            );
        } else {
            body = body.child(
                section_card(cx)
                    .child(
                        row()
                            .justify_between()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("New Task / Goal"),
                            )
                            .child(control("zot-hide-goal-form", "Cancel", false, cx).on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.zots.creating_goal = false;
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(crate::ember::field_label("Task title", cx))
                    .child(crate::ember::field(&self.zots.goal_title, cx))
                    .child(crate::ember::field_label("What should this Zot do?", cx))
                    .child(crate::ember::field(&self.zots.goal_prompt, cx))
                    .child(crate::ember::field_label("Success criteria (optional)", cx))
                    .child(crate::ember::field(&self.zots.goal_criteria, cx))
                    .child(crate::ember::field_label("Review cadence", cx))
                    .child(cadence_row)
                    .child(
                        control("zot-add-goal", "Create Task", true, cx)
                            .disabled(
                                self.zots.loading
                                    || self.zots.goal_title.read(cx).value().trim().is_empty(),
                            )
                            .on_click(cx.listener(move |v, _, window, cx| {
                                let body = zot_goal_body(
                                    &v.zots.goal_title.read(cx).value(),
                                    &v.zots.goal_prompt.read(cx).value(),
                                    &v.zots.goal_criteria.read(cx).value(),
                                    v.zots.goal_cadence_mins,
                                );
                                v.zots
                                    .goal_title
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                                v.zots
                                    .goal_prompt
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                                v.zots
                                    .goal_criteria
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                                v.zots.creating_goal = false;
                                v.zot_mutate(
                                    Method::POST,
                                    format!("/api/v1/automations/agents/{aid_create}/goals"),
                                    body,
                                    cx,
                                );
                            })),
                    ),
            );
        }

        let goals: Vec<&Value> = self.panel["goals"]
            .as_array()
            .map(|list| list.iter().filter(|g| g["agent_id"] == agent_id).collect())
            .unwrap_or_default();

        let mut goals_card = section_card(cx).child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("Goals ({})", goals.len())),
        );
        if goals.is_empty() {
            goals_card = goals_card.child(caption("No goals assigned to this Zot yet.", cx));
        }
        for (i, goal) in goals.iter().enumerate() {
            let gid = text(&goal["id"]);
            let title = text(&goal["title"]);
            let status = text(&goal["status"]);
            let summary = text(&goal["progress_summary"]);
            let instructions = text(&goal["instructions"]);
            let criteria = text(&goal["success_criteria"]);
            let cadence = goal["cadence_minutes"].as_u64().unwrap_or_default();
            let steering_note = text(&goal["steering_note"]);
            let resumable = status == "paused" || status == "needs_input";
            let toggle_status = if resumable { "active" } else { "paused" };
            let toggle_id = gid.clone();
            let complete_id = gid.clone();
            let tone = goal_status_tone(&status);
            let next_review = goal_review_label(goal, chrono::Utc::now().timestamp_millis());
            let steering = self.zots.steer_goal.as_deref() == Some(gid.as_str());
            let run_id = gid.clone();
            let steer_open_id = gid.clone();
            let steer_save_id = gid.clone();
            let del_id = gid.clone();
            goals_card = goals_card.child(
                column()
                    .gap_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        row()
                            .justify_between()
                            .gap_2()
                            .child(div().font_weight(FontWeight::MEDIUM).child(title))
                            .child(crate::ember::badge(goal_status_label(&status), tone, cx)),
                    )
                    .when(cadence > 0, |d| {
                        d.child(caption(format!("Review every {}", format_cadence(cadence)), cx))
                    })
                    .when(!instructions.is_empty(), |d| {
                        d.child(caption(format!("Instructions: {instructions}"), cx))
                    })
                    .when(!summary.is_empty(), |d| d.child(caption(summary, cx)))
                    .when(!steering_note.is_empty(), |d| {
                        d.child(caption(format!("Steering queued: {steering_note}"), cx))
                    })
                    .children(next_review.map(|label| caption(label, cx)))
                    .when(!criteria.is_empty(), |d| d.child(caption(format!("Success criteria: {criteria}"), cx)))
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .min_w_0()
                            .child(
                                control(("goal-run", i), "Run Now", false, cx)
                                .disabled(self.zots.loading)
                                .on_click(
                                    cx.listener(move |v, _, _, cx| {
                                        v.zot_mutate(
                                            Method::POST,
                                            format!("/api/v1/automations/goals/{run_id}/run"),
                                            json!({}),
                                            cx,
                                        );
                                    }),
                                ),
                            )
                            .when(status != "completed", |r| {
                                r.child(
                                    control(
                                        ("goal-toggle", i),
                                        if resumable { "Resume" } else { "Pause" },
                                        false,
                                        cx,
                                    )
                                    .disabled(self.zots.loading)
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.zot_mutate(
                                            Method::PATCH,
                                            format!("/api/v1/automations/goals/{toggle_id}"),
                                            json!({"status": toggle_status}),
                                            cx,
                                        );
                                    })),
                                )
                            })
                            .when(!matches!(status.as_str(), "completed" | "archived"), |r| {
                                r.child(
                                    control(("goal-complete", i), "Complete", false, cx)
                                        .disabled(self.zots.loading)
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            v.zot_mutate(
                                                Method::PATCH,
                                                format!("/api/v1/automations/goals/{complete_id}"),
                                                json!({"status": "completed"}),
                                                cx,
                                            );
                                        })),
                                )
                            })
                            .child(
                                control(
                                    ("goal-steer", i),
                                    if status == "needs_input" { "Respond & resume" } else { "Steer" },
                                    steering || status == "needs_input",
                                    cx,
                                )
                                .on_click(cx.listener(move |v, _, window, cx| {
                                    let opening = v.zots.steer_goal.as_deref() != Some(&steer_open_id);
                                    v.zots.steer_goal = opening.then(|| steer_open_id.clone());
                                    if opening {
                                        let note = v
                                            .panel["goals"]
                                            .as_array()
                                            .and_then(|goals| {
                                                goals.iter().find(|goal| goal["id"] == steer_open_id.as_str())
                                            })
                                            .map(|goal| text(&goal["steering_note"]))
                                            .unwrap_or_default();
                                        v.zots.steer_input.update(cx, |field, cx| {
                                            field.set_value(note, window, cx)
                                        });
                                    }
                                    cx.notify();
                                })),
                            )
                            .child({
                                let confirm_key = format!("delete-goal:{del_id}");
                                let confirming =
                                    self.zots.confirm_action.as_deref() == Some(confirm_key.as_str());
                                if confirming {
                                    row()
                                        .gap_1()
                                        .child(
                                            control(("goal-del-confirm", i), "Confirm delete", true, cx)
                                                .danger()
                                                .disabled(self.zots.loading)
                                                .on_click(cx.listener(move |v, _, _, cx| {
                                                    v.zots.confirm_action = None;
                                                    v.zot_mutate(
                                                        Method::DELETE,
                                                        format!("/api/v1/automations/goals/{del_id}"),
                                                        Value::Null,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            control(("goal-del-cancel", i), "Cancel", false, cx)
                                                .on_click(cx.listener(|v, _, _, cx| {
                                                    v.zots.confirm_action = None;
                                                    cx.notify();
                                                })),
                                        )
                                } else {
                                    row().child(
                                        control(("goal-del", i), "Delete", false, cx)
                                            .danger()
                                            .disabled(self.zots.loading)
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                v.zots.confirm_action = Some(confirm_key.clone());
                                                cx.notify();
                                            })),
                                    )
                                }
                            }),
                    )
                    .when(steering, |d| {
                        d.child(
                            row()
                                .gap_2()
                                .child(div().flex_1().child(crate::ember::field(&self.zots.steer_input, cx)))
                                .child(
                                    control(("goal-steer-send", i), "Apply", true, cx).on_click(
                                        cx.listener(move |v, _, window, cx| {
                                            let note = v
                                                .zots
                                                .steer_input
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_owned();
                                            v.zots
                                                .steer_input
                                                .update(cx, |s, cx| s.set_value("", window, cx));
                                            v.zots.steer_goal = None;
                                            if !note.is_empty() {
                                                v.zot_mutate(
                                                    Method::POST,
                                                    format!(
                                                        "/api/v1/automations/goals/{steer_save_id}/steer"
                                                    ),
                                                    json!({"note": note}),
                                                    cx,
                                                );
                                            }
                                        }),
                                    ),
                                ),
                        )
                    }),
            );
        }
        body = body.child(goals_card);

        let matching_activity: Vec<&Value> = self
            .zots
            .activity
            .iter()
            .filter(|a| {
                a["agent_id"] == agent_id && (self.zots.show_quiet || a["status"] != "no_change")
            })
            .collect();
        let total_activity = matching_activity.len();
        let filtered: Vec<&Value> = matching_activity;
        let mut act_card = section_card(cx).child(
            row()
                .justify_between()
                .gap_2()
                .flex_wrap()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Background Activity"),
                )
                .child(
                    row()
                        .gap_2()
                        .child(
                            control("zot-quiet", "Show quiet checks", self.zots.show_quiet, cx)
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.zots.show_quiet = !v.zots.show_quiet;
                                    cx.notify();
                                })),
                        )
                        .child(
                            control("zot-refresh-activity", "Refresh", false, cx)
                                .disabled(self.busy || self.zots.loading)
                                .on_click(cx.listener(|v, _, _, cx| {
                                    if let Some(id) = v.zots.selected_id.clone() {
                                        v.zot_load_detail(&id, cx);
                                    }
                                })),
                        ),
                ),
        );
        if filtered.len() < total_activity
            || self.zots.activity_has_more
            || self.zots.activity_total as usize > self.zots.activity.len()
        {
            act_card = act_card.child(caption(
                format!(
                    "Showing {} matching {} · {} loaded of {} total entries",
                    filtered.len(),
                    if filtered.len() == 1 {
                        "check"
                    } else {
                        "checks"
                    },
                    self.zots.activity.len(),
                    self.zots
                        .activity_total
                        .max(self.zots.activity.len() as i64),
                ),
                cx,
            ));
        }
        if filtered.is_empty() {
            act_card = act_card.child(caption("No recent background activity.", cx));
        }
        for (i, item) in filtered.iter().enumerate() {
            let status = text(&item["status"]);
            let summary = text(&item["summary"]);
            let act_id = text(&item["id"]);
            let report_id = act_id.clone();
            let expanded = self.zots.expanded_report.as_ref() == Some(&report_id);
            let mut meta = Vec::new();
            if let Some(model) = item["model"].as_str().filter(|v| !v.is_empty()) {
                meta.push(crate::ember::model_name(model));
            }
            if let Some(tokens) = item["tokens"]
                .as_u64()
                .or_else(|| item["tokens_used"].as_u64())
            {
                meta.push(format!("{} tokens", format_count(tokens)));
            }
            if let Some(ms) = item["elapsed_ms"]
                .as_u64()
                .or_else(|| item["duration_ms"].as_u64())
            {
                meta.push(format!("{:.1}s", ms as f64 / 1000.));
            }
            act_card = act_card.child(
                row()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .justify_between()
                    .gap_2()
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap(px(space::XS))
                            .child(
                                row()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(text(&item["title"])),
                                    )
                                    .child(crate::ember::badge(
                                        status.replace('_', " "),
                                        activity_tone(&status),
                                        cx,
                                    ))
                                    .when(!local_zot_time(item).is_empty(), |r| {
                                        r.child(caption(local_zot_time(item), cx))
                                    }),
                            )
                            .when(!meta.is_empty(), |d| d.child(caption(meta.join(" · "), cx)))
                            .when(!summary.is_empty(), |d| d.child(caption(summary, cx)))
                            .when_some(
                                item["detail"].as_str().filter(|d| !d.is_empty()),
                                |body, report| {
                                    let copy_key = format!("zot-report-copy-{act_id}");
                                    body.child(
                                        control(
                                            ("zot-report", i),
                                            if expanded {
                                                "Hide report"
                                            } else {
                                                "View report"
                                            },
                                            false,
                                            cx,
                                        )
                                        .on_click(
                                            cx.listener(move |view, _, _, cx| {
                                                view.zots.expanded_report =
                                                    (!expanded).then(|| report_id.clone());
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .when(expanded, |body| {
                                        let escaped = report
                                            .replace('&', "&amp;")
                                            .replace('<', "&lt;")
                                            .replace('>', "&gt;");
                                        let copied = self.copy_feedback_is_copied(&copy_key);
                                        body.child(
                                        card(cx, radius::GROUP).p(px(space::SM)).gap(px(space::SM))
                                            .child(
                                                row().justify_between().gap_2()
                                                    .child(caption("Report", cx))
                                                    .child(crate::ember::copy_button(
                                                        ("zot-copy-report", i),
                                                        copy_key.clone(),
                                                        "Copy report",
                                                        report.to_owned(),
                                                        copied,
                                                        cx,
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .id(("zot-report-scroll", i))
                                                    .max_h(px(260.))
                                                    .overflow_y_scroll()
                                                    .child(
                                                        gpui_kit::component::text::TextView::html(
                                                            ("zot-report-text", i),
                                                            format!("<pre>{escaped}</pre>"),
                                                        )
                                                        .selectable(true)
                                                        .text_size(px(12.)),
                                                    ),
                                            ),
                                    )
                                    })
                                },
                            ),
                    )
                    .when(status == "running", |r| {
                        r.child(control(("act-cancel", i), "Cancel", false, cx).on_click(
                            cx.listener(move |v, _, _, cx| {
                                v.zot_mutate(
                                    Method::POST,
                                    format!("/api/v1/automations/activity/{act_id}/cancel"),
                                    json!({}),
                                    cx,
                                );
                            }),
                        ))
                    }),
            );
        }
        if self.zots.activity_has_more || self.zots.activity_loading_more {
            act_card = act_card.child(
                row()
                    .gap_2()
                    .pt_2()
                    .when(self.zots.activity_loading_more, |r| {
                        r.child(crate::ember::spinner(cx))
                    })
                    .child(
                        control(
                            "zot-load-more-activity",
                            if self.zots.activity_loading_more {
                                "Loading activity…"
                            } else {
                                "Load more activity"
                            },
                            false,
                            cx,
                        )
                        .disabled(self.zots.activity_loading_more)
                        .on_click(cx.listener(|v, _, _, cx| v.load_more_zot_activity(cx))),
                    ),
            );
        }
        column().flex_1().min_h_0().child(body.child(act_card))
    }

    fn zot_settings_pane(&self, agent: &Value, cx: &Context<Self>) -> Div {
        let aid = text(&agent["id"]);
        let status = text(&agent["status"]);
        let paused = status == "paused";
        let resumable = paused || status == "needs_input";
        let save_id = aid.clone();
        let toggle_id = aid.clone();
        let retire_id = aid.clone();
        let clear_id = aid.clone();
        let clear_pending = self.zots.confirm_action.as_deref() == Some("clear-chat");
        let retire_key = format!("retire-{}", aid);
        let retire_pending = self.zots.confirm_action.as_deref() == Some(retire_key.as_str());
        column().flex_1().min_h_0().child(
            column()
                .id("zot-settings-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_5()
                .gap_3()
                .child(
                    section_card(cx)
                        .child(crate::ember::field_label("Name", cx))
                        .child(crate::ember::field(&self.zots.edit_name, cx))
                        .child(crate::ember::field_label("Role", cx))
                        .child(crate::ember::field(&self.zots.edit_role, cx))
                        .child(crate::ember::field_label("Standing instructions", cx))
                        .child(crate::ember::text_area(&self.zots.edit_instructions, cx))
                        .child(self.zot_model_setting(agent, cx))
                        .child(
                            row()
                                .gap_2()
                                .child(
                                    control("zot-save-settings", "Save Settings", true, cx)
                                        .disabled(
                                            self.zots.loading
                                                || self
                                                    .zots
                                                    .edit_name
                                                    .read(cx)
                                                    .value()
                                                    .trim()
                                                    .is_empty(),
                                        )
                                        .tooltip(if self
                                            .zots
                                            .edit_name
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .is_empty()
                                        {
                                            "Enter a name for this Zot"
                                        } else {
                                            "Save name, role, and instructions"
                                        })
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            let name =
                                                v.zots.edit_name.read(cx).value().trim().to_owned();
                                            if name.is_empty() {
                                                v.zots.error =
                                                    Some("Enter a name for this Zot.".into());
                                                cx.notify();
                                                return;
                                            }
                                            let role =
                                                v.zots.edit_role.read(cx).value().trim().to_owned();
                                            let instructions = v
                                                .zots
                                                .edit_instructions
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_owned();
                                            v.zot_mutate(
                                                Method::PATCH,
                                                format!("/api/v1/automations/agents/{save_id}"),
                                                json!({
                                                    "name": name,
                                                    "role_description": role,
                                                    "instructions": instructions,
                                                }),
                                                cx,
                                            );
                                        })),
                                )
                                .when(status != "retired", |r| {
                                    r.child(
                                        control(
                                            "zot-pause-toggle",
                                            if resumable { "Resume Zot" } else { "Pause Zot" },
                                            false,
                                            cx,
                                        )
                                        .disabled(self.zots.loading)
                                        .on_click(cx.listener(
                                            move |v, _, _, cx| {
                                                let op = if resumable { "resume" } else { "pause" };
                                                v.zot_mutate(
                                                    Method::POST,
                                                    format!(
                                                        "/api/v1/automations/agents/{toggle_id}/{op}"
                                                    ),
                                                    json!({}),
                                                    cx,
                                                );
                                            },
                                        )),
                                    )
                                })
                                .when(!clear_pending, |r| {
                                    r.child(
                                        control("zot-clear-chat", "Clear Chat", false, cx)
                                            .disabled(self.zots.loading)
                                            .on_click(cx.listener(|v, _, _, cx| {
                                                v.zots.confirm_action = Some("clear-chat".into());
                                                cx.notify();
                                            })),
                                    )
                                })
                                .when(clear_pending, |r| {
                                    r.child(
                                        control("zot-clear-confirm", "Confirm clear", true, cx)
                                            .danger()
                                            .disabled(self.zots.loading)
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                v.zots.confirm_action = None;
                                                v.zot_mutate(
                                                    Method::DELETE,
                                                    format!(
                                                        "/api/v1/automations/agents/{clear_id}/messages"
                                                    ),
                                                    Value::Null,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        control("zot-clear-cancel", "Cancel", false, cx).on_click(
                                            cx.listener(|v, _, _, cx| {
                                                v.zots.confirm_action = None;
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                })
                                .when(agent["is_primary"] != true && !retire_pending, |row| {
                                    row.child(
                                        control("zot-retire", "Retire Zot", false, cx)
                                            .disabled(self.zots.loading)
                                            .tooltip("Retire this Zot and release its slot. History is kept and you can restore it later.")
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                v.zots.confirm_action = Some(retire_key.clone());
                                                cx.notify();
                                            })),
                                    )
                                })
                                .when(agent["is_primary"] != true && retire_pending, |row| {
                                    row.child(
                                        control("zot-retire-confirm", "Confirm retire", true, cx)
                                            .danger()
                                            .disabled(self.zots.loading)
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                v.zots.confirm_action = None;
                                                v.zot_mutate(
                                                    Method::POST,
                                                    format!(
                                                        "/api/v1/automations/agents/{retire_id}/retire"
                                                    ),
                                                    json!({}),
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        control("zot-retire-cancel", "Cancel", false, cx).on_click(
                                            cx.listener(|v, _, _, cx| {
                                                v.zots.confirm_action = None;
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                }),
                        ),
                )
                .child(
                    section_card(cx)
                        .child(heading("All Zots"))
                        .child(caption(
                            "Limits and schedules for every Zot are in Automations.",
                            cx,
                        ))
                        .child(
                            row()
                                .gap_2()
                                .flex_wrap()
                                .child(
                                    control("new-zot-settings", "New Zot…", false, cx)
                                        .disabled(!self.can_create_zot())
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.zots.creating = true;
                                            cx.notify();
                                        })),
                                )
                                .child(task(
                                    "zot-open-automations",
                                    "Manage Automations…",
                                    Command::Visit(Page::Preferences(
                                        settings::Section::Automations,
                                    )),
                                    cx,
                                )),
                        ),
                )
                .child(self.zot_tool_settings(agent, cx))
                .child(self.zot_resource_policy(cx)),
        )
    }

    fn zot_resource_policy(&self, cx: &Context<Self>) -> Div {
        let settings = &self.panel["settings"];
        let resources = &self.panel["host_resources"];
        let mut lines = Vec::new();
        lines.push(format!(
            "Runs at once: {} · Longest run: {} seconds",
            settings["max_concurrent_runs"].as_u64().unwrap_or(1),
            settings["max_run_seconds"].as_u64().unwrap_or(180)
        ));
        lines.push(format!(
            "Runs per day: {} · Tokens per day: {}",
            settings["max_daily_runs"].as_u64().unwrap_or(24),
            settings["max_daily_tokens"]
                .as_u64()
                .map(format_count)
                .unwrap_or_else(|| "Unlimited".into())
        ));
        let mut host_parts = Vec::new();
        if let Some(mb) = settings["min_free_memory_mb"].as_i64() {
            host_parts.push(format!(
                "at least {:.1} GiB of memory free",
                mb as f64 / 1024.
            ));
        }
        if let Some(mb) = settings["max_background_memory_mb"].as_i64() {
            host_parts.push(format!("models up to {:.1} GiB", mb as f64 / 1024.));
        }
        if let Some(percent) = settings["max_cpu_load_percent"].as_i64() {
            host_parts.push(format!("CPU load below {percent}%"));
        }
        if !host_parts.is_empty() {
            lines.push(format!("Needs {}", host_parts.join(", ")));
        }
        let mut conditions = Vec::new();
        if settings["idle_only"] == true {
            conditions.push("while this host is idle".to_owned());
        }
        if settings["require_ac_power"] == true {
            conditions.push("on AC power".to_owned());
        }
        if let (Some(start), Some(end)) = (
            settings["window_start_hour"].as_u64(),
            settings["window_end_hour"].as_u64(),
        ) {
            conditions.push(format!("between {start:02}:00 and {end:02}:00"));
        }
        let timezone = self.panel["system_timezone"]
            .as_str()
            .filter(|zone| !zone.is_empty())
            .or_else(|| settings["timezone"].as_str())
            .unwrap_or("UTC");
        let offset = self.panel["system_utc_offset"].as_str().unwrap_or_default();
        lines.push(format!(
            "Time zone: {timezone}{}",
            if offset.is_empty() {
                String::new()
            } else {
                format!(" ({offset})")
            }
        ));
        if !conditions.is_empty() {
            lines.push(format!("Runs only {}", conditions.join(", ")));
        }
        if let Some(available) = resources["available_memory_bytes"].as_u64() {
            lines.push(format!(
                "Memory free now: {:.1} GiB",
                available as f64 / 1024.0_f64.powi(3)
            ));
        }
        section_card(cx)
            .child(heading("Limits"))
            .child(caption(
                "Shared by every Zot on this host. Change them in Automations.",
                cx,
            ))
            .children(lines.into_iter().map(|line| caption(line, cx)))
    }

    fn zot_model_choices(
        &self,
        selected: Option<&str>,
        patch_path: Option<String>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let query = self.zots.model_filter.read(cx).value().to_lowercase();
        let matches_query = |haystack: &str| {
            let haystack = haystack.to_lowercase();
            query.split_whitespace().all(|word| haystack.contains(word))
        };
        let mut list = column()
            .id("zot-model-list")
            .max_h(px(260.))
            .overflow_y_scroll()
            .gap(px(2.));
        let mut any = false;
        if matches_query("Host default chat model default fallback") {
            any = true;
            let path = patch_path.clone();
            list = list.child(
                crate::ember::button("zot-model-default")
                    .ghost()
                    .w_full()
                    .cursor_pointer()
                    .when(selected.is_none(), |b| b.bg(cx.theme().accent))
                    .child(
                        column()
                            .gap(px(1.))
                            .min_w_0()
                            .items_start()
                            .child(
                                div()
                                    .font_weight(if selected.is_none() {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .child("Host default chat model"),
                            )
                            .child(caption("Uses this host's configured chat model", cx)),
                    )
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.zots.show_models = false;
                        if let Some(path) = path.clone() {
                            view.zot_mutate(Method::PATCH, path, json!({"model": Value::Null}), cx);
                        } else {
                            view.zots.create_model = None;
                            cx.notify();
                        }
                    })),
            );
        }
        for (index, model) in self.models.iter().enumerate() {
            if !chat_model(model) {
                continue;
            }
            let Some(id) = model["id"].as_str() else {
                continue;
            };
            let detail = crate::shell::model_detail(model);
            let haystack = format!("{id} {detail}");
            if !matches_query(&haystack) {
                continue;
            }
            any = true;
            let is_selected = selected == Some(id);
            let pick_id = id.to_owned();
            let path = patch_path.clone();
            let fit = model_fit_badge(model, &self.panel["host_resources"]);
            list = list.child(
                crate::ember::button(("zot-model-choice", index))
                    .ghost()
                    .w_full()
                    .cursor_pointer()
                    .min_w_0()
                    .when(is_selected, |b| b.bg(cx.theme().accent))
                    .child(
                        column()
                            .gap(px(1.))
                            .min_w_0()
                            .items_start()
                            .child(
                                row()
                                    .gap_2()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .font_weight(if is_selected {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .child(crate::ember::model_name(id)),
                                    )
                                    .when_some(fit, |r, (label, tone)| {
                                        r.child(crate::ember::badge(label, tone, cx))
                                    }),
                            )
                            .child(caption(detail, cx)),
                    )
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.zots.show_models = false;
                        if let Some(path) = path.clone() {
                            view.zot_mutate(
                                Method::PATCH,
                                path,
                                json!({"model": pick_id.clone()}),
                                cx,
                            );
                        } else {
                            view.zots.create_model = Some(pick_id.clone());
                            cx.notify();
                        }
                    })),
            );
        }
        if !any {
            list = list.child(caption("No matching models", cx));
        }
        list
    }

    fn zot_tool_settings(&self, agent: &Value, cx: &Context<Self>) -> Div {
        let path = format!("/api/v1/automations/agents/{}", text(&agent["id"]));
        let defaults_path = path.clone();
        let clear_path = path.clone();
        let memory_path = path.clone();
        let shared = agent["use_shared_memory"] == true;
        let selected: Vec<_> = panels::entries(&agent["allowed_tools"])
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let mut recommended = selected.clone();
        recommended.extend(DEFAULT_ZOT_TOOLS.iter().map(|tool| (*tool).to_string()));
        recommended.sort();
        recommended.dedup();
        let catalog = panels::entries(&self.panel["tool_catalog"]);
        section_card(cx)
            .child(heading("Tools and memory"))
            .child(caption(
                "Tool access applies to this Zot’s chat and background reviews, in addition to its own task management tools.",
                cx,
            ))
            .child(
                crate::ember::toggle("zot-shared-memory")
                    .label("Allow access to shared chat memory")
                    .checked(shared)
                    .disabled(self.zots.loading)
                    .on_change(cx.listener(move |view, on, _, cx| {
                        view.zot_mutate(
                            Method::PATCH,
                            memory_path.clone(),
                            json!({"use_shared_memory":*on}),
                            cx,
                        )
                    })),
            )
            .child(
                row()
                    .gap(px(space::SM))
                    .flex_wrap()
                    .child(
                        control(
                            "zot-recommended-tools",
                            "Enable recommended tools",
                            false,
                            cx,
                        )
                        .disabled(self.zots.loading)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.zot_mutate(
                                Method::PATCH,
                                defaults_path.clone(),
                                json!({"allowed_tools":recommended}),
                                cx,
                            )
                        })),
                    )
                    .child(
                        control("zot-clear-tools", "Clear all tools", false, cx)
                            .disabled(self.zots.loading || selected.is_empty())
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.zot_mutate(
                                    Method::PATCH,
                                    clear_path.clone(),
                                    json!({"allowed_tools":[]}),
                                    cx,
                                )
                            })),
                    ),
            )
            .when(catalog.is_empty(), |body| {
                body.child(caption("No tools reported by this host.", cx))
            })
            .children(catalog.iter().enumerate().filter_map(|(i, tool)| {
                let name = tool["name"].as_str()?;
                let label = tool["title"].as_str().unwrap_or(name).to_owned();
                let description = text(&tool["description"]);
                let checked = selected.iter().any(|tool| tool == name);
                let mut next = selected.clone();
                if checked {
                    next.retain(|tool| tool != name);
                } else {
                    next.push(name.to_owned());
                }
                let path = path.clone();
                let network = tool["network"] == true;
                let mcp = tool["source"] == "mcp";
                let server = text(&tool["server_name"]);
                Some(
                    column()
                        .gap(px(space::XS))
                        .child(
                            row()
                                .gap_2()
                                .flex_wrap()
                                .child(
                                    crate::ember::toggle(("zot-tool", i))
                                        .label(label)
                                        .checked(checked)
                                        .disabled(self.zots.loading)
                                        .on_change(cx.listener(move |view, _, _, cx| {
                                            view.zot_mutate(
                                                Method::PATCH,
                                                path.clone(),
                                                json!({"allowed_tools":next}),
                                                cx,
                                            )
                                        })),
                                )
                                .when(network, |r| {
                                    r.child(crate::ember::badge(
                                        "Web",
                                        crate::ember::Tone::Info,
                                        cx,
                                    ))
                                })
                                .when(mcp, |r| {
                                    r.child(crate::ember::badge(
                                        if server.is_empty() {
                                            "MCP".to_owned()
                                        } else {
                                            format!("MCP · {server}")
                                        },
                                        crate::ember::Tone::Neutral,
                                        cx,
                                    ))
                                }),
                        )
                        .when(!description.is_empty(), |body| {
                            body.child(hint(description, cx))
                        }),
                )
            }))
    }

    fn zot_model_setting(&self, agent: &Value, cx: &Context<Self>) -> Div {
        let model = agent["model"].as_str();
        let path = format!("/api/v1/automations/agents/{}", text(&agent["id"]));
        column()
            .gap(px(space::SM))
            .child(
                row()
                    .justify_between()
                    .gap(px(space::SM))
                    .flex_wrap()
                    .child(caption("Model", cx))
                    .child(
                        control(
                            "zot-model",
                            model
                                .map(crate::ember::model_name)
                                .unwrap_or_else(|| "Host default chat model".into()),
                            false,
                            cx,
                        )
                        .disabled(self.zots.loading)
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.zots.show_models = !view.zots.show_models;
                            if view.zots.show_models {
                                view.zots
                                    .model_filter
                                    .update(cx, |field, cx| field.set_value("", window, cx));
                            }
                            cx.notify();
                        })),
                    ),
            )
            .when(self.zots.show_models, |body| {
                body.child(crate::ember::field(&self.zots.model_filter, cx).small())
                    .child(self.zot_model_choices(model, Some(path), cx))
            })
    }

    fn zot_creation_form(&self, can_cancel: bool, cx: &Context<Self>) -> Div {
        let slots = self.panel["access"]["available_additional_slots"]
            .as_i64()
            .unwrap_or(0);
        column().items_center().p(px(space::LG)).child(
            section_card(cx)
                .w_full()
                .max_w(px(680.))
                .child(panel_title(Glyph::Sparkles, "Create named Zot", cx))
                .child(caption(
                    format!(
                        "{slots} of {} additional slots available on {}.",
                        self.panel["access"]["max_additional_agents"]
                            .as_i64()
                            .unwrap_or(0),
                        self.host_name()
                    ),
                    cx,
                ))
                .child(caption("Name", cx))
                .child(crate::ember::field(&self.fields.zot, cx))
                .child(caption("Model", cx))
                .child(
                    control(
                        "create-zot-model-picker",
                        self.zots
                            .create_model
                            .as_deref()
                            .map(crate::ember::model_name)
                            .unwrap_or_else(|| "Host default chat model".into()),
                        false,
                        cx,
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.zots.show_models = !view.zots.show_models;
                        if view.zots.show_models {
                            view.zots
                                .model_filter
                                .update(cx, |field, cx| field.set_value("", window, cx));
                        }
                        cx.notify();
                    })),
                )
                .when(self.zots.show_models, |body| {
                    body.child(crate::ember::field(&self.zots.model_filter, cx).small())
                        .child(self.zot_model_choices(self.zots.create_model.as_deref(), None, cx))
                })
                .child(caption("Role", cx))
                .child(crate::ember::field(&self.zots.create_role, cx))
                .child(caption("Standing instructions", cx))
                .child(crate::ember::text_area(&self.zots.create_instructions, cx))
                .child(
                    crate::ember::toggle("create-zot-memory")
                        .label("Allow access to shared chat memory")
                        .checked(self.zots.create_shared_memory)
                        .on_change(cx.listener(|view, checked, _, cx| {
                            view.zots.create_shared_memory = *checked;
                            cx.notify();
                        })),
                )
                .child(
                    row()
                        .gap(px(space::SM))
                        .child(
                            control("create-zot-submit", "Create Zot", true, cx)
                                .disabled(
                                    self.busy
                                        || !self.can_create_zot()
                                        || self.fields.zot.read(cx).value().trim().is_empty(),
                                )
                                .on_click(cx.listener(|view, _, _, cx| {
                                    let name = view.fields.zot.read(cx).value();
                                    if name.trim().is_empty() {
                                        view.notice = "Enter a Zot name.".into();
                                        cx.notify();
                                        return;
                                    }
                                    let body = zot_creation_body(
                                        name.as_ref(),
                                        view.zots.create_model.as_deref(),
                                        view.zots.create_role.read(cx).value().as_ref(),
                                        view.zots.create_instructions.read(cx).value().as_ref(),
                                        view.zots.create_shared_memory,
                                    );
                                    view.start(Job::Work(Command::NewZot(body)));
                                    cx.notify();
                                })),
                        )
                        .when(can_cancel, |body| {
                            body.child(control("create-zot-cancel", "Cancel", false, cx).on_click(
                                cx.listener(|view, _, _, cx| {
                                    view.zots.creating = false;
                                    view.reload_selected_zot(cx);
                                    cx.notify();
                                }),
                            ))
                        }),
                ),
        )
    }
}

fn local_zot_time(item: &Value) -> String {
    item["created_at_ms"]
        .as_i64()
        .filter(|ms| *ms > 0)
        .map(crate::ember::format_datetime_millis)
        .unwrap_or_else(|| crate::ember::humanize_timestamp(&text(&item["created_at"])))
}

fn model_fit_badge(model: &Value, resources: &Value) -> Option<(String, crate::ember::Tone)> {
    let available = resources["available_memory_bytes"].as_u64()?;
    let bytes = model["size_bytes"]
        .as_u64()
        .or_else(|| model["bytes"].as_u64())?;
    if bytes == 0 || available == 0 {
        return None;
    }
    let gib = bytes as f64 / 1024.0_f64.powi(3);
    if bytes <= available {
        Some((
            format!("Fits RAM · {gib:.1} GiB"),
            crate::ember::Tone::Success,
        ))
    } else {
        Some((
            format!("May not fit RAM · {gib:.1} GiB"),
            crate::ember::Tone::Warning,
        ))
    }
}

pub(crate) fn goal_status_label(status: &str) -> String {
    match status {
        "needs_input" => "Needs input".into(),
        "no_change" => "No change".into(),
        "in_progress" => "In progress".into(),
        other => {
            let mut chars = other.replace('_', " ").chars().collect::<Vec<_>>();
            if let Some(first) = chars.first_mut() {
                *first = first.to_ascii_uppercase();
            }
            chars.into_iter().collect()
        }
    }
}

pub(crate) fn goal_status_tone(status: &str) -> crate::ember::Tone {
    use crate::ember::Tone;
    match status {
        "active" | "ok" | "success" | "completed" => Tone::Success,
        "paused" | "needs_input" | "waiting" | "no_change" => Tone::Warning,
        "failed" | "error" | "cancelled" | "canceled" | "stopped" => Tone::Danger,
        "running" | "in_progress" => Tone::Info,
        _ => Tone::Neutral,
    }
}

fn activity_tone(status: &str) -> crate::ember::Tone {
    goal_status_tone(status)
}

pub(crate) fn format_cadence(minutes: u64) -> String {
    if minutes == 0 {
        return "manually".into();
    }
    if minutes.is_multiple_of(10080) {
        let weeks = minutes / 10080;
        return if weeks == 1 {
            "week".into()
        } else {
            format!("{weeks} weeks")
        };
    }
    if minutes.is_multiple_of(1440) {
        let days = minutes / 1440;
        return if days == 1 {
            "day".into()
        } else {
            format!("{days} days")
        };
    }
    if minutes.is_multiple_of(60) {
        let hours = minutes / 60;
        if hours == 24 {
            return "day".into();
        }
        return format!("{hours} hours");
    }
    format!("{minutes} minutes")
}

fn format_count(value: u64) -> String {
    let raw = value.to_string();
    let mut out = String::new();
    for (i, ch) in raw.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn goal_review_label(goal: &Value, now_ms: i64) -> Option<String> {
    if goal["status"] != "active" {
        return None;
    }
    let due = goal["next_review_at_ms"].as_i64()?;
    if due <= now_ms {
        return Some("Review due".into());
    }
    Some(format!(
        "Next review {}",
        crate::ember::format_datetime_millis(due)
    ))
}

fn zot_goal_body(title: &str, instructions: &str, criteria: &str, cadence: u64) -> Value {
    let instructions = instructions.trim();
    json!({
        "title":title.trim(),
        "instructions":if instructions.is_empty() { title.trim() } else { instructions },
        "success_criteria":criteria.trim(),
        "cadence_minutes":cadence,
    })
}

fn zot_creation_body(
    name: &str,
    model: Option<&str>,
    role: &str,
    instructions: &str,
    use_shared_memory: bool,
) -> Value {
    json!({"name":name.trim(),"model":model,"is_primary":false,"role_description":role.trim(),
        "instructions":instructions.trim(),"use_shared_memory":use_shared_memory,"allowed_tools":DEFAULT_ZOT_TOOLS})
}

#[cfg(test)]
mod tests {
    #[::core::prelude::v1::test]
    fn review_label_is_shown_only_for_scheduled_active_goals() {
        use super::{goal_review_label, json};
        assert_eq!(
            goal_review_label(&json!({"status":"paused","next_review_at_ms":100}), 0),
            None
        );
        assert_eq!(goal_review_label(&json!({"status":"active"}), 0), None);
        assert_eq!(
            goal_review_label(&json!({"status":"active","next_review_at_ms":100}), 100).as_deref(),
            Some("Review due")
        );
        assert!(
            goal_review_label(&json!({"status":"active","next_review_at_ms":100}), 0)
                .unwrap()
                .starts_with("Next review ")
        );
    }
    use super::*;

    #[::core::prelude::v1::test]
    fn zot_goal_request_preserves_success_criteria_and_cadence() -> anyhow::Result<()> {
        let request: brazier_protocol::automations::CreatePersistentGoal = serde_json::from_value(
            zot_goal_body(" Releases ", "", " A new stable release ", 30240),
        )?;
        assert_eq!(request.title, "Releases");
        assert_eq!(request.instructions, "Releases");
        assert_eq!(request.success_criteria, "A new stable release");
        assert_eq!(request.cadence_minutes, 30240);
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn named_zot_uses_the_host_model_and_preserves_creation_policy() -> anyhow::Result<()> {
        let request: brazier_protocol::automations::CreatePersistentAgent = serde_json::from_value(
            zot_creation_body(" Scout ", None, " Research ", " Check releases. ", false),
        )?;
        assert_eq!(request.name, "Scout");
        assert_eq!(request.model, None);
        assert!(!request.is_primary && !request.use_shared_memory);
        assert_eq!(request.role_description, "Research");
        assert_eq!(request.instructions, "Check releases.");
        assert_eq!(request.allowed_tools, DEFAULT_ZOT_TOOLS);
        Ok(())
    }
}
