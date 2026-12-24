// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the contract and hostile media tests share: generated media, an
//! `MpvPlayer` with no window and no sound, and what mpv holds and writes,
//! read from `/proc`. Media is made at test time with ffmpeg under the
//! temporary folder and removed with it; nothing here is real media.

#![allow(dead_code, reason = "each test crate uses its own part")]

use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use player::ipc::{MAX_LIST_ENTRIES, MAX_MEDIA_SECONDS, MAX_TAG_BYTES, MAX_TEXT_BYTES};
use player::process::{LaunchOptions, MpvBinary, Output, Sandbox};
use player::{MpvPlayer, Player, PlayerEvent, Snapshot};

/// How long any one thing mpv does may take, on a loaded machine.
pub const WAIT: Duration = Duration::from_secs(10);

/// A folder only this user can enter, as the run folder's checks want.
pub fn private_dir() -> tempfile::TempDir {
    // Not hidden (`.tmp…`): the sandbox never grants beside a file in a
    // hidden folder, nor screenshots there.
    let dir = tempfile::Builder::new()
        .prefix("nimbus-")
        .tempdir()
        .unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// Runs ffmpeg quietly; `false` when it is missing or fails, with what
/// it said on the test's output.
pub fn ffmpeg(args: &[&str]) -> bool {
    let Ok(out) = Process::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        eprintln!("ffmpeg failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    out.status.success()
}

/// Whether ffmpeg runs at all.
pub fn have_ffmpeg() -> bool {
    let ok = Process::new("ffmpeg")
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("no usable ffmpeg; skipped");
    }
    ok
}

/// The installed mpv, or `None` (the test is skipped).
pub fn installed() -> Option<MpvBinary> {
    match MpvBinary::find(None) {
        Ok(binary) => Some(binary),
        Err(e) => {
            eprintln!("no usable mpv ({e}); skipped");
            None
        }
    }
}

/// A small video clip: `secs` long at 64x48 and 5 frames a second, a
/// keyframe every second, `audio` sine tracks with these languages, and
/// these chapters (start in seconds, title). Extra ffmpeg arguments go
/// before the output.
pub fn clip(
    path: &Path,
    secs: u32,
    audio: &[&str],
    chapters: &[(u32, &str)],
    extra: &[&str],
) -> bool {
    clip_with(path, secs, audio, chapters, &[], extra)
}

/// [`clip`] with more inputs (`-i` and their options), numbered after
/// the video, the audio and the chapters' metadata.
pub fn clip_with(
    path: &Path,
    secs: u32,
    audio: &[&str],
    chapters: &[(u32, &str)],
    inputs: &[&str],
    extra: &[&str],
) -> bool {
    let dir = path.parent().unwrap();
    let mut args: Vec<String> = vec![
        "-f".into(),
        "lavfi".into(),
        "-i".into(),
        format!("testsrc=size=64x48:rate=5:duration={secs}"),
    ];
    for (i, _) in audio.iter().enumerate() {
        args.extend([
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            format!(
                "sine=frequency={}:sample_rate=8000:duration={secs}",
                220 * (i + 1)
            ),
        ]);
    }
    let meta_input = (!chapters.is_empty()).then(|| {
        let meta = dir.join(format!(
            "{}.chapters.txt",
            path.file_name().unwrap().to_str().unwrap()
        ));
        let mut text = String::from(";FFMETADATA1\n");
        for (i, (start, title)) in chapters.iter().enumerate() {
            let end = chapters.get(i + 1).map_or(secs, |c| c.0);
            let _ = writeln!(
                text,
                "[CHAPTER]\nTIMEBASE=1/1000\nSTART={}\nEND={}\ntitle={title}",
                start * 1000,
                end * 1000
            );
        }
        fs::write(&meta, text).unwrap();
        args.extend(["-i".into(), meta.to_str().unwrap().into()]);
        audio.len() + 1
    });
    args.extend(inputs.iter().map(|s| (*s).to_owned()));
    for i in 0..=audio.len() {
        args.extend(["-map".into(), i.to_string()]);
    }
    if let Some(m) = meta_input {
        args.extend(["-map_chapters".into(), m.to_string()]);
    }
    args.extend(["-c:v", "mpeg4", "-g", "5"].map(String::from));
    if !audio.is_empty() {
        args.extend(["-c:a", "aac"].map(String::from));
    }
    for (i, lang) in audio.iter().enumerate() {
        args.extend([format!("-metadata:s:a:{i}"), format!("language={lang}")]);
    }
    args.extend(extra.iter().map(|s| (*s).to_owned()));
    args.push(path.to_str().unwrap().into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    ffmpeg(&refs)
}

/// An `MpvPlayer` on the installed mpv, headless, with folders of its
/// own: the runtime folder its run folders go under, the screenshot
/// folder, and `HOME`.
pub struct MpvRig {
    pub player: MpvPlayer,
    pub events: async_channel::Receiver<PlayerEvent>,
    pub runtime: tempfile::TempDir,
    pub shots: tempfile::TempDir,
    pub home: tempfile::TempDir,
}

impl MpvRig {
    /// `None` when there is no usable mpv. With `log`, mpv keeps its log
    /// in the run folder.
    pub fn new(log: bool) -> Option<Self> {
        Some(Self::on(installed()?, log))
    }

    pub fn on(binary: MpvBinary, log: bool) -> Self {
        Self::sandboxed(binary, log, player::process::sandbox::for_tests())
    }

    /// As [`MpvRig::on`], in `sandbox`.
    pub fn sandboxed(binary: MpvBinary, log: bool, sandbox: Sandbox) -> Self {
        let runtime = private_dir();
        let shots = private_dir();
        let home = private_dir();
        let env = vec![
            (OsString::from("HOME"), home.path().as_os_str().to_owned()),
            (OsString::from("LANG"), OsString::from("C.UTF-8")),
        ];
        let options = LaunchOptions::new(runtime.path(), shots.path())
            .output(Output::Headless)
            .log_file(log)
            .environment(env)
            .sandbox(sandbox);
        let player = MpvPlayer::new(binary, options).unwrap();
        let events = player.events();
        Self {
            player,
            events,
            runtime,
            shots,
            home,
        }
    }

    /// Where mpv's screenshots go: Nimbus's own folder in `shots`.
    pub fn shot_folder(&self) -> PathBuf {
        player::process::sandbox::screenshot_folder(self.shots.path())
    }

    /// Waits for an event `want` accepts, skipping the rest.
    pub fn wait(&self, what: &str, want: impl Fn(&PlayerEvent) -> bool) -> PlayerEvent {
        self.wait_for(what, WAIT, want)
            .unwrap_or_else(|| panic!("no {what}"))
    }

    /// As [`MpvRig::wait`], `None` after `within`.
    pub fn wait_for(
        &self,
        _what: &str,
        within: Duration,
        want: impl Fn(&PlayerEvent) -> bool,
    ) -> Option<PlayerEvent> {
        let deadline = Instant::now() + within;
        loop {
            match self.events.try_recv() {
                Ok(e) if want(&e) => return Some(e),
                Ok(_) => {}
                Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
                Err(_) => return None,
            }
        }
    }

    /// The one mpv this player runs, if it runs.
    pub fn pid(&self) -> Option<u32> {
        let pids = mpv_children(self.runtime.path());
        assert!(pids.len() <= 1, "{pids:?}");
        pids.first().copied()
    }

    /// The run folder of the mpv that runs now.
    pub fn run_dir(&self) -> Option<PathBuf> {
        let dir = self
            .runtime
            .path()
            .join(domain::product::BINARY)
            .join("player");
        let mut dirs: Vec<PathBuf> = fs::read_dir(dir)
            .ok()?
            .filter_map(|e| Some(e.ok()?.path()))
            .collect();
        assert!(dirs.len() <= 1, "{dirs:?}");
        dirs.pop()
    }

    /// The folders mpv may write to: its run folder and the screenshot
    /// folder.
    pub fn allowed(&self) -> Vec<PathBuf> {
        let mut allowed: Vec<PathBuf> = vec![canonical(&self.shot_folder())];
        allowed.extend(self.run_dir().map(|d| canonical(&d)));
        allowed
    }
}

pub fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The PIDs of this process's `mpv` children that run in a folder under
/// `runtime` (mpv's working folder is its run folder): tests in one
/// process each have their own.
pub fn mpv_children(runtime: &Path) -> Vec<u32> {
    let me = std::process::id();
    let runtime = canonical(runtime);
    fs::read_dir("/proc")
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
                return false;
            };
            // pid (comm) state ppid ...
            let Some((comm, rest)) = stat.split_once(") ") else {
                return false;
            };
            let state = rest.split_whitespace().next();
            let cwd = fs::read_link(format!("/proc/{pid}/cwd"));
            state != Some("Z")
                && comm.ends_with("(mpv")
                && descends_from(*pid, me)
                && cwd.is_ok_and(|cwd| cwd.starts_with(&runtime))
        })
        .collect()
}

