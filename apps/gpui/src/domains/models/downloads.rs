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

/// Client-side transfer-rate and recent-completion tracker for the download panel.
#[derive(Debug, Default)]
pub(crate) struct DownloadTracker {
    samples: HashMap<String, RateSample>,
    recently_finished: HashMap<String, Instant>,
    pub(crate) expanded: bool,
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

    /// Jobs shown in the toolbar activity indicator: all open jobs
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

/// Prefer the same labels as Recommended, including when another publisher
/// distributes the same model. Unknown repositories still get readable titles.
pub(super) fn model_title(repo: &str) -> String {
    fn base(repo: &str) -> String {
        let mut name = crate::ember::model_name(repo);
        let lower = name.to_ascii_lowercase();
        if lower.ends_with("-gguf") || lower.ends_with("_gguf") {
            name.truncate(name.len() - 5);
        }
        name
    }
    static NAMES: std::sync::LazyLock<HashMap<String, String>> = std::sync::LazyLock::new(|| {
        let catalog: Value = serde_json::from_str(include_str!(
            "../../../../../model-recipes/recommendations.json"
        ))
        .expect("invalid recommendation catalog");
        let mut names = HashMap::new();
        for tier in catalog["tiers"].as_array().unwrap() {
            for model in [&tier["text"], &tier["agent"], &tier["computer_use"]]
                .into_iter()
                .chain(tier["agent_options"].as_array().into_iter().flatten())
            {
                let mut entry = model;
                while let (Some(repo), Some(label)) =
                    (entry["repo_id"].as_str(), entry["label"].as_str())
                {
                    names.insert(normalize_token(&base(repo)), label.to_owned());
                    entry = &entry["fallback"];
                }
            }
        }
        names
    });
    let name = base(repo);
    NAMES
        .get(&normalize_token(&name))
        .cloned()
        .unwrap_or_else(|| name.replace(['-', '_'], " "))
}

pub(crate) struct DownloadGroup<'a> {
    pub jobs: Vec<&'a Value>,
    pub setup: Option<&'a Value>,
}

impl DownloadGroup<'_> {
    pub fn status(&self) -> &str {
        if self.jobs.len() == 1 {
            return self.jobs[0]["status"].as_str().unwrap_or_default();
        }
        for status in [
            "downloading",
            "running",
            "pending",
            "queued",
            "paused",
            "failed",
            "cancelled",
            "canceled",
        ] {
            if self.jobs.iter().any(|job| job["status"] == status) {
                return status;
            }
        }
        "completed"
    }

    pub fn summary(&self) -> Value {
        let mut result = self.jobs[0].clone();
        if self.jobs.len() > 1 {
            let total = self.jobs.iter().try_fold(0u64, |sum, job| {
                let size = job["total_bytes"]
                    .as_u64()
                    .or_else(|| job["bytes_total"].as_u64())
                    .filter(|size| *size > 0)?;
                sum.checked_add(size)
            });
            let downloaded = self
                .jobs
                .iter()
                .map(|job| {
                    if job["status"] == "completed" {
                        job["total_bytes"]
                            .as_u64()
                            .or_else(|| job["bytes_total"].as_u64())
                    } else {
                        None
                    }
                    .or_else(|| job["bytes_downloaded"].as_u64())
                    .unwrap_or(0)
                })
                .fold(0u64, u64::saturating_add);
            result["status"] = self.status().into();
            result["bytes_downloaded"] = downloaded.into();
            result["total_bytes"] = total.into();
            result["bytes_total"] = Value::Null;
            if self.status() == "failed" {
                result["error"] = self
                    .jobs
                    .iter()
                    .find(|job| job["status"] == "failed")
                    .map(|job| job["error"].clone())
                    .unwrap_or_default();
            } else {
                result["error"] = Value::Null;
            }
        }
        result
    }

    pub fn targets(&self, op: &str) -> Vec<String> {
        self.jobs
            .iter()
            .filter(|job| crate::panels::transfer_ops(job).contains(&op))
            .filter_map(|job| job["id"].as_str().map(str::to_owned))
            .collect()
    }
}

