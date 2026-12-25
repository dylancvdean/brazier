use super::*;
use crate::workspace::{get, post, segment};
use anyhow::Result;
use daemon::{Daemon, checked};
use reqwest::Method;
use serde_json::json;

const ROOT: &str = "/api/v1/models/pirateface";

#[derive(Clone)]
pub(crate) enum Operation {
    Refresh,
    Update,
    Preview(String, Option<String>),
    Add(Value),
    Key(String),
    Settings(Value),
    Torrent(String, &'static str),
    Files(String, Vec<String>),
}

pub(super) async fn run(api: &Daemon, op: Operation, query: &str) -> Result<Value> {
    let keep_preview = !matches!(op, Operation::Preview(..));
    let mut preview = Value::Null;
    match op {
        Operation::Refresh => {}
        Operation::Update => post(api, &format!("{ROOT}/catalogue"), json!({})).await?,
        Operation::Preview(repo, quant) => {
            let mut request = api
                .request(Method::GET, &format!("{ROOT}/model"))
                .query(&[("repo", &repo)]);
            if let Some(quant) = &quant {
                request = request.query(&[("quant", quant)]);
            }
            // A model that cannot be opened says so in its own row, where the
            // other ways to get it are.
            preview = match checked(request).await {
                Ok(response) => response.json().await?,
                Err(error) => json!({ "error": host_message(&error) }),
            };
            preview["requested_repo"] = json!(repo);
            preview["requested_quant"] = json!(quant);
        }
        Operation::Add(body) => post(api, &format!("{ROOT}/torrents"), body).await?,
        Operation::Key(key) => {
            checked(
                api.request(Method::PUT, &format!("{ROOT}/key"))
                    .json(&json!({"key":key})),
            )
            .await?;
        }
        Operation::Settings(patch) => {
            let mut current = get(api, &format!("{ROOT}/torrents")).await?;
            let settings = current["settings"]
                .as_object_mut()
                .ok_or_else(|| anyhow::anyhow!("Torrent settings missing from host response"))?;
            settings.extend(patch.as_object().expect("settings patch").clone());
            checked(
                api.request(Method::PUT, &format!("{ROOT}/settings"))
                    .json(&settings),
            )
            .await?;
        }
        Operation::Torrent(hash, action) => {
            post(
                api,
                &format!("{ROOT}/torrents/{}", segment(&hash)?),
                json!({"action":action}),
            )
            .await?;
        }
        Operation::Files(hash, files) => {
            post(
                api,
                &format!("{ROOT}/torrents/{}", segment(&hash)?),
                json!({"action":"files", "files":files}),
            )
            .await?;
        }
    }
    let catalogue = checked(
        api.request(Method::GET, &format!("{ROOT}/catalogue"))
            .query(&[("q", query), ("limit", "100")]),
    );
    let torrents_path = format!("{ROOT}/torrents");
    let key_path = format!("{ROOT}/key");
    let (catalogue, client, key) =
        tokio::try_join!(catalogue, get(api, &torrents_path), get(api, &key_path))?;
    let hardware = get(api, "/api/v1/hardware").await.unwrap_or(Value::Null);
    let mut data = json!({"catalogue":catalogue.json::<Value>().await?,"client":client,
        "key_configured":key["configured"],"hardware":hardware});
    if !keep_preview {
        data["preview"] = preview;
    }
    Ok(data)
}

/// The host's own words, without the HTTP status in front.
fn host_message(error: &anyhow::Error) -> String {
    let message = error.to_string();
    message
        .split_once(" · ")
        .map_or(message.as_str(), |(_, message)| message)
        .to_owned()
}

pub(crate) struct Form {
    pub query: Entity<InputState>,
    key: Entity<InputState>,
    limits: [Entity<InputState>; 3],
    selected: std::collections::BTreeSet<String>,
    file_edits: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    /// Index into the preview's versions; None while choosing files by hand.
    version: Option<usize>,
    acknowledged: bool,
    /// Add the finished download to the model library, when it can be used there.
    install: bool,
    pub(crate) limit_error: Option<String>,
    loading: bool,
    /// The model whose versions were asked for last.
    /// The model whose versions are being looked up, until the answer arrives.
    pub(crate) opening: String,
    /// The search changed while a request was running.
    reload: bool,
    loaded_query: String,
}

const LIMITS: [(&str, &str); 3] = [
    ("download_kib", "Download limit (KB/s)"),
    ("upload_kib", "Upload limit (KB/s)"),
    ("seed_ratio", "Stop sharing after uploading this many times the size"),
];

fn limit_settings(original: &Value, limits: [&str; 3]) -> Result<Value> {
    let mut patch = json!({});
    for (i, raw) in limits.into_iter().enumerate() {
        let (key, label) = LIMITS[i];
        let value = if i == 2 {
            let field = crate::ember::NumericField::decimal(label, 0.0, 1000.0);
            let ratio = field
                .parse(raw)
                .map_err(|error| anyhow::anyhow!(error))?
                .ok_or_else(|| anyhow::anyhow!("{label} is required."))?;
            json!(ratio)
        } else {
            let field = crate::ember::NumericField::integer(label, 0, 4_000_000);
            let rate = field
                .parse(raw)
                .map_err(|error| anyhow::anyhow!(error))?
                .ok_or_else(|| anyhow::anyhow!("{label} is required."))?;
            json!(rate as u64)
        };
        if value != original[key] {
            patch[key] = value;
        }
    }
    Ok(patch)
}

impl Form {
    pub fn new(w: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let query = cx.new(|cx| InputState::new(w, cx).placeholder("Search models, or enter owner/model"));
        let key = cx.new(|cx| InputState::new(w, cx).placeholder("pfct_…").masked(true));
        let limits =
            LIMITS.map(|(_, label)| cx.new(|cx| InputState::new(w, cx).placeholder(label)));
        cx.subscribe(&query, |v, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                v.load_pirate(cx);
            }
            cx.notify();
        })
        .detach();
        cx.subscribe(&key, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        Self {
            query,
            key,
            limits,
            selected: Default::default(),
            file_edits: Default::default(),
            version: None,
            acknowledged: false,
            install: true,
            limit_error: None,
            loading: false,
            opening: String::new(),
            reload: false,
            loaded_query: String::new(),
        }
    }

