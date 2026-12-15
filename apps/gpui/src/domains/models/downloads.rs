use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

const RECENTLY_FINISHED_TTL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy)]
struct RateSample {
    bytes: u64,
    at: Instant,
    rate_bps: Option<f64>,
}

/// Client-side transfer-rate and recent-completion tracker for the download tray
/// and Downloads overlay.
#[derive(Debug, Default)]
pub(crate) struct DownloadTracker {
    samples: HashMap<String, RateSample>,
    recently_finished: HashMap<String, Instant>,
    pub(crate) tray_collapsed: bool,
}

impl DownloadTracker {
    /// Update smoothed transfer rates and recent-completion timestamps from a
    /// fresh `/api/v1/models/downloads` snapshot.
    ///
    /// Returns `true` when at least one job transitioned from open to
    /// `completed`, signaling that the local model library should refresh.
    pub(crate) fn observe(&mut self, previous: &[Value], next: &[Value], now: Instant) -> bool {
        let prev_open: HashSet<&str> = previous
            .iter()
            .filter(|job| is_open_job(job))
            .filter_map(|job| job["id"].as_str())
            .collect();
        let next_ids: HashSet<&str> = next.iter().filter_map(|job| job["id"].as_str()).collect();
        self.samples.retain(|id, _| next_ids.contains(id.as_str()));
        self.recently_finished.retain(|id, at| {
            next_ids.contains(id.as_str()) && now.saturating_duration_since(*at) < RECENTLY_FINISHED_TTL
        });

        let mut any_completed = false;
        for job in next {
            let Some(id) = job["id"].as_str() else {
                continue;
            };
            let status = job["status"].as_str().unwrap_or_default();
            if status == "downloading" {
                if let Some(bytes) = job["bytes_downloaded"].as_u64() {
                    if let Some(prev) = self.samples.get_mut(id) {
                        let elapsed = now.saturating_duration_since(prev.at).as_secs_f64();
                        if elapsed >= 0.5 && bytes != prev.bytes {
                            let instant = (bytes.saturating_sub(prev.bytes) as f64) / elapsed;
                            let smoothed = match prev.rate_bps {
                                Some(old) => old * 0.7 + instant * 0.3,
                                None => instant,
                            };
                            prev.bytes = bytes;
                            prev.at = now;
                            prev.rate_bps = Some(smoothed);
                        }
                    } else {
                        self.samples.insert(
                            id.to_owned(),
                            RateSample {
                                bytes,
                                at: now,
                                rate_bps: None,
                            },
                        );
                    }
                }
            } else {
                self.samples.remove(id);
            }

            if !is_open_status(status) && prev_open.contains(id) {
                self.recently_finished.insert(id.to_owned(), now);
                if status == "completed" {
                    any_completed = true;
                }
            }
        }
        any_completed
    }

    pub(crate) fn rate(&self, job_id: &str) -> Option<f64> {
        self.samples.get(job_id).and_then(|sample| sample.rate_bps)
    }

    /// Jobs shown in the floating bottom-right Activity tray: all open jobs
    /// plus jobs that finished within the last 30 seconds.
    pub(crate) fn visible_tray_jobs<'a>(&self, jobs: &'a [Value], now: Instant) -> Vec<&'a Value> {
        let mut open = Vec::new();
        let mut recent = Vec::new();
        for job in jobs {
            if is_open_job(job) {
                open.push(job);
            } else if let Some(id) = job["id"].as_str()
                && self
                    .recently_finished
                    .get(id)
                    .is_some_and(|at| now.saturating_duration_since(*at) < RECENTLY_FINISHED_TTL)
            {
                recent.push(job);
            }
        }
        open.extend(recent);
        open
    }
}

pub(crate) fn is_open_status(status: &str) -> bool {
    matches!(
        status,
        "pending" | "downloading" | "paused" | "running" | "queued"
    )
}

pub(crate) fn is_open_job(job: &Value) -> bool {
    job["status"].as_str().is_some_and(is_open_status)
}

pub(crate) fn is_active_job(job: &Value) -> bool {
    matches!(job["status"].as_str(), Some("downloading" | "running"))
}

pub(crate) fn is_runtime_build(job: &Value) -> bool {
    job["kind"].as_str() == Some("runtime-build")
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if b >= TB {
        format!("{:.2} TB", b / TB)
    } else if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        if b >= 100.0 * MB {
            format!("{:.0} MB", b / MB)
        } else {
            format!("{:.1} MB", b / MB)
        }
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub(crate) fn format_eta(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return String::new();
    }
    if seconds < 60.0 {
        let secs = seconds.round().max(1.0) as u64;
        format!("{secs}s left")
    } else if seconds < 3600.0 {
        let mins = (seconds / 60.0).round().max(1.0) as u64;
        format!("{mins} min left")
    } else {
        let total = seconds.round() as u64;
        let hours = total / 3600;
        let mins = (total % 3600) / 60;
        if mins > 0 {
            format!("{hours}h {mins}m left")
        } else {
            format!("{hours}h left")
        }
    }
}

