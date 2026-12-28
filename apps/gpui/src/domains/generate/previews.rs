//! The history sidebar can contain hundreds of results. Keep a small static
//! thumbnail for each recent row and fetch full media only for the workspace.
use super::{ui::is_video, video};
use crate::{Desktop, daemon::checked, panels::entries};
use anyhow::{Context as _, Result, ensure};
use gpui_kit::{Context, Image, ImageFormat};
use reqwest::Method;
use serde_json::Value;
use std::{
    collections::{HashSet, VecDeque},
    io::Cursor,
    sync::Arc,
    time::Duration,
};

const MAX_THUMBNAIL_LOADS: usize = 3;
const THUMBNAIL_EDGE: u32 = 96;
const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct PreviewCache<const CAPACITY: usize>(VecDeque<(String, Arc<Image>)>);

impl<const CAPACITY: usize> PreviewCache<CAPACITY> {
    pub(crate) fn get(&self, hash: &str) -> Option<&Arc<Image>> {
        self.0
            .iter()
            .find(|(id, _)| id == hash)
            .map(|(_, image)| image)
    }

    pub(crate) fn insert(&mut self, hash: String, image: Arc<Image>) {
        self.0.retain(|(id, _)| id != &hash);
        self.0.push_front((hash, image));
        self.0.truncate(CAPACITY);
    }
}

#[derive(Default)]
pub(crate) struct Previews {
    pub(crate) full: PreviewCache<16>,
    pub(super) loading: HashSet<String>,
    thumbnails: PreviewCache<96>,
    thumbnail_loading: HashSet<String>,
    // Do not turn a missing blob into a request loop on every redraw.
    pub(super) unavailable: HashSet<String>,
    video: Option<VideoPreview>,
}

struct VideoPreview {
    hash: String,
    task: tokio::task::AbortHandle,
}

impl Drop for VideoPreview {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) fn media_hash(item: &Value) -> Option<&str> {
    item["blob"]["sha256"]
        .as_str()
        .or_else(|| item["media_id"].as_str())
        .or_else(|| item["sha256"].as_str())
        .filter(|id| id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

pub(super) async fn read_image(mut response: reqwest::Response) -> Result<Vec<u8>> {
    ensure!(
        response
            .content_length()
            .is_none_or(|size| size <= MAX_IMAGE_BYTES as u64),
        "Preview exceeds 32 MB"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len().saturating_add(chunk.len()) <= MAX_IMAGE_BYTES,
            "Preview exceeds 32 MB"
        );
        bytes.extend_from_slice(&chunk);
    }
    ensure!(!bytes.is_empty(), "The image is empty");
    Ok(bytes)
}

fn preview_format(bytes: &[u8]) -> Result<ImageFormat> {
    Ok(match image::guess_format(bytes)? {
        image::ImageFormat::Png => ImageFormat::Png,
        image::ImageFormat::Jpeg => ImageFormat::Jpeg,
        image::ImageFormat::WebP => ImageFormat::Webp,
        image::ImageFormat::Gif => ImageFormat::Gif,
        _ => anyhow::bail!("Unsupported image format"),
    })
}

fn thumbnail(bytes: Vec<u8>) -> Result<Arc<Image>> {
    preview_format(&bytes)?;
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode()?;
    let mut png = Cursor::new(Vec::new());
    decoded
        .thumbnail(THUMBNAIL_EDGE, THUMBNAIL_EDGE)
        .write_to(&mut png, image::ImageFormat::Png)?;
    Ok(Arc::new(Image::from_bytes(
        ImageFormat::Png,
        png.into_inner(),
    )))
}

impl Desktop {
    pub(super) fn generation_thumbnail(&self, item: &Value) -> Option<Arc<Image>> {
        let hash = media_hash(item)?;
        let previews = &self.generation.previews;
        previews
            .thumbnails
            .get(hash)
            .or_else(|| previews.full.get(hash))
            .cloned()
    }

