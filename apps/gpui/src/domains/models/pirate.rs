use super::*;
use crate::workspace::{get, post, segment};
use anyhow::{Result, ensure};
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
    }
    let catalogue = checked(
        api.request(Method::GET, &format!("{ROOT}/catalogue"))
            .query(&[("q", query), ("limit", "100")]),
    );
    let torrents_path = format!("{ROOT}/torrents");
    let key_path = format!("{ROOT}/key");
    let (catalogue, client, key) =
        tokio::try_join!(catalogue, get(api, &torrents_path), get(api, &key_path))?;
    let mut data = json!({"catalogue":catalogue.json::<Value>().await?,"client":client,
        "key_configured":key["configured"]});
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
    acknowledged: bool,
    engine: &'static str,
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
            let ratio: f64 = raw.trim().parse()?;
            ensure!((0.0..=1000.0).contains(&ratio), "{label} must be 0–1000.");
            json!(ratio)
        } else {
            let rate: u32 = raw.trim().parse()?;
            ensure!(rate <= 4_000_000, "{label} must be 0–4000000.");
            json!(rate)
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
        Self {
            query,
            key,
            limits,
            selected: Default::default(),
            acknowledged: false,
            engine: "files",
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
    pub(super) fn pirate(&mut self, op: Operation, cx: &mut Context<Self>) {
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
        let mut torrents = section_card(cx).child(heading("Torrent activity"));
        if entries(&data["client"]["torrents"]).is_empty() {
            torrents = torrents.child(caption("No torrents on this host.", cx));
        }
        for (i, torrent) in entries(&data["client"]["torrents"]).iter().enumerate() {
            let hash = text(&torrent["hash"]);
            let stats = &torrent["stats"];
            let transferred = stats["progress_bytes"].as_u64().unwrap_or_default() as f64 / 1e6;
            let total = stats["total_bytes"].as_u64().unwrap_or_default() as f64 / 1e6;
            let fallback = torrent["http_fallback"] == true;
            let paused = stats.is_null() || stats["state"] == "paused";
            let downloaded = stats["progress_bytes"].as_u64().unwrap_or_default();
            let total_bytes = stats["total_bytes"].as_u64().unwrap_or_default();
            let progress = if total_bytes > 0 {
                (downloaded as f32 / total_bytes as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let uploaded = stats["uploaded_bytes"].as_u64().unwrap_or_default() as f64 / 1e6;
            let ratio = stats["ratio"].as_f64().unwrap_or_default();
            let download_rate = stats["download_rate"].as_u64().unwrap_or_default() as f64 / 1e6;
            let upload_rate = stats["upload_rate"].as_u64().unwrap_or_default() as f64 / 1e6;
            let peers = stats["peers"].as_u64().unwrap_or_default();
            let seeds = stats["seeds"].as_u64().unwrap_or_default();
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
                ("remove", "Remove Torrent", false),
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
            torrents = torrents.child(
                column()
                    .gap(px(space::XS))
                    .pt(px(space::SM))
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(text(&torrent["repo"]))
                    .child(caption(
                        format!(
                            "{} · {transferred:.1} / {total:.1} MB{}",
                            if fallback {
                                "HTTP fallback".to_owned()
                            } else {
                                let state = text(&stats["state"]);
                                if state.is_empty() { "queued".into() } else { state }
                            },
                            if torrent["installed"] == true {
                                " · Installed"
                            } else {
                                ""
                            }
                        ),
                        cx,
                    ))
                    .when(!stats.is_null() && !fallback, |d| {
                        d.child(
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
                        )
                        .child(caption(
                            format!(
                                "↑ {uploaded:.1} MB · ratio {ratio:.2} · ↓ {download_rate:.2} MB/s · ↑ {upload_rate:.2} MB/s · {peers} peers · {seeds} seeds",
                            ),
                            cx,
                        ))
                    })
                    .when_some(torrent["output_dir"].as_str().or_else(|| torrent["path"].as_str()), |d, path| {
                        d.child(caption(format!("Output · {path}"), cx))
                    })
                    .when_some(torrent["error"].as_str(), |d, error| {
                        d.child(crate::ember::notice_kind(error.to_owned(), crate::ember::NoticeKind::Error, cx))
                    })
                    .child(actions),
            );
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
                                        meta.push(format!("{:.1} GB", bytes as f64 / 1e9));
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
                            v.pirate(Operation::Settings(settings), cx)
                        }
                        Ok(_) => {}
                        Err(error) => v.notice = format!("Invalid torrent limits: {error}"),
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
                        .on_click(cx.listener(|v, _, _w, cx| {
                            let key = v.manage.pirate.key.read(cx).value().trim().to_owned();
                            if !key.is_empty() {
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
        let mut card = section_card(cx).child(
            row()
                .gap_2()
                .flex_wrap()
                .child(heading(repo.clone()))
                .when(preview["listing"]["gated"] == true, |r| {
                    r.child(crate::ember::badge("Gated", crate::ember::Tone::Warning, cx))
                }),
        ).child(caption(
            format!(
                "Revision {} · choose all shards for split GGUFs or all snapshot files for MLX.",
                text(&preview["listing"]["revision"])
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
                        "{} selected · {:.1} MB",
                        form.selected.len(),
                        selected_bytes as f64 / 1e6
                    ),
                    cx,
                )),
        );
        for (i, file) in entries(&preview["files"]).iter().enumerate() {
            let path = text(&file["path"]);
            card = card.child(
                crate::ember::toggle(("pirate-file", i))
                    .label(format!(
                        "{path} · {:.1} MB",
                        file["size"].as_u64().unwrap_or_default() as f64 / 1e6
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
