// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A headless EGL display on one GPU, OpenGL contexts on it, and native
//! fences.
//!
//! - **Platform:** `EGL_EXT_platform_device`, the device chosen by its DRM
//!   render node ([`crate::device`]); the first matching device that
//!   initialises wins (glvnd lists NVIDIA twice, S5a).
//! - **Context:** OpenGL 4.5 core with no config and no surface
//!   (`EGL_KHR_no_config_context`, `EGL_KHR_surfaceless_context`): the
//!   helper only renders into FBOs and never touches a window system.
//! - **Fence:** after each frame, `EGL_ANDROID_native_fence_sync` gives a
//!   `sync_file` fd, owned at once.
//!
//! Rejected: the surfaceless Mesa platform (`EGL_MESA_platform_surfaceless`)
//! cannot choose the GPU, and GBM's EGL platform needs a GBM device even
//! when buffers are exported, not allocated. Both are also in S5a's notes.
//!
//! # Safety model
//!
//! - [`Display`] and [`Context`] hold raw EGL handles and are reference
//!   counted with `Rc`, so they are neither `Send` nor `Sync`: an EGL
//!   context can be current on one thread only, and everything that uses
//!   one stays on the thread that made it.
//! - Every GL call makes its context current first if it is not, so
//!   GL names (textures, framebuffers) are always used in the context
//!   that made them, even with two contexts on one thread.
//! - Objects that need the display or context alive (contexts, images,
//!   render targets, the mpv render context) hold an `Rc` to it, so
//!   teardown order is enforced by ownership.
//! - `eglGetPlatformDisplayEXT` returns the same handle each time for one
//!   device, and `eglTerminate` would invalidate every context on it. A
//!   process-wide registry refuses a second [`Display`] on a handle that
//!   is open, so no safe code can terminate a display another `Display`
//!   still uses.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char};
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::Mutex;

use super::sys::{self, EGLint, EglExt, Gl, Ptr};
use crate::Error;
use crate::device::{DeviceNodes, matching_devices, sysfs_device};
use crate::format::{DriverModifier, Fourcc, Modifier};

/// EGL display handles open in this process, as addresses.
static OPEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Display extensions the render core needs.
const REQUIRED: [&str; 7] = [
    "EGL_KHR_surfaceless_context",
    "EGL_KHR_no_config_context",
    "EGL_KHR_gl_texture_2D_image",
    "EGL_MESA_image_dma_buf_export",
    "EGL_EXT_image_dma_buf_import_modifiers",
    "EGL_KHR_fence_sync",
    "EGL_ANDROID_native_fence_sync",
];

/// Sets `FD_CLOEXEC` on an fd a driver made.
///
/// NVIDIA's EGL export (620.85) gives dmabuf fds without it (checked by
/// the GPU tests through `/proc/self/fdinfo`), and mpv starts processes:
/// without the flag they would inherit every buffer. There is a window
/// between the driver making the fd and this call in which another
/// thread's `fork` and `exec` could still inherit it; no driver API here
/// takes a flag to close it.
pub(crate) fn set_cloexec(fd: &OwnedFd) -> Result<(), Error> {
    rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC).map_err(|e| Error::Os {
        call: "fcntl(F_SETFD, FD_CLOEXEC)",
        source: e.into(),
    })
}

fn egl_error(call: &'static str) -> Error {
    // SAFETY: eglGetError has no preconditions.
    let code = unsafe { sys::eglGetError() };
    Error::Egl { call, code }
}

