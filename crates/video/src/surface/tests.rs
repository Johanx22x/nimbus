// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::Write as _;
use std::path::Path;

use super::*;

#[test]
fn a_buffer_tag_keeps_its_slot_and_pool() {
    let tag = BufferTag::default();
    tag.0.store(BufferTag::UNSET, Ordering::SeqCst);
    assert_eq!(tag.get(), None, "unset until created names it");
    for (slot, pool) in [(0, 0), (3, 0), (1, 7), (POOL - 1, 1 << 40)] {
        tag.set(Tag { slot, pool });
        assert_eq!(tag.get(), Some(Tag { slot, pool }));
    }
}

#[test]
fn events_for_older_pools_are_not_for_these_buffers() {
    let tag = Tag { slot: 2, pool: 3 };
    assert!(for_current_pool(Some(3), tag));
    assert!(!for_current_pool(Some(4), tag), "destroyed since");
    assert!(!for_current_pool(None, tag), "shut down");
}

#[test]
fn a_device_number_is_read_in_native_order_and_short_ones_pad() {
    let device = rustix::fs::makedev(226, 128);
    assert_eq!(dev_t(&device.to_ne_bytes()), device);
    let mut longer = device.to_ne_bytes().to_vec();
    longer.extend([9, 9]);
    assert_eq!(dev_t(&longer), device);
    let mut short = [0u8; 8];
    short[..4].copy_from_slice(&device.to_ne_bytes()[..4]);
    assert_eq!(dev_t(&device.to_ne_bytes()[..4]), u64::from_ne_bytes(short));
    assert_eq!(dev_t(&[]), 0);
}

fn table(pairs: &[(u32, u64)], extra: &[u8]) -> (OwnedFd, u32) {
    let mut file = tempfile::tempfile().unwrap();
    for (fourcc, modifier) in pairs {
        file.write_all(&fourcc.to_ne_bytes()).unwrap();
        file.write_all(&[0; 4]).unwrap();
        file.write_all(&modifier.to_ne_bytes()).unwrap();
    }
    file.write_all(extra).unwrap();
    let size = u32::try_from(pairs.len() * 16 + extra.len()).unwrap();
    (OwnedFd::from(file), size)
}

#[test]
fn the_format_table_is_read_sixteen_bytes_a_pair() {
    let pairs = [(0x3432_5258, 0), (0x3432_4241, 0x0300_0000_0060_6014)];
    let (fd, size) = table(&pairs, &[1, 2, 3]);
    let read = format_table(fd, size);
    assert_eq!(
        read,
        pairs
            .iter()
            .map(|&(fourcc, modifier)| FormatPair { fourcc, modifier })
            .collect::<Vec<_>>(),
        "a partial pair at the end is left out"
    );
}

#[test]
fn a_short_or_huge_format_table_reads_safely() {
    // Says more than there is: nothing.
    let (fd, _) = table(&[(1, 2)], &[]);
    assert_eq!(format_table(fd, 64), Vec::new());
    // Says more than 64 KiB: only 64 KiB is read.
    let pairs: Vec<(u32, u64)> = (0..5000).map(|i| (i, u64::from(i))).collect();
    let (fd, _) = table(&pairs, &[]);
    let read = format_table(fd, u32::MAX);
    assert_eq!(read.len(), 64 * 1024 / 16);
    assert_eq!(read.last().map(|p| p.fourcc), Some(4095));
}

/// A sysfs tree with one GPU: `card1` (226:1) and `renderD128`
/// (226:128), and a non-DRM device (13:64).
fn sysfs() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let gpu = root.path().join("devices/pci0000:00/0000:01:00.0");
    for name in ["card1", "renderD128", "controlD64"] {
        std::fs::create_dir_all(gpu.join("drm").join(name)).unwrap();
    }
    let chars = root.path().join("dev/char");
    let node = |major_minor: &str, name: &str, device: &Path| {
        let dir = chars.join(major_minor);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("uevent"),
            format!("MAJOR=0\nMINOR=0\nDEVNAME={name}\n"),
        )
        .unwrap();
        std::os::unix::fs::symlink(device, dir.join("device")).unwrap();
    };
    node("226:1", "dri/card1", &gpu);
    node("226:128", "dri/renderD128", &gpu);
    node("13:64", "input/event0", &gpu);
    root
}

#[test]
fn a_render_node_is_itself_and_a_primary_node_resolves_to_its_gpus() {
    let root = sysfs();
    let at = |major, minor| render_node(root.path(), rustix::fs::makedev(major, minor));
    assert_eq!(at(226, 128), Some("/dev/dri/renderD128".into()));
    assert_eq!(at(226, 1), Some("/dev/dri/renderD128".into()));
    assert_eq!(at(13, 64), None, "not a DRM node");
    assert_eq!(at(226, 9), None, "no such device");
}

#[test]
fn a_primary_node_without_a_render_node_has_none() {
    let root = sysfs();
    let gpu = root.path().join("devices/pci0000:00/0000:01:00.0/drm");
    std::fs::remove_dir(gpu.join("renderD128")).unwrap();
    assert_eq!(render_node(root.path(), rustix::fs::makedev(226, 1)), None);
}

#[test]
fn render_names_are_render_d_and_digits() {
    assert!(is_render_name("renderD128"));
    assert!(!is_render_name("renderD"));
    assert!(!is_render_name("renderD12x"));
    assert!(!is_render_name("card0"));
}

#[test]
fn after_shutdown_a_sink_is_inert_and_nothing_is_live() {
    let surface = VideoSurface::without_wayland();
    surface.shutdown();
    assert!(surface.is_shut_down());
    let changes = surface.changes();
    let _sink = surface.sink();
    assert!(!surface.live());
    assert!(changes.try_recv().is_err(), "nothing changed");
    surface.kill_helper();
    assert!(!surface.live());
}

#[test]
fn a_session_starting_and_ending_wakes_the_window() {
    let surface = VideoSurface::without_wayland();
    let changes = surface.changes();
    // No Wayland behind it, but a session still runs its machine.
    let mut ctl = surface.inner.lock();
    let actions = ctl.machine.begin();
    run(&mut ctl, actions);
    drop(ctl);
    assert!(surface.live());
    assert!(changes.try_recv().is_ok(), "a session started");
    let mut ctl = surface.inner.lock();
    let actions = ctl.machine.end();
    run(&mut ctl, actions);
    drop(ctl);
    assert!(changes.try_recv().is_ok(), "it ended");
    assert!(changes.try_recv().is_err());
}

#[test]
fn a_compositor_that_never_answers_cannot_hold_the_attach() {
    // A socket whose far end reads nothing and says nothing.
    let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let conn = Connection::from_socket(ours).unwrap();
    let mut queue = conn.new_event_queue::<State>();
    let mut state = State {
        inner: None,
        collect: Collect::default(),
        globals: Vec::new(),
    };
    let start = Instant::now();
    let deadline = start + Duration::from_millis(200);
    let result = bounded_roundtrip(&conn, &mut queue, &mut state, deadline);
    assert!(matches!(result, Err(AttachError::Timeout)), "{result:?}");
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
}
