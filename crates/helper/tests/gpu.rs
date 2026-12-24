// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The helper end to end, as Nimbus drives it: started by `HelperPlayer`
//! under the real sandbox (`Sandbox::Auto`), it plays a generated clip
//! and its frames come through the frame crate's session and checks;
//! some are read back on the GPU and compared with the clip. Then the
//! helper must exit on its own when either socket closes.
//!
//! These need an NVIDIA GPU, ffmpeg and libmpv, so they are ignored by
//! default:
//!
//! ```text
//! cargo nextest run -p helper --run-ignored only
//! ```
//!
//! `RENDER_TEST_NODE` picks the render node (default
//! `/dev/dri/renderD128`). The Intel iGPU is refused under any name: no
//! buffer is ever imported there. Nothing talks to a compositor.

// The helper runs on Linux only.
#![cfg(target_os = "linux")]

use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use domain::media::Container;
use frame::validate::AB24;
use frame::{Feedback, FormatPair, Size, ToApp, Tranche, ValidatedFrame};
use player::process::{Access, Gpu, HelperGrants, HelperLaunch, HelperMpv, HelperOptions, Sandbox};
use player::{
    FrameRelease, FrameSink, HelperPlayer, Location, Media, Player, PlayerEvent, VideoOutput,
    is_readable,
};
use render::{BufferLayout, Display, Fourcc, Modifier, PlaneLayout};

const W: u32 = 640;
const H: u32 = 360;
const WAIT: Duration = Duration::from_secs(60);

fn node() -> PathBuf {
    let node = PathBuf::from(
        std::env::var("RENDER_TEST_NODE").unwrap_or_else(|_| "/dev/dri/renderD128".into()),
    );
    assert!(!is_the_igpu(&node), "{} is the iGPU", node.display());
    node
}

/// The PCI device of a DRM node, through sysfs.
fn sysfs_device(node: &Path) -> Option<PathBuf> {
    let name = std::fs::canonicalize(node).ok()?;
    let name = name.file_name()?;
    std::fs::canonicalize(Path::new("/sys/class/drm").join(name).join("device")).ok()
}

/// The owner's Intel iGPU must never get these buffers, under any name
/// (a link, its primary node, another node of its PCI device).
fn is_the_igpu(node: &Path) -> bool {
    let igpu = Path::new("/dev/dri/renderD129");
    let canonical = |p: &Path| std::fs::canonicalize(p).ok();
    let same_node = canonical(node).is_some() && canonical(node) == canonical(igpu);
    let same_gpu = sysfs_device(node).is_some() && sysfs_device(node) == sysfs_device(igpu);
    // Unresolvable: refuse, it cannot be shown not to be the iGPU.
    canonical(node).is_none() || same_node || same_gpu
}

#[test]
fn the_igpu_and_unknown_nodes_are_refused() {
    assert!(is_the_igpu(Path::new("/nonexistent/renderD1")));
    let igpu = Path::new("/dev/dri/renderD129");
    if igpu.exists() {
        assert!(is_the_igpu(igpu));
    }
}

/// Four solid quadrants, red, green / blue, white, 640x360 at 30 fps,
/// HEVC (NVENC where it works, else x265), in the test's folder.
fn media(dir: &Path) -> PathBuf {
    let out = dir.join("quad.mkv");
    let colour = |c: &str| format!("color=c={c}:s=320x180:r=30:d=6");
    for encoder in [
        ["-c:v", "hevc_nvenc", "-cq", "20"],
        ["-c:v", "libx265", "-crf", "16"],
    ] {
        let status = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
            .args(["-f", "lavfi", "-i", &colour("0xff0000")])
            .args(["-f", "lavfi", "-i", &colour("0x00ff00")])
            .args(["-f", "lavfi", "-i", &colour("0x0000ff")])
            .args(["-f", "lavfi", "-i", &colour("0xffffff")])
            .args([
                "-filter_complex",
                "[0][1][2][3]xstack=inputs=4:layout=0_0|w0_0|0_h0|w0_h0,\
                 scale=out_color_matrix=bt709:out_range=tv,format=yuv420p",
            ])
            .args(["-color_primaries", "bt709", "-color_trc", "bt709"])
            .args(["-colorspace", "bt709", "-color_range", "tv", "-g", "30"])
            .args(encoder)
            .arg(&out)
            .status()
            .expect("ffmpeg runs");
        if status.success() {
            return out;
        }
    }
    panic!("ffmpeg could not make the test media");
}

