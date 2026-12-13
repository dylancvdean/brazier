//! Bound decoded memory to 60 frames of at most 480 × 270 pixels.
use anyhow::{Context, Result, ensure};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command};

pub(crate) fn executable(name: &str) -> PathBuf {
    #[cfg(target_os = "macos")]
    for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let path = Path::new(dir).join(name);
        if path.is_file() {
            return path;
        }
    }
    name.into()
}

pub(crate) fn decoder(path: &Path, demuxer: &str, start: f32) -> Command {
    let mut command = Command::new(executable("ffmpeg"));
    command
        .kill_on_drop(true)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-f",
            demuxer,
            "-threads",
            "2",
            "-max_pixels",
            "16777216",
            "-ss",
            &start.to_string(),
            "-i",
        ])
        .arg(path);
    command
}

async fn decode(path: &Path, ext: &str) -> Result<Vec<u8>> {
    let demuxer = match ext {
        "mp4" => "mov",
        "webm" => "matroska",
        _ => anyhow::bail!("Unsupported video format"),
    };
    let output = decoder(path, demuxer, 0.)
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
        .stderr(std::process::Stdio::null())
        .output()
        .await
        .context("Video preview requires FFmpeg. You can still save the original.")?;
    ensure!(
        output.status.success() && output.stdout.starts_with(b"GIF89a"),
        "Cannot decode this video. Save the original to play it externally."
    );
    Ok(output.stdout)
}

pub async fn preview(mut response: reqwest::Response, ext: &str) -> Result<Vec<u8>> {
    tokio::time::timeout(Duration::from_secs(60), async {
        // MP4 metadata may be at the end, so the decoder needs a seekable file.
        let (file, path) = tempfile::NamedTempFile::new()?.into_parts();
        let mut writer = tokio::fs::File::from_std(file);
        let mut remaining = 256 * 1024 * 1024usize;
        while let Some(chunk) = response.chunk().await? {
            remaining = remaining
                .checked_sub(chunk.len())
                .context("Video preview exceeds 256 MB")?;
            writer.write_all(&chunk).await?;
        }
        writer.flush().await?;
        drop(writer);
        decode(&path, ext).await
    })
    .await
    .context("Video preview timed out")?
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
            let gif = decode(&path, ext).await?;
            assert_eq!(&gif[6..10], &[224, 1, 14, 1]);
            assert_eq!(gif.windows(3).filter(|w| *w == [0x21, 0xf9, 4]).count(), 5);
        }
        Ok(())
    }
}
