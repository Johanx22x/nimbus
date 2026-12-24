// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! One render target: a GL texture and framebuffer whose memory is a
//! dmabuf, either exported from the texture
//! (`EGL_MESA_image_dma_buf_export`) or allocated with GBM and imported
//! (`EGL_EXT_image_dma_buf_import_modifiers`).
//!
//! The plane fds are taken once, when the target is made, and owned by
//! it; the frame protocol sends them once per pool (S5a, "Fd hygiene").
//!
//! The texture has immutable storage (`glTexStorage2D`), so its memory,
//! and with it the exported dmabuf, never moves for the target's life.

#![allow(unsafe_code)]

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr::null_mut;
use std::rc::Rc;

use super::egl::{Context, ContextInner, set_cloexec};
use super::gbm::{GbmBo, GbmDevice};
use super::sys::{self, EGLint, Ptr};
use crate::Error;
use crate::format::{Fourcc, Modifier};
use crate::frame::{BufferLayout, PlaneLayout};

/// A texture and framebuffer backed by a dmabuf, in one context.
pub struct RenderTarget {
    pub(crate) ctx: Rc<ContextInner>,
    texture: u32,
    framebuffer: u32,
    image: Ptr,
    /// Destroyed after the image (field order is drop order).
    _bo: Option<GbmBo>,
    internal_format: u32,
    layout: BufferLayout,
    fds: Vec<OwnedFd>,
}

impl std::fmt::Debug for RenderTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RenderTarget")
            .field("layout", &self.layout)
            .finish_non_exhaustive()
    }
}

fn egl_error(call: &'static str) -> Error {
    // SAFETY: no preconditions.
    let code = unsafe { sys::eglGetError() };
    Error::Egl { call, code }
}

/// GL objects made so far, deleted on drop unless handed to a target.
struct Parts<'a> {
    ctx: &'a Rc<ContextInner>,
    texture: u32,
    framebuffer: u32,
    image: Ptr,
}

impl Drop for Parts<'_> {
    fn drop(&mut self) {
        if let Err(e) = self.ctx.make_current() {
            // The GL names die with the context, the image with the
            // display.
            tracing::warn!("leaking a render target's GL objects: {e}");
            return;
        }
        let gl = &self.ctx.gl;
        let d = &self.ctx.display;
        // SAFETY: the context that made these names is current; zero
        // names and a null image are skipped.
        unsafe {
            if self.framebuffer != 0 {
                (gl.delete_framebuffers)(1, &raw const self.framebuffer);
            }
            if self.texture != 0 {
                (gl.delete_textures)(1, &raw const self.texture);
            }
            if !self.image.is_null() {
                (d.ext.destroy_image)(d.dpy, self.image);
            }
        }
    }
}

impl<'a> Parts<'a> {
    fn new(ctx: &'a Rc<ContextInner>) -> Result<Self, Error> {
        ctx.make_current()?;
        let mut parts = Self {
            ctx,
            texture: 0,
            framebuffer: 0,
            image: null_mut(),
        };
        let gl = &ctx.gl;
        // SAFETY: the context is current; the pointer is to one u32.
        unsafe { (gl.gen_textures)(1, &raw mut parts.texture) };
        // SAFETY: the context is current and the texture is its own.
        unsafe { (gl.bind_texture)(sys::GL_TEXTURE_2D, parts.texture) };
        for pname in [sys::GL_TEXTURE_MIN_FILTER, sys::GL_TEXTURE_MAG_FILTER] {
            // SAFETY: the bound texture, a valid parameter and value.
            unsafe { (gl.tex_parameteri)(sys::GL_TEXTURE_2D, pname, sys::GL_NEAREST) };
        }
        ctx.gl_error("create texture")?;
        Ok(parts)
    }

