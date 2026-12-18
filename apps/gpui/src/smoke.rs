//! Installed-package probe. The qualification schema calls the session task
//! the worker for compatibility with older desktop evidence.
use crate::{
    daemon::{Daemon, checked},
    session::{self, Event, Job},
};
use anyhow::{Context, Result, ensure};
use futures::StreamExt;
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    env,
    path::PathBuf,
    time::{Duration, Instant},
};

pub async fn run() -> Result<()> {
    let output = env::var("BRAZIER_PACKAGE_SMOKE_OUTPUT")?;
    let commit = env::var("BRAZIER_BUILD_COMMIT")?;
    let dir =
        PathBuf::from(env::var_os("BRAZIER_DATA_DIR").context("Set an isolated smoke directory")?);
    ensure!(dir.is_absolute(), "Expected absolute smoke data path");
    let exe = env::current_exe()?;
    let sibling = |name: &str| exe.with_file_name(format!("{name}{}", env::consts::EXE_SUFFIX));
    ensure!(sibling("brazier-safety").is_file(), "Missing safety helper");
    if cfg!(target_os = "linux") {
        ensure!(
            sibling("brazier-input-guard").is_file(),
            "Missing input guard"
        );
    }
    let api = Daemon::connect(&dir, &sibling("brazierd")).await?;
    ensure!(
        api.owns_child(),
        "Refusing to smoke test an existing daemon"
    );
    let capabilities = checked(api.request(Method::GET, "/api/v1/agent/capabilities"))
        .await?
        .json::<Value>()
        .await?;
    if cfg!(windows) {
        ensure!(
            capabilities["sandbox"]["sandboxed_execution"] == true,
            "AppContainer probe failed"
        )
    }
    let start = Instant::now();
    let (jobs, requests) = tokio::sync::mpsc::unbounded_channel();
    let (events, mut responses) = futures::channel::mpsc::unbounded();
    let worker = tokio::spawn(session::run(requests, events));
    jobs.send(Job::Refresh)
        .map_err(|_| anyhow::anyhow!("Session worker exited"))?;
    let first = responses.next().await;
    let library = match first {
        Some(Event::Scoped(_, _, event)) => *event,
        Some(other) => other,
        None => anyhow::bail!("No library response"),
    };
    ensure!(matches!(library, Event::Library(..)), "No library response");
    ensure!(
        matches!(
            responses.next().await,
            Some(Event::OperationFinished(_, _, _, _, Ok(())))
        ),
        "Refresh failed"
    );
    let ready = start.elapsed().as_millis();
    let start = Instant::now();
    let sessions = "/api/v1/agent/sessions";
    let created=checked(api.request(Method::POST,sessions).json(&json!({
        "title":"Package smoke","workspace_path":null,"model":"smoke:no-model","runtime_id":"simple","permission_mode":"sandbox-only"
    }))).await?.json::<Value>().await?;
    let id = created["id"].as_str().context("Missing session id")?;
    let opened = api.list(&format!("{sessions}/{id}/messages")).await;
    let elapsed = start.elapsed().as_millis();
    checked(api.request(Method::DELETE, &format!("{sessions}/{id}"))).await?;
    opened?;
    drop(jobs);
    worker.await?;
    let origin = api.origin().to_owned();
    drop(api);
    ensure!(
        reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()?
            .get(format!("{origin}/health"))
            .send()
            .await
            .is_err(),
        "Daemon still listening"
    );
    let artifact = match env::consts::OS {
        "windows" => "nsis",
        "macos" => "dmg",
        _ => "appimage",
    };
    let arch = match env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    };
    std::fs::write(
        output,
        serde_json::to_vec_pretty(&json!({
            "schema_version":1,"kind":"package-smoke","commit":commit,"frontend":"gpui","passed":true,
            "platform":env::consts::OS,"arch":arch,"artifact":artifact,
            "checks":{"daemon_started":true,"safety_helper_present":true,"windows_sandbox_probe":cfg!(windows),
            "worker_loaded":true,"session_opened":true,"worker_shutdown":true,"session_deleted":true,
            "daemon_stopped":true,"clean_shutdown":true},
            "metrics":{"agent_worker_ready_ms":ready,"agent_session_open_ms":elapsed}
        }))?,
    )?;
    Ok(())
}

// Exercise real AppKit appearance notifications without changing system preferences.
#[cfg(target_os = "macos")]
pub fn appearance(window: &mut gpui_kit::Window, cx: &mut gpui_kit::App) {
    use crate::ember::{PALETTES, hex};
    use gpui_kit::{
        Hsla,
        WindowAppearance::{Dark, Light},
        component::{ActiveTheme, ThemeMode},
        rgb, rgba,
    };
    let (dark, light, _, fill) =
        crate::settings::appearance::colors(&crate::settings::appearance::load()["accent"]);
    let initial = cx.window_appearance();
    let opposite = if ThemeMode::from(initial) == ThemeMode::Dark {
        Light
    } else {
        Dark
    };
    window
        .spawn(cx, async move |cx| {
            for (expected, next) in [
                (initial, Some(Light)),
                (Light, Some(Dark)),
                (Dark, Some(opposite)),
                (opposite, None),
                (initial, None),
            ] {
                cx.background_executor()
                    .timer(Duration::from_millis(600))
                    .await;
                cx.update(|window, cx| {
                    let mode = ThemeMode::from(expected);
                    eprintln!(
                        "expected {mode:?}, window {:?}, theme {:?}",
                        window.appearance(),
                        cx.theme().mode
                    );
                    let (palette, accent, tint) = if mode == ThemeMode::Dark {
                        (&PALETTES.dark, dark, Hsla::from(rgb(fill)))
                    } else {
                        let palette = &PALETTES.light;
                        let opacity = (hex(palette.accent_soft) & 0xff) as f32 / 255.;
                        (palette, light, Hsla::from(rgb(light)).opacity(opacity))
                    };
                    let theme = cx.theme();
                    let accent = Hsla::from(rgb(accent));
                    if ThemeMode::from(window.appearance()) != mode
                        || theme.mode != mode
                        || theme.button_primary != accent
                        || theme.slider_bar != accent
                        || theme.accent != tint
                        || theme.tokens.accent.color != tint
                        || theme.overlay != Hsla::from(rgba(hex(palette.overlay)))
                    {
                        std::process::exit(1);
                    }
                    cx.set_window_appearance(next);
                })
                .expect("appearance probe window closed");
            }
            cx.update(|_, cx| cx.quit()).expect("quit appearance probe");
        })
        .detach();
}
