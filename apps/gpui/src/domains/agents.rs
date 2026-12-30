pub(crate) mod requests;
mod commands;
mod drafts;
pub(crate) use drafts::AgentDrafts;
mod editor;
#[cfg(test)]
pub(crate) use editor::AgentTools;
pub(crate) use editor::Editor;

use crate::*;
use crate::workspace::{Action as A, AGENTS};
use crate::panels::{entries, heading_role};
use gpui_kit::component::scroll::ScrollableElement as _;
use std::collections::HashSet;

const TEAM_WIDTH: f32 = 336.;
/// Messages drawn when a session opens, and added by each "Show earlier".
const TRANSCRIPT_PAGE: usize = 60;
const WORKSPACE_WIDTH: f32 = 820.;
pub(crate) const AGENT_IMAGE_LIMIT: usize = 8;
const AGENT_IMAGE_MAX_BYTES: usize = 10 * 1024 * 1024;

#[derive(Clone)]
pub(crate) struct AgentImage {
    pub(crate) name: String,
    pub(crate) data_url: String,
    pub(crate) preview: std::sync::Arc<Image>,
}

/// The same id and payload go to the running task and to the retry path.
/// Sharing the payload keeps large photos out of repeated queue checks.
#[derive(Debug, PartialEq)]
pub(crate) struct Followup {
    pub id: uuid::Uuid,
    pub text: String,
    pub images: Vec<String>,
}

impl Followup {
    pub(crate) fn new(text: String, images: Vec<String>) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self { id: uuid::Uuid::new_v4(), text, images })
    }
}

/// Both the start and steer endpoints cap the entire JSON request at 20 MiB.
/// Include the JSON-escaped prompt and leave room for the ID and field names.
fn agent_input_fits(prompt: &str, images: &[AgentImage]) -> bool {
    let encoded = images.iter().map(|image| image.data_url.len() + 3).sum::<usize>();
    encoded + serde_json::to_string(prompt).map_or(prompt.len(), |text| text.len()) + 256 <= 20 * 1024 * 1024
}

struct ReasoningCardIds {
    toggle: ElementId,
    preview: ElementId,
    body: ElementId,
}

impl ReasoningCardIds {
    fn new(
        toggle: impl Into<ElementId>,
        preview: impl Into<ElementId>,
        body: impl Into<ElementId>,
    ) -> Self {
        Self {
            toggle: toggle.into(),
            preview: preview.into(),
            body: body.into(),
        }
    }
}

fn agent_image_format(path: &std::path::Path) -> Option<(&'static str, ImageFormat)> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => ("image/png", ImageFormat::Png),
        "jpg" | "jpeg" => ("image/jpeg", ImageFormat::Jpeg),
        "webp" => ("image/webp", ImageFormat::Webp),
        "gif" => ("image/gif", ImageFormat::Gif),
        _ => return None,
    })
}

fn is_wav_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
}

fn decode_agent_data_url(url: &str) -> Option<std::sync::Arc<Image>> {
    use base64::Engine as _;
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(";base64,")?;
    if data.len() > crate::session::MAX_ATTACHMENT_BYTES.div_ceil(3) * 4 {
        return None;
    }
    let format = match meta.to_ascii_lowercase().as_str() {
        "image/png" => ImageFormat::Png,
        "image/jpeg" | "image/jpg" => ImageFormat::Jpeg,
        "image/webp" => ImageFormat::Webp,
        "image/gif" => ImageFormat::Gif,
        "image/bmp" => ImageFormat::Bmp,
        _ => return None,
    };
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
    if bytes.len() > crate::session::MAX_ATTACHMENT_BYTES { return None; }
    Some(std::sync::Arc::new(Image::from_bytes(format, bytes)))
}

fn message_photo_url(value: &Value) -> &str {
    value.as_str()
        .or_else(|| value["url"].as_str())
        .or_else(|| value["image_url"]["url"].as_str())
        .unwrap_or_default()
}

// Persisted messages are immutable and replacements receive new IDs. For live
// entries without IDs, include their content until the next saved snapshot.
fn message_signature(message: &Value, content: &str, photos: &[Value]) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let id = message["id"].as_str().filter(|id| !id.is_empty());
    id.hash(&mut hasher);
    if id.is_none() {
        content.hash(&mut hasher);
        for photo in photos {
            message_photo_url(photo).hash(&mut hasher);
        }
    }
    hasher.finish()
}

type PhotoKey = (u64, usize);

/// Retain at most a single attachment budget across the task. The same
/// thumbnail may be drawn on every streamed token and every Live View frame.
#[derive(Default)]
struct AgentPhotos {
    images: std::collections::VecDeque<(PhotoKey, std::sync::Arc<Image>)>,
    bytes: usize,
}

impl AgentPhotos {
    fn get(&mut self, key: PhotoKey, url: &str) -> Option<std::sync::Arc<Image>> {
        if let Some(index) = self.images.iter().position(|(id, _)| *id == key) {
            let cached = self.images.remove(index)?;
            let image = cached.1.clone();
            self.images.push_back(cached);
            return Some(image);
        }
        let image = decode_agent_data_url(url)?;
        while self.images.len() >= 2 * AGENT_IMAGE_LIMIT
            || self.bytes + image.bytes().len() > crate::session::MAX_ATTACHMENT_BYTES
        {
            let (_, previous) = self.images.pop_front()?;
            self.bytes -= previous.bytes().len();
        }
        self.bytes += image.bytes().len();
        self.images.push_back((key, image.clone()));
        Some(image)
    }
}

/// A message keeps its measured height when scrolled well out of view.
/// Positions are relative to the transcript, independent of the scroll offset.
#[derive(Clone, Copy)]
struct MessageLayout {
    signature: u64,
    top: Pixels,
    width: Pixels,
    height: Pixels,
}

impl MessageLayout {
    fn in_range(self, scroll: &ScrollHandle) -> bool {
        let top = self.top + scroll.offset().y;
        let height = scroll.bounds().size.height;
        let extra = height.max(px(240.)) * 0.5;
        top + self.height >= -extra && top <= height + extra
    }
}

/// The part of a long transcript that is laid out. Every drawn message costs
/// time on every frame, so older ones wait until they are asked for.
#[derive(Default)]
pub(crate) struct TranscriptWindow {
    session: String,
    start: usize,
    len: usize,
    /// Content height and distance from the end when older messages were
    /// requested, until the scroll position has been corrected for them. The
    /// count ends the wait when they turn out not to change the height.
    anchor: Option<(Pixels, Pixels, u8)>,
    measured: std::rc::Rc<std::cell::RefCell<std::collections::HashMap<usize, MessageLayout>>>,
    photos: std::cell::RefCell<AgentPhotos>,
}

impl TranscriptWindow {
    fn update(&mut self, session: &str, len: usize, following: bool) {
        // Compaction replaces old messages, so positions no longer line up.
        let replaced = self.session != session || len < self.len;
        // Move forward only while the newest message is in view, and in steps,
        // so text never shifts under someone reading further up.
        if replaced || (following && len - self.start > 2 * TRANSCRIPT_PAGE) {
            self.measured.borrow_mut().clear();
            *self.photos.get_mut() = AgentPhotos::default();
            self.start = len.saturating_sub(TRANSCRIPT_PAGE);
            self.anchor = None;
        }
        if self.session != session {
            self.session = session.to_owned();
        }
        self.len = len;
    }

    #[cfg(test)]
    pub(crate) fn clear_measurements(&self) {
        self.measured.borrow_mut().clear();
    }

    fn show_earlier(&mut self) {
        self.start = self.start.saturating_sub(TRANSCRIPT_PAGE);
    }
}

