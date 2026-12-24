// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The command line mpv is started with, and the values each security
//! flag must read back as.
//!
//! Command-line options are applied after any configuration file, so
//! with the user's own configuration on these still win; the read-back
//! after start is what proves it. Nothing secret is ever on the command
//! line (`/proc/<pid>/cmdline` is world-readable, and on Windows any
//! process of the session can read it): files and URLs go over IPC.

use domain::product;

use super::Output;
use super::run_dir::RunDir;
use crate::ipc::{OptionName, Scalar};

/// What the command line is built from.
pub(crate) struct Plan<'a> {
    pub(crate) run_dir: &'a RunDir,
    /// Absolute, UTF-8, no control characters (checked by the caller).
    pub(crate) screenshot_dir: &'a str,
    pub(crate) own_config: bool,
    /// Hardware decoding where mpv knows it to be safe; off decodes in
    /// software.
    pub(crate) hwdec: bool,
    pub(crate) output: Output,
    pub(crate) log_file: bool,
}

/// The file descriptor the IPC socket is on in mpv: its standard input.
pub(crate) const IPC_FD: &str = "fd://0";

/// The only formats libavformat may open, for the file and for
/// external tracks: `mov` (MP4), `matroska` (and `WebM`), and the
/// `ass` (also SSA), `srt` and `webvtt` subtitle formats. Without it, a
/// file mpv's Matroska reader refuses falls through to probing, and
/// probing can pick SDP, which opens network ports (found on mpv 0.42
/// with `FFmpeg` n9.1). The brackets quote the commas in mpv's key-value
/// list syntax. Never `--demuxer-lavf-format`: it applies to every
/// libavformat instance and breaks subtitle files.
pub(crate) const LAVF_FORMATS: &str = "mov,matroska,ass,srt,webvtt";

/// The options mpv resets when a file ends (`--reset-on-next-file`).
pub(crate) const RESET_PER_FILE: [&str; 4] = ["aid", "sid", "sub-delay", "sub-visibility"];

/// One `--name=value` flag and what `options/name` must read back as.
pub(crate) struct Flag {
    pub(crate) name: OptionName,
    pub(crate) arg: String,
    pub(crate) expect: Scalar,
}

fn off(name: OptionName) -> Flag {
    flag(name, "no", Scalar::Bool(false))
}

fn on(name: OptionName) -> Flag {
    flag(name, "yes", Scalar::Bool(true))
}

fn text(name: OptionName, value: &str) -> Flag {
    flag(name, value, Scalar::Text(value.to_owned()))
}

fn flag(name: OptionName, value: &str, expect: Scalar) -> Flag {
    let option = name
        .as_str()
        .strip_prefix("options/")
        .expect("an OptionName is in the options namespace");
    Flag {
        name,
        arg: format!("--{option}={value}"),
        expect,
    }
}

