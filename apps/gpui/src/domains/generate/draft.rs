use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    First,
    Last,
    Image,
    Video,
    Audio,
    Soundtrack(usize),
}

impl Input {
    pub(super) fn label(self, video: bool) -> &'static str {
        match self {
            Self::First if video => "First frame",
            Self::First => "Starting image",
            Self::Last => "Last frame",
            Self::Image => "Reference images",
            Self::Video => "Reference videos",
            Self::Audio => "Reference audio",
            Self::Soundtrack(_) => "Soundtrack",
        }
    }

    pub(super) fn multiple(self) -> bool {
        matches!(self, Self::Image | Self::Video | Self::Audio)
    }

    pub(super) fn mime(self, path: &Path) -> Result<(String, usize)> {
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        let (expected, limit) = match self {
            Self::First | Self::Last | Self::Image => ("image", 10),
            Self::Video => ("video", 50),
            Self::Audio | Self::Soundtrack(_) => ("audio", 20),
        };
        ensure!(
            mime.type_() == expected,
            "Choose a {expected} file for {}",
            self.label(true)
        );
        Ok((mime.to_string(), limit * 1024 * 1024))
    }
}

pub(super) fn inputs(video: bool, bundle: &Value, model: &Value) -> &'static [Input] {
    use Input::*;
    if video {
        match model["conditioning"]
            .as_str()
            .or_else(|| bundle["conditioning"].as_str())
        {
            Some("init_image") => &[First],
            Some("first_last_frame") => &[First, Last],
            Some("references") => &[Image, Video, Audio],
            _ => &[],
        }
    } else if model["supports_init_image"]
        .as_bool()
        .or_else(|| bundle["supports_init_image"].as_bool())
        == Some(true)
    {
        &[First]
    } else {
        &[]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UploadStatus {
    Pending,
    Uploading,
    Ready,
    Failed(String),
}

#[derive(Clone, Debug)]
pub(crate) struct Attachment {
    pub(super) id: u64,
    pub(super) input: Input,
    pub(super) path: PathBuf,
    pub(super) filename: String,
    pub(super) mime: String,
    pub(super) size_bytes: u64,
    pub(super) lease: String,
    pub(super) status: UploadStatus,
    pub(super) sha256: Option<String>,
}

#[derive(Default)]
pub(crate) struct Prepared {
    pub(super) added: Vec<Attachment>,
    pub(super) removed: Vec<Attachment>,
}

#[derive(Clone, Default)]
pub(crate) struct References(Vec<Attachment>);

impl References {
    pub(super) fn get(&self, input: Input) -> impl Iterator<Item = &PathBuf> {
        self.0
            .iter()
            .filter_map(move |item| (item.input == input).then_some(&item.path))
    }

    pub(super) fn attachments(&self) -> impl Iterator<Item = &Attachment> {
        self.0.iter()
    }

    fn slot_attachments(&self, input: Input) -> impl Iterator<Item = &Attachment> {
        self.0.iter().filter(move |item| item.input == input)
    }

    /// Validate and add references before uploading them. Replacing a
    /// single-file slot returns the replaced attachment so its draft blob can
    /// be released.
    pub(super) fn prepare(
        &mut self,
        input: Input,
        paths: Vec<PathBuf>,
        next_id: &mut u64,
    ) -> Result<Prepared> {
        let mut draft = self.clone();
        let mut removed = Vec::new();
        if !input.multiple() {
            let mut kept = Vec::with_capacity(draft.0.len());
            for item in draft.0.drain(..) {
                if item.input == input {
                    removed.push(item);
                } else {
                    kept.push(item);
                }
            }
            draft.0 = kept;
        }
        let mut added = Vec::new();
        for path in paths {
            if draft
                .get(input)
                .chain(added.iter().map(|item: &Attachment| &item.path))
                .any(|other| *other == path)
            {
                continue;
            }
            let (mime, limit) = input.mime(&path)?;
            let metadata = std::fs::metadata(&path)
                .with_context(|| format!("Could not read {}", path.display()))?;
            ensure!(metadata.is_file(), "Choose a file for {}", input.label(true));
            let size_bytes = metadata.len();
            ensure!(
                size_bytes > 0,
                "{} is empty. Choose a file up to {} MB",
                filename_of(&path),
                limit / 1024 / 1024
            );
            ensure!(
                size_bytes <= limit as u64,
                "{} exceeds the {} MB limit for {}",
                filename_of(&path),
                limit / 1024 / 1024,
                input.label(true)
            );
            let id = *next_id;
            *next_id = next_id.wrapping_add(1);
            let attachment = Attachment {
                id,
                input,
                filename: filename_of(&path),
                path,
                mime,
                size_bytes,
                lease: uuid::Uuid::new_v4().to_string(),
                status: UploadStatus::Pending,
                sha256: None,
            };
            draft.0.push(attachment.clone());
            added.push(attachment);
        }
        draft.validate()?;
        *self = draft;
        Ok(Prepared { added, removed })
    }

    /// Synchronous test/library path used by validation tests. Production
    /// attachment selection uses [`Self::prepare`] and uploads each file.
    #[cfg(test)]
    pub(super) fn attach(&mut self, input: Input, paths: Vec<PathBuf>) -> Result<()> {
        let mut draft = self.clone();
        if !input.multiple() {
            draft.0.retain(|item| item.input != input);
        }
        let mut next_id = self.0.iter().map(|item| item.id).max().unwrap_or(0) + 1;
        for path in paths {
            input.mime(&path)?;
            if !draft.get(input).any(|other| *other == path) {
                let filename = filename_of(&path);
                let sha256 = path.display().to_string();
                let id = next_id;
                next_id += 1;
                draft.0.push(Attachment {
                    id,
                    input,
                    filename,
                    path,
                    mime: String::new(),
                    size_bytes: 0,
                    lease: uuid::Uuid::new_v4().to_string(),
                    status: UploadStatus::Ready,
                    sha256: Some(sha256),
                });
            }
        }
        draft.validate()?;
        *self = draft;
        Ok(())
    }

    pub(super) fn expects_upload(&self, id: u64, lease: &str) -> bool {
        self.0.iter().any(|item| {
            item.id == id && item.lease == lease && matches!(item.status, UploadStatus::Uploading)
        })
    }

    pub(super) fn upload_blocker(&self) -> Option<&'static str> {
        if self
            .0
            .iter()
            .any(|item| matches!(item.status, UploadStatus::Failed(_)))
        {
            Some("Remove or replace failed uploads.")
        } else if self
            .0
            .iter()
            .any(|item| !matches!(item.status, UploadStatus::Ready))
        {
            Some("Waiting for uploads to finish…")
        } else {
            None
        }
    }

    pub(super) fn mark_uploading(&mut self, id: u64) {
        if let Some(item) = self.0.iter_mut().find(|item| item.id == id) {
            item.status = UploadStatus::Uploading;
        }
    }

    pub(super) fn mark_ready(&mut self, id: u64, sha256: String) {
        if let Some(item) = self.0.iter_mut().find(|item| item.id == id) {
            item.status = UploadStatus::Ready;
            item.sha256 = Some(sha256);
        }
    }

    pub(super) fn mark_failed(&mut self, id: u64, error: String) {
        if let Some(item) = self.0.iter_mut().find(|item| item.id == id) {
            item.status = UploadStatus::Failed(error);
        }
    }

    pub(super) fn remove(&mut self, input: Input, index: usize) -> Vec<Attachment> {
        let mut removed = Vec::new();
        if let Some((offset, _)) = self
            .0
            .iter()
            .enumerate()
            .filter(|(_, item)| item.input == input)
            .nth(index)
        {
            removed.push(self.0.remove(offset));
            if input == Input::Video {
                self.0.retain_mut(|item| {
                    if let Input::Soundtrack(video) = item.input {
                        if video == index {
                            removed.push(item.clone());
                            return false;
                        }
                        item.input = Input::Soundtrack(video - usize::from(video > index));
                    }
                    true
                });
            }
            if let Input::Soundtrack(video) = input {
                let mut kept = Vec::with_capacity(self.0.len());
                for item in self.0.drain(..) {
                    if matches!(item.input, Input::Soundtrack(n) if n > video) {
                        removed.push(item);
                    } else {
                        kept.push(item);
                    }
                }
                self.0 = kept;
            }
        }
        removed
    }

    pub(super) fn remove_unsupported(&mut self, inputs: &[Input]) -> Vec<Attachment> {
        let mut removed = Vec::new();
        let mut kept = Vec::with_capacity(self.0.len());
        for item in self.0.drain(..) {
            if accepts(inputs, item.input) {
                kept.push(item);
            } else {
                removed.push(item);
            }
        }
        self.0 = kept;
        removed
    }

    pub(super) fn remove_ids(&mut self, ids: &[u64]) -> Vec<Attachment> {
        let mut removed = Vec::new();
        let mut kept = Vec::with_capacity(self.0.len());
        for item in self.0.drain(..) {
            if ids.contains(&item.id) {
                removed.push(item);
            } else {
                kept.push(item);
            }
        }
        self.0 = kept;
        removed
    }

    pub(crate) fn clear(&mut self) -> Vec<Attachment> {
        std::mem::take(&mut self.0)
    }

    pub(super) fn validate(&self) -> Result<()> {
        let video_count = self.slot_attachments(Input::Video).count();
        ensure!(
            self.slot_attachments(Input::Image).count() <= 9,
            "Select up to 9 reference images"
        );
        ensure!(video_count <= 3, "Select up to 3 reference videos");
        let mut soundtracks = 0;
        for item in &self.0 {
            if let Input::Soundtrack(video) = item.input {
                ensure!(
                    video < video_count
                        && (0..video)
                            .all(|n| self.slot_attachments(Input::Soundtrack(n)).next().is_some()),
                    "Add soundtracks to earlier reference videos first"
                );
                soundtracks += 1;
            }
        }
        ensure!(
            self.slot_attachments(Input::Audio).count() + soundtracks <= 3,
            "Select up to 3 audio clips including soundtracks"
        );
        ensure!(self.0.len() <= 12, "Select up to 12 reference files");
        Ok(())
    }

    pub(super) fn ready_blobs(&self) -> Result<Vec<(Input, String)>> {
        self.validate()?;
        let mut blobs = Vec::with_capacity(self.0.len());
        for item in &self.0 {
            match &item.status {
                UploadStatus::Ready => {
                    let hash = item
                        .sha256
                        .as_deref()
                        .context("Attachment upload did not return a blob identifier")?;
                    blobs.push((item.input, hash.to_owned()));
                }
                UploadStatus::Pending | UploadStatus::Uploading => {
                    anyhow::bail!("Wait for {} to finish uploading", item.filename)
                }
                UploadStatus::Failed(error) => {
                    anyhow::bail!("{} failed to upload: {error}", item.filename)
                }
            }
        }
        Ok(blobs)
    }

    #[cfg(test)]
    pub(super) fn files(&self) -> impl Iterator<Item = (Input, &Path)> {
        self.0
            .iter()
            .map(|item| (item.input, item.path.as_path()))
    }

    pub(super) fn allowed(&self, inputs: &[Input]) -> bool {
        self.0.iter().all(|item| accepts(inputs, item.input))
    }
}

