// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Tests on a real GPU, ignored by default: CI has neither a GPU nor the
//! driver. Run by hand, on the NVIDIA render node only:
//!
//! ```sh
//! cargo nextest run -p render --run-ignored only
//! ```
//!
//! `RENDER_TEST_NODE` picks another render node (default
//! `/dev/dri/renderD128`). The test media is generated with ffmpeg
//! (`hevc_nvenc`, falling back to `libx265`) into `$TMPDIR/render-gpu-tests`
//! the first time: four solid quadrants, red, green / blue, white, BT.709
//! limited range, so a read-back can check colours and which row is the
//! top. No window system is touched.

use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags};

use super::{
    Context, Display, Event, GbmDevice, Mpv, RenderContext, RenderOptions, RenderParams,
    RenderTarget,
};
use crate::device::sysfs_device;
use crate::format::{AllowList, FormatModifier, Fourcc, Modifier, Strategy};
use crate::frame::{BufferLayout, PoolConfig};
use crate::options::{ConfigPolicy, OptionSet};
use crate::pool::BufferPool;
use crate::slots::{Generation, Release, Sequence, SlotError};

const W: u32 = 1920;
const H: u32 = 1080;

fn node() -> PathBuf {
    let node = PathBuf::from(
        std::env::var("RENDER_TEST_NODE").unwrap_or_else(|_| "/dev/dri/renderD128".into()),
    );
    assert!(!is_the_igpu(&node), "{} is the iGPU", node.display());
    node
}

/// The owner's Intel iGPU must never get these buffers (S5 rules), under
/// any name: a link (`/dev/dri/by-path/...`), its primary node, or
/// another node of the same PCI device.
fn is_the_igpu(node: &Path) -> bool {
    let igpu = Path::new("/dev/dri/renderD129");
    let canonical = |p: &Path| std::fs::canonicalize(p).ok();
    let same_node = canonical(node).is_some() && canonical(node) == canonical(igpu);
    let same_gpu = sysfs_device(node).is_some() && sysfs_device(node) == sysfs_device(igpu);
    // Unresolvable: refuse, it cannot be shown not to be the iGPU.
    canonical(node).is_none() || same_node || same_gpu
}

/// Generates the quadrant file once.
fn media() -> PathBuf {
    let dir = std::env::temp_dir().join("render-gpu-tests");
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("quad-1080p30.mkv");
    if out.exists() {
        return out;
    }
    // Tests run in parallel processes: each writes its own file, and the
    // first rename wins.
    let tmp = dir.join(format!("quad-1080p30.{}.part.mkv", std::process::id()));
    let colour = |c: &str| format!("color=c={c}:s=960x540:r=30:d=2");
    for encoder in [
        ["-c:v", "hevc_nvenc", "-cq", "20"],
        ["-c:v", "libx265", "-crf", "16"],
    ] {
        let status = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(["-f", "lavfi", "-i", &colour("0xff0000")])
            .args(["-f", "lavfi", "-i", &colour("0x00ff00")])
            .args(["-f", "lavfi", "-i", &colour("0x0000ff")])
            .args(["-f", "lavfi", "-i", &colour("0xffffff")])
            .args([
                "-filter_complex",
                "[0][1][2][3]xstack=inputs=4:layout=0_0|w0_0|0_h0|w0_h0,\
                 scale=out_color_matrix=bt709:out_range=tv,format=yuv420p",
            ])
            .args([
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
                "-colorspace",
                "bt709",
            ])
            .args(["-color_range", "tv", "-g", "30"])
            .args(encoder)
            .arg(&tmp)
            .status()
            .expect("ffmpeg runs");
        if status.success() {
            let renamed = std::fs::rename(&tmp, &out);
            let _ = std::fs::remove_file(&tmp);
            if renamed.is_ok() || out.exists() {
                return out;
            }
            renamed.unwrap();
        }
    }
    panic!("ffmpeg could not make the test media");
}

