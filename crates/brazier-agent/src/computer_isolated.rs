//! An isolated Linux desktop for Computer Use.
//!
//! A headless KWin, its own D-Bus, PipeWire and KDE portal run beside the
//! person's desktop, out of their sight and away from their pointer and
//! keyboard. The portal client that drives the real desktop drives this one.
//!
//! This keeps an agent out of the person's way. It is not a security boundary:
//! apps in it run as the same user and can read and change the same files.
//!
//! Everything runs in one PID namespace whose first process is
//! `computer_isolated.sh`. That script ends when Brazier closes its pipe or is
//! killed, and the kernel then ends every other process in the namespace.

use std::{
    ffi::OsString,
    os::unix::fs::DirBuilderExt as _,
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

use brazier_protocol::computer_types::{
    ComputerAction, ComputerActionResult, ComputerActionStatus, ComputerViewport,
};
use tokio::{
    io::AsyncWriteExt as _,
    process::{Child, ChildStdin, Command},
    sync::Mutex,
};
use uuid::Uuid;

use crate::{
    agent_sandbox::is_secret_env,
    computer_browser::ActionCancel,
    computer_desktop::{cancellable_desktop_sleep, png_result, result, wayland_action},
    computer_portal::Portal,
};

const SUPERVISOR: &str = include_str!("computer_isolated.sh");
const PORTAL_BACKEND: &str =
    "/usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.kde.service";
const START: Duration = Duration::from_secs(20);
/// How long the portal may refuse a session while it is starting.
const PORTAL: Duration = Duration::from_secs(10);
const STOP: Duration = Duration::from_secs(5);
/// How long a command has to fail before it counts as started.
const LAUNCH: Duration = Duration::from_millis(700);

/// Variables that point at the person's own desktop, or at the libraries inside
/// Brazier's AppImage, which the system's programs must not load.
const DROPPED_ENV: [&str; 13] = [
    "APPDIR",
    "APPIMAGE",
    "LD_LIBRARY_PATH",
    "DISPLAY",
    "WAYLAND_SOCKET",
    "SESSION_MANAGER",
    "GDK_BACKEND",
    "QT_QPA_PLATFORM",
    "SDL_VIDEODRIVER",
    "PIPEWIRE_REMOTE",
    "PIPEWIRE_RUNTIME_DIR",
    "PULSE_SERVER",
    "ZDOTDIR",
];

pub struct IsolatedDesktop {
    dir: PathBuf,
    portal: Portal,
    child: Mutex<Child>,
    /// The process group of everything the supervisor starts itself.
    group: i32,
    /// Closing this ends the desktop.
    commands: Mutex<Option<ChildStdin>>,
    launched: AtomicU32,
}

/// What this computer lacks to run an isolated desktop.
pub fn missing_requirement() -> Option<String> {
    let on_path = |name: &str| {
        std::env::var_os("PATH")
            .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(name).is_file()))
    };
    let missing: Vec<_> = [
        ("bwrap", "Bubblewrap"),
        ("kwin_wayland", "KWin"),
        ("dbus-daemon", "D-Bus"),
        ("pipewire", "PipeWire"),
        ("wireplumber", "WirePlumber"),
    ]
    .into_iter()
    .filter(|(program, _)| !on_path(program))
    .map(|(_, name)| name)
    .chain((!Path::new(PORTAL_BACKEND).exists()).then_some("KDE's desktop portal"))
    .collect();
    (!missing.is_empty()).then(|| {
        format!(
            "The isolated desktop needs {}, which this computer does not have.",
            missing.join(", ")
        )
    })
}

