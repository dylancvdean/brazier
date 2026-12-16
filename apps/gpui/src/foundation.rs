//! Shared, UI-agnostic foundation helpers for the GPUI client.
#![allow(dead_code)]
//!
//! These helpers deliberately avoid reaching into domain state. They are
//! re-exported from [`crate::ember`] so pages can use one shared import for
//! formatting, validation, feedback, and shortcut labels.

use chrono::{DateTime, Datelike, Local, TimeZone, Utc};
use std::collections::HashMap;
use std::time::{Duration, Instant};

// ── Date, time and duration formatting ─────────────────────────────────────

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn clock(hour: u32, minute: u32) -> String {
    let suffix = if hour >= 12 { "PM" } else { "AM" };
    let hour = match hour % 12 {
        0 => 12,
        h => h,
    };
    format!("{hour}:{minute:02} {suffix}")
}

/// Human-readable local date and time, for example `Dec 15, 2026 · 3:42 PM`.
pub fn format_local_datetime(dt: DateTime<Local>) -> String {
    use chrono::Timelike;
    format!(
        "{} {}, {} · {}",
        MONTHS[dt.month0() as usize],
        dt.day(),
        dt.year(),
        clock(dt.hour(), dt.minute())
    )
}

/// Format Unix seconds in the local timezone. Invalid timestamps fall back to
/// an em dash so UI never exposes raw epoch values.
pub fn format_datetime_secs(secs: i64) -> String {
    Local
        .timestamp_opt(secs, 0)
        .single()
        .map(format_local_datetime)
        .unwrap_or_else(|| "—".into())
}

/// Format Unix milliseconds in the local timezone.
pub fn format_datetime_millis(millis: i64) -> String {
    Local
        .timestamp_millis_opt(millis)
        .single()
        .map(format_local_datetime)
        .unwrap_or_else(|| "—".into())
}

/// Parse an RFC 3339 timestamp, or a Unix seconds/milliseconds string, and
/// render it in local time. Unparseable input is returned unchanged.
pub fn humanize_timestamp(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return format_local_datetime(dt.with_timezone(&Local));
    }
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f"))
    {
        return format_local_datetime(naive.and_utc().with_timezone(&Local));
    }
    if let Ok(seconds) = raw.parse::<i64>() {
        let millis = if raw.len() >= 13 {
            seconds
        } else {
            seconds * 1000
        };
        return format_datetime_millis(millis);
    }
    raw.to_owned()
}

/// Relative timestamp such as `just now`, `5m ago`, or `in 2h`.
pub fn relative_time(epoch_secs: i64, now_secs: i64) -> String {
    let delta = now_secs - epoch_secs;
    let future = delta < 0;
    let abs = delta.unsigned_abs();
    let value = if abs < 45 {
        "just now".to_owned()
    } else if abs < 3600 {
        format!("{}m", abs / 60)
    } else if abs < 86_400 {
        format!("{}h", abs / 3600)
    } else if abs < 604_800 {
        format!("{}d", abs / 86_400)
    } else {
        format!("{}w", abs / 604_800)
    };
    if value == "just now" || abs < 45 {
        value
    } else if future {
        format!("in {value}")
    } else {
        format!("{value} ago")
    }
}

/// Compact human-readable elapsed duration, for example `500 ms`, `45s`,
/// `2m 5s`, `1h 4m`, or `2d 3h`.
pub fn format_elapsed(duration: Duration) -> String {
    let millis = duration.as_millis();
    if millis < 1_000 {
        return format!("{millis} ms");
    }
    let secs = duration.as_secs();
    if secs < 60 {
        return format!("{secs}s");
    }
    let minutes = secs / 60;
    let seconds = secs % 60;
    if minutes < 60 {
        return if seconds == 0 {
            format!("{minutes}m")
        } else {
            format!("{minutes}m {seconds}s")
        };
    }
    let hours = minutes / 60;
    let minutes = minutes % 60;
    if hours < 24 {
        return if minutes == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {minutes}m")
        };
    }
    let days = hours / 24;
    let hours = hours % 24;
    if hours == 0 {
        format!("{days}d")
    } else {
        format!("{days}d {hours}h")
    }
}

pub fn format_elapsed_secs(secs: u64) -> String {
    format_elapsed(Duration::from_secs(secs))
}