fn fd_kind(fd: BorrowedFd<'_>) -> String {
    std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))
        .unwrap()
        .display()
        .to_string()
}

/// Whether an fd has `FD_CLOEXEC`, from `/proc/self/fdinfo` (the
/// `flags` line, octal, with `O_CLOEXEC` = `02000000`).
fn is_cloexec(fd: BorrowedFd<'_>) -> bool {
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", fd.as_raw_fd())).unwrap();
    let flags = info
        .lines()
        .find_map(|l| l.strip_prefix("flags:"))
        .map(|v| u32::from_str_radix(v.trim(), 8).unwrap())
        .unwrap();
    flags & 0o2_000_000 != 0
}

/// Every plane fd of the pool is close-on-exec: the helper may start
/// processes (mpv does), which must not inherit the buffers.
fn check_cloexec(pool: &BufferPool) {
    for b in pool.buffers() {
        for fd in &b.fds {
            assert!(is_cloexec(*fd), "a dmabuf fd is close-on-exec");
        }
    }
}

fn wait_fence(fence: &OwnedFd) {
    let mut fds = [PollFd::new(fence, PollFlags::IN)];
    let five = rustix::event::Timespec {
        tv_sec: 5,
        tv_nsec: 0,
    };
    assert_eq!(
        rustix::event::poll(&mut fds, Some(&five)).unwrap(),
        1,
        "the fence signals"
    );
}

fn dup(fds: &[BorrowedFd<'_>]) -> Vec<OwnedFd> {
    fds.iter()
        .map(|f| f.try_clone_to_owned().unwrap())
        .collect()
}

/// Every pair the driver renders, so the export is on the list.
fn renderable(display: &Display, fourcc: Fourcc) -> AllowList {
    AllowList::new(
        display
            .render_modifiers(fourcc)
            .unwrap()
            .into_iter()
            .filter(|m| !m.external_only)
            .map(|m| FormatModifier {
                fourcc,
                modifier: m.modifier,
            }),
    )
}

/// The centre of each quadrant: top-left, top-right, bottom-left,
/// bottom-right, row 0 being the top.
fn quadrants(px: &[u8], w: u32, h: u32) -> Vec<[u8; 3]> {
    [
        (w / 4, h / 4),
        (3 * w / 4, h / 4),
        (w / 4, 3 * h / 4),
        (3 * w / 4, 3 * h / 4),
    ]
    .iter()
    .map(|&(x, y)| {
        let i = ((y * w + x) * 4) as usize;
        [px[i], px[i + 1], px[i + 2]]
    })
    .collect()
}

fn assert_quad(samples: &[[u8; 3]]) {
    let want = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]];
    for (got, want) in samples.iter().zip(want) {
        for c in 0..3 {
            assert!(
                (i32::from(got[c]) - want[c]).abs() <= 12,
                "quadrants {samples:?}, want red, green / blue, white"
            );
        }
    }
}