    /// Attaches the texture to a new framebuffer and checks it.
    fn attach(&mut self) -> Result<(), Error> {
        let gl = &self.ctx.gl;
        // SAFETY: the context is current; one u32.
        unsafe { (gl.gen_framebuffers)(1, &raw mut self.framebuffer) };
        // SAFETY: binds and attaches this context's own objects.
        unsafe {
            (gl.bind_framebuffer)(sys::GL_FRAMEBUFFER, self.framebuffer);
            (gl.framebuffer_texture_2d)(
                sys::GL_FRAMEBUFFER,
                sys::GL_COLOR_ATTACHMENT0,
                sys::GL_TEXTURE_2D,
                self.texture,
                0,
            );
        }
        // SAFETY: the framebuffer is bound.
        let status = unsafe { (gl.check_framebuffer_status)(sys::GL_FRAMEBUFFER) };
        // SAFETY: unbinds, back to no framebuffer.
        unsafe { (gl.bind_framebuffer)(sys::GL_FRAMEBUFFER, 0) };
        if status != sys::GL_FRAMEBUFFER_COMPLETE {
            return Err(Error::Gl {
                call: "glCheckFramebufferStatus",
                code: status,
            });
        }
        self.ctx.gl_error("create framebuffer")
    }
}

fn side(v: u32) -> Result<i32, Error> {
    i32::try_from(v).map_err(|_| Error::Buffer("a side does not fit GL's int"))
}