pub fn now_unix_secs() -> i64 {
    Utc::now().timestamp()
}

/// Localized clock time (for example `3:42 PM`) for a Unix timestamp.
pub fn format_clock_local_secs(secs: i64) -> String {
    use chrono::Timelike;
    Local
        .timestamp_opt(secs, 0)
        .single()
        .map(|dt| clock(dt.hour(), dt.minute()))
        .unwrap_or_else(|| "—".into())
}

// ── Numeric fields ─────────────────────────────────────────────────────────

fn format_number(value: f64, integer: bool) -> String {
    if integer {
        format!("{}", value.round() as i64)
    } else {
        let mut text = format!("{value}");
        if text.contains('.') {
            while text.ends_with('0') {
                text.pop();
            }
            if text.ends_with('.') {
                text.pop();
            }
        }
        text
    }
}

/// Validated numeric field specification. The same rules can validate on
/// blur/Enter, clamp user input, and format an inline error message.
///
/// Domain agents can subscribe to an [`InputState`]'s [`InputEvent`] and call
/// [`NumericField::should_commit`] so Enter or blur commits once:
///
/// ```ignore
/// if field.should_commit(event) {
///     match field.commit(input.read(cx).value().as_ref()) {
///         NumericCommit::Value(value) => set_value(value),
///         NumericCommit::Empty => clear_value(),
///         NumericCommit::Invalid(message) => show_error(message),
///     }
/// }
/// ```
///
/// [`InputState`]: gpui_kit::component::input::InputState
/// [`InputEvent`]: gpui_kit::component::input::InputEvent
#[derive(Clone, Debug)]
pub struct NumericField {
    pub label: String,
    pub min: f64,
    pub max: f64,
    pub integer: bool,
    pub optional: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NumericCommit {
    Value(f64),
    Empty,
    Invalid(String),
}

impl NumericField {
    pub fn integer(label: impl Into<String>, min: i64, max: i64) -> Self {
        Self {
            label: label.into(),
            min: min as f64,
            max: max as f64,
            integer: true,
            optional: false,
        }
    }

    pub fn optional_integer(label: impl Into<String>, min: i64, max: i64) -> Self {
        Self {
            optional: true,
            ..Self::integer(label, min, max)
        }
    }

    pub fn decimal(label: impl Into<String>, min: f64, max: f64) -> Self {
        Self {
            label: label.into(),
            min,
            max,
            integer: false,
            optional: false,
        }
    }

    pub fn range_message(&self) -> String {
        if self.integer {
            format!(
                "{} must be a whole number between {} and {}.",
                self.label, self.min, self.max
            )
        } else {
            format!(
                "{} must be between {} and {}.",
                self.label, self.min, self.max
            )
        }
    }

    pub fn clamp(&self, value: f64) -> f64 {
        let value = value.clamp(self.min, self.max);
        if self.integer { value.round() } else { value }
    }

    /// Strict validation with a user-facing range message.
    pub fn parse(&self, raw: &str) -> Result<Option<f64>, String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return if self.optional {
                Ok(None)
            } else {
                Err(format!("{} is required.", self.label))
            };
        }
        let value = if self.integer {
            raw.parse::<i64>()
                .map(|value| value as f64)
                .map_err(|_| self.range_message())?
        } else {
            let value = raw.parse::<f64>().map_err(|_| self.range_message())?;
            if !value.is_finite() {
                return Err(self.range_message());
            }
            value
        };
        if value < self.min || value > self.max {
            return Err(self.range_message());
        }
        Ok(Some(value))
    }

    /// Parse and clamp valid numbers into the allowed range. Non-numeric text
    /// still produces a range error; use [`Self::parse`] when out-of-range
    /// values should be rejected instead of corrected.
    pub fn commit_clamped(&self, raw: &str) -> Result<Option<f64>, String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return if self.optional {
                Ok(None)
            } else {
                Err(format!("{} is required.", self.label))
            };
        }
        let value = if self.integer {
            raw.parse::<i64>()
                .map(|value| value as f64)
                .map_err(|_| self.range_message())?
        } else {
            let value = raw.parse::<f64>().map_err(|_| self.range_message())?;
            if !value.is_finite() {
                return Err(self.range_message());
            }
            value
        };
        Ok(Some(self.clamp(value)))
    }

    /// Validate input for commit-on-blur/Enter handling.
    pub fn commit(&self, raw: &str) -> NumericCommit {
        match self.parse(raw) {
            Ok(Some(value)) => NumericCommit::Value(value),
            Ok(None) => NumericCommit::Empty,
            Err(message) => NumericCommit::Invalid(message),
        }
    }

    pub fn normalize(&self, value: f64) -> String {
        format_number(self.clamp(value), self.integer)
    }

    /// Enter (without Shift) or focus loss commits the field. Character
    /// composition and content changes are ignored.
    pub fn should_commit(&self, event: &gpui_kit::component::input::InputEvent) -> bool {
        matches!(
            event,
            gpui_kit::component::input::InputEvent::PressEnter { shift: false, .. }
                | gpui_kit::component::input::InputEvent::Blur
        )
    }

    /// Validate and write a normalized value back into an input entity.
    pub fn commit_into_input(
        &self,
        raw: &str,
        input: &gpui_kit::Entity<gpui_kit::component::input::InputState>,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::App,
    ) -> Result<Option<f64>, String> {
        let value = self.commit_clamped(raw)?;
        let normalized = value.map(|v| self.normalize(v)).unwrap_or_default();
        input.update(cx, |state, cx| state.set_value(normalized, window, cx));
        Ok(value)
    }
}

