// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The libmpv core: create, options, commands, properties, events.
//!
//! - [`Mpv::new`] creates the core, sets every option of an
//!   [`OptionSet`] (strings with `mpv_set_option_string`, empty lists as
//!   an empty node array, S5f finding 3) and initialises it. Options
//!   cannot be set half-way: a failure destroys the core.
//! - The handle is shared with the render context through an `Arc`, so
//!   the core is destroyed (`mpv_terminate_destroy`) only after the
//!   render context is freed, which `render.h` requires.
//! - The client API is thread-safe (`client.h`, "Thread safety"), so the
//!   handle is `Send` and `Sync`, except `mpv_wait_event`, which must not
//!   run on two threads at once: it takes `&mut self`.
//!
//! Not managed here: the IPC socket handed to mpv as
//! `input-ipc-client=fd://N`. libmpv does not close it (S5f finding 4);
//! its owner drops it after the core is gone.
//!
//! mpv requires `LC_NUMERIC` to be `"C"` (`client.h`, "Basic
//! environment requirements"); a Rust program never calls `setlocale`,
//! so it is.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_int};
use std::ptr::null_mut;
use std::sync::Arc;
use std::time::Duration;

use super::sys::{self, Ptr};
use crate::Error;
use crate::options::{OptionSet, OptionValue};

/// The raw handle, destroyed with the last reference.
pub(crate) struct Handle(pub(crate) Ptr);

// SAFETY: every libmpv client function may be called from any thread
// (client.h, "Thread safety"); the one exception, mpv_wait_event, is only
// reachable through `&mut Mpv`.
unsafe impl Send for Handle {}
// SAFETY: as above.
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from mpv_create and this is its last
        // reference; the render context, which must be freed first, holds
        // one of its own.
        unsafe { sys::mpv_terminate_destroy(self.0) };
    }
}

/// mpv's text for an error code.
pub(crate) fn mpv_error(call: &'static str, code: c_int) -> Error {
    // SAFETY: mpv_error_string returns a static string for any code.
    let message = unsafe { CStr::from_ptr(sys::mpv_error_string(code)) }
        .to_string_lossy()
        .into_owned();
    Error::Mpv {
        call,
        code,
        message,
    }
}

fn cstring(s: &str) -> Result<CString, Error> {
    CString::new(s).map_err(|_| Error::Nul)
}

/// A libmpv core, initialised.
pub struct Mpv {
    pub(crate) handle: Arc<Handle>,
}

impl std::fmt::Debug for Mpv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mpv").finish_non_exhaustive()
    }
}

/// Something that happened in the core (`mpv_event_id`), reduced to what
/// the helper uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The core is shutting down (its IPC socket closed, or `quit`): free
    /// the render context and drop the [`Mpv`].
    Shutdown,
    /// A log line asked for with [`Mpv::request_log_messages`].
    Log {
        /// The module, such as `vd` or `cuda`.
        prefix: String,
        /// `fatal`, `error`, `warn`, `info`, `v`, `debug` or `trace`.
        level: String,
        /// The line, without its newline.
        text: String,
    },
    /// A file started loading.
    StartFile,
    /// A file ended: `reason` is `mpv_end_file_reason`, `error` an mpv
    /// error code (0 for none).
    EndFile {
        /// `MPV_END_FILE_REASON_*`.
        reason: i32,
        /// An mpv error code, when `reason` is an error.
        error: i32,
    },
    /// A file was loaded.
    FileLoaded,
    /// Nothing is playing.
    Idle,
    /// The video output changed.
    VideoReconfig,
    /// Playback started or resumed after a seek.
    PlaybackRestart,
    /// Any other event id.
    Other(i32),
}

