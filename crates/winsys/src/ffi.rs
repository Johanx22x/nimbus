// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The crate's only `unsafe` code (ADR 0039): Win32 calls behind safe
//! types.
//!
//! # Safety model
//!
//! - **Handles** come back from Win32 as raw values and are wrapped in
//!   std's [`OwnedHandle`] at once, after the failure value of that call
//!   (`NULL` or `INVALID_HANDLE_VALUE`) is checked, so each is closed once.
//! - **Memory Win32 allocates** (string SIDs, security descriptors) is
//!   freed by a guard ([`Local`]) on every path, after the last read.
//! - **Structures Win32 fills** are read only after the call reports
//!   success, through the sizes it reported, and buffers are `u64`
//!   vectors so that the structures in them are aligned.
//! - **Overlapped I/O** ([`Pipe`]): the `OVERLAPPED` and the buffer of an
//!   operation live on the stack of the call that started it, and every
//!   path out of that call, after the operation started, goes through
//!   `GetOverlappedResult` with `bWait` set. So the operation is complete,
//!   and the kernel no longer writes to either, before they go. Nothing
//!   between the start and that wait can panic.

#![allow(
    unsafe_code,
    reason = "the module ADR 0039 allows; each block says why it is sound"
)]

use std::ffi::{OsStr, c_void};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::process::Child;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_OPERATION_ABORTED,
    ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, ERROR_SUCCESS, GENERIC_READ, GENERIC_WRITE,
    GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetTokenInformation,
    INHERIT_ONLY_ACE, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
    TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, INFINITE, OpenProcessToken, SetEvent,
    WaitForMultipleObjects,
};
use windows_sys::core::BOOL;

use crate::acl::{Ace, AceKind, OBJECT_ENTRY, Security};

/// The pipe's buffer size each way, a hint to the system.
const PIPE_BUFFER: u32 = 64 * 1024;

/// `path` as a NUL-terminated UTF-16 string; one with a NUL inside is
/// refused, as Win32 would read only up to it.
fn wide(s: &OsStr) -> io::Result<Vec<u16>> {
    let mut out: Vec<u16> = s.encode_wide().collect();
    if out.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a name holds a NUL character",
        ));
    }
    out.push(0);
    Ok(out)
}

/// The size of `T`, a Win32 structure of a few hundred bytes at most,
/// as Win32 takes it.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the structures passed are far below 4 GiB"
)]
const fn size_u32<T>() -> u32 {
    size_of::<T>() as u32
}

fn check(ok: BOOL) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Takes ownership of a handle a Win32 call returned, `NULL` and
/// `INVALID_HANDLE_VALUE` being failures.
fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a handle the caller just received from a successful Win32
    // call, owned by no one else, so it is closed exactly once.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// Memory from `LocalAlloc`, freed on drop.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: memory Win32 allocated with `LocalAlloc` for us, freed
            // once, after its last use.
            unsafe { LocalFree(self.0) };
        }
    }
}

/// `sid` as a string (`S-1-5-...`).
///
/// # Safety
///
/// `sid` points at a valid SID for the length of the call.
unsafe fn sid_string(sid: PSID) -> io::Result<String> {
    let mut out: *mut u16 = null_mut();
    // SAFETY: `sid` is valid (the caller's promise); `out` receives a
    // string Win32 allocates.
    check(unsafe { ConvertSidToStringSidW(sid, &raw mut out) })?;
    let _free = Local(out.cast());
    // SAFETY: on success `out` is a NUL-terminated UTF-16 string, read up
    // to its NUL and before `_free` frees it.
    let text = unsafe {
        let mut len = 0;
        while *out.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(out, len))
    };
    Ok(text)
}