/// Whether `ancestor` started `pid`, itself or through bubblewrap (whose
/// two processes stand between them).
fn descends_from(pid: u32, ancestor: u32) -> bool {
    let parent = |pid: u32| -> Option<u32> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit_once(") ")?
            .1
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    };
    let mut at = pid;
    for _ in 0..3 {
        match parent(at) {
            Some(p) if p == ancestor => return true,
            Some(p) if p > 1 => at = p,
            _ => return false,
        }
    }
    false
}

/// The inodes of every socket `pid` holds.
pub fn socket_inodes(pid: u32) -> HashSet<u64> {
    fds(pid)
        .into_iter()
        .filter_map(|(_, target)| {
            let t = target.to_str()?;
            t.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok()
        })
        .collect()
}

/// Every descriptor `pid` holds, with what it points at.
fn fds(pid: u32) -> Vec<(String, PathBuf)> {
    let Ok(dir) = fs::read_dir(format!("/proc/{pid}/fd")) else {
        return Vec::new();
    };
    dir.filter_map(|e| {
        let e = e.ok()?;
        let target = fs::read_link(e.path()).ok()?;
        Some((e.file_name().to_str()?.to_owned(), target))
    })
    .collect()
}

/// Inodes of every socket on the machine that listens: Unix ones with
/// `__SO_ACCEPTCON`, TCP ones in `LISTEN`, and every bound UDP socket.
pub fn listening_inodes() -> HashSet<u64> {
    let mut out = HashSet::new();
    if let Ok(unix) = fs::read_to_string("/proc/net/unix") {
        for line in unix.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            // Num RefCount Protocol Flags Type St Inode [Path]
            if cols.len() >= 7 && u32::from_str_radix(cols[3], 16).is_ok_and(|f| f & 0x10000 != 0) {
                out.extend(cols[6].parse::<u64>());
            }
        }
    }
    for (table, listen_only) in [
        ("tcp", true),
        ("tcp6", true),
        ("udp", false),
        ("udp6", false),
    ] {
        let Ok(text) = fs::read_to_string(format!("/proc/net/{table}")) else {
            continue;
        };
        for line in text.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            // sl local rem st tx:rx tr:when retrnsmt uid timeout inode
            if cols.len() >= 10 && (!listen_only || cols[3] == "0A") {
                out.extend(cols[9].parse::<u64>());
            }
        }
    }
    out
}