/// Copies a C string from mpv, or "" for null.
///
/// # Safety
/// `p` is null or NUL-terminated and valid for the call.
unsafe fn string(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        // SAFETY: promised by the caller.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

impl Mpv {
    /// libmpv's client API version, `major << 16 | minor`.
    #[must_use]
    pub fn client_api_version() -> u64 {
        // SAFETY: no preconditions.
        unsafe { sys::mpv_client_api_version() }
    }

    /// Creates a core, sets `options` and initialises it.
    ///
    /// # Errors
    /// The core cannot be made, an option is refused, or initialisation
    /// fails.
    pub fn new(options: &OptionSet) -> Result<Self, Error> {
        // SAFETY: no preconditions.
        let raw = unsafe { sys::mpv_create() };
        if raw.is_null() {
            return Err(Error::Mpv {
                call: "mpv_create",
                code: 0,
                message: "out of memory".into(),
            });
        }
        // Destroyed on any error below: mpv_terminate_destroy accepts a
        // handle that was never initialised.
        let handle = Arc::new(Handle(raw));
        for option in options.options() {
            let name = cstring(option.name())?;
            let r = match option.value() {
                OptionValue::Text(v) => {
                    let v = cstring(v)?;
                    // SAFETY: a live, uninitialised handle and two C strings.
                    unsafe { sys::mpv_set_option_string(raw, name.as_ptr(), v.as_ptr()) }
                }
                OptionValue::EmptyList => {
                    let mut list = sys::mpv_node_list {
                        num: 0,
                        values: null_mut(),
                        keys: null_mut(),
                    };
                    let mut node = sys::mpv_node {
                        list: &raw mut list,
                        format: sys::MPV_FORMAT_NODE_ARRAY,
                    };
                    // SAFETY: a node array of zero entries; mpv copies it
                    // during the call.
                    unsafe {
                        sys::mpv_set_option(
                            raw,
                            name.as_ptr(),
                            sys::MPV_FORMAT_NODE,
                            (&raw mut node).cast(),
                        )
                    }
                }
            };
            if r < 0 {
                return Err(mpv_error("mpv_set_option", r));
            }
        }
        // SAFETY: a live handle with its options set.
        let r = unsafe { sys::mpv_initialize(raw) };
        if r < 0 {
            return Err(mpv_error("mpv_initialize", r));
        }
        Ok(Self { handle })
    }

    /// Runs a command, such as `["loadfile", path]`.
    ///
    /// # Errors
    /// A NUL byte in an argument, or mpv refuses the command.
    pub fn command(&self, args: &[&str]) -> Result<(), Error> {
        let owned = args
            .iter()
            .map(|a| cstring(a))
            .collect::<Result<Vec<_>, _>>()?;
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|a| a.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        // SAFETY: a null-terminated array of C strings that outlive the call.
        let r = unsafe { sys::mpv_command(self.handle.0, ptrs.as_mut_ptr()) };
        if r < 0 {
            return Err(mpv_error("mpv_command", r));
        }
        Ok(())
    }

    /// A property as a string; `None` when it is unavailable (such as
    /// `hwdec-current` before a video is decoded).
    ///
    /// Not for the render thread: it waits for the core.
    ///
    /// # Errors
    /// No such property, or another mpv error.
    pub fn get_property(&self, name: &str) -> Result<Option<String>, Error> {
        let name = cstring(name)?;
        let mut out: *mut c_char = null_mut();
        // SAFETY: MPV_FORMAT_STRING writes a char* to `out`.
        let r = unsafe {
            sys::mpv_get_property(
                self.handle.0,
                name.as_ptr(),
                sys::MPV_FORMAT_STRING,
                (&raw mut out).cast(),
            )
        };
        if r == sys::MPV_ERROR_PROPERTY_UNAVAILABLE {
            return Ok(None);
        }
        if r < 0 {
            return Err(mpv_error("mpv_get_property", r));
        }
        // SAFETY: on success `out` is a NUL-terminated string that mpv
        // allocated and we must free.
        let s = unsafe { string(out) };
        // SAFETY: as above, freed once.
        unsafe { sys::mpv_free(out.cast()) };
        Ok(Some(s))
    }

    /// Sets a property from a string.
    ///
    /// # Errors
    /// A NUL byte, or mpv refuses the value.
    pub fn set_property(&self, name: &str, value: &str) -> Result<(), Error> {
        let (name, value) = (cstring(name)?, cstring(value)?);
        // SAFETY: a live handle and two C strings.
        let r =
            unsafe { sys::mpv_set_property_string(self.handle.0, name.as_ptr(), value.as_ptr()) };
        if r < 0 {
            return Err(mpv_error("mpv_set_property_string", r));
        }
        Ok(())
    }

    /// Asks for log lines of `level` and more severe as [`Event::Log`].
    ///
    /// # Errors
    /// An unknown level.
    pub fn request_log_messages(&self, level: &str) -> Result<(), Error> {
        let level = cstring(level)?;
        // SAFETY: a live handle and a C string.
        let r = unsafe { sys::mpv_request_log_messages(self.handle.0, level.as_ptr()) };
        if r < 0 {
            return Err(mpv_error("mpv_request_log_messages", r));
        }
        Ok(())
    }

    /// Waits for the next event, at most `timeout` (`None`: forever);
    /// `None` when the time ran out or [`Waker::wake`] was called.
    pub fn wait_event(&mut self, timeout: Option<Duration>) -> Option<Event> {
        let secs = timeout.map_or(-1.0, |t| t.as_secs_f64());
        // SAFETY: `&mut self` makes this the only mpv_wait_event on the
        // handle. The event is valid until the next call, and is copied
        // out before this function returns.
        let ev = unsafe { &*sys::mpv_wait_event(self.handle.0, secs) };
        Some(match ev.event_id {
            sys::MPV_EVENT_NONE => return None,
            sys::MPV_EVENT_SHUTDOWN => Event::Shutdown,
            sys::MPV_EVENT_LOG_MESSAGE => {
                // SAFETY: a log event's data is an mpv_event_log_message.
                let m = unsafe { &*ev.data.cast::<sys::mpv_event_log_message>() };
                // SAFETY: its strings are NUL-terminated and live until the
                // next wait.
                let (prefix, level, text) =
                    unsafe { (string(m.prefix), string(m.level), string(m.text)) };
                Event::Log {
                    prefix,
                    level,
                    text: text.trim_end_matches('\n').to_owned(),
                }
            }
            sys::MPV_EVENT_START_FILE => Event::StartFile,
            sys::MPV_EVENT_END_FILE => {
                // SAFETY: an end-file event's data is an mpv_event_end_file.
                let e = unsafe { &*ev.data.cast::<sys::mpv_event_end_file>() };
                Event::EndFile {
                    reason: e.reason,
                    error: e.error,
                }
            }
            sys::MPV_EVENT_FILE_LOADED => Event::FileLoaded,
            sys::MPV_EVENT_IDLE => Event::Idle,
            sys::MPV_EVENT_VIDEO_RECONFIG => Event::VideoReconfig,
            sys::MPV_EVENT_PLAYBACK_RESTART => Event::PlaybackRestart,
            other => Event::Other(other),
        })
    }

    /// A reference to the core for another thread: the render thread
    /// makes its [`RenderContext`](crate::RenderContext) from it while
    /// this thread keeps the events.
    #[must_use]
    pub fn core(&self) -> Core {
        Core {
            handle: Arc::clone(&self.handle),
        }
    }

    /// A handle that interrupts [`Mpv::wait_event`] from another thread.
    #[must_use]
    pub fn waker(&self) -> Waker {
        Waker {
            handle: Arc::clone(&self.handle),
        }
    }
}

/// The core, as another thread holds it: it can make a render context
/// and keeps the core alive, but cannot wait for events, which stay with
/// the one [`Mpv`].
#[derive(Clone)]
pub struct Core {
    pub(crate) handle: Arc<Handle>,
}

impl std::fmt::Debug for Core {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Core").finish_non_exhaustive()
    }
}

