// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Synthetic test media, generated at run time with ffmpeg. Nothing here is
//! ever committed.

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, bail};

pub struct Encode {
    pub label: &'static str,
    pub size: &'static str,
    pub bitrate: &'static str,
}

/// Bitrates in the range of typical 1080p and 720p episode encodes.
pub const ENCODES: [Encode; 2] = [
    Encode {
        label: "1080p",
        size: "1920x1080",
        bitrate: "8M",
    },
    Encode {
        label: "720p",
        size: "1280x720",
        bitrate: "4M",
    },
];

/// Directory of one torrent: `episode.mkv` plus `bonus.bin`, an unrelated
/// file that `only_files` must leave alone. Each clip length has its own
/// folder, so a marker can never vouch for a file of another length.
pub fn torrent_dir(media: &Path, label: &str, seconds: u32) -> PathBuf {
    media
        .join(format!("{seconds}s"))
        .join(format!("clip-{label}"))
}

fn write_srt(path: &Path, seconds: u32) -> anyhow::Result<()> {
    let mut f = std::fs::File::create(path)?;
    for (i, t) in (0..seconds).step_by(5).enumerate() {
        let ts = |s: u32| format!("{:02}:{:02}:{:02},000", s / 3600, (s / 60) % 60, s % 60);
        writeln!(
            f,
            "{}\n{} --> {}\nSubtitle {} at {}:{:02}\n",
            i + 1,
            ts(t),
            ts(t + 4),
            i + 1,
            t / 60,
            t % 60
        )?;
    }
    Ok(())
}

pub fn ensure(media: &Path, seconds: u32) -> anyhow::Result<()> {
    std::fs::create_dir_all(media)?;
    let srt = media.join("subs.srt");
    write_srt(&srt, seconds)?;
    for e in &ENCODES {
        let dir = torrent_dir(media, e.label, seconds);
        let out = dir.join("episode.mkv");
        let done = media
            .join(format!("{seconds}s"))
            .join(format!(".done-{}", e.label));
        if done.exists() {
            continue;
        }
        std::fs::create_dir_all(&dir)?;
        eprintln!("generating {} ({} s) ...", out.display(), seconds);
        let st = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(["-f", "lavfi", "-i"])
            .arg(format!("testsrc2=size={}:rate=24", e.size))
            .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"])
            .arg("-i")
            .arg(&srt)
            .args(["-t", &seconds.to_string()])
            .args(["-map", "0:v", "-map", "1:a", "-map", "2:s"])
            // Noise keeps the encoder at the target bitrate; a clean test
            // pattern would compress to almost nothing.
            .args(["-vf", "noise=alls=12:allf=t"])
            .args([
                "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p",
            ])
            .args(["-b:v", e.bitrate, "-maxrate", e.bitrate, "-bufsize", "16M"])
            // A keyframe every 10 s at most, like typical episode encodes.
            .args(["-g", "240", "-keyint_min", "24"])
            .args(["-c:a", "aac", "-b:a", "128k", "-c:s", "srt"])
            .args(["-metadata:s:s:0", "language=eng"])
            .arg(&out)
            .status()
            .context("running ffmpeg")?;
        if !st.success() {
            bail!("ffmpeg failed for {}", e.label);
        }
        // 16 MiB of filler that the streaming client must not download.
        let mut bonus = std::fs::File::create(dir.join("bonus.bin"))?;
        let mut block = vec![0u8; 1 << 20];
        for i in 0..16u8 {
            block.iter_mut().for_each(|b| *b = i);
            bonus.write_all(&block)?;
        }
        std::fs::File::create(done)?;
    }
    Ok(())
}
