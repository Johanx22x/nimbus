// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Who may change a file or a folder, from its owner and its access
//! list (DACL), as plain data: the rules are portable and tested on
//! every platform; only reading them from disk is Windows code
//! (`ffi::file_security`).
//!
//! It is the Windows counterpart of the Unix "owned by root or me, not
//! writable by group or others" check on the mpv binary. Trusted are this
//! user, `SYSTEM`, the Administrators group and `TrustedInstaller`, the
//! principals that own and service a stock Windows install; anyone else
//! allowed one of the rights in the mask is not.

/// `SYSTEM`.
pub const SYSTEM: &str = "S-1-5-18";
/// The built-in Administrators group.
pub const ADMINISTRATORS: &str = "S-1-5-32-544";
/// The `TrustedInstaller` service, which owns the system's own files.
pub const TRUSTED_INSTALLER: &str =
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
/// `CREATOR OWNER` and `CREATOR GROUP`: placeholders replaced by the
/// creator when the entry is inherited; on the object itself they match
/// no one.
const CREATORS: [&str; 2] = ["S-1-3-0", "S-1-3-1"];
/// The SID given to an object entry, which never matches a trusted one.
pub const OBJECT_ENTRY: &str = "(object entry)";
/// `OWNER RIGHTS`: whoever owns the object, which is checked on its own.
const OWNER_RIGHTS: &str = "S-1-3-4";

/// Access-mask bits.
pub mod rights {
    /// Write a file's data, or add a file to a folder.
    pub const WRITE_DATA: u32 = 0x0002;
    /// Append to a file, or add a subfolder to a folder.
    pub const APPEND_DATA: u32 = 0x0004;
    /// Delete what a folder holds, whatever its own access list says.
    pub const DELETE_CHILD: u32 = 0x0040;
    /// Delete or rename the object.
    pub const DELETE: u32 = 0x0001_0000;
    /// Change the access list.
    pub const WRITE_DAC: u32 = 0x0004_0000;
    /// Take ownership.
    pub const WRITE_OWNER: u32 = 0x0008_0000;
    /// Everything.
    pub const GENERIC_ALL: u32 = 0x1000_0000;
    /// Write, mapped to the object's write rights.
    pub const GENERIC_WRITE: u32 = 0x4000_0000;

    /// What lets someone replace or change the binary.
    pub const FILE_CHANGE: u32 =
        WRITE_DATA | APPEND_DATA | DELETE | WRITE_DAC | WRITE_OWNER | GENERIC_ALL | GENERIC_WRITE;
    /// What lets someone put a file in the binary's folder (a DLL that
    /// the binary would load first), or swap the binary out of it.
    pub const FOLDER_CHANGE: u32 = WRITE_DATA
        | APPEND_DATA
        | DELETE_CHILD
        | DELETE
        | WRITE_DAC
        | WRITE_OWNER
        | GENERIC_ALL
        | GENERIC_WRITE;
    /// What lets someone move a folder above the binary away and put
    /// another in its place: delete or rename it, delete it from its
    /// parent, or change who may. Adding a folder beside it is not
    /// enough, so the drive root (where every signed-in user may add a
    /// folder) passes.
    pub const ANCESTOR_CHANGE: u32 = DELETE_CHILD | DELETE | WRITE_DAC | WRITE_OWNER | GENERIC_ALL;
    /// Anything at all, for folders no one else may even read.
    pub const ANY: u32 = u32::MAX;
}

/// The kind of an access-list entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AceKind {
    /// It allows. Callback entries, which allow on a condition, and
    /// object entries count as allowing, so an entry that cannot be
    /// read in full fails the check rather than passing it.
    Allow,
    /// It denies. Ignored: a denial can only narrow what an allow gave,
    /// and the check is about whether anyone untrusted is allowed.
    Deny,
    /// Anything else (audit entries, the integrity label).
    Other,
}

