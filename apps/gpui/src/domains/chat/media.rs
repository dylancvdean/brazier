use crate::*;
use crate::workspace::video::{FullscreenChanged, VideoPlayer, VideoSource};
use anyhow::{Context as _, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    collections::{HashMap, HashSet},
    hash::{Hash as _, Hasher as _},
    sync::Arc,
    time::Duration,
};
use tokio::io::AsyncWriteExt as _;

#[derive(Default)]
pub(crate) struct ChatMedia {
    images: HashMap<String, Result<Arc<Image>, String>>,
    private_images: HashMap<u64, Option<Arc<Image>>>,
    loading: HashSet<String>,
    saves: HashMap<String, Result<(), String>>,
    saving: HashSet<String>,
    fullscreen: Option<(String, Arc<Image>, FocusHandle)>,
    player: Option<(String, ChatPlayback)>,
    remote_images: HashSet<String>,
}

impl ChatMedia {
    pub(crate) fn has_fullscreen(&self) -> bool {
        self.fullscreen.is_some()
    }
}

fn data_url_key(url: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    hasher.finish()
}

enum ChatPlayback {
    Loading(tokio::task::AbortHandle),
    Ready(Entity<VideoPlayer>),
}

impl Drop for ChatPlayback {
    fn drop(&mut self) {
        if let Self::Loading(player) = self {
            player.abort();
        }
    }
}

fn image_format(mime: &str) -> Option<ImageFormat> {
    Some(match mime {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/webp" => ImageFormat::Webp,
        "image/gif" => ImageFormat::Gif,
        _ => return None,
    })
}

fn media_id(name: &'static str, slot: usize, string_scope: &Option<(String, usize)>) -> ElementId {
    if let Some((scope, index)) = string_scope {
        format!("{name}-{scope}-{index}").into()
    } else {
        ElementId::named_usize(name, slot)
    }
}

fn private_image(part: &Value) -> Option<Arc<Image>> {
    let url = part["image_url"]["url"].as_str()?;
    let (mime, encoded) = url.strip_prefix("data:")?.split_once(";base64,")?;
    let format = image_format(mime)?;
    if encoded.len() > session::MAX_ATTACHMENT_BYTES.div_ceil(3) * 4 {
        return None;
    }
    let bytes = STANDARD.decode(encoded).ok()?;
    (bytes.len() <= session::MAX_ATTACHMENT_BYTES)
        .then(|| Arc::new(Image::from_bytes(format, bytes)))
}

fn playback_format(mime: &str) -> Option<(&'static str, bool)> {
    Some(match mime {
        "video/mp4" | "video/quicktime" => ("mov", false),
        "video/webm" => ("matroska", false),
        "audio/mpeg" => ("mp3", true),
        "audio/mp4" | "audio/x-m4a" => ("mov", true),
        "audio/wav" | "audio/x-wav" => ("wav", true),
        "audio/flac" | "audio/x-flac" => ("flac", true),
        "audio/ogg" | "audio/opus" | "application/ogg" => ("ogg", true),
        "audio/webm" => ("matroska", true),
        _ => return None,
    })
}

fn filename(blob: &Value) -> String {
    let name = blob["name"].as_str().unwrap_or("attachment");
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let sanitized: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .scan(0, |bytes, ch| {
            *bytes += ch.len_utf8();
            (*bytes <= 150).then_some(ch)
        })
        .collect();
    let sanitized = sanitized.trim_matches([' ', '.']);
    if sanitized.is_empty() {
        "attachment".into()
    } else {
        sanitized.into()
    }
}

async fn blob_response(api: &daemon::Daemon, hash: &str) -> Result<reqwest::Response> {
    ensure!(
        hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "Invalid attachment identifier."
    );
    daemon::checked(
        api.request(reqwest::Method::GET, &format!("/api/v1/blobs/{hash}"))
            .timeout(Duration::from_secs(90)),
    )
    .await
}