/// Every flag that is read back after start, in command-line order.
pub(crate) fn security_flags(plan: &Plan<'_>) -> Vec<Flag> {
    let dir = plan.run_dir;
    let path = |p: std::path::PathBuf| {
        p.into_os_string()
            .into_string()
            .expect("the run folder is under a UTF-8 runtime folder")
    };
    let mut flags = Vec::new();
    if !plan.own_config {
        // No mpv.conf, input.conf or anything else from the user's or
        // the system's mpv folders: the configuration folder is an
        // empty one of ours.
        flags.push(off(OptionName::new("options/config")));
        flags.push(text(
            OptionName::new("options/config-dir"),
            &path(dir.config_dir()),
        ));
    }
    flags.extend([
        // No user scripts, no network helpers, no references to other
        // files or hosts inside a file, no profiles that switch options
        // on a condition, no configuration next to the media.
        // `load-scripts` only stops the scripts folder: a `script=` line
        // in the user's own mpv.conf still loads (Lua, JavaScript or a C
        // plugin) unless the list itself is cleared.
        off(OptionName::new("options/load-scripts")),
        Flag {
            name: OptionName::new("options/scripts"),
            arg: "--scripts-clr".to_owned(),
            expect: Scalar::List(Vec::new()),
        },
        off(OptionName::new("options/ytdl")),
        off(OptionName::new("options/access-references")),
        off(OptionName::new("options/load-unsafe-playlists")),
        Flag {
            name: OptionName::new("options/demuxer-lavf-o"),
            arg: format!("--demuxer-lavf-o=format_whitelist=[{LAVF_FORMATS}]"),
            expect: Scalar::Pairs(vec![(
                "format_whitelist".to_owned(),
                LAVF_FORMATS.to_owned(),
            )]),
        },
        off(OptionName::new("options/load-auto-profiles")),
        off(OptionName::new("options/use-filedir-conf")),
        // The console runs any command typed into it (the plan's
        // `--load-osd-console` is a deprecated alias of this since 0.40).
        off(OptionName::new("options/load-console")),
        // The built-in menu script reads `audio-device-list`, which
        // connects to the sound server (`PipeWire`, then `PulseAudio`)
        // even with no audio output, and the `PulseAudio` client then
        // writes a cookie under `~/.config/pulse` (found by the hostile
        // media tests on mpv 0.42). Its two front ends go with it: the
        // context menu and the command palette (which needs the console,
        // off above). Nimbus has its own menus.
        off(OptionName::new("options/load-select")),
        off(OptionName::new("options/load-context-menu")),
        off(OptionName::new("options/load-commands")),
        // No files opened beside the one asked for.
        off(OptionName::new("options/sub-auto")),
        off(OptionName::new("options/audio-file-auto")),
        off(OptionName::new("options/cover-art-auto")),
        off(OptionName::new("options/autoload-files")),
        // Positions and history are Nimbus's to keep; anything mpv writes
        // anyway goes to the run folder, never next to the media.
        off(OptionName::new("options/save-position-on-quit")),
        off(OptionName::new("options/resume-playback")),
        off(OptionName::new("options/save-watch-history")),
        text(
            OptionName::new("options/watch-history-path"),
            &path(dir.watch_history_file()),
        ),
        text(
            OptionName::new("options/watch-later-dir"),
            &path(dir.watch_later_dir()),
        ),
        // Nothing of a stream on disk, and no file that would record
        // what plays or where it came from.
        off(OptionName::new("options/cache-on-disk")),
        text(OptionName::new("options/stream-record"), ""),
        text(OptionName::new("options/dump-stats"), ""),
        text(
            OptionName::new("options/log-file"),
            &if plan.log_file {
                path(dir.log_file())
            } else {
                String::new()
            },
        ),
        // Screenshots: our folder, our title and the time, never the
        // file name (`%f`), which for a stream comes from its URL.
        text(
            OptionName::new("options/screenshot-dir"),
            plan.screenshot_dir,
        ),
        text(
            OptionName::new("options/screenshot-template"),
            &format!("{}-%tY%tm%td-%tH%tM%tS", product::BINARY),
        ),
        // One IPC client, ours, on an inherited socket: no socket on
        // disk for anyone else to connect to. Standard input is that
        // socket, so the terminal is off.
        text(OptionName::new("options/input-ipc-server"), ""),
        text(OptionName::new("options/input-ipc-client"), IPC_FD),
        off(OptionName::new("options/terminal")),
        off(OptionName::new("options/input-terminal")),
        // Waits for files and keeps the last frame.
        on(OptionName::new("options/idle")),
        on(OptionName::new("options/keep-open")),
        // Track choices and subtitle timing belong to one file: track ids
        // mean another track in the next episode, and a delay fitted to
        // one release's subtitles is wrong for the next. mpv puts these
        // back to their values at start (with the user's configuration,
        // its values) whenever a file ends, failed loads included. The
        // volume, mute and speed are kept on purpose.
        Flag {
            name: OptionName::new("options/reset-on-next-file"),
            arg: format!("--reset-on-next-file={}", RESET_PER_FILE.join(",")),
            expect: Scalar::List(RESET_PER_FILE.iter().map(|&o| o.to_owned()).collect()),
        },
        // Hardware decoding only where mpv knows it to be safe, or none
        // (a setting, ADR 0022).
        {
            let hwdec = if plan.hwdec { "auto-safe" } else { "no" };
            Flag {
                name: OptionName::new("options/hwdec"),
                arg: format!("--hwdec={hwdec}"),
                expect: Scalar::List(vec![hwdec.to_owned()]),
            }
        },
    ]);
    // A window of its own that a compositor rule can match. Windows
    // builds of mpv have no Wayland and no such option: one they do not
    // know would stop them starting.
    #[cfg(unix)]
    flags.push(text(
        OptionName::new("options/wayland-app-id"),
        &format!("{}-player", product::BINARY),
    ));
    flags
}

/// The whole command line, without the program.
pub(crate) fn args(plan: &Plan<'_>) -> Vec<String> {
    let mut args: Vec<String> = security_flags(plan).into_iter().map(|f| f.arg).collect();
    // The outputs are lists of objects, not read back: with no
    // configuration file nothing else sets them, and the command line
    // wins over one.
    if plan.output == Output::Headless {
        args.extend(["--vo=null".to_owned(), "--ao=null".to_owned()]);
    }
    args
}