/// Format a decimal for an editable field without exposing binary floating
/// point noise such as `0.699999988079071`. Six decimal places keeps useful
/// sampling precision while presenting a human authored value.
pub fn format_decimal(value: f64) -> String {
    if !value.is_finite() {
        return String::new();
    }
    let rounded = (value * 1_000_000.0).round() / 1_000_000.0;
    let mut text = format!("{rounded}");
    if text.contains('.') {
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
    }
    text
}

pub fn clamp_number(value: f64, min: f64, max: f64) -> f64 {
    value.clamp(min, max)
}

pub fn parse_bounded_integer(label: &str, raw: &str, min: i64, max: i64) -> Result<i64, String> {
    let field = NumericField::integer(label, min, max);
    match field.parse(raw)? {
        Some(value) => Ok(value as i64),
        None => Err(format!("{label} is required.")),
    }
}

pub fn parse_bounded_decimal(label: &str, raw: &str, min: f64, max: f64) -> Result<f64, String> {
    let field = NumericField::decimal(label, min, max);
    match field.parse(raw)? {
        Some(value) => Ok(value),
        None => Err(format!("{label} is required.")),
    }
}

// ── Inline confirmation state ──────────────────────────────────────────────

/// Disarming state for destructive inline confirmations.
///
/// Sticky "click twice" state is easy to leave armed forever. This helper owns
/// a single pending action, expires it after [`Self::TIMEOUT`], and can be
/// disarmed by Escape, focus loss, navigation, or any other event. Callers
/// should also ignore held keyboard repeats while armed.
#[derive(Clone, Debug, Default)]
pub struct InlineConfirm {
    active: Option<String>,
    expires_at: Option<Instant>,
}

impl InlineConfirm {
    pub const TIMEOUT: Duration = Duration::from_secs(4);

    pub fn arm(&mut self, key: impl Into<String>) {
        self.arm_at(key, Instant::now());
    }

    pub fn arm_at(&mut self, key: impl Into<String>, now: Instant) {
        self.active = Some(key.into());
        self.expires_at = Some(now + Self::TIMEOUT);
    }

    pub fn disarm(&mut self) -> bool {
        let was_armed = self.active.take().is_some();
        self.expires_at = None;
        was_armed
    }

    pub fn active(&self) -> Option<&str> {
        self.active.as_deref()
    }

    pub fn is_armed(&self) -> bool {
        self.active.is_some() && self.expires_at.is_some_and(|at| Instant::now() < at)
    }

    /// Whether `key` is the armed item. Does not check wall-clock expiry;
    /// call [`Self::expire`] from a timer or render path to disarm stale state.
    pub fn matches(&self, key: &str) -> bool {
        self.active.as_deref() == Some(key)
    }

    pub fn is_armed_for(&self, key: &str) -> bool {
        self.matches(key) && self.is_armed()
    }