/// Setup step IDs and explicit Hub batches are authoritative. For older jobs,
/// only merge numbered shards of the same revision and quantization.
pub(crate) fn groups<'a>(jobs: &'a [Value], setups: &'a [Value]) -> Vec<DownloadGroup<'a>> {
    let mut by_job = HashMap::new();
    for setup in setups {
        for step in setup["steps"].as_array().into_iter().flatten() {
            if let Some(id) = step["job_id"].as_str() {
                by_job.insert(id, setup);
            }
        }
    }
    let mut groups: Vec<DownloadGroup> = Vec::new();
    let mut indices: HashMap<_, usize> = HashMap::new();
    for job in jobs {
        let setup = job["id"]
            .as_str()
            .and_then(|id| by_job.get(id).copied())
            .filter(|_| job["kind"] == "gguf");
        let file = job["filename"].as_str().unwrap_or_default();
        let key = if let Some(id) = setup.and_then(|s| s["id"].as_str()) {
            Some(format!("setup:{id}"))
        } else if let Some(id) = job["download_group"].as_str() {
            Some(format!("batch:{id}"))
        } else {
            let base = strip_gguf_shard_suffix(file);
            (file != base && file.to_ascii_lowercase().ends_with(".gguf"))
                .then(|| format!("shards:{base}"))
        };
        if let Some(key) = key {
            let key = (job["repo_id"].as_str(), job["revision"].as_str(), key);
            let index = indices.entry(key).or_insert(groups.len());
            if let Some(group) = groups.get_mut(*index) {
                group.jobs.push(job);
                continue;
            }
        }
        groups.push(DownloadGroup {
            jobs: vec![job],
            setup,
        });
    }
    groups
}

pub(super) fn is_draft_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    name.starts_with("mtp-") || name.contains("dspark") || name.contains("dflash") || name.contains("draft")
}

pub(crate) fn job_title(job: &Value) -> String {
    let repo = job["repo_id"].as_str().unwrap_or_default();
    let file = job["filename"].as_str().unwrap_or_default();
    if file.to_ascii_lowercase().ends_with(".gguf") || file == "snapshot" {
        return model_title(if repo.is_empty() { file } else { repo });
    }
    if let Some(label) = job["label"].as_str().filter(|s| !s.trim().is_empty()) {
        return label.to_owned();
    }
    if file.is_empty() {
        return model_title(repo);
    }
    file.rsplit('/').next().unwrap_or(file).to_owned()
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
    fn downloads_use_catalog_names_and_hide_storage_suffixes() {
        assert_eq!(
            model_title("bartowski/Inkling-2-Mini-GGUF"),
            "Inkling 2 Mini"
        );
        assert_eq!(model_title("other/Qwen3.8-27B-GGUF"), "Qwen 3.8 27B");
        assert_eq!(model_title("org/Test-Model-gguf"), "Test Model");
        assert_eq!(
            job_title(&json!({"label":"mmproj.gguf", "filename":"mmproj.gguf",
            "repo_id":"bartowski/Inkling-2-Mini-GGUF"})),
            "Inkling 2 Mini"
        );
    }

    #[test]
    fn legacy_shards_group_without_combining_different_quants() {
        let jobs = vec![
            json!({"filename":"a-Q4-00001-of-00002.gguf"}),
            json!({"filename":"a-Q4-00002-of-00002.gguf"}),
            json!({"filename":"a-Q8-00001-of-00002.gguf"}),
        ];
        let rows = groups(&jobs, &[]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].jobs.len(), 2);
    }

    #[test]
    fn batches_combine_bytes_and_actions_without_merging_other_versions() {
        let jobs = vec![
            json!({"id":"p","repo_id":"org/m","download_group":"a","status":"completed","total_bytes":10}),
            json!({"id":"m","repo_id":"org/m","download_group":"a","status":"downloading","bytes_downloaded":40,"total_bytes":90}),
            json!({"id":"other","repo_id":"org/m","download_group":"b","status":"paused"}),
        ];
        let rows = groups(&jobs, &[]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].status(), "downloading");
        assert_eq!(job_percent(&rows[0].summary()), Some(50.));
        assert_eq!(rows[0].targets("pause"), ["m"]);
        assert_eq!(rows[1].targets("resume"), ["other"]);
    }

    #[test]
    fn recommendation_steps_group_by_job_id_and_retry_only_failed_files() {
        let jobs = vec![
            json!({"kind":"gguf","id":"1","status":"failed","error":"disk full"}),
            json!({"kind":"gguf","id":"2","status":"completed"}),
        ];
        let setups = vec![json!({"id":"s","steps":[{"job_id":"1"},{"job_id":"2"}]})];
        let rows = groups(&jobs, &setups);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].targets("resume"), ["1"]);
        assert_eq!(rows[0].summary()["error"], "disk full");
        assert_eq!(job_percent(&rows[0].summary()), None);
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