/// What a compositor on this GPU would advertise: AB24 in every
/// modifier the driver renders, on the render node's device, whose
/// buffers the kernel names after its driver.
fn feedback(node: &Path, display: &Display) -> Feedback {
    let device = std::fs::metadata(node).unwrap().rdev();
    let pairs = display
        .render_modifiers(Fourcc::ABGR8888)
        .unwrap()
        .into_iter()
        .filter(|m| !m.external_only)
        .map(|m| FormatPair {
            fourcc: AB24,
            modifier: m.modifier.0,
        })
        .collect();
    Feedback {
        interface_version: 4,
        main_device: device,
        main_exporter: frame::channel::main_exporter(device),
        tranches: vec![Tranche {
            target_device: device,
            pairs,
        }],
    }
}

/// A sink that passes each frame to the test.
struct ToTest {
    feedback: Feedback,
    tx: mpsc::Sender<(ValidatedFrame<OwnedFd>, FrameRelease)>,
}

impl FrameSink for ToTest {
    fn feedback(&self) -> Feedback {
        self.feedback.clone()
    }
    fn size(&self) -> Size {
        Size {
            width: W,
            height: H,
        }
    }
    fn frame(&mut self, frame: ValidatedFrame<OwnedFd>, release: FrameRelease) {
        let _ = self.tx.send((frame, release));
    }
}

/// The player's events on a channel that can be waited on with a
/// deadline.
fn forward(events: async_channel::Receiver<PlayerEvent>) -> mpsc::Receiver<PlayerEvent> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(event) = events.recv_blocking() {
            if tx.send(event).is_err() {
                break;
            }
        }
    });
    rx
}

fn next(events: &mpsc::Receiver<PlayerEvent>, deadline: Instant) -> PlayerEvent {
    let left = deadline.saturating_duration_since(Instant::now());
    events.recv_timeout(left).expect("an event in time")
}

/// A private runtime folder and the helper's options under the real
/// sandbox, granted the GPU of `node`.
fn options(root: &Path, node: &Path) -> HelperOptions {
    let runtime = root.join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    let gpu = Gpu::for_render_node(node).expect("an NVIDIA render node");
    HelperOptions::new(&runtime, HelperGrants::new(gpu)).sandbox(Sandbox::Auto)
}

fn helper() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_helper"))
}

/// The centre of each quadrant, row 0 first.
fn quadrants(px: &[u8]) -> Vec<[u8; 3]> {
    [
        (W / 4, H / 4),
        (3 * W / 4, H / 4),
        (W / 4, 3 * H / 4),
        (3 * W / 4, 3 * H / 4),
    ]
    .iter()
    .map(|&(x, y)| {
        let i = ((y * W + x) * 4) as usize;
        [px[i], px[i + 1], px[i + 2]]
    })
    .collect()
}

fn is_quad(samples: &[[u8; 3]]) -> bool {
    let want = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]];
    samples
        .iter()
        .zip(want)
        .all(|(got, want)| (0..3).all(|c| (i32::from(got[c]) - want[c]).abs() <= 12))
}

/// Imports a frame on the test's own context and reads it back.
fn read_back(display: &Display, frame: &ValidatedFrame<OwnedFd>) -> Vec<u8> {
    let context = display.create_context().unwrap();
    let layout = BufferLayout {
        width: u32::try_from(frame.width()).unwrap(),
        height: u32::try_from(frame.height()).unwrap(),
        fourcc: Fourcc(frame.fourcc()),
        modifier: Modifier(frame.modifier()),
        planes: frame
            .planes()
            .iter()
            .map(|p| PlaneLayout {
                offset: p.offset(),
                stride: p.stride(),
            })
            .collect(),
    };
    let fds = frame
        .planes()
        .iter()
        .map(|p| p.fd().as_fd().try_clone_to_owned().unwrap())
        .collect();
    render::read_back(&context, layout, fds).unwrap()
}

