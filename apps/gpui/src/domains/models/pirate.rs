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
            preview = checked(request).await?.json().await?;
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

pub(crate) struct Form {
    pub query: Entity<InputState>,
    key: Entity<InputState>,
    limits: [Entity<InputState>; 3],
    selected: std::collections::BTreeSet<String>,
    file_edits: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    acknowledged: bool,
    engine: &'static str,
    pub(crate) limit_error: Option<String>,
}

const LIMITS: [(&str, &str); 3] = [
    ("download_kib", "Download limit (KiB/s)"),
    ("upload_kib", "Upload limit (KiB/s)"),
    ("seed_ratio", "Stop seeding at ratio"),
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
        let query = cx.new(|cx| InputState::new(w, cx).placeholder("Search or enter owner/model…"));
        let key = cx.new(|cx| InputState::new(w, cx).placeholder("pfct_…").masked(true));
        let limits =
            LIMITS.map(|(_, label)| cx.new(|cx| InputState::new(w, cx).placeholder(label)));
        cx.subscribe(&query, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        cx.subscribe(&key, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        Self {
            query,
            key,
            limits,
            selected: Default::default(),
            file_edits: Default::default(),
            acknowledged: false,
            engine: "files",
            limit_error: None,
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
        let settings = &data["client"]["settings"];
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

    fn reset_preview(&mut self, preview: &Value) {
        self.acknowledged = false;
        self.selected.clear();
        let files = entries(&preview["files"]);
        if files
            .iter()
            .any(|file| text(&file["path"]).to_lowercase().ends_with(".gguf"))
        {
            self.engine = "llama.cpp";
        } else {
            self.engine = "files";
            self.selected
                .extend(files.iter().map(|file| text(&file["path"])));
        }
    }
}

impl Desktop {
    pub(crate) fn pirate(&mut self, op: Operation, cx: &mut Context<Self>) {
        let query = self.manage.pirate.query.read(cx).value().trim().to_owned();
        self.start(Job::Work(A::ModelManage(requests::Edit::Pirate(op, query))));
        cx.notify();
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
            .disabled(disabled || self.busy)
            .on_click(cx.listener(move |v, _, _, cx| v.pirate(op.clone(), cx)))
    }

    pub(super) fn pirateface_panel(&self, cx: &Context<Self>) -> Div {
        let data = &self.panel["pirate"];
        let catalogue = &data["catalogue"];
        let settings = &data["client"]["settings"];
        let consent = settings["seeding_enabled"].as_bool();
        let mut panel = column().gap(px(space::MD))
            .child(section_card(cx).child(heading("Pirate Face · Peer-to-peer"))
                .child(caption("Peers can see this host’s public IP address. Downloads also upload pieces while in progress.", cx))
                .child(form(&self.manage.pirate.query, "Search Catalogue", |_, q, _|
                    A::ModelManage(requests::Edit::Pirate(Operation::Refresh, q)), cx))
                .child(row().gap(px(space::SM)).flex_wrap()
                    .child(self.pirate_button("pf-refresh", "Refresh", Operation::Refresh, false, cx))
                    .child(self.pirate_button(
                        "pf-update",
                        if catalogue["updating"] == true {
                            "Updating index…"
                        } else if catalogue["count"].as_u64().unwrap_or_default() > 0 {
                            "Update model list"
                        } else {
                            "Download model list"
                        },
                        Operation::Update,
                        consent.is_none() || catalogue["updating"] == true,
                        cx,
                    ))
                    .when(self.manage.pirate.query.read(cx).value().trim().split('/').count() == 2, |row| row.child(self.pirate_button(
                        "pf-lookup", "Look Up Repository", Operation::Preview(self.manage.pirate.query.read(cx).value().trim().to_owned(), None), false, cx))))
                .child(caption(format!("{} models · {} matches{}",
                    catalogue["count"].as_u64().unwrap_or_default(), catalogue["matches"].as_u64().unwrap_or_default(),
                    if catalogue["updating"] == true { " · Updating index…" } else { "" }), cx))
                .when(catalogue["updating"] == true, |d| {
                    d.child(row().gap_2().items_center()
                        .child(crate::ember::spinner(cx))
                        .child(caption("Updating the model list…", cx)))
                })
                .when_some(catalogue["error"].as_str(), |d, error| d.child(crate::ember::notice_kind(error.to_owned(), crate::ember::NoticeKind::Error, cx))));
        if consent.is_none() {
            let mut consent_card = card(cx, radius::CARD)
                .p(px(space::MD))
                .flex()
                .flex_col()
                .gap_2()
                .bg(cx.theme().warning.opacity(0.08))
                .border_color(cx.theme().warning.opacity(0.42))
                .child(
                    row()
                        .gap_2()
                        .child(
                            Icon::new(Glyph::TriangleAlert)
                                .small()
                                .text_color(cx.theme().warning),
                        )
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Seed completed Pirate Face downloads?"),
                        ),
                )
                .child(hint(
                    "Seeding shares completed downloads back to peers using your upload limit. You can change this later. Downloads upload pieces while in progress even if seeding is off.",
                    cx,
                ));
            let enable = json!({"seeding_enabled": true});
            let disable = json!({"seeding_enabled": false});
            consent_card = consent_card.child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        control("pf-consent-seed", "Yes, seed completed downloads", true, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.pirate(Operation::Settings(enable.clone()), cx);
                            })),
                    )
                    .child(
                        control("pf-consent-no-seed", "No, do not seed", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.pirate(Operation::Settings(disable.clone()), cx);
                            })),
                    ),
            );
            panel = panel.child(consent_card);
        }
        if settings.is_object() {
            panel = panel.child(self.pirate_settings(settings, data["key_configured"] == true, cx));
        }
        if data["preview"].is_object() {
            panel = panel.child(self.pirate_preview(&data["preview"], consent, cx));
        }
        let pirate_form = &self.manage.pirate;
        let mut torrents = section_card(cx).child(heading("Torrent activity"));
        if entries(&data["client"]["torrents"]).is_empty() {
            torrents = torrents.child(caption("No torrents on this host.", cx));
        }
        for (i, torrent) in entries(&data["client"]["torrents"]).iter().enumerate() {
            let hash = text(&torrent["hash"]);
            let repo = text(&torrent["repo"]);
            let revision = text(&torrent["revision"]);
            let stats = &torrent["stats"];
            let fallback = torrent["http_fallback"] == true;
            let paused = stats.is_null() || stats["state"] == "paused";
            let downloaded = stats["progress_bytes"].as_u64().unwrap_or_default();
            let total_bytes = stats["total_bytes"].as_u64().unwrap_or_default();
            let progress = if total_bytes > 0 {
                (downloaded as f32 / total_bytes as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let uploaded = stats["uploaded_bytes"].as_u64().unwrap_or_default();
            let ratio = stats["ratio"]
                .as_f64()
                .or_else(|| {
                    (total_bytes > 0).then_some(uploaded as f64 / total_bytes as f64)
                })
                .unwrap_or_default();
            let live = &stats["live"];
            let peer_stats = &live["snapshot"]["peer_stats"];
            let live_peers = peer_stats["live"].as_u64().unwrap_or_default();
            let live_seeds = peer_stats["live_seeders"].as_u64().unwrap_or_default();
            let seen = peer_stats["seen"].as_u64().unwrap_or_default();
            let download_mbps = live["download_speed"]["mbps"].as_f64().unwrap_or_default();
            let upload_mbps = live["upload_speed"]["mbps"].as_f64().unwrap_or_default();
            let download_rate = (download_mbps * 1024.0 * 1024.0) as u64;
            let upload_rate = (upload_mbps * 1024.0 * 1024.0) as u64;
            let mut actions = row().gap(px(space::SM)).flex_wrap();
            for (op, label, disabled) in [
                (
                    if !fallback && paused {
                        "resume"
                    } else {
                        "pause"
                    },
                    if !fallback && paused {
                        "Resume"
                    } else {
                        "Pause"
                    },
                    !fallback && paused && consent.is_none(),
                ),
                ("recheck", "Recheck", fallback || consent.is_none()),
                ("fallback", "HTTP Fallback", fallback || consent.is_none()),
            ] {
                if op == "fallback" && torrent["engine"] == "index" {
                    continue;
                }
                actions = actions.child(self.pirate_button(
                    (op, i),
                    label,
                    Operation::Torrent(hash.clone(), op),
                    disabled,
                    cx,
                ));
            }
            let remove_hash = hash.clone();
            actions = actions.child(
                control(("remove-torrent", i), "Remove Torrent", false, cx)
                    .danger()
                    .disabled(self.busy)
                    .on_click(cx.listener(move |v, _, window, cx| {
                        v.confirm_remove_torrent(remove_hash.clone(), window, cx);
                    })),
            );
            let output_folder = torrent["details"]["output_folder"]
                .as_str()
                .or_else(|| torrent["output_dir"].as_str())
                .or_else(|| torrent["path"].as_str())
                .filter(|path| !path.is_empty());
            let copy_key = format!("copy-pirate-{i}");
            let copied = self.copy_feedback_is_copied(&copy_key);
            let details_files = entries(&torrent["details"]["files"])
                .iter()
                .filter(|file| file["attributes"]["padding"] != true)
                .cloned()
                .collect::<Vec<_>>();
            let server_selected: std::collections::BTreeSet<String> = entries(&torrent["selected"])
                .iter()
                .map(text)
                .collect();
            let selected = pirate_form
                .file_edits
                .get(&hash)
                .cloned()
                .unwrap_or_else(|| server_selected.clone());
            let edited = pirate_form.file_edits.contains_key(&hash);
            let mut detail_col = column()
                .gap(px(space::XS))
                .pt(px(space::SM))
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .items_center()
                        .child(
                            crate::ember::ellipsis(
                                ("pirate-repo", i),
                                repo.clone(),
                                cx,
                            )
                            .font_weight(FontWeight::MEDIUM),
                        )
                        .child(caption(
                            format!(
                                "{} · {} · {}",
                                if revision.is_empty() {
                                    "main".to_owned()
                                } else {
                                    format!("rev {}", revision.chars().take(12).collect::<String>())
                                },
                                if fallback {
                                    "HTTP fallback".to_owned()
                                } else {
                                    let state = text(&stats["state"]);
                                    if state.is_empty() {
                                        "queued".into()
                                    } else {
                                        state
                                    }
                                },
                                if torrent["installed"] == true {
                                    "Installed"
                                } else {
                                    "In library"
                                }
                            ),
                            cx,
                        ))
                        .child(
                            row()
                                .gap_1()
                                .child(
                                    crate::ember::middle_ellipsis(
                                        ("pirate-hash", i),
                                        hash.clone(),
                                        cx,
                                    )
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
                        ),
                )
                .child(caption(
                    format!(
                        "{} / {}{}",
                        downloads::format_bytes(downloaded),
                        downloads::format_bytes(total_bytes),
                        if torrent["engine"].as_str().is_some_and(|engine| !engine.is_empty()) {
                            format!(" · engine {}", text(&torrent["engine"]))
                        } else {
                            String::new()
                        }
                    ),
                    cx,
                ));
            if !stats.is_null() && !fallback {
                detail_col = detail_col.child(
                    div()
                        .h(px(5.))
                        .w_full()
                        .rounded_full()
                        .bg(cx.theme().secondary)
                        .child(
                            div()
                                .h_full()
                                .w(relative(progress))
                                .rounded_full()
                                .bg(cx.theme().primary),
                        ),
                );
                let peer_line = if live.is_object() {
                    format!(
                        "↓ {}/s · ↑ {}/s · {live_peers} peers ({live_seeds} seeds) · {seen} seen",
                        downloads::format_bytes(download_rate),
                        downloads::format_bytes(upload_rate),
                    )
                } else {
                    format!(
                        "↓ {}/s · ↑ {}/s · {live_peers} peers ({live_seeds} seeds)",
                        downloads::format_bytes(download_rate),
                        downloads::format_bytes(upload_rate),
                    )
                };
                detail_col = detail_col
                    .child(caption(
                        format!(
                            "↑ {} · ratio {ratio:.2}",
                            downloads::format_bytes(uploaded)
                        ),
                        cx,
                    ))
                    .child(caption(peer_line, cx));
            }
            if let Some(path) = output_folder {
                detail_col = detail_col.child(
                    row()
                        .gap_2()
                        .child(caption("Output folder", cx))
                        .child(
                            crate::ember::middle_ellipsis(
                                ("pirate-output", i),
                                path.to_owned(),
                                cx,
                            )
                            .text_size(px(11.5))
                            .text_color(cx.theme().muted_foreground),
                        ),
                );
            }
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
                        crate::ember::toggle(("pirate-torrent-file", i * 128 + fi))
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
                    crate::ember::section_label("Files in torrent", cx),
                ).child(files_col);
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
            detail_col = detail_col.child(actions);
            torrents = torrents.child(detail_col);
        }
        panel = panel.child(torrents);
        for (i, listing) in entries(&catalogue["models"]).iter().enumerate() {
            let repo = text(&listing["repo"]);
            panel = panel.child(
                section_card(cx).child(
                    row()
                        .gap(px(space::SM))
                        .flex_wrap()
                        .child(
                            column()
                                .flex_1()
                                .min_w_0()
                                .child(div().font_weight(FontWeight::MEDIUM).child(repo.clone()))
                                .when(!text(&listing["fit_note"]).is_empty(), |d| {
                                    d.child(caption(text(&listing["fit_note"]), cx))
                                })
                                .child(caption({
                                    let mut meta = Vec::new();
                                    if let Some(quant) = listing["recommended_quant"]
                                        .as_str()
                                        .or_else(|| listing["quant"].as_str())
                                        .filter(|q| !q.is_empty())
                                    {
                                        meta.push(format!("Recommended: {quant}"));
                                    }
                                    if let Some(bytes) = listing["estimated_bytes"]
                                        .as_u64()
                                        .or_else(|| listing["size_bytes"].as_u64())
                                    {
                                        meta.push(downloads::format_bytes(bytes));
                                    }
                                    if let Some(url) = listing["url"].as_str().filter(|u| !u.is_empty()) {
                                        meta.push(url.to_owned());
                                    }
                                    meta.join(" · ")
                                }, cx)),
                        )
                        .child(self.pirate_button(
                            ("pf-choose-files", i),
                            "Choose Files",
                            Operation::Preview(repo, None),
                            false,
                            cx,
                        )),
                ),
            );
        }
        panel
    }

    fn pirate_settings(&self, settings: &Value, configured: bool, cx: &Context<Self>) -> Div {
        let mut card = section_card(cx)
            .child(heading("Sharing and speed limits"))
            .child(caption(
                "Choose whether to keep sharing completed torrents. 0 means unlimited.",
                cx,
            ));
        let seeding = settings["seeding_enabled"] == true;
        card = card
            .child(
                crate::ember::toggle("pf-seeding")
                    .label("Seed completed downloads")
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
                "When off, completed downloads stop uploading. In-progress torrents may still exchange pieces.",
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
                                Some(format!("Invalid torrent limits: {error}"));
                        }
                    }
                    cx.notify();
                })),
        )
        .child(caption(
            if configured {
                "Community key saved on host"
            } else {
                "Optional community key for gated models. Get a key from the Pirate Face community site and paste it here; it is stored only on this host."
            },
            cx,
        ))
        .child(
            control("pirate-open-settings", "Open Pirate Face settings", false, cx)
                .on_click(|_, _, cx| cx.open_url("https://pirateface.co/settings")),
        )
        .child(
            row()
                .gap(px(space::SM))
                .flex_wrap()
                .child(div().flex_1().child(
                    crate::ember::field(&self.manage.pirate.key, cx).aria_label("Pirate Face community key"),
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
        let seeders = preview["listing"]["seeders"]
            .as_u64()
            .map(|count| format!("{count} seeders"))
            .unwrap_or_else(|| "seeders unknown".to_owned());
        let model_url = format!("https://pirateface.co/{repo}");
        let mut card = section_card(cx).child(
            row()
                .gap_2()
                .flex_wrap()
                .items_center()
                .child(heading(repo.clone()))
                .when(preview["listing"]["gated"] == true, |r| {
                    r.child(crate::ember::badge("Gated", crate::ember::Tone::Warning, cx))
                })
                .child(
                    control("pirate-open-model", "Model & license", false, cx).on_click(
                        move |_, _, cx| cx.open_url(&model_url),
                    ),
                ),
        ).child(caption(
            format!(
                "Revision {} · {seeders} · choose all shards for split GGUFs or all snapshot files for MLX.",
                {
                    let revision = text(&preview["listing"]["revision"]);
                    revision.chars().take(12).collect::<String>()
                }
            ),
            cx,
        ))
        .when_some(
            preview["listing"]["license"].as_str().or_else(|| preview["license"].as_str()).filter(|l| !l.is_empty()),
            |d, license| d.child(caption(format!("License: {license}"), cx)),
        )
        .when_some(
            preview["listing"]["url"].as_str().or_else(|| preview["url"].as_str()).filter(|u| !u.is_empty()),
            |d, url| d.child(caption(format!("Model page: {url}"), cx)),
        )
        .when_some(
            preview["fit_note"].as_str().or_else(|| preview["listing"]["fit_note"].as_str()).filter(|f| !f.is_empty()),
            |d, fit| d.child(hint(format!("Fit: {fit}"), cx)),
        );
        let mut variants = row().gap(px(space::SM)).flex_wrap();
        for (i, quant) in entries(&preview["listing"]["quants"]).iter().enumerate() {
            let name = text(&quant["quant"]);
            variants = variants.child(self.pirate_button(
                ("pirate-quant", i),
                name.clone(),
                Operation::Preview(repo.clone(), Some(name)),
                false,
                cx,
            ));
        }
        card = card.child(variants);
        let all_paths: Vec<String> = entries(&preview["files"])
            .iter()
            .map(|file| text(&file["path"]))
            .collect();
        let all_selected = !all_paths.is_empty()
            && all_paths.iter().all(|path| form.selected.contains(path));
        let selected_bytes: u64 = entries(&preview["files"])
            .iter()
            .filter(|file| form.selected.contains(&text(&file["path"])))
            .filter_map(|file| file["size"].as_u64())
            .sum();
        let fit_label = if form.selected.is_empty() {
            "Select files to estimate fit".to_owned()
        } else {
            let hardware = &self.panel["pirate"]["hardware"];
            if hardware.is_null() {
                quant::fit_label(quant::QuantFit::Unknown).to_owned()
            } else {
                quant::fit_label(quant::generation_fit(Some(selected_bytes), hardware)).to_owned()
            }
        };
        card = card.child(
            row()
                .gap_2()
                .flex_wrap()
                .child(
                    control("pirate-select-all", "Select all", false, cx)
                        .disabled(self.busy || all_selected)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            for path in &all_paths {
                                v.manage.pirate.selected.insert(path.clone());
                            }
                            cx.notify();
                        })),
                )
                .child(
                    control("pirate-clear-selection", "Clear selection", false, cx)
                        .disabled(self.busy || form.selected.is_empty())
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.manage.pirate.selected.clear();
                            cx.notify();
                        })),
                )
                .child(caption(
                    format!(
                        "{} selected · {} · {fit_label}",
                        form.selected.len(),
                        downloads::format_bytes(selected_bytes)
                    ),
                    cx,
                )),
        );
        for (i, file) in entries(&preview["files"]).iter().enumerate() {
            let path = text(&file["path"]);
            card = card.child(
                crate::ember::toggle(("pirate-file", i))
                    .label(format!(
                        "{path} · {}",
                        downloads::format_bytes(file["size"].as_u64().unwrap_or_default())
                    ))
                    .checked(form.selected.contains(&path))
                    .disabled(self.busy)
                    .on_change(cx.listener(move |v, on, _, cx| {
                        if *on {
                            v.manage.pirate.selected.insert(path.clone());
                        } else {
                            v.manage.pirate.selected.remove(&path);
                        }
                        cx.notify();
                    })),
            );
        }
        let mut engines = row().gap(px(space::SM)).flex_wrap();
        for (i, (engine, label)) in [
            ("files", "Keep Files"),
            ("llama.cpp", "Install GGUF"),
            ("mlx-lm", "Install MLX Text"),
            ("mlx-vlm", "Install MLX Vision"),
        ]
        .into_iter()
        .enumerate()
        {
            engines = engines.child(
                ember::choice_button(("pirate-engine", i), label, form.engine == engine, cx)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.manage.pirate.engine = engine;
                        cx.notify();
                    })),
            );
        }
        let disabled = seeding.is_none() || !form.acknowledged || form.selected.is_empty();
        let mut selected = json!({"repo":repo,"quant":preview["requested_quant"],"files":form.selected,
            "engine":form.engine,"acknowledge":form.acknowledged});
        let download = self.pirate_button(
            "download-pirate",
            "Download Selected",
            Operation::Add(selected.clone()),
            disabled,
            cx,
        );
        selected["engine"] = json!("files");
        selected["seed_local"] = json!(true);
        card.child(engines)
            .child(
                crate::ember::toggle("pirate-consent")
                    .label(
                        "I reviewed the model license and agree to share these files with peers.",
                    )
                    .checked(form.acknowledged)
                    .disabled(self.busy)
                    .on_change(cx.listener(|v, on, _, cx| {
                        v.manage.pirate.acknowledged = *on;
                        cx.notify();
                    })),
            )
            .child(
                row()
                    .gap(px(space::SM))
                    .flex_wrap()
                    .child(download)
                    .child(self.pirate_button(
                        "seed-local-pirate",
                        "Seed Existing HF Files",
                        Operation::Add(selected),
                        disabled || seeding != Some(true),
                        cx,
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{json, limit_settings};

    #[test]
    fn pirate_limits_patch_only_changed_fields() {
        let original =
            json!({"seeding_enabled":false,"download_kib":0,"upload_kib":1024,"seed_ratio":1.0});
        let patch = limit_settings(&original, ["0", "2048", "1.5"]).unwrap();
        assert_eq!(patch, json!({"upload_kib":2048,"seed_ratio":1.5}));
        assert!(limit_settings(&original, ["0", "2048", "NaN"]).is_err());
    }
}