    pub fn open(
        &mut self,
        data: &mut Value,
        previous: &Value,
        w: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        if data.get("preview").is_some() {
            self.reset_preview(&data["preview"]);
        } else if let Some(preview) = previous.get("preview") {
            data["preview"] = preview.clone();
        } else {
            self.reset_preview(&Value::Null);
        }
        self.sync_torrents(data);
        let settings = &data["client"]["settings"];
        // Never overwrite a limit someone is typing with the value it replaces.
        if *settings == previous["client"]["settings"] {
            return;
        }
        for (i, (key, _)) in LIMITS.iter().enumerate() {
            let value = &settings[*key];
            self.limits[i].update(cx, |s, cx| {
                s.set_value(
                    if value.is_null() {
                        String::new()
                    } else {
                        value.to_string()
                    },
                    w,
                    cx,
                )
            });
        }
    }

    fn sync_torrents(&mut self, data: &Value) {
        // Drop local per-torrent edits once the host confirms the same selection.
        for torrent in entries(&data["client"]["torrents"]) {
            let hash = text(&torrent["hash"]);
            let server: std::collections::BTreeSet<String> = entries(&torrent["selected"])
                .iter()
                .map(text)
                .collect();
            if self.file_edits.get(&hash).is_some_and(|local| *local == server) {
                self.file_edits.remove(&hash);
            }
        }
    }

    fn reset_preview(&mut self, preview: &Value) {
        self.acknowledged = false;
        self.install = true;
        self.selected.clear();
        let versions = entries(&preview["versions"]);
        // The host lists its pick first. Without file sizes it has no pick, and
        // the choice is left to the person.
        self.version = versions
            .iter()
            .position(|version| version["recommended"] == true || version["tight"] == true);
        if versions.is_empty() {
            self.selected
                .extend(entries(&preview["files"]).iter().map(|file| text(&file["path"])));
        }
    }

    /// The torrent and files a download would fetch right now.
    fn choice(&self, preview: &Value) -> (Value, Vec<String>) {
        match self
            .version
            .and_then(|index| entries(&preview["versions"]).get(index))
        {
            Some(version) => {
                let mut files: Vec<_> = entries(&version["files"]).iter().map(text).collect();
                files.extend(version["projector"].as_str().map(str::to_owned));
                (version["torrent"].clone(), files)
            }
            None => (
                preview["requested_quant"].clone(),
                self.selected.iter().cloned().collect(),
            ),
        }
    }
}

/// Fetch transfer state, and the list too when it or the search has changed.
async fn poll(api: &Daemon, query: &str, loaded: Option<(String, Value)>) -> Result<Value> {
    if let Some((loaded_query, build)) = loaded
        && loaded_query == query
    {
        let client = get(api, &format!("{ROOT}/torrents")).await?;
        if client["index"]["build"] == build {
            return Ok(json!({ "client": client }));
        }
    }
    run(api, Operation::Refresh, query).await
}

/// What a torrent is doing, in words that do not need torrent knowledge.
fn torrent_state(torrent: &Value) -> &'static str {
    let stats = &torrent["stats"];
    let sharing = stats["state"] == "live";
    if torrent["http_fallback"] == true {
        "Downloading from Hugging Face"
    } else if torrent["error"].as_str().is_some_and(|error| !error.is_empty()) {
        "Needs attention"
    } else if torrent["installed"] == true {
        match (torrent["engine"] == "files", sharing) {
            (true, true) => "Files downloaded · Sharing",
            (true, false) => "Files downloaded",
            (false, true) => "In your models · Sharing",
            (false, false) => "In your models",
        }
    } else if torrent["paused"] == true {
        "Paused"
    } else if stats["finished"] == true {
        "Finishing"
    } else if stats["state"] == "initializing" {
        "Checking files"
    } else if torrent["stalled"] == true {
        "Waiting for someone to share it"
    } else if sharing {
        "Downloading"
    } else {
        "Waiting to start"
    }
}

fn index_date(value: &Value) -> Option<String> {
    let date = chrono::NaiveDate::parse_from_str(value.as_str()?, "%Y-%m-%d").ok()?;
    Some(date.format("%b %-d, %Y").to_string())
}

/// One line on how current the list is, and what an update is waiting for.
fn index_line(catalogue: &Value) -> String {
    let count = catalogue["count"].as_u64().unwrap_or_default();
    let latest = index_date(&catalogue["latest_build"]);
    let build = index_date(&catalogue["build"]);
    if count == 0 {
        return if catalogue["updating"] == true {
            "Downloading the model list…".into()
        } else {
            "Download the model list to browse. You can also enter an exact owner/model.".into()
        };
    }
    let mut line = format!("{} models", downloads::group_digits(count));
    if let Some(build) = &build {
        line += &format!(" · List from {build}");
    }
    if catalogue["updating"] == true {
        if let Some(latest) = latest.filter(|latest| Some(latest) != build.as_ref()) {
            line += &format!(" · Getting {latest}");
        }
    } else if latest.is_some() && latest == build {
        line += " · Up to date";
    }
    line
}

impl Desktop {
    pub(crate) fn pirate(&mut self, op: Operation, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let query = self.manage.pirate.query.read(cx).value().trim().to_owned();
        self.manage.pirate.opening = match &op {
            Operation::Preview(repo, _) => repo.clone(),
            _ => String::new(),
        };
        self.start(Job::Work(A::ModelManage(requests::Edit::Pirate(op, query))));
        cx.notify();
    }