async fn image(api: &daemon::Daemon, hash: &str, format: ImageFormat) -> Result<Arc<Image>> {
    let mut response = blob_response(api, hash).await?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= 32 * 1024 * 1024,
            "Preview exceeds 32 MB."
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(Arc::new(Image::from_bytes(format, bytes)))
}

async fn download(api: &daemon::Daemon, hash: &str, file: &mut tokio::fs::File) -> Result<()> {
    let mut response = blob_response(api, hash).await?;
    let mut remaining = 256 * 1024 * 1024usize;
    while let Some(chunk) = response.chunk().await? {
        remaining = remaining
            .checked_sub(chunk.len())
            .context("Attachment exceeds 256 MB.")?;
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    Ok(())
}

async fn save(api: &daemon::Daemon, hash: &str, name: &str) -> Result<()> {
    let dir = std::env::home_dir()
        .context("Missing home directory")?
        .join("Downloads");
    tokio::fs::create_dir_all(&dir).await?;
    let (file, pending) = tempfile::NamedTempFile::new_in(&dir)?.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    download(api, hash, &mut file).await?;
    drop(file);
    pending.persist_noclobber(dir.join(format!("Brazier-{}-{name}", uuid::Uuid::new_v4())))?;
    Ok(())
}

async fn playback_source(
    api: &daemon::Daemon,
    hash: &str,
    format: &'static str,
    audio: bool,
) -> Result<VideoSource> {
    let (file, path) = tempfile::NamedTempFile::new()?.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    download(api, hash, &mut file).await?;
    Ok(VideoSource::attachment(path, format, audio))
}

impl Desktop {
    pub(crate) fn load_chat_images(&mut self, cx: &mut Context<Self>) {
        let mut blobs = Vec::new();
        let mut inspect_part = |part: &Value, private_images: &mut HashMap<u64, Option<Arc<Image>>>| {
            if part["type"] == "image_url"
                && let Some(url) = part["image_url"]["url"].as_str()
                && url.starts_with("data:")
            {
                private_images
                    .entry(data_url_key(url))
                    .or_insert_with(|| private_image(part));
            } else if part["type"] == "private_attachment" {
                for nested in part["parts"].as_array().into_iter().flatten() {
                    if nested["type"] == "image_url"
                        && let Some(url) = nested["image_url"]["url"].as_str()
                        && url.starts_with("data:")
                    {
                        private_images
                            .entry(data_url_key(url))
                            .or_insert_with(|| private_image(nested));
                    }
                }
            }
            let blob = &part["brazier_blob"];
            if let (Some(hash), Some(format)) = (
                blob["sha256"].as_str(),
                blob["mime_type"].as_str().and_then(image_format),
            ) {
                blobs.push((hash.to_owned(), format));
            }
        };
        for message in self.messages.iter() {
            for part in message["content"].as_array().into_iter().flatten() {
                inspect_part(part, &mut self.chat_media.private_images);
            }
            for call in message["tool_calls"].as_array().into_iter().flatten() {
                for part in call["media"].as_array().into_iter().flatten() {
                    inspect_part(part, &mut self.chat_media.private_images);
                }
                for part in call["function"]["media"].as_array().into_iter().flatten() {
                    inspect_part(part, &mut self.chat_media.private_images);
                }
            }
        }
        if self.options.private {
            return;
        }
        for (hash, format) in blobs {
            if !self.chat_media.images.contains_key(&hash) {
                self.load_chat_image(hash, format, cx);
            }
        }
    }

    fn load_chat_image(&mut self, hash: String, format: ImageFormat, cx: &mut Context<Self>) {
        if self.options.private {
            return;
        }
        let Some(api) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        if !self.chat_media.loading.insert(hash.clone()) {
            return;
        }
        let revision = self.chat_revision;
        let request_hash = hash.clone();
        let task = self
            .runtime
            .spawn(async move { image(&api, &request_hash, format).await });
        cx.spawn(async move |view, cx| {
            let result = task
                .await
                .map_err(anyhow::Error::from)
                .and_then(|inner| inner);
            let _ = view.update(cx, |view, cx| {
                if revision != view.chat_revision || view.options.private {
                    return;
                }
                view.chat_media.loading.remove(&hash);
                view.chat_media
                    .images
                    .insert(hash, result.map_err(|e| e.to_string()));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save_chat_blob(&mut self, hash: String, name: String, cx: &mut Context<Self>) {
        if self.options.private {
            return;
        }
        let Some(api) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        if !self.chat_media.saving.insert(hash.clone()) {
            return;
        }
        let revision = self.chat_revision;
        let request_hash = hash.clone();
        let task = self
            .runtime
            .spawn(async move { save(&api, &request_hash, &name).await });
        cx.spawn(async move |view, cx| {
            let result = task
                .await
                .map_err(anyhow::Error::from)
                .and_then(|inner| inner);
            let _ = view.update(cx, |view, cx| {
                if revision != view.chat_revision || view.options.private {
                    return;
                }
                view.chat_media.saving.remove(&hash);
                view.chat_media
                    .saves
                    .insert(hash, result.map_err(|e| e.to_string()));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn toggle_chat_playback(
        &mut self,
        hash: String,
        format: &'static str,
        audio: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.options.private {
            return;
        }
        let Some(api) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        if let Some((playing, _)) = self.chat_media.player.take()
            && playing == hash
        {
            cx.notify();
            return;
        }
        let revision = self.chat_revision;
        let request_hash = hash.clone();
        let task = self
            .runtime
            .spawn(async move { playback_source(&api, &request_hash, format, audio).await });
        let request_id = task.id();
        self.chat_media.player = Some((hash.clone(), ChatPlayback::Loading(task.abort_handle())));
        self.status.clear();
        cx.spawn_in(window, async move |view, cx| {
            let Ok(result) = task.await else {
                return;
            };
            let _ = cx.update(|window, cx| view.update(cx, |view, cx| {
                if revision != view.chat_revision
                    || view.options.private
                    || !view
                        .chat_media
                        .player
                        .as_ref()
                        .is_some_and(|(_, playback)| matches!(
                            playback,
                            ChatPlayback::Loading(handle) if handle.id() == request_id
                        ))
                {
                    return;
                }
                view.chat_media.player = match result {
                    Ok(source) => {
                        let player = cx.new(|cx| VideoPlayer::new(source, window, cx));
                        cx.subscribe(&player, |_, _, _: &FullscreenChanged, cx| cx.notify())
                            .detach();
                        Some((hash, ChatPlayback::Ready(player)))
                    }
                    Err(error) => {
                        view.status = format!("{error:#}");
                        None
                    }
                };
                cx.notify();
            }));
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn chat_fullscreen_video(&mut self, cx: &App) -> Option<Entity<VideoPlayer>> {
        if self.options.private
            || self.page != Page::Chat
            || self.loading_page.as_ref().is_some_and(|page| *page != Page::Chat)
        {
            self.chat_media.player = None;
        }
        match self.chat_media.player.as_ref() {
            Some((_, ChatPlayback::Ready(player))) if player.read(cx).is_fullscreen() => {
                Some(player.clone())
            }
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub(super) fn chat_attachments(
        &self,
        message: &Value,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        self.chat_attachments_at(message, 0, cx)
    }

    pub(crate) fn chat_attachments_at(
        &self,
        message: &Value,
        base: usize,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        self.render_message_attachments(message, base, None, cx)
    }

    pub(crate) fn chat_media_part(
        &self,
        part: &Value,
        scope: &str,
        index: usize,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let synthetic = json!({
            "id": scope,
            "role": "assistant",
            "content": [part],
        });
        let rendered = self.render_message_attachments(
            &synthetic,
            0,
            Some((scope.to_owned(), index)),
            cx,
        );
        // A single part always yields exactly one child when supported; wrap the
        // container only when the part is understood.
        let supported = part["brazier_blob"].is_object()
            || matches!(part["type"].as_str(), Some("image_url" | "private_attachment"));
        supported.then_some(rendered)
    }

    fn render_message_attachments(
        &self,
        message: &Value,
        base: usize,
        string_scope: Option<(String, usize)>,
        cx: &Context<Self>,
    ) -> Div {
        let mut cards = column().gap(px(space::SM));
        let id_suffix = string_scope
            .as_ref()
            .map(|(scope, index)| format!("{scope}-{index}"))
            .unwrap_or_default();
        let mut add_index = 0usize;
        let message_id = message["id"].as_str().unwrap_or_default().to_owned();
        for (part_index, part) in message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let slot = string_scope
                .as_ref()
                .map(|(_, index)| *index)
                .unwrap_or(base + part_index);
            let _scope_key = if string_scope.is_some() {
                id_suffix.clone()
            } else {
                slot.to_string()
            };
            let eid = |name: &'static str| media_id(name, slot, &string_scope);
            let kind = part["type"].as_str().unwrap_or_default();
            if self.options.private {
                match kind {
                    "image_url" => {
                        let url = part["image_url"]["url"].as_str().unwrap_or_default();
                        let decoded = if url.starts_with("data:") {
                            self.chat_media
                                .private_images
                                .get(&data_url_key(url))
                                .and_then(|cached| cached.clone())
                                .or_else(|| private_image(part))
                        } else {
                            None
                        };
                        if let Some(image) = decoded {
                            cards = cards.child(
                                column()
                                    .id(eid("private-attachment"))
                                    .gap(px(space::SM))
                                    .child(
                                        row()
                                            .gap(px(space::SM))
                                            .child(Icon::new(Glyph::Image).small())
                                            .child(caption("Private image", cx)),
                                    )
                                    .child(Self::chat_image_preview(
                                        eid("expand-image"),
                                        "Private image".into(),
                                        image,
                                        cx,
                                    )),
                            );
                        } else if url.starts_with("http://") || url.starts_with("https://") {
                            cards = cards.child(self.remote_image_placeholder(
                                url,
                                "Private remote image",
                                eid("remote-image"),
                                eid("load-remote-image"),
                                cx,
                            ));
                        } else if !url.is_empty() && !url.starts_with("data:") {
                            cards = cards.child(
                                column().id(eid("private-attachment"))
                                    .child(caption("Private image not loaded from a local or unknown source.", cx)),
                            );
                        }
                    }
                    "private_attachment" => {
                        let label = part["name"].as_str().unwrap_or("Private attachment");
                        let mut card = column()
                            .id(eid("private-attachment"))
                            .gap(px(space::SM))
                            .child(
                                row()
                                    .gap(px(space::SM))
                                    .child(Icon::new(Glyph::Paperclip).small())
                                    .child(caption(label.to_owned(), cx)),
                            );
                        if let Some(image) = part["parts"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .find_map(|nested| {
                                let url = nested["image_url"]["url"].as_str()?;
                                if !url.starts_with("data:") {
                                    return None;
                                }
                                self.chat_media
                                    .private_images
                                    .get(&data_url_key(url))
                                    .and_then(|cached| cached.clone())
                                    .or_else(|| private_image(nested))
                            })
                        {
                            card = card.child(Self::chat_image_preview(
                                eid("expand-image"),
                                label.to_owned(),
                                image,
                                cx,
                            ));
                        }
                        cards = cards.child(card);
                    }
                    _ => {}
                }
                continue;
            }
            match kind {
                "image_url" => {
                    let url = part["image_url"]["url"].as_str().unwrap_or_default();
                    let decoded = if url.starts_with("data:") {
                        self.chat_media
                            .private_images
                            .get(&data_url_key(url))
                            .and_then(|cached| cached.clone())
                            .or_else(|| private_image(part))
                    } else {
                        None
                    };
                    if let Some(image) = decoded {
                        cards = cards.child(
                            column()
                                .id(eid("data-image"))
                                .gap(px(space::SM))
                                .child(Self::chat_image_preview(
                                    eid("expand-image"),
                                    "Image".into(),
                                    image,
                                    cx,
                                )),
                        );
                    } else if url.starts_with("http://") || url.starts_with("https://") {
                        cards = cards.child(self.remote_image_placeholder(
                            url,
                            "Remote image",
                            eid("remote-image"),
                            eid("load-remote-image"),
                            cx,
                        ));
                    }
                }
                "private_attachment" => {
                    let label = part["name"].as_str().unwrap_or("Attachment");
                    cards = cards.child(
                        column()
                            .id(eid("private-attachment"))
                            .child(caption(label.to_owned(), cx)),
                    );
                }
                _ => {
                    let blob = &part["brazier_blob"];
                    let Some(hash) = blob["sha256"].as_str() else {
                        continue;
                    };
                    let name = filename(blob);
                    let mime = blob["mime_type"].as_str().unwrap_or_default();
                    let save_hash = hash.to_owned();
                    let save_name = name.clone();
                    let saving = self.chat_media.saving.contains(hash);
                    let saved = self.chat_media.saves.get(hash);
                    let mut attachment = card(cx, radius::GROUP)
                        .id(eid("chat-attachment"))
                        .p(px(space::SM))
                        .flex()
                        .flex_col()
                        .gap(px(space::SM))
                        .child(
                            row()
                                .gap(px(space::SM))
                                .child(Icon::new(Glyph::Paperclip).small())
                                .child(
                                    crate::ember::ellipsis(
                                        eid("attachment-name"),
                                        name.clone(),
                                        cx,
                                    )
                                    .flex_1()
                                    .text_size(px(12.5)),
                                )
                                .when_some(playback_format(mime), |header, (format, audio)| {
                                    let playing = self
                                        .chat_media
                                        .player
                                        .as_ref()
                                        .is_some_and(|(current, _)| current == hash);
                                    let hash = hash.to_owned();
                                    header.child(
                                        control(
                                            eid("play"),
                                            if playing { "Stop" } else { "Play" },
                                            false,
                                            cx,
                                        )
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.toggle_chat_playback(
                                                hash.clone(),
                                                format,
                                                audio,
                                                window,
                                                cx,
                                            );
                                        })),
                                    )
                                })
                                .child(
                                    control(
                                        eid("save"),
                                        match (saving, saved) {
                                            (true, _) => "Saving…",
                                            (_, Some(Ok(()))) => "Saved to Downloads",
                                            (_, Some(Err(_))) => "Retry save",
                                            _ => "Save",
                                        },
                                        false,
                                        cx,
                                    )
                                    .disabled(saving)
                                    .on_click(cx.listener(
                                        move |view, _, _, cx| {
                                            view.save_chat_blob(
                                                save_hash.clone(),
                                                save_name.clone(),
                                                cx,
                                            );
                                        },
                                    )),
                                ),
                        )
                        .when_some(self.chat_media.player.as_ref(), |card, (current, playback)| {
                            if current != hash {
                                return card;
                            }
                            match playback {
                                ChatPlayback::Loading(_) => {
                                    card.child(caption("Downloading media…", cx))
                                }
                                ChatPlayback::Ready(player) => card.child(player.clone()),
                            }
                        });
                    if let Some(Err(error)) = saved {
                        attachment = attachment.child(caption(error.clone(), cx));
                    }
                    if let Some(format) = image_format(mime) {
                        let loading = self.chat_media.loading.contains(hash);
                        match self.chat_media.images.get(hash) {
                            Some(Ok(image)) => {
                                attachment = attachment.child(Self::chat_image_preview(
                                    eid("expand-image"),
                                    name.clone(),
                                    image.clone(),
                                    cx,
                                ));
                            }
                            result => {
                                let hash = hash.to_owned();
                                let error = result.and_then(|value| value.as_ref().err());
                                attachment = attachment
                                    .when_some(error, |card, error| {
                                        card.child(caption(error.clone(), cx))
                                    })
                                    .child(
                                        control(
                                            eid("preview"),
                                            if loading {
                                                "Loading preview…"
                                            } else if error.is_some() {
                                                "Retry preview"
                                            } else {
                                                "Preview"
                                            },
                                            false,
                                            cx,
                                        )
                                        .disabled(loading)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.load_chat_image(hash.clone(), format, cx)
                                        })),
                                    );
                            }
                        }
                    }
                    cards = cards.child(attachment);
                }
            }
            add_index += 1;
        }
        let _ = add_index;
        let _ = message_id;
        cards
    }

    fn remote_image_placeholder(
        &self,
        url: &str,
        label: &str,
        id: ElementId,
        load_id: ElementId,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let loaded = self.chat_media.remote_images.contains(url);
        if loaded {
            return div()
                .id(id)
                .w_full()
                .child(crate::ember::image_preview(url.to_owned()));
        }
        let host = reqwest::Url::parse(url)
            .ok()
            .and_then(|parsed| parsed.host_str().map(str::to_owned))
            .unwrap_or_else(|| "remote host".into());
        let url = url.to_owned();
        column()
            .id(id)
            .gap(px(space::XS))
            .child(
                control(
                    load_id,
                    format!("Load {label}"),
                    false,
                    cx,
                )
                .tooltip(format!("Loads this image from {host}: {url}"))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.chat_media.remote_images.insert(url.clone());
                    cx.notify();
                })),
            )
            .child(caption(
                format!("{label} from {host} · not loaded until you click."),
                cx,
            ))
    }

    fn chat_image_preview(
        id: impl Into<ElementId>,
        name: String,
        image: Arc<Image>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let preview = image.clone();
        div().id(id).w_full().cursor_pointer()
            .on_click(cx.listener(move |view, _, window, cx| {
                let focus = cx.focus_handle();
                focus.focus(window, cx);
                view.chat_media.fullscreen = Some((name.clone(), preview.clone(), focus));
                cx.notify();
            }))
            .child(crate::ember::image_preview(image))
            .test_support()
    }

    pub(crate) fn chat_image_overlay(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let (name, image, focus) = self.chat_media.fullscreen.as_ref()?;
        Some(
            column()
                .id("chat-image-overlay")
                .track_focus(focus)
                .focus_trap("chat-image-focus-trap", focus)
                .absolute()
                .inset_0()
                .occlude()
                .bg(cx.theme().background.opacity(0.96))
                .p(px(space::LG))
                .gap(px(space::MD))
                .on_click(cx.listener(|view, _, window, cx| {
                    view.close_chat_image(window, cx);
                }))
                .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        view.close_chat_image(window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }))
                .child(
                    row()
                        .gap(px(space::MD))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                        .child(
                            icon_button("close-image", Glyph::X, "Close image preview").on_click(
                                cx.listener(|view, _, window, cx| {
                                    view.close_chat_image(window, cx)
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            img(image.clone())
                                .size_full()
                                .object_fit(ObjectFit::Contain),
                        ),
                ),
        )
    }

    pub(crate) fn close_chat_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chat_media.fullscreen = None;
        self.draft.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn attachment_playback_uses_explicit_safe_demuxers() {
        assert_eq!(playback_format("video/quicktime"), Some(("mov", false)));
        assert_eq!(playback_format("video/webm"), Some(("matroska", false)));
        assert_eq!(playback_format("audio/wav"), Some(("wav", true)));
        assert!(playback_format("application/vnd.apple.mpegurl").is_none());
    }

    #[::core::prelude::v1::test]
    fn attachment_names_do_not_escape_downloads() {
        assert_eq!(
            filename(&serde_json::json!({"name":"../a/b\\note?.txt"})),
            "note_.txt"
        );
        assert_eq!(filename(&serde_json::json!({"name":"../.."})), "attachment");
    }
}
