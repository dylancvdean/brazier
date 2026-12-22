//! Live host resource probing (available memory, AC/battery power, CPU load)
//! used by the automation scheduler for resource-aware launch and model selection.

use std::{process::Command, time::Duration};

use serde::{Deserialize, Serialize};

use crate::hardware;

/// Point-in-time snapshot of live host resources relevant to background inference.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostResourceSnapshot {
    pub total_memory_bytes: Option<u64>,
    pub available_memory_bytes: Option<u64>,
    /// `Some(true)` on AC/mains power, `Some(false)` on battery, `None` if unknown.
    pub on_ac_power: Option<bool>,
    /// Battery charge percentage (0..=100) when a battery sensor is present.
    pub battery_percent: Option<u8>,
    /// 1-minute OS load average divided by logical CPU count (`0.0` = idle, `1.0` = saturated).
    pub cpu_load_ratio: Option<f64>,
    pub logical_cpus: usize,
}

/// Probe current host resources synchronously. Intended to be invoked off hot paths
/// or inside `tokio::task::spawn_blocking`.
pub fn probe() -> HostResourceSnapshot {
    let hw = hardware::detect();
    let logical_cpus = hw.logical_cpus.max(1);
    let total_memory_bytes = hw.memory_bytes;
    let available_memory_bytes = available_memory_bytes(total_memory_bytes);
    let (on_ac_power, battery_percent) = power_status();
    let cpu_load_ratio = load_average_1m().map(|load| (load / logical_cpus as f64).max(0.0));

    HostResourceSnapshot {
        total_memory_bytes,
        available_memory_bytes,
        on_ac_power,
        battery_percent,
        cpu_load_ratio,
        logical_cpus,
    }
}

/// GPU use at or above this percentage counts as busy.
pub const GPU_BUSY_PERCENT: u8 = 50;

/// How busy the GPU is, whichever program is using it.
///
/// Drawing a window can push one reading close to 100%, so a high reading is
/// taken again and the lowest one is returned. Only steady work stays high.
/// Blocks for up to a second.
pub fn gpu_busy_percent() -> Option<u8> {
    steady_reading(gpu_utilization, || {
        std::thread::sleep(Duration::from_millis(250));
    })
}

fn steady_reading(mut read: impl FnMut() -> Option<u8>, mut wait: impl FnMut()) -> Option<u8> {
    let mut lowest = read()?;
    for _ in 0..4 {
        if lowest < GPU_BUSY_PERCENT {
            break;
        }
        wait();
        lowest = lowest.min(read()?);
    }
    Some(lowest)
}

#[cfg(target_os = "macos")]
fn gpu_utilization() -> Option<u8> {
    let out = run_stdout("ioreg", &["-r", "-d", "1", "-c", "IOAccelerator"])?;
    parse_macos_gpu_utilization(&out)
}

#[cfg(target_os = "linux")]
fn gpu_utilization() -> Option<u8> {
    let amd = std::fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            std::fs::read_to_string(entry.path().join("device/gpu_busy_percent")).ok()
        })
        .filter_map(|text| highest_percent(&text))
        .max();
    amd.max(nvidia_utilization())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn gpu_utilization() -> Option<u8> {
    nvidia_utilization()
}

#[cfg(not(target_os = "macos"))]
fn nvidia_utilization() -> Option<u8> {
    let out = run_stdout(
        "nvidia-smi",
        &[
            "--query-gpu=utilization.gpu",
            "--format=csv,noheader,nounits",
        ],
    )?;
    highest_percent(&out)
}

/// The largest whole percentage in a list with one per line.
#[cfg(any(test, not(target_os = "macos")))]
fn highest_percent(text: &str) -> Option<u8> {
    text.lines()
        .filter_map(|line| line.trim().parse::<u8>().ok())
        .max()
        .map(|percent| percent.min(100))
}

/// The busiest GPU in `ioreg -r -d 1 -c IOAccelerator` output.
#[cfg(any(test, target_os = "macos"))]
fn parse_macos_gpu_utilization(output: &str) -> Option<u8> {
    output
        .split("\"Device Utilization %\"=")
        .skip(1)
        .filter_map(|rest| {
            let end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            rest[..end].parse::<u8>().ok()
        })
        .max()
        .map(|percent| percent.min(100))
}