    /// Refresh the page quietly. Searching and polling must not lock the app's
    /// controls the way a requested change does.
    pub(crate) fn load_pirate(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            return;
        };
        if !self.panel["pirate"].is_object() {
            return;
        }
        if self.manage.pirate.loading {
            self.manage.pirate.reload = true;
            return;
        }
        self.manage.pirate.loading = true;
        self.manage.pirate.reload = false;
        let generation = self.connection_generation;
        let query = self.manage.pirate.query.read(cx).value().trim().to_owned();
        let loaded = (
            self.manage.pirate.loaded_query.clone(),
            self.panel["pirate"]["catalogue"]["build"].clone(),
        );
        let requested = query.clone();
        let task = self
            .runtime
            .spawn(async move { poll(&client, &requested, Some(loaded)).await });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                v.manage.pirate.loading = false;
                if v.connection_generation != generation || !v.panel["pirate"].is_object() {
                    return;
                }
                if let Ok(data) = result {
                    v.manage.pirate.loaded_query = query;
                    v.apply_pirate(data);
                    cx.notify();
                }
                if v.manage.pirate.reload {
                    v.load_pirate(cx);
                }
            });
        })
        .detach();
    }

    fn apply_pirate(&mut self, mut data: Value) {
        let installed = |client: &Value| {
            entries(&client["torrents"])
                .iter()
                .filter(|torrent| torrent["installed"] == true && torrent["engine"] != "index")
                .count()
        };
        let pirate = &mut self.panel["pirate"];
        if installed(&data["client"]) > installed(&pirate["client"]) {
            self.pending_model_refresh = true;
        }
        self.manage.pirate.sync_torrents(&data);
        if let Value::Object(index) = data["client"]["index"].clone()
            && data["catalogue"].is_null()
        {
            for (key, value) in index {
                pirate["catalogue"][key] = value;
            }
        }
        for key in ["client", "catalogue", "hardware", "key_configured"] {
            if !data[key].is_null() {
                pirate[key] = data[key].take();
            }
        }
    }

    fn pirate_button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        op: Operation,
        disabled: bool,
        cx: &Context<Self>,
    ) -> Button {
        control(id, label, false, cx)
            .disabled(disabled || self.busy || !self.manage.pirate.opening.is_empty())
            .on_click(cx.listener(move |v, _, _, cx| v.pirate(op.clone(), cx)))
    }

    pub(crate) fn disclosure(
        &self,
        key: String,
        label: &'static str,
        cx: &Context<Self>,
    ) -> (bool, Button) {
        let open = self.details.contains(&key);
        let button = crate::ember::button(ElementId::Name(key.clone().into()))
            .ghost()
            .small()
            .icon(if open {
                Glyph::ChevronDown
            } else {
                Glyph::ChevronRight
            })
            .label(label)
            .aria_expanded(open)
            .on_click(cx.listener(move |v, _, _, cx| {
                if !v.details.remove(&key) {
                    v.details.insert(key.clone());
                }
                cx.notify();
            }));
        (open, button)
    }

    pub(super) fn pirateface_panel(&self, cx: &Context<Self>) -> Div {
        let data = &self.panel["pirate"];
        // Until the host has answered, nothing here is known to be missing.
        if !data["client"]["settings"].is_object() {
            return section_card(cx).child(heading("Pirate Face")).child(
                row()
                    .gap_2()
                    .items_center()
                    .child(crate::ember::spinner(cx))
                    .child(caption("Loading the model list…", cx)),
            );
        }
        let catalogue = &data["catalogue"];
        let settings = &data["client"]["settings"];
        let consent = settings["seeding_enabled"].as_bool();
        let updating = catalogue["updating"] == true;
        let stalled = catalogue["stalled"] == true;
        let have_list = catalogue["count"].as_u64().unwrap_or_default() > 0;
        let query = self.manage.pirate.query.read(cx).value().trim().to_owned();
        let mut search = section_card(cx)
            .child(
                column()
                    .gap_1()
                    .child(heading("Pirate Face"))
                    .child(caption(
                        "Models people share directly with each other. While you download, others can see this host’s IP address and receive pieces from it.",
                        cx,
                    )),
            )
            .child(crate::ember::field(&self.manage.pirate.query, cx).aria_label("Search Pirate Face models"))
            .child(
                row()
                    .gap(px(space::SM))
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .child(
                        row()
                            .gap_2()
                            .items_center()
                            .min_w_0()
                            .when(updating && !stalled, |r| r.child(crate::ember::spinner(cx)))
                            .child(caption(index_line(catalogue), cx)),
                    )
                    .child(self.pirate_button(
                        "pf-update",
                        if !have_list {
                            "Download Model List"
                        } else if stalled {
                            "Try Again"
                        } else {
                            "Check for Updates"
                        },
                        Operation::Update,
                        consent.is_none() || (updating && !stalled),
                        cx,
                    )),
            );
        if updating && stalled {
            search = search.child(crate::ember::notice_kind(
                if have_list {
                    "Nobody is sharing the newest list right now. Your current list still works, and Brazier will finish the update when someone does."
                } else {
                    "Nobody is sharing the model list right now. Brazier will keep trying. Until then, you can enter an exact owner/model above."
                },
                crate::ember::NoticeKind::Info,
                cx,
            ));
        } else if updating
            && let (Some(done), Some(total)) = (
                catalogue["progress_bytes"].as_u64(),
                catalogue["total_bytes"].as_u64().filter(|total| *total > 0),
            )
        {
            search = search.child(pirate_progress(done, total, cx));
        }
        if let Some(error) = catalogue["error"].as_str() {
            search = search.child(crate::ember::notice_kind(
                format!("Couldn’t update the model list: {error}"),
                crate::ember::NoticeKind::Error,
                cx,
            ));
        }
        let mut panel = column().gap(px(space::MD));
        if consent.is_none() {
            panel = panel.child(self.pirate_consent(cx));
        }
        panel = panel.child(search);

        let torrents = entries(&data["client"]["torrents"]);
        let mut active = section_card(cx).child(heading("Downloading"));
        let mut finished = section_card(cx).child(heading("Downloaded"));
        let (mut has_active, mut has_finished) = (false, false);
        for (i, torrent) in torrents.iter().enumerate() {
            // The list is reported next to the search box.
            if torrent["engine"] == "index" {
                continue;
            }
            let item = self.pirate_torrent(i, torrent, consent, cx);
            if torrent["installed"] == true {
                finished = finished.child(item);
                has_finished = true;
            } else {
                active = active.child(item);
                has_active = true;
            }
        }
        panel = panel.when(has_active, |panel| panel.child(active));

        let models = entries(&catalogue["models"]);
        let preview = &data["preview"];
        let previewed = text(&preview["requested_repo"]);
        let listed = models.iter().any(|model| text(&model["repo"]) == previewed);
        if preview.is_object() && !listed {
            panel = panel.child(
                section_card(cx)
                    .child(heading(names::model_title(&previewed)))
                    .child(self.pirate_preview(preview, consent, cx)),
            );
        }
        let exact = query.split('/').filter(|part| !part.trim().is_empty()).count() == 2
            && query.matches('/').count() == 1;
        if exact && !models.iter().any(|model| text(&model["repo"]) == query) && previewed != query {
            panel = panel.child(
                section_card(cx).child(
                    row()
                        .gap(px(space::SM))
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .child(caption(format!("{query} isn’t in this list."), cx))
                        .child(self.pirate_button(
                            "pf-lookup",
                            "Look It Up Online",
                            Operation::Preview(query.clone(), None),
                            false,
                            cx,
                        )),
                ),
            );
        } else if have_list && models.is_empty() {
            panel = panel.child(crate::ember::empty_state(
                Glyph::Search,
                "No matching models",
                format!("Nothing in the list matches “{query}”. Try part of the name, or an exact owner/model."),
                cx,
            ));
        }
        if !models.is_empty() {
            let matches = catalogue["matches"].as_u64().unwrap_or_default();
            panel = panel.child(caption(
                if matches > models.len() as u64 {
                    format!(
                        "Best {} of {} for this computer",
                        models.len(),
                        downloads::group_digits(matches)
                    )
                } else {
                    format!("{matches} matching")
                },
                cx,
            ));
        }
        let mut list = column().gap_2();
        for (i, model) in models.iter().enumerate() {
            let repo = text(&model["repo"]);
            let open = previewed == repo;
            let publisher = repo.split_once('/').map_or(repo.as_str(), |(owner, _)| owner);
            let (fit, tone) = match text(&model["fit"]).as_str() {
                "gpu" | "system" => (Some("Fits in memory"), ember::Tone::Success),
                "offload" => (Some("Fits, but slower"), ember::Tone::Warning),
                "none" => (Some("Too large"), ember::Tone::Danger),
                "unsupported" => (Some("Needs a Mac"), ember::Tone::Danger),
                _ => (None, ember::Tone::Neutral),
            };
            let looking = self.manage.pirate.opening == repo;
            let action = if looking {
                control(("pf-choose-files", i), "Looking…", false, cx).disabled(true)
            } else if open {
                control(("pf-choose-files", i), "Hide", false, cx).on_click(cx.listener(
                    |v, _, _, cx| {
                        v.panel["pirate"]["preview"] = Value::Null;
                        cx.notify();
                    },
                ))
            } else {
                self.pirate_button(
                    ("pf-choose-files", i),
                    "Choose Version",
                    Operation::Preview(repo.clone(), None),
                    false,
                    cx,
                )
            };
            list = list.child(
                card(cx, 10.)
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        row()
                            .gap(px(space::SM))
                            .justify_between()
                            .items_center()
                            .child(
                                column()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        row()
                                            .gap_2()
                                            .flex_wrap()
                                            .items_center()
                                            .child(
                                                crate::ember::ellipsis(
                                                    ("pf-name", i),
                                                    names::model_title(&repo),
                                                    cx,
                                                )
                                                .text_size(px(13.))
                                                .font_weight(FontWeight::MEDIUM),
                                            )
                                            .when_some(fit, |r, fit| {
                                                r.child(ember::badge(fit, tone, cx))
                                            })
                                            .when(model["recommended"] == true, |r| {
                                                r.child(ember::badge(
                                                    "Recommended",
                                                    ember::Tone::Accent,
                                                    cx,
                                                ))
                                            })
                                            .when_some(
                                                model["estimated_weight_bytes"].as_u64(),
                                                |r, bytes| {
                                                    r.child(caption(
                                                        format!(
                                                            "About {}",
                                                            downloads::format_bytes(bytes)
                                                        ),
                                                        cx,
                                                    ))
                                                },
                                            ),
                                    )
                                    .child(caption(format!("by {publisher}"), cx)),
                            )
                            .child(action),
                    )
                    .when(open, |card| {
                        card.child(self.pirate_preview(preview, consent, cx))
                    }),
            );
        }
        panel = panel.child(list).when(has_finished, |panel| panel.child(finished));
        if settings.is_object() {
            let (open, toggle) =
                self.disclosure("pirate:settings".into(), "Sharing, limits and account key", cx);
            panel = panel.child(row().child(toggle)).when(open, |panel| {
                panel.child(self.pirate_settings(settings, data["key_configured"] == true, cx))
            });
        }
        panel
    }

    fn pirate_consent(&self, cx: &Context<Self>) -> Div {
        section_card(cx)
            .child(
                column()
                    .gap_1()
                    .child(heading("Keep sharing models after they download?"))
                    .child(caption(
                        "Sharing helps other people get the same model and uses your upload bandwidth, within the limit you set. Either way, pieces are shared while a download is running. You can change this later.",
                        cx,
                    )),
            )
            .child(
                row().gap_2().flex_wrap().children(
                    [
                        ("pf-consent-seed", "Keep Sharing", true),
                        ("pf-consent-no-seed", "Stop When Finished", false),
                    ]
                    .map(|(id, label, share)| {
                        control(id, label, share, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.pirate(
                                    Operation::Settings(json!({"seeding_enabled": share})),
                                    cx,
                                );
                            }))
                    }),
                ),
            )
    }

    fn pirate_torrent(
        &self,
        i: usize,
        torrent: &Value,
        consent: Option<bool>,
        cx: &Context<Self>,
    ) -> Div {
        let pirate_form = &self.manage.pirate;
        let hash = text(&torrent["hash"]);
        let repo = text(&torrent["repo"]);
        let revision = text(&torrent["revision"]);
        let stats = &torrent["stats"];
        let fallback = torrent["http_fallback"] == true;
        let installed = torrent["installed"] == true;
        let stopped = stats.is_null() || stats["state"] == "paused";
        let (done, total) = if fallback {
            (
                torrent["http_progress"]["done"].as_u64().unwrap_or_default(),
                torrent["http_progress"]["total"].as_u64().unwrap_or_default(),
            )
        } else {
            (
                stats["progress_bytes"].as_u64().unwrap_or_default(),
                stats["total_bytes"].as_u64().unwrap_or_default(),
            )
        };
        let mbps = |key: &str| {
            (stats["live"][key]["mbps"].as_f64().unwrap_or_default() * 1024.0 * 1024.0) as u64
        };
        let mut status = vec![torrent_state(torrent).to_owned()];
        if installed {
            status.push(downloads::format_bytes(total));
        } else if total > 0 {
            status.push(format!(
                "{} of {}",
                downloads::format_bytes(done),
                downloads::format_bytes(total)
            ));
        }
        if !installed && mbps("download_speed") > 0 {
            status.push(format!("{}/s", downloads::format_bytes(mbps("download_speed"))));
        }
        let mut actions = row().gap(px(space::SM)).flex_wrap();
        let (op, label) = match (!fallback && stopped, installed) {
            (true, true) => ("resume", "Share Again"),
            (true, false) => ("resume", "Resume"),
            (false, true) => ("pause", "Stop Sharing"),
            (false, false) => ("pause", "Pause"),
        };
        // Sharing again needs sharing turned on, so offer it only then.
        if op == "pause" || !installed || consent == Some(true) {
            actions = actions.child(self.pirate_button(
                (op, i),
                label,
                Operation::Torrent(hash.clone(), op),
                op == "resume" && consent.is_none(),
                cx,
            ));
        }
        if !installed && !fallback && torrent["http_available"] == true {
            actions = actions.child(
                self.pirate_button(
                    ("fallback", i),
                    "Use Hugging Face",
                    Operation::Torrent(hash.clone(), "fallback"),
                    consent.is_none(),
                    cx,
                )
                .tooltip("Download the same files, checked against the same checksums, from Hugging Face instead of other people"),
            );
        }
        let remove_hash = hash.clone();
        actions = actions.child(
            control(("remove-torrent", i), "Remove", false, cx)
                .danger()
                .disabled(self.busy)
                .on_click(cx.listener(move |v, _, window, cx| {
                    v.confirm_remove_torrent(remove_hash.clone(), window, cx);
                })),
        );
        let (open, toggle) = self.disclosure(format!("pirate:torrent:{hash}"), "Details", cx);
        let mut detail_col = column()
            .gap(px(space::XS))
            .pt(px(space::SM))
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                row()
                    .gap(px(space::SM))
                    .flex_wrap()
                    .justify_between()
                    .items_center()
                    .child(
                        column()
                            .flex_1()
                            .min_w(px(180.))
                            .child(
                                crate::ember::ellipsis(
                                    ("pirate-repo", i),
                                    names::model_title(&repo),
                                    cx,
                                )
                                .font_weight(FontWeight::MEDIUM),
                            )
                            .child(caption(status.join(" · "), cx)),
                    )
                    .child(actions),
            );
        if !installed && total > 0 {
            detail_col = detail_col.child(pirate_progress(done, total, cx));
        }
        if let Some(error) = torrent["error"]
            .as_str()
            .or_else(|| stats["error"].as_str())
            .filter(|error| !error.is_empty())
        {
            detail_col = detail_col.child(crate::ember::notice_kind(
                error.to_owned(),
                crate::ember::NoticeKind::Error,
                cx,
            ));
        }
        detail_col = detail_col.child(row().child(toggle));
        if !open {
            return detail_col;
        }
        let peers = &stats["live"]["snapshot"]["peer_stats"];
        let uploaded = stats["uploaded_bytes"].as_u64().unwrap_or_default();
        let copy_key = format!("copy-pirate-{i}");
        let copied = self.copy_feedback_is_copied(&copy_key);
        detail_col = detail_col
            .child(caption(
                format!(
                    "{repo} · revision {}",
                    revision.chars().take(12).collect::<String>()
                ),
                cx,
            ))
            .child(caption(
                format!(
                    "{} people connected, {} with the whole model · {} shared ({:.2}× its size) · {}/s up",
                    peers["live"].as_u64().unwrap_or_default(),
                    peers["live_seeders"].as_u64().unwrap_or_default(),
                    downloads::format_bytes(uploaded),
                    if total > 0 {
                        uploaded as f64 / total as f64
                    } else {
                        0.0
                    },
                    downloads::format_bytes(mbps("upload_speed")),
                ),
                cx,
            ))
            .child(
                row()
                    .gap_1()
                    .child(caption("Torrent", cx))
                    .child(
                        crate::ember::middle_ellipsis(("pirate-hash", i), hash.clone(), cx)
                            .text_size(px(11.))
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(crate::ember::copy_button(
                        ("copy-pirate", i),
                        copy_key,
                        "Copy",
                        hash.clone(),
                        copied,
                        cx,
                    )),
            );
        if let Some(path) = torrent["details"]["output_folder"]
            .as_str()
            .filter(|path| !path.is_empty())
        {
            detail_col = detail_col.child(
                row().gap_2().child(caption("Folder", cx)).child(
                    crate::ember::middle_ellipsis(("pirate-output", i), path.to_owned(), cx)
                        .text_size(px(11.5))
                        .text_color(cx.theme().muted_foreground),
                ),
            );
        }
        let details_files = entries(&torrent["details"]["files"])
            .iter()
            .filter(|file| file["attributes"]["padding"] != true)
            .cloned()
            .collect::<Vec<_>>();
        let server_selected: std::collections::BTreeSet<String> =
            entries(&torrent["selected"]).iter().map(text).collect();
        let selected = pirate_form
            .file_edits
            .get(&hash)
            .cloned()
            .unwrap_or_else(|| server_selected.clone());
        let edited = pirate_form.file_edits.contains_key(&hash);
        if !details_files.is_empty() {
            let mut files_col = column().gap_1().pt_1();
            for (fi, file) in details_files.iter().enumerate() {
                let path = text(&file["name"]);
                let length = file["length"]
                    .as_u64()
                    .or_else(|| file["size"].as_u64())
                    .unwrap_or_default();
                let path_for_toggle = path.clone();
                let hash_for_toggle = hash.clone();
                let server_selected_for_toggle = server_selected.clone();
                files_col = files_col.child(
                    crate::ember::toggle(("pirate-torrent-file", i * 1024 + fi))
                        .label(format!(
                            "{} · {}",
                            path_for_toggle,
                            downloads::format_bytes(length)
                        ))
                        .checked(selected.contains(&path))
                        .disabled(self.busy || torrent["engine"] == "index")
                        .on_change(cx.listener(move |v, on, _, cx| {
                            let entry = v
                                .manage
                                .pirate
                                .file_edits
                                .entry(hash_for_toggle.clone())
                                .or_insert_with(|| server_selected_for_toggle.clone());
                            if *on {
                                entry.insert(path_for_toggle.clone());
                            } else {
                                entry.remove(&path_for_toggle);
                            }
                            cx.notify();
                        })),
                );
            }
            if edited {
                let files: Vec<String> = selected.iter().cloned().collect();
                let hash_for_apply = hash.clone();
                let server_for_cancel = hash.clone();
                files_col = files_col.child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            control(("apply-pirate-files", i), "Apply File Selection", true, cx)
                                .disabled(
                                    self.busy
                                        || consent.is_none()
                                        || files.is_empty()
                                        || selected == server_selected,
                                )
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.pirate(
                                        Operation::Files(
                                            hash_for_apply.clone(),
                                            files.clone(),
                                        ),
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            control(("cancel-pirate-files", i), "Cancel", false, cx)
                                .disabled(self.busy)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.manage.pirate.file_edits.remove(&server_for_cancel);
                                    cx.notify();
                                })),
                        )
                        .child(caption(
                            format!(
                                "{} of {} files selected · {}",
                                selected.len(),
                                details_files.len(),
                                downloads::format_bytes(
                                    details_files
                                        .iter()
                                        .filter(|file| selected.contains(&text(&file["name"])))
                                        .filter_map(|file| {
                                            file["length"]
                                                .as_u64()
                                                .or_else(|| file["size"].as_u64())
                                        })
                                        .sum::<u64>()
                                )
                            ),
                            cx,
                        )),
                );
            }
            detail_col = detail_col.child(
                crate::ember::section_label("Files", cx),
            ).child(files_col);
        }
        detail_col.child(row().child(self.pirate_button(
            ("recheck", i),
            "Check Files Again",
            Operation::Torrent(hash, "recheck"),
            fallback || consent.is_none(),
            cx,
        )))
    }

    fn pirate_settings(&self, settings: &Value, configured: bool, cx: &Context<Self>) -> Div {
        let mut card = section_card(cx)
            .child(heading("Sharing and limits"));
        let seeding = settings["seeding_enabled"] == true;
        card = card
            .child(
                crate::ember::toggle("pf-seeding")
                    .label("Keep sharing finished downloads")
                    .checked(seeding)
                    .disabled(self.busy)
                    .on_change(cx.listener(|v, on, _, cx| {
                        v.pirate(
                            Operation::Settings(json!({"seeding_enabled": *on})),
                            cx,
                        );
                    })),
            )
            .child(hint(
                "When this is off, a download stops sharing once it finishes. Limits apply to all downloads together; 0 means no limit.",
                cx,
            ));
        for (i, (_, label)) in LIMITS.iter().enumerate() {
            card = card.child(caption(*label, cx)).child(
                crate::ember::field(&self.manage.pirate.limits[i], cx)
                    .aria_label(*label)
                    .disabled(self.busy),
            );
        }
        let original = settings.clone();
        if let Some(error) = &self.manage.pirate.limit_error {
            card = card.child(caption(error.clone(), cx).text_color(cx.theme().danger));
        }
        card.child(
            control("pf-limits", "Save Limits", false, cx)
                .disabled(self.busy)
                .on_click(cx.listener(move |v, _, _, cx| {
                    let raw = v
                        .manage
                        .pirate
                        .limits
                        .each_ref()
                        .map(|input| input.read(cx).value().to_string());
                    match limit_settings(&original, raw.each_ref().map(String::as_str)) {
                        Ok(settings) if settings != json!({}) => {
                            v.manage.pirate.limit_error = None;
                            v.pirate(Operation::Settings(settings), cx)
                        }
                        Ok(_) => {
                            v.manage.pirate.limit_error = Some("No limit changes to save.".into());
                        }
                        Err(error) => {
                            v.manage.pirate.limit_error =
                                Some(format!("Check the limits: {error}"));
                        }
                    }
                    cx.notify();
                })),
        )
        .child(caption(
            if configured {
                "Pirate Face account key saved on this host."
            } else {
                "Some models ask you to accept their terms with a Pirate Face account. Paste your account key here to download those. It stays on this host and is sent only to Pirate Face."
            },
            cx,
        ))
        .child(
            control("pirate-open-settings", "Get a Key", false, cx)
                .on_click(|_, _, cx| cx.open_url("https://pirateface.co/settings")),
        )
        .child(
            row()
                .gap(px(space::SM))
                .flex_wrap()
                .child(div().flex_1().child(
                    crate::ember::field(&self.manage.pirate.key, cx).aria_label("Pirate Face account key"),
                ))
                .child(
                    control("save-pirate-key", "Save Key", false, cx)
                        .disabled(
                            self.busy
                                || self.manage.pirate.key.read(cx).value().trim().is_empty(),
                        )
                        .on_click(cx.listener(|v, _, w, cx| {
                            let key = v.manage.pirate.key.read(cx).value().trim().to_owned();
                            if !key.is_empty() {
                                v.manage
                                    .pirate
                                    .key
                                    .update(cx, |input, cx| input.set_value("", w, cx));
                                v.pirate(Operation::Key(key), cx);
                            }
                        })),
                )
                .when(configured, |r| {
                    r.child(self.pirate_button(
                        "clear-pirate-key",
                        "Remove Key",
                        Operation::Key(String::new()),
                        false,
                        cx,
                    ))
                }),
        )
    }

    fn pirate_preview(&self, preview: &Value, seeding: Option<bool>, cx: &Context<Self>) -> Div {
        let form = &self.manage.pirate;
        let repo = text(&preview["requested_repo"]);
        if let Some(error) = preview["error"].as_str() {
            let quant = preview["requested_quant"].as_str().map(str::to_owned);
            let files = Page::Files(repo.clone());
            return column()
                .gap(px(space::SM))
                .child(
                    crate::ember::notice_kind(
                        error.to_owned(),
                        crate::ember::NoticeKind::Warning,
                        cx,
                    )
                    .mx_0(),
                )
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        // The Hugging Face file view lists GGUF files.
                        .when(repo.to_ascii_lowercase().contains("gguf"), |r| {
                            r.child(
                                control("pf-from-hub", "Get It from Hugging Face", true, cx)
                                    .disabled(self.busy)
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.manage.discover_source =
                                            manage_extras::DiscoverSource::HuggingFace;
                                        v.start(Job::Work(A::Visit(files.clone())));
                                        cx.notify();
                                    })),
                            )
                        })
                        .child(self.pirate_button(
                            "pf-retry",
                            "Try Again",
                            Operation::Preview(repo, quant),
                            false,
                            cx,
                        )),
                );
        }
        let hardware = &self.panel["pirate"]["hardware"];
        let versions = entries(&preview["versions"]);
        let files = entries(&preview["files"]);
        let mut body = column().gap(px(space::SM));
        let mut picker = column().gap_1();
        // One pick is enough for most people; the rest are a click away.
        let (all, toggle_all) =
            self.disclosure(format!("pirate:versions:{repo}"), "Other versions", cx);
        let short = !all && form.version.is_some() && versions.len() > 3;
        for (i, version) in versions.iter().enumerate() {
            if short && form.version != Some(i) {
                continue;
            }
            let size = version["size"].as_u64();
            let fit = quant::generation_fit(size, hardware);
            let mut notes = Vec::new();
            if let Some(size) = size {
                notes.push(downloads::format_bytes(size));
                notes.push(quant::fit_label(fit).to_owned());
            } else {
                notes.push("Size unknown".to_owned());
            }
            match version["seeders"].as_u64() {
                Some(0) => notes.push("nobody sharing right now".to_owned()),
                Some(1) => notes.push("1 person sharing".to_owned()),
                Some(count) => notes.push(format!("{count} people sharing")),
                None => {}
            }
            if version["projector"].is_string() {
                notes.push("reads images".to_owned());
            }
            let chosen = form.version == Some(i);
            picker = picker.child(
                row()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(
                        ember::choice_button(
                            ("pirate-version", i),
                            text(&version["label"]),
                            chosen,
                            cx,
                        )
                        .disabled(self.busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.manage.pirate.version = Some(i);
                            cx.notify();
                        })),
                    )
                    .when(version["recommended"] == true, |r| {
                        r.child(ember::badge("Best for this computer", ember::Tone::Accent, cx))
                    })
                    .child(caption(notes.join(" · "), cx)),
            );
        }
        if !versions.is_empty() {
            body = body
                .child(picker)
                .when(versions.len() > 3 && form.version.is_some(), |body| {
                    body.child(row().child(toggle_all))
                });
        }
        let nobody = form
            .version
            .and_then(|index| versions.get(index))
            .is_some_and(|version| version["seeders"] == 0);
        if nobody && preview["listing"]["hf"] == true {
            body = body.child(caption(
                "If nobody shares it within a minute or two, Brazier gets the same files from Hugging Face.",
                cx,
            ));
        }
        let (torrent, chosen) = form.choice(preview);
        let installable = preview["engine"] != "files" && preview["engine"].is_string();
        let bytes = match form.version.and_then(|index| versions.get(index)) {
            Some(version) => version["size"].as_u64(),
            None => files
                .iter()
                .filter(|file| form.selected.contains(&text(&file["path"])))
                .map(|file| file["size"].as_u64())
                .sum(),
        };
        if versions.is_empty() {
            body = body.child(caption(
                format!(
                    "{} files · {}{}",
                    form.selected.len(),
                    downloads::format_bytes(bytes.unwrap_or_default()),
                    if installable {
                        ""
                    } else {
                        " · Brazier can’t run this format, so it will only keep the files."
                    }
                ),
                cx,
            ));
        }
        let key = format!("pirate:options:{repo}");
        let (open, toggle) = self.disclosure(key, "More options", cx);
        let mut options = column().gap(px(space::SM));
        if open {
            if installable {
                options = options.child(
                    crate::ember::toggle("pirate-install")
                        .label("Add to my models when finished")
                        .checked(form.install)
                        .disabled(self.busy)
                        .on_change(cx.listener(|v, on, _, cx| {
                            v.manage.pirate.install = *on;
                            cx.notify();
                        })),
                );
            }
            options = options.child(crate::ember::section_label("Choose files yourself", cx));
            for (i, file) in files.iter().enumerate() {
                let path = text(&file["path"]);
                options = options.child(
                    crate::ember::toggle(("pirate-file", i))
                        .label(format!(
                            "{path} · {}",
                            downloads::format_bytes(file["size"].as_u64().unwrap_or_default())
                        ))
                        .checked(form.version.is_none() && form.selected.contains(&path))
                        .disabled(self.busy)
                        .on_change(cx.listener(move |v, on, _, cx| {
                            // Picking files replaces the version choice.
                            v.manage.pirate.version = None;
                            if *on {
                                v.manage.pirate.selected.insert(path.clone());
                            } else {
                                v.manage.pirate.selected.remove(&path);
                            }
                            cx.notify();
                        })),
                );
            }
        }
        let mut request = json!({"repo":repo,"quant":torrent,"files":chosen,
            "engine": if installable && form.install { preview["engine"].clone() } else { json!("files") },
            "acknowledge":form.acknowledged});
        let disabled = seeding.is_none() || !form.acknowledged || chosen.is_empty();
        let download = control(
            "download-pirate",
            match bytes.filter(|bytes| *bytes > 0) {
                Some(bytes) => format!("Download {}", downloads::format_bytes(bytes)),
                None => "Download".to_owned(),
            },
            true,
            cx,
        )
        .disabled(disabled || self.busy);
        let add = request.clone();
        let download =
            download.on_click(cx.listener(move |v, _, _, cx| {
                v.pirate(Operation::Add(add.clone()), cx);
            }));
        if open && seeding == Some(true) {
            request["engine"] = json!("files");
            request["seed_local"] = json!(true);
            options = options.child(
                row().child(
                    self.pirate_button(
                        "seed-local-pirate",
                        "Share My Existing Copy",
                        Operation::Add(request),
                        disabled,
                        cx,
                    )
                    .tooltip("Share matching files already downloaded from Hugging Face, without downloading anything"),
                ),
            );
        }
        let model_url = format!("https://pirateface.co/{repo}");
        body.child(row().child(toggle))
            .when(open, |body| body.child(options))
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .child(
                        crate::ember::toggle("pirate-consent")
                            .label("I’ve read the license and agree to share pieces while downloading")
                            .checked(form.acknowledged)
                            .disabled(self.busy)
                            .on_change(cx.listener(|v, on, _, cx| {
                                v.manage.pirate.acknowledged = *on;
                                cx.notify();
                            })),
                    )
                    .child(
                        control("pirate-open-model", "Read License", false, cx)
                            .on_click(move |_, _, cx| cx.open_url(&model_url)),
                    ),
            )
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .child(download)
                    .when(seeding.is_none(), |r| {
                        r.child(caption("First choose whether to keep sharing, at the top of this page.", cx))
                    })
                    .when(seeding.is_some() && chosen.is_empty(), |r| {
                        r.child(caption("Choose a version.", cx))
                    }),
            )
    }
}

