//! The window owns the live session, input entities and event subscription.
//! Keep it alive when closing to the tray; only Quit tears down the worker.
use super::{Desktop, Job, Page};
use futures::{StreamExt, channel::mpsc};
use gpui_kit::{App, Entity, Window};
#[cfg(not(target_os = "linux"))]
pub use tray_icon::TrayIcon;
#[cfg(target_os = "linux")]
pub type TrayIcon = ksni::blocking::Handle<LinuxTray>;

pub enum Request {
    Show,
    Quit,
}
type Sender = mpsc::UnboundedSender<Request>;

#[cfg(not(target_os = "macos"))]
pub struct Instance {
    file: std::fs::File,
    _watcher: notify::RecommendedWatcher,
}

#[cfg(not(target_os = "macos"))]
impl Drop for Instance {
    fn drop(&mut self) {
        // On Linux, a concurrent fork can briefly hold another descriptor for
        // this open file. Release the lock before a replacement app starts.
        let _ = self.file.unlock();
    }
}

// Launching the installed app again should raise the existing window. macOS
// already does this via the Dock and Application::on_reopen.
#[cfg(not(target_os = "macos"))]
pub fn instance(dir: &std::path::Path, tx: Sender) -> anyhow::Result<Option<Instance>> {
    use notify::{RecursiveMode, Watcher};
    std::fs::create_dir_all(dir)?;
    let path = dir.join("gpui.instance");
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            file.set_modified(std::time::SystemTime::now())?;
            return Ok(None);
        }
        Err(e) => return Err(e.into()),
    }
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if event.is_ok_and(|e| e.kind.is_modify()) {
            let _ = tx.unbounded_send(Request::Show);
        }
    })?;
    watcher.watch(&path, RecursiveMode::NonRecursive)?;
    Ok(Some(Instance {
        file,
        _watcher: watcher,
    }))
}

fn icon() -> anyhow::Result<Vec<u8>> {
    #[cfg(target_os = "macos")]
    let artwork = include_bytes!("../assets/menu-bar.png");
    #[cfg(not(target_os = "macos"))]
    let artwork = include_bytes!("../../../assets/brazier-icon.png");
    Ok(image::load_from_memory(artwork)?
        .thumbnail(44, 44)
        .into_rgba8()
        .into_raw())
}

#[cfg(not(target_os = "linux"))]
fn tray(tx: Sender) -> anyhow::Result<TrayIcon> {
    use tray_icon::{
        Icon, TrayIconBuilder,
        menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
    };
    let menu = Menu::new();
    menu.append(&MenuItem::with_id("show", "Show Brazier", true, None))?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&MenuItem::with_id("quit", "Quit Brazier", true, None))?;
    let icon = Icon::from_rgba(icon()?, 44, 44)?;
    let builder = TrayIconBuilder::new();
    #[cfg(target_os = "macos")]
    let builder = builder.with_icon_templated(icon);
    #[cfg(not(target_os = "macos"))]
    let builder = builder.with_icon(icon);
    let tray = builder
        .with_tooltip("Brazier")
        .with_menu(Box::new(menu))
        .build()?;
    #[cfg(windows)]
    let click_tx = tx.clone();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event| {
        let request = match event.id.as_ref() {
            "show" => Request::Show,
            "quit" => Request::Quit,
            _ => return,
        };
        let _ = tx.unbounded_send(request);
    })));
    #[cfg(windows)]
    tray_icon::TrayIconEvent::set_event_handler(Some(move |event| {
        if matches!(
            event,
            tray_icon::TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                button_state: tray_icon::MouseButtonState::Up,
                ..
            } | tray_icon::TrayIconEvent::DoubleClick {
                button: tray_icon::MouseButton::Left,
                ..
            }
        ) {
            let _ = click_tx.unbounded_send(Request::Show);
        }
    }));
    Ok(tray)
}

// Use ksni's Tokio backend to match the workspace's zbus runtime.
#[cfg(target_os = "linux")]
pub struct LinuxTray {
    tx: Sender,
    icon: ksni::Icon,
}

