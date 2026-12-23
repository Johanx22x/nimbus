// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The rules as a Landlock domain on the calling thread.
//!
//! Landlock domains and `no_new_privs` belong to a thread, and a process
//! started from that thread inherits both, through `exec` and for good.
//! So the launcher restricts a thread of its own, starts mpv from it,
//! and lets the thread end before mpv gets any media: Teno's other
//! threads are never restricted, and no code runs between `fork` and
//! `exec` (which would need `unsafe`, `pre_exec`).

use std::io;
use std::path::Path;

use landlock::{
    ABI, Access, AccessFs, AccessNet, BitFlags, CompatLevel, Compatible, NetPort, PathBeneath,
    PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetError, Scope,
};

use super::rules::{Grant, Rules};

/// The rights each grant gives, before they are cut to what a file
/// (not a folder) can take.
pub(super) fn rights(grant: Grant) -> BitFlags<AccessFs> {
    let read = AccessFs::ReadFile | AccessFs::ReadDir;
    match grant {
        Grant::Read | Grant::Kernel => read,
        Grant::List => AccessFs::ReadDir.into(),
        Grant::Exec => read | AccessFs::Execute,
        Grant::Device => read | AccessFs::WriteFile | AccessFs::IoctlDev,
        Grant::Shots => AccessFs::WriteFile | AccessFs::MakeReg,
        Grant::Private => {
            read | AccessFs::WriteFile
                | AccessFs::MakeReg
                | AccessFs::MakeDir
                | AccessFs::RemoveFile
                | AccessFs::RemoveDir
                | AccessFs::Truncate
                | AccessFs::Refer
        }
        Grant::Socket => AccessFs::ResolveUnix.into(),
    }
}

/// Which domain to make.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Domain {
    /// Files, sockets, TCP and scopes: the whole sandbox
    /// (Landlock ABI 9, Linux 7.1).
    Full,
    /// TCP and the scopes (ABI 6, Linux 6.12), and UDP where the
    /// kernel has it: under bubblewrap, which makes the file system
    /// view. A domain that handles file access would forbid its mounts.
    NetworkOnly,
}

/// Whether the kernel can enforce `domain` in full: a ruleset with every
/// right it needs, as a hard requirement, can be made. Nothing is
/// restricted.
pub(crate) fn supported(domain: Domain) -> bool {
    ruleset(domain).and_then(Ruleset::create).is_ok()
}

fn ruleset(domain: Domain) -> Result<Ruleset, RulesetError> {
    let hard = Ruleset::default().set_compatibility(CompatLevel::HardRequirement);
    let tcp = AccessNet::BindTcp | AccessNet::ConnectTcp;
    // Both domains scope abstract sockets and signals (ABI 6): under
    // bubblewrap mpv shares the host's network namespace, where the
    // abstract sockets are (the X server's, D-Bus's on some systems).
    let set = match domain {
        // File rights added after ABI 9 are not handled, so they stay
        // allowed: review this at each bump of the `landlock` crate.
        Domain::Full => hard.handle_access(AccessFs::from_all(ABI::V9))?,
        Domain::NetworkOnly => hard,
    }
    .handle_access(tcp)?
    .scope(Scope::AbstractUnixSocket | Scope::Signal)?
    .set_compatibility(CompatLevel::BestEffort);
    // UDP (ABI 10) where the kernel has it: mpv needs none.
    set.handle_access(AccessNet::BindUdp | AccessNet::ConnectSendUdp)
}

/// Restricts the calling thread to `rules`, for good, and sets its
/// `no_new_privs`. A path in `rules` that does not exist is left out.
pub(crate) fn restrict_thread(rules: &Rules, domain: Domain) -> io::Result<()> {
    let created = ruleset(domain).and_then(Ruleset::create).map_err(other)?;
    let mut created = created.set_compatibility(CompatLevel::HardRequirement);
    if domain == Domain::Full {
        for rule in rules.paths.iter().filter(|rule| rule.applies()) {
            let Some(fd) = open(&rule.path) else {
                continue;
            };
            let mut access = rights(rule.grant);
            if !is_dir(&rule.path) {
                access &= AccessFs::from_file(ABI::V9);
            }
            if access.is_empty() {
                continue;
            }
            created = created
                .add_rule(PathBeneath::new(fd, access))
                .map_err(other)?;
        }
    }
    for &port in &rules.ports {
        created = created
            .add_rule(NetPort::new(port, AccessNet::ConnectTcp))
            .map_err(other)?;
    }
    let status = created.restrict_self().map_err(other)?;
    if !status.no_new_privs {
        return Err(io::Error::other("no_new_privs was not set"));
    }
    Ok(())
}

/// The path opened for a rule, or `None` when it cannot be (missing,
/// or not ours to open): a rule left out only takes access away.
fn open(path: &Path) -> Option<PathFd> {
    PathFd::new(path).ok()
}

fn is_dir(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_dir())
}

fn other(e: RulesetError) -> io::Error {
    io::Error::other(e)
}