/// Copies a C string from EGL or GL, or "" for null.
///
/// # Safety
/// `p` is null or a NUL-terminated string that lives for the call.
unsafe fn string(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        // SAFETY: the caller promises a NUL-terminated string.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

/// Looks up an entry point by name.
fn lookup(name: &'static str) -> Result<Ptr, Error> {
    let c = CString::new(name).map_err(|_| Error::Nul)?;
    // SAFETY: a valid NUL-terminated name; eglGetProcAddress may be
    // called with no display or context.
    let p = unsafe { sys::eglGetProcAddress(c.as_ptr()) };
    if p.is_null() {
        Err(Error::MissingEntryPoint(name))
    } else {
        Ok(p)
    }
}

/// Gives an entry point's address its function pointer type.
///
/// # Safety
/// `T` is the C signature, from its header, of the function at `p`.
unsafe fn cast<T: Copy>(p: Ptr) -> T {
    assert_eq!(size_of::<T>(), size_of::<Ptr>(), "a function pointer type");
    // SAFETY: same size (checked), and the caller promises the type.
    unsafe { std::mem::transmute_copy(&p) }
}

/// Looks up an entry point and gives it its C signature.
macro_rules! entry {
    ($name:literal) => {{
        let p = lookup($name)?;
        // SAFETY: p is the non-null address of $name, and the field it is
        // stored in has that function's signature from its header.
        unsafe { cast(p) }
    }};
}

fn load_ext() -> Result<EglExt, Error> {
    Ok(EglExt {
        query_devices: entry!("eglQueryDevicesEXT"),
        query_device_string: entry!("eglQueryDeviceStringEXT"),
        get_platform_display: entry!("eglGetPlatformDisplayEXT"),
        create_image: entry!("eglCreateImageKHR"),
        destroy_image: entry!("eglDestroyImageKHR"),
        export_query: entry!("eglExportDMABUFImageQueryMESA"),
        export: entry!("eglExportDMABUFImageMESA"),
        create_sync: entry!("eglCreateSyncKHR"),
        destroy_sync: entry!("eglDestroySyncKHR"),
        dup_native_fence: entry!("eglDupNativeFenceFDANDROID"),
        query_modifiers: entry!("eglQueryDmaBufModifiersEXT"),
    })
}

fn load_gl() -> Result<Gl, Error> {
    Ok(Gl {
        gen_textures: entry!("glGenTextures"),
        delete_textures: entry!("glDeleteTextures"),
        bind_texture: entry!("glBindTexture"),
        tex_storage_2d: entry!("glTexStorage2D"),
        tex_parameteri: entry!("glTexParameteri"),
        gen_framebuffers: entry!("glGenFramebuffers"),
        delete_framebuffers: entry!("glDeleteFramebuffers"),
        bind_framebuffer: entry!("glBindFramebuffer"),
        framebuffer_texture_2d: entry!("glFramebufferTexture2D"),
        check_framebuffer_status: entry!("glCheckFramebufferStatus"),
        flush: entry!("glFlush"),
        get_error: entry!("glGetError"),
        get_string: entry!("glGetString"),
        image_target_texture: entry!("glEGLImageTargetTexture2DOES"),
        #[cfg(any(test, feature = "readback"))]
        read_pixels: entry!("glReadPixels"),
        #[cfg(any(test, feature = "readback"))]
        pixel_storei: entry!("glPixelStorei"),
    })
}

pub(crate) struct DisplayInner {
    pub(crate) dpy: Ptr,
    pub(crate) ext: EglExt,
    node: PathBuf,
    /// The GPU, as its canonical sysfs device path.
    device: PathBuf,
    vendor: String,
    extensions: String,
}

impl Drop for DisplayInner {
    fn drop(&mut self) {
        // SAFETY: dpy was initialised by Display::open, and every context
        // and image on it holds this Rc, so none is left.
        unsafe { sys::eglTerminate(self.dpy) };
        let mut open = OPEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        open.retain(|&d| d != self.dpy as usize);
    }
}

/// An initialised EGL display on one GPU.
#[derive(Clone)]
pub struct Display {
    pub(crate) inner: Rc<DisplayInner>,
}

impl std::fmt::Debug for Display {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Display")
            .field("node", &self.inner.node)
            .field("vendor", &self.inner.vendor)
            .finish_non_exhaustive()
    }
}