impl Core {
    /// mpv's clock now, in nanoseconds (`mpv_get_time_ns`): the clock of
    /// [`FrameInfo::target_time_ns`](crate::FrameInfo::target_time_ns).
    /// It is `CLOCK_MONOTONIC` with an origin of mpv's own, so the
    /// difference to `CLOCK_MONOTONIC` is fixed for the process.
    #[must_use]
    pub fn clock_ns(&self) -> i64 {
        // SAFETY: thread-safe on a live handle; reads a clock.
        unsafe { sys::mpv_get_time_ns(self.handle.0) }
    }
}

/// Interrupts a [`Mpv::wait_event`] (`mpv_wakeup`).
#[derive(Clone)]
pub struct Waker {
    handle: Arc<Handle>,
}

impl std::fmt::Debug for Waker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Waker").finish_non_exhaustive()
    }
}

impl Waker {
    /// Makes the current or next `wait_event` return.
    pub fn wake(&self) {
        // SAFETY: thread-safe on a live handle.
        unsafe { sys::mpv_wakeup(self.handle.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::{MpvOption, OptionSet};

    impl Mpv {
        /// The length of a list property read as a node; `None` if it is
        /// not a list.
        fn list_len(&self, name: &str) -> Option<i32> {
            let name = cstring(name).unwrap();
            let mut node = sys::mpv_node {
                list: null_mut(),
                format: 0,
            };
            // SAFETY: MPV_FORMAT_NODE writes an mpv_node, freed below.
            let r = unsafe {
                sys::mpv_get_property(
                    self.handle.0,
                    name.as_ptr(),
                    sys::MPV_FORMAT_NODE,
                    (&raw mut node).cast(),
                )
            };
            assert!(r >= 0, "{}", mpv_error("mpv_get_property", r));
            let len = (node.format == sys::MPV_FORMAT_NODE_ARRAY)
                // SAFETY: a node array's list pointer is valid until freed.
                .then(|| unsafe { (*node.list).num });
            // SAFETY: the node mpv wrote, freed once.
            unsafe { sys::mpv_free_node_contents(&raw mut node) };
            len
        }
    }

    fn core(options: &[MpvOption]) -> Result<Mpv, Error> {
        let mut set = OptionSet::new();
        set.set(MpvOption::text("vo", "null").unwrap());
        set.set(MpvOption::text("ao", "null").unwrap());
        for o in options {
            set.set(o.clone());
        }
        Mpv::new(&set)
    }

    /// S5f finding 3, on the real library: the empty node array clears
    /// the list, while the empty string is a list of one empty item.
    #[test]
    fn an_empty_list_option_clears_the_list() {
        let cleared = core(&[MpvOption::empty_list("scripts").unwrap()]).unwrap();
        assert_eq!(cleared.list_len("options/scripts"), Some(0));
        let one = core(&[MpvOption::text("scripts", "").unwrap()]).unwrap();
        assert_eq!(one.list_len("options/scripts"), Some(1));
    }

    #[test]
    fn options_commands_and_properties_reach_the_core() {
        let mpv = core(&[MpvOption::text("idle", "yes").unwrap()]).unwrap();
        assert_eq!(
            mpv.get_property("options/idle").unwrap().as_deref(),
            Some("yes")
        );
        mpv.set_property("pause", "yes").unwrap();
        assert_eq!(mpv.get_property("pause").unwrap().as_deref(), Some("yes"));
        // Unavailable without a file: None, not an error.
        assert_eq!(mpv.get_property("hwdec-current").unwrap(), None);
        assert!(matches!(
            mpv.get_property("no-such-property"),
            Err(Error::Mpv { code: -8, .. })
        ));
        assert!(matches!(
            mpv.command(&["no-such-command"]),
            Err(Error::Mpv { .. })
        ));
        assert!(matches!(
            mpv.command(&["show-text", "a\0b"]),
            Err(Error::Nul)
        ));
        assert!(matches!(mpv.set_property("pause", "a\0"), Err(Error::Nul)));
        assert!(matches!(
            mpv.set_property("pause", "maybe"),
            Err(Error::Mpv { .. })
        ));
        assert!(Mpv::client_api_version() >= 2 << 16);
    }

    #[test]
    fn a_refused_option_fails_the_core() {
        let err = core(&[MpvOption::text("no-such-option", "1").unwrap()]).unwrap_err();
        assert!(
            matches!(
                err,
                Error::Mpv {
                    call: "mpv_set_option",
                    code: -5,
                    ..
                }
            ),
            "{err}"
        );
    }

    #[test]
    fn events_arrive_and_the_waker_interrupts_a_wait() {
        let mut mpv = core(&[MpvOption::text("idle", "yes").unwrap()]).unwrap();
        mpv.request_log_messages("info").unwrap();
        assert!(mpv.request_log_messages("loud").is_err());
        let waker = mpv.waker();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            waker.wake();
        });
        let start = std::time::Instant::now();
        // Start-up events (Idle among them) come first; then the long
        // wait ends early, with no event, because of the waker.
        while mpv.wait_event(Some(Duration::from_secs(10))).is_some() {}
        assert!(start.elapsed() < Duration::from_secs(5));
        t.join().unwrap();
        mpv.command(&["quit"]).unwrap();
        let mut saw = Vec::new();
        while let Some(e) = mpv.wait_event(Some(Duration::from_secs(5))) {
            saw.push(e.clone());
            if e == Event::Shutdown {
                break;
            }
        }
        assert_eq!(saw.last(), Some(&Event::Shutdown), "{saw:?}");
    }
}
