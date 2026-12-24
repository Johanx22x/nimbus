// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The kernel side: fence import, poll, and a udmabuf for the self-test.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

/// _IOW('b', 3, struct dma_buf_import_sync_file { u32 flags; s32 fd; })
const DMA_BUF_IOCTL_IMPORT_SYNC_FILE: libc::c_ulong =
    (1 << 30) | (8 << 16) | ((b'b' as libc::c_ulong) << 8) | 3;
const DMA_BUF_SYNC_WRITE: u32 = 2;

#[repr(C)]
struct ImportSyncFile {
    flags: u32,
    fd: i32,
}

/// Puts `fence` on `dmabuf` as a write fence.
pub fn import_write_fence(dmabuf: BorrowedFd<'_>, fence: BorrowedFd<'_>) -> io::Result<()> {
    let arg = ImportSyncFile {
        flags: DMA_BUF_SYNC_WRITE,
        fd: fence.as_raw_fd(),
    };
    // SAFETY: valid fds and a pointer to a live struct of the layout the
    // ioctl number encodes.
    let r = unsafe { libc::ioctl(dmabuf.as_raw_fd(), DMA_BUF_IOCTL_IMPORT_SYNC_FILE, &arg) };
    if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Whether `fd` polls readable within `timeout_ms`. For a dmabuf, POLLIN
/// means no write fence is pending.
pub fn readable(fd: BorrowedFd<'_>, timeout_ms: i32) -> io::Result<bool> {
    let mut pfd = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: one live pollfd.
        let r = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if r >= 0 {
            return Ok(r == 1 && pfd.revents & libc::POLLIN != 0);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// Checks that fd 0 is a dmabuf, by the name of the file it points to.
pub fn is_dmabuf(fd: BorrowedFd<'_>) -> bool {
    std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))
        .map(|p| p.to_string_lossy().starts_with("/dmabuf:"))
        .unwrap_or(false)
}

/// struct udmabuf_create { u32 memfd; u32 flags; u64 offset; u64 size; }
#[repr(C)]
struct UdmabufCreate {
    memfd: u32,
    flags: u32,
    offset: u64,
    size: u64,
}
/// _IOW('u', 0x42, struct udmabuf_create)
const UDMABUF_CREATE: libc::c_ulong =
    (1 << 30) | (24 << 16) | ((b'u' as libc::c_ulong) << 8) | 0x42;
const UDMABUF_FLAGS_CLOEXEC: u32 = 1;

/// A dmabuf over `size` bytes of a sealed memfd, from /dev/udmabuf.
pub fn udmabuf(size: u64) -> io::Result<OwnedFd> {
    let last = io::Error::last_os_error;
    // SAFETY: plain syscalls on fds we own; every fd is wrapped at once.
    unsafe {
        let memfd = libc::memfd_create(
            c"hostile-fence".as_ptr(),
            libc::MFD_ALLOW_SEALING | libc::MFD_CLOEXEC,
        );
        if memfd < 0 {
            return Err(last());
        }
        let memfd = OwnedFd::from_raw_fd(memfd);
        if libc::ftruncate(memfd.as_raw_fd(), size as libc::off_t) != 0 {
            return Err(last());
        }
        if libc::fcntl(memfd.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_SHRINK) != 0 {
            return Err(last());
        }
        let dev = libc::open(c"/dev/udmabuf".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC);
        if dev < 0 {
            return Err(last());
        }
        let dev = OwnedFd::from_raw_fd(dev);
        let arg = UdmabufCreate {
            memfd: memfd.as_raw_fd() as u32,
            flags: UDMABUF_FLAGS_CLOEXEC,
            offset: 0,
            size,
        };
        let fd = libc::ioctl(dev.as_raw_fd(), UDMABUF_CREATE, &arg);
        if fd < 0 {
            return Err(last());
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}