impl AceKind {
    /// The kind of an entry of `ace_type`, the header's type byte.
    #[must_use]
    pub fn from_type(ace_type: u8) -> Self {
        match ace_type {
            // ACCESS_ALLOWED_ACE_TYPE, ACCESS_ALLOWED_OBJECT_ACE_TYPE,
            // ACCESS_ALLOWED_CALLBACK_ACE_TYPE and its object variant.
            0 | 5 | 9 | 11 => Self::Allow,
            // ACCESS_DENIED_ACE_TYPE, ACCESS_DENIED_CALLBACK_ACE_TYPE.
            1 | 10 => Self::Deny,
            _ => Self::Other,
        }
    }
}

/// One access-list entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ace {
    /// Allow, deny or other.
    pub kind: AceKind,
    /// The entry only passes on to what is created inside, and does not
    /// apply to the object itself.
    pub inherit_only: bool,
    /// The rights it names.
    pub mask: u32,
    /// Whom it names, as a string SID (`S-1-5-...`); [`OBJECT_ENTRY`]
    /// for an object entry, whose SID is not read.
    pub sid: String,
}

/// A file's or folder's owner and access list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Security {
    /// The owner, as a string SID.
    pub owner: String,
    /// The entries; `None` for a null access list, which allows
    /// everyone everything.
    pub dacl: Option<Vec<Ace>>,
}

/// Who, untrusted, could change the object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Untrusted {
    /// The owner is someone else: an owner may always change the access
    /// list.
    Owner(String),
    /// An entry allows this SID one of the rights asked about.
    Writer(String),
    /// The object has no access list: everyone may do everything.
    NullDacl,
}

impl Security {
    /// The first reason someone other than `me` (a string SID) and the
    /// trusted principals could do one of the things in `mask`, if
    /// there is one.
    #[must_use]
    pub fn untrusted(&self, me: &str, mask: u32) -> Option<Untrusted> {
        if !trusted(&self.owner, me) {
            return Some(Untrusted::Owner(self.owner.clone()));
        }
        let Some(dacl) = &self.dacl else {
            return Some(Untrusted::NullDacl);
        };
        dacl.iter()
            .filter(|ace| ace.kind == AceKind::Allow && !ace.inherit_only)
            .filter(|ace| ace.mask & mask != 0)
            .find(|ace| {
                !(trusted(&ace.sid, me) || CREATORS.contains(&ace.sid.as_str()))
                    && ace.sid != OWNER_RIGHTS
            })
            .map(|ace| Untrusted::Writer(ace.sid.clone()))
    }
}

