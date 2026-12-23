// SPDX-FileCopyrightText: 2026 The Teno contributors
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
use crate::format::{AllowList, FormatModifier, Fourcc, Modifier, Strategy};
use crate::frame::{BufferLayout, PoolConfig};
use crate::options::{ConfigPolicy, OptionSet};
use crate::pool::BufferPool;
use crate::slots::Generation;

const W: u32 = 1920;
const H: u32 = 1080;

fn node() -> PathBuf {
    let node = PathBuf::from(
        std::env::var("RENDER_TEST_NODE").unwrap_or_else(|_| "/dev/dri/renderD128".into()),
    );
    // The owner's iGPU must never get these buffers (S5 rules).
    assert_ne!(node, Path::new("/dev/dri/renderD129"), "not on the iGPU");
    node
}

/// Generates the quadrant file once.
fn media() -> PathBuf {
    let dir = std::env::temp_dir().join("render-gpu-tests");
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("quad-1080p30.mkv");
    if out.exists() {
        return out;
    }
    let tmp = dir.join("quad-1080p30.part.mkv");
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
            std::fs::rename(&tmp, &out).unwrap();
            return out;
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
    let err = BufferPool::new(
        &ctx,
        Some(&gbm),
        PoolConfig::new(W, H, 3).unwrap(),
        &allow,
        Generation(1),
    )
    .unwrap_err();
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
    let mut pool = BufferPool::new(&ctx, Some(&gbm), config, &allow, Generation(1)).unwrap();
    if let Some(s) = strategy(pool.layout()) {
        drop(pool);
        pool = BufferPool::with_strategies(
            &ctx,
            Some(&gbm),
            config,
            &allow,
            Generation(2),
            vec![s.clone()],
        )
        .unwrap();
        assert_eq!(pool.strategy(), &s);
    }
    assert_eq!(pool.buffers().len(), 3);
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
    let mut rc = RenderContext::new(&mpv, &ctx, params).unwrap();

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
    let mut hwdec = None;
    while !(checked && hwdec.is_some()) {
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
        rc.render(pool.target(slot).unwrap(), RenderOptions::default())
            .unwrap();
        let fence = ctx.fence().unwrap();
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
        assert_eq!(frame.sequence, frames);
        assert_eq!(frame.buffer.slot, slot);
        assert_eq!(fd_kind(frame.fence.as_fd()), "anon_inode:sync_file");
        wait_fence(&frame.fence);
        if frames == 10 {
            // The consumer's view: only the fds and the layout.
            let imported =
                RenderTarget::import(&ctx2, frame.buffer.layout.clone(), dup(&frame.buffer.fds))
                    .unwrap();
            let theirs = imported.read_rgba().unwrap();
            drop(frame);
            let ours = pool.target(slot).unwrap().read_rgba().unwrap();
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
            pool.release(Generation(99), slot).unwrap(),
            crate::slots::Release::Stale
        );
        pool.release(pool.generation(), slot).unwrap();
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
    // Almost every fence was still pending right after the flush: real
    // GPU fences, not signalled stubs.
    assert!(
        pending_at_dup * 2 > frames,
        "{pending_at_dup} of {frames} pending"
    );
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
fn gpu_a_target_of_another_context_is_refused() {
    let display = Display::open(&node()).unwrap();
    let ctx: Context = display.create_context().unwrap();
    let other = display.create_context().unwrap();
    let target = RenderTarget::export(&other, 64, 64, Fourcc::ABGR8888).unwrap();
    let options = OptionSet::for_helper(["--ao=null"], &ConfigPolicy::Isolated).unwrap();
    let mpv = Mpv::new(&options).unwrap();
    let mut rc = RenderContext::new(&mpv, &ctx, RenderParams::default()).unwrap();
    let err = rc.render(&target, RenderOptions::default()).unwrap_err();
    assert!(matches!(err, crate::Error::Buffer(_)), "{err}");
}