fn run_stdout(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn available_memory_bytes(total_memory_bytes: Option<u64>) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let out = run_stdout("vm_stat", &[])?;
        parse_macos_vm_stat(&out, total_memory_bytes)
    }
    #[cfg(target_os = "linux")]
    {
        let _ = total_memory_bytes;
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        parse_linux_meminfo_available(&text)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = total_memory_bytes;
        None
    }
}

fn power_status() -> (Option<bool>, Option<u8>) {
    #[cfg(target_os = "macos")]
    {
        let Some(out) = run_stdout("pmset", &["-g", "batt"]) else {
            return (None, None);
        };
        parse_macos_pmset_batt(&out)
    }
    #[cfg(target_os = "linux")]
    {
        linux_power_status()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        (None, None)
    }
}

fn load_average_1m() -> Option<f64> {
    #[cfg(target_os = "macos")]
    {
        let out = run_stdout("sysctl", &["-n", "vm.loadavg"])?;
        parse_loadavg_1m(&out)
    }
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/loadavg").ok()?;
        parse_loadavg_1m(&text)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

#[cfg(target_os = "linux")]
fn linux_power_status() -> (Option<bool>, Option<u8>) {
    let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else {
        return (None, None);
    };
    let mut saw_battery = false;
    let mut mains_online = None;
    let mut battery_percent = None;
    let mut discharging = false;

    for entry in entries.flatten() {
        let dir = entry.path();
        let kind = std::fs::read_to_string(dir.join("type"))
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if kind == "mains" || kind == "usb" {
            if let Ok(online) = std::fs::read_to_string(dir.join("online")) {
                if online.trim() == "1" {
                    mains_online = Some(true);
                } else if mains_online.is_none() {
                    mains_online = Some(false);
                }
            }
        } else if kind == "battery" {
            saw_battery = true;
            if let Ok(cap) = std::fs::read_to_string(dir.join("capacity"))
                && let Ok(pct) = cap.trim().parse::<u8>()
            {
                battery_percent = Some(pct.min(100));
            }
            if let Ok(status) = std::fs::read_to_string(dir.join("status"))
                && status.trim().eq_ignore_ascii_case("discharging")
            {
                discharging = true;
            }
        }
    }

    let on_ac = if let Some(online) = mains_online {
        Some(online)
    } else if saw_battery {
        Some(!discharging)
    } else {
        // Desktop without any battery or AC sensor is mains-powered.
        None
    };
    (on_ac, battery_percent)
}

/// Parse `vm_stat` output on macOS and estimate available memory as
/// `(free + inactive + speculative + purgeable) * page_size`, clamped to `total`.
pub fn parse_macos_vm_stat(output: &str, total_memory_bytes: Option<u64>) -> Option<u64> {
    let mut page_size: u64 = 16_384;
    let mut free_pages: u64 = 0;
    let mut inactive_pages: u64 = 0;
    let mut speculative_pages: u64 = 0;
    let mut purgeable_pages: u64 = 0;
    let mut saw_any = false;

    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(idx) = trimmed.find("page size of ") {
            let rest = &trimmed[idx + "page size of ".len()..];
            if let Some(num) = rest.split_whitespace().next()
                && let Ok(parsed) = num.parse::<u64>()
                && parsed > 0
            {
                page_size = parsed;
            }
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let digits = value.trim().trim_end_matches('.');
        let Ok(pages) = digits.parse::<u64>() else {
            continue;
        };
        match key.trim() {
            "Pages free" => {
                free_pages = pages;
                saw_any = true;
            }
            "Pages inactive" => {
                inactive_pages = pages;
                saw_any = true;
            }
            "Pages speculative" => {
                speculative_pages = pages;
                saw_any = true;
            }
            "Pages purgeable" => {
                purgeable_pages = pages;
                saw_any = true;
            }
            _ => {}
        }
    }

    if !saw_any {
        return None;
    }
    let avail = free_pages
        .saturating_add(inactive_pages)
        .saturating_add(speculative_pages)
        .saturating_add(purgeable_pages)
        .saturating_mul(page_size);
    Some(match total_memory_bytes {
        Some(total) => avail.min(total),
        None => avail,
    })
}

/// Parse `pmset -g batt` output on macOS.
///
/// Example:
/// ```text
/// Now drawing from 'AC Power'
///  -InternalBattery-0 (id=12345)  87%; charging; 0:42 remaining present: true
/// ```
pub fn parse_macos_pmset_batt(output: &str) -> (Option<bool>, Option<u8>) {
    let lower = output.to_ascii_lowercase();
    let on_ac = if lower.contains("ac power") {
        Some(true)
    } else if lower.contains("battery power") {
        Some(false)
    } else {
        None
    };

    let mut percent = None;
    for token in output.split_whitespace() {
        let cleaned = token.trim_end_matches(';');
        if let Some(num) = cleaned.strip_suffix('%')
            && let Ok(pct) = num.parse::<u8>()
            && pct <= 100
        {
            percent = Some(pct);
            break;
        }
    }
    (on_ac, percent)
}

/// Parse `MemAvailable:` (or fallback `MemFree:` + `Cached:` + `Buffers:`) from `/proc/meminfo`.
pub fn parse_linux_meminfo_available(content: &str) -> Option<u64> {
    let mut mem_available_kb = None;
    let mut mem_free_kb = None;
    let mut buffers_kb = 0u64;
    let mut cached_kb = 0u64;

    for line in content.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(kb) = rest
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        match key.trim() {
            "MemAvailable" => mem_available_kb = Some(kb),
            "MemFree" => mem_free_kb = Some(kb),
            "Buffers" => buffers_kb = kb,
            "Cached" => cached_kb = kb,
            _ => {}
        }
    }

    let kb = mem_available_kb
        .or_else(|| mem_free_kb.map(|f| f.saturating_add(buffers_kb).saturating_add(cached_kb)))?;
    Some(kb.saturating_mul(1024))
}