/// What is wrong with the sockets `pid` holds: it must hold its IPC
/// socket (standard input) and no other, and none of them may listen.
pub fn socket_problems(pid: u32) -> Vec<String> {
    let held = socket_inodes(pid);
    if held.is_empty() {
        // Gone already: nothing held.
        return Vec::new();
    }
    let mut problems = Vec::new();
    let ipc = fs::read_link(format!("/proc/{pid}/fd/0"))
        .ok()
        .and_then(|t| {
            t.to_str()?
                .strip_prefix("socket:[")?
                .strip_suffix(']')?
                .parse::<u64>()
                .ok()
        });
    for inode in &held {
        if Some(*inode) != ipc {
            problems.push(format!("mpv holds another socket ({inode})"));
        }
    }
    let listening = listening_inodes();
    for inode in held.intersection(&listening) {
        problems.push(format!("mpv listens on socket {inode}"));
    }
    problems
}

/// Files `pid` holds open for writing outside `allowed` (canonical
/// folders). Devices, pipes, sockets and anonymous files are not files on
/// disk.
pub fn writes_outside(pid: u32, allowed: &[PathBuf]) -> Vec<String> {
    let mut out = Vec::new();
    for (fd, target) in fds(pid) {
        let Some(path) = target.to_str() else {
            continue;
        };
        if !path.starts_with('/')
            || ["/dev/", "/proc/", "/sys/", "/memfd:"]
                .iter()
                .any(|p| path.starts_with(p))
        {
            continue;
        }
        let Ok(info) = fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}")) else {
            continue;
        };
        let flags = info
            .lines()
            .find_map(|l| l.strip_prefix("flags:"))
            .and_then(|f| u32::from_str_radix(f.trim(), 8).ok())
            .unwrap_or(0);
        // O_WRONLY or O_RDWR.
        if flags & 0b11 != 0 && !allowed.iter().any(|a| target.starts_with(a)) {
            out.push(format!("fd {fd} writes {path}"));
        }
    }
    out
}

