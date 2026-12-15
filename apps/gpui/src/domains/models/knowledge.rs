use super::*;
use crate::ember::space;
use serde_json::json;

fn archive_matches(archive: &Value, query: &str, all_languages: bool) -> bool {
    if query.is_empty() {
        return all_languages
            || !archive["installed"].is_null()
            || archive["language"].is_null()
            || archive["language"] == "en";
    }
    [
        "id",
        "title",
        "name",
        "description",
        "summary",
        "category",
        "family_label",
        "language",
        "language_name",
    ]
    .iter()
    .any(|key| text(&archive[key]).to_lowercase().contains(query))
}

impl Desktop {
    pub(super) fn archives_panel(
        &self,
        mut body: Stateful<Div>,
        source: &'static str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let data = &self.panel;
        body = body.child(
            row()
                .gap(px(space::SM))
                .flex_wrap()
                .child(task(
                    "back-knowledge",
                    "Knowledge",
                    A::Visit(Page::Knowledge),
                    cx,
                ))
                .child(
                    task(
                        "refresh-archive",
                        "Refresh Catalogue",
                        A::ModelManage(requests::Edit::RefreshArchives(source)),
                        cx,
                    )
                    .disabled(self.busy),
                )
                .child(task(
                    "archive-downloads",
                    "Downloads",
                    A::Visit(Page::Downloads),
                    cx,
                )),
        );
        let key = match source {
            "wikipedia" => "archives",
            "kiwix" => "sources",
            _ => "packs",
        };
        if source == "packs" {
            if data["enabled"] == false {
                return body.child(
                    section_card(cx).child(heading("Knowledge packs are disabled on this host")),
                );
            }
            body = body.child(self.pack_registry_card(cx));
        }
        let mut catalogue = section_card(cx)
            .child(heading(match source {
                "wikipedia" => "Wikipedia archives",
                "kiwix" => "Kiwix archives",
                _ => "Knowledge packs",
            }))
            .child(crate::ember::field(&self.manage.archive_filter, cx).aria_label("Filter archive catalogue"));
        if source != "packs" {
            catalogue = catalogue.child(
                ember::choice_button(
                    "archive-languages",
                    "Include other languages",
                    self.manage.archive_languages,
                    cx,
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    v.manage.archive_languages = !v.manage.archive_languages;
                    cx.notify();
                })),
            );
        }
        if let Some(error) = data["catalog_error"]
            .as_str()
            .or_else(|| data["registry_error"].as_str())
        {
            catalogue = catalogue.child(notice(error, cx));
        }
        let filter = self
            .manage
            .archive_filter
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let imports = if source == "packs" {
            entries(&data["imports"])
        } else {
            &[]
        };
        let mut archives: Vec<_> = entries(&data[key])
            .iter()
            .chain(imports)
            .filter(|a| {
                archive_matches(
                    a,
                    &filter,
                    source == "packs" || self.manage.archive_languages,
                )
            })
            .collect();
        archives.sort_by_key(|a| {
            (
                !a["installed"].is_object(),
                text(&a["category"]),
                text(&a["title"]),
            )
        });
        if data[key].is_null() && data["catalog_error"].is_null() && data["registry_error"].is_null() {
            catalogue = catalogue.child(
                row()
                    .gap_2()
                    .items_center()
                    .child(ember::spinner(cx))
                    .child(caption("Loading catalogue…", cx)),
            );
        } else if archives.is_empty() {
            catalogue = catalogue.child(ember::empty_state(
                Glyph::Library,
                "No matching archives",
                "Try a different filter or refresh the catalogue from the host.",
                cx,
            ));
        }
        for (i, archive) in archives.into_iter().enumerate() {
            let id = text(&archive["id"]);
            let size = archive["download_bytes"]
                .as_u64()
                .or_else(|| archive["size_bytes"].as_u64())
                .unwrap_or_default();
            let title = archive["title"]
                .as_str()
                .or_else(|| archive["name"].as_str())
                .unwrap_or(&id);
            let mut detail_parts: Vec<String> = Vec::new();
            for value in [
                archive["category"].as_str(),
                archive["language_name"]
                    .as_str()
                    .or_else(|| archive["language"].as_str()),
                archive["partition"].as_str(),
                archive["attribution"].as_str(),
                archive["license"].as_str(),
            ]
            .into_iter()
            .flatten()
            {
                if !value.is_empty() {
                    detail_parts.push(value.to_owned());
                }
            }
            if let Some(articles) = archive["article_count"].as_u64() {
                detail_parts.push(format!("{articles} articles"));
            }
            if let Some(version) = archive["version"].as_str().filter(|v| !v.is_empty()) {
                detail_parts.push(format!("v{version}"));
            }
            if let Some(updated) = archive["updated_at"].as_str().filter(|v| !v.is_empty()) {
                detail_parts.push(format!("updated {updated}"));
            }
            let detail = detail_parts.join(" · ");
            let summary = archive["summary"]
                .as_str()
                .or_else(|| archive["description"].as_str());
            let job = self.downloads.iter().find(|job| {
                job["repo_id"] == id
                    && matches!(job["kind"].as_str(), Some("knowledge" | "wikipedia"))
                    && matches!(
                        job["status"].as_str(),
                        Some(
                            "pending" | "queued" | "running" | "downloading" | "paused"
                                | "failed" | "completed" | "cancelled" | "canceled",
                        )
                    )
            });
            let installed = !archive["installed"].is_null();
            let status = job.map(|j| text(&j["status"])).unwrap_or_default();
            let active = matches!(
                status.as_str(),
                "pending" | "queued" | "running" | "downloading" | "paused"
            );
            let paused = status == "paused";
            let confirm = self
                .manage
                .archive_remove
                .as_ref()
                .is_some_and(|(s, entry)| *s == source && entry == &id);
            let update_available = installed && archive["update_available"] == true;
            let action = if installed && confirm {
                task(
                    ("archive-confirm-remove", i),
                    "Confirm removal",
                    A::ModelManage(requests::Edit::RemoveArchive(source, id.clone())),
                    cx,
                )
                .danger()
            } else if installed && !update_available {
                let id = id.clone();
                control(("archive-remove", i), "Remove…", false, cx).on_click(cx.listener(
                    move |v, _, _, cx| {
                        v.manage.archive_remove = Some((source, id.clone()));
                        cx.notify();
                    },
                ))
            } else {
                task(
                    ("archive-install", i),
                    if update_available {
                        "Install update".to_owned()
                    } else {
                        format!("Install · {:.1} MB", size as f64 / 1e6)
                    },
                    A::InstallArchive(source, id.clone()),
                    cx,
                )
            }
            .disabled(self.busy || active);
            let progress = job.and_then(|job| {
                let total = job["bytes_total"]
                    .as_u64()
                    .or_else(|| archive["download_bytes"].as_u64())
                    .unwrap_or_default();
                let done = job["bytes_downloaded"].as_u64().unwrap_or_default();
                total.checked_div(total).filter(|_| total > 0).map(|_| {
                    (done as f32 / total as f32).clamp(0.0, 1.0)
                })
            });
            let mut job_controls = row().gap_1().flex_wrap();
            if let Some(job) = job {
                let job_id = text(&job["id"]);
                if active {
                    if !paused {
                        job_controls = job_controls.child(
                            task(
                                ("archive-pause", i),
                                "Pause",
                                A::Transfer(job_id.clone(), "pause".into()),
                                cx,
                            )
                            .disabled(self.busy),
                        );
                    } else {
                        job_controls = job_controls.child(
                            task(
                                ("archive-resume", i),
                                "Resume",
                                A::Transfer(job_id.clone(), "resume".into()),
                                cx,
                            )
                            .disabled(self.busy),
                        );
                    }
                    job_controls = job_controls.child(
                        task(
                            ("archive-cancel", i),
                            "Cancel",
                            A::Transfer(job_id.clone(), "cancel".into()),
                            cx,
                        )
                        .disabled(self.busy),
                    );
                } else if matches!(status.as_str(), "failed" | "cancelled" | "canceled") {
                    job_controls = job_controls.child(
                        task(
                            ("archive-dismiss", i),
                            "Dismiss",
                            A::Transfer(job_id.clone(), "dismiss".into()),
                            cx,
                        )
                        .disabled(self.busy),
                    );
                }
            }
            catalogue = catalogue.child(
                column()
                    .gap(px(space::XS))
                    .pt(px(space::MD))
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        row()
                            .gap(px(space::SM))
                            .flex_wrap()
                            .child(
                                div()
                                    .flex_1()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title.to_owned()),
                            )
                            .when(installed, |r| {
                                r.child(ember::badge(
                                    "Installed",
                                    ember::Tone::Success,
                                    cx,
                                ))
                            })
                            .when(update_available, |r| {
                                r.child(ember::badge(
                                    "Update available",
                                    ember::Tone::Warning,
                                    cx,
                                ))
                            })
                            .child(action)
                            .when(confirm, |r| {
                                r.child(control(("archive-keep", i), "Keep", false, cx).on_click(
                                    cx.listener(|v, _, _, cx| {
                                        v.manage.archive_remove = None;
                                        cx.notify();
                                    }),
                                ))
                            }),
                    )
                    .when(!detail.is_empty(), |r| r.child(caption(detail, cx)))
                    .when_some(summary, |r, summary| {
                        r.child(caption(summary.to_owned(), cx))
                    })
                    .when_some(progress, |r, frac| {
                        r.child(
                            div()
                                .h(px(4.))
                                .w_full()
                                .rounded_full()
                                .bg(cx.theme().secondary)
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(frac))
                                        .rounded_full()
                                        .bg(cx.theme().primary),
                                ),
                        )
                    })
                    .when_some(job, |r, job| {
                        let status = text(&job["status"]);
                        let done = job["bytes_downloaded"].as_u64().unwrap_or_default();
                        let total = job["bytes_total"].as_u64().unwrap_or(size);
                        let error = text(&job["error"]);
                        r.child(caption(
                            if total > 0 {
                                format!(
                                    "{} · {:.1} / {:.1} MB{}",
                                    if status.is_empty() { "queued" } else { &status },
                                    done as f64 / 1e6,
                                    total as f64 / 1e6,
                                    if error.is_empty() {
                                        String::new()
                                    } else {
                                        format!(" · {error}")
                                    }
                                )
                            } else if done > 0 {
                                format!("{status} · {:.1} MB · {error}", done as f64 / 1e6)
                            } else {
                                format!("{status} {error}")
                            },
                            cx,
                        ))
                    })
                    .child(job_controls),
            );
        }
        body.child(catalogue)
    }

    fn pack_registry_card(&self, cx: &Context<Self>) -> Div {
        let original = self.panel["registry_settings"].clone();
        let mut card = section_card(cx).child(
            row()
                .justify_between()
                .gap_2()
                .flex_wrap()
                .child(heading("Pack registry"))
                .child(task(
                    "refresh-pack-registry",
                    "Refresh catalogue",
                    A::ModelManage(requests::Edit::RefreshArchives("packs")),
                    cx,
                )
                .disabled(self.busy)),
        )
            .child(caption("Choose a trusted registry. Pack files may only be fetched from the registry host and explicitly allowed download hosts.", cx))
            .child(hint("The host's BRAZIER_KNOWLEDGE_REGISTRY environment variable can set a default registry; saving here overrides it.", cx));
        if let Some(url) = self.panel["registry_url"].as_str() {
            card = card.child(caption(
                format!("In use · {} · {url}", text(&self.panel["registry_source"])),
                cx,
            ));
        }
        card.child(caption("HTTPS registry URL", cx))
            .child(crate::ember::field(&self.manage.registry_url, cx).aria_label("HTTPS registry URL").disabled(self.busy))
            .child(caption("Additional download hosts (comma separated)", cx))
            .child(crate::ember::field(&self.manage.registry_hosts, cx).aria_label("Additional download hosts").disabled(self.busy))
            .child(control("save-pack-registry", "Save Registry", true, cx).disabled(self.busy)
                .on_click(cx.listener(move |v, _, _, cx| {
                    let url = v.manage.registry_url.read(cx).value();
                    let hosts = v.manage.registry_hosts.read(cx).value();
                    let hosts = hosts.split(',').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>();
                    v.start(Job::Work(A::ModelManage(requests::Edit::PackRegistry(original.clone(),
                        json!({"url":(!url.trim().is_empty()).then_some(url.trim()),"download_hosts":hosts})))));
                    cx.notify();
                })))
    }
}

#[cfg(test)]
mod tests {
    use super::{archive_matches, json};

    #[test]
    fn archive_search_keeps_installed_archives_and_finds_any_language() {
        let archive =
            json!({"id":"manual-es","language":"es","language_name":"Spanish","title":"Manual"});
        assert!(!archive_matches(&archive, "", false));
        assert!(archive_matches(&archive, "spanish", false));
        assert!(archive_matches(&archive, "", true));
        let mut installed = archive;
        installed["installed"] = json!({});
        assert!(archive_matches(&installed, "", false));
    }
}