    /// Called by the virtual list when it measures a visible or nearby row.
    /// Finishing one request triggers another frame, which fills any free slots
    /// from the current viewport instead of a backlog of offscreen rows.
    pub(super) fn request_history_thumbnail(&mut self, source: usize, cx: &mut Context<Self>) {
        let Some(item) = entries(&self.panel["data"]).get(source) else {
            return;
        };
        let Some(hash) = media_hash(item) else { return };
        let previews = &mut self.generation.previews;
        if is_video(item)
            || previews.thumbnail_loading.len() >= MAX_THUMBNAIL_LOADS
            || previews.thumbnails.get(hash).is_some()
            || previews.full.get(hash).is_some()
            || previews.loading.contains(hash)
            || previews.unavailable.contains(hash)
            || previews.thumbnail_loading.contains(hash)
        {
            return;
        }
        let Some(api) = self.queue_client.as_ref().map(|client| client.api()) else {
            return;
        };
        let generation = self.connection_generation;
        let hash = hash.to_owned();
        previews.thumbnail_loading.insert(hash.clone());
        let path = format!("/api/v1/blobs/{hash}");
        let task = self.runtime.spawn(async move {
            let response = checked(
                api.request(Method::GET, &path)
                    .timeout(Duration::from_secs(30)),
            )
            .await?;
            let bytes = read_image(response).await?;
            tokio::task::spawn_blocking(move || thumbnail(bytes)).await?
        });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if view.connection_generation != generation {
                    return;
                }
                let previews = &mut view.generation.previews;
                previews.thumbnail_loading.remove(&hash);
                if let Ok(Ok(image)) = result {
                    previews.thumbnails.insert(hash, image);
                } else {
                    previews.unavailable.insert(hash);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn load_generation_image(&mut self, hash: &str, cx: &mut Context<Self>) {
        let previews = &mut self.generation.previews;
        if hash.len() != 64
            || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            || previews.full.get(hash).is_some()
            || previews.loading.contains(hash)
        {
            return;
        }
        let Some(api) = self.queue_client.as_ref().map(|client| client.api()) else {
            return;
        };
        let generation = self.connection_generation;
        let hash = hash.to_owned();
        previews.loading.insert(hash.clone());
        let path = format!("/api/v1/blobs/{hash}");
        let task = self.runtime.spawn(async move {
            let response = checked(
                api.request(Method::GET, &path)
                    .timeout(Duration::from_secs(90)),
            )
            .await?;
            let bytes = read_image(response).await?;
            anyhow::Ok(Arc::new(Image::from_bytes(preview_format(&bytes)?, bytes)))
        });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if view.connection_generation != generation {
                    return;
                }
                view.generation.previews.loading.remove(&hash);
                if let Ok(Ok(image)) = result {
                    view.generation.previews.full.insert(hash, image);
                } else if view.selected_generation_hash() == Some(&hash) {
                    view.generation.preview_error =
                        Some("Could not load this image. Try loading the preview again.".into());
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn selected_generation_hash(&self) -> Option<&str> {
        let id = self.generation.history_id.as_deref()?;
        let item = entries(&self.panel["data"])
            .iter()
            .find(|item| item["id"] == id)?;
        media_hash(item)
    }

    pub(crate) fn stop_video_preview(&mut self) {
        self.generation.previews.video = None;
    }

    pub(super) fn load_video_preview(&mut self, hash: &str, mime: &str, cx: &mut Context<Self>) {
        let previews = &mut self.generation.previews;
        if previews
            .video
            .as_ref()
            .is_some_and(|video| video.hash != hash)
        {
            previews.video = None;
        }
        let Some(ext @ ("mp4" | "webm")) = super::draft::extension_for_mime(mime) else {
            return;
        };
        if !self.generation.tools.preview_ready()
            || previews.full.get(hash).is_some()
            || previews.video.is_some()
            || self.video_player.as_ref().is_some_and(|(id, _)| id == hash)
        {
            return;
        }
        let Some(api) = self.queue_client.as_ref().map(|client| client.api()) else {
            return;
        };
        let generation = self.connection_generation;
        let hash = hash.to_owned();
        let path = format!("/api/v1/blobs/{hash}");
        let task = self.runtime.spawn(async move {
            let response = checked(
                api.request(Method::GET, &path)
                    .timeout(Duration::from_secs(60)),
            )
            .await?;
            let bytes = video::preview(response, ext).await?;
            anyhow::Ok(Arc::new(Image::from_bytes(ImageFormat::Gif, bytes)))
        });
        let handle = task.abort_handle();
        previews.video = Some(VideoPreview {
            hash: hash.clone(),
            task: handle.clone(),
        });
        cx.spawn(async move |view, cx| {
            let result = task.await.context("Video preview failed").and_then(|r| r);
            let _ = view.update(cx, |view, cx| {
                if view.connection_generation != generation
                    || view
                        .generation
                        .previews
                        .video
                        .as_ref()
                        .is_none_or(|video| video.task.id() != handle.id())
                {
                    return;
                }
                view.stop_video_preview();
                if view.selected_generation_hash() != Some(&hash) {
                    return;
                }
                match result {
                    Ok(image) => view.generation.previews.full.insert(hash, image),
                    Err(error) => view.generation.preview_error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_thumbnail_bounds_dimensions_and_keeps_original_aspect() {
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(640, 320)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let image = thumbnail(png.into_inner()).unwrap();
        let decoded = image::load_from_memory(&image.bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (96, 48));
        assert!(thumbnail(b"missing preview".to_vec()).is_err());
    }

    #[test]
    fn generation_preview_cache_replaces_items_and_bounds_retained_images() {
        let mut cache = PreviewCache::<2>::default();
        let image = Arc::new(Image::from_bytes(ImageFormat::Png, vec![1]));
        for id in ["one", "two", "one", "three"] {
            cache.insert(id.to_string(), image.clone());
        }
        assert!(cache.get("one").is_some());
        assert!(cache.get("two").is_none());
        assert!(cache.get("three").is_some());
        assert_eq!(Arc::strong_count(&image), 3);
    }

    #[cfg(not(sparkle))]
    #[gpui_kit::test]
    async fn generation_history_limits_previews_and_only_downloads_the_selected_video(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::{Page, interactions::in_workspace, session::QueueClient};
        use gpui_kit::test::TestWindowExt;
        use serde_json::json;

        in_workspace(cx, |view, requests, w, cx| {
            let id = |i: usize| format!("{i:064x}");
            view.update(cx, |v, cx| {
                v.page = Page::Generate;
                v.queue_client = Some(QueueClient::fixture(0, v.runtime.clone()));
                v.generation.tools.ffmpeg = true;
                let rows: Vec<_> = (0..200).map(|i| json!({
                    "id":i.to_string(),
                    "blob":{"sha256":id(i),"mime_type":if i < 2 {"video/mp4"} else {"image/png"}}
                })).collect();
                v.panel = json!({"data":rows});
                v.load_generation_previews(cx);
                v.generation.previews.unavailable.insert(id(2));
                assert!(v.generation.previews.video.is_none());
                assert!(v.generation.previews.loading.is_empty());
                cx.notify();
            });
            w.render_frame(cx);
            w.render_frame(cx);
            let previews = &view.read(cx).generation.previews;
            assert_eq!(previews.thumbnail_loading.len(), MAX_THUMBNAIL_LOADS);
            for i in [0, 1, 2, 199] {
                assert!(!previews.thumbnail_loading.contains(&id(i)));
            }
            assert!(previews.video.is_none());
            view.update(cx, |v, cx| {
                v.open_generation_history("1", w, cx);
                assert_eq!(v.generation.previews.video.as_ref().unwrap().hash, id(1));
                v.open_generation_history("199", w, cx);
                assert!(v.generation.previews.video.is_none());
                assert!(v.generation.previews.loading.contains(&id(199)));
                assert_eq!(v.generation.previews.loading.len(), 1);
            });
            assert!(requests.try_recv().is_err());
        })
        .await;
    }
}
