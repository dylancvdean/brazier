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
        "language_code",
        "language_name",
        "variant",
        "variant_label",
        "partition",
        "attribution",
        "license",
    ]
    .iter()
    .any(|key| text(&archive[key]).to_lowercase().contains(query))
}

fn archive_update_available(archive: &Value, installed: bool) -> bool {
    if !installed {
        return false;
    }
    if archive["update_available"] == true {
        return true;
    }
    if archive["in_catalog"] == false {
        return false;
    }
    let installed = &archive["installed"];
    installed["filename"]
        .as_str()
        .zip(archive["filename"].as_str())
        .is_some_and(|(current, catalog)| current != catalog)
        || installed["version"]
            .as_str()
            .zip(archive["version"].as_str())
            .is_some_and(|(current, catalog)| current != catalog)
}

fn archive_group_key(source: &'static str, archive: &Value) -> (String, String) {
    match source {
        "wikipedia" => {
            let code = text(&archive["language"]);
            let name = text(&archive["language_name"]);
            (
                code.clone(),
                if name.is_empty() { code } else { name },
            )
        }
        _ => {
            let category = text(&archive["category"]);
            let key = if category.is_empty() { "other".to_owned() } else { category };
            let label = {
                let mut chars = key.replace(['-', '_'], " ").chars().collect::<Vec<_>>();
                if let Some(first) = chars.first_mut() {
                    *first = first.to_ascii_uppercase();
                }
                chars.into_iter().collect::<String>()
            };
            (key, label)
        }
    }
}