    /// Disarm if `key` matches, returning whether it was armed for `key`.
    pub fn cancel_if(&mut self, key: &str) -> bool {
        if self.matches(key) {
            self.disarm();
            true
        } else {
            false
        }
    }

    /// Consume a matching confirmation click. Expired confirmations do not
    /// confirm.
    pub fn take(&mut self, key: &str) -> bool {
        let valid = self.is_armed_for(key);
        if valid || self.matches(key) {
            self.disarm();
        }
        valid
    }

    /// Check the timeout and disarm when expired. Returns true when state
    /// changed so the caller can notify its view.
    pub fn expire(&mut self, now: Instant) -> bool {
        if self.active.is_some() && self.expires_at.is_some_and(|at| now >= at) {
            self.disarm()
        } else {
            false
        }
    }

    /// Keyboard repeats must not re-arm or confirm an inline destructive
    /// action while one is armed.
    pub fn suppress_repeat(&self, is_held: bool) -> bool {
        is_held && self.active.is_some()
    }
}

// ── Copy feedback state ────────────────────────────────────────────────────

/// Tracks which copy actions currently show their temporary "Copied" state.
/// Timers compare their token so an older timeout cannot clear a newer copy.
#[derive(Default)]
pub struct CopyFeedback {
    tokens: HashMap<String, u64>,
    next: u64,
}

impl CopyFeedback {
    pub const DURATION: Duration = Duration::from_millis(1500);

    pub fn mark(&mut self, key: impl Into<String>) -> u64 {
        self.next = self.next.wrapping_add(1);
        let token = self.next;
        self.tokens.insert(key.into(), token);
        token
    }

    pub fn is_copied(&self, key: &str) -> bool {
        self.tokens.contains_key(key)
    }

    pub fn clear(&mut self, key: &str) {
        self.tokens.remove(key);
    }

    /// Clear the copied state when the timer still owns the latest token.
    pub fn expire(&mut self, key: &str, token: u64) -> bool {
        if self.tokens.get(key) == Some(&token) {
            self.tokens.remove(key);
            true
        } else {
            false
        }
    }
}

// ── Shortcut labels ────────────────────────────────────────────────────────

