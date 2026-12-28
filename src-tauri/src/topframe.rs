//! Does the whole window want to go elsewhere, or is only an embedded frame (e.g. the player)
//! loading? Tauri's `on_navigation` tells this only on Windows (there it fires only for the whole
//! window), so on Mac and Linux the web view is asked.

use tauri::WebviewWindow;

/// Is the step being decided that of the whole window. Can be called only from `on_navigation`.
#[cfg(target_os = "macos")]
pub fn is_top() -> bool {
    mac::TOP.get()
}

#[cfg(windows)]
pub fn is_top() -> bool {
    true
}

/// On Linux the signal of `watch` does the blocking.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn is_top() -> bool {
    false
}

/// Must be called once after the window opens. `blocks`: is it forbidden to go to this address.
#[cfg(target_os = "macos")]
pub fn watch(win: &WebviewWindow, _blocks: impl Fn(&str) -> bool + Send + 'static) {
    let _ = win.with_webview(|w| unsafe { mac::install(w.inner().cast()) });
}

#[cfg(windows)]
pub fn watch(_win: &WebviewWindow, _blocks: impl Fn(&str) -> bool + Send + 'static) {}

/// The `load-changed` signal is only for the main frame; the loading of a forbidden page stops
/// before the current page would disappear.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn watch(win: &WebviewWindow, blocks: impl Fn(&str) -> bool + Send + 'static) {
    use webkit2gtk::{LoadEvent, WebViewExt};
    let _ = win.with_webview(move |w| {
        w.inner().connect_load_changed(move |view, event| {
            if matches!(event, LoadEvent::Started | LoadEvent::Redirected) && view.uri().is_some_and(|u| blocks(&u)) {
                view.stop_loading();
            }
        });
    });
}

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::sync::OnceLock;

    use objc2::runtime::{AnyObject, Imp, Sel};
    use objc2::{msg_send, sel};

    thread_local! {
        /// the web view always asks on the main thread, right before `on_navigation`
        pub static TOP: Cell<bool> = const { Cell::new(false) };
    }

    type Decide = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut c_void);
    static ORIGINAL: OnceLock<Decide> = OnceLock::new();

    /// Remembers whether the step is that of the main frame, then the original wry function
    /// decides.
    unsafe extern "C-unwind" fn decide(this: *mut AnyObject, cmd: Sel, view: *mut AnyObject, action: *mut AnyObject, handler: *mut c_void) {
        let Some(original) = ORIGINAL.get() else { return };
        unsafe {
            // a new window has no target frame: `on_new_window` blocks that
            let target: *mut AnyObject = msg_send![action, targetFrame];
            let top = !target.is_null() && msg_send![target, isMainFrame];
            TOP.set(top);
            original(this, cmd, view, action, handler);
            TOP.set(false);
        }
    }

    /// Goes in front of the function of wry's navigation delegate (once, until the app quits).
    pub unsafe fn install(view: *mut AnyObject) {
        if view.is_null() || ORIGINAL.get().is_some() {
            return;
        }
        unsafe {
            let delegate: *mut AnyObject = msg_send![view, navigationDelegate];
            let Some(delegate) = delegate.as_ref() else { return };
            let Some(method) = delegate.class().instance_method(sel!(webView:decidePolicyForNavigationAction:decisionHandler:)) else { return };
            let _ = ORIGINAL.set(std::mem::transmute::<Imp, Decide>(method.implementation()));
            method.set_implementation(std::mem::transmute::<Decide, Imp>(decide));
        }
    }
}