#[cfg(target_os = "linux")]
impl ksni::Tray for LinuxTray {
    fn id(&self) -> String {
        "brazier".into()
    }
    fn title(&self) -> String {
        "Brazier".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![self.icon.clone()]
    }
    fn activate(&mut self, _: i32, _: i32) {
        let _ = self.tx.unbounded_send(Request::Show);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        vec![
            StandardItem {
                label: "Show Brazier".into(),
                activate: Box::new(|tray: &mut Self| tray.activate(0, 0)),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: "Quit Brazier".into(),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.tx.unbounded_send(Request::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

#[cfg(target_os = "linux")]
fn tray(tx: Sender) -> anyhow::Result<TrayIcon> {
    use ksni::blocking::TrayMethods;
    let mut data = icon()?;
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel.rotate_right(1); // StatusNotifierItem expects ARGB.
    }
    let icon = ksni::Icon {
        width: 44,
        height: 44,
        data,
    };
    Ok(LinuxTray { tx, icon }.spawn()?)
}

pub fn attach(
    view: &Entity<Desktop>,
    window: &mut Window,
    cx: &mut App,
    tx: Sender,
    mut rx: mpsc::UnboundedReceiver<Request>,
) {
    let tray = tray(tx)
        .map_err(|e| eprintln!("Brazier tray unavailable: {e:#}"))
        .ok();
    view.update(cx, |v, _| v.tray = tray);
    let weak = view.downgrade();
    let quit_view = weak.clone();
    window.on_window_should_close(cx, move |window, cx| {
        if let Some(view) = weak.upgrade() {
            // If no tray icon is available on Linux/Windows, allow normal quit
            // (guarded by unsaved-edit / incognito checks) instead of trapping the window.
            let should_quit = cfg!(not(target_os = "macos")) && view.read(cx).tray.is_none();
            if should_quit {
                view.update(cx, |v, cx| {
                    v.stop_interactive_capture();
                    v.request_quit(window, cx);
                });
                return false;
            }
            view.read(cx).background(window, cx);
        }
        false
    });
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        while let Some(request) = rx.next().await {
            match request {
                Request::Show => {
                    let _ = handle.update(cx, |_, window, cx| {
                        show(window, cx);
                        if let Some(view) = quit_view.upgrade() {
                            view.update(cx, |v, cx| v.sync_computer_stream(cx));
                        }
                    });
                }
                Request::Quit => {
                    let deferred = handle
                        .update(cx, |_, window, cx| {
                            if let Some(view) = quit_view.upgrade() {
                                view.update(cx, |view, cx| {
                                    if view.has_unsaved_edits(cx)
                                        || (view.options.private && view.incognito_has_content(cx))
                                    {
                                        show(window, cx);
                                        view.request_quit(window, cx);
                                        true
                                    } else {
                                        cx.quit();
                                        false
                                    }
                                })
                            } else {
                                cx.quit();
                                false
                            }
                        })
                        .unwrap_or(false);
                    if !deferred {
                        break;
                    }
                }
            }
        }
    })
    .detach();
}

fn show(window: &mut Window, cx: &mut App) {
    #[cfg(any(windows, target_os = "linux"))]
    set_visible(window, true);
    cx.activate(true);
    window.activate_window();
}

impl Desktop {
    pub(super) fn stop_interactive_capture(&self) {
        if self.dictating
            || self.voice_live
            || self.page == Page::Control
            || self
                .controls
                .contains_key(&crate::session::JobKind::Desktop)
        {
            self.foreground_control(Job::Stop);
        }
        if self.chat_computer_active {
            let turn = self.streaming_this_chat().then_some(self.turn_id).flatten();
            let _ = self.jobs.send(Job::CloseComputer(self.chat.clone(), turn));
        }
        if let Some((_, _, abort)) = &self.computer_stream {
            abort.abort();
        }
    }

    pub fn background(&self, window: &Window, cx: &App) {
        self.stop_interactive_capture();
        if cfg!(target_os = "macos") {
            cx.hide();
            return;
        }
        #[cfg(any(windows, target_os = "linux"))]
        if self.tray.is_some() && set_visible(window, false) {
            return;
        }
        // Wayland doesn't expose a portable hide operation. Keep a taskbar
        // restore path even on desktops that don't display StatusNotifierItem.
        window.minimize_window();
    }
}

#[cfg(target_os = "linux")]
fn set_visible(window: &Window, visible: bool) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use x11rb::protocol::xproto::ConnectionExt;
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::Xcb(raw) = handle.as_raw() else {
        return false;
    };
    let Ok((connection, _)) = x11rb::connect(None) else {
        return false;
    };
    let request = if visible {
        connection.map_window(raw.window.get())
    } else {
        connection.unmap_window(raw.window.get())
    };
    request.is_ok_and(|cookie| cookie.check().is_ok())
}

#[cfg(windows)]
fn set_visible(window: &Window, visible: bool) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOW, ShowWindowAsync};
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::Win32(raw) = handle.as_raw() else {
        return false;
    };
    // SAFETY: the handle is borrowed from a live GPUI window on its UI thread.
    unsafe { ShowWindowAsync(raw.hwnd.get() as _, if visible { SW_SHOW } else { SW_HIDE }) != 0 }
}

#[cfg(test)]
#[test]
fn tray_request_sender_is_send_and_sync() {
    fn assert_handler<F: Fn() + Send + Sync + 'static>(_: F) {}
    let (tx, _rx) = mpsc::unbounded();
    assert_handler(move || {
        let _ = tx.unbounded_send(Request::Show);
    });
}

#[cfg(all(test, not(target_os = "macos")))]
#[test]
fn relaunch_wakes_the_existing_profile_and_quit_releases_it() {
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir().unwrap();
    let (tx, mut rx) = mpsc::unbounded();
    let owner = instance(dir.path(), tx.clone()).unwrap().unwrap();
    assert!(instance(dir.path(), tx.clone()).unwrap().is_none());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(rx.try_recv(), Ok(Request::Show)) {
        assert!(Instant::now() < deadline, "no reopen request");
        std::thread::sleep(Duration::from_millis(10));
    }
    #[cfg(target_os = "linux")]
    let _inherited = owner.file.try_clone().unwrap();
    drop(owner);
    assert!(instance(dir.path(), tx).unwrap().is_some());
}