fn accepts(inputs: &[Input], slot: Input) -> bool {
    inputs.contains(&slot) || matches!(slot, Input::Soundtrack(_) if inputs.contains(&Input::Video))
}

fn filename_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

pub(super) fn write_blobs(body: &mut Value, mut blobs: Vec<(Input, String)>) {
    blobs.sort_by_key(|(slot, _)| match slot {
        Input::Soundtrack(index) => *index,
        _ => 0,
    });
    for (input, field, array) in [
        (Input::First, "init_image_blob", false),
        (Input::Last, "end_image_blob", false),
        (Input::Image, "ref_image_blobs", true),
        (Input::Video, "ref_video_blobs", true),
        (Input::Audio, "ref_audio_blobs", true),
        (Input::Soundtrack(0), "ref_video_audio_blobs", true),
    ] {
        let matches = |slot| {
            slot == input || matches!((input, slot), (Input::Soundtrack(_), Input::Soundtrack(_)))
        };
        let hashes: Vec<_> = blobs
            .iter()
            .filter_map(|(slot, hash)| matches(*slot).then_some(hash))
            .collect();
        if let Some(first) = hashes.first() {
            body[field] = if array { json!(hashes) } else { json!(first) };
        }
    }
}

pub(super) fn random_seed() -> i64 {
    (uuid::Uuid::new_v4().as_u128() % 2_147_483_647) as i64
}