fn archive_groups<'a>(
    source: &'static str,
    categories: &Value,
    archives: Vec<&'a Value>,
) -> Vec<(String, Vec<&'a Value>)> {
    let preferred: Vec<(String, String)> = entries(categories)
        .iter()
        .map(|entry| (text(&entry["key"]), text(&entry["label"])))
        .collect();
    let mut groups: Vec<(String, String, Vec<&'a Value>)> = Vec::new();
    for archive in archives {
        let (key, label) = archive_group_key(source, archive);
        if let Some((_, _, members)) = groups.iter_mut().find(|(k, _, _)| *k == key) {
            members.push(archive);
        } else {
            groups.push((key, label, vec![archive]));
        }
    }
    groups.sort_by(|left, right| {
        let rank = |key: &str| {
            if let Some(index) = preferred.iter().position(|(k, _)| k == key) {
                index
            } else if key == "en" {
                0
            } else {
                usize::MAX
            }
        };
        if source == "wikipedia" {
            (rank(&left.0), left.1.to_lowercase()).cmp(&(rank(&right.0), right.1.to_lowercase()))
        } else {
            let left_label = preferred
                .iter()
                .find(|(k, _)| *k == left.0)
                .map(|(_, l)| l.clone())
                .unwrap_or_else(|| left.1.clone());
            let right_label = preferred
                .iter()
                .find(|(k, _)| *k == right.0)
                .map(|(_, l)| l.clone())
                .unwrap_or_else(|| right.1.clone());
            left_label.to_lowercase().cmp(&right_label.to_lowercase())
        }
    });
    groups
        .into_iter()
        .map(|(key, _, members)| {
            let label = preferred
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, l)| l.clone())
                .unwrap_or_else(|| {
                    members
                        .first()
                        .map(|a| archive_group_key(source, a).1)
                        .unwrap_or_else(|| key.clone())
                });
            (label, members)
        })
        .collect()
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
        let mut categories: Vec<(String, String)> = if source == "wikipedia" {
            Vec::new()
        } else {
            entries(&data["categories"])
                .iter()
                .filter_map(|entry| {
                    let key = text(&entry["key"]);
                    (!key.is_empty()).then(|| (key, text(&entry["label"])))
                })
                .collect()
        };
        if categories.is_empty() && source != "wikipedia" {
            for archive in entries(&data[key]) {
                let (key, label) = archive_group_key(source, archive);
                if !categories.iter().any(|(existing, _)| *existing == key) {
                    categories.push((key, label));
                }
            }
        }
        if categories.len() > 1 {
            let mut filter_row = row().gap_1().flex_wrap().child(
                ember::choice_button(
                    "archive-category-all",
                    "All categories",
                    self.manage.archive_category.is_none(),
                    cx,
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    v.manage.archive_category = None;
                    cx.notify();
                })),
            );
            for (index, (category, label)) in categories.iter().enumerate() {
                filter_row = filter_row.child(
                    ember::choice_button(
                        ("archive-category", index),
                        label.clone(),
                        self.manage.archive_category.as_deref() == Some(category.as_str()),
                        cx,
                    )
                    .on_click(cx.listener({
                        let category = category.clone();
                        move |v, _, _, cx| {
                            v.manage.archive_category =
                                (v.manage.archive_category.as_deref() != Some(category.as_str()))
                                    .then(|| category.clone());
                            cx.notify();
                        }
                    })),
                );
            }
            catalogue = catalogue.child(filter_row);
        }
        let mut languages: Vec<(String, String)> = Vec::new();
        for archive in entries(&data[key]).iter().chain(if source == "packs" { entries(&data["imports"]) } else { &[] }) {
            if let Some(code) = archive["language"].as_str().filter(|c| !c.is_empty())
                && !languages.iter().any(|(existing, _)| existing == code)
            {
                let name = archive["language_name"].as_str().unwrap_or(code);
                languages.push((code.to_owned(), name.to_owned()));
            }
        }
        if source != "packs" && languages.len() > 1 {
            languages.sort_by_key(|(code, _)| {
                (code != "en", code.clone())
            });
            let mut filter_row = row().gap_1().flex_wrap().child(
                ember::choice_button(
                    "archive-language-all",
                    "All languages",
                    self.manage.archive_language.is_none(),
                    cx,
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    v.manage.archive_language = None;
                    cx.notify();
                })),
            );
            for (index, (code, name)) in languages.iter().take(20).enumerate() {
                filter_row = filter_row.child(
                    ember::choice_button(
                        ("archive-language", index),
                        format!("{name} ({code})"),
                        self.manage.archive_language.as_deref() == Some(code.as_str()),
                        cx,
                    )
                    .on_click(cx.listener({
                        let code = code.clone();
                        move |v, _, _, cx| {
                            v.manage.archive_language =
                                (v.manage.archive_language.as_deref() != Some(code.as_str()))
                                    .then(|| code.clone());
                            cx.notify();
                        }
                    })),
                );
            }
            catalogue = catalogue.child(caption(
                "Search also matches language codes, variant labels and categories.",
                cx,
            ))
            .child(filter_row);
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
        let imports: &[Value] = if source == "packs" {
            entries(&data["imports"])
        } else {
            &[]
        };
        let installed_imports = imports;
        let mut archives: Vec<_> = entries(&data[key])
            .iter()
            .chain(installed_imports)
            .filter(|a| {
                archive_matches(
                    a,
                    &filter,
                    source == "packs" || self.manage.archive_languages,
                ) && self
                    .manage
                    .archive_category
                    .as_deref()
                    .is_none_or(|category| text(&a["category"]) == category)
                    && self.manage.archive_language.as_deref().is_none_or(|language| {
                        text(&a["language"]) == language
                    })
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
        let groups = archive_groups(source, &data["categories"], archives);
        let mut i = 0usize;
        for (group_label, members) in groups {
            if !group_label.is_empty() {
                catalogue = catalogue.child(
                    crate::ember::section_label(group_label, cx)
                        .mt(px(space::SM)),
                );
            }
            for archive in members {
                let index = i;
                i += 1;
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
                    detail_parts.push(format!("updated {}", crate::ember::humanize_timestamp(updated)));
                }
                let installed = archive["installed"].is_object();
                let installed_snapshot = text(&archive["installed"]["snapshot"]);
                let installed_version = text(&archive["installed"]["version"]);
                let installed_label = if !installed_snapshot.is_empty() {
                    Some(installed_snapshot.clone())
                } else if !installed_version.is_empty() {
                    Some(format!("v{installed_version}"))
                } else {
                    None
                };
                if let Some(snapshot) = &installed_label {
                    detail_parts.push(format!("Installed snapshot {snapshot}"));
                }
                if let Some(installed_at) = archive["installed"]["installed_at"].as_u64() {
                    detail_parts.push(format!(
                        "installed {}",
                        crate::ember::format_datetime_secs(installed_at as i64)
                    ));
                }
                let indexing = installed && archive["installed"]["indexed"] == false;
                let detail = detail_parts.join(" · ");
                let summary = archive["summary"]
                    .as_str()
                    .or_else(|| archive["description"].as_str());
                let job = self
                    .downloads
                    .iter()
                    .filter(|job| {
                        job["repo_id"] == id
                            && matches!(job["kind"].as_str(), Some("knowledge" | "wikipedia"))
                            && matches!(
                                job["status"].as_str(),
                                Some(
                                    "pending" | "queued" | "running" | "downloading" | "paused"
                                        | "failed" | "completed" | "cancelled" | "canceled",
                                )
                            )
                    })
                    .min_by_key(|job| {
                        if matches!(
                            job["status"].as_str(),
                            Some("pending" | "queued" | "running" | "downloading" | "paused")
                        ) {
                            0u8
                        } else {
                            1u8
                        }
                    });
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
                let update_available = archive_update_available(archive, installed);
                let mut actions = row().gap_1().flex_wrap();
                if !installed || update_available {
                    actions = actions.child(
                        task(
                            ("archive-install", index),
                            if update_available {
                                "Install update".to_owned()
                            } else {
                                format!("Install · {}", downloads::format_bytes(size))
                            },
                            A::InstallArchive(source, id.clone()),
                            cx,
                        )
                        .disabled(self.busy || active),
                    );
                }
                if installed && confirm {
                    actions = actions
                        .child(
                            task(
                                ("archive-confirm-remove", index),
                                "Confirm removal",
                                A::ModelManage(requests::Edit::RemoveArchive(source, id.clone())),
                                cx,
                            )
                            .danger()
                            .disabled(self.busy || active),
                        )
                        .child(
                            control(("archive-keep", index), "Keep", false, cx).on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.manage.archive_remove = None;
                                    cx.notify();
                                }),
                            ),
                        );
                } else if installed {
                    let id = id.clone();
                    actions = actions.child(
                        control(("archive-remove", index), "Remove…", false, cx)
                            .disabled(self.busy || active)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.manage.archive_remove = Some((source, id.clone()));
                                cx.notify();
                            })),
                    );
                }
                let progress = job.and_then(|job| {
                    let total = job["total_bytes"]
                        .as_u64()
                        .or_else(|| job["bytes_total"].as_u64())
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
                                    ("archive-pause", index),
                                    "Pause",
                                    A::Transfer(job_id.clone(), "pause".into()),
                                    cx,
                                )
                                .disabled(self.busy),
                            );
                        } else {
                            job_controls = job_controls.child(
                                task(
                                    ("archive-resume", index),
                                    "Resume",
                                    A::Transfer(job_id.clone(), "resume".into()),
                                    cx,
                                )
                                .disabled(self.busy),
                            );
                        }
                        job_controls = job_controls.child(
                            task(
                                ("archive-cancel", index),
                                "Cancel",
                                A::Transfer(job_id.clone(), "cancel".into()),
                                cx,
                            )
                            .disabled(self.busy),
                        );
                    } else if matches!(status.as_str(), "failed" | "cancelled" | "canceled") {
                        job_controls = job_controls.child(
                            task(
                                ("archive-dismiss", index),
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
                                .items_center()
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
                                .when(indexing, |r| {
                                    r.child(ember::badge(
                                        "Indexing…",
                                        ember::Tone::Info,
                                        cx,
                                    ))
                                })
                                .child(actions),
                        )
                        .when(update_available, |r| {
                            r.child(caption(
                                format!(
                                    "Installed snapshot {}",
                                    installed_label.as_deref().unwrap_or("unknown")
                                ),
                                cx,
                            ))
                        })
                        .when(indexing, |r| {
                            r.child(caption(
                                "Search index is still being built. Title search works while indexing finishes.",
                                cx,
                            ))
                        })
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
                            let total = job["total_bytes"]
                                .as_u64()
                                .or_else(|| job["bytes_total"].as_u64())
                                .unwrap_or(size);
                            let error = text(&job["error"]);
                            r.child(caption(
                                if total > 0 {
                                    format!(
                                        "{} · {} / {}{}",
                                        if status.is_empty() { "queued" } else { &status },
                                        downloads::format_bytes(done),
                                        downloads::format_bytes(total),
                                        if error.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" · {error}")
                                        }
                                    )
                                } else if done > 0 {
                                    format!(
                                        "{status} · {}{}",
                                        downloads::format_bytes(done),
                                        if error.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" · {error}")
                                        }
                                    )
                                } else {
                                    format!("{status} {error}")
                                },
                                cx,
                            ))
                        })
                        .child(job_controls),
                );
            }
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
    use super::{archive_groups, archive_matches, archive_update_available, json};

    #[test]
    fn archive_search_filters_language_variants_and_keeps_installed_entries() {
        let archive = json!({
            "id":"wikipedia_es_top","language":"es","language_code":"es",
            "language_name":"Spanish","variant":"top","variant_label":"Top articles",
            "category":"wikipedia","title":"Wikipedia"
        });
        assert!(!archive_matches(&archive, "", false));
        assert!(archive_matches(&archive, "", true));
        assert!(archive_matches(&archive, "spanish", false));
        assert!(archive_matches(&archive, "top articles", true));
        assert!(archive_matches(&archive, "spanish", true));
        assert!(archive_matches(&archive, "es", true));
        assert!(!archive_matches(&archive, "french", true));
        let mut installed = archive;
        installed["installed"] = json!({});
        assert!(archive_matches(&installed, "", false));
    }

    #[test]
    fn archive_groups_by_language_or_category_and_computes_updates() {
        let categories = json!([{"key":"books","label":"Books"}]);
        let archives = [
            json!({"id":"a","category":"books","title":"A"}),
            json!({"id":"b","category":"other","title":"B"}),
        ];
        let groups = archive_groups("kiwix", &categories, archives.iter().collect());
        assert_eq!(groups[0].0, "Books");
        assert_eq!(groups[0].1.len(), 1);
        let wiki = [
            json!({"id":"w1","language":"fr","language_name":"French"}),
            json!({"id":"w2","language":"en","language_name":"English"}),
        ];
        let groups = archive_groups("wikipedia", &json!([]), wiki.iter().collect());
        assert_eq!(groups[0].0, "English");
        assert_eq!(groups[1].0, "French");
        let installed = json!({
            "installed":{"filename":"old.zim"},
            "filename":"new.zim",
            "in_catalog":true
        });
        assert!(archive_update_available(&installed, true));
        assert!(!archive_update_available(&installed, false));
    }
}