/// The SID of the user this process runs as, as a string.
///
/// # Errors
///
/// When the process token cannot be read.
pub fn current_user_sid() -> io::Result<String> {
    let mut token: HANDLE = null_mut();
    // SAFETY: the pseudo-handle of this process; `token` receives a new
    // handle, owned below.
    check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) })?;
    let token = owned(token)?;
    let mut len = 0u32;
    // SAFETY: a size query: no buffer, `len` receives the size needed. It
    // fails by design, and only `len` is read.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            null_mut(),
            0,
            &raw mut len,
        );
    }
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buffer` holds at least `len` bytes, aligned for TOKEN_USER.
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            len,
            &raw mut len,
        )
    })?;
    // SAFETY: the call succeeded, so `buffer` starts with a TOKEN_USER whose
    // SID points inside `buffer`, which outlives this use.
    unsafe {
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        sid_string(user.User.Sid)
    }
}

/// The owner and access list of the file or folder at `path`, as stored
/// (not resolved through links: give a canonical path).
///
/// # Errors
///
/// When the security information cannot be read.
pub fn file_security(path: &Path) -> io::Result<Security> {
    let name = wide(path.as_os_str())?;
    let mut owner: PSID = null_mut();
    let mut dacl: *mut ACL = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `name` is NUL-terminated; the out pointers receive pointers
    // into one descriptor Win32 allocates, freed by `_free` below.
    let status = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &raw mut owner,
            null_mut(),
            &raw mut dacl,
            null_mut(),
            &raw mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status.cast_signed()));
    }
    let _free = Local(descriptor);
    if owner.is_null() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "no owner"));
    }
    // SAFETY: `owner` points into the descriptor, alive until `_free`.
    let owner = unsafe { sid_string(owner) }?;
    let dacl = if dacl.is_null() {
        None
    } else {
        // SAFETY: a valid ACL inside the descriptor, alive until `_free`.
        Some(unsafe { aces(dacl) }?)
    };
    Ok(Security { owner, dacl })
}

/// The entries of `acl`.
///
/// # Safety
///
/// `acl` points at a valid ACL for the length of the call.
unsafe fn aces(acl: *const ACL) -> io::Result<Vec<Ace>> {
    // SAFETY: a valid ACL (the caller's promise).
    let count = unsafe { (*acl).AceCount };
    let mut out = Vec::with_capacity(usize::from(count));
    for index in 0..count {
        let mut ace: *mut c_void = null_mut();
        // SAFETY: `index` is below the ACL's count; `ace` receives a
        // pointer into the ACL.
        check(unsafe { GetAce(acl, u32::from(index), &raw mut ace) })?;
        // SAFETY: every entry starts with an ACE_HEADER.
        let header = unsafe { &*ace.cast::<ACE_HEADER>() };
        let kind = AceKind::from_type(header.AceType);
        let inherit_only = u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0;
        let (mask, sid) = match header.AceType {
            // The allowed and denied entries, and their callback forms,
            // share ACCESS_ALLOWED_ACE's layout up to the SID.
            0 | 1 | 9 | 10 => {
                // SAFETY: these types have that layout; the SID starts at
                // `SidStart` and lies inside the entry.
                unsafe {
                    let entry = &*ace.cast::<ACCESS_ALLOWED_ACE>();
                    let sid = (&raw const entry.SidStart).cast_mut().cast::<c_void>();
                    (entry.Mask, sid_string(sid)?)
                }
            }
            // Object entries: the mask is in the same place, the SID after
            // optional GUIDs; it is not read (the rules fail such an
            // entry when its mask matters).
            5 | 6 | 11 | 12 => {
                // SAFETY: object entries also have the mask right after
                // the header.
                let mask = unsafe { (*ace.cast::<ACCESS_ALLOWED_ACE>()).Mask };
                (mask, OBJECT_ENTRY.to_owned())
            }
            _ => (0, String::new()),
        };
        out.push(Ace {
            kind,
            inherit_only,
            mask,
            sid,
        });
    }
    Ok(out)
}

/// A job object that kills every process in it when it closes: mpv
/// cannot outlive Nimbus, even when Nimbus crashes.
///
/// Its limits: kill on close; at most one active process, so the process
/// in it cannot start another; and no error dialog on a crash
/// (`DIE_ON_UNHANDLED_EXCEPTION`), so a crashed process ends at once.
#[derive(Debug)]
pub struct Job(OwnedHandle);

impl Job {
    /// A new, unnamed job with the limits above.
    ///
    /// # Errors
    ///
    /// When the job cannot be made or limited.
    pub fn new() -> io::Result<Self> {
        // SAFETY: no attributes and no name: an anonymous job, owned below.
        let job = owned(unsafe { CreateJobObjectW(null(), null()) })?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        info.BasicLimitInformation.ActiveProcessLimit = 1;
        let size = size_u32::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>();
        // SAFETY: `info` is the structure this class takes, of `size` bytes.
        check(unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size,
            )
        })?;
        Ok(Self(job))
    }

    /// Puts `child` in the job. Call it right after the start, before
    /// the process is given anything to do.
    ///
    /// # Errors
    ///
    /// When the process cannot be assigned (it already ended, or is in a
    /// job that forbids it).
    pub fn assign(&self, child: &Child) -> io::Result<()> {
        // SAFETY: both handles are valid for the call: ours, and the
        // child's, which `Child` holds until it is dropped.
        check(unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) })
    }

    /// Ends every process in the job with `code`.
    ///
    /// # Errors
    ///
    /// When the job cannot be terminated.
    pub fn terminate(&self, code: u32) -> io::Result<()> {
        // SAFETY: our job handle, valid while `self` is.
        check(unsafe { TerminateJobObject(self.0.as_raw_handle(), code) })
    }

    /// How many processes in the job are running.
    ///
    /// # Errors
    ///
    /// When the job cannot be queried.
    pub fn active_processes(&self) -> io::Result<u32> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        let size = size_u32::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>();
        // SAFETY: `info` is the structure this class fills, of `size` bytes.
        check(unsafe {
            QueryInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size,
                null_mut(),
            )
        })?;
        Ok(info.ActiveProcesses)
    }
}

/// A manual-reset event, not signalled.
fn event() -> io::Result<OwnedHandle> {
    // SAFETY: no attributes, no name: an anonymous event, owned below.
    owned(unsafe { CreateEventW(null(), 1, 0, null()) })
}

/// What both ends of [`Pipe::pair`]'s own side share.
#[derive(Debug)]
struct Shared {
    /// The server end, opened for overlapped I/O.
    handle: OwnedHandle,
    /// Set by [`Pipe::close`]: ends every operation.
    closed: OwnedHandle,
    write_timeout: Mutex<Option<Duration>>,
}

/// Our end of a private duplex pipe (see [`Pipe::pair`]).
///
/// Every clone is a reader and a writer on the same pipe, each with an
/// event of its own, so a read pending on one thread never holds up a
/// write on another: the handle is overlapped, unlike a synchronous one,
/// where a pending `ReadFile` blocks every other call on it. The handle
/// closes when the last clone is dropped.
#[derive(Debug)]
pub struct Pipe {
    shared: Arc<Shared>,
    event: OwnedHandle,
}

/// What a [`Pipe`] operation does.
enum Op<'a> {
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}

/// Why an operation was cancelled.
#[derive(Clone, Copy)]
enum Cancel {
    Closed,
    TimedOut,
    /// The wait itself failed: the operation's own error is reported.
    WaitFailed,
}

impl Pipe {
    /// A pipe whose other end is for a child process: our end, and theirs
    /// to give the child (as its standard input, say).
    ///
    /// The pipe is `\\.\pipe\<name>`. Only one instance may exist and it
    /// must be new (`FILE_FLAG_FIRST_PIPE_INSTANCE`), so no one can have
    /// made it first; only this user may open it (its access list allows
    /// this user's SID alone), and never from another machine
    /// (`PIPE_REJECT_REMOTE_CLIENTS`). We connect the other end ourselves
    /// at once, which takes the only instance, and check that the client
    /// is this process. Both ends are overlapped and not inheritable.
    ///
    /// `name` must be 1 to 100 ASCII letters, digits and `-`: give it a
    /// random part, so it cannot be guessed and squatted before.
    ///
    /// # Errors
    ///
    /// An invalid name, a pipe that exists already, or any failed call.
    pub fn pair(name: &str) -> io::Result<(Self, OwnedHandle)> {
        if name.is_empty()
            || name.len() > 100
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the pipe name is not ASCII letters, digits and dashes",
            ));
        }
        let path = wide(OsStr::new(&format!(r"\\.\pipe\{name}")))?;
        // Protected (no inherited entries), and full access to this user
        // alone.
        let sddl = wide(OsStr::new(&format!("D:P(A;;GA;;;{})", current_user_sid()?)))?;
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `sddl` is NUL-terminated; `descriptor` receives memory
        // Win32 allocates, freed by `_free`.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &raw mut descriptor,
                null_mut(),
            )
        })?;
        let _free = Local(descriptor);
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_u32::<SECURITY_ATTRIBUTES>(),
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        // SAFETY: `path` is NUL-terminated and `attributes` points at a
        // valid descriptor, both alive for the call; the handle is owned
        // below.
        let server = owned(unsafe {
            CreateNamedPipeW(
                path.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_BUFFER,
                PIPE_BUFFER,
                0,
                &raw const attributes,
            )
        })?;
        // SAFETY: `path` is NUL-terminated; no attributes (not inheritable),
        // no template. Anonymous impersonation level: the server end, ours,
        // learns nothing of our token anyway.
        let client = owned(unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
                null_mut(),
            )
        })?;
        connected(&server)?;
        let mut pid = 0u32;
        // SAFETY: our server handle; `pid` receives the client's id.
        check(unsafe { GetNamedPipeClientProcessId(server.as_raw_handle(), &raw mut pid) })?;
        // SAFETY: no arguments.
        if pid != unsafe { GetCurrentProcessId() } {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "another process connected to the pipe",
            ));
        }
        let shared = Arc::new(Shared {
            handle: server,
            closed: event()?,
            write_timeout: Mutex::new(None),
        });
        Ok((
            Self {
                shared,
                event: event()?,
            },
            client,
        ))
    }

    /// A `Pipe` on `handle`, such as the other end of a [`Pipe::pair`],
    /// for tests that play the child's part. Any handle is sound to use
    /// here (one that is not a pipe or a file fails its operations); one
    /// not opened for overlapped I/O has its operations complete before
    /// they return, so a read on it blocks writes on it.
    ///
    /// # Errors
    ///
    /// When its events cannot be made.
    pub fn from_handle(handle: OwnedHandle) -> io::Result<Self> {
        Ok(Self {
            shared: Arc::new(Shared {
                handle,
                closed: event()?,
                write_timeout: Mutex::new(None),
            }),
            event: event()?,
        })
    }

    /// Another handle on the same end, for another thread.
    ///
    /// # Errors
    ///
    /// When its event cannot be made.
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            shared: Arc::clone(&self.shared),
            event: event()?,
        })
    }

    /// How long a write may wait for the other end to read, on every
    /// clone; `None` (the default) waits for as long as it takes.
    pub fn set_write_timeout(&self, timeout: Option<Duration>) {
        *self
            .shared
            .write_timeout
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = timeout;
    }

    /// Ends every operation on every clone, now and later: reads see the
    /// end of the stream, writes fail. The pipe itself closes when the
    /// last clone is dropped.
    pub fn close(&self) {
        // SAFETY: our event handle, valid while `self` is.
        unsafe { SetEvent(self.shared.closed.as_raw_handle()) };
    }

    /// One operation, waited for until it completes, `timeout` passes or
    /// the pipe is closed.
    fn run(&mut self, op: Op<'_>, timeout: Option<Duration>) -> io::Result<u32> {
        let handle = self.shared.handle.as_raw_handle();
        let closed = self.shared.closed.as_raw_handle();
        let mut overlapped = OVERLAPPED {
            hEvent: self.event.as_raw_handle(),
            ..OVERLAPPED::default()
        };
        // SAFETY: both handles are ours and valid. The operation may still
        // be running when the call returns; `overlapped` and the buffer
        // stay borrowed until `GetOverlappedResult` below has waited for it
        // (the module's safety model), and every path after this point
        // reaches that wait.
        let started = unsafe {
            if wait(closed, 0) == WAIT_OBJECT_0 {
                return Err(closed_error());
            }
            match op {
                Op::Read(buf) => ReadFile(
                    handle,
                    buf.as_mut_ptr(),
                    u32::try_from(buf.len()).unwrap_or(u32::MAX),
                    null_mut(),
                    &raw mut overlapped,
                ),
                Op::Write(buf) => WriteFile(
                    handle,
                    buf.as_ptr(),
                    u32::try_from(buf.len()).unwrap_or(u32::MAX),
                    null_mut(),
                    &raw mut overlapped,
                ),
            }
        };
        if started == 0 {
            // SAFETY: no arguments; the error of the call just made.
            let error = unsafe { GetLastError() };
            if error != ERROR_IO_PENDING {
                // Nothing was started, so nothing is pending.
                return Err(io::Error::from_raw_os_error(error.cast_signed()));
            }
        }
        let millis = timeout.map_or(INFINITE, |t| {
            u32::try_from(t.as_millis()).map_or(INFINITE - 1, |ms| ms.min(INFINITE - 1))
        });
        let events = [overlapped.hEvent, closed];
        // SAFETY: two valid handles, read for the call.
        let woke = unsafe { WaitForMultipleObjects(2, events.as_ptr(), 0, millis) };
        let cancel = match woke {
            WAIT_OBJECT_0 => None,
            w if w == WAIT_OBJECT_0 + 1 => Some(Cancel::Closed),
            WAIT_TIMEOUT => Some(Cancel::TimedOut),
            _ => Some(Cancel::WaitFailed),
        };
        if cancel.is_some() {
            // SAFETY: cancels this operation only, by its OVERLAPPED; it
            // fails harmlessly if the operation already completed.
            unsafe { CancelIoEx(handle, &raw const overlapped) };
        }
        let mut done = 0u32;
        // SAFETY: waits until the operation has completed (bWait), after
        // which the kernel no longer touches `overlapped` or the buffer.
        let ok = unsafe { GetOverlappedResult(handle, &raw const overlapped, &raw mut done, 1) };
        if ok != 0 {
            return Ok(done);
        }
        let error = io::Error::last_os_error();
        let aborted = error.raw_os_error() == Some(ERROR_OPERATION_ABORTED.cast_signed());
        Err(match cancel {
            Some(Cancel::Closed) if aborted => closed_error(),
            Some(Cancel::TimedOut) if aborted => {
                io::Error::new(io::ErrorKind::TimedOut, "the pipe write timed out")
            }
            _ => error,
        })
    }
}

/// Waits up to `millis` for `handle`.
///
/// # Safety
///
/// `handle` is valid for the call.
unsafe fn wait(handle: HANDLE, millis: u32) -> u32 {
    // SAFETY: a valid handle (the caller's promise).
    unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(handle, millis) }
}

fn closed_error() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the pipe was closed")
}

/// The other end went away: the end of the stream for a read.
fn is_end(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::BrokenPipe
        || [ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED, ERROR_NO_DATA]
            .iter()
            .any(|&code| error.raw_os_error() == Some(code.cast_signed()))
}

/// Completes the server's side of the connection our own client end
/// already made. It never waits: a connection that is not already there
/// is an error.
fn connected(server: &OwnedHandle) -> io::Result<()> {
    let event = event()?;
    let mut overlapped = OVERLAPPED {
        hEvent: event.as_raw_handle(),
        ..OVERLAPPED::default()
    };
    let handle = server.as_raw_handle();
    // SAFETY: our server handle and event; `overlapped` stays alive until
    // the operation, if one started, is cancelled and waited for below.
    let ok = unsafe { ConnectNamedPipe(handle, &raw mut overlapped) };
    if ok != 0 {
        return Ok(());
    }
    // SAFETY: no arguments; the error of the call just made.
    match unsafe { GetLastError() } {
        ERROR_PIPE_CONNECTED => Ok(()),
        ERROR_IO_PENDING => {
            let mut done = 0u32;
            // SAFETY: cancels the pending connect, then waits for it to
            // complete, after which `overlapped` is no longer used.
            unsafe {
                CancelIoEx(handle, &raw const overlapped);
                GetOverlappedResult(handle, &raw const overlapped, &raw mut done, 1);
            }
            Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "the pipe's own client did not connect",
            ))
        }
        error => Err(io::Error::from_raw_os_error(error.cast_signed())),
    }
}

impl Read for Pipe {
    /// Reads what the other end wrote; `Ok(0)` once it is gone or the
    /// pipe is closed.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        match self.run(Op::Read(buf), None) {
            Ok(n) => Ok(n as usize),
            Err(e) if is_end(&e) => Ok(0),
            Err(e) => Err(e),
        }
    }
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let timeout = *self
            .shared
            .write_timeout
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.run(Op::Write(buf), timeout).map(|n| n as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
