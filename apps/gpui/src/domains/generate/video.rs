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

fn player(path: &Path, ext: &str) -> Result<Command> {
    let demuxer = match ext {
        "mp4" => "mov",
        "webm" => "matroska",
        _ => anyhow::bail!("Unsupported video format"),
    };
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
            demuxer,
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

pub(super) async fn play(mut response: reqwest::Response, ext: &str) -> Result<()> {
    let path = tokio::time::timeout(Duration::from_secs(60), async {
        let (file, path) = tempfile::NamedTempFile::new()?.into_parts();
        let mut writer = tokio::fs::File::from_std(file);
        let mut remaining = 256 * 1024 * 1024usize;
        while let Some(chunk) = response.chunk().await? {
            remaining = remaining
                .checked_sub(chunk.len())
                .context("Video playback exceeds 256 MB. Save the original to play it.")?;
            writer.write_all(&chunk).await?;
        }
        writer.flush().await?;
        Ok::<_, anyhow::Error>(path)
    })
    .await
    .context("Video download timed out")??;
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

#[cfg(test)]
mod tests {
    use super::*;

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