/// Parse 1-minute load average from either macOS `sysctl -n vm.loadavg` (`{ 1.52 1.84 2.01 }`)
/// or Linux `/proc/loadavg` (`1.52 1.84 2.01 1/345 12345`).
pub fn parse_loadavg_1m(text: &str) -> Option<f64> {
    for token in text.split_whitespace() {
        let cleaned = token.trim_matches(|c| c == '{' || c == '}' || c == ',');
        if let Ok(val) = cleaned.parse::<f64>()
            && val.is_finite()
            && val >= 0.0
        {
            return Some(val);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_gpu_use_from_each_platform_tool() {
        let ioreg = r#""PerformanceStatistics" = {"Tiler Utilization %"=0,"Device Utilization %"=95,"Renderer Utilization %"=62}
            "PerformanceStatistics" = {"Device Utilization %"=7}"#;
        assert_eq!(parse_macos_gpu_utilization(ioreg), Some(95));
        assert_eq!(parse_macos_gpu_utilization("no GPU"), None);
        assert_eq!(highest_percent("3\n88\n"), Some(88));
        assert_eq!(highest_percent("[N/A]\n"), None);
    }

    #[test]
    fn a_short_gpu_spike_is_not_busy() {
        let lowest = |readings: &[u8]| {
            let mut readings = readings.iter().copied();
            steady_reading(|| readings.next(), || {})
        };
        assert_eq!(lowest(&[95, 0]), Some(0));
        assert_eq!(lowest(&[99, 97, 92, 98, 96]), Some(92));
        assert_eq!(lowest(&[]), None);
    }

    #[test]
    fn parses_macos_vm_stat_and_clamps_to_total() {
        let sample = "\
Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                               100000.
Pages active:                             400000.
Pages inactive:                           200000.
Pages speculative:                         10000.
Pages purgeable:                           40000.
";
        let avail = parse_macos_vm_stat(sample, Some(64 * 1024 * 1024 * 1024)).unwrap();
        assert_eq!(avail, 350_000 * 16_384);
    }

    #[test]
    fn parses_macos_pmset_batt() {
        let ac = "Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t92%; charged; 0:00 remaining\n";
        assert_eq!(parse_macos_pmset_batt(ac), (Some(true), Some(92)));

        let batt = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1)\t64%; discharging; 4:10 remaining\n";
        assert_eq!(parse_macos_pmset_batt(batt), (Some(false), Some(64)));

        let desktop = "Now drawing from 'AC Power'\n";
        assert_eq!(parse_macos_pmset_batt(desktop), (Some(true), None));
    }

    #[test]
    fn parses_linux_meminfo_and_loadavg() {
        let meminfo = "MemTotal:       32768000 kB\nMemFree:         2048000 kB\nMemAvailable:   16384000 kB\n";
        assert_eq!(
            parse_linux_meminfo_available(meminfo),
            Some(16_384_000 * 1024)
        );
        assert_eq!(parse_loadavg_1m("{ 2.45 1.98 1.75 }"), Some(2.45));
        assert_eq!(parse_loadavg_1m("0.72 0.80 0.65 1/412 9812"), Some(0.72));
    }
}