#[test]
#[ignore = "needs an NVIDIA GPU, ffmpeg and libmpv"]
fn gpu_the_helper_plays_in_the_sandbox_and_its_frames_pass_the_apps_checks() {
    let node = node();
    let root = tempfile::tempdir().unwrap();
    let clip = media(root.path());
    let display = Display::open(&node).unwrap();
    let (tx, frames) = mpsc::channel();
    let feedback = feedback(&node, &display);
    assert_eq!(feedback.main_exporter.as_deref(), Some("drm"));
    let launch = HelperLaunch::new(helper(), options(root.path(), &node));
    let player = HelperPlayer::new(
        launch,
        move || {
            Box::new(ToTest {
                feedback: feedback.clone(),
                tx: tx.clone(),
            })
        },
        None,
    )
    .unwrap();
    let events = forward(player.events());
    let media = Media::new(
        Location::file(&clip).unwrap(),
        Container::Matroska,
        "Quadrants",
    )
    .unwrap();
    let load = player.open(media).unwrap();

    // Frames: every one through the frame crate's session before here.
    let deadline = Instant::now() + WAIT;
    let mut seen = 0;
    let mut matched = 0;
    let mut format = None;
    while seen < 90 {
        let left = deadline.saturating_duration_since(Instant::now());
        let (frame, release) = frames
            .recv_timeout(left)
            .unwrap_or_else(|e| panic!("frame {seen} from the helper: {e}"));
        seen += 1;
        assert_eq!((frame.width(), frame.height()), (640, 360));
        assert_eq!(frame.fourcc(), AB24);
        assert_eq!(frame.planes().len(), 1);
        // The helper sends a frame once its fence has signalled.
        assert!(is_readable(&frame), "frame {seen} not readable");
        // It carries its target time on CLOCK_MONOTONIC, near now: the
        // helper renders up to it. Missing (0), or mpv's clock taken for
        // microseconds, it would be clamped to the earliest time asked.
        let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let now =
            u64::try_from(t.tv_sec).unwrap() * 1_000_000_000 + u64::try_from(t.tv_nsec).unwrap();
        let earliest = now - 500_000_000;
        let at = frame.present_at(earliest);
        if seen > 10 {
            assert!(
                at > earliest && at < now + 500_000_000,
                "frame {seen}: shown at {at}, now {now}"
            );
        }
        format = Some((frame.fourcc(), frame.modifier()));
        // The first frames may be black, before the first decoded one.
        if seen >= 10 && seen % 10 == 0 && is_quad(&quadrants(&read_back(&display, &frame))) {
            matched += 1;
        }
        release.release();
    }
    assert!(matched >= 5, "{matched} of 8 frames read back as the clip");

    // The start-up report: where the picture goes, and the decoder.
    let mut output = None;
    let mut hwdec = None;
    while output.is_none() || hwdec.is_none() {
        assert!(Instant::now() < deadline, "no report: {output:?} {hwdec:?}");
        match next(&events, deadline) {
            PlayerEvent::Output(o) => output = Some(o),
            PlayerEvent::Decoder { load: l, hwdec: h } => {
                assert_eq!(l, load);
                hwdec = Some(h);
            }
            _ => {}
        }
    }
    let (fourcc, modifier) = format.unwrap();
    assert_eq!(
        output,
        Some(VideoOutput::Helper {
            render_node: node.clone(),
            fourcc,
            modifier
        })
    );
    assert_eq!(
        hwdec,
        Some(Some("nvdec".to_owned())),
        "NVDEC in the sandbox"
    );

    // Quitting closes the IPC socket: the helper exits on its own,
    // before it would be killed.
    player.quit().unwrap();
    let exited = loop {
        assert!(Instant::now() < deadline, "no exit");
        if let PlayerEvent::Exited {
            requested, killed, ..
        } = next(&events, deadline)
        {
            break (requested, killed);
        }
    };
    assert_eq!(exited, (true, false), "the helper had to be killed");
    player.shutdown();
}

#[test]
#[ignore = "needs an NVIDIA GPU and libmpv"]
fn gpu_the_helper_exits_when_its_frame_socket_closes() {
    let node = node();
    let root = tempfile::tempdir().unwrap();
    let launch = HelperLaunch::new(helper(), options(root.path(), &node));
    let (helper, _notices, greeted) = HelperMpv::spawn(&launch, &Access::new()).unwrap();
    // It answered the hello: its GPU and its core are up.
    assert_eq!(
        greeted.hello(),
        &ToApp::Hello {
            version: frame::wire::VERSION,
            pool_slots: 4
        }
    );
    assert!(helper.exit().is_none());
    // Its IPC socket (fd 0) is close-on-exec, and the security flags
    // were read back over it all the same (`spawn` checks them).
    let fdinfo = std::fs::read_to_string(format!("/proc/{}/fdinfo/0", helper.pid())).unwrap();
    let flags = fdinfo
        .lines()
        .find_map(|l| l.strip_prefix("flags:"))
        .map(|f| u32::from_str_radix(f.trim(), 8).unwrap())
        .unwrap();
    assert_ne!(
        flags & 0o2_000_000,
        0,
        "fd 0 is not close-on-exec: {fdinfo}"
    );
    // The IPC socket stays open; only the frame socket closes.
    drop(greeted);
    let deadline = Instant::now() + Duration::from_secs(5);
    let exit = loop {
        if let Some(exit) = helper.exit() {
            break exit;
        }
        assert!(Instant::now() < deadline, "the helper kept running");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(exit.clean(), "{exit:?}");
    assert!(!exit.killed);
}