/// Every path under `dir`, recursively.
pub fn tree(dir: &Path) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(path.clone());
            }
            out.insert(path);
        }
    }
    out
}

/// What is wrong with a published state: text that is not cleaned or
/// capped, lists over their cap, times out of range, counts that do not
/// add up.
pub fn snapshot_problems(s: &Snapshot) -> Vec<String> {
    let mut problems = Vec::new();
    let mut text = |what: &str, t: Option<&String>, max: usize| {
        if let Some(t) = t {
            if t.len() > max {
                problems.push(format!("{what} is {} bytes", t.len()));
            }
            if t.chars().any(|c| c.is_control() || is_format(c)) {
                problems.push(format!("{what} holds a control character"));
            }
            if t.trim().is_empty() {
                problems.push(format!("{what} is blank"));
            }
        }
    };
    text("the title", s.title.as_ref(), MAX_TEXT_BYTES);
    for track in &s.tracks.tracks {
        text("a track title", track.title.as_ref(), MAX_TEXT_BYTES);
        text("a track language", track.lang.as_ref(), MAX_TAG_BYTES);
    }
    for chapter in &s.chapters.chapters {
        text("a chapter title", chapter.title.as_ref(), MAX_TEXT_BYTES);
    }
    if s.tracks.tracks.len() > MAX_LIST_ENTRIES {
        problems.push(format!("{} tracks", s.tracks.tracks.len()));
    }
    if s.chapters.chapters.len() > MAX_LIST_ENTRIES {
        problems.push(format!("{} chapters", s.chapters.chapters.len()));
    }
    if s.chapters
        .chapters
        .windows(2)
        .any(|w| w[0].time.as_secs() > w[1].time.as_secs())
    {
        problems.push("the chapters are out of order".into());
    }
    if let Some(c) = s.chapter
        && usize::from(c) >= s.chapters.chapters.len().max(1)
        && !s.chapters.truncated
    {
        problems.push(format!("chapter {c} of {}", s.chapters.chapters.len()));
    }
    for (what, t) in [("position", s.position), ("duration", s.duration)] {
        if let Some(t) = t
            && !(t.as_secs().is_finite() && (0.0..MAX_MEDIA_SECONDS).contains(&t.as_secs()))
        {
            problems.push(format!("{what} {t:?}"));
        }
    }
    if !(0.0..=130.0).contains(&s.volume) || !(0.25..=4.0).contains(&s.speed) {
        problems.push(format!("volume {} speed {}", s.volume, s.speed));
    }
    if s.progress.watched && s.duration.is_none_or(|d| d.as_secs() < 60.0) {
        problems.push("watched without a 60 s duration".into());
    }
    if s.load.is_none() && (s.loaded || s.progress != player::WatchProgress::default()) {
        problems.push("load state without a load".into());
    }
    problems
}

/// Bidirectional and zero-width format characters: invisible, and able
/// to reorder what is shown around them.
fn is_format(c: char) -> bool {
    matches!(
        c,
        '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'
    )
}

/// Waits until `check` holds for `player`'s published state.
pub fn until(player: &dyn Player, within: Duration, check: impl Fn(&Snapshot) -> bool) -> bool {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if check(&player.snapshot()) {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    false
}