/// `sid` is `me` or one of the trusted principals. SIDs compare without
/// regard to case (`S-1-5-...` is how Windows writes them).
fn trusted(sid: &str, me: &str) -> bool {
    [me, SYSTEM, ADMINISTRATORS, TRUSTED_INSTALLER]
        .iter()
        .any(|t| t.eq_ignore_ascii_case(sid))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "S-1-5-21-1-2-3-1001";
    const OTHER: &str = "S-1-5-21-1-2-3-1002";
    const USERS: &str = "S-1-5-32-545";
    const AUTHENTICATED: &str = "S-1-5-11";

    fn allow(sid: &str, mask: u32) -> Ace {
        Ace {
            kind: AceKind::Allow,
            inherit_only: false,
            mask,
            sid: sid.to_owned(),
        }
    }

    fn security(owner: &str, aces: Vec<Ace>) -> Security {
        Security {
            owner: owner.to_owned(),
            dacl: Some(aces),
        }
    }

    /// Read and execute, as Users get on Program Files.
    const READ_EXECUTE: u32 = 0x0012_00a9;
    /// Modify, as Authenticated Users get on a folder made at a drive
    /// root.
    const MODIFY: u32 = 0x0013_01bf;
    /// Full control.
    const FULL: u32 = 0x001f_01ff;

    #[test]
    fn a_stock_install_passes() {
        let program_files = security(
            TRUSTED_INSTALLER,
            vec![
                allow(TRUSTED_INSTALLER, FULL),
                allow(SYSTEM, MODIFY),
                allow(ADMINISTRATORS, MODIFY),
                allow(USERS, READ_EXECUTE),
                Ace {
                    inherit_only: true,
                    ..allow("S-1-3-0", rights::GENERIC_ALL)
                },
            ],
        );
        assert_eq!(program_files.untrusted(ME, rights::FILE_CHANGE), None);
        assert_eq!(program_files.untrusted(ME, rights::FOLDER_CHANGE), None);
        let local_app_data = security(
            ME,
            vec![
                allow(SYSTEM, FULL),
                allow(ADMINISTRATORS, FULL),
                allow(ME, FULL),
            ],
        );
        assert_eq!(local_app_data.untrusted(ME, rights::ANY), None);
    }

    #[test]
    fn another_owner_fails() {
        let s = security(OTHER, vec![allow(ME, FULL)]);
        assert_eq!(
            s.untrusted(ME, rights::FILE_CHANGE),
            Some(Untrusted::Owner(OTHER.to_owned()))
        );
    }

    #[test]
    fn a_folder_every_user_may_change_fails() {
        // A folder made at the drive root inherits Modify for
        // Authenticated Users: every account on the machine could plant a
        // DLL beside mpv.exe.
        let s = security(
            ME,
            vec![allow(ADMINISTRATORS, FULL), allow(AUTHENTICATED, MODIFY)],
        );
        assert_eq!(
            s.untrusted(ME, rights::FOLDER_CHANGE),
            Some(Untrusted::Writer(AUTHENTICATED.to_owned()))
        );
        // A user's own file is fine.
        assert_eq!(
            security(ME, vec![allow(ME, FULL)]).untrusted(ME, rights::FILE_CHANGE),
            None
        );
    }

    #[test]
    fn the_drive_root_passes_as_an_ancestor_only() {
        // C:\: Authenticated Users may add a folder (append data) to the
        // root itself, and get Modify only on what is made inside it.
        let root = security(
            SYSTEM,
            vec![
                allow(ADMINISTRATORS, FULL),
                allow(SYSTEM, FULL),
                allow(USERS, READ_EXECUTE),
                allow(AUTHENTICATED, rights::APPEND_DATA),
                Ace {
                    inherit_only: true,
                    ..allow(AUTHENTICATED, MODIFY)
                },
            ],
        );
        assert_eq!(root.untrusted(ME, rights::ANCESTOR_CHANGE), None);
        assert_eq!(
            root.untrusted(ME, rights::FOLDER_CHANGE),
            Some(Untrusted::Writer(AUTHENTICATED.to_owned()))
        );
    }

    #[test]
    fn denials_and_other_entries_do_not_count() {
        let s = security(
            ME,
            vec![
                Ace {
                    kind: AceKind::Deny,
                    ..allow(OTHER, FULL)
                },
                Ace {
                    kind: AceKind::Other,
                    ..allow(OTHER, FULL)
                },
                allow(OWNER_RIGHTS, FULL),
            ],
        );
        assert_eq!(s.untrusted(ME, rights::ANY), None);
    }

    #[test]
    fn a_null_access_list_fails() {
        let s = Security {
            owner: ME.to_owned(),
            dacl: None,
        };
        assert_eq!(
            s.untrusted(ME, rights::FILE_CHANGE),
            Some(Untrusted::NullDacl)
        );
    }

    #[test]
    fn sids_compare_without_case() {
        let s = security("s-1-5-18", vec![allow(&ME.to_lowercase(), FULL)]);
        assert_eq!(s.untrusted(ME, rights::ANY), None);
    }

    #[test]
    fn ace_types_map_to_kinds() {
        assert_eq!(AceKind::from_type(0), AceKind::Allow);
        assert_eq!(AceKind::from_type(9), AceKind::Allow);
        assert_eq!(AceKind::from_type(1), AceKind::Deny);
        assert_eq!(AceKind::from_type(10), AceKind::Deny);
        assert_eq!(AceKind::from_type(0x11), AceKind::Other);
        assert_eq!(AceKind::from_type(5), AceKind::Allow);
        assert_eq!(AceKind::from_type(11), AceKind::Allow);
        assert_eq!(AceKind::from_type(2), AceKind::Other);
    }
}
