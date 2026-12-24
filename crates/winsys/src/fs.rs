// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The file-system calls std does not make: the crate's only `unsafe`
//! code for files (ADR 0041).
//!
//! - [`free_bytes`], through `GetDiskFreeSpaceExW`.
//! - [`move_noreplace`], through `MoveFileExW` without
//!   `MOVEFILE_REPLACE_EXISTING`, so nothing at the new name is ever
//!   replaced. `std::fs::rename` asks for the replace.
//! - [`identity`], the volume, the file index, the size, and the last
//!   write and change times of an open file
//!   (`GetFileInformationByHandle`, `GetFileInformationByHandleEx`).
//! - [`access`], whether an open file or folder is this user's and
//!   closed to everyone else, from its owner and its access list
//!   (`GetSecurityInfo`).
//! - [`create_private_dir`], a folder made with an access list of its
//!   own, not its parent's (`CreateDirectoryW`).
//!
//! Every call takes a path std made (`&Path`) or a handle std opened
//! (`&File`), so no handle or string is ever borrowed past its owner.
//! Buffers the system allocates are freed by one guard, `Local`, on every path.

#![allow(
    unsafe_code,
    reason = "the module ADR 0041 allows; each block says why it is sound"
)]

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::mem::{self, MaybeUninit};
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::{Component, Path, Prefix};
use std::ptr;

use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_NOT_SAME_DEVICE, GetLastError, HANDLE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
    DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, GetTokenInformation,
    INHERIT_ONLY_ACE, IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, TOKEN_INFORMATION_CLASS, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER, TokenOwner,
    TokenUser, WinBuiltinAdministratorsSid, WinCreatorOwnerRightsSid, WinCreatorOwnerSid,
    WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, FILE_BASIC_INFO, FileBasicInfo,
    GetDiskFreeSpaceExW, GetFileInformationByHandle, GetFileInformationByHandleEx, MoveFileExW,
};
use windows_sys::Win32::System::SystemServices::{
    ACCESS_ALLOWED_ACE_TYPE, ACCESS_ALLOWED_CALLBACK_ACE_TYPE,
    ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE, ACCESS_ALLOWED_COMPOUND_ACE_TYPE,
    ACCESS_ALLOWED_OBJECT_ACE_TYPE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// `path` as the NUL-terminated wide string Win32 takes. An absolute
/// drive or share path made only of plain names gets the `\\?\`
/// prefix, so it is not cut at `MAX_PATH` and not rewritten by Win32;
/// any other path (with `.`, `..`, `/`, an empty name, or a name that
/// ends in a dot or a space, which the prefix would keep as they are)
/// is passed as it is.
fn wide(path: &Path) -> io::Result<Vec<u16>> {
    const SEPARATOR: u16 = b'\\' as u16;
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    let plain = |tail: &[u16]| {
        !tail.is_empty() && tail.split(|&u| u == SEPARATOR).all(|name| {
            let dots = name.iter().all(|&u| u == u16::from(b'.'));
            !name.is_empty()
                && !dots
                && !name.contains(&u16::from(b'/'))
                && !matches!(name.last(), Some(&u) if u == u16::from(b'.') || u == u16::from(b' '))
        })
    };
    let kind = match path.components().next() {
        Some(Component::Prefix(prefix)) => Some(prefix.kind()),
        _ => None,
    };
    let mut text: Vec<u16> = Vec::with_capacity(units.len() + 8);
    match kind {
        Some(Prefix::Disk(_)) if units.get(2) == Some(&SEPARATOR) && plain(&units[3..]) => {
            text.extend(r"\\?\".encode_utf16());
            text.extend(&units);
        }
        // `\\server\share\...` becomes `\\?\UNC\server\share\...`.
        Some(Prefix::UNC(..)) if plain(&units[2..]) => {
            text.extend(r"\\?\UNC".encode_utf16());
            text.extend(&units[1..]);
        }
        _ => text.extend(&units),
    }
    if text.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a path with a NUL in it",
        ));
    }
    text.push(0);
    Ok(text)
}

/// The error of the last call that failed on this thread.
fn last_error() -> io::Error {
    io::Error::last_os_error()
}

/// Memory the system allocated with `LocalAlloc`, freed when dropped.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer came from a call documented to return
            // memory the caller frees with `LocalFree`, and is freed only
            // here, once.
            unsafe { LocalFree(self.0) };
        }
    }
}

