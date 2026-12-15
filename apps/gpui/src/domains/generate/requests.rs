use super::{draft, video};
use crate::daemon::Daemon;
use crate::daemon::checked;
use crate::session::text;
use crate::session::{Event, Job};
use crate::workspace::{Action, Page, get, post, save};
use anyhow::{Context, Result, ensure};
use base64::Engine;
use futures::channel::mpsc::UnboundedSender;
use reqwest::Method;
use serde_json::Value;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

pub(crate) async fn visit(api: &Daemon, page: &Page) -> Result<Value> {
    Ok(match page {
        Page::Generate => {
            let (history, bundles, runtime, capabilities, models, profiles, hardware) = tokio::join!(
                get(api, "/api/v1/generate/history"),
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
            let lease = uuid::Uuid::new_v4().to_string();
            let uploads =
                async {
                    let mut blobs = Vec::new();
                    for (slot, path) in references.files() {
                        let (mime, limit) = slot.mime(path)?;
                        let filename = path
                            .file_name()
                            .context("Missing file name")?
                            .to_string_lossy();
                        let meta = tokio::fs::metadata(path).await?;
                        ensure!(
                            meta.is_file() && meta.len() <= limit as u64,
                            "{filename} must be a file up to {} MB",
                            limit / 1024 / 1024
                        );
                        use tokio::io::AsyncReadExt as _;
                        let mut bytes = Vec::new();
                        tokio::fs::File::open(path)
                            .await?
                            .take(limit as u64 + 1)
                            .read_to_end(&mut bytes)
                            .await?;
                        ensure!(
                            bytes.len() <= limit,
                            "{filename} exceeds the reference size limit"
                        );
                        let blob = checked(api.request(Method::POST, "/api/v1/blobs").json(&json!({
                        "filename": filename, "mime_type": mime, "draft_id": lease,
                        "data_base64": base64::engine::general_purpose::STANDARD.encode(bytes),
                    }))).await?.json::<Value>().await?;
                        let hash = blob["sha256"]
                            .as_str()
                            .context("Host returned an invalid reference")?;
                        blobs.push((slot, hash.to_owned()));
                    }
                    Ok::<_, anyhow::Error>(blobs)
                };
            let result = async {
                let blobs = tokio::select! {
                    result = uploads => result?,
                    _ = jobs.recv() => return Ok(()),
                };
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
                    result = &mut generate => result,
                    stop = jobs.recv() => {
                        if matches!(stop, Some(Job::Stop)) {
                            if let Some(id) = request_id {
                                return tokio::select! {
                                    biased;
                                    result = cancel_video(api, id) => result,
                                    result = &mut generate => result,
                                };
                            }
                            post(api, "/api/v1/generate/cancel", json!({})).await?;
                        }
                        Ok(())
                    }
                }
            }
            .await;
            if references.files().next().is_some() {
                let _ =
                    checked(api.request(Method::DELETE, &format!("/api/v1/blobs/drafts/{lease}")))
                        .await;
            }
            result?;
            Page::Generate
        }
        CancelGenerate => {
            post(api, "/api/v1/generate/cancel", json!({})).await?;
            return Ok(None);
        }
        Preview(ref blob) | PlayVideo(ref blob) | Save(ref blob) => {
            let hash = text(&blob["sha256"]);
            ensure!(
                hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                "Invalid blob"
            );
            let ext = match blob["mime_type"].as_str() {
                Some("image/png") => "png",
                Some("image/jpeg") => "jpg",
                Some("image/webp") => "webp",
                Some("video/mp4") => "mp4",
                Some("video/webm") => "webm",
                _ => "bin",
            };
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
            let bytes = response.bytes().await?;
            *notice = save(&format!("output.{ext}"), &bytes)?;
            Page::Generate
        }
        _ => unreachable!(),
    };
    Ok(Some(page))
}

async fn cancel_video(api: &Daemon, id: uuid::Uuid) -> Result<()> {
    let retry = async {
        loop {
            let result: Value = checked(api.request(Method::POST, "/api/v1/generate/cancel")
                .json(&json!({"request_id": id})))
                .await?.json().await?;
            if result["cancelled"] == true {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(3), retry)
        .await.context("The host did not confirm video cancellation; generation may still finish")?
}
