// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! GBM buffers, for the layouts a GL texture export does not give.
//!
//! On the Intel iGPU a texture exports X-tiled; when the consumer only
//! takes LINEAR (a compositor on the other GPU), the buffer has to be
//! allocated in that layout and rendered into, which is what GBM is for
//! here. `gbm_bo_create_with_modifiers2` lets the driver pick among the
//! allowed modifiers ([`crate::format::Strategy::Allocate`]).
//!
//! Rejected: `gbm_bo_create` with `GBM_BO_USE_LINEAR`. It cannot say
//! "one of these modifiers", and on NVIDIA it fails with `EINVAL` (S5a).

#![allow(unsafe_code)]

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rustix::fs::{Mode, OFlags};

use super::egl::set_cloexec;
use super::sys::{self, Ptr};
use crate::Error;
use crate::device::sysfs_device;
use crate::format::{Fourcc, Modifier};
use crate::frame::{BufferLayout, PlaneLayout};

struct DeviceInner {
    dev: Ptr,
    /// The render node; GBM does not close it, so it must outlive `dev`.
    _fd: OwnedFd,
}

impl Drop for DeviceInner {
    fn drop(&mut self) {
        // SAFETY: dev came from gbm_create_device, and every buffer on it
        // holds this Rc, so none is left.
        unsafe { sys::gbm_device_destroy(self.dev) };
    }
}

/// A GBM device on a DRM render node.
pub struct GbmDevice {
    inner: Rc<DeviceInner>,
    /// The GPU, as its canonical sysfs device path.
    pub(crate) device: PathBuf,
}

impl std::fmt::Debug for GbmDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GbmDevice").finish_non_exhaustive()
    }
}

/// A buffer object; destroyed on drop, after the GL objects on it.
pub(crate) struct GbmBo {
    _device: Rc<DeviceInner>,
    bo: Ptr,
}

impl Drop for GbmBo {
    fn drop(&mut self) {
        // SAFETY: bo came from gbm_bo_create_with_modifiers2 on the device
        // this Rc keeps alive. Its exported fds are separate references.
        unsafe { sys::gbm_bo_destroy(self.bo) };
    }
}

impl GbmDevice {
    /// Opens a GBM device on a render node, such as `/dev/dri/renderD128`.
    ///
    /// # Errors
    /// The node cannot be opened, is not a GPU's, or GBM refuses it.
    pub fn open(node: &Path) -> Result<Self, Error> {
        let device = sysfs_device(node).ok_or_else(|| Error::NoDevice(node.to_owned()))?;
        let fd =
            rustix::fs::open(node, OFlags::RDWR | OFlags::CLOEXEC, Mode::empty()).map_err(|e| {
                Error::Os {
                    call: "open render node",
                    source: e.into(),
                }
            })?;
        // SAFETY: fd is an open render node that DeviceInner keeps open
        // for as long as the device lives.
        let dev = unsafe { sys::gbm_create_device(fd.as_raw_fd()) };
        if dev.is_null() {
            return Err(Error::Os {
                call: "gbm_create_device",
                source: std::io::Error::last_os_error(),
            });
        }
        Ok(Self {
            inner: Rc::new(DeviceInner { dev, _fd: fd }),
            device,
        })
    }

    /// The GPU, as its canonical sysfs device path.
    #[must_use]
    pub fn device(&self) -> &Path {
        &self.device
    }

    /// A rendering buffer in `fourcc` with one of `modifiers`, its layout
    /// and one owned fd per plane.
    pub(crate) fn create(
        &self,
        width: u32,
        height: u32,
        fourcc: Fourcc,
        modifiers: &[Modifier],
    ) -> Result<(GbmBo, BufferLayout, Vec<OwnedFd>), Error> {
        let mods: Vec<u64> = modifiers.iter().map(|m| m.0).collect();
        let count = u32::try_from(mods.len()).map_err(|_| Error::Buffer("too many modifiers"))?;
        // SAFETY: a live device; mods holds count entries.
        let bo = unsafe {
            sys::gbm_bo_create_with_modifiers2(
                self.inner.dev,
                width,
                height,
                fourcc.0,
                mods.as_ptr(),
                count,
                sys::GBM_BO_USE_RENDERING,
            )
        };
        if bo.is_null() {
            return Err(Error::Os {
                call: "gbm_bo_create_with_modifiers2",
                source: std::io::Error::last_os_error(),
            });
        }
        let bo = GbmBo {
            _device: Rc::clone(&self.inner),
            bo,
        };
        // SAFETY: bo is a live buffer object.
        let planes = unsafe { sys::gbm_bo_get_plane_count(bo.bo) };
        if !(1..=4).contains(&planes) {
            return Err(Error::Buffer("a GBM buffer with no or more than 4 planes"));
        }
        // SAFETY: as above.
        let modifier = Modifier(unsafe { sys::gbm_bo_get_modifier(bo.bo) });
        // SAFETY: as above.
        let got = Fourcc(unsafe { sys::gbm_bo_get_format(bo.bo) });
        let mut layout = BufferLayout {
            width,
            height,
            fourcc: got,
            modifier,
            planes: Vec::new(),
        };
        let mut fds = Vec::new();
        for p in 0..planes {
            // SAFETY: p is a plane of bo.
            let fd = unsafe { sys::gbm_bo_get_fd_for_plane(bo.bo, p) };
            if fd < 0 {
                return Err(Error::Os {
                    call: "gbm_bo_get_fd_for_plane",
                    source: std::io::Error::last_os_error(),
                });
            }
            // SAFETY: a new dmabuf fd that nobody else owns.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            set_cloexec(&fd)?;
            fds.push(fd);
            layout.planes.push(PlaneLayout {
                // SAFETY: p is a plane of bo.
                offset: unsafe { sys::gbm_bo_get_offset(bo.bo, p) },
                // SAFETY: p is a plane of bo.
                stride: unsafe { sys::gbm_bo_get_stride_for_plane(bo.bo, p) },
            });
        }
        Ok((bo, layout, fds))
    }
}
