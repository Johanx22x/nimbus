// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A headless EGL context on one GPU, picked by its DRM render node through
//! `EGL_EXT_platform_device`. No window system is touched.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use crate::ffi::*;

pub struct Gpu {
    pub egl: Egl,
    pub gl: Gl,
    pub dpy: Ptr,
    pub ctx: Ptr,
    pub node: String,
    pub egl_vendor: String,
    pub gl_renderer: String,
    pub gl_version: String,
    pub egl_extensions: String,
}

/// The PCI device a DRM node belongs to, as a canonical sysfs path.
fn pci_of(node: &str) -> Option<PathBuf> {
    let name = Path::new(node).file_name()?.to_str()?;
    std::fs::canonicalize(format!("/sys/class/drm/{name}/device")).ok()
}

impl Gpu {
    pub fn open(node: &str) -> Result<Self, String> {
        unsafe {
            let egl = Egl::load();
            let mut devs = [null_mut(); 16];
            let mut n = 0;
            if (egl.query_devices)(devs.len() as i32, devs.as_mut_ptr(), &mut n) == 0 {
                return Err(format!("eglQueryDevicesEXT failed: {:#x}", eglGetError()));
            }
            let want = pci_of(node).ok_or_else(|| format!("no sysfs entry for {node}"))?;
            let mut chosen = Vec::new();
            let mut seen = Vec::new();
            for &d in &devs[..n as usize] {
                // Render node string where the driver has it, else the
                // primary node; both map to the same PCI device.
                for attr in [EGL_DRM_RENDER_NODE_FILE_EXT, EGL_DRM_DEVICE_FILE_EXT] {
                    let s = cstr((egl.query_device_string)(d, attr));
                    seen.push(s.clone());
                    if !s.is_empty() && pci_of(&s).as_ref() == Some(&want) && !chosen.contains(&d) {
                        chosen.push(d);
                    }
                }
                eglGetError(); // clear EGL_BAD_PARAMETER from a missing string
            }
            if chosen.is_empty() {
                // S5c: what each device said, to see what a sandbox hid.
                let exts: Vec<String> = devs[..n as usize]
                    .iter()
                    .map(|&d| cstr((egl.query_device_string)(d, EGL_EXTENSIONS)))
                    .collect();
                return Err(format!(
                    "no EGL device for {node} among {n}: DRM files {seen:?}, extensions {exts:?}"
                ));
            }
            // With glvnd, more than one vendor library can list the same
            // GPU (Mesa lists the NVIDIA card too, then fails to
            // initialise it): take the first that initialises.
            let mut dpy = null_mut();
            let mut errs = Vec::new();
            for dev in chosen {
                let attribs = [EGL_NONE];
                let d = (egl.get_platform_display)(EGL_PLATFORM_DEVICE_EXT, dev, attribs.as_ptr());
                let (mut maj, mut min) = (0, 0);
                if !d.is_null() && eglInitialize(d, &mut maj, &mut min) != 0 {
                    dpy = d;
                    break;
                }
                errs.push(format!("{:#x}", eglGetError()));
            }
            if dpy.is_null() {
                return Err(format!("no EGL device for {node} initialised: {errs:?}"));
            }
            let egl_vendor = cstr(eglQueryString(dpy, EGL_VENDOR));
            let egl_extensions = cstr(eglQueryString(dpy, EGL_EXTENSIONS));
            eglBindAPI(EGL_OPENGL_API);
            // No config, no surface: EGL_KHR_no_config_context and
            // EGL_KHR_surfaceless_context, rendering only into FBOs.
            let ctx_attribs = [
                EGL_CONTEXT_MAJOR_VERSION,
                4,
                EGL_CONTEXT_MINOR_VERSION,
                5,
                EGL_CONTEXT_OPENGL_PROFILE_MASK,
                EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
                EGL_NONE,
            ];
            let ctx = eglCreateContext(dpy, null_mut(), null_mut(), ctx_attribs.as_ptr());
            if ctx.is_null() {
                return Err(format!("eglCreateContext: {:#x}", eglGetError()));
            }
            if eglMakeCurrent(dpy, null_mut(), null_mut(), ctx) == 0 {
                return Err(format!("eglMakeCurrent: {:#x}", eglGetError()));
            }
            let gl = Gl::load();
            let gl_renderer = cstr((gl.get_string)(GL_RENDERER));
            let gl_version = cstr((gl.get_string)(GL_VERSION));
            Ok(Self {
                egl,
                gl,
                dpy,
                ctx,
                node: node.to_owned(),
                egl_vendor,
                gl_renderer,
                gl_version,
                egl_extensions,
            })
        }
    }

    pub fn has_ext(&self, name: &str) -> bool {
        self.egl_extensions.split_whitespace().any(|e| e == name)
    }

    /// The modifiers this display can import for `fourcc`, with their
    /// external-only flag.
    pub fn import_modifiers(&self, fourcc: u32) -> Vec<(u64, bool)> {
        unsafe {
            let mut n = 0;
            (self.egl.query_modifiers)(self.dpy, fourcc as i32, 0, null_mut(), null_mut(), &mut n);
            let mut mods = vec![0u64; n as usize];
            let mut ext = vec![0u32; n as usize];
            (self.egl.query_modifiers)(
                self.dpy,
                fourcc as i32,
                n,
                mods.as_mut_ptr(),
                ext.as_mut_ptr(),
                &mut n,
            );
            mods.into_iter()
                .zip(ext.into_iter().map(|e| e != 0))
                .collect()
        }
    }

    /// Reads the bound framebuffer as tightly packed RGBA8, row 0 first.
    pub fn read_rgba(&self, w: i32, h: i32) -> Vec<u8> {
        let mut px = vec![0u8; (w * h * 4) as usize];
        unsafe {
            (self.gl.pixel_storei)(GL_PACK_ALIGNMENT, 1);
            (self.gl.read_pixels)(
                0,
                0,
                w,
                h,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                px.as_mut_ptr() as *mut c_void,
            );
        }
        px
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            eglMakeCurrent(self.dpy, null_mut(), null_mut(), null_mut());
            eglDestroyContext(self.dpy, self.ctx);
            eglTerminate(self.dpy);
        }
    }
}

/// FNV-1a over a pixel buffer: equal pixels on both sides of the socket.
pub fn fnv(px: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &b in px {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// The pixel at `(x, y)` of a tightly packed RGBA8 buffer, row 0 first.
pub fn pixel(px: &[u8], w: i32, x: i32, y: i32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2], px[i + 3]]
}

pub fn fourcc_str(f: u32) -> String {
    f.to_le_bytes().iter().map(|&b| b as char).collect()
}
