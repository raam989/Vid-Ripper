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

/// On Linux we decide when the server answers: only here can we tell if it is the main frame, and
/// this gives the new address (at `load-changed` the web view still has the old one). The current
/// page is still there and stays after blocking; server-side redirects end up here too.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn watch(win: &WebviewWindow, blocks: impl Fn(&str) -> bool + Send + 'static) {
    use webkit2gtk::glib::prelude::Cast;
    use webkit2gtk::{PolicyDecisionExt, PolicyDecisionType, ResponsePolicyDecision, ResponsePolicyDecisionExt, URIRequestExt, WebViewExt};
    let _ = win.with_webview(move |w| {
        w.inner().connect_decide_policy(move |_, decision, kind| {
            if kind != PolicyDecisionType::Response {
                return false;
            }
            let Some(d) = decision.downcast_ref::<ResponsePolicyDecision>() else { return false };
            let url = d.request().and_then(|r| r.uri());
            if d.is_main_frame_main_resource() && url.is_some_and(|u| blocks(&u)) {
                d.ignore();
                return true;
            }
            false
        });
    });
}

/// Tells when the page's process in the window has stopped (the bar's buttons don't work then).
/// Not needed on Mac: Tauri reloads the page by itself there.
#[cfg(target_os = "macos")]
pub fn on_crash(_win: &WebviewWindow, _crashed: impl Fn() + Send + 'static) {}

#[cfg(windows)]
pub fn on_crash(win: &WebviewWindow, crashed: impl Fn() + Send + 'static) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PROCESS_FAILED_KIND, COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    };
    use webview2_com::ProcessFailedEventHandler;
    let _ = win.with_webview(move |w| unsafe {
        let Ok(view) = w.controller().CoreWebView2() else { return };
        let handler = ProcessFailedEventHandler::create(Box::new(move |_, args| {
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
            if let Some(args) = args {
                args.ProcessFailedKind(&mut kind)?;
            }
            // it recovers from the failure of an embedded frame or the GPU process
            if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
            {
                crashed();
            }
            Ok(())
        }));
        let mut token = 0;
        let _ = view.add_ProcessFailed(&handler, &mut token);
    });
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn on_crash(win: &WebviewWindow, crashed: impl Fn() + Send + 'static) {
    use webkit2gtk::WebViewExt;
    let _ = win.with_webview(move |w| {
        w.inner().connect_web_process_terminated(move |_, _| crashed());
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