pub(super) fn seed(raw: &str, locked: bool, fallback: impl FnOnce() -> i64) -> Result<Option<i64>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(locked.then(fallback));
    }
    let seed = raw
        .parse::<i64>()
        .map_err(|_| anyhow::anyhow!("Enter a whole number for the seed"))?;
    ensure!(
        seed >= 0,
        "Use a nonnegative seed, or leave it blank for random"
    );
    Ok(Some(seed))
}

pub(super) fn extension_for_mime(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        _ => return None,
    })
}

fn extension_matches(ext: &str, mime: &str) -> bool {
    match (ext.to_ascii_lowercase().as_str(), extension_for_mime(mime)) {
        (_, None) => true,
        ("jpg" | "jpeg", Some("jpg")) => true,
        (ext, Some(expected)) => ext == expected,
    }
}

pub(super) fn sanitize_filename(name: &str) -> String {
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
        "generated".into()
    } else {
        sanitized.into()
    }
}

/// Suggested download filename for an output blob, preferring the original
/// filename recorded by the host and guaranteeing an extension that matches
/// the media MIME type.
pub(super) fn output_filename(blob: &Value) -> String {
    let mime = blob["mime_type"]
        .as_str()
        .or_else(|| blob["media_type"].as_str())
        .unwrap_or_default();
    let original = ["original_filename", "filename", "original_name", "name"]
        .into_iter()
        .find_map(|key| blob[key].as_str())
        .unwrap_or_default();
    let name = sanitize_filename(original);
    let ext = extension_for_mime(mime);
    let Some(ext) = ext else {
        return name;
    };
    match Path::new(&name).extension().and_then(|value| value.to_str()) {
        Some(existing) if extension_matches(existing, mime) => name,
        Some(_) => {
            let stem = Path::new(&name)
                .file_stem()
                .and_then(|value| value.to_str())
                .filter(|value| !value.is_empty())
                .unwrap_or("generated");
            format!("{stem}.{ext}")
        }
        None => format!("{name}.{ext}"),
    }
}

