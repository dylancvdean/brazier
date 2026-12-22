//! Native safety boundary for desktop Computer Use.
//!
//! The parent process must wait for `READY` before allowing any desktop
//! action. `ESC` means authority was revoked. Any other exit is also treated
//! as revocation by the parent.

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(linux::run());
    // The overlay and control pipe are watched by blocking threads that may never
    // return. Waiting for them would leave the indicator up after the parent died,
    // and hide from the parent that the indicator had gone.
    runtime.shutdown_background();
    result
}

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    unsafe extern "C" {
        fn brazier_overlay() -> i32;
    }
    // Called on the main thread, which owns AppKit for this helper's lifetime.
    anyhow::ensure!(
        unsafe { brazier_overlay() } == 0,
        "Could not register the native indicator and Escape shortcut"
    );
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("the native safety helper is unavailable on this platform")
}
