//! Voice hardware beta qualification: fixed phrase corpus, ordered fuzzy
//! recognition counting, metric/gate evaluation, and the exact report schema
//! consumed by the release gate (see `qualification/beta-manifest.json`).

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const VOICE_QUALIFICATION_PHRASES: [&str; 20] = [
    "Brazier keeps private work on the selected machine.",
    "Please summarize the blue note beside the window.",
    "Seven quiet birds crossed the valley at sunrise.",
    "Open the project, but do not change any files.",
    "A short pause should not lose the end of this sentence.",
    "Can you hear numbers four, fifteen, and ninety-two?",
    "The quick brown fox walks past the sleeping dog.",
    "Today I need a careful answer, not a fast guess.",
    "Background music must not become a spoken request.",
    "My workspace is on the daemon host, not this laptop.",
    "Explain why the first attempt failed before retrying.",
    "A keyboard click is noise and should remain noise.",
    "Mixed case names include OpenAI, GitHub, and WebSocket.",
    "Wait until I finish speaking before taking the turn.",
    "The temperature is twenty-one point five degrees.",
    "Create a draft plan with three reversible steps.",
    "I can interrupt the answer without cancelling the task.",
    "Paths on another computer cannot open in this file manager.",
    "Please preserve punctuation, dates, and technical terms.",
    "This is the twentieth and final recall sentence.",
];

pub const SPEECH_RECALL_MIN: f64 = 0.95;
pub const FALSE_SUSTAINED_INTERRUPTIONS_PER_NOISE_MINUTE_MAX: f64 = 0.1;
pub const VAD_WINDOW_P95_MS_MAX: f64 = 32.0;
pub const VAD_QUEUE_LAG_P95_MS_MAX: f64 = 250.0;
pub const TRANSCRIPT_WAIT_P95_MS_MAX: f64 = 1500.0;
pub const INTERRUPT_TO_SPEECH_STOP_P95_MS_MAX: f64 = 350.0;

pub const NOISE_MINUTES_MIN: f64 = 5.0;
pub const VAD_SAMPLES_MIN: u64 = 100;
pub const INTERRUPTION_SAMPLES_MIN: usize = 3;
pub const EXPECTED_SPEECH_UTTERANCES_MIN: usize = VOICE_QUALIFICATION_PHRASES.len();

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MicrophoneClass {
    #[default]
    BuiltIn,
    Usb,
}

impl MicrophoneClass {
    pub const ALL: [Self; 2] = [Self::BuiltIn, Self::Usb];
    pub fn label(self) -> &'static str {
        match self {
            Self::BuiltIn => "Built-in microphone",
            Self::Usb => "USB microphone",
        }
    }
    pub fn id(self) -> &'static str {
        match self {
            Self::BuiltIn => "built-in",
            Self::Usb => "usb",
        }
    }
}

#[derive(Clone, Debug)]
pub struct QualificationHost {
    pub commit: String,
    pub platform: String,
    pub arch: String,
    pub memory_gib: f64,
    pub gpu_vram_gib: Option<f64>,
    pub gpu_vendor: Option<String>,
}

pub struct QualificationInput {
    pub host: QualificationHost,
    pub microphone_class: MicrophoneClass,
    pub expected_speech_utterances: usize,
    pub recognized_speech_utterances: usize,
    pub noise_minutes: f64,
    pub false_noise_utterances: u64,
    pub transcript_wait_ms: Vec<f64>,
    pub interrupt_to_speech_stop_ms: Vec<f64>,
    pub vad_window_p95_ms: f64,
    pub vad_queue_lag_p95_ms: f64,
    pub vad_samples: u64,
    pub capture_vad: String,
    pub models: (String, String),
    pub created_at: Option<String>,
}

#[derive(Clone, Debug)]
pub struct QualificationReport {
    pub passed: bool,
    pub failures: Vec<String>,
    pub json: Value,
}

