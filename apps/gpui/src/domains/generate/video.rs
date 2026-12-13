use anyhow::{Context, Result, ensure};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command};

fn executable(name: &str) -> PathBuf {
    #[cfg(target_os = "macos")]
    for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let path = Path::new(dir).join(name);
        if path.is_file() {
            return path;
        }
    }
    name.into()
}

fn demuxer(ext: &str) -> Result<&'static str> {
    Ok(match ext {
        "mp4" => "mov",
        "webm" => "matroska",
        _ => anyhow::bail!("Unsupported video format"),
    })
}

fn player(path: &Path, ext: &str) -> Result<Command> {
    let mut command = Command::new(executable("ffplay"));
    command
        .kill_on_drop(true)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file",
            "-f",
            demuxer(ext)?,
            "-threads",
            "2",
            "-max_pixels",
            "16777216",
            "-seek_interval",
            "5",
            "-autoexit",
            "-window_title",
            "Brazier video · Space: pause · Arrows: seek · M: mute · F: fullscreen",
            "-i",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

async fn download(mut response: reqwest::Response) -> Result<tempfile::TempPath> {
    tokio::time::timeout(Duration::from_secs(60), async {
        let (file, path) = tempfile::NamedTempFile::new()?.into_parts();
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

pub(super) async fn play(response: reqwest::Response, ext: &str) -> Result<()> {
    let path = download(response).await?;
    let mut process = player(&path, ext)?.spawn().context(
        "Video playback requires FFplay (part of FFmpeg). You can still save the original.",
    )?;
    // Catch startup failures without blocking the workspace for the whole movie.
    match tokio::time::timeout(Duration::from_millis(300), process.wait()).await {
        Ok(status) => ensure!(status?.success(), "Could not open the video player"),
        Err(_) => {
            tokio::spawn(async move {
                let _ = process.wait().await;
                drop(path);
            });
        }
    }
    Ok(())
}

pub(super) async fn preview(response: reqwest::Response, ext: &str) -> Result<Vec<u8>> {
    let path = download(response).await?;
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
            let mut command = player(&path, ext)?;
            let status = tokio::time::timeout(
                Duration::from_secs(15),
                command
                    .env("SDL_VIDEODRIVER", "dummy")
                    .env("SDL_AUDIODRIVER", "dummy")
                    .env("SDL_RENDER_DRIVER", "software")
                    .args(["-ss", "1", "-fs"])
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