fn check_layout(layout: &BufferLayout, fds: &[BorrowedFd<'_>]) {
    assert_eq!((layout.width, layout.height), (W, H));
    assert_eq!(layout.fourcc, Fourcc::ABGR8888);
    assert_eq!(layout.planes.len(), fds.len());
    let p = layout.planes[0];
    assert!(p.stride >= W * 4, "stride {}", p.stride);
    for fd in fds {
        assert!(fd_kind(*fd).starts_with("/dmabuf:"), "{}", fd_kind(*fd));
        let size = rustix::fs::seek(fd, rustix::fs::SeekFrom::End(0)).unwrap();
        assert!(size >= u64::from(p.offset) + u64::from(p.stride) * u64::from(H));
    }
}

#[test]
#[ignore = "needs the NVIDIA GPU; see the module docs"]
fn gpu_a_second_display_on_the_same_gpu_is_refused() {
    let display = Display::open(&node()).unwrap();
    let err = Display::open(&node()).unwrap_err();
    assert!(matches!(err, crate::Error::AlreadyOpen(_)), "{err}");
    drop(display);
    // Closed, it opens again.
    Display::open(&node()).unwrap();
}

#[test]
#[ignore = "needs the NVIDIA GPU; see the module docs"]
fn gpu_linear_is_never_rendered_where_the_driver_only_samples_it() {
    let display = Display::open(&node()).unwrap();
    let mods = display.render_modifiers(Fourcc::ABGR8888).unwrap();
    let linear = mods.iter().find(|m| m.modifier == Modifier::LINEAR);
    if !linear.is_some_and(|m| m.external_only) {
        eprintln!("this driver renders LINEAR; nothing to check");
        return;
    }
    let ctx = display.create_context().unwrap();
    let gbm = GbmDevice::open(&node()).unwrap();
    let allow = AllowList::new([FormatModifier {
        fourcc: Fourcc::ABGR8888,
        modifier: Modifier::LINEAR,
    }]);
    let err =
        BufferPool::new(&ctx, Some(&gbm), PoolConfig::new(W, H, 3).unwrap(), &allow).unwrap_err();
    // Only the export was tried, and its tiled layout was refused.
    match err {
        crate::Error::NoFormat(why) => assert_eq!(why.len(), 1, "{why:?}"),
        e => panic!("{e}"),
    }
}

/// Plays the quadrant file through the whole stack and checks it: what
/// libmpv rendered into the pool, read back in a second EGL context from
/// the exported dmabuf, is the picture; the fence is a real `sync_file`;
/// decoding is NVDEC.
#[allow(clippy::too_many_lines)] // One scenario, start to end.
fn play_and_read_back(strategy: fn(&BufferLayout) -> Option<Strategy>) {
    let media = media();
    let node = node();
    let display = Display::open(&node).unwrap();
    let ctx = display.create_context().unwrap();
    assert!(
        ctx.renderer().unwrap().contains("NVIDIA"),
        "{}",
        ctx.renderer().unwrap()
    );
    let gbm = GbmDevice::open(&node).unwrap();
    let allow = renderable(&display, Fourcc::ABGR8888);
    let config = PoolConfig::new(W, H, 3).unwrap();
    let mut pool = BufferPool::new(&ctx, Some(&gbm), config, &allow).unwrap();
    let first_generation = pool.generation();
    if let Some(s) = strategy(pool.layout()) {
        drop(pool);
        pool =
            BufferPool::with_strategies(&ctx, Some(&gbm), config, &allow, vec![s.clone()]).unwrap();
        assert_eq!(pool.strategy(), &s);
        // A new pool, a new generation, chosen by the pool.
        assert_ne!(pool.generation(), first_generation);
    }
    check_cloexec(&pool);
    assert_eq!(pool.buffers().len(), 3);
    // Nothing is acquired yet: no target to render into.
    assert!(matches!(
        pool.target(crate::slots::SlotId(0)),
        Err(crate::Error::Slot(SlotError::NotRendering(_)))
    ));
    for b in pool.buffers() {
        check_layout(b.layout, &b.fds);
    }

    let flags = [
        "--hwdec=auto-safe",
        "--ao=null",
        "--keep-open=yes",
        "--scripts-clr",
        "--terminal=no",
        "--vo=null",
    ];
    let options = OptionSet::for_helper(flags, &ConfigPolicy::Isolated).unwrap();
    let mut mpv = Mpv::new(&options).unwrap();
    let params = RenderParams {
        advanced_control: true,
        drm_render_fd: None,
    };
    let mut rc = RenderContext::new(&mpv.core(), &ctx, params).unwrap();
    let clock = mpv.core();

    // The core thread: load, then read hwdec-current once decoding runs.
    // The render thread never calls into the core (advanced control).
    let stop = Arc::new(AtomicBool::new(false));
    let (hwdec_tx, hwdec_rx) = mpsc::channel();
    let waker = mpv.waker();
    let core = {
        let stop = Arc::clone(&stop);
        let media = media.to_str().unwrap().to_owned();
        std::thread::spawn(move || {
            mpv.command(&["loadfile", &media]).unwrap();
            let mut restarted = None;
            let mut sent = false;
            while !stop.load(Ordering::Relaxed) {
                match mpv.wait_event(Some(Duration::from_millis(50))) {
                    Some(Event::PlaybackRestart) => restarted = Some(Instant::now()),
                    Some(Event::Shutdown) => break,
                    Some(Event::EndFile { reason, error }) => {
                        panic!("end of file: {reason} {error}")
                    }
                    _ => {}
                }
                if let (Some(t), false) = (restarted, sent) {
                    let h = mpv.get_property("hwdec-current").unwrap();
                    if h.as_deref().is_some_and(|h| !h.is_empty() && h != "no")
                        || t.elapsed() > Duration::from_secs(3)
                    {
                        hwdec_tx.send(h).unwrap();
                        sent = true;
                    }
                }
            }
            mpv
        })
    };

    let ctx2 = display.create_context().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut frames = 0u64;
    let mut checked = false;
    let mut pending_at_dup = 0;
    let mut timed = 0;
    let mut hwdec = None;
    while !(checked && hwdec.is_some() && frames >= 30) {
        assert!(
            Instant::now() < deadline,
            "frames {frames}, checked {checked}, hwdec {hwdec:?}"
        );
        if hwdec.is_none() {
            hwdec = hwdec_rx.try_recv().ok();
        }
        if !rc.signal().wait(Some(Duration::from_millis(100))).unwrap() {
            continue;
        }
        if !rc.update().unwrap().frame {
            continue;
        }
        let slot = pool
            .acquire()
            .expect("every frame is released before the next");
        let info = rc.next_frame_info().unwrap();
        // The target time is on the nanosecond clock, within a second of
        // now: read as the microseconds render.h documents, it would be
        // ~1000x off (spike S5e).
        if let Some(target) = info.and_then(|i| i.target_time_ns) {
            let now = clock.clock_ns();
            assert!(
                (target - now).abs() < 1_000_000_000,
                "target {target} ns, clock {now} ns"
            );
            timed += 1;
        }
        rc.render(pool.target(slot).unwrap(), RenderOptions::default())
            .unwrap();
        // GL reads are ordered after the render in the same context.
        let ours = (frames == 9).then(|| pool.target(slot).unwrap().read_rgba().unwrap());
        let fence = ctx.fence().unwrap();
        assert!(is_cloexec(fence.as_fd()), "the fence is close-on-exec");
        {
            let mut pf = [PollFd::new(&fence, PollFlags::IN)];
            let zero = rustix::event::Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            if rustix::event::poll(&mut pf, Some(&zero)).unwrap() == 0 {
                pending_at_dup += 1;
            }
        }
        let frame = pool.submit(slot, fence, info).unwrap();
        frames += 1;
        assert_eq!(frame.sequence, Sequence(frames));
        let sequence = frame.sequence;
        assert_eq!(frame.buffer.slot, slot);
        assert_eq!(fd_kind(frame.fence.as_fd()), "anon_inode:sync_file");
        wait_fence(&frame.fence);
        if let Some(ours) = ours {
            // The consumer's view: only the fds and the layout.
            let imported =
                RenderTarget::import(&ctx2, frame.buffer.layout.clone(), dup(&frame.buffer.fds))
                    .unwrap();
            let theirs = imported.read_rgba().unwrap();
            drop(frame);
            // A presented buffer is not handed out for rendering.
            assert!(matches!(
                pool.target(slot),
                Err(crate::Error::Slot(SlotError::NotRendering(_)))
            ));
            assert!(
                theirs == ours,
                "the importer reads what the producer rendered"
            );
            assert_quad(&quadrants(&theirs, W, H));
            checked = true;
        } else {
            drop(frame);
        }
        assert_eq!(
            pool.release(Generation(u32::MAX), slot, sequence).unwrap(),
            Release::Stale
        );
        assert_eq!(
            pool.release(pool.generation(), slot, sequence).unwrap(),
            Release::Freed
        );
        rc.report_swap();
    }
    stop.store(true, Ordering::Relaxed);
    waker.wake();
    let mpv = core.join().unwrap();
    assert_eq!(
        hwdec.unwrap().as_deref(),
        Some("nvdec"),
        "zero-copy NVDEC (S5a finding 1)"
    );
    // Some fences were still pending right after the flush: real GPU
    // fences, not signalled stubs. How many depends on the GPU's clocks
    // and load (5 to 15 of 30 in one hour on the same machine), so one is
    // the bar: a stub fence is never pending.
    assert!(pending_at_dup > 0, "{pending_at_dup} of {frames} pending");
    assert!(timed > 0, "no frame had a target time");
    // Teardown order is the types' job: render context, then the core.
    drop(rc);
    drop(mpv);
    drop(pool);
}

#[test]
#[ignore = "needs the NVIDIA GPU; see the module docs"]
fn gpu_exported_pool_plays_reads_back_and_decodes_with_nvdec() {
    play_and_read_back(|_| None);
}

#[test]
#[ignore = "needs the NVIDIA GPU; see the module docs"]
fn gpu_gbm_pool_plays_and_reads_back_too() {
    play_and_read_back(|l| {
        Some(Strategy::Allocate {
            fourcc: l.fourcc,
            modifiers: vec![l.modifier],
        })
    });
}

#[test]
#[ignore = "needs the NVIDIA GPU; see the module docs"]
fn gpu_a_gbm_device_on_another_gpu_is_refused() {
    let display = Display::open(&node()).unwrap();
    let ctx = display.create_context().unwrap();
    let mut gbm = GbmDevice::open(&node()).unwrap();
    assert_eq!(gbm.device(), display.device());
    let allow = renderable(&display, Fourcc::ABGR8888);
    let config = PoolConfig::new(64, 64, 3).unwrap();
    BufferPool::new(&ctx, Some(&gbm), config, &allow).unwrap();
    // As if it were opened on another GPU (never the iGPU for real).
    gbm.device = PathBuf::from("/sys/devices/pci0000:00/0000:00:02.0");
    let err = BufferPool::new(&ctx, Some(&gbm), config, &allow).unwrap_err();
    assert!(matches!(err, crate::Error::GpuMismatch { .. }), "{err}");
}

#[test]
fn the_igpu_is_refused_under_any_name() {
    assert!(is_the_igpu(Path::new("/dev/dri/renderD129")));
    assert!(is_the_igpu(Path::new("/dev/dri/../dri/renderD129")));
    assert!(is_the_igpu(Path::new("/dev/dri/no-such-node")));
    if Path::new("/dev/dri/renderD128").exists() && Path::new("/dev/dri/renderD129").exists() {
        assert!(!is_the_igpu(Path::new("/dev/dri/renderD128")));
    }
    if let Ok(entries) = std::fs::read_dir("/dev/dri/by-path") {
        for e in entries.flatten() {
            if std::fs::canonicalize(e.path()).ok().as_deref()
                == Some(Path::new("/dev/dri/renderD129"))
            {
                assert!(is_the_igpu(&e.path()), "{}", e.path().display());
            }
        }
    }
}

#[test]
#[ignore = "needs the NVIDIA GPU; see the module docs"]
fn gpu_a_target_of_another_context_is_refused() {
    let display = Display::open(&node()).unwrap();
    let ctx: Context = display.create_context().unwrap();
    let other = display.create_context().unwrap();
    let target = RenderTarget::export(&other, 64, 64, Fourcc::ABGR8888).unwrap();
    let options = OptionSet::for_helper(["--ao=null"], &ConfigPolicy::Isolated).unwrap();
    let mpv = Mpv::new(&options).unwrap();
    let mut rc = RenderContext::new(&mpv.core(), &ctx, RenderParams::default()).unwrap();
    let err = rc.render(&target, RenderOptions::default()).unwrap_err();
    assert!(matches!(err, crate::Error::Buffer(_)), "{err}");
}