fn normalized_words(value: &str) -> std::collections::HashSet<String> {
    value
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// Count fixed phrases actually represented by ASR output, in order. Longest
/// ordered fuzzy match: a missed corpus sentence or a stray ASR segment may be
/// skipped without causing every later sentence to disappear.
pub fn count_recognized_qualification_phrases(transcripts: &[String]) -> usize {
    let expected: Vec<std::collections::HashSet<String>> = VOICE_QUALIFICATION_PHRASES
        .iter()
        .map(|phrase| normalized_words(phrase))
        .collect();
    let actual: Vec<std::collections::HashSet<String>> = transcripts
        .iter()
        .map(|text| normalized_words(text))
        .filter(|words| !words.is_empty())
        .collect();
    let mut matches = vec![vec![0usize; actual.len() + 1]; expected.len() + 1];
    for phrase in 1..=expected.len() {
        for transcript in 1..=actual.len() {
            let expected_words = &expected[phrase - 1];
            let actual_words = &actual[transcript - 1];
            let overlap = expected_words
                .iter()
                .filter(|word| actual_words.contains(*word))
                .count();
            let is_match = overlap as f64 / expected_words.len().max(1) as f64 >= 0.7
                && overlap as f64 / actual_words.len().max(1) as f64 >= 0.5;
            matches[phrase][transcript] = matches[phrase - 1][transcript]
                .max(matches[phrase][transcript - 1])
                .max(if is_match {
                    matches[phrase - 1][transcript - 1] + 1
                } else {
                    0
                });
        }
    }
    matches[expected.len()][actual.len()]
}

pub fn percentile(values: &[f64], fraction: f64) -> f64 {
    let mut sorted: Vec<f64> = values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .collect();
    if sorted.is_empty() {
        return f64::INFINITY;
    }
    sorted.sort_by(|a, b| a.total_cmp(b));
    let index = ((sorted.len() as f64 * fraction).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[index]
}

pub fn host_id(host: &QualificationHost) -> String {
    if host.platform == "macos" && host.arch == "arm64" {
        "macos-apple-silicon".into()
    } else if host.platform == "linux" && host.arch == "x64" {
        "linux-nvidia-x64".into()
    } else {
        format!("{}-{}", host.platform, host.arch)
    }
}

pub fn corpus_sha256() -> String {
    let canonical = format!("{}\n", VOICE_QUALIFICATION_PHRASES.join("\n"));
    let digest = Sha256::digest(canonical.as_bytes());
    hex::encode(digest)
}

fn finite_or_null(value: f64) -> Value {
    if value.is_finite() {
        json!(value)
    } else {
        Value::Null
    }
}

/// Evaluate the beta gate and build the exact evidence JSON. Missing samples
/// are represented honestly (null / infinite percentiles fail closed).
pub fn evaluate_voice_qualification(input: QualificationInput) -> QualificationReport {
    let speech_recall = input.recognized_speech_utterances as f64
        / input.expected_speech_utterances.max(1) as f64;
    let false_interruptions =
        input.false_noise_utterances as f64 / input.noise_minutes.max(f64::EPSILON);
    let metrics = ReportMetrics {
        speech_recall: speech_recall.min(1.0),
        false_sustained_interruptions_per_noise_minute: false_interruptions,
        vad_window_p95_ms: input.vad_window_p95_ms,
        vad_queue_lag_p95_ms: input.vad_queue_lag_p95_ms,
        transcript_wait_p95_ms: percentile(&input.transcript_wait_ms, 0.95),
        interrupt_to_speech_stop_p95_ms: percentile(&input.interrupt_to_speech_stop_ms, 0.95),
    };
    let transcript_samples = input.transcript_wait_ms.len();
    let interruption_samples = input.interrupt_to_speech_stop_ms.len();

    let mut failures = Vec::new();
    if input.capture_vad != "silero-v5" {
        failures.push(format!(
            "Voice activity detection is {} instead of silero-v5.",
            if input.capture_vad.is_empty() {
                "unavailable"
            } else {
                input.capture_vad.as_str()
            }
        ));
    }
    if input.host.memory_gib < 16.0 {
        failures.push(format!(
            "Host memory is {:.1} GiB; at least 16 GiB is required.",
            input.host.memory_gib
        ));
    }
    if input.host.platform == "linux" {
        if input.host.gpu_vram_gib.unwrap_or(0.0) < 12.0 {
            failures.push("Linux hosts need an NVIDIA GPU with at least 12 GiB VRAM.".into());
        }
        if input.host.gpu_vendor.as_deref() != Some("nvidia") {
            failures.push("Linux voice qualification requires an NVIDIA GPU.".into());
        }
    }
    if input.recognized_speech_utterances > input.expected_speech_utterances {
        failures.push("Recognized speech utterances exceed the expected corpus count.".into());
    }
    if transcript_samples < input.recognized_speech_utterances {
        failures.push(format!(
            "Only {transcript_samples} transcript timing samples for {} recognized utterances.",
            input.recognized_speech_utterances
        ));
    }
    if input.expected_speech_utterances < EXPECTED_SPEECH_UTTERANCES_MIN {
        failures.push(format!(
            "Expected at least {EXPECTED_SPEECH_UTTERANCES_MIN} speech utterances, got {}.",
            input.expected_speech_utterances
        ));
    }
    if input.noise_minutes < NOISE_MINUTES_MIN {
        failures.push(format!(
            "Noise window is {:.1} minutes; at least {NOISE_MINUTES_MIN:.0} minutes is required.",
            input.noise_minutes
        ));
    }
    if input.vad_samples < VAD_SAMPLES_MIN {
        failures.push(format!(
            "Only {} VAD samples captured; at least {VAD_SAMPLES_MIN} are required.",
            input.vad_samples
        ));
    }
    if interruption_samples < INTERRUPTION_SAMPLES_MIN {
        failures.push(format!(
            "Only {interruption_samples} interruption measurements; at least {INTERRUPTION_SAMPLES_MIN} are required."
        ));
    }
    if metrics.speech_recall < SPEECH_RECALL_MIN {
        failures.push(format!(
            "Speech recall {:.3} is below the {:.2} minimum.",
            metrics.speech_recall, SPEECH_RECALL_MIN
        ));
    }
    if metrics.false_sustained_interruptions_per_noise_minute
        > FALSE_SUSTAINED_INTERRUPTIONS_PER_NOISE_MINUTE_MAX
    {
        failures.push(format!(
            "False sustained interruptions per noise minute {:.3} exceed the {:.2} maximum.",
            metrics.false_sustained_interruptions_per_noise_minute,
            FALSE_SUSTAINED_INTERRUPTIONS_PER_NOISE_MINUTE_MAX
        ));
    }
    if metrics.vad_window_p95_ms > VAD_WINDOW_P95_MS_MAX {
        failures.push(if metrics.vad_window_p95_ms.is_finite() {
            format!(
                "VAD window p95 {:.1} ms exceeds the {:.0} ms budget.",
                metrics.vad_window_p95_ms, VAD_WINDOW_P95_MS_MAX
            )
        } else {
            "No VAD window timing samples were captured.".into()
        });
    }
    if metrics.vad_queue_lag_p95_ms > VAD_QUEUE_LAG_P95_MS_MAX {
        failures.push(if metrics.vad_queue_lag_p95_ms.is_finite() {
            format!(
                "VAD queue lag p95 {:.1} ms exceeds the {:.0} ms budget.",
                metrics.vad_queue_lag_p95_ms, VAD_QUEUE_LAG_P95_MS_MAX
            )
        } else {
            "No VAD queue lag samples were captured.".into()
        });
    }
    if metrics.transcript_wait_p95_ms > TRANSCRIPT_WAIT_P95_MS_MAX {
        failures.push(if metrics.transcript_wait_p95_ms.is_finite() {
            format!(
                "Transcript wait p95 {:.1} ms exceeds the {:.0} ms budget.",
                metrics.transcript_wait_p95_ms, TRANSCRIPT_WAIT_P95_MS_MAX
            )
        } else {
            "No transcript wait measurements were captured.".into()
        });
    }
    if metrics.interrupt_to_speech_stop_p95_ms > INTERRUPT_TO_SPEECH_STOP_P95_MS_MAX {
        failures.push(if metrics.interrupt_to_speech_stop_p95_ms.is_finite() {
            format!(
                "Interrupt-to-speech-stop p95 {:.1} ms exceeds the {:.0} ms budget.",
                metrics.interrupt_to_speech_stop_p95_ms, INTERRUPT_TO_SPEECH_STOP_P95_MS_MAX
            )
        } else {
            "No interrupt-to-speech-stop measurements were captured.".into()
        });
    }
    let passed = failures.is_empty();
    let created_at = input.created_at.clone().unwrap_or_else(|| {
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    });

    let json = json!({
        "schema_version": 1,
        "kind": "voice-hardware",
        "commit": input.host.commit,
        "passed": passed,
        "host_id": host_id(&input.host),
        "platform": input.host.platform,
        "arch": input.host.arch,
        "microphone_class": input.microphone_class.id(),
        "memory_gib": input.host.memory_gib,
        "gpu_vram_gib": input.host.gpu_vram_gib,
        "gpu_vendor": input.host.gpu_vendor,
        "corpus_sha256": corpus_sha256(),
        "capture_vad": input.capture_vad,
        "created_at": created_at,
        "models": {
            "voice": input.models.0,
            "background": input.models.1,
        },
        "samples": {
            "expected_speech_utterances": input.expected_speech_utterances,
            "recognized_speech_utterances": input.recognized_speech_utterances,
            "noise_minutes": input.noise_minutes,
            "false_noise_utterances": input.false_noise_utterances,
            "vad_samples": input.vad_samples,
            "transcript_samples": transcript_samples,
            "interruption_samples": interruption_samples,
        },
        "metrics": {
            "speech_recall": metrics.speech_recall,
            "false_sustained_interruptions_per_noise_minute": metrics.false_sustained_interruptions_per_noise_minute,
            "vad_window_p95_ms": finite_or_null(metrics.vad_window_p95_ms),
            "vad_queue_lag_p95_ms": finite_or_null(metrics.vad_queue_lag_p95_ms),
            "transcript_wait_p95_ms": finite_or_null(metrics.transcript_wait_p95_ms),
            "interrupt_to_speech_stop_p95_ms": finite_or_null(metrics.interrupt_to_speech_stop_p95_ms),
        },
        "budgets": {
            "speech_recall_min": SPEECH_RECALL_MIN,
            "false_sustained_interruptions_per_noise_minute_max": FALSE_SUSTAINED_INTERRUPTIONS_PER_NOISE_MINUTE_MAX,
            "vad_window_p95_ms_max": VAD_WINDOW_P95_MS_MAX,
            "vad_queue_lag_p95_ms_max": VAD_QUEUE_LAG_P95_MS_MAX,
            "transcript_wait_p95_ms_max": TRANSCRIPT_WAIT_P95_MS_MAX,
            "interrupt_to_speech_stop_p95_ms_max": INTERRUPT_TO_SPEECH_STOP_P95_MS_MAX,
        },
        "minimums": {
            "noise_minutes": NOISE_MINUTES_MIN,
            "vad_samples": VAD_SAMPLES_MIN,
            "interruption_samples": INTERRUPTION_SAMPLES_MIN,
            "expected_speech_utterances": EXPECTED_SPEECH_UTTERANCES_MIN,
        },
        "failures": failures,
    });
    QualificationReport {
        passed,
        failures,
        json,
    }
}

struct ReportMetrics {
    speech_recall: f64,
    false_sustained_interruptions_per_noise_minute: f64,
    vad_window_p95_ms: f64,
    vad_queue_lag_p95_ms: f64,
    transcript_wait_p95_ms: f64,
    interrupt_to_speech_stop_p95_ms: f64,
}

/// Best-effort host description for the report. Missing GPU/memory readings
/// stay absent/null rather than being guessed so the gate fails closed.
pub fn detect_host() -> QualificationHost {
    let platform = match std::env::consts::OS {
        "macos" => "macos",
        "windows" => "windows",
        "linux" => "linux",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    let commit = std::env::var("BRAZIER_BUILD_COMMIT")
        .or_else(|_| std::env::var("GITHUB_SHA"))
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| format!("version:{}", env!("CARGO_PKG_VERSION")));
    let memory_gib = detect_memory_gib();
    let (gpu_vendor, gpu_vram_gib) = detect_gpu();
    QualificationHost {
        commit,
        platform: platform.to_owned(),
        arch: arch.to_owned(),
        memory_gib,
        gpu_vram_gib,
        gpu_vendor,
    }
}

fn detect_memory_gib() -> f64 {
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = std::process::Command::new("sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            && output.status.success()
            && let Ok(bytes) = String::from_utf8_lossy(&output.stdout)
                .trim()
                .parse::<f64>()
        {
            return bytes / 1024.0 / 1024.0 / 1024.0;
        }
    }
    if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                if let Some(kb) = rest.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()) {
                    return kb / 1024.0 / 1024.0;
                }
            }
        }
    }
    0.0
}

