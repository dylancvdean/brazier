use super::*;
use crate::ember::{radius, space};
use crate::settings::Section;
use crate::workspace::preferences::Change;
use std::path::{Component, Path, PathBuf};

const PATHS: &str = "extra_model_library_paths";

pub(super) fn change_path(original: &Value, path: &str, add: bool) -> anyhow::Result<Value> {
    let path = path.trim();
    anyhow::ensure!(!path.is_empty(), "Enter a model folder.");
    let mut paths = entries(&original[PATHS]).to_vec();
    let entry = serde_json::json!(path);
    if add {
        anyhow::ensure!(
            !paths.contains(&entry),
            "This folder is already in the library."
        );
        paths.push(entry);
    } else {
        paths.retain(|existing| existing != &entry);
    }
    Ok(serde_json::json!({(PATHS): paths}))
}

fn model_path(id: &str, settings: &Value, data: &Path) -> Option<PathBuf> {
    let (engine, relative) = id.split_once(':')?;
    let (root, relative) = match engine {
        "gguf-ext" | "mlx-ext" | "mlx-vlm-ext" => {
            let (index, relative) = relative.split_once(':')?;
            let index: usize = index.parse().ok()?;
            (
                PathBuf::from(entries(&settings[PATHS]).get(index)?.as_str()?),
                relative,
            )
        }
        other => {
            let directory = match other {
                "gguf" => "gguf",
                "mlx" | "mlx-vlm" => "mlx",
                "sdcpp-image" => "sdcpp/image",
                "sdcpp-video" => "sdcpp/video",
                "vllm-omni" => "vllm-omni",
                "fish-mlx" => "fish-mlx",
                "whisper" => "whisper",
                "streaming-asr" => "streaming-asr",
                _ => return None,
            };
            (data.join("models").join(directory), relative)
        }
    };
    let relative = Path::new(relative);
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return None;
    }
    Some(root.join(relative))
}

pub(crate) struct ProjectorSearch {
    model: String,
    matching: anyhow::Result<Vec<Value>>,
}

fn projector_filename(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    name.contains("mmproj") && name.ends_with(".gguf")
}

impl Desktop {
    pub(super) fn reveal_model_button(
        &self,
        id: &str,
        index: usize,
        cx: &Context<Self>,
    ) -> Option<Button> {
        if self.host != "This computer" {
            return None;
        }
        let path = model_path(
            id,
            &self.panel["runtime_settings"],
            &brazier_protocol::desktop::default_data_dir(),
        )?;
        Some(
            icon_button(("reveal-model", index), Glyph::FileText, "Show file in Finder")
                .ghost()
                .size(px(26.))
                .text_color(cx.theme().muted_foreground)
                .on_click(move |_, _, cx| cx.reveal_path(&path)),
        )
    }