fn pirate_progress(done: u64, total: u64, cx: &App) -> Div {
    div()
        .h(px(5.))
        .w_full()
        .rounded_full()
        .bg(cx.theme().secondary)
        .child(
            div()
                .h_full()
                .w(relative((done as f32 / total.max(1) as f32).clamp(0.0, 1.0)))
                .rounded_full()
                .bg(cx.theme().primary),
        )
}

#[cfg(test)]
mod tests {
    use super::{index_line, json, limit_settings, torrent_state};

    #[test]
    fn list_status_says_how_current_it_is() {
        assert!(index_line(&json!({"count":0})).starts_with("Download the model list"));
        let mut list = json!({"count":138888,"build":"2026-12-07"});
        assert_eq!(index_line(&list), "138,888 models · List from Dec 7, 2026");
        list["latest_build"] = json!("2026-12-07");
        assert!(index_line(&list).ends_with("Up to date"));
        list["latest_build"] = json!("2026-12-21");
        list["updating"] = json!(true);
        assert!(index_line(&list).ends_with("Getting Dec 21, 2026"));
    }

    #[test]
    fn torrent_states_do_not_call_unfinished_models_available() {
        let mut torrent = json!({"engine":"llama.cpp","stats":{"state":"live"}});
        assert_eq!(torrent_state(&torrent), "Downloading");
        torrent["stalled"] = json!(true);
        assert_eq!(torrent_state(&torrent), "Waiting for someone to share it");
        torrent["http_fallback"] = json!(true);
        assert_eq!(torrent_state(&torrent), "Downloading from Hugging Face");
        let done = json!({"engine":"llama.cpp","installed":true,"stats":{"state":"live"}});
        assert_eq!(torrent_state(&done), "In your models · Sharing");
    }

    #[test]
    fn pirate_limits_patch_only_changed_fields() {
        let original =
            json!({"seeding_enabled":false,"download_kib":0,"upload_kib":1024,"seed_ratio":1.0});
        let patch = limit_settings(&original, ["0", "2048", "1.5"]).unwrap();
        assert_eq!(patch, json!({"upload_kib":2048,"seed_ratio":1.5}));
        assert!(limit_settings(&original, ["0", "2048", "NaN"]).is_err());
        let error = anyhow::anyhow!("400 Bad Request · Nobody is sharing this model right now.");
        assert_eq!(super::host_message(&error), "Nobody is sharing this model right now.");
    }
}