pub(crate) fn job_title(job: &Value) -> String {
    if let Some(label) = job["label"].as_str().filter(|s| !s.trim().is_empty()) {
        return label.to_owned();
    }
    let filename = job["filename"].as_str().unwrap_or_default();
    let basename = filename.rsplit('/').next().unwrap_or(filename);
    if basename.is_empty() || basename == "snapshot" {
        let repo = job["repo_id"].as_str().unwrap_or_default();
        if !repo.is_empty() {
            return repo.to_owned();
        }
    }
    basename.to_owned()
}

pub(crate) fn job_percent(job: &Value) -> Option<f32> {
    let dl = job["bytes_downloaded"].as_u64()?;
    let total = job["total_bytes"]
        .as_u64()
        .or_else(|| job["bytes_total"].as_u64())?;
    if total == 0 {
        return None;
    }
    Some(((dl as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32)
}

pub(crate) fn job_detail(job: &Value, rate_bps: Option<f64>) -> String {
    let status = job["status"].as_str().unwrap_or_default();
    let error = job["error"]
        .as_str()
        .or_else(|| job["message"].as_str())
        .filter(|s| !s.trim().is_empty());
    if is_runtime_build(job) {
        return match status {
            "failed" => error.unwrap_or("Build failed").to_owned(),
            "cancelled" | "canceled" => "Cancelled".to_owned(),
            "completed" => "Build complete".to_owned(),
            _ => error.unwrap_or("Preparing source build…").to_owned(),
        };
    }
    match status {
        "paused" => return "Paused — resumes where it left off".to_owned(),
        "pending" | "queued" => return "Waiting in queue".to_owned(),
        "failed" => return error.unwrap_or("Failed").to_owned(),
        "cancelled" | "canceled" => return "Cancelled".to_owned(),
        "completed" => return "Done".to_owned(),
        _ => {}
    }
    if let Some(err) = error {
        return err.to_owned();
    }
    let Some(dl) = job["bytes_downloaded"].as_u64() else {
        return "Starting…".to_owned();
    };
    let total = job["total_bytes"]
        .as_u64()
        .or_else(|| job["bytes_total"].as_u64())
        .filter(|&v| v > 0);
    let size = match total {
        Some(total) => format!("{} / {}", format_bytes(dl), format_bytes(total)),
        None => format_bytes(dl),
    };
    let Some(rate) = rate_bps.filter(|&r| r > 0.0) else {
        return size;
    };
    let speed = format!("{}/s", format_bytes(rate.round() as u64));
    match total {
        Some(total) if total > dl => {
            let eta = format_eta((total - dl) as f64 / rate);
            if eta.is_empty() {
                format!("{size} · {speed}")
            } else {
                format!("{size} · {speed} · {eta}")
            }
        }
        _ => format!("{size} · {speed}"),
    }
}

pub(crate) fn action_label(op: &str, status: &str) -> &'static str {
    match op {
        "pause" => "Pause",
        "resume" if status == "failed" => "Retry",
        "resume" => "Resume",
        "cancel" => "Cancel",
        "dismiss" => "Dismiss",
        _ => "Action",
    }
}

fn normalize_token(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn strip_gguf_shard_suffix(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let stem_end = lower.strip_suffix(".gguf").map_or(lower.len(), str::len);
    let stem = &lower[..stem_end];
    if let Some(pos) = stem.rfind("-of-") {
        let right = &stem[pos + 4..];
        let before = &stem[..pos];
        if (1..=5).contains(&right.len())
            && right.bytes().all(|b| b.is_ascii_digit())
            && let Some(dash) = before.rfind('-')
            && (1..=5).contains(&(pos - dash - 1))
            && before[dash + 1..].bytes().all(|b| b.is_ascii_digit())
        {
            return format!("{}{}", &name[..dash], &name[stem_end..]);
        }
    }
    name.to_owned()
}

/// Match a completed download job to its installed local model ID so the user
/// can activate a freshly downloaded model in one click.
pub(crate) fn resolve_completed_job_model(job: &Value, models: &[Value]) -> Option<String> {
    if job["status"].as_str() != Some("completed") || is_runtime_build(job) {
        return None;
    }
    let filename = job["filename"].as_str().unwrap_or_default();
    if filename.to_ascii_lowercase().contains("mmproj") {
        return None;
    }
    if let Some(explicit) = job["model_id"].as_str().filter(|s| !s.is_empty())
        && !explicit.starts_with("whisper:")
        && !explicit.starts_with("streaming-asr:")
        && models
            .iter()
            .any(|model| model["id"].as_str() == Some(explicit))
    {
        return Some(explicit.to_owned());
    }

    let selectable: Vec<&Value> = models
        .iter()
        .filter(|m| {
            m["id"].as_str().is_some_and(|id| {
                !id.starts_with("whisper:") && !id.starts_with("streaming-asr:")
            })
        })
        .collect();
    if selectable.is_empty() {
        return None;
    }

    let repo_id = job["repo_id"].as_str().unwrap_or_default();
    let direct_candidates = [
        format!("gguf:{repo_id}/{filename}"),
        format!("mlx:{repo_id}"),
        format!("mlx-vlm:{repo_id}"),
        format!("personaplex:{repo_id}"),
        format!("vllm-omni:{repo_id}"),
        format!("fish-mlx:{repo_id}"),
        format!("sdcpp-image:{repo_id}"),
        format!("sdcpp-video:{repo_id}"),
    ];
    for candidate in &direct_candidates {
        if let Some(found) = selectable
            .iter()
            .find(|m| m["id"].as_str() == Some(candidate.as_str()))
        {
            return found["id"].as_str().map(str::to_owned);
        }
    }

    let stripped_job_file = strip_gguf_shard_suffix(filename.rsplit('/').next().unwrap_or(filename))
        .to_ascii_lowercase();
    let repo_lower = repo_id.to_ascii_lowercase();
    let file_lower = filename.to_ascii_lowercase();
    let label_base = job["label"]
        .as_str()
        .map(|label| label.split('(').next().unwrap_or(label).trim())
        .map(normalize_token)
        .filter(|s| !s.is_empty());
    selectable
        .iter()
        .find(|m| {
            let id = m["id"].as_str().unwrap_or_default();
            if let Some(key) = id.strip_prefix("gguf:") {
                let key_lower = key.to_ascii_lowercase();
                if !key_lower.starts_with(&format!("{repo_lower}/")) {
                    return false;
                }
                let base = strip_gguf_shard_suffix(key.rsplit('/').next().unwrap_or(key))
                    .to_ascii_lowercase();
                return base == stripped_job_file;
            }
            if let Some(key) = id
                .strip_prefix("sdcpp-image:")
                .or_else(|| id.strip_prefix("sdcpp-video:"))
            {
                let id_lower = id.to_ascii_lowercase();
                if m["repo_id"].as_str() == Some(repo_id)
                    || id_lower.ends_with(&format!(":{repo_lower}"))
                    || (filename != "snapshot" && id_lower.ends_with(&format!(":{file_lower}")))
                {
                    return true;
                }
                let key_tail = normalize_token(key.rsplit('/').next().unwrap_or(key));
                if let Some(label_norm) = label_base.as_deref()
                    && !key_tail.is_empty()
                    && key_tail == label_norm
                {
                    return true;
                }
            }
            false
        })
        .and_then(|m| m["id"].as_str().map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn formats_bytes_and_eta_cleanly() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(4_096), "4 KB");
        assert_eq!(format_bytes(42_500_000), "40.5 MB");
        assert_eq!(format_bytes(1_525_000_000), "1.42 GB");
        assert_eq!(format_eta(18.0), "18s left");
        assert_eq!(format_eta(125.0), "2 min left");
        assert_eq!(format_eta(5_400.0), "1h 30m left");
    }

    #[test]
    fn strips_gguf_shard_suffix_with_or_without_extension() {
        assert_eq!(
            strip_gguf_shard_suffix("Qwen3-30B-A3B-Q4_K_M-00001-of-00003.gguf"),
            "Qwen3-30B-A3B-Q4_K_M.gguf"
        );
        assert_eq!(
            strip_gguf_shard_suffix("Model-Q8_0-1-of-2.gguf"),
            "Model-Q8_0.gguf"
        );
        assert_eq!(
            strip_gguf_shard_suffix("Model-Q8_0-1-of-2"),
            "Model-Q8_0"
        );
        assert_eq!(
            strip_gguf_shard_suffix("Model-Q8_0-123456-of-2.gguf"),
            "Model-Q8_0-123456-of-2.gguf"
        );
    }

    #[test]
    fn job_title_uses_repo_id_for_snapshot_downloads() {
        let snap = json!({ "repo_id": "fishaudio/realtime1-mini-thinker", "filename": "snapshot" });
        assert_eq!(job_title(&snap), "fishaudio/realtime1-mini-thinker");
        let labeled = json!({ "label": "Fish Realtime1-Mini", "repo_id": "a/b", "filename": "snapshot" });
        assert_eq!(job_title(&labeled), "Fish Realtime1-Mini");
        let gguf = json!({ "repo_id": "unsloth/Qwen3", "filename": "q4/Qwen3-Q4_K_M.gguf" });
        assert_eq!(job_title(&gguf), "Qwen3-Q4_K_M.gguf");
    }

    #[test]
    fn tracker_computes_smoothed_rate_and_detects_completion() {
        let mut tracker = DownloadTracker::default();
        let t0 = Instant::now();
        let j0 = vec![json!({
            "id": "dl-1",
            "status": "downloading",
            "bytes_downloaded": 10_000_000u64,
            "total_bytes": 100_000_000u64,
        })];
        assert!(!tracker.observe(&[], &j0, t0));
        assert!(tracker.rate("dl-1").is_none());

        let t1 = t0 + Duration::from_secs(2);
        let j1 = vec![json!({
            "id": "dl-1",
            "status": "downloading",
            "bytes_downloaded": 30_000_000u64,
            "total_bytes": 100_000_000u64,
        })];
        assert!(!tracker.observe(&j0, &j1, t1));
        let rate = tracker.rate("dl-1").expect("rate after 2s");
        assert!((rate - 10_000_000.0).abs() < 1.0);
        let detail = job_detail(&j1[0], Some(rate));
        assert!(detail.contains("MB/s") && detail.contains("left"), "{detail}");

        let t2 = t1 + Duration::from_secs(2);
        let j2 = vec![json!({
            "id": "dl-1",
            "status": "completed",
            "bytes_downloaded": 100_000_000u64,
            "total_bytes": 100_000_000u64,
        })];
        assert!(tracker.observe(&j1, &j2, t2));
        assert_eq!(tracker.visible_tray_jobs(&j2, t2 + Duration::from_secs(5)).len(), 1);
        assert_eq!(tracker.visible_tray_jobs(&j2, t2 + Duration::from_secs(35)).len(), 0);
    }

    #[test]
    fn resolves_completed_models_across_engines_and_skips_companions() {
        let models = vec![
            json!({ "id": "gguf:org/model/model-00001-of-00003.gguf" }),
            json!({ "id": "vllm-omni:fishaudio/realtime1-mini-thinker" }),
            json!({ "id": "fish-mlx:pratikgx/realtime1-mini-thinker-mlx-4bit" }),
            json!({ "id": "sdcpp-image:qwen/qwen-image" }),
            json!({ "id": "whisper:large-v3" }),
        ];
        let curated_bundle = json!({
            "status": "completed",
            "kind": "sdcpp-bundle",
            "label": "Qwen-Image",
            "repo_id": "unsloth/Qwen-Image-GGUF",
            "filename": "3 files",
        });
        assert_eq!(
            resolve_completed_job_model(&curated_bundle, &models).as_deref(),
            Some("sdcpp-image:qwen/qwen-image")
        );
        let sharded = json!({
            "status": "completed",
            "repo_id": "org/model",
            "filename": "model-00002-of-00003.gguf",
        });
        assert_eq!(
            resolve_completed_job_model(&sharded, &models).as_deref(),
            Some("gguf:org/model/model-00001-of-00003.gguf")
        );
        let fish = json!({
            "status": "completed",
            "repo_id": "fishaudio/realtime1-mini-thinker",
            "filename": "snapshot",
        });
        assert_eq!(
            resolve_completed_job_model(&fish, &models).as_deref(),
            Some("vllm-omni:fishaudio/realtime1-mini-thinker")
        );
        let fish_mlx = json!({
            "status": "completed",
            "repo_id": "pratikgx/realtime1-mini-thinker-mlx-4bit",
            "filename": "snapshot",
        });
        assert_eq!(
            resolve_completed_job_model(&fish_mlx, &models).as_deref(),
            Some("fish-mlx:pratikgx/realtime1-mini-thinker-mlx-4bit")
        );
        let projector = json!({
            "status": "completed",
            "repo_id": "org/model",
            "filename": "mmproj-F16.gguf",
        });
        assert_eq!(resolve_completed_job_model(&projector, &models), None);
    }

    #[test]
    fn explicit_job_model_must_be_installed_before_it_can_be_activated() {
        let job = json!({
            "status": "completed",
            "model_id": "gguf:org/model/model-Q4_K_M.gguf",
            "repo_id": "org/model",
            "filename": "snapshot",
        });
        let models = vec![json!({ "id": "gguf:org/model/model-Q4_K_M.gguf" })];

        assert_eq!(resolve_completed_job_model(&job, &[]), None);
        assert_eq!(
            resolve_completed_job_model(&job, &models).as_deref(),
            Some("gguf:org/model/model-Q4_K_M.gguf")
        );
    }
}
