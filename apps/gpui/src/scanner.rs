use anyhow::{Context, Result, ensure};
use std::path::Path;

#[cfg(mac_bundle)]
mod camera {
    use futures::channel::oneshot;
    use std::{
        cell::RefCell,
        ffi::{CStr, c_char},
    };

    thread_local! {
        static PENDING: RefCell<Option<oneshot::Sender<Option<String>>>> = const { RefCell::new(None) };
    }

    unsafe extern "C" {
        fn brazier_scan_pairing(completion: extern "C" fn(*const c_char));
    }

    extern "C" fn received(code: *const c_char) {
        let Some(sender) = PENDING.take() else { return };
        let text = if code.is_null() {
            None
        } else {
            // SAFETY: Swift's withCString keeps this UTF-8 buffer alive for the callback.
            unsafe { CStr::from_ptr(code) }
                .to_str()
                .ok()
                .map(str::to_owned)
        };
        let _ = sender.send(text);
    }

    pub async fn scan() -> Option<String> {
        if PENDING.with_borrow(Option::is_some) {
            return None;
        }
        let (sender, receiver) = oneshot::channel();
        PENDING.set(Some(sender));
        // SAFETY: called on the main thread. Swift passes nil on cancellation.
        unsafe {
            brazier_scan_pairing(received);
        }
        receiver.await.ok().flatten()
    }
}

#[cfg(mac_bundle)]
pub use camera::scan;

pub fn import(path: &Path) -> Result<String> {
    use std::io::{Cursor, Read};
    let file = std::fs::File::open(path)?;
    ensure!(file.metadata()?.is_file(), "Choose a PNG file");
    let mut bytes = Vec::new();
    file.take(16 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 16 * 1024 * 1024, "Choose a PNG under 16 MB");
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    reader.limits(limits);
    decode(reader.decode().context("Read a PNG image")?.into_luma8())
}

pub(crate) fn decode(image: image::GrayImage) -> Result<String> {
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(
        image.width() as usize,
        image.height() as usize,
        |x, y| image[(x as u32, y as u32)][0],
    );
    let mut invites = image.detect_grids().into_iter().filter_map(|grid| {
        let (_, text) = grid.decode().ok()?;
        text.starts_with("brazier-pairing:").then_some(text)
    });
    let invite = invites
        .next()
        .context("No Brazier invitation QR code found")?;
    ensure!(
        invites.next().is_none(),
        "Choose an image with just one invitation"
    );
    Ok(invite)
}
