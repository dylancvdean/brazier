use super::{draft, video};
use crate::daemon::Daemon;
use crate::daemon::checked;
use crate::session::text;
use crate::session::{Event, Job};
use crate::workspace::{Action, Page, get, post, save_download, save_to};
use anyhow::{Context, Result, ensure};
use futures::channel::mpsc::UnboundedSender;
use reqwest::Method;
use serde_json::Value;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

pub(crate) const HISTORY_PAGE_SIZE: usize = 24;

pub(crate) async fn visit(api: &Daemon, page: &Page) -> Result<Value> {
    Ok(match page {
        Page::Generate => {
            let history_path = format!("/api/v1/generate/history?limit={HISTORY_PAGE_SIZE}&offset=0");
            let (history, bundles, runtime, capabilities, models, profiles, hardware) = tokio::join!(
                get(api, &history_path),
                get(api, "/api/v1/models/sdcpp/catalog"),
                get(api, "/api/v1/runtime/settings"),
                get(api, "/api/v1/capabilities"),
                api.list("/v1/models"),
                get(api, "/api/v1/models/settings"),
                get(api, "/api/v1/hardware"),
            );
            let mut history = history?;
            history["bundles"] = bundles.unwrap_or_default()["data"].clone();
            history["runtime"] = runtime.unwrap_or_default();
            history["generation_interfaces"] =
                capabilities.unwrap_or_default()["features"]["generation_interfaces"].clone();
            if let Ok(models) = models {
                history["models"] = json!(models);
            }
            history["profiles"] = profiles
                .ok()
                .map(|mut value| value["models"].take())
                .unwrap_or_else(|| json!({}));
            history["hardware"] = hardware.unwrap_or_default();
            history
        }
        _ => Value::Null,
    })
}

pub(crate) async fn execute(
    api: &Daemon,
    action: Action,
    events: &UnboundedSender<Event>,
    jobs: &mut UnboundedReceiver<Job>,
    notice: &mut String,
) -> Result<Option<Page>> {
    use Action::*;
    let page = match action {
        Generate(kind, model, mut body, references) => {
            ensure!(
                matches!(kind.as_str(), "image" | "video"),
                "Invalid media type"
            );
            references.validate()?;
            let blobs = references.ready_blobs()?;
            draft::write_blobs(&mut body, blobs);
            if !model.is_empty() {
                body["model_id"] = json!(model);
            }
            let path = format!("/api/v1/generate/{kind}");
            let request_id = (kind == "video").then(uuid::Uuid::new_v4);
            if let Some(id) = request_id {
                body["request_id"] = json!(id);
            }
            let generate = post(api, &path, body);
            tokio::pin!(generate);
            tokio::select! {
                result = &mut generate => result?,
                stop = jobs.recv() => {
                    if matches!(stop, Some(Job::Stop)) {
                        cancel_generation(api, request_id).await?;
                    }
                    return Ok(None);
                }
            }
            Page::Generate
        }
        CancelGenerate => {
            cancel_generation(api, None).await?;
            return Ok(None);
        }
        DeleteGeneration(id) => {
            let id = crate::workspace::segment(&id)?;
            checked(
                api.request(Method::DELETE, &format!("/api/v1/generate/history/{id}")),
            )
            .await?;
            notice.clear();
            Page::Generate
        }
        OpenExternalVideo(ref blob) => {
            let hash = text(&blob["sha256"]);
            ensure!(
                hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                "Invalid blob"
            );
            let mime = blob["mime_type"]
                .as_str()
                .or_else(|| blob["media_type"].as_str())
                .unwrap_or_default();
            let ext = draft::extension_for_mime(mime).unwrap_or("bin");
            let download = checked(api.request(Method::GET, &format!("/api/v1/blobs/{hash}")));
            let response = tokio::select! {
                result = download => result?,
                _ = jobs.recv() => return Ok(None),
            };
            let source = tokio::select! {
                result = video::source(response, ext) => result?,
                _ = jobs.recv() => return Ok(None),
            };
            crate::workspace::video::open_external(source)?;
            return Ok(None);
        }
        Preview(ref blob) | PlayVideo(ref blob) | Save(ref blob, _) => {
            let hash = text(&blob["sha256"]);
            ensure!(
                hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                "Invalid blob"
            );
            let mime = blob["mime_type"]
                .as_str()
                .or_else(|| blob["media_type"].as_str())
                .unwrap_or_default();
            let ext = draft::extension_for_mime(mime).unwrap_or("bin");
            let download = checked(api.request(Method::GET, &format!("/api/v1/blobs/{hash}")));
            let mut response = tokio::select! {
                result = download => result?,
                _ = jobs.recv() => return Ok(None),
            };
            if matches!(action, PlayVideo(_)) {
                let source = tokio::select! {
                    result = video::source(response, ext) => result?,
                    _ = jobs.recv() => return Ok(None),
                };
                events.unbounded_send(Event::Video(hash, source))?;
                return Ok(None);
            }
            if matches!(action, Preview(_)) {
                use gpui_kit::{Image, ImageFormat};
                if matches!(ext, "mp4" | "webm") {
                    let bytes = tokio::select! {
                        result = video::preview(response, ext) => result?,
                        _ = jobs.recv() => return Ok(None),
                    };
                    events.unbounded_send(Event::Preview(
                        hash,
                        std::sync::Arc::new(Image::from_bytes(ImageFormat::Gif, bytes)),
                    ))?;
                    return Ok(None);
                }
                let format = match ext {
                    "png" => ImageFormat::Png,
                    "jpg" => ImageFormat::Jpeg,
                    "webp" => ImageFormat::Webp,
                    "gif" => ImageFormat::Gif,
                    _ => anyhow::bail!("Unsupported image format"),
                };
                let mut bytes = Vec::new();
                while let Some(chunk) = response.chunk().await? {
                    ensure!(
                        bytes.len() + chunk.len() <= 32 * 1024 * 1024,
                        "Preview exceeds 32 MB"
                    );
                    bytes.extend_from_slice(&chunk);
                }
                events.unbounded_send(Event::Preview(
                    hash,
                    std::sync::Arc::new(Image::from_bytes(format, bytes)),
                ))?;
                return Ok(None);
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                ensure!(
                    bytes.len() + chunk.len() <= 512 * 1024 * 1024,
                    "Output exceeds 512 MB"
                );
                bytes.extend_from_slice(&chunk);
            }
            let message = match action {
                Save(_, Some(path)) => save_to(&path, &bytes)?,
                Save(_, None) => save_download(&draft::output_filename(blob), &bytes)?,
                _ => unreachable!(),
            };
            *notice = message;
            Page::Generate
        }
        _ => unreachable!(),
    };
    Ok(Some(page))
}

/// Stop the caller's active generation. Video jobs are addressed by request
/// id, and the unscoped endpoint also stops any running or queued work for
/// this user so no job is left behind.
async fn cancel_generation(api: &Daemon, request_id: Option<uuid::Uuid>) -> Result<()> {
    if let Some(id) = request_id {
        let _: Value = checked(
            api.request(Method::POST, "/api/v1/generate/cancel")
                .json(&json!({"request_id": id})),
        )
        .await?
        .json()
        .await?;
    }
    let _: Value = checked(
        api.request(Method::POST, "/api/v1/generate/cancel")
            .json(&json!({})),
    )
    .await?
    .json()
    .await
    .context("Could not confirm generation cancellation")?;
    Ok(())
}
