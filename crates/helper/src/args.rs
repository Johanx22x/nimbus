// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The command line: `helper --render-node=/dev/dri/renderDN [mpv flags]`.
//!
//! The render node comes first and is required: the helper never picks a
//! GPU itself, it renders on the one Nimbus granted (the sandbox's helper
//! profile grants exactly one). The rest are M3's mpv flags, unchanged
//! (`player::process::flags`), which `render::OptionSet::for_helper`
//! turns into library options. Nothing secret is on a command line:
//! files and URLs come over the IPC socket.

use std::ffi::OsString;
use std::path::PathBuf;

/// What the helper was started with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Args {
    /// The DRM render node to render on.
    pub render_node: PathBuf,
    /// mpv's flags, `--name=value` or `--name-clr`.
    pub flags: Vec<String>,
}

/// Why the command line was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArgsError {
    /// No `--render-node=` first.
    NoRenderNode,
    /// The node is not `/dev/dri/renderD<number>`.
    BadRenderNode,
    /// An argument is not UTF-8.
    NotUtf8,
}

const PREFIX: &str = "--render-node=";

/// Parses the arguments after the program name.
///
/// # Errors
/// [`ArgsError`].
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Args, ArgsError> {
    let mut args = args
        .into_iter()
        .map(|a| a.into_string().map_err(|_| ArgsError::NotUtf8));
    let first = args.next().transpose()?.ok_or(ArgsError::NoRenderNode)?;
    let node = first.strip_prefix(PREFIX).ok_or(ArgsError::NoRenderNode)?;
    let number = node
        .strip_prefix("/dev/dri/renderD")
        .ok_or(ArgsError::BadRenderNode)?;
    if number.is_empty() || number.len() > 4 || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ArgsError::BadRenderNode);
    }
    Ok(Args {
        render_node: PathBuf::from(node),
        flags: args.collect::<Result<_, _>>()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    fn parse_strs(args: &[&str]) -> Result<Args, ArgsError> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn the_render_node_comes_first_and_the_rest_are_mpv_flags() {
        let args = parse_strs(&[
            "--render-node=/dev/dri/renderD128",
            "--hwdec=auto-safe",
            "--scripts-clr",
        ])
        .unwrap();
        assert_eq!(args.render_node, PathBuf::from("/dev/dri/renderD128"));
        assert_eq!(args.flags, ["--hwdec=auto-safe", "--scripts-clr"]);
        assert_eq!(
            parse_strs(&["--render-node=/dev/dri/renderD129"])
                .unwrap()
                .flags,
            Vec::<String>::new()
        );
    }

    #[test]
    fn anything_else_is_refused() {
        assert_eq!(parse_strs(&[]), Err(ArgsError::NoRenderNode));
        assert_eq!(
            parse_strs(&["--hwdec=no", "--render-node=/dev/dri/renderD128"]),
            Err(ArgsError::NoRenderNode)
        );
        for bad in [
            "--render-node=/dev/dri/card0",
            "--render-node=/dev/dri/renderD",
            "--render-node=/dev/dri/renderD12a",
            "--render-node=/dev/dri/renderD12800",
            "--render-node=/dev/dri/renderD128/../card0",
            "--render-node=/tmp/renderD128",
        ] {
            assert_eq!(parse_strs(&[bad]), Err(ArgsError::BadRenderNode), "{bad}");
        }
        let not_utf8 = OsString::from_vec(vec![b'-', b'-', 0xff]);
        assert_eq!(
            parse([
                OsString::from("--render-node=/dev/dri/renderD128"),
                not_utf8
            ]),
            Err(ArgsError::NotUtf8)
        );
    }
}