pub(super) fn render(view: &Desktop, pane: Div, window: &Window, cx: &Context<Desktop>) -> Div {
    let pane = pane.when_some(view.agent_background_outcome.clone(), |pane, outcome| {
        pane.child(
            row()
                .mx_5()
                .my_1()
                .gap_2()
                .items_center()
                .px_3()
                .py_2()
                .rounded(px(9.))
                .bg(cx.theme().accent)
                .border_1()
                .border_color(cx.theme().border)
                .child(Icon::new(Glyph::Bot).small().text_color(cx.theme().primary))
                .child(div().flex_1().min_w_0().text_size(px(12.)).child(outcome))
                .child(
                    control("dismiss-agent-outcome", "Dismiss", false, cx).on_click(cx.listener(
                        |v, _, _, cx| {
                            v.agent_background_outcome = None;
                            cx.notify();
                        },
                    )),
                ),
        )
    });
    let pane = pane
        .drag_over::<ExternalPaths>(|style, _, _, cx| style.bg(cx.theme().accent))
        .on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| {
            v.attach_agent_paths(paths.paths().iter().cloned(), cx);
        }));
    match &view.page {
        Page::Agents => {
            let main = view.workspace_scroll(|scroll| scroll.child(view.new_agent(window, cx)));
            if view.computer.live.open {
                let workspace_w = view.workspace_width(window);
                let Some(live_w) = view.computer.live.effective_width(workspace_w) else {
                    return pane.child(view.render_live_sidebar(window, None, cx));
                };
                let main_col = column().flex_1().min_w_0().h_full().child(main);
                let sidebar = view.render_live_sidebar(window, Some(live_w), cx);
                let container = row().size_full().min_h_0();
                let container = match view.computer.live.side {
                    crate::domains::computer::sidebar::LiveSidebarSide::Left => {
                        container.child(sidebar).child(main_col)
                    }
                    crate::domains::computer::sidebar::LiveSidebarSide::Right => {
                        container.child(main_col).child(sidebar)
                    }
                };
                pane.child(container)
            } else {
                pane.child(main)
            }
        }
        Page::Zots => pane.child(view.workspace_scroll(|scroll| scroll.child(view.zots_workspace(window, cx)))),
        Page::Agent(id) => {
            let workspace_w = view.workspace_width(window);
            let mut width = workspace_w;
            let show_live = view.computer.live.open;
            let mut show_team = view.agent_team_open;
            let live_w = if show_live {
                let Some(clamped) = view.computer.live.effective_width(workspace_w) else {
                    return pane.child(view.render_live_sidebar(window, None, cx));
                };
                width -= clamped;
                Some(clamped)
            } else {
                None
            };
            if show_team {
                if show_live && width - px(TEAM_WIDTH) < px(ember::breakpoint::MIN_WORKSPACE) {
                    show_team = false;
                } else {
                    width -= px(TEAM_WIDTH);
                    if width < px(ember::breakpoint::MIN_WORKSPACE) {
                        return pane.child(view.agent_team(cx).w_full());
                    }
                }
            }
            let compact = width < px(760.);
            let timeline = column().id("agent-timeline").w_full().max_w(px(WORKSPACE_WIDTH))
                .p(px(space::LG)).gap(px(space::MD)).flex_shrink_0();
            let scroll = view.workspace_scroll(|scroll| {
                scroll
                    .on_scroll(cx.listener(|_, _, _, cx| cx.notify()))
                    .child(view.agents_panel(timeline.pb(px(52.)), cx))
            });
            let chat = column().flex_1().min_w_0().h_full()
                .child(view.agent_header(id, compact, cx))
                .child(
                    column()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(scroll)
                        .when(
                            !view.agent_is_near_bottom()
                                && (!entries(&view.panel["data"]).is_empty()
                                    || !view.agent_live_blocks.is_empty()),
                            |c| c.child(view.agent_scroll_bottom_pill(cx)),
                        )
                        // Details open where the user is reading, even on a long task.
                        .when_some(view.agent_editor_panel(cx), |area, editor| {
                            area.child(column().id("agent-editor-viewport").absolute().inset_0()
                                .occlude().bg(cx.theme().background.opacity(0.92))
                                .overflow_y_scroll().items_center().p(px(space::MD))
                                .child(editor.flex_shrink_0()))
                        }),
                )
                .child(view.agent_composer(cx));
            let dock_left = show_live
                && view.computer.live.side
                    == crate::domains::computer::sidebar::LiveSidebarSide::Left;
            pane.child(
                row()
                    .size_full()
                    .min_h_0()
                    .when(dock_left, |r| {
                        r.child(view.render_live_sidebar(window, live_w, cx))
                    })
                    .child(chat)
                    .when(show_team, |r| r.child(view.agent_team(cx)))
                    .when(show_live && !dock_left, |r| {
                        r.child(view.render_live_sidebar(window, live_w, cx))
                    }),
            )
        }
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
        let prompt = self.fields.agent.read(cx).value().trim().to_string();
        if self.busy || (prompt.is_empty() && self.agent_images.is_empty()) {
            return;
        }
        let images = std::mem::take(&mut self.agent_images).into_iter().map(|img| img.data_url).collect();
        let followup = Followup::new(prompt, images);
        let q = self.followups.entry(key.clone()).or_default();
        if let Some(run_id) = interrupt {
            q.push_front(followup);
            self.start(Job::Work(A::CancelRun(key, run_id)))
        } else {
            q.push_back(followup.clone());
            if let Some(run) = self.live_agent_run()
                && let Some(client) = &self.queue_client
            {
                client.steer(key, run, followup);
            }
        }
        self.fields.agent.update(cx, |s, cx| s.set_value("", w, cx));
        cx.notify()
    }

    /// The run on the open session that can still be steered.
    fn live_agent_run(&self) -> Option<String> {
        entries(&self.panel["runs"])
            .iter()
            .find(|run| session::active_run(run))
            .map(|run| text(&run["id"]))
    }

    /// The question the open session's live run is waiting on.
    pub(super) fn agent_question(&self) -> Option<&Value> {
        let question = &self.panel["pending_question"];
        (question.is_object() && self.live_agent_run().is_some_and(|run| question["runId"] == run))
            .then_some(question)
    }

    pub(super) fn answer_agent_question(&mut self, answer: String, cx: &mut Context<Self>) {
        let Page::Agent(id) = self.page.clone() else { return };
        if self.busy {
            return;
        }
        if let Some(question) = self.agent_question() {
            let (run, question) = (text(&question["runId"]), text(&question["questionId"]));
            self.start(Job::Work(A::AnswerQuestion(id, run, question, answer)));
            cx.notify();
        }
    }

    fn agent_question_card(&self, question: &Value, cx: &Context<Self>) -> Div {
        let options = entries(&question["options"]);
        section_card(cx)
            .gap(px(space::SM))
            .border_color(cx.theme().primary.opacity(0.42))
            .child(div().font_weight(FontWeight::SEMIBOLD).child(text(&question["question"])))
            .when(!options.is_empty(), |card| {
                card.child(row().gap_2().flex_wrap().children(options.iter().enumerate().map(
                    |(index, option)| {
                        let answer = text(option);
                        control(("question-option", index), answer.clone(), index == 0, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.answer_agent_question(answer.clone(), cx);
                            }))
                    },
                )))
            })
            .child(caption(
                if options.is_empty() { "Type your answer below." } else { "Or type your own answer below." },
                cx,
            ))
    }

    pub(crate) fn agent_is_near_bottom(&self) -> bool {
        let max = self.agent_scroll.max_offset().y;
        if max <= px(0.) {
            return true;
        }
        let offset = self.agent_scroll.offset().y;
        (max + offset) <= px(72.)
    }

    pub(crate) fn update_agent_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Page::Agent(id) = &self.page else {
            self.agent_window.anchor = None;
            *self.agent_window.photos.get_mut() = AgentPhotos::default();
            return;
        };
        let len = entries(&self.panel["data"]).len();
        let following = self.agent_is_near_bottom();
        self.agent_window.update(id, len, following);
        if let Some((height, below, frames)) = self.agent_window.anchor {
            let max = self.agent_scroll.max_offset().y;
            if max == height && frames > 0 {
                self.agent_window.anchor = Some((height, below, frames - 1));
                // The added messages are laid out by this frame; look again after it.
                cx.on_next_frame(window, |_, _, cx| cx.notify());
            } else {
                self.agent_window.anchor = None;
                let x = self.agent_scroll.offset().x;
                self.agent_scroll.set_offset(point(x, below - max));
            }
        }
    }

    /// Add older messages above without moving the ones being read.
    fn show_earlier_agent_messages(&mut self, cx: &mut Context<Self>) {
        let max = self.agent_scroll.max_offset().y;
        self.agent_window.anchor = Some((max, max + self.agent_scroll.offset().y, 3));
        self.agent_window.show_earlier();
        cx.notify();
    }

    pub(crate) fn agent_scroll_to_bottom(&self) {
        self.agent_scroll.scroll_to_bottom();
    }

    pub(crate) fn agent_running_live(&self, id: &str) -> bool {
        self.agent_stream
            .as_ref()
            .is_some_and(|(_, session, _, _)| session == id)
    }

    pub(crate) fn rename_agent_session(&mut self, id: String, title: String, cx: &mut Context<Self>) {
        let title = title.trim().to_owned();
        if title.is_empty() {
            self.notice = "Enter a session title.".into();
            cx.notify();
            return;
        }
        let Some(api) = self.queue_client.as_ref().map(|client| client.api()) else {
            self.notice = "Connect to a host before renaming a session.".into();
            cx.notify();
            return;
        };
        let rename_id = id.clone();
        let handle = self.runtime.spawn(async move {
            let request = editor::session_title_patch(&rename_id, &title, &api)?;
            let response = crate::daemon::checked(request).await?;
            response.json::<Value>().await.map_err(anyhow::Error::from)
        });
        let generation = self.connection_generation;
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |view, cx| {
                if view.connection_generation != generation {
                    return;
                }
                match result {
                    Ok(session) => {
                        let saved_title = text(&session["title"]);
                        if let Some(existing) = view
                            .agent_sessions
                            .iter_mut()
                            .find(|entry| entry["id"] == id)
                        {
                            existing["title"] = json!(saved_title.clone());
                        }
                        if matches!(&view.page, Page::Agent(current) if current == &id) {
                            view.panel["session"]["title"] = json!(saved_title.clone());
                        }
                        view.agent_rename_id = None;
                        view.notice = format!("Renamed session to “{saved_title}”.");
                    }
                    Err(error) => {
                        view.notice = format!("Could not rename session: {error:#}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn stop_agent_session(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(api) = self.queue_client.as_ref().map(|client| client.api()) else {
            self.notice = "Connect to a host before stopping a task.".into();
            cx.notify();
            return;
        };
        let generation = self.connection_generation;
        let stop_id = id.clone();
        let handle = self.runtime.spawn(async move {
            let path = format!(
                "{AGENTS}/{}/cancel",
                crate::workspace::segment(&stop_id)?
            );
            let response = crate::daemon::checked(
                api.request(reqwest::Method::POST, &path)
                    .json(&json!({})),
            )
            .await?;
            let value = response.json::<Value>().await.unwrap_or(Value::Null);
            Ok::<Value, anyhow::Error>(value)
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |view, cx| {
                if view.connection_generation != generation {
                    return;
                }
                match result {
                    Ok(value) => {
                        let detail = if let Some(terminated) = value["terminated_processes"].as_u64() {
                            let expired = value["expired_approvals"].as_u64().unwrap_or(0);
                            if terminated == 0 && expired == 0 {
                                "Stop requested for the running task.".to_owned()
                            } else {
                                format!(
                                    "Stop requested · {terminated} processes terminated · {expired} approvals expired"
                                )
                            }
                        } else if let Some(summary) = value["summary"].as_str() {
                            summary.to_owned()
                        } else {
                            "Stop requested for the running task.".to_owned()
                        };
                        view.followups.remove(&id);
                        view.paused_queues.remove(&id);
                        view.set_agent_session_status(&id, "cancelled");
                        view.agent_outcomes.insert(id.clone(), detail.clone());
                        view.notice = detail;
                    }
                    Err(error) => {
                        view.notice = format!("Could not stop task: {error:#}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn agent_session_running(&self, id: &str) -> bool {
        if matches!(&self.page, Page::Agent(current) if current == id)
            && entries(&self.panel["runs"]).iter().any(session::occupied_run)
        {
            return true;
        }
        self.agent_sessions
            .iter()
            .find(|session| session["id"] == id)
            .is_some_and(crate::panels::agent_session_running)
    }

    pub(super) fn agent_is_subagent(&self) -> bool {
        let meta = &self.panel["session"]["runtime_metadata"];
        meta["kind"] == "subagent" || meta["parent_session_id"].as_str().is_some()
    }

    pub(super) fn agent_subagent_context(
        &self,
        id: &str,
    ) -> Option<(String, String, Option<String>, bool)> {
        let parent_session = self.panel["session"]["runtime_metadata"]["parent_session_id"]
            .as_str()?
            .to_owned();
        let entry = self
            .agent_subagents
            .iter()
            .find(|c| c["childSessionId"] == id)
            .or_else(|| {
                entries(&self.panel["delegations"])
                    .iter()
                    .find(|c| c["childSessionId"] == id)
            });
        let parent_run = entry
            .and_then(|c| c["parentRunId"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)?;
        let child_run = entry
            .and_then(|c| c["childRunId"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                entries(&self.panel["runs"])
                    .iter()
                    .find(|r| session::active_run(r))
                    .and_then(|r| r["id"].as_str())
                    .map(str::to_owned)
            });
        let status = entry
            .and_then(|c| c["status"].as_str())
            .unwrap_or_default();
        let is_live = matches!(status, "queued" | "running" | "awaiting-approval")
            || entries(&self.panel["runs"]).iter().any(session::active_run);
        Some((parent_session, parent_run, child_run, is_live))
    }

    fn agent_header(&self, id: &str, compact: bool, cx: &Context<Self>) -> Div {
        let active = entries(&self.panel["runs"]).iter().any(session::occupied_run);
        let is_subagent = self.agent_is_subagent();
        let has_messages = !entries(&self.panel["data"]).is_empty();
        let delete_id = id.to_owned();
        let apply_id = id.to_owned();
        let worktree = &self.panel["session"]["runtime_metadata"]["worktree"];
        let sandbox = &self.panel["sandbox"];
        let unsandboxed = sandbox["isolated"] == false && sandbox["sandboxed_execution"] != true;
        let actions = row().flex_shrink_0().gap(px(space::XS))
            .when_some(self.panel["session"]["runtime_metadata"]["parent_session_id"].as_str(), |r, parent| {
                r.child(task("agent-parent-task", "Back to parent task", A::Visit(Page::Agent(parent.to_owned())), cx))
            })
            .when(!is_subagent && worktree.is_object(), |r| r.child(
                control("apply-agent-worktree", "Review changes", false, cx)
                    .disabled(self.busy || active || self.agent_options_pending())
                    .tooltip(format!(
                        "Review changes on branch {} before applying them to the source checkout.",
                        text(&worktree["branch"])
                    ))
                    .on_click(cx.listener(move |v, _, window, cx| {
                        v.review_agent_worktree(apply_id.clone(), window, cx);
                    })),
            ))
            .when(!entries(&self.panel["session"]["runtime_metadata"]["undo"]).is_empty(), |r| r.child(
                task("undo-agent", "Undo changes", A::UndoAgent(id.to_owned(), true), cx)
                    .ghost()
                    .disabled(self.busy || active)
                    .tooltip("Put files back as they were before the last turn that changed them"),
            ))
            .when(!entries(&self.panel["session"]["runtime_metadata"]["redo"]).is_empty(), |r| r.child(
                task("redo-agent", "Redo", A::UndoAgent(id.to_owned(), false), cx)
                    .ghost()
                    .disabled(self.busy || active)
                    .tooltip("Restore the file changes you undid"),
            ))
            .when(!is_subagent && has_messages, |r| r.child(
                task("fork-agent", "Fork task", A::ForkAgent(id.to_owned()), cx)
                    .ghost()
                    .disabled(self.busy || active)
                    .tooltip("Continue from here in a copy, leaving this task as it is"),
            )
            .child(
                task("compact-agent", "Compact context", A::CompactAgent(id.to_owned()), cx)
                    .ghost()
                    .disabled(self.busy || active)
                    .tooltip("Summarize older messages to free up context.")
            ))
            .when(!is_subagent, |r| r.child(
                icon_button("delete-agent", Glyph::Trash, "Delete session")
                    .disabled(self.busy || active)
                    .tooltip(if active {
                        "Stop the running task before deleting this session."
                    } else if worktree.is_object() {
                        "Delete this session after confirming any managed worktree changes."
                    } else {
                        "Delete this session and its transcript."
                    })
                    .on_click(cx.listener(move |v, _, window, cx| {
                        v.confirm_delete_agent(delete_id.clone(), window, cx);
                    })),
            ));
        row().justify_center().px(px(space::LG)).pt(px(space::LG)).flex_shrink_0().child(
            section_card(cx).w_full().max_w(px(WORKSPACE_WIDTH)).gap(px(space::SM))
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
                .child(self.agent_session_options(id, compact, actions, cx)),
        )
    }

    pub(crate) fn confirm_delete_agent(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.agent_session_running(&id) {
            self.notice = "Stop the running task before deleting this session.".into();
            cx.notify();
            return;
        }
        let Some(api) = self.queue_client.as_ref().map(|client| client.api()) else {
            self.open_delete_agent_confirm(id, Ok(json!({"worktree": null})), window, cx);
            return;
        };
        let generation = self.connection_generation;
        let request_id = id.clone();
        let handle = self.runtime.spawn(async move {
            let path = format!(
                "/api/v1/agent/sessions/{}/worktree",
                crate::workspace::segment(&request_id).map_err(|e| e.to_string())?
            );
            let response = crate::daemon::checked(api.request(reqwest::Method::GET, &path))
                .await
                .map_err(|e| format!("{e:#}"))?;
            response
                .json::<Value>()
                .await
                .map_err(|e| format!("{e:#}"))
        });
        cx.spawn_in(window, async move |this, cx| {
            let fetched = handle.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update_in(cx, |view, window, cx| {
                if view.connection_generation != generation {
                    return;
                }
                view.open_delete_agent_confirm(id.clone(), fetched, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn open_delete_agent_confirm(
        &mut self,
        id: String,
        fetched: Result<Value, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        if self.agent_session_running(&id) {
            self.notice = "Stop the running task before deleting this session.".into();
            cx.notify();
            return;
        }
        let response = match fetched {
            Ok(response) => response,
            Err(error) => {
                self.notice = format!("Could not inspect the task worktree before deleting: {error}");
                cx.notify();
                return;
            }
        };
        let worktree = response["worktree"].clone();
        let reviewed = worktree["cleanup_revision"].as_str().map(str::to_owned);
        let (discard, message, confirm_label) = if !worktree.is_object() {
            (
                false,
                "Delete this agent session and its transcript? This cannot be undone.".to_owned(),
                "Delete session",
            )
        } else {
            let discard = worktree["has_discardable_changes"] == true;
            let exists = worktree["exists"] != false;
            let dirty = worktree["dirty"] == true;
            let ahead = worktree["ahead_of_source"] == true;
            let branch = text(&worktree["branch"]);
            let path = text(&worktree["path"]);
            let message = if !exists {
                format!(
                    "This task uses a managed worktree at {path}, but the checkout no longer exists. Deleting the session removes its record and transcript. This cannot be undone."
                )
            } else if discard {
                let paths = entries(&worktree["uncommitted_paths"]);
                let files = paths.iter().take(5).map(text).collect::<Vec<_>>();
                let more = worktree["uncommitted_count"].as_u64().unwrap_or_default()
                    .saturating_sub(files.len() as u64);
                let mut message = format!(
                    "Deleting this task removes its checkout at {path}. Unapplied changes, including staged versions, will be lost. Commits stay on {branch}. This cannot be undone."
                );
                if !files.is_empty() {
                    message.push_str("\n\n");
                    message.push_str(&files.join("\n"));
                    if more > 0 {
                        message.push_str(&format!("\nand {more} more"));
                    }
                }
                message
            } else if ahead {
                format!(
                    "This task uses a managed worktree on branch {branch} at {path}. It has no unapplied changes; committed work stays recoverable on branch {branch} after the worktree is removed."
                )
            } else if dirty {
                format!(
                    "This task uses a managed worktree on branch {branch} at {path}. Its changes are already reflected in the source checkout, so removing the worktree will not discard source changes."
                )
            } else {
                format!(
                    "This task uses a managed worktree on branch {branch} at {path}. No unapplied changes will be discarded; the worktree is removed and its branch is kept."
                )
            };
            let confirm_label = if discard {
                "Delete session and discard changes"
            } else {
                "Delete session"
            };
            (discard, message, confirm_label)
        };
        let generation = self.connection_generation;
        let answer = window.prompt(
            PromptLevel::Warning,
            "Delete session?",
            Some(&message),
            &[
                PromptButton::Cancel("Cancel".into()),
                PromptButton::Other(confirm_label.into()),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update_in(cx, |v, _, cx| {
                    if v.connection_generation == generation
                        && !v.busy
                        && !v.agent_session_running(&id)
                    {
                        v.start(Job::Work(A::DeleteAgent(id.clone(), discard, reviewed.clone())));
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
        let isolated = !host && approval["sandbox"]["isolated"] == true;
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
            "Host · full user privileges".to_owned()
        } else if isolated {
            format!("Sandbox · {}", text(&approval["sandbox"]["backend"]))
        } else {
            "No sandbox".to_owned()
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
                if !paths.is_empty() {
                    paths
                } else if isolated {
                    "No extra paths requested".into()
                } else {
                    "Host user permissions".into()
                },
            ),
            (
                "Network",
                if elevation["requested_network_access"] == true {
                    "Outbound access requested".into()
                } else if !isolated {
                    "Host network".into()
                } else if approval["sandbox"]["network"] == true {
                    "Allowed".into()
                } else {
                    "Blocked".into()
                },
            ),
        ];
        let decide_session = session_id.to_owned();
        let decide_run = run_id.to_owned();
        let decide_approval = approval.clone();
        let approval_id = text(&approval["id"]);
        let review = self.agent_approval_reviews.get(&approval_id);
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
        if computer {
            let disclosure = match approval["arguments"]["action"].as_str() {
                Some("list_devices") => "The model will receive a list of devices on this host.",
                Some("shutdown_device") => "This stops every session using that device.",
                _ => "The model will receive a screenshot of the selected screen.",
            };
            card_div = card_div.child(caption(disclosure, cx));
        }
        if !host && approval["sandbox"]["isolated"] == false {
            card_div = card_div.child(
                row()
                    .gap_2()
                    .child(Icon::new(Glyph::TriangleAlert).small().text_color(tint))
                    .child(caption(text(&approval["sandbox"]["detail"]), cx)),
            );
        }
        let mode_reviews = self.panel["session"]["permission_mode"] == "approve-for-me"
            && !computer
            && approval["risk"] != "destructive";
        if let Some(review) = review {
            let phase = text(&review["phase"]);
            let reason = review["reason"]
                .as_str()
                .or_else(|| review["auto_approval_reason"].as_str())
                .unwrap_or_default();
            let line = match phase.as_str() {
                "started" | "reviewing" => {
                    "Reviewer is evaluating this action. You can approve or deny it now instead."
                        .to_owned()
                }
                "approved" => {
                    if reason.is_empty() {
                        "Auto-approved by your instructions".to_owned()
                    } else {
                        format!("Auto-approved by your instructions: {reason}")
                    }
                }
                "declined" => {
                    if reason.is_empty() {
                        "Reviewer declined this action".to_owned()
                    } else {
                        format!("Reviewer declined this action: {reason}")
                    }
                }
                _ => {
                    if reason.is_empty() {
                        "Escalated for your review".to_owned()
                    } else {
                        format!("Escalated for your review: {reason}")
                    }
                }
            };
            card_div = card_div.child(
                row().gap_2().flex_wrap()
                    .when(matches!(phase.as_str(), "started" | "reviewing"), |r| {
                        r.child(crate::ember::spinner(cx))
                    })
                    .child(caption(line, cx)),
            );
        } else if mode_reviews {
            card_div = card_div.child(
                row().gap_2().flex_wrap()
                    .child(crate::ember::spinner(cx))
                    .child(caption(
                        "Reviewer is evaluating this action. You can approve or deny it now instead.",
                        cx,
                    )),
            );
        }
        let note_input = self.fields.agent_note_for(&approval_id).clone();
        if let Some(client) = approval["decided_by_client_id"]
            .as_str()
            .filter(|client| !client.is_empty())
        {
            card_div = card_div.child(caption(format!("Decided by client {client}"), cx));
        }
        card_div = card_div.child(crate::ember::field(&note_input, cx));
        let approval_key = approval_id.clone();
        let mut actions = row().gap_2().flex_wrap().child(
            control(("decision-deny", index), "Deny", false, cx)
                .danger()
                .disabled(self.agent_busy())
                .tooltip("Deny this action. An optional note is shared with the agent.")
                .on_click(cx.listener({
                    let session = decide_session.clone();
                    let run = decide_run.clone();
                    let approval = decide_approval.clone();
                    let approval_key = approval_key.clone();
                    move |v, _, window, cx| {
                        if v.agent_busy() {
                            return;
                        }
                        let note_entity = v.fields.agent_note_for(&approval_key).clone();
                        let note = note_entity.read(cx).value().trim().to_owned();
                        let note = (!note.is_empty()).then_some(note);
                        note_entity.update(cx, |input, cx| input.set_value("", window, cx));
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
                .disabled(self.agent_busy())
                .tooltip(if computer {
                    "Allow all enabled screen actions for the rest of this task, including sending screenshots to the model."
                } else {
                    "Allow this tool for the rest of this task session. It will not ask again until the session ends."
                })
                .on_click(cx.listener({
                    let session = decide_session.clone();
                    let run = decide_run.clone();
                    let approval = decide_approval.clone();
                    move |v, _, _, cx| {
                        if v.agent_busy() {
                            return;
                        }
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
            .disabled(self.agent_busy())
            .tooltip("Allow only this action. Future actions will ask again.")
            .on_click(cx.listener({
                let session = decide_session.clone();
                let run = decide_run.clone();
                let approval = decide_approval.clone();
                move |v, _, _, cx| {
                    if v.agent_busy() {
                        return;
                    }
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

    /// Avoid constructing and measuring every historical Markdown tree on each
    /// token, cursor blink and Live View frame. Keep controls in the focus tree.
    fn agent_message_body(&self, index: usize, message: &Value, content: &str, cx: &Context<Self>) -> Div {
        let scroll = self.agent_scroll.clone();
        let measured = self.agent_window.measured.clone();
        let photos = if message["role"] == "user" { entries(&message["payload"]["images"]) } else { &[] };
        let signature = message_signature(message, content, photos);
        let saved = measured.borrow().get(&index).copied().filter(|layout| {
            layout.signature == signature && layout.height > px(0.)
                && layout.width == scroll.bounds().size.width && self.agent_window.anchor.is_none()
                && !layout.in_range(&scroll)
        });
        let child = match saved {
            Some(layout) => div().h(layout.height),
            None if photos.is_empty() => div().min_w_0().child(markdown(("agent-msg", index), content)),
            None => {
                let mut strip = row().gap_2().flex_wrap();
                let mut cache = self.agent_window.photos.borrow_mut();
                for (i, photo) in photos.iter().enumerate() {
                    if let Some(decoded) = cache.get((signature, i), message_photo_url(photo)) {
                        strip = strip.child(
                            img(decoded)
                                .id(("agent-msg-img", index * 16 + i))
                                .max_w(px(220.))
                                .max_h(px(160.))
                                .rounded(px(radius::CONTROL))
                                .border_1()
                                .border_color(cx.theme().border),
                        );
                    } else {
                        strip = strip.child(crate::ember::badge(
                            format!("Image {}", i + 1), crate::ember::Tone::Neutral, cx,
                        ));
                    }
                }
                column().min_w_0().gap_1()
                    .when(!content.is_empty(), |body| body.child(markdown(("agent-msg", index), content)))
                    .child(strip)
            }
        };
        div().min_w_0().w_full().flex_shrink_0().child(child.w_full())
            .on_children_prepainted(move |children, window, cx| {
                let Some(bounds) = children.first() else { return };
                let view = scroll.bounds();
                let layout = MessageLayout {
                    signature, height: bounds.size.height, width: view.size.width,
                    top: bounds.top() - view.top() - scroll.offset().y,
                };
                let mut measured = measured.borrow_mut();
                if saved.is_some_and(|old| old.width != layout.width || layout.in_range(&scroll)) {
                    // Layout changed or a programmatic scroll moved a placeholder into view.
                    measured.remove(&index);
                    window.defer(cx, |window, _| window.refresh());
                } else {
                    measured.insert(index, layout);
                }
            })
    }

    fn agents_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        let rows = entries(&data["data"]);
        let outputs = entries(&data["tool_executions"]);
        if let Page::Agent(id) = &self.page {
            let mut live = column().gap(px(space::SM));
            for (i, run) in entries(&data["runs"]).iter().enumerate() {
                let status = text(&run["status"]);
                let interrupted = session::interrupted_run(run);
                if interrupted && run["canResume"] == true && !self.agent_is_subagent() {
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
                                        caption(if interrupted { "Interrupted" } else if status == "running" { "Running in background" } else { "Waiting for approval" }, cx)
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
            let active = entries(&data["runs"]).iter().any(session::occupied_run);
            let live_tool_calls: HashSet<String> = self
                .agent_live_blocks
                .iter()
                .filter(|block| block["kind"] == "tool")
                .map(|block| text(&block["tool_call_id"]))
                .filter(|id| !id.is_empty())
                .collect();
            let mut placed_outputs = HashSet::new();
            let mut rendered_calls: HashSet<String> = HashSet::new();
            let executions = Executions::new(outputs);
            let first_shown = self.agent_window.start.min(rows.len());
            // Hidden messages still claim their executions, so a reused call id
            // further down is matched to the right one.
            for msg in &rows[..first_shown] {
                if msg["role"] == "tool" {
                    let (call_id, _, _) = tool_result(&msg["payload"], "");
                    if let Some((index, _)) = executions.next(call_id, &placed_outputs) {
                        placed_outputs.insert(index);
                    }
                } else {
                    for call in agent_calls(&msg["payload"]) {
                        let call_id = call["id"].as_str().or_else(|| call["tool_call_id"].as_str());
                        if let Some(call_id) = call_id {
                            rendered_calls.insert(call_id.to_owned());
                        }
                        executions.claim(call_id, &mut placed_outputs);
                    }
                }
            }
            if first_shown > 0 {
                body = body.child(
                    row().w_full().justify_center().child(
                        control(
                            "agent-show-earlier",
                            format!("Show earlier messages ({first_shown})"),
                            false,
                            cx,
                        )
                        .on_click(cx.listener(|v, _, _, cx| v.show_earlier_agent_messages(cx))),
                    ),
                );
            }
            let mut tool_results: std::collections::HashMap<&str, (String, bool)> =
                std::collections::HashMap::new();
            for msg in &rows[first_shown..] {
                if msg["role"] == "tool" {
                    let fallback = {
                        let c = text(&msg["payload"]["content"]);
                        if c.is_empty() {
                            text(&msg["payload"]["text"])
                        } else {
                            c
                        }
                    };
                    let (call_id, _, output) = tool_result(&msg["payload"], &fallback);
                    // Only a call without an execution shows this copy.
                    if let Some(call_id) = call_id.filter(|id| !executions.contains(id)) {
                        let key = msg["payload"]["toolCallId"].as_str()
                            .or_else(|| msg["payload"]["tool_call_id"].as_str());
                        debug_assert_eq!(key, Some(call_id));
                        if let Some(key) = key {
                            tool_results.insert(
                                key,
                                (output.to_owned(), msg["payload"]["isError"] == true),
                            );
                        }
                    }
                }
            }
            let mut action_index = 0usize;
            let mut preview_index = 0usize;
            let mut orphan_children = Vec::<Div>::new();
            let mut orphan_count = 0usize;
            let mut orphan_running = false;
            let mut orphan_key = String::new();
            let mut orphan_expanded = false;
            let mut pending_group: Option<(String, Vec<Div>, usize, bool)> = None;
            let mut agent_items: Vec<AnyElement> = Vec::new();
            let flush_pending_tools = |pending: &mut Option<(String, Vec<Div>, usize, bool)>,
                                       items: &mut Vec<AnyElement>,
                                       action_idx: &mut usize| {
                if let Some((key, children, count, running)) = pending.take() {
                    items.push(
                        self.agent_action_group(
                            *action_idx,
                            &key,
                            count,
                            running,
                            children,
                            cx,
                        )
                        .into_any_element(),
                    );
                    *action_idx += 1;
                }
            };
            let flush_agent = |body: Stateful<Div>, items: &mut Vec<AnyElement>| -> Stateful<Div> {
                if items.is_empty() {
                    return body;
                }
                let children = std::mem::take(items);
                body.child(
                    row()
                        .items_start()
                        .gap(px(space::MD))
                        .py(px(space::SM))
                        .child(avatar(false, cx))
                        .child(
                            column()
                                .flex_1()
                                .min_w_0()
                                .gap(px(space::XS))
                                .child(heading_role("Agent".into()))
                                .children(children),
                        ),
                )
            };
            for (mi, msg) in rows.iter().enumerate().skip(first_shown) {
                let role = text(&msg["role"]);
                let content = {
                    let c = text(&msg["payload"]["content"]);
                    if c.is_empty() {
                        text(&msg["payload"]["text"])
                    } else {
                        c
                    }
                };
                let content = if matches!(content.as_str(), "null" | "undefined") {
                    String::new()
                } else {
                    content
                };
                if role != "tool" && orphan_count > 0 {
                    let children = std::mem::take(&mut orphan_children);
                    agent_items.push(
                        self.agent_action_group(
                            action_index,
                            &orphan_key,
                            orphan_count,
                            orphan_running,
                            children,
                            cx,
                        )
                        .into_any_element(),
                    );
                    action_index += 1;
                    orphan_count = 0;
                    orphan_running = false;
                }
                if role == "system" {
                    let is_delegation_checkpoint = msg["payload"]["delegatedRunIds"].is_array()
                        || content.starts_with("Delegation results (tool data)");
                    if is_delegation_checkpoint {
                        flush_pending_tools(&mut pending_group, &mut agent_items, &mut action_index);
                        let count = msg["payload"]["delegatedRunIds"]
                            .as_array()
                            .map_or(0, Vec::len);
                        let label = if count == 1 {
                            "Collected 1 subagent report".to_owned()
                        } else if count > 1 {
                            format!("Collected {count} subagent reports")
                        } else {
                            "Collected subagent results".to_owned()
                        };
                        agent_items.push(
                            row()
                                .gap(px(space::COMPACT))
                                .items_center()
                                .py(px(2.))
                                .child(
                                    Icon::new(Glyph::GitBranch)
                                        .small()
                                        .text_color(cx.theme().muted_foreground),
                                )
                                .child(caption(label, cx))
                                .into_any_element(),
                        );
                        continue;
                    }
                    flush_pending_tools(&mut pending_group, &mut agent_items, &mut action_index);
                    body = flush_agent(body, &mut agent_items);
                    let compacted = msg["payload"].get("activeGoal").is_some()
                        || content.contains("messages compacted):")
                        || content.is_empty();
                    if compacted {
                        let key = format!("compaction:{id}:{mi}");
                        let expanded = self.details.contains(&key);
                        body = body.child(column().w_full().min_w_0().gap_1()
                            .child(crate::ember::button(("agent-compaction", mi))
                                .ghost().small()
                                .icon(if expanded { Glyph::ChevronDown } else { Glyph::ChevronRight })
                                .label("Context compacted")
                                .aria_expanded(expanded)
                                .disabled(content.is_empty())
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if !v.details.remove(&key) { v.details.insert(key.clone()); }
                                    cx.notify();
                                })))
                            .when(expanded, |d| d.child(div().w_full().min_w_0()
                                .overflow_hidden().text_size(px(type_scale::LABEL))
                                .text_color(cx.theme().muted_foreground).child(content))));
                    } else {
                        body = body.child(div().w_full().min_w_0().overflow_hidden()
                            .text_size(px(type_scale::LABEL)).text_color(cx.theme().muted_foreground)
                            .child(content));
                    }
                    continue;
                }
                if role == "tool" {
                    let (call_id, tool_name, preview) = tool_result(&msg["payload"], &content);
                    if call_id.is_some_and(|id| rendered_calls.contains(id)) {
                        if let Some((index, _)) =
                            executions.next(call_id, &placed_outputs)
                        {
                            placed_outputs.insert(index);
                        }
                        continue;
                    }
                    if orphan_count == 0 {
                        orphan_key = format!("actions:{id}:orphan:{mi}");
                        orphan_expanded = self.details.contains(&orphan_key);
                        orphan_children.clear();
                        orphan_running = false;
                    }
                    orphan_count += 1;
                    if let Some((index, output)) =
                        executions.next(call_id, &placed_outputs)
                    {
                        placed_outputs.insert(index);
                        orphan_running |= output_running(output);
                        if orphan_expanded {
                            orphan_children.push(self.agent_tool_card(index, output, preview, cx));
                        }
                    } else if orphan_expanded {
                        let idx = preview_index;
                        preview_index += 1;
                        let key = call_id
                            .map(|c| format!("preview-{c}"))
                            .unwrap_or_else(|| format!("preview-orphan-{mi}-{idx}"));
                        orphan_children.push(self.agent_tool_preview(
                            idx,
                            &key,
                            tool_name,
                            &Value::Null,
                            Some(preview),
                            msg["payload"]["isError"] == true,
                            false,
                            cx,
                        ));
                    }
                    continue;
                }
                let user = role == "user";
                if user {
                    flush_pending_tools(&mut pending_group, &mut agent_items, &mut action_index);
                    body = flush_agent(body, &mut agent_items);
                    let mut card_div = div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(heading_role("You".into()));
                    if !content.is_empty() || !entries(&msg["payload"]["images"]).is_empty() {
                        card_div = card_div.child(self.agent_message_body(mi, msg, &content, cx));
                    }
                    body = body.child(
                        row()
                            .items_start()
                            .gap(px(space::MD))
                            .py(px(space::SM))
                            .rounded(px(radius::CARD))
                            .bg(cx.theme().muted)
                            .px(px(space::MD))
                            .child(avatar(true, cx))
                            .child(card_div),
                    );
                    continue;
                }
                let payload_reasoning = text(&msg["payload"]["reasoning"]);
                let reasoning = if payload_reasoning.is_empty() {
                    text(&msg["reasoning"])
                } else {
                    payload_reasoning
                };
                let reasoning_ms = msg["payload"]["reasoningMs"]
                    .as_u64()
                    .or_else(|| msg["payload"]["reasoning_ms"].as_u64())
                    .or_else(|| msg["reasoning_ms"].as_u64());
                let calls = agent_calls(&msg["payload"]);
                let error = msg["payload"]["error"]
                    .as_str()
                    .filter(|error| !error.is_empty());
                if content.trim().is_empty()
                    && reasoning.trim().is_empty()
                    && calls.is_empty()
                    && error.is_none()
                {
                    continue;
                }
                if !reasoning.trim().is_empty() {
                    flush_pending_tools(&mut pending_group, &mut agent_items, &mut action_index);
                    let key = format!("msg:{mi}");
                    let label = crate::chat_extras::thought_label(reasoning_ms);
                    agent_items.push(
                        self.agent_reasoning_card(
                            ReasoningCardIds::new(
                                ("agent-reasoning", mi),
                                ("agent-reasoning-preview", mi),
                                ("agent-reasoning-body", mi),
                            ),
                            key,
                            &reasoning,
                            &label,
                            cx,
                        )
                        .into_any_element(),
                    );
                }
                if !content.is_empty() {
                    flush_pending_tools(&mut pending_group, &mut agent_items, &mut action_index);
                    agent_items.push(self.agent_message_body(mi, msg, &content, cx).into_any_element());
                }
                if let Some(error) = error {
                    flush_pending_tools(&mut pending_group, &mut agent_items, &mut action_index);
                    agent_items.push(
                        crate::ember::notice_kind(
                            error.to_owned(),
                            crate::ember::NoticeKind::Error,
                            cx,
                        )
                        .into_any_element(),
                    );
                }
                if !calls.is_empty() {
                    let group = pending_group
                        .get_or_insert_with(|| (format!("actions:{id}:{mi}"), Vec::new(), 0, false));
                    let expanded = self.details.contains(&group.0);
                    for (ci, call) in calls.iter().enumerate() {
                        let function = call.get("function").unwrap_or(call);
                        let raw_args = &function["arguments"];
                        let call_id = call["id"]
                            .as_str()
                            .or_else(|| call["tool_call_id"].as_str());
                        if let Some(call_id) = call_id {
                            rendered_calls.insert(call_id.to_owned());
                        }
                        group.2 += 1;
                        if let Some((index, output)) =
                            executions.claim(call_id, &mut placed_outputs)
                        {
                            group.3 |= output_running(output);
                            if expanded {
                                group.1.push(self.agent_tool_card(index, output, &tool_arguments(raw_args), cx));
                            }
                        } else {
                            let call_running = call_id.is_some_and(|id| live_tool_calls.contains(id));
                            if call_running {
                                group.3 = true;
                            }
                            if expanded {
                                let idx = preview_index;
                                preview_index += 1;
                                let card_key = call_id
                                    .map(|c| format!("preview-{mi}-{c}"))
                                    .unwrap_or_else(|| format!("preview-{mi}-{ci}"));
                                let result = call_id.and_then(|c| tool_results.get(c));
                                group.1.push(self.agent_tool_preview(
                                    idx,
                                    &card_key,
                                    function["name"].as_str().unwrap_or_default(),
                                    raw_args,
                                    result.map(|(text, _)| text.as_str()),
                                    result.is_some_and(|(_, is_err)| *is_err),
                                    call_running,
                                    cx,
                                ));
                            }
                        }
                    }
                }
            }
            flush_pending_tools(&mut pending_group, &mut agent_items, &mut action_index);
            if orphan_count > 0 {
                let children = std::mem::take(&mut orphan_children);
                agent_items.push(
                    self.agent_action_group(
                        action_index,
                        &orphan_key,
                        orphan_count,
                        orphan_running,
                        children,
                        cx,
                    )
                    .into_any_element(),
                );
                action_index += 1;
            }
            let mut bi = 0usize;
            while bi < self.agent_live_blocks.len() {
                let block = &self.agent_live_blocks[bi];
                match text(&block["kind"]).as_str() {
                    "text" => {
                        let content = text(&block["content"]);
                        if content.trim().is_empty() {
                            bi += 1;
                            continue;
                        }
                        if block["channel"] == "reasoning" {
                            let key = format!("live-reasoning:{id}:{bi}");
                            let is_last = bi + 1 == self.agent_live_blocks.len();
                            let label = if active && is_last {
                                "Thinking…".to_owned()
                            } else {
                                crate::chat_extras::thought_label(
                                    self.agent_thinking_timer.millis().filter(|ms| *ms > 0),
                                )
                            };
                            agent_items.push(
                                self.agent_reasoning_card(
                                    ReasoningCardIds::new(
                                        ("agent-live-reasoning-toggle", bi),
                                        ("agent-live-reasoning-preview", bi),
                                        ("agent-live-reasoning-body", bi),
                                    ),
                                    key,
                                    content.trim(),
                                    &label,
                                    cx,
                                )
                                .into_any_element(),
                            );
                        } else {
                            agent_items.push(
                                markdown(("agent-live-block", bi), content.trim())
                                    .into_any_element(),
                            );
                        }
                        bi += 1;
                    }
                    "tool" => {
                        let start = bi;
                        let mut end = bi;
                        while end < self.agent_live_blocks.len()
                            && self.agent_live_blocks[end]["kind"] == "tool"
                        {
                            end += 1;
                        }
                        let first_call = text(&self.agent_live_blocks[start]["tool_call_id"]);
                        let key = if first_call.is_empty() {
                            format!("live-actions:{id}:{start}")
                        } else {
                            format!("live-actions:{id}:{first_call}")
                        };
                        let expanded = self.details.contains(&key);
                        let mut children = Vec::<Div>::new();
                        let mut count = 0usize;
                        let mut running = false;
                        for block in &self.agent_live_blocks[start..end] {
                            let call_id = text(&block["tool_call_id"]);
                            if !call_id.is_empty() && rendered_calls.contains(&call_id) {
                                continue;
                            }
                            if let Some((index, output)) =
                                executions.next(Some(call_id.as_str()), &placed_outputs)
                            {
                                placed_outputs.insert(index);
                                count += 1;
                                running |= output_running(output);
                                if expanded {
                                    children.push(self.agent_tool_card(index, output, "", cx));
                                }
                            } else if !call_id.is_empty()
                                && executions.contains(&call_id)
                            {
                                continue;
                            } else {
                                count += 1;
                                running = true;
                                if expanded {
                                    children.push(
                                        row()
                                            .gap_2()
                                            .child(crate::ember::spinner(cx))
                                            .child(caption(
                                                format!("{} running…", text(&block["tool"])),
                                                cx,
                                            )),
                                    );
                                }
                            }
                        }
                        if count > 0 {
                            agent_items.push(
                                self.agent_action_group(
                                    action_index,
                                    &key,
                                    count,
                                    running,
                                    children,
                                    cx,
                                )
                                .into_any_element(),
                            );
                            action_index += 1;
                        }
                        bi = end;
                    }
                    "approval" => {
                        let phase = text(&block["phase"]);
                        let tool = text(&block["tool"]).replace('_', " ");
                        let reason = text(&block["reason"]);
                        let note = text(&block["note"]);
                        let decided_by = text(&block["decided_by"]);
                        let status = text(&block["status"]);
                        let message = if matches!(phase.as_str(), "started" | "reviewing")
                            && status.is_empty()
                        {
                            format!(
                                "Reviewer is evaluating {tool}. You can approve or deny it now instead."
                            )
                        } else if phase == "declined" && status.is_empty() {
                            if reason.is_empty() {
                                format!("Reviewer declined {tool}")
                            } else {
                                format!("Reviewer declined {tool}: {reason}")
                            }
                        } else if !status.is_empty() {
                            if phase == "approved" && status == "approved" && !reason.is_empty() {
                                format!("Auto-approved {tool}: {reason}")
                            } else if status == "denied"
                                && decided_by == "model-review"
                                && !note.is_empty()
                            {
                                note
                            } else {
                                let mut line = format!(
                                    "Approval {} for {tool}",
                                    match status.as_str() {
                                        "approved" => "approved",
                                        "denied" => "denied",
                                        other => other,
                                    }
                                );
                                if !decided_by.is_empty() {
                                    line.push_str(&format!(" by {decided_by}"));
                                }
                                line
                            }
                        } else if phase == "approved" {
                            if reason.is_empty() {
                                format!("Auto-approved {tool} by your instructions")
                            } else {
                                format!("Auto-approved {tool}: {reason}")
                            }
                        } else {
                            if reason.is_empty() {
                                format!("Approval escalated for {tool}")
                            } else {
                                format!("Approval escalated for {tool}: {reason}")
                            }
                        };
                        let kind = if phase == "approved" || status == "approved" {
                            crate::ember::NoticeKind::Success
                        } else if matches!(phase.as_str(), "escalated" | "declined")
                            || status == "denied"
                        {
                            crate::ember::NoticeKind::Warning
                        } else {
                            crate::ember::NoticeKind::Info
                        };
                        agent_items.push(crate::ember::notice_kind(message, kind, cx).into_any_element());
                        bi += 1;
                    }
                    _ => {
                        bi += 1;
                    }
                }
            }
            // Compatibility fallback if live state was restored without blocks.
            if self.agent_live_blocks.is_empty()
                && (!self.agent_live_text.trim().is_empty()
                    || !self.agent_live_reasoning.trim().is_empty())
            {
                if !self.agent_live_reasoning.trim().is_empty() {
                    let key = format!("live-reasoning-legacy:{id}");
                    agent_items.push(
                        self.agent_reasoning_card(
                            ReasoningCardIds::new(
                                "agent-live-reasoning-toggle",
                                "agent-live-reasoning-preview",
                                "agent-live-reasoning-legacy",
                            ),
                            key,
                            self.agent_live_reasoning.trim(),
                            if active { "Thinking…" } else { "Thoughts" },
                            cx,
                        )
                        .into_any_element(),
                    );
                }
                if !self.agent_live_text.trim().is_empty() {
                    agent_items.push(
                        markdown("agent-live-stream", self.agent_live_text.trim())
                            .into_any_element(),
                    );
                }
            }
            // The ledger outlives compacted messages. Only surface unplaced
            // in-flight executions while waiting for their transcript events.
            for (index, output) in outputs.iter().enumerate() {
                if active && output_running(output) && !placed_outputs.contains(&index)
                    && !output["tool_call_id"].as_str().is_some_and(|cid| rendered_calls.contains(cid))
                    && entries(&data["runs"]).iter().any(|run| session::occupied_run(run)
                        && (output["run_id"].is_null() || output["run_id"] == run["id"]))
                {
                    agent_items.push(self.agent_tool_card(index, output, "", cx).into_any_element());
                }
            }
            if active {
                agent_items.push(
                    row()
                        .gap(px(space::SM))
                        .items_center()
                        .child(crate::ember::spinner(cx))
                        .when_some(self.agent_progress.as_ref(), |r, progress| {
                            r.child(caption(progress.clone(), cx))
                        })
                        .when(self.agent_progress.is_none(), |r| {
                            r.child(caption("Working on the task…", cx))
                        })
                        .into_any_element(),
                );
            }
            body = flush_agent(body, &mut agent_items);
            if let Some(summary) = &self.agent_run_summary {
                body = body.child(self.agent_summary_panel(summary, cx));
            }
            if let Some(outcome) = self.agent_outcome.as_deref().filter(|_| self.agent_run_summary.is_none()) {
                let is_error = !outcome.starts_with("Run completed");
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
            if let Some(question) = self.agent_question() {
                live = live.child(self.agent_question_card(question, cx));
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
                let live_run = entries(&self.panel["runs"]).iter()
                    .find(|run| session::active_run(run))
                    .map(|run| text(&run["id"]));
                body = body.child(section_card(cx).gap(px(space::SM))
                        .child(caption(format!("{} waiting · {}", q.len(), if self.agent_options_pending() {
                            "Waiting for session settings"
                        } else if entries(&self.panel["runs"]).iter().any(session::interrupted_run) {
                            "Resume or discard the interrupted run first"
                        } else if live_run.is_some() {
                            "Read at the agent's next step, or sent when this run ends"
                        } else {
                            "Sends when the session is available"
                        }), cx))
                        .children(q.iter().enumerate().map(|(index, item)| {
                            let token = item.id;
                            let session = id.clone();
                            div().flex().flex_col().gap(px(space::SM)).items_start()
                                .when(!item.text.is_empty(), |row| row.child(item.text.clone()))
                                .when(!item.images.is_empty(), |row| row.child(
                                    caption(if item.images.len() == 1 { "1 image".to_owned() } else { format!("{} images", item.images.len()) }, cx)))
                                .when_some(live_run.clone(), |row, run| {
                                row.child(control(("send-queued", index), "Stop and send now", false, cx)
                                    .disabled(self.busy || self.queued_in_flight.contains_key(id) || self.paused_queues.contains(id))
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        if v.busy || v.queued_in_flight.contains_key(&session)
                                            || v.paused_queues.contains(&session)
                                            || !entries(&v.panel["runs"]).iter().any(|r| r["id"] == run && session::active_run(r)) {
                                            return;
                                        }
                                        let Some(queue) = v.followups.get_mut(&session) else { return };
                                        let Some(at) = queue.iter().position(|entry| entry.id == token) else { return };
                                        let next = queue.remove(at).unwrap();
                                        queue.push_front(next);
                                        v.start(Job::Work(A::CancelRun(session.clone(), run.clone())));
                                        cx.notify();
                                    })))
                            })
                        }))
                        .child(control("clear-queue", "Clear queue", false, cx).on_click(
                            cx.listener(move |v, _, _, cx| {
                                if v.busy || v.queued_in_flight.contains_key(&k) {
                                    return;
                                }
                                v.paused_queues.remove(&k);
                                let waiting = v.followups.remove(&k).unwrap_or_default();
                                if let Some(run) = v.live_agent_run()
                                    && let Some(client) = &v.queue_client
                                {
                                    let ids = waiting.into_iter().map(|item| item.id).collect();
                                    client.retract(k.clone(), run, ids);
                                }
                                cx.notify()
                            }),
                        )));
            }
        }
        body
    }

    fn agent_scroll_bottom_pill(&self, cx: &Context<Self>) -> Div {
        div()
            .absolute()
            .bottom(px(space::SM))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                control("agent-jump-bottom", "Go to bottom", false, cx)
                    .icon(Glyph::ArrowDown)
                    .rounded_full()
                    .px(px(space::MD))
                    .bg(cx.theme().popover)
                    .border_1()
                    .border_color(cx.theme().input)
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.agent_scroll_to_bottom();
                        cx.notify();
                    })),
            )
    }

    pub(super) fn agent_team_toggle(&self, cx: &Context<Self>) -> Button {
        let open = self.agent_team_open;
        let is_child = self.panel["session"]["runtime_metadata"]["parent_session_id"]
            .as_str()
            .is_some();
        let monitored = if is_child {
            let current_id = match &self.page {
                Page::Agent(id) => id.as_str(),
                _ => "",
            };
            self.agent_subagents
                .iter()
                .find(|child| child["childSessionId"].as_str() == Some(current_id))
                .and_then(|child| child["name"].as_str())
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    self.panel["session"]["title"]
                        .as_str()
                        .filter(|title| !title.is_empty())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| brazier_protocol::agent_types::subagent_name(current_id))
        } else {
            "Main agent".to_owned()
        };
        let total = self.agent_subagents.len();
        let approvals = self
            .agent_subagents
            .iter()
            .filter(|child| child["status"] == "awaiting-approval")
            .count();
        let active = self
            .agent_subagents
            .iter()
            .filter(|child| matches!(child["status"].as_str(), Some("running" | "queued")))
            .count();
        let mut hint = if open { "Hide agent tree" } else { "Show agent tree" }.to_owned();
        if total > 0 {
            hint.push_str(&format!(
                " · {total} {}",
                if total == 1 { "subagent" } else { "subagents" }
            ));
        }
        if approvals > 0 {
            hint.push_str(&format!(" · {approvals} pending approval"));
        } else if active > 0 {
            hint.push_str(&format!(" · {active} active"));
        }
        let badge_tone = if approvals > 0 {
            crate::ember::Tone::Warning
        } else if active > 0 {
            crate::ember::Tone::Accent
        } else {
            crate::ember::Tone::Neutral
        };
        let count_label = if total == 1 {
            "1 subagent".to_owned()
        } else {
            format!("{total} subagents")
        };
        let button = crate::ember::button("toggle-team")
            .small()
            .px(px(space::SM))
            .cursor_pointer()
            .accessibility_label(hint.clone())
            .tooltip(hint)
            .child(
                row()
                    .items_center()
                    .gap(px(space::COMPACT))
                    .child(
                        Icon::new(if is_child { Glyph::GitBranch } else { Glyph::Bot })
                            .small()
                            .text_color(cx.theme().primary),
                    )
                    .child(
                        div()
                            .max_w(px(140.))
                            .truncate()
                            .text_size(px(type_scale::LABEL))
                            .font_weight(FontWeight::MEDIUM)
                            .child(monitored),
                    )
                    .child(crate::ember::badge(count_label, badge_tone, cx))
                    .child(
                        Icon::new(if open {
                            Glyph::PanelRightClose
                        } else {
                            Glyph::PanelRightOpen
                        })
                        .small()
                        .text_color(cx.theme().muted_foreground),
                    ),
            )
            .on_click(cx.listener(|view, _, _, cx| {
                view.agent_team_open = !view.agent_team_open;
                cx.notify();
            }));
        if open {
            crate::ember::accent_tint(button, cx)
        } else {
            button
        }
    }

    fn agent_team(&self, cx: &Context<Self>) -> Div {
        let Page::Agent(current) = &self.page else { return column() };
        let root = self.panel["session"]["runtime_metadata"]["parent_session_id"]
            .as_str().unwrap_or(current);
        let main = task("team-main", if root == current { "Main agent · Current" } else { "Main agent" },
            A::Visit(Page::Agent(root.to_owned())), cx)
            .icon(Glyph::Bot).w_full().disabled(root == current)
            .tooltip("Back to parent task");
        let mut body = column().gap_2().p_3();
        if self.agent_subagents.iter().any(|child| {
            child["sharedGeneration"] == true && child["status"] == "running"
        }) {
            body = body.child(caption(
                "Agents share one generation slot. Tools can overlap. For simultaneous generation, enable Parallel subagents in model settings.",
                cx,
            ));
        }
        if self.agent_subagents.is_empty() {
            body = body.child(caption("No subagents yet", cx));
        }
        let mut groups = Vec::<(&str, Vec<usize>)>::new();
        for (index, child) in self.agent_subagents.iter().enumerate() {
            let run = child["parentRunId"].as_str().unwrap_or_default();
            if let Some((_, children)) = groups.iter_mut().find(|(id, _)| *id == run) {
                children.push(index);
            } else {
                groups.push((run, vec![index]));
            }
        }
        let priority = |index: &usize| match self.agent_subagents[*index]["status"].as_str() {
            Some("awaiting-approval") => 0,
            Some("running" | "queued") => 1,
            _ => 2,
        };
        groups.sort_by_key(|(_, children)| children.iter().map(priority).min());
        let multiple_runs = groups.len() > 1;
        for (run, mut children) in groups {
            children.sort_by_key(priority);
            let title = if run.is_empty() {
                "Delegated tasks".to_owned()
            } else {
                format!("Run {}", run.chars().take(8).collect::<String>())
            };
            let mut tree = column().gap_2().pl_3().border_l_1().border_color(cx.theme().border);
            for index in children {
                tree = tree.child(self.agent_subagent_card(index, &self.agent_subagents[index], cx));
            }
            body = body.when(multiple_runs, |d| d.child(caption(title, cx))).child(tree);
        }
        column().w(px(TEAM_WIDTH)).flex_shrink_0().h_full().border_l_1().border_color(cx.theme().border)
            .child(row().p_3().justify_between().child("Agent tree").child(
                icon_button("close-team", Glyph::X, "Close agent tree").on_click(cx.listener(|v, _, _, cx| {
                    v.agent_team_open = false;
                    cx.notify();
                }))
            ))
            .child(div().px_3().child(main))
            .child(div().id("agent-team-scroll").flex_1().min_h_0().overflow_y_scroll().child(body))
    }

    fn agent_subagent_card(&self, index: usize, subagent: &Value, cx: &Context<Self>) -> Div {
        let key = subagent["childSessionId"]
            .as_str()
            .or_else(|| subagent["toolCallId"].as_str())
            .unwrap_or_default()
            .to_owned();
        let name = subagent["name"].as_str().map(str::to_owned)
            .unwrap_or_else(|| brazier_protocol::agent_types::subagent_name(&key));
        let expanded = self.agent_expanded_subagents.contains(&key);
        let status = text(&subagent["status"]);
        let model = text(&subagent["model"]);
        let role = match subagent["role"].as_str() {
            Some("researcher") => "Researcher",
            Some("implementer") => "Implementer",
            Some("reviewer") => "Reviewer",
            _ => "Subagent",
        };
        let recovery = subagent["recoveryState"].as_str().unwrap_or_default();
        let needs_review = matches!(recovery, "conflict" | "needs-review");
        let worktree = text(&subagent["worktreePath"]);
        let files = entries(&subagent["report"]["filesChanged"]);
        let prompt = subagent["prompt"]
            .as_str()
            .or_else(|| subagent["task"].as_str())
            .unwrap_or_default()
            .to_owned();
        let summary = text(&subagent["summary"]);
        let error = text(&subagent["error"]);
        let tools = entries(&subagent["toolActivity"]);
        let approvals = entries(&subagent["approvals"]);
        let tone = crate::ember::Tone::from_status(if status.is_empty() { "running" } else { &status });
        let toggle_key = key.clone();
        let current = matches!(&self.page, Page::Agent(id) if id == &key);
        let mut card_div = card(cx, radius::GROUP)
            .when(current, |d| d.border_color(cx.theme().primary))
            .p_2()
            .gap_2()
            .child(
                crate::ember::button(("agent-subagent", index))
                    .custom(crate::ember::ghost_variant(false, cx))
                    .w_full()
                    .cursor_pointer()
                    .accessibility_label(if expanded {
                        "Hide subagent details"
                    } else {
                        "Show subagent details"
                    })
                    .child(
                        row().w_full().gap_2().min_w_0().flex_wrap()
                            .child(Icon::new(if expanded {
                                Glyph::ChevronDown
                            } else {
                                Glyph::ChevronRight
                            }).small().text_color(cx.theme().muted_foreground))
                            .child(Icon::new(Glyph::GitBranch).small().text_color(cx.theme().primary))
                            .child(div().font_weight(FontWeight::MEDIUM).min_w_0().truncate().child(name))
                            .child(crate::ember::badge(
                                crate::panels::agent_status_label(if status.is_empty() { "running" } else { &status }),
                                tone,
                                cx,
                            )),
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if !v.agent_expanded_subagents.remove(&toggle_key) {
                            v.agent_expanded_subagents.insert(toggle_key.clone());
                        }
                        cx.notify();
                    })),
            )
            .child(row().gap_2().flex_wrap()
                .child(caption(role, cx))
                .child(caption(match subagent["usage"]["completionTokens"].as_u64() {
                    Some(output) => match subagent["usage"]["promptTokens"].as_u64() {
                        Some(input) => format!("{input} in · {output} out"),
                        None => format!("{output} output tokens"),
                    },
                    None if matches!(status.as_str(), "running" | "queued") => "Tokens pending".to_owned(),
                    None => "Usage unavailable".to_owned(),
                }, cx))
                .when(expanded && !model.is_empty(), |r| r.child(caption(model_name(&model), cx)))
                .child(div().flex_1())
                .when(!files.is_empty(), |r| {
                    r.child(caption(format!("{} files changed", files.len()), cx))
                })
                .when(!tools.is_empty(), |r| {
                    r.child(caption(format!("{} tools", tools.len()), cx))
                })
                .when(!approvals.is_empty(), |r| {
                    r.child(caption(format!("{} pending approvals", approvals.len()), cx))
                }),
            )
            .when(!expanded && !prompt.is_empty(), |d| {
                let mut preview = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
                if let Some((end, _)) = preview.char_indices().nth(110) {
                    preview.truncate(end);
                    preview.push('…');
                }
                d.child(div().text_size(px(type_scale::BODY)).child(preview))
            })
            .when(expanded && !prompt.is_empty(), |d| {
                d.child(caption("Assignment", cx))
                    .child(div().text_size(px(type_scale::BODY)).child(prompt))
            });
        if !recovery.is_empty() && recovery != status {
            card_div = card_div.child(caption(
                format!("Recovery · {}", recovery.replace('-', " ")), cx,
            ));
        }
        if needs_review {
            let detail = if error.is_empty() {
                "Review the child changes before applying them to the parent workspace.".to_owned()
            } else {
                error.clone()
            };
            card_div = card_div.child(crate::ember::notice_kind(detail, crate::ember::NoticeKind::Error, cx));
        }
        if expanded || needs_review {
            if !files.is_empty() {
                let mut list = column().gap(px(2.)).child(caption("Changed files", cx));
                for file in files.iter().filter_map(Value::as_str) {
                    list = list.child(caption(file.to_owned(), cx));
                }
                if subagent["report"]["truncated"] == true {
                    list = list.child(caption("Report truncated. Open the child task for details.", cx));
                }
                card_div = card_div.child(list);
            }
            if !worktree.is_empty() {
                let copy_key = format!("agent-worktree-{key}");
                card_div = card_div.child(
                    row().gap_2().flex_wrap()
                        .child(caption(worktree.clone(), cx))
                        .child(crate::ember::copy_button(
                            ("copy-child-worktree", index), copy_key.clone(), "Copy worktree path",
                            worktree, self.copy_feedback_is_copied(&copy_key), cx,
                        )),
                );
            }
        }
        if current {
            card_div = card_div.child(caption("Current task", cx));
        } else if let Some(child) = subagent["childSessionId"].as_str() {
            card_div = card_div.child(task(
                ("open-child-task", index),
                if status == "awaiting-approval" { "Review approval" } else { "Open task" },
                A::Visit(Page::Agent(child.to_owned())), cx,
            ));
        }
        if expanded {
            if !tools.is_empty() {
                let mut list = column().gap(px(2.)).child(caption("Tool activity", cx));
                for tool in tools {
                    let tool_status = text(&tool["status"]);
                    let suffix = if tool["error"].as_str().is_some_and(|e| !e.is_empty()) {
                        format!(" · {}", text(&tool["error"]))
                    } else if !tool["environment"].as_str().unwrap_or_default().is_empty() {
                        format!(" · {}", text(&tool["environment"]))
                    } else {
                        String::new()
                    };
                    list = list.child(caption(
                        format!(
                            "{} · {}{suffix}",
                            tool["tool"].as_str().unwrap_or("Tool"),
                            if tool_status.is_empty() { "pending" } else { &tool_status }
                        ),
                        cx,
                    ));
                }
                card_div = card_div.child(list);
            }
            if !approvals.is_empty() {
                let mut list = column().gap(px(2.)).child(caption("Pending approvals", cx));
                for approval in approvals {
                    list = list.child(caption(
                        format!(
                            "{} · {} · {}",
                            text(&approval["tool"]).replace('_', " "),
                            text(&approval["risk"]),
                            text(&approval["summary"])
                        ),
                        cx,
                    ));
                }
                card_div = card_div.child(list);
            }
            if !summary.is_empty() {
                card_div = card_div.child(caption("Result", cx)).child(markdown(("agent-subagent-summary", index), &summary));
            }
            if !error.is_empty() && !needs_review {
                card_div = card_div.child(crate::ember::notice_kind(error, crate::ember::NoticeKind::Error, cx));
            }
        }
        card_div
    }

    fn agent_summary_panel(&self, summary: &Value, cx: &Context<Self>) -> Div {
        let summary_text = text(&summary["summary"]);
        if summary["compacted_messages"].is_u64() {
            return crate::ember::notice_kind(summary_text, crate::ember::NoticeKind::Success, cx);
        }
        let copy_value = if summary_text.is_empty() {
            summary.to_string()
        } else {
            summary_text.clone()
        };
        let collapsed = self.agent_summary_collapsed;
        let tool_count = summary["tool_call_count"]
            .as_u64()
            .unwrap_or_else(|| entries(&summary["tool_calls"]).len() as u64);
        let files = entries(&summary["files_changed"]);
        let commands = entries(&summary["commands_run"]);
        let host_actions = entries(&summary["host_actions"]);
        let failures = entries(&summary["failures"]);
        let approvals = entries(&summary["approvals"]);
        let requests = summary["approvals_requested"].as_u64().unwrap_or(0);
        let auto = summary["approvals_auto_approved"].as_u64().unwrap_or(0);
        let count = |n: u64, noun: &str| format!("{n} {noun}{}", if n == 1 { "" } else { "s" });
        let mut facts = vec![count(tool_count, "tool call")];
        if !files.is_empty() {
            facts.push(format!("{} changed", count(files.len() as u64, "file")));
        }
        if !commands.is_empty() {
            facts.push(format!("{} run", count(commands.len() as u64, "command")));
        }
        if requests > 0 {
            let decisions = count(requests, "approval");
            facts.push(if auto > 0 { format!("{decisions} ({auto} auto-approved)") } else { decisions });
        }
        if !host_actions.is_empty() {
            facts.push(count(host_actions.len() as u64, "host action"));
        }
        if !failures.is_empty() {
            facts.push(count(failures.len() as u64, "failure"));
        }
        if facts.len() == 1 && summary_text.is_empty() && approvals.is_empty() {
            return caption(if tool_count == 0 { "Run completed".to_owned() } else { facts.remove(0) }, cx);
        }
        let mut card_div = card(cx, radius::CARD)
            .p(px(space::MD))
            .gap(px(space::SM))
            .child(
                row().gap_2().flex_wrap()
                    .child(Icon::new(Glyph::CircleCheck).small().text_color(cx.theme().success))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Run summary"))
                    .child(div().flex_1())
                    .child(
                        control(
                            "agent-summary-toggle",
                            if collapsed { "Show details" } else { "Hide details" },
                            false,
                            cx,
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.agent_summary_collapsed = !v.agent_summary_collapsed;
                            cx.notify();
                        })),
                    )
                    .child(crate::ember::copy_button(
                        "copy-agent-summary",
                        "copy-agent-summary",
                        "Copy summary",
                        copy_value.clone(),
                        self.copy_feedback_is_copied("copy-agent-summary"),
                        cx,
                    )),
            )
            .child(caption(facts.join(" · "), cx))
            .when(!collapsed && !summary_text.is_empty(), |d| {
                d.child(div().text_size(px(type_scale::BODY)).child(summary_text.clone()))
            });
        if !collapsed {
            if !files.is_empty() {
                card_div = card_div.child(caption(
                    format!(
                        "Files changed: {}",
                        files.iter().map(text).collect::<Vec<_>>().join(", ")
                    ),
                    cx,
                ));
            }
            if !commands.is_empty() {
                card_div = card_div.child(caption(
                    format!(
                        "Commands: {}",
                        commands.iter().map(text).collect::<Vec<_>>().join(" · ")
                    ),
                    cx,
                ));
            }
            if !host_actions.is_empty() {
                card_div = card_div.child(caption(
                    format!(
                        "Host actions: {}",
                        host_actions.iter().map(text).collect::<Vec<_>>().join(", ")
                    ),
                    cx,
                ));
            }
            if !failures.is_empty() {
                card_div = card_div.child(caption(
                    format!(
                        "Failures: {}",
                        failures.iter().map(text).collect::<Vec<_>>().join("; ")
                    ),
                    cx,
                ));
            }
            if !approvals.is_empty() {
                let mut list = column().gap(px(space::XS)).child(caption("Approvals", cx));
                for approval in approvals {
                    let mut parts = vec![
                        approval["tool"].as_str().unwrap_or("tool").replace('_', " "),
                    ];
                    if let Some(phase) = approval["phase"].as_str() {
                        parts.push(phase.to_owned());
                    }
                    if let Some(status) = approval["status"].as_str() {
                        parts.push(status.to_owned());
                    }
                    if let Some(decision) = approval["decision"].as_str() {
                        parts.push(decision.to_owned());
                    }
                    if approval["auto_approved"] == true {
                        parts.push("auto-approved".into());
                    }
                    if let Some(reason) = approval["reason"]
                        .as_str()
                        .or_else(|| approval["auto_approval_reason"].as_str())
                        .filter(|r| !r.is_empty())
                    {
                        parts.push(format!("reason: {reason}"));
                    }
                    if let Some(by) = approval["decided_by_client_id"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                    {
                        parts.push(format!("decided by client {by}"));
                    }
                    if let Some(by) = approval["decided_by"]
                        .as_str()
                        .or_else(|| approval["decidedBy"].as_str())
                        .filter(|v| !v.is_empty())
                    {
                        parts.push(format!("decided by {by}"));
                    }
                    list = list.child(caption(parts.join(" · "), cx));
                }
                card_div = card_div.child(list);
            }
        }
        card_div
    }

    fn agent_reasoning_card(
        &self,
        ids: ReasoningCardIds,
        key: String,
        reasoning: &str,
        label: &str,
        cx: &Context<Self>,
    ) -> Div {
        let ReasoningCardIds {
            toggle: toggle_id,
            preview: preview_id,
            body: body_id,
        } = ids;
        let expanded = self.agent_expanded_reasoning.contains(&key);
        let preview: String = if expanded { String::new() } else {
            reasoning.split_whitespace().flat_map(|word| word.chars().chain([' ']))
                .take(240).collect()
        };
        column()
            .gap_1()
            .child(
                crate::ember::button(toggle_id)
                    .custom(crate::ember::ghost_variant(false, cx))
                    .h(px(24.))
                    .px_1()
                    .w_full()
                    .cursor_pointer()
                    .aria_expanded(expanded)
                    .accessibility_label(if expanded {
                        "Hide reasoning"
                    } else {
                        "Show reasoning"
                    })
                    .child(
                        row()
                            .w_full()
                            .gap(px(space::COMPACT))
                            .min_w_0()
                            .items_center()
                            .child(
                                Icon::new(if expanded {
                                    Glyph::ChevronDown
                                } else {
                                    Glyph::ChevronRight
                                })
                                .small()
                                .text_color(cx.theme().muted_foreground),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(type_scale::LABEL))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(label.to_owned()),
                            )
                            .when(!expanded && !preview.is_empty(), |r| {
                                r.child(
                                    crate::ember::ellipsis(preview_id, preview.trim_end().to_owned(), cx)
                                        .flex_1()
                                        .text_size(px(type_scale::CAPTION))
                                        .text_color(cx.theme().muted_foreground.opacity(0.75)),
                                )
                            }),
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if !v.agent_expanded_reasoning.remove(&key) {
                            v.agent_expanded_reasoning.insert(key.clone());
                        }
                        cx.notify();
                    })),
            )
            .when(expanded, move |d| {
                d.child(
                    div()
                        .pl_3()
                        .ml_1()
                        .border_l_1()
                        .border_color(cx.theme().border)
                        .text_color(cx.theme().muted_foreground)
                        .child(markdown(body_id, reasoning.trim())),
                )
            })
    }

    fn agent_action_group(
        &self,
        index: usize,
        key: &str,
        count: usize,
        running: bool,
        children: Vec<Div>,
        cx: &Context<Self>,
    ) -> Div {
        let expanded = self.details.contains(key);
        let label = if running {
            if count == 1 {
                "Using 1 tool…".to_owned()
            } else {
                format!("Using {count} tools…")
            }
        } else if count == 1 {
            "Used 1 tool".to_owned()
        } else {
            format!("Used {count} tools")
        };
        let toggle_key = key.to_owned();
        column()
            .gap_1()
            .child(
                crate::ember::button(("agent-actions", index))
                    .custom(crate::ember::ghost_variant(false, cx))
                    .h(px(24.))
                    .px_1()
                    .w_full()
                    .cursor_pointer()
                    .aria_expanded(expanded)
                    .accessibility_label(label.clone())
                    .child(
                        row()
                            .w_full()
                            .gap(px(space::COMPACT))
                            .min_w_0()
                            .items_center()
                            .child(
                                Icon::new(if expanded {
                                    Glyph::ChevronDown
                                } else {
                                    Glyph::ChevronRight
                                })
                                .small()
                                .text_color(cx.theme().muted_foreground),
                            )
                            .when(running, |r| r.child(crate::ember::spinner(cx)))
                            .when(!running, |r| {
                                r.child(
                                    Icon::new(Glyph::Wrench)
                                        .small()
                                        .text_color(cx.theme().primary),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_left()
                                    .text_size(px(type_scale::LABEL))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(label),
                            ),
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if !v.details.remove(&toggle_key) {
                            v.details.insert(toggle_key.clone());
                        }
                        cx.notify();
                    })),
            )
            .when(expanded, |d| {
                d.child(
                    column()
                        .pl_3()
                        .ml_1()
                        .border_l_1()
                        .border_color(cx.theme().border)
                        .gap(px(space::SM))
                        .children(children),
                )
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn agent_tool_preview(
        &self,
        index: usize,
        card_key: &str,
        name: &str,
        raw_args: &Value,
        output: Option<&str>,
        failed: bool,
        running: bool,
        cx: &Context<Self>,
    ) -> Div {
        let id = card_key.to_owned();
        let expanded = self.agent_editor.expanded_tool.as_ref() == Some(&id);
        let parsed_args = match raw_args {
            Value::String(raw) => serde_json::from_str::<Value>(raw).ok(),
            Value::Null => None,
            other => Some(other.clone()),
        };
        let pretty_args = match &parsed_args {
            Some(value) if !value.is_null() => {
                serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
            }
            _ => tool_arguments(raw_args),
        };
        let summary = tool_preview_summary(name, parsed_args.as_ref(), &pretty_args);
        let tint = if failed {
            cx.theme().danger
        } else if running {
            cx.theme().warning
        } else {
            cx.theme().primary
        };
        let status_label = if running {
            "running"
        } else if failed {
            "failed"
        } else if output.is_some() {
            "completed"
        } else {
            ""
        };
        let mut card_div = card(cx, 10.)
            .when(failed, |c| c.border_color(cx.theme().danger.opacity(0.4)))
            .flex()
            .flex_col()
            .gap_2()
            .p(px(space::SM))
            .child(
                crate::ember::button(("agent-tool-preview", index))
                    .custom(crate::ember::ghost_variant(false, cx))
                    .w_full()
                    .cursor_pointer()
                    .accessibility_label(format!("Toggle {name} details"))
                    .child(
                        row()
                            .w_full()
                            .gap(px(space::SM))
                            .items_center()
                            .when(running, |r| r.child(crate::ember::spinner(cx)))
                            .when(!running, |r| {
                                r.child(
                                    Icon::new(if failed {
                                        Glyph::CircleAlert
                                    } else if name.contains("subagent")
                                        || matches!(
                                            name,
                                            "list_agents" | "wait_agent" | "send_message" | "stop_agent"
                                        )
                                    {
                                        Glyph::GitBranch
                                    } else {
                                        Glyph::Wrench
                                    })
                                    .small()
                                    .text_color(tint),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(type_scale::BODY))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(name.to_owned()),
                            )
                            .when(!summary.is_empty(), |r| {
                                r.child(caption(summary, cx).max_w(px(320.)).truncate())
                            })
                            .child(div().flex_1())
                            .when(!status_label.is_empty(), |r| {
                                r.child(caption(status_label, cx))
                            })
                            .child(
                                Icon::new(if expanded {
                                    Glyph::ChevronDown
                                } else {
                                    Glyph::ChevronRight
                                })
                                .small(),
                            ),
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.agent_editor.expanded_tool = (!expanded).then(|| id.clone());
                        cx.notify();
                    })),
            );
        if expanded {
            if !pretty_args.is_empty() && pretty_args != "{}" {
                card_div = card_div.child(
                    column()
                        .id(("agent-tool-preview-args", index))
                        .gap_1()
                        .child(caption("Arguments", cx))
                        .child(
                            div()
                                .max_h(px(220.))
                            .overflow_y_scrollbar()
                            .rounded(px(6.))
                            .bg(cx.theme().background.opacity(0.55))
                            .p_2()
                            .font_family("monospace")
                            .text_size(px(11.))
                            .child(pretty_args),
                    ),
                );
            }
            if let Some(output) = output.filter(|s| !s.trim().is_empty()) {
                let formatted = serde_json::from_str::<Value>(output)
                    .ok()
                    .and_then(|value| serde_json::to_string_pretty(&value).ok())
                    .unwrap_or_else(|| output.to_owned());
                card_div = card_div.child(
                    column()
                        .id(("agent-tool-preview-output", index))
                        .gap_1()
                        .child(caption("Output", cx))
                        .child(
                            div()
                                .max_h(px(260.))
                            .overflow_y_scrollbar()
                            .rounded(px(6.))
                            .bg(cx.theme().background.opacity(0.55))
                            .p_2()
                            .font_family("monospace")
                            .text_size(px(11.))
                            .when(failed, |d| d.text_color(cx.theme().danger))
                            .child(formatted),
                    ),
                );
            }
        }
        card_div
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
            .unwrap_or(fallback).to_owned();
        let arguments = tool_arguments(&output["arguments"]);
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
            .child(crate::ember::button(("agent-tool-card", index)).custom(crate::ember::ghost_variant(false, cx)).w_full().cursor_pointer()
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

    fn agent_tools_button(&self, cx: &Context<Self>) -> Div {
        // A new task has the default tools until they are changed, and how many
        // that is depends on the host.
        let count = if self.page == Page::Agents {
            self.fields.agent_settings.enabled_tools.as_ref().map(Vec::len)
        } else {
            self.panel["session"]["enabled_tools"].as_array().map(Vec::len)
        };
        self.composer_trigger(Picker::AgentTools,
            icon_button("agent-session-tools", Glyph::Wrench, "Agent tools")
                .disabled(!self.can_change_agent_model())
                .w_auto()
                .px(px(space::MD))
                .label(count.map_or("Tools".to_owned(), |count| count.to_string()))
                .tooltip(count.map_or("Agent tools".to_owned(), |count| format!("{count} tools enabled · Agent tools")))
                .on_click(cx.listener(|v, _, window, cx| v.open_agent_tools(window, cx))))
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

    pub(crate) fn pick_agent_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let page = self.page.clone();
        let generation = self.connection_generation;
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picker.await {
                let _ = this.update_in(cx, |view, _, cx| {
                    if !view.busy && view.page == page && view.connection_generation == generation {
                        view.attach_agent_paths(paths, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn agent_attachments_blocked(&self) -> bool {
        matches!(self.page, Page::Agent(_)) && (self.agent_question().is_some()
            || entries(&self.panel["runs"]).iter().any(session::interrupted_run))
    }

    pub(crate) fn attach_agent_paths(
        &mut self,
        paths: impl IntoIterator<Item = std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        if self.agent_attachments_blocked() {
            self.notice = "Answer the question or finish the interrupted run before attaching files.".into();
            cx.notify();
            return;
        }
        use base64::Engine as _;
        let mut skipped = 0usize;
        let mut unsupported = 0usize;
        let mut limit_hit = false;
        for path in paths {
            if is_wav_path(&path) {
                if path
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.len() <= 32 * 1024 * 1024)
                {
                    if !self.agent_audio.contains(&path) {
                        self.agent_audio.push(path);
                    }
                } else {
                    skipped += 1;
                }
                continue;
            }
            let Some((mime, format)) = agent_image_format(&path) else {
                unsupported += 1;
                continue;
            };
            if self.agent_images.len() >= AGENT_IMAGE_LIMIT {
                limit_hit = true;
                continue;
            }
            if !path.metadata().is_ok_and(|m| m.is_file() && m.len() <= AGENT_IMAGE_MAX_BYTES as u64) {
                skipped += 1;
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                skipped += 1;
                continue;
            };
            if bytes.is_empty() || bytes.len() > AGENT_IMAGE_MAX_BYTES {
                skipped += 1;
                continue;
            }
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let preview = std::sync::Arc::new(Image::from_bytes(format, bytes));
            self.agent_images.push(AgentImage {
                name,
                data_url: format!("data:{mime};base64,{encoded}"),
                preview,
            });
        }
        self.status = if limit_hit {
            format!(
                "At most {AGENT_IMAGE_LIMIT} images can be attached. Remove one before adding another."
            )
        } else if skipped > 0 {
            "Skipped unavailable or oversized attachments. Images must be PNG, JPEG, WebP or GIF under 10 MB; WAV files must be under 32 MB.".into()
        } else if unsupported > 0 {
            "Skipped files the agent cannot use. Attach up to 8 PNG, JPEG, WebP or GIF images, or a WAV file to transcribe.".into()
        } else {
            String::new()
        };
        cx.notify();
    }

    pub(crate) fn attach_agent_clipboard(
        &mut self,
        item: &ClipboardItem,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.busy {
            return false;
        }
        if self.agent_attachments_blocked()
            && item
                .entries()
                .iter()
                .any(|entry| matches!(entry, ClipboardEntry::Image(_) | ClipboardEntry::ExternalPaths(_)))
        {
            self.notice = "Answer the question or finish the interrupted run before attaching files.".into();
            cx.notify();
            return true;
        }
        use base64::Engine as _;
        let mut handled = false;
        let mut paths = Vec::new();
        let mut error = None;
        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(image) => {
                    handled = true;
                    if self.agent_images.len() >= AGENT_IMAGE_LIMIT {
                        error = Some(format!(
                            "At most {AGENT_IMAGE_LIMIT} images can be attached."
                        ));
                        continue;
                    }
                    if let Err(problem) = session::validate_clipboard_image(image) {
                        error = Some(problem.to_string());
                        continue;
                    }
                    let Some((mime, _extension)) =
                        crate::domains::chat::clipboard_image_type(image.format())
                    else {
                        error = Some("Choose a PNG, JPEG, WebP, GIF or BMP image".into());
                        continue;
                    };
                    match session::clipboard_image_bytes(image) {
                        Ok(bytes) => {
                            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                            self.agent_images.push(AgentImage {
                                name: "Clipboard image".into(),
                                data_url: format!("data:{mime};base64,{encoded}"),
                                preview: std::sync::Arc::new(image.clone()),
                            });
                        }
                        Err(problem) => error = Some(format!("{problem:#}")),
                    }
                }
                ClipboardEntry::ExternalPaths(files) => {
                    handled = true;
                    paths.extend_from_slice(files.paths());
                }
                _ => {}
            }
        }
        if !paths.is_empty() {
            self.attach_agent_paths(paths, cx);
        }
        if let Some(error) = error {
            self.status = error;
        }
        if handled {
            cx.notify();
        }
        handled
    }

    fn agent_attachments(&self, cx: &Context<Self>) -> Option<Div> {
        if self.agent_images.is_empty() && self.agent_audio.is_empty() {
            return None;
        }
        let mut row_div = row().gap(px(space::SM)).flex_wrap().items_center();
        if !self.agent_images.is_empty() {
            row_div = row_div.child(caption(
                format!("Images {}/{}", self.agent_images.len(), AGENT_IMAGE_LIMIT),
                cx,
            ));
        }
        for (i, image) in self.agent_images.iter().enumerate() {
            row_div = row_div.child(
                row()
                    .gap(px(space::XS))
                    .p_1()
                    .rounded(px(radius::GROUP))
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        img(image.preview.clone())
                            .w(px(44.))
                            .h(px(44.))
                            .object_fit(ObjectFit::Cover),
                    )
                    .child(
                        icon_button(("remove-agent-image", i), Glyph::X, format!("Remove {}", image.name))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if i < v.agent_images.len() {
                                    v.agent_images.remove(i);
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }
        for (i, path) in self.agent_audio.iter().enumerate() {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            row_div = row_div.child(
                row()
                    .gap(px(space::XS))
                    .rounded(px(radius::GROUP))
                    .border_1()
                    .border_color(cx.theme().border)
                    .px(px(space::SM))
                    .py(px(space::XS))
                    .child(caption(name.clone(), cx))
                    .child(task(
                        ("agent-transcribe", i),
                        "Transcribe WAV",
                        A::Transcribe(path.clone()),
                        cx,
                    ))
                    .child(
                        icon_button(("remove-agent-audio", i), Glyph::X, format!("Remove {name}"))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if i < v.agent_audio.len() {
                                    v.agent_audio.remove(i);
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }
        Some(row_div)
    }

    fn agent_composer(&self, cx: &Context<Self>) -> Div {
        if self.agent_is_subagent() {
            let child_id = match &self.page {
                Page::Agent(id) => id.clone(),
                _ => String::new(),
            };
            let parent_id = self.panel["session"]["runtime_metadata"]["parent_session_id"]
                .as_str()
                .map(str::to_owned);
            if let Some((parent_session, parent_run, child_run, true)) =
                self.agent_subagent_context(&child_id)
            {
                let ready = !self.busy
                    && !self.fields.agent.read(cx).value().trim().is_empty();
                let stop_parent = parent_session.clone();
                let stop_parent_run = parent_run.clone();
                let stop_child = child_id.clone();
                let stop_child_run = child_run.clone();
                let actions = row()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(caption("Subagent guidance (queued for next turn)", cx))
                    .child(div().flex_1())
                    .child(
                        control("stop-subagent", "Stop subagent", false, cx)
                            .danger()
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.start(Job::Work(A::ManageSubagent {
                                    parent_session: stop_parent.clone(),
                                    parent_run: stop_parent_run.clone(),
                                    child_session: stop_child.clone(),
                                    child_run: stop_child_run.clone(),
                                    message: None,
                                }));
                                cx.notify();
                            })),
                    )
                    .child(
                        control("queue-subagent-guidance", "Queue guidance", true, cx)
                            .icon(Glyph::ArrowUp)
                            .disabled(!ready)
                            .on_click(cx.listener(|v, _, w, cx| v.send_agent_input(false, w, cx))),
                    );
                return self.agent_compose_box(actions, cx);
            }
            return row()
                .justify_center()
                .px(px(space::LG))
                .pb(px(space::LG))
                .flex_shrink_0()
                .child(
                    section_card(cx)
                        .w_full()
                        .max_w(px(WORKSPACE_WIDTH))
                        .p(px(space::MD))
                        .child(
                            row()
                                .w_full()
                                .items_center()
                                .gap_2()
                                .child(caption(
                                    "Subagent session is read-only once finished. Continue from the parent task.",
                                    cx,
                                ))
                                .child(div().flex_1())
                                .when_some(parent_id, |r, parent| {
                                    r.child(task(
                                        "subagent-back-to-parent",
                                        "Back to parent task",
                                        A::Visit(Page::Agent(parent)),
                                        cx,
                                    ))
                                }),
                        ),
                );
        }
        let active = entries(&self.panel["runs"])
            .iter()
            .find(|r| session::occupied_run(r));
        let has_images = !self.agent_images.is_empty();
        let ready = !self.agent_busy()
            && self.model_operation.is_none()
            && !self.agent_options_pending()
            && !self.agent_dispatching()
            && (!self.fields.agent.read(cx).value().trim().is_empty() || has_images);
        let mut actions = row()
            .w_full()
            .min_w_0()
            .items_center()
            .gap_2()
            .child(
                icon_button("attach-agent-images", Glyph::Paperclip, "Attach images or WAV")
                    .disabled(self.busy || self.agent_question().is_some() || active.is_some_and(session::interrupted_run))
                    .tooltip("Attach up to 8 images, or a WAV file to transcribe")
                    .on_click(cx.listener(|v, _, window, cx| v.pick_agent_files(window, cx))),
            )
            .child(self.agent_tools_button(cx))
            .child(self.agent_model_settings(cx))
            .child(self.model_slot(cx))
            .child(
                icon_button("dictate-task", Glyph::Mic, "Dictate follow-up")
                    .disabled(self.busy)
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.start(Job::Work(A::Dictate(TranscriptTarget::Agent)));
                        cx.notify()
                    })),
            );
        if active.is_some_and(session::interrupted_run) {
            actions = actions.child(caption("Resume or discard the interrupted run first.", cx));
        } else if self.agent_question().is_some() {
            actions = actions.child(control("answer-agent", "Answer", true, cx)
                .icon(Glyph::ArrowUp)
                .disabled(!ready)
                .on_click(cx.listener(|v, _, window, cx| v.send_agent_input(false, window, cx))));
        } else if active.is_some() {
            for interrupt in [true, false] {
                let label = if interrupt {
                    "Stop and send"
                } else {
                    "Steer"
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
        let composer = cx.weak_entity();
        let mut box_div = section_card(cx)
            .w_full().max_w(px(WORKSPACE_WIDTH))
            .gap(px(space::SM)).border_color(cx.theme().input).p(px(space::MD))
            .on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| {
                cx.stop_propagation();
                v.attach_agent_paths(paths.paths().iter().cloned(), cx);
            }));
        if self.picker_model().starts_with("remote:") {
            box_div = box_div.child(crate::observed(caption(
                "Task messages and tool results go to the remote model server.", cx,
            ).id("agent-remote-notice")));
        }
        if matches!(self.page, Page::Agent(_)) && !self.agent_is_subagent()
            && let Some(goal) = entries(&self.panel["data"]).iter().rev()
                .find_map(|message| message["payload"].get("activeGoal")).and_then(Value::as_str)
        {
            box_div = box_div.child(ember::ellipsis("agent-active-goal", format!("Goal · {goal}"), cx)
                .w_full().text_size(px(type_scale::LABEL)).text_color(cx.theme().primary));
        }
        if let Some(attachments) = self.agent_attachments(cx) {
            box_div = box_div.child(
                column()
                    .id("agent-attachments")
                    .max_h(px(112.))
                    .overflow_y_scroll()
                    .child(attachments),
            );
        }
        row().justify_center().px(px(space::LG)).pb(px(space::LG)).flex_shrink_0()
            .child(box_div
                .child(
                    Textarea::new(&self.fields.agent)
                        .on_paste(move |item, _, cx| {
                            composer
                                .update(cx, |view, cx| view.attach_agent_clipboard(item, cx))
                                .unwrap_or_default()
                        })
                        .appearance(false).bordered(false).p_0().min_h(px(44.))
                        .max_h(px(180.)).text_size(px(type_scale::BODY)).line_height(relative(1.5)),
                )
                .child(self.agent_command_suggestions(cx))
                .child(actions))
    }

    pub(crate) fn submit_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = self.fields.agent.read(cx).value().trim().to_owned();
        if !agent_input_fits(&task, &self.agent_images) {
            self.notice = "This message exceeds 20 MB. Shorten it or send fewer images.".into();
            cx.notify();
            return;
        }
        let images: Vec<String> = self
            .agent_images
            .iter()
            .map(|image| image.data_url.clone())
            .collect();
        if self.agent_busy() || self.agent_options_pending() {
            return;
        }
        if task.is_empty() && images.is_empty() {
            return;
        }
        if self.model.is_empty() {
            self.notice = "Choose a model before starting a task.".into();
            cx.notify();
            return;
        }
        if self.model_operation.is_some() {
            return;
        }
        self.status.clear();
        let mut settings = self.fields.agent_settings.clone();
        let config = &self.computer.agent_config;
        if settings.permission_mode != "sandbox-only" && self.panel["can_use_computer"] != false {
            settings.computer_use_enabled = config.explicit_enabled(settings.heavy);
        }
        if settings.computer_use_targets.is_none() && config.targets_explicit {
            settings.computer_use_targets = Some(config.ordered_targets());
        }
        self.submit_agent_job(A::CreateAgent(
            self.model.clone(),
            task,
            self.fields.folder.read(cx).value().trim().to_owned(),
            settings,
            images,
        ), window, cx);
        cx.notify()
    }

    pub(crate) fn set_agent_folder(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.fields.folder.read(cx).value().as_ref() != path {
            // Programmatic changes bypass the input's Change event. A source
            // checkout choice belongs to the previous workspace only.
            self.fields.agent_settings.worktree = None;
            self.fields.folder.update(cx, |field, cx| field.set_value(path, window, cx));
            cx.notify();
        }
    }

    fn new_agent(&self, window: &Window, cx: &Context<Self>) -> Div {
        let compact = window.viewport_size().height < px(790.);
        let settings = &self.fields.agent_settings;
        let options_locked = self.agent_busy() || self.agent_options_pending();
        let mut mode = crate::ember::group(cx);
        for (heavy, label) in [(false, "Light"), (true, "Heavy")] {
            mode = mode.child(
                crate::ember::segment(("runtime", heavy as usize), label, settings.heavy == heavy, cx)
                    .tooltip(if heavy {
                        "Heavy mode · adds Git and enabled extra tools"
                    } else {
                        "Light mode · core tools and delegation"
                    })
                    .disabled(options_locked)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        let s = &mut v.fields.agent_settings;
                        if s.heavy != heavy {
                            s.heavy = heavy;
                            s.enabled_tools = None;
                            v.agent_editor = Editor::default();
                        }
                        cx.notify()
                    })),
            );
        }
        let perm_row = self.permission_selector(settings.permission_mode, cx);
        let mut tree = crate::ember::group(cx);
        for (i, (value, label)) in [(None, "Auto"), (Some(true), "Isolated"), (Some(false), "Source")]
            .into_iter()
            .enumerate()
        {
            tree = tree.child(
                crate::ember::segment(("worktree", i), label, settings.worktree == value, cx)
                    .tooltip("Auto uses the folder’s last choice or isolates Git folders by default. Isolated works in a separate Git worktree; Source edits the folder directly.")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.fields.agent_settings.worktree = value;
                        cx.notify()
                    })),
            );
        }
        let option_row = |label: &'static str, control: AnyElement| {
            row()
                .w_full()
                .gap(px(space::MD))
                .items_center()
                .child(
                    div()
                        .w(px(92.))
                        .flex_shrink_0()
                        .text_size(px(type_scale::LABEL))
                        .text_color(cx.theme().secondary_foreground)
                        .child(label),
                )
                .child(row().flex_1().min_w_0().gap(px(space::SM)).flex_wrap().child(control))
        };
        use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
        let shared = self.panel["workspaces"].as_array();
        let allowed: HashSet<_> = shared.into_iter().flatten().filter_map(Value::as_str).collect();
        let mut seen = HashSet::new();
        let folders: Vec<_> = self.agent_sessions.iter()
            .filter(|session| session["runtime_metadata"]["kind"] != "subagent")
            .filter_map(crate::panels::agent_folder)
            .filter(|path| shared.is_none() || allowed.contains(path))
            .chain(shared.into_iter().flatten().filter_map(Value::as_str))
            .filter(|path| seen.insert(*path))
            .map(str::to_owned)
            .collect();
        let has_folders = !folders.is_empty();
        let selected = self.fields.folder.read(cx).value().to_string();
        let weak = cx.weak_entity();
        let recent = control("recent-agent-folders", if shared.is_some() { "Folders ▾" } else { "Recent ▾" }, false, cx)
            .tooltip("Choose a project folder on the selected host")
            .dropdown_menu(move |mut menu, _, _| {
                for path in &folders {
                    let weak = weak.clone();
                    let path = path.clone();
                    menu = menu.item(PopupMenuItem::new(path.clone())
                        .checked(selected == path)
                        .on_click(move |_, window, cx| {
                            let _ = weak.update(cx, |v, cx| {
                                v.set_agent_folder(path.clone(), window, cx);
                            });
                        }));
                }
                menu
            });
        let local_host = self.hosts.current.is_none();
        let browse = control("browse-folder", "Browse…", false, cx).on_click(cx.listener(
            |v, _, window, cx| {
                let generation = v.connection_generation;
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
                            if v.connection_generation == generation && v.page == Page::Agents && v.hosts.current.is_none() {
                                v.set_agent_folder(dir.display().to_string(), window, cx);
                            }
                        });
                    }
                })
                .detach();
            },
        ));
        let sandbox = &self.panel["sandbox"];
        let unsandboxed = sandbox["isolated"] == false && sandbox["sandboxed_execution"] != true;
        let needs_setup = self.models_loaded && !self.models.iter().any(chat_model);
        let settings = section_card(cx)
            .w_full()
            .max_w(px(WORKSPACE_WIDTH))
            .gap(px(space::SM))
            .flex_shrink_0()
            .child(row().gap(px(space::SM))
                .child(Icon::new(Glyph::Bot).small().text_color(cx.theme().primary))
                .child(heading("New task"))
                .child(div().flex_1())
                .when(needs_setup && self.can_manage(), |r| r.child(
                    control("agent-recommended", "Recommended Models", true, cx)
                        .disabled(options_locked)
                        .on_click(cx.listener(|v, _, window, cx| {
                            v.execute(&shell::Entry::Visit(Page::Recommendations), window, cx);
                        })),
                )))
            .when(needs_setup, |d| d.child(caption(if self.can_manage() {
                "Install a chat model to run tasks on this host."
            } else {
                "Ask the host administrator to install a chat model, or choose another host."
            }, cx)))
            .child(option_row("Runs on", crate::ember::button("agent-execution")
                .label(format!("{} ▾", self.host_name()))
                .disabled(options_locked)
                .tooltip("Choose the host that owns the workspace and runs tools. Switching hosts resets the folder and attachments.")
                .on_click(cx.listener(|v, _, w, cx| v.open_hosts(w, cx)))
                .into_any_element()))
            .when(unsandboxed, |d| {
                d.child(
                    crate::ember::notice_kind(
                        "No OS sandbox is available on this host. Commands for new tasks can run unsandboxed with your privileges and will ask first.",
                        crate::ember::NoticeKind::Warning,
                        cx,
                    )
                    .mx_0(),
                )
            })
            .child(option_row(
                "Folder",
                row()
                    .w_full()
                    .gap(px(space::SM))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(crate::ember::field(&self.fields.folder, cx)),
                    )
                    .when(has_folders, |r| r.child(recent))
                    .when(local_host, |r| r.child(browse))
                    .into_any_element(),
            ))
            .when_some(self.panel["workspace_error"].as_str(), |d, error| d.child(notice(error, cx)))
            .when(shared.is_some() && !has_folders, |d| d.child(caption(
                "No folders are available yet. The host owner can share a folder with a member in Manage → Users & Devices, or open it in Agent for their own account.", cx,
            )))
            .child(option_row("Checkout", tree.into_any_element()))
            .child(option_row("Runtime", mode.into_any_element()))
            .child(option_row(
                "Permissions",
                row()
                    .gap(px(space::SM))
                    .flex_wrap()
                    .child(perm_row)
                    .child(
                        control("new-agent-prompt", "System prompt", false, cx)
                            .ghost()
                            .icon(Glyph::Pencil)
                            .disabled(options_locked)
                            .on_click(cx.listener(|v, _, window, cx| v.open_agent_prompt(window, cx))),
                    )
                    .into_any_element(),
            ))
            .child(caption(
                editor::permission_help(settings.permission_mode),
                cx,
            ));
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
                    if needs_source {
                        match v.fields.agent_settings.worktree {
                            None => {
                                v.fields.agent_settings.worktree = Some(false);
                                v.notice = "Source checkout selected so the agent can see uncommitted changes.".into();
                            }
                            Some(true) => v.notice = "Choose Source to review changes in your original checkout.".into(),
                            Some(false) => {}
                        }
                    }
                    v.fields.agent.update(cx, |s, cx| {
                        let current = s.value();
                        let current = current.trim_end();
                        if current.is_empty() {
                            s.set_value(prompt, w, cx);
                        } else if !current.ends_with(prompt) {
                            s.set_value(format!("{current}\n\n{prompt}"), w, cx);
                        }
                    });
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
        let disabled = self.agent_busy()
            || self.agent_options_pending()
            || self.model_operation.is_some()
            || self.model.is_empty()
            || (self.fields.agent.read(cx).value().trim().is_empty()
                && self.agent_images.is_empty());
        let run = control("run-agent", "Run", false, cx)
            .tooltip(if needs_setup { "Install a chat model to run tasks" }
                else if self.model_operation.is_some() { "Wait for the model to finish loading" }
                else if self.model.is_empty() { "Choose a chat model first" }
                else if disabled { "Enter a task or attach an image" }
                else { "Run task" })
            .primary()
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
            // The setup scrolls in a short window, so the composer always stays in view.
            .child(column().id("agent-setup").flex_1().min_h_0().overflow_y_scroll()
            .child(row().flex_shrink_0().justify_center().p(px(space::LG)).child(settings))
            .when_some(self.agent_editor_panel(cx), |body, panel| {
                body.child(row().flex_shrink_0().justify_center().px(px(space::LG)).child(
                    div().w_full().max_w(px(WORKSPACE_WIDTH)).child(panel),
                ))
            })
            .child(
                column()
                    .flex_grow(1.)
                    .flex_shrink_0()
                    .min_h(px(if compact { 108. } else { 210. }))
                    .px_4()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .when(!compact, |d| d.child(
                        row()
                            .justify_center()
                            .size(px(54.))
                            .rounded(px(radius::CARD))
                            .bg(cx.theme().accent)
                            .text_color(cx.theme().primary)
                            .text_size(px(type_scale::TITLE))
                            .font_weight(FontWeight::BOLD)
                            .child(">_"),
                    ).child(page_title("Give the agent a task")))
                    .child(
                        div()
                            .max_w_full()
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!(
                                "It can read, edit, and run commands in {location}."
                            )),
                    )
                    .child(prompts),
            ))
            .child(
                self.agent_compose_box(
                            row()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    icon_button("attach-agent-images", Glyph::Paperclip, "Attach images or WAV")
                                        .disabled(self.busy)
                                        .tooltip("Attach up to 8 images, or a WAV file to transcribe")
                                        .on_click(cx.listener(|v, _, window, cx| v.pick_agent_files(window, cx))),
                                )
                                .child(self.agent_tools_button(cx))
                                .child(self.agent_model_settings(cx))
                                .child(self.model_slot(cx))
                                .child(
                                    icon_button("dictate-task", Glyph::Mic, "Dictate task")
                                        .disabled(self.busy)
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

fn output_running(output: &Value) -> bool {
    matches!(
        text(&output["status"]).as_str(),
        "running" | "reviewing" | "awaiting-approval" | "pending"
    )
}

fn agent_calls(payload: &Value) -> &[Value] {
    payload["toolCalls"]
        .as_array()
        .or_else(|| payload["tool_calls"].as_array())
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn tool_arguments(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(raw) => raw.clone(),
        _ => value.to_string(),
    }
}

fn tool_preview_summary(name: &str, parsed: Option<&Value>, raw: &str) -> String {
    if name == "spawn_subagent"
        && let Some(args) = parsed.and_then(Value::as_object)
    {
        let mut parts = Vec::new();
        if let Some(label) = args.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            parts.push(label.to_owned());
        } else if let Some(names) = args.get("names").and_then(Value::as_array) {
            let joined = names
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            if !joined.is_empty() {
                parts.push(joined);
            }
        }
        if let Some(role) = args.get("role").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            parts.push(role.to_owned());
        }
        if args.get("background").and_then(Value::as_bool) == Some(true) {
            parts.push("background".to_owned());
        }
        if let Some(prompts) = args.get("prompts").and_then(Value::as_array) {
            parts.push(format!("{} tasks", prompts.len()));
        } else if let Some(prompt) = args.get("prompt").and_then(Value::as_str) {
            let one_line = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
            let snippet: String = one_line.chars().take(72).collect();
            if !snippet.is_empty() {
                parts.push(snippet);
            }
        }
        if !parts.is_empty() {
            return parts.join(" · ");
        }
    }
    let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact == "{}" {
        String::new()
    } else {
        compact.chars().take(100).collect()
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

/// The execution ledger, indexed by tool call. A transcript looks up every one
/// of its calls on every frame.
struct Executions<'a> {
    rows: &'a [Value],
    by_call: std::collections::HashMap<&'a str, Vec<usize>>,
}

impl<'a> Executions<'a> {
    fn new(rows: &'a [Value]) -> Self {
        let mut by_call = std::collections::HashMap::<_, Vec<usize>>::new();
        for (index, row) in rows.iter().enumerate() {
            if let Some(call) = row["tool_call_id"].as_str() {
                by_call.entry(call).or_default().push(index);
            }
        }
        Self { rows, by_call }
    }

    fn contains(&self, call_id: &str) -> bool {
        self.by_call.contains_key(call_id)
    }

    fn next(&self, call_id: Option<&str>, placed: &HashSet<usize>) -> Option<(usize, &'a Value)> {
        let index = *self.by_call.get(call_id?)?.iter().find(|index| !placed.contains(index))?;
        Some((index, &self.rows[index]))
    }

    /// Take the next execution of a call together with any repeats in the same
    /// run (retries, approval holds), returning the latest.
    fn claim(&self, call_id: Option<&str>, placed: &mut HashSet<usize>) -> Option<(usize, &'a Value)> {
        let (mut chosen, output) = self.next(call_id, placed)?;
        placed.insert(chosen);
        if let Some(run) = output["run_id"].as_str().filter(|run| !run.is_empty()) {
            for &index in &self.by_call[call_id?] {
                if self.rows[index]["run_id"] == run && placed.insert(index) {
                    chosen = index;
                }
            }
        }
        Some((chosen, &self.rows[chosen]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn saved_host_and_legacy_calls_keep_their_arguments() {
        let host = json!({"toolCalls":[{"name":"read", "arguments":{"path":"a"}}]});
        let legacy = json!({"tool_calls":[{"function":{"arguments":"raw"}}]});
        assert_eq!(tool_arguments(&agent_calls(&host)[0]["arguments"]), r#"{"path":"a"}"#);
        assert_eq!(tool_arguments(&agent_calls(&legacy)[0]["function"]["arguments"]), "raw");
    }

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
        let (index, output) = Executions::new(&outputs).next(id, &placed).unwrap();
        assert_eq!(index, 1);
        assert_eq!(output["artifact_id"], "artifact");
        let legacy = json!({"tool_call_id":"first","tool_name":"read_file"});
        let (id, name, preview) = tool_result(&legacy, "legacy contents");
        assert_eq!((name, preview), ("read_file", "legacy contents"));
        assert_eq!(Executions::new(&outputs).next(id, &placed).unwrap().0, 0);
        assert!(Executions::new(&outputs).next(None, &placed).is_none());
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
            let (index, output) = Executions::new(&outputs).next(Some(call_id), &placed).unwrap();
            assert_eq!(output["artifact_id"], artifact);
            assert!(placed.insert(index));
        }
        assert!(Executions::new(&outputs).next(Some("call_1"), &placed).is_none());
    }

    #[::core::prelude::v1::test]
    fn photo_only_messages_and_live_replacements_have_distinct_layouts() {
        let key = |row: Value, url: &str| message_signature(&row, "", &[json!(url)]);
        assert_ne!(key(json!({}), "first"), key(json!({}), "second"));
        assert_ne!(key(json!({"id":"a"}), "first"), key(json!({"id":"b"}), "first"));
        assert_ne!(key(json!({"id":"a"}), "first"), key(json!({}), "first"));
        for value in [json!({"url":"first"}), json!({"image_url":{"url":"first"}})] {
            assert_eq!(message_signature(&Value::Null, "", &[value]), key(json!({}), "first"));
        }
    }

    #[::core::prelude::v1::test]
    fn agent_photos_are_reused_bounded_and_scoped_to_the_current_transcript() {
        use base64::Engine as _;
        let mut window = TranscriptWindow::default();
        window.update("first", 1, true);
        let url = "data:image/png;base64,YWJj";
        let original = window.photos.get_mut().get((0, 0), url).unwrap();
        window.update("first", 2, true);
        assert!(std::sync::Arc::ptr_eq(&original, &window.photos.get_mut().get((0, 0), url).unwrap()));
        for n in 0..=2 * AGENT_IMAGE_LIMIT {
            let data = base64::engine::general_purpose::STANDARD.encode([n as u8; 4]);
            window.photos.get_mut().get((1, n), &format!("data:image/png;base64,{data}")).unwrap();
        }
        assert_eq!(window.photos.get_mut().images.len(), 2 * AGENT_IMAGE_LIMIT);
        assert_eq!(window.photos.get_mut().bytes, 8 * AGENT_IMAGE_LIMIT);
        assert!(window.photos.get_mut().get((2, 0), "https://host/image.png").is_none());
        window.update("second", 2, true);
        assert_eq!(window.photos.get_mut().bytes, 0);
        assert!(!std::sync::Arc::ptr_eq(&original, &window.photos.get_mut().get((0, 0), url).unwrap()));
        window.update("second", 1, true);
        assert!(window.photos.get_mut().images.is_empty());
    }

    #[::core::prelude::v1::test]
    fn a_long_transcript_grows_backwards_and_holds_still_while_reading() {
        let mut window = TranscriptWindow::default();
        window.update("a", 300, true);
        assert_eq!(window.start, 240);
        // Reading further up: new messages never move the start.
        window.show_earlier();
        window.update("a", 500, false);
        assert_eq!(window.start, 180);
        window.update("a", 501, true);
        assert_eq!(window.start, 441);
        // Compaction leaves a short transcript; show all of it.
        window.update("a", 20, false);
        assert_eq!(window.start, 0);
        window.update("b", 100, false);
        assert_eq!(window.start, 40);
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
        assert!(Executions::new(&outputs).next(id, &placed).is_none());
        assert!(preview.starts_with("The user denied this action."));

        let completed = json!({
            "role":"tool","tool":"shell_run","toolCallId":"call_1","isError":false,
            "output":"The user denied this action."
        });
        let (id, _, _) = tool_result(&completed, "");
        let (index, output) = Executions::new(&outputs).next(id, &placed).unwrap();
        assert_eq!(output["artifact_id"], "completed-output");
        assert!(placed.insert(index));
        assert!(Executions::new(&outputs).next(id, &placed).is_none());
    }
}
