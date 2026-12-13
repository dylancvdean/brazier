use anyhow::{Result, ensure};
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

#[derive(Clone, Default)]
pub(crate) struct References(Vec<(Input, PathBuf)>);

impl References {
    pub(super) fn get(&self, input: Input) -> impl Iterator<Item = &PathBuf> {
        self.0
            .iter()
            .filter_map(move |(slot, path)| (*slot == input).then_some(path))
    }

    pub(super) fn attach(&mut self, input: Input, paths: Vec<PathBuf>) -> Result<()> {
        let mut draft = self.clone();
        if !input.multiple() {
            draft.0.retain(|(slot, _)| *slot != input);
        }
        for path in paths {
            input.mime(&path)?;
            if !draft.get(input).any(|other| *other == path) {
                draft.0.push((input, path));
            }
        }
        draft.validate()?;
        *self = draft;
        Ok(())
    }

    pub(super) fn remove(&mut self, input: Input, index: usize) {
        if let Some((offset, _)) = self
            .0
            .iter()
            .enumerate()
            .filter(|(_, (slot, _))| *slot == input)
            .nth(index)
        {
            self.0.remove(offset);
            if input == Input::Video {
                self.0.retain_mut(|(slot, _)| {
                    if let Input::Soundtrack(video) = slot {
                        if *video == index {
                            return false;
                        }
                        *video -= usize::from(*video > index);
                    }
                    true
                });
            }
            if let Input::Soundtrack(video) = input {
                self.0
                    .retain(|(slot, _)| !matches!(slot, Input::Soundtrack(n) if *n > video));
            }
        }
    }

    pub(super) fn validate(&self) -> Result<()> {
        let video_count = self.get(Input::Video).count();
        ensure!(
            self.get(Input::Image).count() <= 9,
            "Select up to 9 reference images"
        );
        ensure!(video_count <= 3, "Select up to 3 reference videos");
        let mut soundtracks = 0;
        for (input, _) in &self.0 {
            if let Input::Soundtrack(video) = *input {
                ensure!(
                    video < video_count
                        && (0..video).all(|n| self.get(Input::Soundtrack(n)).next().is_some()),
                    "Add soundtracks to earlier reference videos first"
                );
                soundtracks += 1;
            }
        }
        ensure!(
            self.get(Input::Audio).count() + soundtracks <= 3,
            "Select up to 3 audio clips including soundtracks"
        );
        ensure!(self.0.len() <= 12, "Select up to 12 reference files");
        Ok(())
    }

    pub(super) fn files(&self) -> impl Iterator<Item = (Input, &Path)> {
        self.0.iter().map(|(input, path)| (*input, path.as_path()))
    }

    pub(super) fn allowed(&self, inputs: &[Input]) -> bool {
        self.0.iter().all(|(slot, _)| accepts(inputs, *slot))
    }

    pub(super) fn remove_unsupported(&mut self, inputs: &[Input]) {
        self.0.retain(|(slot, _)| accepts(inputs, *slot));
    }
}

fn accepts(inputs: &[Input], slot: Input) -> bool {
    inputs.contains(&slot) || matches!(slot, Input::Soundtrack(_) if inputs.contains(&Input::Video))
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
        write_blobs(
            &mut body,
            refs.files()
                .map(|(slot, path)| (slot, path.display().to_string()))
                .collect(),
        );
        assert_eq!(body["ref_image_blobs"], json!(["one.png", "two.jpg"]));
        assert_eq!(body["ref_video_blobs"], json!(["one.mp4", "two.webm"]));
        assert_eq!(body["ref_video_audio_blobs"], json!(["one.wav", "two.wav"]));
        assert_eq!(body["ref_audio_blobs"], json!(["three.mp3"]));
        refs.remove(Input::Video, 0);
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
}
