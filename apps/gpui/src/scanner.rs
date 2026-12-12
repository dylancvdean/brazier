//! The camera sheet and GPUI callbacks both run on AppKit's main thread.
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