fn detect_gpu() -> (Option<String>, Option<f64>) {
    #[cfg(target_os = "macos")]
    if std::env::consts::ARCH == "aarch64" {
        return (Some("apple".into()), None);
    }
    for candidate in ["/usr/bin/nvidia-smi", "/usr/local/bin/nvidia-smi", "nvidia-smi"] {
        if candidate.starts_with('/') && !std::path::Path::new(candidate).exists() {
            continue;
        }
        if let Ok(output) = std::process::Command::new(candidate)
            .args([
                "--query-gpu=memory.total",
                "--format=csv,noheader,nounits",
            ])
            .output()
            && output.status.success()
        {
            let text = String::from_utf8_lossy(&output.stdout);
            if let Some(megabytes) = text
                .lines()
                .find_map(|line| line.trim().parse::<f64>().ok())
            {
                return (Some("nvidia".into()), Some(megabytes / 1024.0));
            }
        }
    }
    (None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mac_host() -> QualificationHost {
        QualificationHost {
            commit: "abcdef012345".into(),
            platform: "macos".into(),
            arch: "arm64".into(),
            memory_gib: 32.0,
            gpu_vram_gib: None,
            gpu_vendor: Some("apple".into()),
        }
    }

    #[test]
    fn counts_distinct_fixed_phrases_rather_than_any_capture() {
        let phrases: Vec<String> = VOICE_QUALIFICATION_PHRASES
            .iter()
            .map(|p| (*p).to_owned())
            .collect();
        assert_eq!(count_recognized_qualification_phrases(&phrases), 20);

        let mut missing_last = phrases.clone();
        missing_last[19] = "unrelated background words that happened to transcribe".into();
        assert_eq!(count_recognized_qualification_phrases(&missing_last), 19);

        let mut missing_eighth: Vec<String> = phrases[..7].to_vec();
        missing_eighth.extend_from_slice(&phrases[8..]);
        assert_eq!(count_recognized_qualification_phrases(&missing_eighth), 19);

        let mut with_stray: Vec<String> = phrases[..10].to_vec();
        with_stray.push("unrelated stray segment".into());
        with_stray.extend_from_slice(&phrases[10..]);
        assert_eq!(count_recognized_qualification_phrases(&with_stray), 20);

        let noise = vec!["keyboard noise".to_owned(); 20];
        assert_eq!(count_recognized_qualification_phrases(&noise), 0);
    }

    #[test]
    fn complete_in_budget_trial_passes() {
        let report = evaluate_voice_qualification(QualificationInput {
            host: mac_host(),
            microphone_class: MicrophoneClass::BuiltIn,
            expected_speech_utterances: VOICE_QUALIFICATION_PHRASES.len(),
            recognized_speech_utterances: 19,
            noise_minutes: 10.0,
            false_noise_utterances: 1,
            transcript_wait_ms: vec![500.0; 19],
            interrupt_to_speech_stop_ms: vec![100.0, 120.0, 140.0],
            vad_window_p95_ms: 4.0,
            vad_queue_lag_p95_ms: 0.0,
            vad_samples: 100,
            capture_vad: "silero-v5".into(),
            models: ("voice".into(), "chat".into()),
            created_at: Some("2026-08-10T00:00:00.000Z".into()),
        });
        assert!(report.passed, "{:?}", report.failures);
        assert!(report.failures.is_empty());
        assert_eq!(report.json["kind"], "voice-hardware");
        assert_eq!(report.json["host_id"], "macos-apple-silicon");
        assert_eq!(report.json["metrics"]["speech_recall"], 0.95);
        assert!(report.json["passed"] == true);
        assert_eq!(report.json["corpus_sha256"], corpus_sha256());
        assert_eq!(
            corpus_sha256(),
            "931be73e3c69b025111bd4d0f057f2a69b2ff6dac63d4e5a5c115c3e12726692"
        );
    }

    #[test]
    fn missing_or_fallback_measurements_fail_with_reasons() {
        let report = evaluate_voice_qualification(QualificationInput {
            host: QualificationHost {
                commit: "abcdef012345".into(),
                platform: "linux".into(),
                arch: "x64".into(),
                memory_gib: 32.0,
                gpu_vram_gib: Some(24.0),
                gpu_vendor: Some("nvidia".into()),
            },
            microphone_class: MicrophoneClass::Usb,
            expected_speech_utterances: VOICE_QUALIFICATION_PHRASES.len(),
            recognized_speech_utterances: 20,
            noise_minutes: 10.0,
            false_noise_utterances: 0,
            transcript_wait_ms: vec![],
            interrupt_to_speech_stop_ms: vec![],
            vad_window_p95_ms: f64::INFINITY,
            vad_queue_lag_p95_ms: f64::INFINITY,
            vad_samples: 0,
            capture_vad: "energy-fallback".into(),
            models: ("voice".into(), "chat".into()),
            created_at: None,
        });
        assert!(!report.passed);
        assert!(report.json["metrics"]["vad_window_p95_ms"].is_null());
        assert!(report.failures.iter().any(|f| f.contains("silero-v5")));
        assert!(report.failures.iter().any(|f| f.contains("VAD samples")));
        assert!(report.failures.iter().any(|f| f.contains("interruption")));
        assert!(report.failures.iter().any(|f| f.contains("transcript")));
        assert_eq!(report.json["kind"], "voice-hardware");
        assert_eq!(report.json["schema_version"], 1);
    }

    #[test]
    fn linux_requires_nvidia_vram_and_memory_budgets_fail_closed() {
        let report = evaluate_voice_qualification(QualificationInput {
            host: QualificationHost {
                commit: "x".into(),
                platform: "linux".into(),
                arch: "x64".into(),
                memory_gib: 8.0,
                gpu_vram_gib: Some(8.0),
                gpu_vendor: Some("amd".into()),
            },
            microphone_class: MicrophoneClass::Usb,
            expected_speech_utterances: 20,
            recognized_speech_utterances: 10,
            noise_minutes: 1.0,
            false_noise_utterances: 10,
            transcript_wait_ms: vec![5000.0; 10],
            interrupt_to_speech_stop_ms: vec![900.0, 900.0, 900.0],
            vad_window_p95_ms: 80.0,
            vad_queue_lag_p95_ms: 400.0,
            vad_samples: 100,
            capture_vad: "silero-v5".into(),
            models: ("voice".into(), "chat".into()),
            created_at: None,
        });
        assert!(!report.passed);
        assert!(report.failures.iter().any(|f| f.contains("memory")));
        assert!(report.failures.iter().any(|f| f.contains("12 GiB")));
        assert!(report.failures.iter().any(|f| f.contains("NVIDIA GPU")));
        assert!(report.failures.iter().any(|f| f.contains("Speech recall")));
        assert!(report.failures.iter().any(|f| f.contains("False sustained")));
        assert!(report.failures.iter().any(|f| f.contains("Noise window")));
    }
    #[test]
    fn real_silero_diagnostics_are_measured_and_can_pass_the_beta_gate() {
        use super::super::silero::{SileroVadModel, StreamingSileroVad, VAD_SAMPLE_RATE};
        let model = SileroVadModel::shared().expect("bundled Silero model loads");
        let mut stream = StreamingSileroVad::new(model);
        for index in 0..120 {
            let window: Vec<f32> = (0..512)
                .map(|sample| {
                    let t = (index * 512 + sample) as f32 / VAD_SAMPLE_RATE as f32;
                    0.05 * (t * 2.0 * std::f32::consts::PI * 220.0).sin()
                })
                .collect();
            stream.push(&window, VAD_SAMPLE_RATE).expect("inference");
        }
        let diagnostics = stream.diagnostics();
        assert_eq!(diagnostics.processed_windows, 120);
        assert!(diagnostics.last_inference_ms > 0.0);
        assert!(diagnostics.average_inference_ms > 0.0);
        assert!(diagnostics.p95_inference_ms > 0.0);
        assert!(diagnostics.p95_queue_lag_ms > 0.0);
        let report = evaluate_voice_qualification(QualificationInput {
            host: mac_host(),
            microphone_class: MicrophoneClass::BuiltIn,
            expected_speech_utterances: VOICE_QUALIFICATION_PHRASES.len(),
            recognized_speech_utterances: 20,
            noise_minutes: 5.0,
            false_noise_utterances: 0,
            transcript_wait_ms: vec![420.0; 20],
            interrupt_to_speech_stop_ms: vec![80.0, 95.0, 110.0],
            vad_window_p95_ms: diagnostics.p95_inference_ms,
            vad_queue_lag_p95_ms: diagnostics.p95_queue_lag_ms,
            vad_samples: diagnostics.processed_windows,
            capture_vad: "silero-v5".into(),
            models: ("voice".into(), "chat".into()),
            created_at: None,
        });
        assert!(report.passed, "{:?}", report.failures);
        assert_eq!(report.json["capture_vad"], "silero-v5");
        assert!(report.json["metrics"]["vad_window_p95_ms"].as_f64().unwrap() > 0.0);
        assert!(
            report.json["metrics"]["vad_window_p95_ms"].as_f64().unwrap()
                <= VAD_WINDOW_P95_MS_MAX
        );
        assert!(
            report.json["metrics"]["vad_queue_lag_p95_ms"].as_f64().unwrap()
                <= VAD_QUEUE_LAG_P95_MS_MAX
        );
    }

    #[test]
    fn silero_label_with_missing_measurements_still_fails_closed() {
        let report = evaluate_voice_qualification(QualificationInput {
            host: mac_host(),
            microphone_class: MicrophoneClass::BuiltIn,
            expected_speech_utterances: VOICE_QUALIFICATION_PHRASES.len(),
            recognized_speech_utterances: 20,
            noise_minutes: 5.0,
            false_noise_utterances: 0,
            transcript_wait_ms: vec![500.0; 20],
            interrupt_to_speech_stop_ms: vec![100.0, 120.0, 140.0],
            vad_window_p95_ms: f64::INFINITY,
            vad_queue_lag_p95_ms: f64::INFINITY,
            vad_samples: 0,
            capture_vad: "silero-v5".into(),
            models: ("voice".into(), "chat".into()),
            created_at: None,
        });
        assert!(!report.passed);
        assert!(report.failures.iter().any(|f| f.contains("VAD window")));
        assert!(report.failures.iter().any(|f| f.contains("VAD queue lag")));
        assert!(report.failures.iter().any(|f| f.contains("VAD samples")));
        assert!(report.json["metrics"]["vad_window_p95_ms"].is_null());
        assert!(report.json["metrics"]["vad_queue_lag_p95_ms"].is_null());
    }

}