pub(super) fn with_extension(mut path: PathBuf, mime: &str) -> PathBuf {
    let has_ext = path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| !value.is_empty());
    if !has_ext
        && let Some(ext) = extension_for_mime(mime)
    {
        let mut name = path
            .file_name()
            .map(|value| value.to_os_string())
            .unwrap_or_default();
        name.push(".");
        name.push(ext);
        path.set_file_name(name);
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions_are_model_capabilities() {
        let inputs = |video, bundle: &Value| super::inputs(video, bundle, &Value::Null);
        assert!(inputs(true, &json!({})).is_empty());
        assert!(inputs(true, &json!({"conditioning":"text"})).is_empty());
        assert_eq!(
            inputs(true, &json!({"conditioning":"init_image"})),
            &[Input::First]
        );
        assert_eq!(
            inputs(true, &json!({"conditioning":"first_last_frame"})),
            &[Input::First, Input::Last]
        );
        assert_eq!(
            inputs(true, &json!({"conditioning":"references"})),
            &[Input::Image, Input::Video, Input::Audio]
        );
        assert!(inputs(false, &json!({"supports_init_image":false})).is_empty());
        assert!(inputs(false, &Value::Null).is_empty());
        assert_eq!(
            inputs(false, &json!({"supports_init_image":true})),
            &[Input::First]
        );
        assert_eq!(
            super::inputs(false, &Value::Null, &json!({"supports_init_image":true})),
            &[Input::First]
        );
        assert_eq!(
            super::inputs(
                true,
                &Value::Null,
                &json!({"conditioning":"first_last_frame"})
            ),
            &[Input::First, Input::Last],
        );
    }

    #[test]
    fn validates_reference_types_limits_order_and_mapping() -> Result<()> {
        let mut refs = References::default();
        assert!(refs.attach(Input::Last, vec!["wrong.wav".into()]).is_err());
        refs.attach(Input::Image, vec!["one.png".into(), "two.jpg".into()])?;
        refs.attach(Input::Video, vec!["one.mp4".into(), "two.webm".into()])?;
        assert!(
            refs.attach(Input::Soundtrack(1), vec!["two.wav".into()])
                .is_err()
        );
        refs.attach(Input::Soundtrack(0), vec!["one.wav".into()])?;
        refs.attach(Input::Soundtrack(1), vec!["two.wav".into()])?;
        refs.attach(Input::Audio, vec!["three.mp3".into()])?;
        assert!(refs.attach(Input::Audio, vec!["four.wav".into()]).is_err());
        assert!(!refs.allowed(&[Input::First, Input::Last]));
        assert!(refs.allowed(&[Input::Image, Input::Video, Input::Audio]));
        let mut body = json!({});
        let blobs = refs
            .files()
            .map(|(slot, path)| (slot, path.display().to_string()))
            .collect();
        write_blobs(&mut body, blobs);
        assert_eq!(body["ref_image_blobs"], json!(["one.png", "two.jpg"]));
        assert_eq!(body["ref_video_blobs"], json!(["one.mp4", "two.webm"]));
        assert_eq!(body["ref_video_audio_blobs"], json!(["one.wav", "two.wav"]));
        assert_eq!(body["ref_audio_blobs"], json!(["three.mp3"]));
        let removed = refs.remove(Input::Video, 0);
        assert_eq!(removed.len(), 2);
        assert_eq!(
            refs.get(Input::Soundtrack(0)).next().unwrap(),
            Path::new("two.wav")
        );
        refs.remove_unsupported(&[Input::Image]);
        assert!(refs.allowed(&[Input::Image]));
        refs.validate()?;
        assert_eq!(refs.files().count(), 2);
        Ok(())
    }

    #[test]
    fn locked_seed_stays_reproducible_and_random_seed_is_optional() -> Result<()> {
        assert_eq!(seed("", false, || panic!("unlocked"))?, None);
        let locked = seed("", true, || 123)?.unwrap().to_string();
        assert_eq!(seed(&locked, true, || panic!("locked"))?, Some(123));
        assert_eq!(
            seed("9007199254740993", false, || 0)?,
            Some(9007199254740993)
        );
        assert!(seed("1.5", true, || 0).is_err());
        assert!(seed("-1", true, || 0).is_err());
        Ok(())
    }

    #[test]
    fn prepare_validates_files_uploads_and_removes_cleanly() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let png = dir.path().join("small.png");
        std::fs::write(&png, b"not really an image")?;
        let wrong = dir.path().join("wrong.wav");
        std::fs::write(&wrong, b"audio")?;
        let empty = dir.path().join("empty.png");
        std::fs::write(&empty, b"")?;
        let huge = dir.path().join("huge.png");
        std::fs::File::create(&huge)?.set_len(10 * 1024 * 1024 + 1)?;
        let mut refs = References::default();
        let mut next_id = 1;
        assert!(refs.prepare(Input::First, vec![wrong], &mut next_id).is_err());
        assert!(refs.prepare(Input::First, vec![empty], &mut next_id).is_err());
        assert!(refs.prepare(Input::First, vec![huge], &mut next_id).is_err());
        assert_eq!(next_id, 1);
        let prepared = refs.prepare(Input::First, vec![png.clone()], &mut next_id)?;
        assert_eq!(prepared.added.len(), 1);
        assert!(next_id == 2);
        let id = prepared.added[0].id;
        assert!(matches!(prepared.added[0].status, UploadStatus::Pending));
        assert!(refs.ready_blobs().is_err());
        let lease = &prepared.added[0].lease;
        assert!(refs.upload_blocker().is_some());
        refs.mark_uploading(id);
        assert!(refs.expects_upload(id, lease));
        assert!(!refs.expects_upload(id, "other-lease"));
        assert!(matches!(
            refs.attachments().next().unwrap().status,
            UploadStatus::Uploading
        ));
        refs.mark_ready(id, "a".repeat(64));
        assert!(!refs.expects_upload(id, lease));
        assert!(refs.upload_blocker().is_none());
        let blobs = refs.ready_blobs()?;
        assert_eq!(blobs.len(), 1);
        assert_eq!(blobs[0].1, "a".repeat(64));
        let replaced = refs.prepare(
            Input::First,
            vec![{
                let second = dir.path().join("second.png");
                std::fs::write(&second, b"another image")?;
                second
            }],
            &mut next_id,
        )?;
        assert_eq!(replaced.removed.len(), 1);
        assert_eq!(replaced.added.len(), 1);
        let next = &replaced.added[0];
        refs.mark_uploading(next.id);
        assert!(refs.expects_upload(next.id, &next.lease));
        let removed = refs.remove(Input::First, 0);
        assert!(!refs.expects_upload(next.id, &next.lease));
        assert!(refs.upload_blocker().is_none());
        assert_eq!(removed.len(), 1);
        assert!(refs.clear().is_empty());
        Ok(())
    }

    #[test]
    fn output_filenames_prefer_original_and_fix_extensions() {
        assert_eq!(
            output_filename(&json!({"mime_type":"image/png","original_filename":"sunset.png"})),
            "sunset.png"
        );
        assert_eq!(
            output_filename(&json!({"mime_type":"video/mp4","original_filename":"clip"})),
            "clip.mp4"
        );
        assert_eq!(
            output_filename(&json!({"mime_type":"video/webm","filename":"../take.png"})),
            "take.webm"
        );
        assert_eq!(
            output_filename(&json!({"mime_type":"image/jpeg","original_name":"photo.jpeg"})),
            "photo.jpeg"
        );
        assert_eq!(
            output_filename(&json!({"mime_type":"image/png"})),
            "generated.png"
        );
    }
}