impl Display {
    /// Opens the GPU of a DRM render node, such as `/dev/dri/renderD128`.
    ///
    /// # Errors
    /// No EGL device is that GPU, none of them initialises with the
    /// extensions the render core needs, or the display is already open in
    /// this process.
    pub fn open(node: &Path) -> Result<Self, Error> {
        let ext = load_ext()?;
        let wanted = sysfs_device(node).ok_or_else(|| Error::NoDevice(node.to_owned()))?;
        let mut devices = [null_mut(); 16];
        let mut n: EGLint = 0;
        // SAFETY: the array holds 16 entries and EGL writes at most that
        // many, and their count to n.
        let ok = unsafe { (ext.query_devices)(16, devices.as_mut_ptr(), &raw mut n) };
        if ok == 0 {
            return Err(egl_error("eglQueryDevicesEXT"));
        }
        let devices = &devices[..usize::try_from(n).unwrap_or(0).min(16)];
        let nodes: Vec<DeviceNodes> = devices
            .iter()
            .map(|&d| {
                let query = |attr| {
                    // SAFETY: d is a device EGL just listed; a missing
                    // string is null (and an EGL error, cleared below).
                    let s = unsafe { string((ext.query_device_string)(d, attr)) };
                    // SAFETY: no preconditions.
                    unsafe { sys::eglGetError() };
                    Some(s).filter(|s| !s.is_empty())
                };
                DeviceNodes {
                    render_node: query(sys::EGL_DRM_RENDER_NODE_FILE_EXT),
                    device_file: query(sys::EGL_DRM_DEVICE_FILE_EXT),
                }
            })
            .collect();
        let mut last = Error::NoDevice(node.to_owned());
        for i in matching_devices(&nodes, &wanted, sysfs_device) {
            match Self::init(ext, devices[i], node, &wanted) {
                // Open already: a later listing of the same GPU would only
                // fail for another reason and hide this one.
                r @ (Ok(_) | Err(Error::AlreadyOpen(_))) => return r,
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn init(ext: EglExt, device: Ptr, node: &Path, gpu: &Path) -> Result<Self, Error> {
        let attribs = [sys::EGL_NONE];
        // SAFETY: device is an EGLDeviceEXT from eglQueryDevicesEXT and the
        // attribute list is terminated.
        let dpy = unsafe {
            (ext.get_platform_display)(sys::EGL_PLATFORM_DEVICE_EXT, device, attribs.as_ptr())
        };
        if dpy.is_null() {
            return Err(egl_error("eglGetPlatformDisplayEXT"));
        }
        {
            let mut open = OPEN
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if open.contains(&(dpy as usize)) {
                return Err(Error::AlreadyOpen(node.to_owned()));
            }
            let (mut major, mut minor) = (0, 0);
            // SAFETY: dpy is a display handle from EGL; the out pointers
            // are valid.
            if unsafe { sys::eglInitialize(dpy, &raw mut major, &raw mut minor) } == 0 {
                return Err(egl_error("eglInitialize"));
            }
            open.push(dpy as usize);
        }
        // From here on, dropping `inner` terminates the display.
        let mut inner = DisplayInner {
            dpy,
            ext,
            node: node.to_owned(),
            device: gpu.to_owned(),
            vendor: String::new(),
            extensions: String::new(),
        };
        // SAFETY: dpy is initialised; the strings live as long as it.
        unsafe {
            inner.vendor = string(sys::eglQueryString(dpy, sys::EGL_VENDOR));
        }
        // SAFETY: as above.
        unsafe {
            inner.extensions = string(sys::eglQueryString(dpy, sys::EGL_EXTENSIONS));
        }
        let display = Self {
            inner: Rc::new(inner),
        };
        if let Some(missing) = REQUIRED.iter().find(|e| !display.has_extension(e)) {
            return Err(Error::MissingExtension(missing));
        }
        Ok(display)
    }

    /// The render node it was opened with.
    #[must_use]
    pub fn node(&self) -> &Path {
        &self.inner.node
    }

    /// The GPU, as its canonical sysfs device path.
    #[must_use]
    pub fn device(&self) -> &Path {
        &self.inner.device
    }

    /// `EGL_VENDOR`.
    #[must_use]
    pub fn vendor(&self) -> &str {
        &self.inner.vendor
    }

    /// Whether the display lists an extension.
    #[must_use]
    pub fn has_extension(&self, name: &str) -> bool {
        self.inner.extensions.split_whitespace().any(|e| e == name)
    }

    /// The modifiers the driver can import `fourcc` with, and whether each
    /// is for sampling only (`eglQueryDmaBufModifiersEXT`).
    ///
    /// # Errors
    /// The query fails (an unknown format, for one).
    pub fn render_modifiers(&self, fourcc: Fourcc) -> Result<Vec<DriverModifier>, Error> {
        let d = &self.inner;
        let code = EGLint::from_ne_bytes(fourcc.0.to_ne_bytes());
        let mut n: EGLint = 0;
        // SAFETY: a count query: null arrays with max 0.
        let ok =
            unsafe { (d.ext.query_modifiers)(d.dpy, code, 0, null_mut(), null_mut(), &raw mut n) };
        if ok == 0 {
            return Err(egl_error("eglQueryDmaBufModifiersEXT"));
        }
        let len = usize::try_from(n).unwrap_or(0);
        let mut mods = vec![0u64; len];
        let mut external = vec![0u32; len];
        // SAFETY: both arrays hold n entries and EGL writes at most n.
        let ok = unsafe {
            (d.ext.query_modifiers)(
                d.dpy,
                code,
                n,
                mods.as_mut_ptr(),
                external.as_mut_ptr(),
                &raw mut n,
            )
        };
        if ok == 0 {
            return Err(egl_error("eglQueryDmaBufModifiersEXT"));
        }
        let len = usize::try_from(n).unwrap_or(0).min(mods.len());
        Ok(mods[..len]
            .iter()
            .zip(&external[..len])
            .map(|(&m, &e)| DriverModifier {
                modifier: Modifier(m),
                external_only: e != 0,
            })
            .collect())
    }

    /// An OpenGL 4.5 core context with no surface, made current on this
    /// thread.
    ///
    /// # Errors
    /// EGL refuses the context or making it current.
    pub fn create_context(&self) -> Result<Context, Error> {
        let d = &self.inner;
        // SAFETY: no preconditions; binds the API for this thread.
        if unsafe { sys::eglBindAPI(sys::EGL_OPENGL_API) } == 0 {
            return Err(egl_error("eglBindAPI"));
        }
        let attribs = [
            sys::EGL_CONTEXT_MAJOR_VERSION,
            4,
            sys::EGL_CONTEXT_MINOR_VERSION,
            5,
            sys::EGL_CONTEXT_OPENGL_PROFILE_MASK,
            sys::EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
            sys::EGL_NONE,
        ];
        // SAFETY: an initialised display, no config (no_config_context),
        // no share context, a terminated attribute list.
        let ctx = unsafe { sys::eglCreateContext(d.dpy, null_mut(), null_mut(), attribs.as_ptr()) };
        if ctx.is_null() {
            return Err(egl_error("eglCreateContext"));
        }
        let gl = match load_gl() {
            Ok(gl) => gl,
            Err(e) => {
                // SAFETY: ctx was just created on dpy and is not current.
                unsafe { sys::eglDestroyContext(d.dpy, ctx) };
                return Err(e);
            }
        };
        let inner = Rc::new(ContextInner {
            display: Rc::clone(&self.inner),
            ctx,
            gl,
        });
        inner.make_current()?;
        Ok(Context { inner })
    }
}

pub(crate) struct ContextInner {
    pub(crate) display: Rc<DisplayInner>,
    ctx: Ptr,
    pub(crate) gl: Gl,
}

impl ContextInner {
    /// The raw EGL context.
    pub(crate) fn ctx_handle(&self) -> Ptr {
        self.ctx
    }

    /// Makes this context current on the calling thread if it is not.
    pub(crate) fn make_current(&self) -> Result<(), Error> {
        // SAFETY: no preconditions.
        if unsafe { sys::eglGetCurrentContext() } == self.ctx {
            return Ok(());
        }
        // SAFETY: ctx belongs to the initialised display; no surfaces
        // (surfaceless_context). The context is only ever used from the
        // thread that owns this !Send value, so it is not current on
        // another thread.
        let ok = unsafe { sys::eglMakeCurrent(self.display.dpy, null_mut(), null_mut(), self.ctx) };
        if ok == 0 {
            return Err(egl_error("eglMakeCurrent"));
        }
        Ok(())
    }

    /// The first GL error since the last check, if any.
    pub(crate) fn gl_error(&self, call: &'static str) -> Result<(), Error> {
        // SAFETY: the context is current (callers made it so).
        let code = unsafe { (self.gl.get_error)() };
        if code == sys::GL_NO_ERROR {
            Ok(())
        } else {
            Err(Error::Gl { call, code })
        }
    }
}

impl Drop for ContextInner {
    fn drop(&mut self) {
        // SAFETY: ctx was created on dpy, which this Rc keeps alive. If it
        // is current here, it is released first; nothing else holds it.
        unsafe {
            if sys::eglGetCurrentContext() == self.ctx {
                sys::eglMakeCurrent(self.display.dpy, null_mut(), null_mut(), null_mut());
            }
            sys::eglDestroyContext(self.display.dpy, self.ctx);
        }
    }
}

/// An OpenGL context on a [`Display`], usable on the thread that made it.
#[derive(Clone)]
pub struct Context {
    pub(crate) inner: Rc<ContextInner>,
}

impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("node", &self.inner.display.node)
            .finish_non_exhaustive()
    }
}

impl Context {
    /// The display it is on.
    #[must_use]
    pub fn display(&self) -> Display {
        Display {
            inner: Rc::clone(&self.inner.display),
        }
    }