    pub(super) fn projectors_card(&self, id: &str, cx: &Context<Self>) -> Option<Div> {
        let model = self
            .models
            .iter()
            .find(|model| model["id"] == id && model["engine"] == "llama.cpp")?;
        let repo = text(&model["repo_id"]);
        let projectors = entries(&model["projectors"]);
        let mut card = section_card(cx)
            .child(heading("Vision projectors"))
            .child(caption(
                "Projectors add image input. Models in the same folder may share these files.",
                cx,
            ));
        if projectors.is_empty() {
            card = card.child(caption("No vision projector installed.", cx));
        }
        for (i, projector) in projectors.iter().enumerate() {
            let name = text(&projector["name"]);
            let key = (id.to_owned(), name.clone());
            let confirming = self.manage.remove_projector.as_ref() == Some(&key);
            let button = if confirming {
                task(
                    ("remove-projector", i),
                    "Confirm Removal",
                    A::ModelManage(requests::Edit::RemoveProjector(
                        key.0.clone(),
                        key.1.clone(),
                    )),
                    cx,
                )
            } else {
                control(("ask-remove-projector", i), "Remove…", false, cx).on_click(cx.listener(
                    move |v, _, _, cx| {
                        v.manage.remove_projector = Some(key.clone());
                        cx.notify();
                    },
                ))
            };
            card = card.child(
                row()
                    .gap(px(space::SM))
                    .flex_wrap()
                    .child(div().flex_1().child(name))
                    .child(button.disabled(self.busy))
                    .when(confirming, |r| {
                        r.child(
                            control(("cancel-remove-projector", i), "Cancel", false, cx).on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.manage.remove_projector = None;
                                    cx.notify();
                                }),
                            ),
                        )
                    }),
            );
        }
        let model_id = id.to_owned();
        card = card.child(
            row()
                .gap(px(space::SM))
                .flex_wrap()
                .when(self.host == "This computer", |r| {
                    r.child(
                        control("attach-projector", "Attach GGUF File…", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.choose_projector(model_id.clone(), cx);
                            })),
                    )
                })
                .when(!repo.is_empty(), |r| {
                    let id = id.to_owned();
                    let repo = repo.clone();
                    r.child(
                        control("find-projectors", "Find on Hugging Face", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.find_projectors(id.clone(), repo.clone(), cx);
                            })),
                    )
                }),
        );
        if let Some(search) = self
            .manage
            .projector_search
            .as_ref()
            .filter(|s| s.model == id)
        {
            match &search.matching {
                Err(error) => card = card.child(notice(&error.to_string(), cx)),
                Ok(files) => {
                    let mut any = false;
                    for (i, file) in files.iter().enumerate() {
                        let path = text(&file["path"]);
                        let name = path.rsplit('/').next().unwrap_or(&path);
                        if projectors
                            .iter()
                            .any(|p| text(&p["name"]).eq_ignore_ascii_case(name))
                        {
                            continue;
                        }
                        any = true;
                        card = card.child(
                            row()
                                .gap(px(space::SM))
                                .flex_wrap()
                                .child(div().flex_1().child(path.clone()))
                                .child(
                                    task(
                                        ("queue-projector", i),
                                        "Download",
                                        A::ModelManage(requests::Edit::DownloadProjector(
                                            id.to_owned(),
                                            repo.clone(),
                                            path,
                                        )),
                                        cx,
                                    )
                                    .disabled(self.busy),
                                ),
                        );
                    }
                    if !any {
                        card = card.child(caption(
                            "No additional projectors found in this repository.",
                            cx,
                        ));
                    }
                }
            }
        }
        Some(card)
    }

    fn find_projectors(&mut self, id: String, repo: String, cx: &mut Context<Self>) {
        let Some(host) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        self.notice = "Looking up projectors…".into();
        let api = host.clone();
        let work = self.runtime.spawn(async move {
            let files = requests::hub_files(&api, &repo, "llama.cpp").await?;
            Ok(entries(&files["data"])
                .iter()
                .filter(|f| projector_filename(&text(&f["path"])))
                .cloned()
                .collect())
        });
        cx.spawn(async move |this, cx| {
            let matching = work.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.page == Page::Profile(id.clone())
                    && v.queue_client
                        .as_ref()
                        .is_some_and(|q| q.api().generation == host.generation)
                {
                    v.notice.clear();
                    v.manage.projector_search = Some(ProjectorSearch {
                        model: id,
                        matching,
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn choose_projector(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(host) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let choose = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = choose.await
                && let Some(path) = paths.first().and_then(|p| p.to_str())
            {
                let _ = this.update(cx, |v, cx| {
                    if v.page == Page::Profile(id.clone())
                        && !v.busy
                        && v.queue_client
                            .as_ref()
                            .is_some_and(|q| q.api().generation == host.generation)
                    {
                        v.start(Job::Work(A::ModelManage(requests::Edit::AttachProjector(
                            id,
                            path.to_owned(),
                        ))));
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn library_paths_card(&self, cx: &Context<Self>) -> Div {
        let settings = &self.panel["runtime_settings"];
        let local = self.host == "This computer";
        let original = settings.clone();
        let mut card = section_card(cx)
            .child(heading("External model folders"))
            .child(caption(
                "Include GGUF and MLX models from other folders on this host. Removing a folder only stops scanning it.",
                cx,
            ));
        if !settings.is_object() {
            return card.child(caption("Model-folder settings unavailable.", cx));
        }
        if let Some(error) = &self.manage.error {
            card = card.child(crate::ember::notice_kind(
                error.clone(),
                crate::ember::NoticeKind::Error,
                cx,
            ));
        }
        for (i, path) in entries(&settings[PATHS]).iter().enumerate() {
            let unavailable = entries(&self.panel["library_unavailable"]).contains(path);
            let path = text(path);
            let original = settings.clone();
            let remove = path.clone();
            let reveal = path.clone();
            card = card.child(
                ember::card(cx, radius::GROUP)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(space::SM))
                    .p(px(space::SM))
                    .child(
                        ember::middle_ellipsis(("library-path", i), path.clone(), cx)
                            .flex_1()
                            .min_w_0(),
                    )
                    .when(unavailable, |line| {
                        line.child(ember::badge("Not found", ember::Tone::Warning, cx))
                    })
                    .when(local && !unavailable, |line| {
                        line.child(
                            control(("reveal-library", i), "Show Folder", false, cx).on_click(
                                move |_, _, cx| cx.reveal_path(std::path::Path::new(&reveal)),
                            ),
                        )
                    })
                    .child(
                        control(("remove-library", i), "Remove", false, cx).danger()
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.update_library_path(&original, &remove, false, cx);
                            })),
                    ),
            );
        }
        let path_state = self.manage.library_path.clone();
        let original_key = original.clone();
        card = card.child(
            row()
                .gap(px(space::SM))
                .flex_wrap()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .capture_key_down(cx.listener(move |v, event: &KeyDownEvent, w, cx| {
                            let key = &event.keystroke;
                            if key.key == "enter"
                                && !key.modifiers.shift
                                && !key.modifiers.alt
                                && !path_state.read(cx).is_composing()
                                && !v.busy
                            {
                                let path = v.manage.library_path.read(cx).value();
                                if !path.trim().is_empty() {
                                    w.prevent_default();
                                    cx.stop_propagation();
                                    v.update_library_path(&original_key, &path, true, cx);
                                }
                            }
                        }))
                        .child(
                            crate::ember::field(&self.manage.library_path, cx)
                                .aria_label("Model folder path")
                                .disabled(self.busy),
                        ),
                )
                .child(
                    control("add-library-path", "Add Folder", true, cx)
                        .disabled(
                            self.busy
                                || self.manage.library_path.read(cx).value().trim().is_empty(),
                        )
                        .on_click(cx.listener(move |v, _, _, cx| {
                            let path = v.manage.library_path.read(cx).value();
                            v.update_library_path(&original, &path, true, cx);
                        })),
                )
                .when(local, |line| {
                    line.child(
                        control("browse-library-path", "Browse…", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(|v, _, _, cx| v.choose_library_path(cx))),
                    )
                }),
        );
        for (i, suggestion) in entries(&self.panel["library_suggestions"])
            .iter()
            .enumerate()
        {
            if suggestion["exists"] != true || suggestion["configured"] == true {
                continue;
            }
            let original = settings.clone();
            let path = text(&suggestion["path"]);
            card = card.child(
                row()
                    .gap(px(space::SM))
                    .flex_wrap()
                    .child(
                        caption(format!("{} · {}", text(&suggestion["label"]), path), cx).flex_1(),
                    )
                    .child(
                        control(("add-suggested-library", i), "Add Folder", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.update_library_path(&original, &path, true, cx);
                            })),
                    ),
            );
        }
        card
    }

    fn choose_library_path(&mut self, cx: &mut Context<Self>) {
        let choose = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        let original = self.panel["runtime_settings"].clone();
        let Some(host) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = choose.await
                && let Some(path) = paths.first().and_then(|p| p.to_str())
            {
                let _ = this.update(cx, |v, cx| {
                    if v.page == Page::Models
                        && !v.busy
                        && v.queue_client
                            .as_ref()
                            .is_some_and(|q| q.api().generation == host.generation)
                    {
                        v.update_library_path(&original, path, true, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn update_library_path(
        &mut self,
        original: &Value,
        path: &str,
        add: bool,
        cx: &mut Context<Self>,
    ) {
        match change_path(original, path, add) {
            Ok(patch) => self.start(Job::Work(A::ModelManage(super::requests::Edit::Settings(
                Page::Models,
                Change::Settings(Section::Engine, original.clone(), patch),
            )))),
            Err(error) => self.manage.error = Some(error.to_string()),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{PATHS, Path, PathBuf, change_path, model_path};
    use serde_json::json;

    #[test]
    fn folder_patch_preserves_spaces_and_only_changes_the_folder_list() {
        let settings = json!({(PATHS):["/models/current"], "threads":8});
        let patch = change_path(&settings, " /models/My Models ", true).unwrap();
        assert_eq!(
            patch,
            json!({(PATHS):["/models/current","/models/My Models"]})
        );
        assert!(change_path(&patch, "/models/My Models", true).is_err());
        assert_eq!(
            change_path(&patch, "/models/current", false).unwrap(),
            json!({(PATHS):["/models/My Models"]})
        );
    }

    #[test]
    fn reveal_uses_local_model_roots_and_rejects_traversal() {
        let root = Path::new("/data");
        let settings = json!({(PATHS):["/models/My Models"]});
        assert_eq!(
            model_path("gguf-ext:0:org/name.gguf", &settings, root),
            Some(PathBuf::from("/models/My Models/org/name.gguf"))
        );
        assert_eq!(
            model_path("gguf:org/name.gguf", &settings, root),
            Some(root.join("models/gguf/org/name.gguf"))
        );
        assert_eq!(model_path("gguf:../private", &settings, root), None);
        assert_eq!(model_path("remote:org/name", &settings, root), None);
    }
}