/// Platform-aware shortcut label: macOS uses `⌘`/`⇧` symbols, Windows and
/// Linux spell out `Ctrl+` and `Shift+`.
pub fn shortcut_label(key: &str, shift: bool) -> String {
    let key = match key {
        "," => ",",
        "." => ".",
        other => other,
    };
    #[cfg(target_os = "macos")]
    {
        if shift {
            format!("⇧⌘{}", key.to_uppercase())
        } else {
            format!("⌘{}", key.to_uppercase())
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        if shift {
            format!("Ctrl+Shift+{}", key.to_uppercase())
        } else {
            format!("Ctrl+{}", key.to_uppercase())
        }
    }
}

// ── Text truncation and color contrast ─────────────────────────────────────

/// Character-budget middle truncation for paths, hashes and identifiers,
/// preserving both the start and end. For rendered text prefer
/// `ember::middle_ellipsis`, which uses GPUI's native middle ellipsis.
pub fn middle_truncate(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    if max_chars <= 1 {
        return "…".into();
    }
    let available = max_chars - 1;
    let front = available.div_ceil(2);
    let back = available - front;
    let start: String = text.chars().take(front).collect();
    let end: String = text
        .chars()
        .rev()
        .take(back)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{start}…{end}")
}

fn srgb_channel(channel: f32) -> f32 {
    if channel <= 0.04045 {
        channel / 12.92
    } else {
        ((channel + 0.055) / 1.055).powf(2.4)
    }
}

/// WCAG relative luminance of an sRGB hex color.
pub fn relative_luminance(hex: u32) -> f32 {
    let r = srgb_channel(((hex >> 16) & 0xff) as f32 / 255.);
    let g = srgb_channel(((hex >> 8) & 0xff) as f32 / 255.);
    let b = srgb_channel((hex & 0xff) as f32 / 255.);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Pick a dark or light foreground with better contrast on `background`.
pub fn contrast_ink_rgb(background: u32) -> u32 {
    let luminance = relative_luminance(background);
    let dark = relative_luminance(0x111111);
    let light = relative_luminance(0xffffff);
    let dark_contrast = (luminance + 0.05) / (dark + 0.05);
    let light_contrast = (light + 0.05) / (luminance + 0.05);
    if dark_contrast >= light_contrast {
        0x111111
    } else {
        0xffffff
    }
}

// ── Human-readable errors ─────────────────────────────────────────────────

fn status_code_and_detail(text: &str) -> Option<(u16, String)> {
    let bytes = text.as_bytes();
    for i in 0..bytes.len().saturating_sub(3) {
        if !bytes[i].is_ascii_digit() {
            continue;
        }
        if i > 0 && (bytes[i - 1].is_ascii_digit() || bytes[i - 1] == b':') {
            continue;
        }
        let code = &text[i..i + 3];
        if !code.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if bytes.get(i + 3) != Some(&b' ') {
            continue;
        }
        let Some(code) = code.parse::<u16>().ok().filter(|c| (400..600).contains(c)) else {
            continue;
        };
        // Consume the reason phrase (for example `Unauthorized`) and any
        // following `· server message` text.
        let mut rest = text[i + 4..].trim();
        if let Some((reason, detail)) = rest.split_once(" · ") {
            if reason.split_whitespace().count() <= 3 {
                rest = detail.trim();
            }
        }
        return Some((code, rest.to_owned()));
    }
    None
}

/// Rewrite transport, HTTP and anyhow-chain errors into a useful sentence.
/// Callers should keep the raw error available for copying or expanding.
pub fn humanize_error(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    let text = raw.replace("\r\n", "\n");
    let lower_full = text.to_lowercase();
    if let Some((prefix, suffix)) = text.split_once(" · ") {
        let prefix = prefix.trim();
        let suffix = suffix.trim();
        if prefix.starts_with(|c: char| c.is_ascii_uppercase())
            && !prefix.contains("http")
            && !prefix.contains("error sending")
        {
            let friendly = humanize_error(suffix);
            return if friendly == suffix {
                format!("{prefix} · {suffix}")
            } else {
                format!("{prefix} · {friendly}")
            };
        }
    }
    if lower_full.contains("different identity")
        || lower_full.contains("identity_changed")
        || lower_full.contains("unexpected host identity")
    {
        return "The host at this address has a different identity than the saved connection. Verify it is the host you meant to reach before connecting again.".into();
    }
    if let Some((code, detail)) = status_code_and_detail(&text) {
        let detail = detail
            .rsplit(" · ")
            .next()
            .unwrap_or_default()
            .trim()
            .trim_end_matches('.');
        let detail = if matches!(
            detail,
            "Bad Request"
                | "Unauthorized"
                | "Payment Required"
                | "Forbidden"
                | "Not Found"
                | "Method Not Allowed"
                | "Conflict"
                | "Request Timeout"
                | "Too Many Requests"
                | "Internal Server Error"
                | "Bad Gateway"
                | "Service Unavailable"
                | "Gateway Timeout"
        ) {
            ""
        } else {
            detail
        };
        return match code {
            401 | 403 => {
                "Your access to this host was rejected. Check the API key or pair this device again."
                    .into()
            }
            404 => {
                if detail.is_empty() {
                    "The host could not find what was requested.".into()
                } else {
                    format!("The host could not find it: {detail}.")
                }
            }
            409 => {
                if detail.is_empty() {
                    "The host reported a conflict with the current state.".into()
                } else {
                    format!("The host could not apply that change: {detail}.")
                }
            }
            429 => "The host is limiting requests right now. Wait a moment and try again.".into(),
            408 | 504 => {
                "The host took too long to respond. Check the connection and try again.".into()
            }
            500..=599 => {
                if detail.is_empty() {
                    "The host ran into an internal problem. Try again or check its logs.".into()
                } else {
                    format!("The host ran into a problem: {detail}.")
                }
            }
            _ => {
                if detail.is_empty() {
                    format!("The host rejected the request (HTTP {code}).")
                } else {
                    format!("The host rejected the request: {detail}.")
                }
            }
        };
    }
    if lower_full.contains("connection refused")
        || lower_full.contains("tcp connect error")
        || lower_full.contains("actively refused")
    {
        return "Could not connect to the host. Make sure Brazier is running on it and the address is reachable.".into();
    }
    if lower_full.contains("dns error")
        || lower_full.contains("failed to lookup address")
        || lower_full.contains("name or service not known")
        || lower_full.contains("nodename nor servname")
    {
        return "Could not find that host. Check the address and your network connection.".into();
    }
    if lower_full.contains("timed out")
        || lower_full.contains("timeout")
        || lower_full.contains("deadline has elapsed")
    {
        return "The host took too long to respond. Check the connection and try again.".into();
    }
    if lower_full.contains("certificate")
        || lower_full.contains("tls")
        || lower_full.contains("handshake failure")
    {
        return "The secure connection to this host could not be verified. Check its certificate fingerprint or address.".into();
    }
    if lower_full.contains("error sending request")
        || lower_full.contains("network is unreachable")
        || lower_full.contains("no route to host")
        || lower_full.contains("connection reset")
        || lower_full.contains("broken pipe")
        || lower_full.contains("connect error")
        || lower_full.contains("host unavailable")
    {
        return "Could not reach the host. Check your network connection and that the host is running.".into();
    }
    if lower_full.contains("caused by:") {
        let cleaned: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.eq_ignore_ascii_case("caused by:"))
            .map(|line| line.strip_prefix("Caused by:").unwrap_or(line).trim())
            .collect();
        if let Some(first) = cleaned.first() {
            return humanize_error(first);
        }
    }
    let first = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or(&text);
    if first.contains("http://") || first.contains("https://") || first.starts_with("error ") {
        return "Could not reach the host. Check your network connection and try again.".into();
    }
    if first == text {
        text
    } else {
        first.to_owned()
    }
}

/// Humanize an [`anyhow::Error`] including its context chain.
pub fn humanize_anyhow(error: &anyhow::Error) -> String {
    humanize_error(&format!("{error:#}"))
}

/// Split a raw error into a friendly summary and, when the raw text carries
/// more detail, the original text for copying or expanding.
pub fn error_summary_and_details(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }
    let summary = humanize_error(trimmed);
    let details = (summary != trimmed).then(|| raw.to_owned());
    (summary, details)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_dates_and_elapsed_durations() {
        assert!(format_datetime_secs(0).contains("19"));
        assert_eq!(humanize_timestamp("not a date"), "not a date");
        assert!(humanize_timestamp("2026-12-15 15:42:00").contains("Dec 15, 2026"));
        let parsed = chrono::DateTime::parse_from_rfc3339("2026-12-15T15:42:00Z").unwrap();
        let rendered = humanize_timestamp("2026-12-15T15:42:00Z");
        assert!(rendered.contains("Dec 15, 2026"));
        assert_eq!(
            format_local_datetime(parsed.with_timezone(&Local)),
            rendered
        );
        assert_eq!(format_elapsed(Duration::from_millis(500)), "500 ms");
        assert_eq!(format_elapsed(Duration::from_secs(45)), "45s");
        assert_eq!(format_elapsed(Duration::from_secs(125)), "2m 5s");
        assert_eq!(format_elapsed(Duration::from_secs(3900)), "1h 5m");
        assert_eq!(format_elapsed_secs(90), "1m 30s");
        assert!(
            format_clock_local_secs(0).contains("PM") || format_clock_local_secs(0).contains("AM")
        );
        assert_eq!(relative_time(100, 100), "just now");
        assert_eq!(relative_time(100, 400), "5m ago");
        assert_eq!(relative_time(500, 100), "in 6m");
    }

    #[test]
    fn numeric_fields_validate_clamp_and_format_errors() {
        let integer = NumericField::integer("Port", 1, 65535);
        assert_eq!(integer.parse(" 8080 "), Ok(Some(8080.)));
        assert_eq!(integer.clamp(70000.), 65535.);
        assert_eq!(integer.normalize(8080.), "8080");
        assert_eq!(
            integer.parse("0").unwrap_err(),
            "Port must be a whole number between 1 and 65535."
        );
        assert_eq!(
            integer.parse("abc").unwrap_err(),
            "Port must be a whole number between 1 and 65535."
        );
        assert!(matches!(integer.commit("8080"), NumericCommit::Value(v) if v == 8080.));
        let optional = NumericField::optional_integer("Threads", 1, 64);
        assert_eq!(optional.parse(""), Ok(None));
        assert_eq!(optional.commit(""), NumericCommit::Empty);
        assert_eq!(optional.commit_clamped("200"), Ok(Some(64.)));
        let decimal = NumericField::decimal("Temperature", 0., 2.);
        assert_eq!(decimal.normalize(0.70), "0.7");
        assert_eq!(
            decimal.parse("2.5").unwrap_err(),
            "Temperature must be between 0 and 2."
        );
        assert_eq!(parse_bounded_integer("Layers", "-1", -1, 999), Ok(-1));
        assert_eq!(parse_bounded_decimal("Top P", "0.9", 0., 1.), Ok(0.9));
    }

    #[test]
    fn inline_confirm_disarms_on_timeout_and_matches_keys() {
        let mut confirm = InlineConfirm::default();
        let start = Instant::now();
        confirm.arm_at("chat-1", start);
        assert!(confirm.is_armed_for("chat-1"));
        assert!(!confirm.is_armed_for("chat-2"));
        assert!(confirm.cancel_if("chat-1"));
        assert!(!confirm.is_armed());
        confirm.arm_at("chat-1", start);
        assert!(!confirm.expire(start + Duration::from_secs(1)));
        assert!(confirm.expire(start + InlineConfirm::TIMEOUT));
        assert!(!confirm.take("chat-1"));
        assert!(confirm.suppress_repeat(false) == false);
        confirm.arm("chat-1");
        assert!(confirm.suppress_repeat(true));
    }

    #[test]
    fn copy_feedback_tokens_ignore_stale_timeouts() {
        let mut feedback = CopyFeedback::default();
        let first = feedback.mark("copy-url");
        assert!(feedback.is_copied("copy-url"));
        let second = feedback.mark("copy-url");
        assert!(!feedback.expire("copy-url", first));
        assert!(feedback.is_copied("copy-url"));
        assert!(feedback.expire("copy-url", second));
        assert!(!feedback.is_copied("copy-url"));
    }

    #[test]
    fn middle_truncation_and_contrast_helpers() {
        assert_eq!(middle_truncate("abcdef", 6), "abcdef");
        assert_eq!(middle_truncate("abcdefgh", 5), "ab…gh");
        assert_eq!(
            middle_truncate("/Users/dylan/very/long/path/model.gguf", 18),
            "/Users/dy…del.gguf"
        );
        assert_eq!(contrast_ink_rgb(0x000000), 0xffffff);
        assert_eq!(contrast_ink_rgb(0xffffff), 0x111111);
        assert_eq!(contrast_ink_rgb(0xff8a3d), 0x111111);
        assert!(relative_luminance(0xffffff) > relative_luminance(0x000000));
    }

    #[test]
    fn errors_are_humanized_but_keep_meaningful_context() {
        assert_eq!(
            humanize_error(
                "error sending request for url (https://example.org/api/v1/daemon/info)"
            ),
            "Could not reach the host. Check your network connection and that the host is running."
        );
        assert!(
            humanize_error("tcp connect error: Connection refused (os error 61)")
                .contains("Could not connect to the host")
        );
        assert!(
            humanize_error("dns error: failed to lookup address information")
                .contains("Could not find that host")
        );
        assert!(humanize_error("operation timed out").contains("too long to respond"));
        assert!(
            humanize_error("401 Unauthorized · invalid api key")
                .contains("access to this host was rejected")
        );
        assert!(
            humanize_error("404 Not Found · The daemon could not find it")
                .contains("could not find")
        );
        assert!(humanize_error("502 Bad Gateway").contains("internal problem"));
        assert!(
            humanize_error(
                "The host at this address has a different identity than the saved connection."
            )
            .contains("different identity")
        );
        assert_eq!(
            humanize_error(
                "Could not save preferences · error sending request for url (https://x)"
            ),
            "Could not save preferences · Could not reach the host. Check your network connection and that the host is running."
        );
        assert_eq!(
            humanize_error("Chat stream failed: llama-server crashed\nstderr details"),
            "Chat stream failed: llama-server crashed"
        );
    }

    #[test]
    fn shortcut_labels_are_platform_aware() {
        #[cfg(target_os = "macos")]
        {
            assert_eq!(shortcut_label("b", false), "⌘B");
            assert_eq!(shortcut_label("m", true), "⇧⌘M");
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert_eq!(shortcut_label("b", false), "Ctrl+B");
            assert_eq!(shortcut_label("m", true), "Ctrl+Shift+M");
        }
    }
}
