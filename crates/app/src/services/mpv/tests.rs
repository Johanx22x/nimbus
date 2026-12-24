// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The mpv state, from the check's results. No program is started: the
//! real check runs only on paths with nothing executable in them.

use super::*;

#[test]
fn each_check_result_gives_its_state() {
    let old = Version::new(0, 38, 0);
    let at = PathBuf::from("/opt/player/bin/mpv");
    assert_eq!(
        MpvState::from_check(Err(FindError::NotFound), None),
        MpvState::Missing
    );
    assert_eq!(
        MpvState::from_check(Err(FindError::TooOld(old)), Some(at.clone())),
        MpvState::TooOld {
            path: Some(at.clone()),
            version: old
        }
    );
    for problem in [
        FindError::NotAbsolute,
        FindError::NotAFile,
        FindError::NotExecutable,
        FindError::SetId,
        FindError::NoVersion,
        FindError::Writable(player::process::Checked::Folder),
        FindError::Owner(player::process::Checked::Binary),
    ] {
        let state = MpvState::from_check(Err(problem), Some(at.clone()));
        assert_eq!(
            state,
            MpvState::Refused {
                path: Some(at.clone()),
                problem
            }
        );
        assert!(state.blocks_play() && !state.is_ready());
        assert_eq!(state.path(), Some(at.as_path()));
    }
}

#[test]
fn only_a_known_failure_blocks_play() {
    let ready = MpvState::Ready {
        path: PathBuf::from("/usr/bin/mpv"),
        version: MIN_VERSION,
    };
    assert!(ready.is_ready() && !ready.blocks_play());
    assert_eq!(ready.path(), Some(Path::new("/usr/bin/mpv")));
    for state in [MpvState::Unchecked, MpvState::Checking] {
        assert!(!state.is_ready() && !state.blocks_play(), "{state:?}");
        assert_eq!(state.path(), None);
    }
    assert!(MpvState::Missing.blocks_play() && !MpvState::Missing.is_ready());
    assert_eq!(MpvState::Missing.path(), None);
    let old = MpvState::TooOld {
        path: None,
        version: Version::new(0, 1, 0),
    };
    assert!(old.blocks_play() && !old.is_ready());
    assert_eq!(MpvState::needed(), MIN_VERSION);
}

#[test]
fn the_real_check_finds_nothing_where_nothing_is() {
    let empty = tempfile::tempdir().unwrap();
    let probe = MpvProbe::on_path(Some(empty.path().as_os_str().to_owned()));
    assert_eq!(probe.check(None), MpvState::Missing);
    assert_eq!(MpvProbe::on_path(None).check(None), MpvState::Missing);
    let missing = empty.path().join("mpv");
    assert_eq!(probe.check(Some(&missing)), MpvState::Missing);
    // A folder is no program, and is never started.
    assert_eq!(
        probe.check(Some(empty.path())),
        MpvState::Refused {
            path: Some(empty.path().to_path_buf()),
            problem: FindError::NotAFile
        }
    );
    assert_eq!(
        probe.check(Some(Path::new("bin/mpv"))),
        MpvState::Refused {
            path: None,
            problem: FindError::NotAbsolute
        }
    );
}

#[test]
fn the_services_state_reads_as_the_settings_show_it() {
    let at = PathBuf::from("/opt/player/bin/mpv");
    assert_eq!(
        MpvState::from_player(&PlayerState::NotStarted, None),
        MpvState::Unchecked
    );
    assert_eq!(
        MpvState::from_player(&PlayerState::Checking, None),
        MpvState::Checking
    );
    assert_eq!(
        MpvState::from_player(&PlayerState::Failed, Some(at.clone())),
        MpvState::Failed {
            path: Some(at.clone())
        }
    );
    assert!(MpvState::Failed { path: None }.blocks_play());
    assert_eq!(
        MpvState::Failed {
            path: Some(at.clone())
        }
        .path(),
        Some(at.as_path())
    );
    let old = Version::new(0, 38, 0);
    assert_eq!(
        MpvState::from_player(
            &PlayerState::Missing(FindError::TooOld(old)),
            Some(at.clone())
        ),
        MpvState::TooOld {
            path: Some(at.clone()),
            version: old
        }
    );
    assert_eq!(
        MpvState::from_player(&PlayerState::Missing(FindError::NotFound), None),
        MpvState::Missing
    );
    // No sandbox: it is not started, so Play opens the dialog. Unix
    // only: Windows has no sandbox to miss (ADR 0040).
    #[cfg(unix)]
    no_sandbox_blocks_play(&at);
}

#[cfg(unix)]
fn no_sandbox_blocks_play(at: &std::path::Path) {
    let unsafe_here = MpvState::from_player(
        &PlayerState::NoSandbox(player::process::SandboxError::NoBubblewrap),
        Some(at.to_path_buf()),
    );
    assert_eq!(
        unsafe_here,
        MpvState::NoSandbox {
            path: Some(at.to_path_buf())
        }
    );
    assert!(unsafe_here.blocks_play() && !unsafe_here.is_ready());
    assert_eq!(unsafe_here.path(), Some(at));
}