impl IsolatedDesktop {
    pub async fn start(size: &ComputerViewport) -> Result<Self, String> {
        if let Some(missing) = missing_requirement() {
            return Err(missing);
        }
        let dir = std::env::temp_dir().join(format!("brazier-desktop-{}", Uuid::new_v4().simple()));
        prepare(&dir).map_err(|error| format!("prepare the isolated desktop: {error}"))?;
        let (child, commands) = match spawn(&dir, size) {
            Ok(spawned) => spawned,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(format!("start the isolated desktop: {error}"));
            }
        };
        let desktop = Self {
            portal: Portal::isolated(bus_address(&dir), dir.join("run/wayland-0")),
            group: child.id().map_or(0, |id| id as i32),
            child: Mutex::new(child),
            commands: Mutex::new(Some(commands)),
            launched: AtomicU32::new(0),
            dir,
        };
        let ready = tokio::time::timeout(START, desktop.wait_until_ready())
            .await
            .unwrap_or_else(|_| Err("it did not become ready in time".into()));
        if let Err(error) = ready {
            let log = desktop.log_tail("session.log");
            desktop.stop().await;
            return Err(format!("start the isolated desktop: {error}\n{log}"));
        }
        Ok(desktop)
    }

    async fn wait_until_ready(&self) -> Result<(), String> {
        while !["bus", "wayland-0", "pipewire-0"]
            .iter()
            .all(|socket| self.dir.join("run").join(socket).exists())
        {
            if !self.is_alive().await {
                return Err("it stopped while starting".into());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.permit().await?;
        // The portal answers calls before it has found KWin's screen sharing,
        // and refuses a session until then.
        let deadline = Instant::now() + PORTAL;
        loop {
            match self.portal.request_permissions().await {
                Err(error)
                    if error.starts_with("CreateSession: refused") && Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                answer => return answer,
            }
        }
    }

    /// Let Brazier control this desktop. Nobody could see the dialog that asks,
    /// and the permission exists only on this desktop's own bus.
    async fn permit(&self) -> Result<(), String> {
        let bus = self.portal.bus().await?;
        let store = zbus::Proxy::new(
            &bus,
            "org.freedesktop.impl.portal.PermissionStore",
            "/org/freedesktop/impl/portal/PermissionStore",
            "org.freedesktop.impl.portal.PermissionStore",
        )
        .await
        .map_err(|error| error.to_string())?;
        let permission = (
            "kde-authorized",
            true,
            "remote-desktop",
            "brazier",
            vec!["yes"],
        );
        store
            .call::<_, _, ()>("SetPermission", &permission)
            .await
            .map_err(|error| format!("allow control of the isolated desktop: {error}"))
    }

    pub async fn is_alive(&self) -> bool {
        matches!(self.child.lock().await.try_wait(), Ok(None))
    }

    /// Run a command line in the desktop. It fails when the command does so
    /// right away, with the end of what it printed.
    async fn launch(&self, command: &str) -> Result<(), String> {
        let command = command.trim();
        if command.is_empty() || command.contains(['\n', '\0']) {
            return Err("the command must be one line".into());
        }
        let number = {
            let mut commands = self.commands.lock().await;
            let pipe = commands
                .as_mut()
                .ok_or("the isolated desktop has stopped")?;
            // The supervisor counts lines too, so number them under the lock.
            let number = self.launched.fetch_add(1, Ordering::SeqCst) + 1;
            pipe.write_all(format!("{command}\n").as_bytes())
                .await
                .map_err(|error| format!("the isolated desktop has stopped: {error}"))?;
            number
        };
        let status = self.dir.join(format!("app-{number}.status"));
        let deadline = Instant::now() + LAUNCH;
        while Instant::now() < deadline {
            if let Ok(code) = std::fs::read_to_string(&status)
                && code.ends_with('\n')
            {
                return match code.trim() {
                    "0" => Ok(()),
                    code => Err(format!(
                        "the command ended with status {code}\n{}",
                        self.log_tail(&format!("app-{number}.log"))
                    )),
                };
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }

    fn log_tail(&self, name: &str) -> String {
        let log = std::fs::read(self.dir.join(name)).unwrap_or_default();
        let log = String::from_utf8_lossy(&log);
        let lines: Vec<_> = log.lines().collect();
        lines[lines.len().saturating_sub(15)..].join("\n")
    }

    pub async fn execute(
        &self,
        action: &ComputerAction,
        viewport: &ComputerViewport,
        settle_delay_ms: u64,
        cancel: Option<&ActionCancel>,
    ) -> ComputerActionResult {
        let settle =
            |milliseconds| cancellable_desktop_sleep(Duration::from_millis(milliseconds), cancel);
        let done = match action {
            ComputerAction::Screenshot => Ok(()),
            ComputerAction::Wait { milliseconds } => settle(*milliseconds).await,
            ComputerAction::LaunchApp { command } => match self.launch(command).await {
                Ok(()) => settle(settle_delay_ms).await,
                error => error,
            },
            _ => match wayland_action(&self.portal, action, viewport, cancel).await {
                Ok(()) => settle(settle_delay_ms).await,
                error => error,
            },
        };
        let shot = match done {
            Ok(()) => self
                .portal
                .screenshot()
                .await
                .map(png_result)
                .map_err(|error| format!("screenshot failed: {error}")),
            Err(error) => Err(format!("{} failed: {error}", action.kind())),
        };
        shot.unwrap_or_else(|error| {
            result(
                ComputerActionStatus::Error,
                Some(format!("Isolated desktop {error}")),
            )
        })
    }

    /// End the desktop and every app in it, and delete its files.
    pub async fn stop(&self) {
        drop(self.commands.lock().await.take());
        let mut child = self.child.lock().await;
        if tokio::time::timeout(STOP, child.wait()).await.is_err() {
            self.kill();
            let _ = child.wait().await;
        }
        let _ = tokio::fs::remove_dir_all(&self.dir).await;
    }

    /// Bubblewrap and the namespace's first process share this group, and the
    /// namespace does not outlive its first process.
    fn kill(&self) {
        if self.group > 1 {
            unsafe { libc::killpg(self.group, libc::SIGKILL) };
        }
    }
}

impl Drop for IsolatedDesktop {
    /// Closing the pipe is enough for the processes. The supervisor deletes the
    /// files on its way out.
    fn drop(&mut self) {
        self.commands.get_mut().take();
    }
}

fn bus_address(dir: &Path) -> String {
    format!("unix:path={}", dir.join("run/bus").display())
}

fn prepare(dir: &Path) -> std::io::Result<()> {
    let mut private = std::fs::DirBuilder::new();
    private.mode(0o700);
    private.create(dir)?;
    // The portal saves screenshots in Pictures and fails when it is missing.
    for name in ["run", "home", "home/Pictures"] {
        private.create(dir.join(name))?;
    }
    // Without a file of its own zsh opens with a setup menu, which swallows the
    // first keys typed into a terminal.
    std::fs::write(
        dir.join("home/.zshrc"),
        "# Keeps zsh from asking to set itself up.\n",
    )
}

fn spawn(dir: &Path, size: &ComputerViewport) -> std::io::Result<(Child, ChildStdin)> {
    let home = dir.join("home");
    let mut command = Command::new("bwrap");
    command
        // The supervisor is the namespace's first process, so that nothing in
        // it can outlive the supervisor.
        .args(["--unshare-pid", "--as-pid-1", "--unshare-ipc"])
        .args(["--dev-bind", "/", "/", "--proc", "/proc"]);
    // Hide the sockets of the person's desktop, sound and session bus.
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)
        && runtime.is_dir()
        && !dir.starts_with(&runtime)
    {
        command.arg("--tmpfs").arg(runtime);
    }
    command
        .args(["--", "sh", "-c", SUPERVISOR, "sh"])
        .arg(size.width.clamp(320, 4096).to_string())
        .arg(size.height.clamp(240, 4096).to_string())
        .env_clear()
        .envs(inherited_env())
        .env("BRAZIER_DESKTOP_DIR", dir)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_RUNTIME_DIR", dir.join("run"))
        .env("DBUS_SESSION_BUS_ADDRESS", bus_address(dir))
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_CURRENT_DESKTOP", "KDE")
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command.spawn()?;
    let commands = child.stdin.take().expect("stdin is piped");
    Ok((child, commands))
}

fn inherited_env() -> impl Iterator<Item = (OsString, OsString)> {
    std::env::vars_os().filter(|(name, _)| {
        name.to_str().is_some_and(|name| {
            !is_secret_env(name) && !name.starts_with("BRAZIER_") && !DROPPED_ENV.contains(&name)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window over the whole screen that writes down what reaches it.
    const APP: &str = r#"
import os, gi
gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, Gtk
log = open(os.path.expanduser("~/events"), "w", buffering=1)
window = Gtk.Window()
window.add_events(Gdk.EventMask.BUTTON_PRESS_MASK | Gdk.EventMask.SMOOTH_SCROLL_MASK | Gdk.EventMask.SCROLL_MASK)
window.connect("button-press-event", lambda _, e: print("click", e.button, round(e.x), round(e.y), file=log))
window.connect("scroll-event", lambda _, e: print("scroll", file=log))
window.connect("key-press-event", lambda _, e: print("key", e.string, file=log))
window.connect("map-event", lambda *_: print("shown", os.environ["WAYLAND_DISPLAY"], file=log))
window.fullscreen()
window.show_all()
Gtk.main()
"#;

    #[test]
    fn terminals_open_without_a_setup_menu() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("desktop");
        prepare(&dir).unwrap();
        // zsh asks only when the home folder has none of its startup files.
        assert!(dir.join("home/.zshrc").is_file());
        assert!(DROPPED_ENV.contains(&"ZDOTDIR"));
    }

    fn viewport() -> ComputerViewport {
        ComputerViewport {
            width: 1000,
            height: 700,
            device_pixel_ratio: Some(1.0),
        }
    }

    /// Whether this computer can run these tests. Most CI images cannot.
    fn supported() -> bool {
        let app = std::process::Command::new("python3")
            .args(["-c", "import gi; gi.require_version('Gtk', '3.0')"])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        let missing =
            missing_requirement().or((!app).then(|| "GTK 3 for Python is missing.".into()));
        if let Some(missing) = &missing {
            eprintln!("skipped: {missing}");
        }
        missing.is_none()
    }

    fn processes_in(namespace: &Path) -> Vec<String> {
        std::fs::read_dir("/proc")
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| std::fs::read_link(path.join("ns/pid")).is_ok_and(|ns| ns == namespace))
            .map(|path| std::fs::read_to_string(path.join("comm")).unwrap_or_default())
            .collect()
    }

    async fn namespace_of(desktop: &IsolatedDesktop) -> PathBuf {
        let bwrap = desktop.child.lock().await.id().unwrap();
        let children =
            std::fs::read_to_string(format!("/proc/{bwrap}/task/{bwrap}/children")).unwrap();
        let first = children.split_whitespace().next().unwrap();
        std::fs::read_link(format!("/proc/{first}/ns/pid")).unwrap()
    }

    async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        for _ in 0..100 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{what} did not happen");
    }

    #[tokio::test]
    async fn an_agent_uses_an_app_and_nothing_is_left_behind() {
        if !supported() {
            return;
        }
        let desktop = IsolatedDesktop::start(&viewport()).await.unwrap();
        let namespace = namespace_of(&desktop).await;
        let dir = desktop.dir.clone();
        std::fs::write(dir.join("home/app.py"), APP).unwrap();
        let events = || std::fs::read_to_string(dir.join("home/events")).unwrap_or_default();
        let act = async |action: ComputerAction| {
            let result = desktop.execute(&action, &viewport(), 100, None).await;
            assert_eq!(
                result.status,
                ComputerActionStatus::Ok,
                "{:?}\n{}",
                result.message,
                desktop.log_tail("session.log")
            );
            let size = result.viewport.unwrap();
            assert_eq!((size.width, size.height), (1000, 700));
            result.screenshot_base64.unwrap()
        };

        let empty = act(ComputerAction::Screenshot).await;
        act(ComputerAction::LaunchApp {
            command: "python3 app.py".into(),
        })
        .await;
        eventually("the window", || events().contains("shown wayland-0")).await;
        // One that leaves its parent, as a background service would.
        act(ComputerAction::LaunchApp {
            command: "setsid -f sleep 1000".into(),
        })
        .await;
        assert_ne!(act(ComputerAction::Screenshot).await, empty);

        act(ComputerAction::LeftClick { x: 400.0, y: 300.0 }).await;
        eventually("the click", || events().contains("click 1 400 300")).await;
        act(ComputerAction::Type { text: "Hé".into() }).await;
        eventually("the typing", || events().contains("key H\nkey é")).await;
        act(ComputerAction::Scroll {
            x: 400.0,
            y: 300.0,
            delta_x: 0.0,
            delta_y: 400.0,
        })
        .await;
        eventually("the scrolling", || events().contains("scroll")).await;

        let failed = desktop
            .execute(
                &ComputerAction::LaunchApp {
                    command: "no-such-app".into(),
                },
                &viewport(),
                0,
                None,
            )
            .await;
        assert_eq!(failed.status, ComputerActionStatus::Error);
        assert!(failed.message.unwrap().contains("no-such-app"));

        let running = processes_in(&namespace);
        for name in ["kwin_wayland", "python3", "sleep"] {
            assert!(
                running.iter().any(|comm| comm.trim() == name),
                "{name}: {running:?}"
            );
        }
        desktop.stop().await;
        assert_eq!(processes_in(&namespace), Vec::<String>::new());
        assert!(!dir.exists());
    }

    /// What happens when Brazier crashes: its end of the pipe closes and no
    /// cleanup code runs.
    #[tokio::test]
    async fn losing_brazier_ends_the_desktop() {
        if !supported() {
            return;
        }
        let desktop = IsolatedDesktop::start(&viewport()).await.unwrap();
        let namespace = namespace_of(&desktop).await;
        let dir = desktop.dir.clone();
        desktop.launch("setsid -f sleep 1000").await.unwrap();
        assert!(!processes_in(&namespace).is_empty());
        drop(desktop);
        eventually("the end of the desktop", || {
            processes_in(&namespace).is_empty()
        })
        .await;
        eventually("the removal of its files", || !dir.exists()).await;
    }
}