    /// Makes it current on this thread (every method here does that
    /// itself; this is for the libmpv render calls' callers).
    ///
    /// # Errors
    /// `eglMakeCurrent` fails.
    pub fn make_current(&self) -> Result<(), Error> {
        self.inner.make_current()
    }

    /// `GL_RENDERER`.
    ///
    /// # Errors
    /// The context cannot be made current.
    pub fn renderer(&self) -> Result<String, Error> {
        self.inner.make_current()?;
        // SAFETY: the context is current; glGetString returns a static
        // NUL-terminated string or null.
        Ok(unsafe { string((self.inner.gl.get_string)(sys::GL_RENDERER).cast()) })
    }

    /// A native fence for everything submitted to the GPU so far in this
    /// context: a `sync_file` fd that signals when the GPU is done.
    ///
    /// # Errors
    /// EGL cannot make the sync or give its fd.
    pub fn fence(&self) -> Result<OwnedFd, Error> {
        let c = &self.inner;
        c.make_current()?;
        let d = &c.display;
        let attribs = [
            sys::EGL_SYNC_NATIVE_FENCE_FD_ANDROID,
            sys::EGL_NO_NATIVE_FENCE_FD_ANDROID,
            sys::EGL_NONE,
        ];
        // SAFETY: initialised display, current context, terminated list.
        let sync = unsafe {
            (d.ext.create_sync)(d.dpy, sys::EGL_SYNC_NATIVE_FENCE_ANDROID, attribs.as_ptr())
        };
        if sync.is_null() {
            return Err(egl_error("eglCreateSyncKHR"));
        }
        // The fd exists only once the fence command is flushed
        // (EGL_ANDROID_native_fence_sync).
        // SAFETY: the context is current.
        unsafe { (c.gl.flush)() };
        // SAFETY: sync is a native fence sync on dpy.
        let fd = unsafe { (d.ext.dup_native_fence)(d.dpy, sync) };
        let fd_error = (fd < 0).then(|| egl_error("eglDupNativeFenceFDANDROID"));
        // SAFETY: sync is ours and no longer needed: the fd is a separate
        // reference to the same fence.
        unsafe { (d.ext.destroy_sync)(d.dpy, sync) };
        if let Some(e) = fd_error {
            return Err(e);
        }
        // SAFETY: a new fd from eglDupNativeFenceFDANDROID, owned by no one.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        set_cloexec(&fd)?;
        Ok(fd)
    }
}
