// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Real dmabufs for the probe: GBM on a render node, and udmabuf over a
//! memfd (a dmabuf whose size is exactly what we ask for, which GBM
//! never gives). Plus the fd facts Teno would gather with fstat,
//! fstatfs and lseek.

use std::ffi::{c_int, c_void};
use std::fs::File;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

use s5d_dmabuf_validate::validate::FdFacts;

#[allow(non_camel_case_types)]
type gbm_device = c_void;
#[allow(non_camel_case_types)]
type gbm_bo = c_void;

pub const GBM_BO_USE_RENDERING: u32 = 1 << 2;
pub const GBM_BO_USE_LINEAR: u32 = 1 << 4;

#[link(name = "gbm")]
unsafe extern "C" {
    fn gbm_create_device(fd: c_int) -> *mut gbm_device;
    fn gbm_device_destroy(dev: *mut gbm_device);
    fn gbm_bo_create(dev: *mut gbm_device, w: u32, h: u32, format: u32, flags: u32) -> *mut gbm_bo;
    fn gbm_bo_create_with_modifiers2(
        dev: *mut gbm_device,
        w: u32,
        h: u32,
        format: u32,
        modifiers: *const u64,
        count: u32,
        flags: u32,
    ) -> *mut gbm_bo;
    fn gbm_bo_get_fd(bo: *mut gbm_bo) -> c_int;
    fn gbm_bo_get_stride_for_plane(bo: *mut gbm_bo, plane: c_int) -> u32;
    fn gbm_bo_get_offset(bo: *mut gbm_bo, plane: c_int) -> u32;
    fn gbm_bo_get_modifier(bo: *mut gbm_bo) -> u64;
    fn gbm_bo_get_plane_count(bo: *mut gbm_bo) -> c_int;
    fn gbm_bo_destroy(bo: *mut gbm_bo);
}

/// One exported buffer, as the allocator described it.
pub struct Buf {
    pub name: String,
    pub fd: OwnedFd,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: u32,
    pub stride: u32,
    pub offset: u32,
}

pub struct Gbm {
    _node: File,
    dev: *mut gbm_device,
}

impl Gbm {
    pub fn open(path: &str) -> Result<Gbm, String> {
        let node = File::options()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| format!("{path}: {e}"))?;
        // SAFETY: the fd stays open for the device's lifetime (`_node`).
        let dev = unsafe { gbm_create_device(node.as_raw_fd()) };
        if dev.is_null() {
            return Err(format!("{path}: gbm_create_device failed"));
        }
        Ok(Gbm { _node: node, dev })
    }

    /// `modifiers` empty: plain `gbm_bo_create` with `flags`.
    pub fn alloc(
        &self,
        name: &str,
        w: u32,
        h: u32,
        fourcc: u32,
        modifiers: &[u64],
        flags: u32,
    ) -> Result<Buf, String> {
        // SAFETY: `dev` is a live device; the modifier slice outlives the
        // call; every bo is destroyed below after its fd was exported.
        unsafe {
            let bo = if modifiers.is_empty() {
                gbm_bo_create(self.dev, w, h, fourcc, flags)
            } else {
                gbm_bo_create_with_modifiers2(
                    self.dev,
                    w,
                    h,
                    fourcc,
                    modifiers.as_ptr(),
                    modifiers.len() as u32,
                    flags,
                )
            };
            if bo.is_null() {
                return Err(format!(
                    "{name}: gbm_bo_create failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let fd = gbm_bo_get_fd(bo);
            let buf = if fd < 0 {
                Err(format!("{name}: gbm_bo_get_fd failed"))
            } else {
                Ok(Buf {
                    name: name.to_string(),
                    fd: OwnedFd::from_raw_fd(fd),
                    width: w,
                    height: h,
                    fourcc,
                    modifier: gbm_bo_get_modifier(bo),
                    planes: gbm_bo_get_plane_count(bo) as u32,
                    stride: gbm_bo_get_stride_for_plane(bo, 0),
                    offset: gbm_bo_get_offset(bo, 0),
                })
            };
            // The exported fd keeps the memory alive.
            gbm_bo_destroy(bo);
            buf
        }
    }
}

impl Drop for Gbm {
    fn drop(&mut self) {
        // SAFETY: created in `open`, destroyed once.
        unsafe { gbm_device_destroy(self.dev) }
    }
}

#[repr(C)]
struct UdmabufCreate {
    memfd: u32,
    flags: u32,
    offset: u64,
    size: u64,
}

// _IOW('u', 0x42, struct udmabuf_create)
const UDMABUF_CREATE: libc::c_ulong =
    (1 << 30) | ((24 as libc::c_ulong) << 16) | ((b'u' as libc::c_ulong) << 8) | 0x42;
const UDMABUF_FLAGS_CLOEXEC: u32 = 1;

/// A sealed memfd of exactly `size` bytes (page multiple), also returned
/// on its own as the "not a dmabuf" case.
pub fn memfd(size: u64) -> Result<OwnedFd, String> {
    use rustix::fs::{MemfdFlags, SealFlags};
    let fd = rustix::fs::memfd_create("s5d", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)
        .map_err(|e| format!("memfd_create: {e}"))?;
    rustix::fs::ftruncate(&fd, size).map_err(|e| format!("ftruncate: {e}"))?;
    rustix::fs::fcntl_add_seals(&fd, SealFlags::SHRINK).map_err(|e| format!("seal: {e}"))?;
    Ok(fd)
}

/// A dmabuf of exactly `size` bytes over a fresh memfd.
pub fn udmabuf(size: u64) -> Result<OwnedFd, String> {
    let mem = memfd(size)?;
    let dev = File::options()
        .read(true)
        .write(true)
        .open("/dev/udmabuf")
        .map_err(|e| format!("/dev/udmabuf: {e}"))?;
    let arg = UdmabufCreate {
        memfd: mem.as_raw_fd() as u32,
        flags: UDMABUF_FLAGS_CLOEXEC,
        offset: 0,
        size,
    };
    // SAFETY: the ioctl reads one `udmabuf_create` and returns a new fd.
    let fd = unsafe { libc::ioctl(dev.as_raw_fd(), UDMABUF_CREATE, &arg) };
    if fd < 0 {
        return Err(format!(
            "UDMABUF_CREATE: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: a fresh fd we own.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// What Teno would learn about a received fd without trusting the
/// sender: fstat's file type, fstatfs's filesystem magic, and the size
/// from `lseek(SEEK_END)` (seek position restored to 0).
pub fn facts(fd: BorrowedFd<'_>) -> FdFacts {
    let st = rustix::fs::fstat(fd).ok();
    let sfs = rustix::fs::fstatfs(fd).ok();
    let seek_end = rustix::fs::seek(fd, rustix::fs::SeekFrom::End(0)).ok();
    let _ = rustix::fs::seek(fd, rustix::fs::SeekFrom::Start(0));
    FdFacts {
        file_type: st.map(|s| s.st_mode & libc::S_IFMT).unwrap_or(0),
        fs_magic: sfs.map(|s| s.f_type as u64).unwrap_or(0),
        seek_end,
    }
}

pub fn fdinfo(fd: BorrowedFd<'_>) -> String {
    let link = std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", fd.as_raw_fd()))
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with("size:") || l.starts_with("exp_name:"))
        .collect::<Vec<_>>()
        .join(" ");
    format!("{link} {info}")
}