/// Bytes free for this user on the volume of the folder `dir`, as
/// `statvfs`'s `f_bavail` gives them on Unix: quotas included.
///
/// # Errors
/// What `GetDiskFreeSpaceExW` failed with.
pub fn free_bytes(dir: &Path) -> io::Result<u64> {
    let mut name = wide(dir)?;
    // A folder, so a trailing separator; a UNC root needs one.
    if name.len() >= 2 && name[name.len() - 2] != u16::from(b'\\') {
        name.insert(name.len() - 1, u16::from(b'\\'));
    }
    let mut available = 0u64;
    // SAFETY: `name` is NUL-terminated and lives across the call; the
    // out pointer is a valid `u64`; the two other outputs are optional
    // and passed as null, as the documentation allows.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            name.as_ptr(),
            &raw mut available,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    Ok(available)
}

/// Renames the file or folder `from` to `to`, never replacing anything
/// at `to`: a file, a folder (even empty) or a link there fails it with
/// [`io::ErrorKind::AlreadyExists`]. Across volumes it fails with
/// [`io::ErrorKind::CrossesDevices`] and nothing is copied: callers
/// that may copy do it themselves. Like `rename`, it renames a link
/// itself, never its target.
///
/// # Errors
/// [`io::ErrorKind::AlreadyExists`], [`io::ErrorKind::CrossesDevices`],
/// or what `MoveFileExW` failed with.
pub fn move_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (wide(from)?, wide(to)?);
    // SAFETY: both strings are NUL-terminated and live across the call.
    // No flag: no replace, no copy, no delay until a restart.
    let ok = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) };
    if ok != 0 {
        return Ok(());
    }
    // SAFETY: no precondition; read right after the call that failed.
    match unsafe { GetLastError() } {
        ERROR_ALREADY_EXISTS | ERROR_FILE_EXISTS => Err(io::ErrorKind::AlreadyExists.into()),
        ERROR_NOT_SAME_DEVICE => Err(io::ErrorKind::CrossesDevices.into()),
        code => Err(io::Error::from_raw_os_error(code.cast_signed())),
    }
}

/// What an open file is and when it last changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Identity {
    /// The serial number of its volume.
    pub volume: u64,
    /// Its index on the volume: with [`Identity::volume`], which file it
    /// is (on NTFS; on `ReFS` the index is 128 bits and this is part of
    /// it, so it may repeat).
    pub index: u64,
    /// Its size in bytes.
    pub len: u64,
    /// The last write, in 100 ns since 1601 (a `FILETIME`).
    pub last_write: i64,
    /// The last change to its data or its metadata (`ChangeTime`), in the
    /// same unit: the closest Windows has to Unix's `ctime`.
    pub change: i64,
}

/// The [`Identity`] of the open file `file`. Any access opens it for
/// this, even none beyond its attributes.
///
/// # Errors
/// What `GetFileInformationByHandle` or `GetFileInformationByHandleEx`
/// failed with.
pub fn identity(file: &File) -> io::Result<Identity> {
    let handle: HANDLE = file.as_raw_handle();
    let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: `handle` is open for as long as `file` is borrowed; the
    // output is a buffer of the structure's size, which the call fills
    // whole on success.
    if unsafe { GetFileInformationByHandle(handle, info.as_mut_ptr()) } == 0 {
        return Err(last_error());
    }
    // SAFETY: the call succeeded, so every field is written.
    let info = unsafe { info.assume_init() };
    let mut basic = MaybeUninit::<FILE_BASIC_INFO>::uninit();
    // SAFETY: as above; the size passed is the buffer's own.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileBasicInfo,
            basic.as_mut_ptr().cast(),
            u32::try_from(mem::size_of::<FILE_BASIC_INFO>()).unwrap_or(u32::MAX),
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    // SAFETY: the call succeeded, so every field is written.
    let basic = unsafe { basic.assume_init() };
    Ok(Identity {
        volume: u64::from(info.dwVolumeSerialNumber),
        index: u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
        len: u64::from(info.nFileSizeHigh) << 32 | u64::from(info.nFileSizeLow),
        last_write: basic.LastWriteTime,
        change: basic.ChangeTime,
    })
}

/// Who a file or folder is for, from its security descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access {
    /// Its owner is this process's user, or the owner this process gives
    /// what it makes (the Administrators group, when elevated).
    pub owned_by_me: bool,
    /// Its access list grants anything to anyone else than this user,
    /// `SYSTEM`, the Administrators group and the owner (`OWNER
    /// RIGHTS`), or there is no list at all (which grants everyone
    /// everything). `CREATOR OWNER` counts as this user only in an
    /// entry that applies to what is made inside, never to the folder
    /// itself. Deny entries are ignored, and so are entries a folder
    /// passes only to what is made inside, which count as granted: a
    /// file made there later would get them.
    pub open_to_others: bool,
}