impl RenderTarget {
    /// A texture of `fourcc`, exported: the driver picks the layout.
    pub(crate) fn export(
        ctx: &Context,
        width: u32,
        height: u32,
        fourcc: Fourcc,
    ) -> Result<Self, Error> {
        let internal_format = fourcc
            .gl_internal_format()
            .ok_or(Error::Buffer("a format the pool does not render"))?;
        let c = &ctx.inner;
        let mut parts = Parts::new(c)?;
        let (w, h) = (side(width)?, side(height)?);
        // SAFETY: the texture is bound and current; immutable storage of a
        // sized internal format.
        unsafe { (c.gl.tex_storage_2d)(sys::GL_TEXTURE_2D, 1, internal_format, w, h) };
        c.gl_error("glTexStorage2D")?;
        let d = &c.display;
        let attribs = [sys::EGL_IMAGE_PRESERVED_KHR, 1, sys::EGL_NONE];
        // SAFETY: the current context's texture with storage; the client
        // buffer of EGL_GL_TEXTURE_2D_KHR is the texture name as a pointer.
        parts.image = unsafe {
            (d.ext.create_image)(
                d.dpy,
                c.ctx_handle(),
                sys::EGL_GL_TEXTURE_2D_KHR,
                parts.texture as usize as Ptr,
                attribs.as_ptr(),
            )
        };
        if parts.image.is_null() {
            return Err(egl_error("eglCreateImageKHR(texture)"));
        }
        let (mut code, mut planes) = (0, 0);
        // First the plane count alone (null modifiers, which the extension
        // allows), so that the modifiers array is never too small.
        // SAFETY: a live image; the out pointers are valid or null.
        let ok = unsafe {
            (d.ext.export_query)(
                d.dpy,
                parts.image,
                &raw mut code,
                &raw mut planes,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(egl_error("eglExportDMABUFImageQueryMESA"));
        }
        let planes = usize::try_from(planes).unwrap_or(0);
        if !(1..=4).contains(&planes) {
            return Err(Error::Buffer("an export with no or more than 4 planes"));
        }
        let mut modifiers = [0u64; 4];
        // SAFETY: a live image; modifiers has room for the `planes` (at
        // most 4, checked) entries EGL writes.
        let ok = unsafe {
            (d.ext.export_query)(
                d.dpy,
                parts.image,
                &raw mut code,
                null_mut(),
                modifiers.as_mut_ptr(),
            )
        };
        if ok == 0 {
            return Err(egl_error("eglExportDMABUFImageQueryMESA"));
        }
        let mut raw_fds = [-1; 4];
        let mut strides: [EGLint; 4] = [0; 4];
        let mut offsets: [EGLint; 4] = [0; 4];
        // SAFETY: arrays of 4, enough for `planes`.
        let ok = unsafe {
            (d.ext.export)(
                d.dpy,
                parts.image,
                raw_fds.as_mut_ptr(),
                strides.as_mut_ptr(),
                offsets.as_mut_ptr(),
            )
        };
        if ok == 0 {
            return Err(egl_error("eglExportDMABUFImageMESA"));
        }
        // Own every fd before checking anything, so none leaks.
        let fds: Vec<OwnedFd> = raw_fds[..planes]
            .iter()
            .filter(|&&fd| fd >= 0)
            // SAFETY: new fds from the export, owned by nobody else.
            .map(|&fd| unsafe { OwnedFd::from_raw_fd(fd) })
            .collect();
        if fds.len() != planes {
            // -1 means "same fd as plane 0" in the extension; not seen on
            // either driver, and the frame protocol sends one fd a plane.
            return Err(Error::Buffer("an export that shares a plane's fd"));
        }
        for fd in &fds {
            set_cloexec(fd)?;
        }
        let plane_layouts = (0..planes)
            .map(|p| {
                Ok(PlaneLayout {
                    offset: u32::try_from(offsets[p])
                        .map_err(|_| Error::Buffer("a negative offset"))?,
                    stride: u32::try_from(strides[p])
                        .map_err(|_| Error::Buffer("a negative stride"))?,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        parts.attach()?;
        let layout = BufferLayout {
            width,
            height,
            fourcc: Fourcc(u32::from_ne_bytes(code.to_ne_bytes())),
            modifier: Modifier(modifiers[0]),
            planes: plane_layouts,
        };
        Ok(Self::assemble(parts, None, internal_format, layout, fds))
    }

    /// A GBM buffer in `fourcc` with one of `modifiers`, imported.
    pub(crate) fn allocate(
        ctx: &Context,
        gbm: &GbmDevice,
        width: u32,
        height: u32,
        fourcc: Fourcc,
        modifiers: &[Modifier],
    ) -> Result<Self, Error> {
        let (bo, layout, fds) = gbm.create(width, height, fourcc, modifiers)?;
        Self::import_with(ctx, layout, fds, Some(bo))
    }

    /// A dmabuf imported as a texture and framebuffer of this context.
    #[cfg(any(test, feature = "readback"))]
    pub(crate) fn import(
        ctx: &Context,
        layout: BufferLayout,
        fds: Vec<OwnedFd>,
    ) -> Result<Self, Error> {
        Self::import_with(ctx, layout, fds, None)
    }

    fn import_with(
        ctx: &Context,
        layout: BufferLayout,
        fds: Vec<OwnedFd>,
        bo: Option<GbmBo>,
    ) -> Result<Self, Error> {
        let internal_format = layout
            .fourcc
            .gl_internal_format()
            .ok_or(Error::Buffer("a format the pool does not render"))?;
        if fds.len() != layout.planes.len() || !(1..=4).contains(&fds.len()) {
            return Err(Error::Buffer("one fd per plane, one to four planes"));
        }
        let c = &ctx.inner;
        let mut parts = Parts::new(c)?;
        let mut attribs = vec![
            sys::EGL_WIDTH,
            side(layout.width)?,
            sys::EGL_HEIGHT,
            side(layout.height)?,
            sys::EGL_LINUX_DRM_FOURCC_EXT,
            EGLint::from_ne_bytes(layout.fourcc.0.to_ne_bytes()),
        ];
        let m = layout.modifier.0.to_le_bytes();
        let lo = EGLint::from_le_bytes([m[0], m[1], m[2], m[3]]);
        let hi = EGLint::from_le_bytes([m[4], m[5], m[6], m[7]]);
        for ((plane, fd), names) in layout.planes.iter().zip(&fds).zip(sys::EGL_DMA_BUF_PLANE) {
            let [fd_name, offset_name, pitch_name, lo_name, hi_name] = names;
            attribs.extend([
                fd_name,
                fd.as_raw_fd(),
                offset_name,
                EGLint::try_from(plane.offset)
                    .map_err(|_| Error::Buffer("an offset over 2 GiB"))?,
                pitch_name,
                EGLint::try_from(plane.stride).map_err(|_| Error::Buffer("a stride over 2 GiB"))?,
                lo_name,
                lo,
                hi_name,
                hi,
            ]);
        }
        attribs.push(sys::EGL_NONE);
        let d = &c.display;
        // SAFETY: a terminated attribute list naming fds that are open for
        // the call; EGL takes its own reference to the dmabufs.
        parts.image = unsafe {
            (d.ext.create_image)(
                d.dpy,
                null_mut(),
                sys::EGL_LINUX_DMA_BUF_EXT,
                null_mut(),
                attribs.as_ptr(),
            )
        };
        if parts.image.is_null() {
            return Err(egl_error("eglCreateImageKHR(dmabuf)"));
        }
        // SAFETY: the texture is bound in the current context and the image
        // is live.
        unsafe { (c.gl.image_target_texture)(sys::GL_TEXTURE_2D, parts.image) };
        c.gl_error("glEGLImageTargetTexture2DOES")?;
        parts.attach()?;
        Ok(Self::assemble(parts, bo, internal_format, layout, fds))
    }

    fn assemble(
        parts: Parts<'_>,
        bo: Option<GbmBo>,
        internal_format: u32,
        layout: BufferLayout,
        fds: Vec<OwnedFd>,
    ) -> Self {
        let parts = std::mem::ManuallyDrop::new(parts);
        Self {
            ctx: Rc::clone(parts.ctx),
            texture: parts.texture,
            framebuffer: parts.framebuffer,
            image: parts.image,
            _bo: bo,
            internal_format,
            layout,
            fds,
        }
    }

    /// The buffer's layout.
    #[must_use]
    pub fn layout(&self) -> &BufferLayout {
        &self.layout
    }

    /// One dmabuf fd per plane.
    #[must_use]
    pub fn fds(&self) -> &[OwnedFd] {
        &self.fds
    }

    pub(crate) fn framebuffer(&self) -> u32 {
        self.framebuffer
    }

    pub(crate) fn internal_format(&self) -> u32 {
        self.internal_format
    }

    /// The whole framebuffer as tightly packed RGBA8, row 0 first.
    #[cfg(any(test, feature = "readback"))]
    pub(crate) fn read_rgba(&self) -> Result<Vec<u8>, Error> {
        let c = &self.ctx;
        c.make_current()?;
        let (w, h) = (side(self.layout.width)?, side(self.layout.height)?);
        let len = usize::try_from(self.layout.width).unwrap_or(0)
            * usize::try_from(self.layout.height).unwrap_or(0)
            * 4;
        let mut px = vec![0u8; len];
        // SAFETY: the current context's own framebuffer; px holds w*h*4
        // bytes with a pack alignment of 1.
        unsafe {
            (c.gl.bind_framebuffer)(sys::GL_FRAMEBUFFER, self.framebuffer);
            (c.gl.pixel_storei)(sys::GL_PACK_ALIGNMENT, 1);
            (c.gl.read_pixels)(
                0,
                0,
                w,
                h,
                sys::GL_RGBA,
                sys::GL_UNSIGNED_BYTE,
                px.as_mut_ptr().cast(),
            );
            (c.gl.bind_framebuffer)(sys::GL_FRAMEBUFFER, 0);
        }
        c.gl_error("glReadPixels")?;
        Ok(px)
    }
}

/// Imports `fds` as a buffer of `layout` on `context` and reads it back
/// as tightly packed RGBA8, row 0 first: what a consumer of the frames
/// sees, for the helper's end-to-end test. Not in the helper binary
/// itself (the `readback` feature is for tests).
///
/// # Errors
/// The import or the read fails.
#[cfg(feature = "readback")]
pub fn read_back(
    context: &Context,
    layout: BufferLayout,
    fds: Vec<OwnedFd>,
) -> Result<Vec<u8>, Error> {
    RenderTarget::import(context, layout, fds)?.read_rgba()
}

impl Drop for RenderTarget {
    fn drop(&mut self) {
        // Hand the names back to the same cleanup a failed build uses.
        drop(Parts {
            ctx: &self.ctx,
            texture: self.texture,
            framebuffer: self.framebuffer,
            image: self.image,
        });
    }
}
