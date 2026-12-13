use crate::daemon::Daemon;
use crate::session::{Event, Job};
use crate::workspace::{Action, Page};
use anyhow::{Result, ensure};
use futures::channel::mpsc::UnboundedSender;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;
use crate::workspace::{get, post, save, video};
use crate::daemon::checked;
use crate::session::text;
use reqwest::Method;
use serde_json::json;

pub(crate) async fn visit(api: &Daemon, page: &Page) -> Result<Value> {
    Ok(match page {
        Page::Generate => get(api, "/api/v1/generate/history").await?,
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
        Generate(kind, model, mut body, reference) => {
            ensure!(
                matches!(kind.as_str(), "image" | "video"),
                "Invalid media type"
            );
            if let Some(file) = reference {
                ensure!(
                    mime_guess::from_path(&file)
                        .first()
                        .is_some_and(|m| m.type_() == "image"),
                    "Choose an image file"
                );
                let options = crate::session::Options {
                    files: vec![file],
                    ..Default::default()
                };
                let parts = crate::session::user_content(api, &options, "", &model).await?;
                body["init_image_blob"] = parts[0]["brazier_blob"]["sha256"].clone();
            }
            if !model.is_empty() {
                body["model_id"] = json!(model)
            }
            let path = format!("/api/v1/generate/{kind}");
            tokio::select! {
                result=post(api,&path,body)=>result?,
                stop=jobs.recv()=>if matches!(stop,Some(Job::Stop)){post(api,"/api/v1/generate/cancel",json!({})).await?;}
            }
            Page::Generate
        }
        Preview(ref blob) | Save(ref blob) => {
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