/// The [`Access`] of the open file or folder `file`, which must have
/// been opened with `READ_CONTROL`.
///
/// # Errors
/// What `GetSecurityInfo`, the token or the list's walk failed with.
pub fn access(file: &File) -> io::Result<Access> {
    let me = Me::get()?;
    let mut owner: PSID = ptr::null_mut();
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: the handle is open while `file` is borrowed; every output
    // is a valid pointer, the group and the audit list are not asked for
    // and passed as null. On success `descriptor` holds the owner and
    // the list `owner` and `dacl` point into, and is freed by `Local`.
    let code = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &raw mut owner,
            ptr::null_mut(),
            &raw mut dacl,
            ptr::null_mut(),
            &raw mut descriptor,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code.cast_signed()));
    }
    let _descriptor = Local(descriptor);
    let owned_by_me = !owner.is_null() && (me.is_user(owner) || me.is_owner(owner));
    let open_to_others = dacl.is_null() || list_open_to_others(dacl, &me)?;
    Ok(Access {
        owned_by_me,
        open_to_others,
    })
}

/// Whether the access list `dacl` grants anything to anyone but those
/// [`Access::open_to_others`] names. `dacl` must point into a live
/// security descriptor.
fn list_open_to_others(dacl: *mut ACL, me: &Me) -> io::Result<bool> {
    let mut size = MaybeUninit::<ACL_SIZE_INFORMATION>::uninit();
    // SAFETY: `dacl` is a valid list for as long as its descriptor lives
    // (the caller holds it); the output is a buffer of the size passed.
    let ok = unsafe {
        GetAclInformation(
            dacl,
            size.as_mut_ptr().cast(),
            u32::try_from(mem::size_of::<ACL_SIZE_INFORMATION>()).unwrap_or(u32::MAX),
            AclSizeInformation,
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    // SAFETY: the call succeeded, so every field is written.
    let size = unsafe { size.assume_init() };
    for index in 0..size.AceCount {
        let mut ace: *mut c_void = ptr::null_mut();
        // SAFETY: `index` is below the list's own count; the output is a
        // valid pointer, set to an entry inside the list.
        if unsafe { GetAce(dacl, index, &raw mut ace) } == 0 {
            return Err(last_error());
        }
        // SAFETY: every entry starts with its header; entries are 4-byte
        // aligned in a list, and the read does not rely on it anyway.
        let header = unsafe { ptr::read_unaligned(ace.cast::<ACE_HEADER>()) };
        match u32::from(header.AceType) {
            ACCESS_ALLOWED_ACE_TYPE | ACCESS_ALLOWED_CALLBACK_ACE_TYPE => {
                // SAFETY: both types are laid out as `ACCESS_ALLOWED_ACE`
                // (a callback entry adds its data after the SID), and the
                // system made the entry, so it is at least that long.
                let allowed = unsafe { ptr::read_unaligned(ace.cast::<ACCESS_ALLOWED_ACE>()) };
                if allowed.Mask == 0 {
                    continue;
                }
                // SAFETY: the SID starts at `SidStart`, inside the entry.
                let sid: PSID = unsafe {
                    ace.cast::<u8>()
                        .add(mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart))
                        .cast()
                };
                let inherit_only = u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0;
                if !me.trusted(sid, inherit_only) {
                    return Ok(true);
                }
            }
            // Grants whose SID sits after GUIDs or in a compound layout:
            // not read, so counted as open.
            ACCESS_ALLOWED_COMPOUND_ACE_TYPE
            | ACCESS_ALLOWED_OBJECT_ACE_TYPE
            | ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE => return Ok(true),
            // Deny, audit, alarm, label and attribute entries grant
            // nothing.
            _ => {}
        }
    }
    Ok(false)
}

/// Makes the folder `path`, private to this user: its owner is this
/// user, and its access list is its own (protected, so the parent's is
/// not inherited) and grants full control to this user, `SYSTEM` and
/// the Administrators group only, passed on to everything made inside.
/// That is Unix's `mkdir` with mode `0700`, plus what root may do.
///
/// # Errors
/// [`io::ErrorKind::AlreadyExists`] when something has the name, or what
/// the token, the descriptor or `CreateDirectoryW` failed with.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    let me = Me::get()?;
    let user = me.user_sid_string()?;
    let sddl: Vec<u16> = format!("O:{user}D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")
        .encode_utf16()
        .chain([0])
        .collect();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `sddl` is NUL-terminated and lives across the call; the
    // output is a valid pointer, and the size is optional (null). On
    // success the descriptor is freed by `Local`.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &raw mut descriptor,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    let descriptor = Local(descriptor);
    let attributes = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(mem::size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(u32::MAX),
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    let name = wide(path)?;
    // SAFETY: `name` is NUL-terminated; `attributes` and the descriptor
    // it points to live across the call.
    if unsafe { CreateDirectoryW(name.as_ptr(), &raw const attributes) } == 0 {
        return Err(last_error());
    }
    Ok(())
}

/// This process's user and default owner, read from its token.
struct Me {
    /// A `TOKEN_USER`, in a buffer aligned for it.
    user: Vec<u64>,
    /// A `TOKEN_OWNER`, likewise.
    owner: Vec<u64>,
}

impl Me {
    fn get() -> io::Result<Self> {
        let mut raw: HANDLE = ptr::null_mut();
        // SAFETY: the process pseudo-handle needs no closing; the output
        // is a valid pointer, set to a new handle on success.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut raw) } == 0 {
            return Err(last_error());
        }
        // SAFETY: the call succeeded, so `raw` is a handle we own and
        // close only through this `OwnedHandle`.
        let token = unsafe { OwnedHandle::from_raw_handle(raw) };
        Ok(Self {
            user: token_information(&token, TokenUser)?,
            owner: token_information(&token, TokenOwner)?,
        })
    }

    fn user_sid(&self) -> PSID {
        // SAFETY: `user` holds a `TOKEN_USER` the system wrote (see
        // `token_information`), aligned for it, its SID inside the
        // buffer, which lives as long as `self`.
        unsafe { (*self.user.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn owner_sid(&self) -> PSID {
        // SAFETY: as `user_sid`, for the `TOKEN_OWNER` in `owner`.
        unsafe { (*self.owner.as_ptr().cast::<TOKEN_OWNER>()).Owner }
    }

    fn is_user(&self, sid: PSID) -> bool {
        // SAFETY: both SIDs are valid for the call: ours lives in `self`,
        // the other in a descriptor the caller holds.
        unsafe { EqualSid(sid, self.user_sid()) != 0 }
    }

    fn is_owner(&self, sid: PSID) -> bool {
        // SAFETY: as `is_user`.
        unsafe { EqualSid(sid, self.owner_sid()) != 0 }
    }

    /// Whether an entry granting to `sid` keeps a file private to us.
    fn trusted(&self, sid: PSID, inherit_only: bool) -> bool {
        // SAFETY: `sid` is valid for the call (see `is_user`).
        let known = |kind| unsafe { IsWellKnownSid(sid, kind) != 0 };
        self.is_user(sid)
            || self.is_owner(sid)
            || known(WinLocalSystemSid)
            || known(WinBuiltinAdministratorsSid)
            || known(WinCreatorOwnerRightsSid)
            || (inherit_only && known(WinCreatorOwnerSid))
    }

    /// The user's SID as text (`S-1-5-21-...`).
    fn user_sid_string(&self) -> io::Result<String> {
        let mut text: *mut u16 = ptr::null_mut();
        // SAFETY: the SID is valid (see `user_sid`); the output is a
        // valid pointer, set on success to a NUL-terminated string that
        // `Local` frees.
        if unsafe { ConvertSidToStringSidW(self.user_sid(), &raw mut text) } == 0 {
            return Err(last_error());
        }
        let _text = Local(text.cast());
        let mut len = 0;
        // SAFETY: the string is NUL-terminated; every unit read is inside
        // it, up to and not past the NUL.
        while unsafe { *text.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `len` units from `text` are the string, read above.
        let units = unsafe { std::slice::from_raw_parts(text, len) };
        String::from_utf16(units)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a SID that is not text"))
    }
}

/// One class of information from the token `token`, in a buffer of
/// `u64`, aligned for every token structure.
fn token_information(token: &OwnedHandle, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<u64>> {
    let mut needed = 0u32;
    // SAFETY: a size query: no buffer (null, length 0), only the needed
    // length written to a valid pointer. It fails by design.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            ptr::null_mut(),
            0,
            &raw mut needed,
        )
    };
    if needed == 0 {
        return Err(last_error());
    }
    let mut buffer = vec![0u64; (needed as usize).div_ceil(mem::size_of::<u64>())];
    let length = u32::try_from(buffer.len() * mem::size_of::<u64>()).unwrap_or(u32::MAX);
    // SAFETY: the buffer is at least `needed` bytes, its length passed
    // as it is; the token is open while borrowed.
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            buffer.as_mut_ptr().cast(),
            length,
            &raw mut needed,
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt as _;

    use super::*;

    const READ_CONTROL: u32 = 0x0002_0000;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

    fn open_for_access(path: &Path) -> File {
        OpenOptions::new()
            .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .unwrap()
    }

    #[test]
    fn a_rename_never_replaces() {
        let temp = tempfile::tempdir().unwrap();
        let (from, taken) = (temp.path().join("from"), temp.path().join("taken"));
        fs::write(&from, b"from").unwrap();
        fs::write(&taken, b"taken").unwrap();
        let refused = move_noreplace(&from, &taken).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&taken).unwrap(), b"taken");
        // An empty folder is not replaced either.
        let (folder, empty) = (temp.path().join("folder"), temp.path().join("empty"));
        fs::create_dir(&folder).unwrap();
        fs::create_dir(&empty).unwrap();
        assert_eq!(
            move_noreplace(&folder, &empty).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let free = temp.path().join("free");
        move_noreplace(&from, &free).unwrap();
        assert_eq!(fs::read(&free).unwrap(), b"from");
        assert!(!from.exists());
    }

    #[test]
    fn identity_tells_files_apart_and_sees_a_write() {
        let temp = tempfile::tempdir().unwrap();
        let (one, other) = (temp.path().join("one"), temp.path().join("other"));
        fs::write(&one, b"one").unwrap();
        fs::write(&other, b"one").unwrap();
        let first = identity(&File::open(&one).unwrap()).unwrap();
        assert_eq!(first, identity(&File::open(&one).unwrap()).unwrap());
        assert_ne!(
            first.index,
            identity(&File::open(&other).unwrap()).unwrap().index
        );
        assert_eq!(first.len, 3);
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&one, b"two!").unwrap();
        let then = identity(&File::open(&one).unwrap()).unwrap();
        assert_eq!(
            (then.volume, then.index, then.len),
            (first.volume, first.index, 4)
        );
        assert!(then.change > first.change);
    }

    #[test]
    fn a_private_folder_is_ours_and_closed() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("private");
        create_private_dir(&dir).unwrap();
        let access = access(&open_for_access(&dir)).unwrap();
        assert!(access.owned_by_me && !access.open_to_others, "{access:?}");
        // What is made inside inherits it.
        let file = dir.join("file");
        fs::write(&file, b"x").unwrap();
        let inside = super::access(&open_for_access(&file)).unwrap();
        assert!(inside.owned_by_me && !inside.open_to_others, "{inside:?}");
        assert_eq!(
            create_private_dir(&dir).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
    }

    #[test]
    fn a_folder_everyone_may_read_is_open() {
        // `C:\Windows` grants Users read access and belongs to
        // TrustedInstaller.
        let windows = std::env::var_os("SystemRoot").unwrap();
        let access = access(&open_for_access(Path::new(&windows))).unwrap();
        assert!(!access.owned_by_me && access.open_to_others, "{access:?}");
    }

    #[test]
    fn free_space_is_read() {
        let temp = tempfile::tempdir().unwrap();
        assert!(free_bytes(temp.path()).unwrap() > 0);
        assert!(free_bytes(&temp.path().join("missing")).is_err());
    }

    #[test]
    fn long_and_plain_paths_get_the_prefix() {
        let w = |p: &str| String::from_utf16(&wide(Path::new(p)).unwrap()).unwrap();
        assert_eq!(w(r"C:\a\b"), "\\\\?\\C:\\a\\b\0");
        assert_eq!(w(r"\\host\share\a"), "\\\\?\\UNC\\host\\share\\a\0");
        assert_eq!(w(r"C:\a\..\b"), "C:\\a\\..\\b\0");
        assert_eq!(w(r"C:\a\.\b"), "C:\\a\\.\\b\0");
        assert_eq!(w(r"C:\a\b."), "C:\\a\\b.\0");
        assert_eq!(w("C:/a"), "C:/a\0");
        assert_eq!(w(r"\\?\C:\a"), "\\\\?\\C:\\a\0");
        assert_eq!(w("relative"), "relative\0");
    }
}
