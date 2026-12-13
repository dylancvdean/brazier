use crate::workspace::video::{VideoSource, demuxer, executable};
use anyhow::{Context, Result, ensure};
use std::{
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command};

async fn download(mut response: reqwest::Response, ext: &str) -> Result<tempfile::TempPath> {
    demuxer(ext)?;
    tokio::time::timeout(Duration::from_secs(60), async {
        let (file, path) = tempfile::Builder::new().suffix(&format!(".{ext}")).tempfile()?.into_parts();
        let mut writer = tokio::fs::File::from_std(file);
        let mut remaining = 256 * 1024 * 1024usize;
        while let Some(chunk) = response.chunk().await? {
            remaining = remaining
                .checked_sub(chunk.len())
                .context("Video exceeds 256 MB. Save the original to play it.")?;
            writer.write_all(&chunk).await?;
        }
        writer.flush().await?;
        Ok::<_, anyhow::Error>(path)
    })
    .await
    .context("Video download timed out")?
}

pub(super) async fn source(response: reqwest::Response, ext: &str) -> Result<VideoSource> {
    VideoSource::downloaded(download(response, ext).await?)
}

pub(super) async fn preview(response: reqwest::Response, ext: &str) -> Result<Vec<u8>> {
    let path = download(response, ext).await?;
    tokio::time::timeout(Duration::from_secs(60), decode_preview(&path, ext))
        .await
        .context("Video preview timed out")?
}

async fn decode_preview(path: &Path, ext: &str) -> Result<Vec<u8>> {
    let output = Command::new(executable("ffmpeg"))
        .kill_on_drop(true)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-f",
            demuxer(ext)?,
            "-threads",
            "2",
            "-max_pixels",
            "16777216",
            "-i",
        ])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-an",
            "-vf",
            "fps=10,scale=480:270:force_original_aspect_ratio=decrease",
            "-frames:v",
            "60",
            "-f",
            "gif",
            "pipe:1",
        ])
        .stderr(Stdio::null())
        .output()
        .await
        .context("Video preview requires FFmpeg. You can still save the original.")?;
    ensure!(
        output.status.success() && output.stdout.starts_with(b"GIF89a"),
        "Cannot decode this video. Save the original to play it externally."
    );
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires FFmpeg"]
    async fn preview_both_containers() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for ext in ["mp4", "webm"] {
            let path = dir.path().join(format!("sample.{ext}"));
            let status = Command::new(executable("ffmpeg"))
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=640x360:duration=0.5",
                ])
                .arg(&path)
                .status()
                .await?;
            ensure!(status.success(), "Creating {ext} sample");
            let gif = decode_preview(&path, ext).await?;
            assert_eq!(&gif[6..10], &[224, 1, 14, 1]);
            assert_eq!(gif.windows(3).filter(|w| *w == [0x21, 0xf9, 4]).count(), 5);
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires FFmpeg and FFplay"]
    async fn play_both_containers_with_audio_seek_and_fullscreen() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for ext in ["mp4", "webm"] {
            let path = dir.path().join(format!("sample.{ext}"));
            let status = Command::new(executable("ffmpeg"))
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=320x180:duration=2",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:duration=2",
                ])
                .arg(&path)
                .status()
                .await?;
            ensure!(status.success(), "Creating {ext} sample");
            let mut command = crate::workspace::video::ffplay(&VideoSource::local(path)?, 1.);
            let status = tokio::time::timeout(
                Duration::from_secs(15),
                command
                    .env("SDL_VIDEODRIVER", "dummy")
                    .env("SDL_AUDIODRIVER", "dummy")
                    .env("SDL_RENDER_DRIVER", "software")
                    .arg("-fs")
                    .status(),
            )
            .await??;
            ensure!(
                status.success(),
                "Playing {ext} from one second in fullscreen"
            );
        }
        Ok(())
    }
}
