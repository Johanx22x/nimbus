// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The few libmpv entry points the spike needs, declared by hand from
//! `mpv/client.h` and `mpv/render.h` (client API 2.x, mpv 0.42). Hand-written
//! to keep the spike free of binding crates; M4 picks a proper binding.

use std::{
    ffi::{CStr, CString, c_char, c_double, c_int, c_void},
    marker::PhantomData,
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[repr(C)]
pub struct MpvHandle {
    _p: [u8; 0],
}
#[repr(C)]
pub struct MpvRenderContext {
    _p: [u8; 0],
}

#[repr(C)]
pub struct MpvEvent {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct MpvEventLogMessage {
    pub prefix: *const c_char,
    pub level: *const c_char,
    pub text: *const c_char,
    pub log_level: c_int,
}

#[repr(C)]
pub struct MpvRenderParam {
    pub kind: c_int,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct MpvOpenglInitParams {
    pub get_proc_address: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    pub get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
pub struct MpvOpenglFbo {
    pub fbo: c_int,
    pub w: c_int,
    pub h: c_int,
    pub internal_format: c_int,
}

pub const EVENT_NONE: c_int = 0;
pub const EVENT_SHUTDOWN: c_int = 1;
pub const EVENT_LOG_MESSAGE: c_int = 2;
pub const EVENT_END_FILE: c_int = 7;
pub const EVENT_FILE_LOADED: c_int = 8;
pub const EVENT_PLAYBACK_RESTART: c_int = 21;

pub const RENDER_PARAM_INVALID: c_int = 0;
pub const RENDER_PARAM_API_TYPE: c_int = 1;
pub const RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
pub const RENDER_PARAM_OPENGL_FBO: c_int = 3;
pub const RENDER_PARAM_FLIP_Y: c_int = 4;
pub const RENDER_PARAM_WL_DISPLAY: c_int = 9;
pub const RENDER_PARAM_ADVANCED_CONTROL: c_int = 10;
pub const RENDER_UPDATE_FRAME: u64 = 1;

#[link(name = "mpv")]
unsafe extern "C" {
    fn mpv_create() -> *mut MpvHandle;
    fn mpv_initialize(ctx: *mut MpvHandle) -> c_int;
    fn mpv_terminate_destroy(ctx: *mut MpvHandle);
    fn mpv_set_option_string(
        ctx: *mut MpvHandle,
        name: *const c_char,
        data: *const c_char,
    ) -> c_int;
    fn mpv_set_property_string(
        ctx: *mut MpvHandle,
        name: *const c_char,
        data: *const c_char,
    ) -> c_int;
    fn mpv_get_property_string(ctx: *mut MpvHandle, name: *const c_char) -> *mut c_char;
    fn mpv_free(data: *mut c_void);
    fn mpv_command(ctx: *mut MpvHandle, args: *mut *const c_char) -> c_int;
    fn mpv_wait_event(ctx: *mut MpvHandle, timeout: c_double) -> *mut MpvEvent;
    fn mpv_request_log_messages(ctx: *mut MpvHandle, min_level: *const c_char) -> c_int;
    fn mpv_error_string(error: c_int) -> *const c_char;

    pub fn mpv_render_context_create(
        res: *mut *mut MpvRenderContext,
        mpv: *mut MpvHandle,
        params: *mut MpvRenderParam,
    ) -> c_int;
    pub fn mpv_render_context_set_update_callback(
        ctx: *mut MpvRenderContext,
        callback: Option<unsafe extern "C" fn(*mut c_void)>,
        callback_ctx: *mut c_void,
    );
    pub fn mpv_render_context_update(ctx: *mut MpvRenderContext) -> u64;
    pub fn mpv_render_context_render(
        ctx: *mut MpvRenderContext,
        params: *mut MpvRenderParam,
    ) -> c_int;
    pub fn mpv_render_context_report_swap(ctx: *mut MpvRenderContext);
    pub fn mpv_render_context_free(ctx: *mut MpvRenderContext);
}

pub fn error_string(code: c_int) -> String {
    // SAFETY: mpv_error_string returns a static string for any code.
    unsafe { CStr::from_ptr(mpv_error_string(code)) }
        .to_string_lossy()
        .into_owned()
}

/// An mpv core. The handle is thread-safe per the client API docs, so the
/// wrapper is Send + Sync; the render context lives on the render thread.
pub struct Mpv {
    pub raw: *mut MpvHandle,
    events_taken: AtomicBool,
}

// SAFETY: libmpv documents every mpv_handle function as thread-safe.
unsafe impl Send for Mpv {}
unsafe impl Sync for Mpv {}

impl Mpv {
    pub fn new(options: &[(&str, &str)]) -> Result<Self, String> {
        // SAFETY: plain constructor; null on failure.
        let raw = unsafe { mpv_create() };
        if raw.is_null() {
            return Err("mpv_create failed".into());
        }
        let mpv = Mpv {
            raw,
            events_taken: AtomicBool::new(false),
        };
        for (k, v) in options {
            let (k, v) = (cstr(k), cstr(v));
            // SAFETY: valid handle and NUL-terminated strings.
            let r = unsafe { mpv_set_option_string(raw, k.as_ptr(), v.as_ptr()) };
            if r < 0 {
                return Err(format!(
                    "option {}={}: {}",
                    k.to_string_lossy(),
                    v.to_string_lossy(),
                    error_string(r)
                ));
            }
        }
        // SAFETY: valid handle, not yet initialised.
        let r = unsafe { mpv_initialize(raw) };
        if r < 0 {
            return Err(format!("mpv_initialize: {}", error_string(r)));
        }
        let level = cstr("v");
        // SAFETY: valid handle and string.
        unsafe { mpv_request_log_messages(raw, level.as_ptr()) };
        Ok(mpv)
    }

    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        let owned: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(ptr::null());
        // SAFETY: NULL-terminated array of valid strings that outlive the call.
        let r = unsafe { mpv_command(self.raw, ptrs.as_mut_ptr()) };
        if r < 0 {
            Err(format!("{args:?}: {}", error_string(r)))
        } else {
            Ok(())
        }
    }

    pub fn set(&self, name: &str, value: &str) -> Result<(), String> {
        let (n, v) = (cstr(name), cstr(value));
        // SAFETY: valid handle and strings.
        let r = unsafe { mpv_set_property_string(self.raw, n.as_ptr(), v.as_ptr()) };
        if r < 0 {
            Err(format!("set {name}={value}: {}", error_string(r)))
        } else {
            Ok(())
        }
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let n = cstr(name);
        // SAFETY: valid handle; the result is owned by us and freed below.
        let p = unsafe { mpv_get_property_string(self.raw, n.as_ptr()) };
        if p.is_null() {
            return None;
        }
        // SAFETY: p is a valid NUL-terminated string from mpv.
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        // SAFETY: p was allocated by mpv.
        unsafe { mpv_free(p.cast()) };
        Some(s)
    }

    pub fn get_f64(&self, name: &str) -> Option<f64> {
        self.get(name)?.parse().ok()
    }

    /// The event reader. client.h allows only one thread in
    /// `mpv_wait_event`, so there is one reader, which is Send but not Sync
    /// and needs `&mut self`.
    pub fn events(self: &Arc<Self>) -> Option<MpvEvents> {
        if self.events_taken.swap(true, Ordering::SeqCst) {
            return None;
        }
        Some(MpvEvents {
            mpv: self.clone(),
            _not_sync: PhantomData,
        })
    }
}

pub struct MpvEvents {
    mpv: Arc<Mpv>,
    _not_sync: PhantomData<std::cell::Cell<()>>,
}

impl MpvEvents {
    /// Waits for the next event.
    pub fn wait_event(&mut self, timeout: f64) -> Event {
        // SAFETY: valid handle; only this reader calls mpv_wait_event, and
        // the event stays valid until its next call, which needs &mut self.
        let ev = unsafe { &*mpv_wait_event(self.mpv.raw, timeout) };
        match ev.event_id {
            EVENT_LOG_MESSAGE => {
                // SAFETY: data is an mpv_event_log_message for this event id.
                let m = unsafe { &*(ev.data as *const MpvEventLogMessage) };
                let s = |p: *const c_char| {
                    // SAFETY: fields are valid strings while the event lives.
                    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
                };
                Event::Log {
                    prefix: s(m.prefix),
                    level: s(m.level),
                    text: s(m.text),
                }
            }
            id => Event::Other(id),
        }
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // SAFETY: the render thread holds an Arc<Mpv> and frees its render
        // context before dropping it (render.h:123), so none is alive here.
        unsafe { mpv_terminate_destroy(self.raw) };
    }
}

pub enum Event {
    Log {
        prefix: String,
        level: String,
        text: String,
    },
    Other(c_int),
}

fn cstr(s: &str) -> CString {
    CString::new(s).expect("no NUL bytes in mpv strings")
}
