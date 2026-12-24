// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The GPU lookup against a fake `/dev`, `/sys` and `/proc`.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use super::fake::Tree;
use super::{Driver, Gpu, GpuError, is_pci_address, is_render_name, nvidia_minor};

fn look_up(tree: &Tree, node: &str) -> Result<Gpu, GpuError> {
    Gpu::look_up(&tree.dev.join("dri").join(node), tree.roots())
}

#[test]
fn an_nvidia_render_node_gives_its_nodes_and_sysfs_paths() {
    let tree = Tree::new();
    let gpu = look_up(&tree, "renderD128").unwrap();
    assert_eq!(gpu.driver(), Driver::Nvidia);
    assert_eq!(gpu.render_node(), tree.dev.join("dri/renderD128"));
    assert_eq!(gpu.pci_device(), tree.nvidia_pci);
    let devices: Vec<&Path> = gpu.devices().collect();
    assert_eq!(
        devices,
        [
            tree.dev.join("dri/renderD128"),
            tree.dev.join("nvidiactl"),
            tree.dev.join("nvidia0"),
            tree.dev.join("nvidia-uvm"),
        ]
    );
    let sys: Vec<&Path> = gpu.sys_paths().collect();
    assert_eq!(
        sys,
        [
            tree.nvidia_pci.clone(),
            tree.sys.join("module/nvidia"),
            tree.sys.join("module/nvidia_uvm"),
        ]
    );
}

#[test]
fn the_card_node_is_the_one_of_the_device_minor() {
    let tree = Tree::new();
    tree.nvidia_information("Model: \t\t Example GPU\nDevice Minor: \t 3\nBus Type: \t PCIe\n");
    let gpu = look_up(&tree, "renderD128").unwrap();
    assert!(gpu.devices().any(|d| d == tree.dev.join("nvidia3")));
    assert!(!gpu.devices().any(|d| d == tree.dev.join("nvidia0")));
}

#[test]
fn mesa_drivers_are_refused() {
    let tree = Tree::new();
    match look_up(&tree, "renderD129") {
        Err(GpuError::Unsupported(driver)) => assert_eq!(driver, "i915"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn only_a_render_node_in_dri_is_looked_up() {
    let tree = Tree::new();
    for name in [
        "card1",
        "renderD",
        "renderD12a",
        "renderD1280",
        "controlD64",
    ] {
        fs::write(tree.dev.join("dri").join(name), "").unwrap();
        assert!(
            matches!(look_up(&tree, name), Err(GpuError::NotARenderNode)),
            "{name}"
        );
    }
    // The right name outside `/dev/dri`.
    fs::create_dir_all(tree.dev.join("elsewhere")).unwrap();
    fs::write(tree.dev.join("elsewhere/renderD128"), "").unwrap();
    assert!(matches!(
        Gpu::look_up(&tree.dev.join("elsewhere/renderD128"), tree.roots()),
        Err(GpuError::NotARenderNode)
    ));
    // A link named like a render node.
    fs::remove_file(tree.dev.join("dri/renderD129")).unwrap();
    symlink(
        tree.dev.join("dri/renderD128"),
        tree.dev.join("dri/renderD129"),
    )
    .unwrap();
    assert!(matches!(
        look_up(&tree, "renderD129"),
        Err(GpuError::NotARenderNode)
    ));
}

#[test]
fn a_node_that_is_not_there_has_no_device() {
    let tree = Tree::new();
    assert!(matches!(
        look_up(&tree, "renderD130"),
        Err(GpuError::NoDevice(_))
    ));
    // There, but sysfs does not know it.
    fs::write(tree.dev.join("dri/renderD131"), "").unwrap();
    assert!(matches!(
        look_up(&tree, "renderD131"),
        Err(GpuError::NoDevice(_))
    ));
}

#[test]
fn a_device_that_is_not_pci_is_refused() {
    let tree = Tree::new();
    let platform = tree.sys.join("devices/platform/gpu.0");
    tree.node("renderD132", &platform, "nvidia");
    assert!(matches!(
        look_up(&tree, "renderD132"),
        Err(GpuError::NotPci)
    ));
    // A PCI address, but outside `/sys/devices`.
    let outside = tree.root.join("0000:03:00.0");
    tree.node("renderD133", &outside, "nvidia");
    assert!(matches!(
        look_up(&tree, "renderD133"),
        Err(GpuError::NotPci)
    ));
}

#[test]
fn a_device_without_a_driver_is_refused() {
    let tree = Tree::new();
    fs::remove_file(tree.nvidia_pci.join("driver")).unwrap();
    assert!(matches!(
        look_up(&tree, "renderD128"),
        Err(GpuError::NoDriver)
    ));
}

#[test]
fn nvidia_without_a_device_minor_is_refused() {
    let tree = Tree::new();
    for text in [
        "Model: \t\t Example GPU\n",
        "Device Minor: \t 254\n",
        "Device Minor: \t none\n",
    ] {
        tree.nvidia_information(text);
        assert!(
            matches!(look_up(&tree, "renderD128"), Err(GpuError::NoNvidiaMinor)),
            "{text:?}"
        );
    }
    fs::remove_file(tree.nvidia_info_path()).unwrap();
    assert!(matches!(
        look_up(&tree, "renderD128"),
        Err(GpuError::NoNvidiaMinor)
    ));
}

#[test]
fn the_names_are_checked_exactly() {
    for good in ["renderD128", "renderD1", "renderD999"] {
        assert!(is_render_name(good), "{good}");
    }
    for bad in [
        "renderD",
        "renderD1000",
        "renderD12a",
        "card0",
        "xrenderD128",
    ] {
        assert!(!is_render_name(bad), "{bad}");
    }
    for good in ["0000:01:00.0", "abcd:ef:1f.7"] {
        assert!(is_pci_address(good), "{good}");
    }
    for bad in [
        "0000:01:00",
        "0000:01:00.00",
        "0000-01:00.0",
        "0000:01-00.0",
        "0000:01:00-0",
        "000g:01:00.0",
        "0000:0g:00.0",
        "0000:01:0g.0",
        "0000:01:00.a",
        "gpu.0",
    ] {
        assert!(!is_pci_address(bad), "{bad}");
    }
    assert_eq!(nvidia_minor("Device Minor: \t 0\n"), Some(0));
    assert_eq!(nvidia_minor("IRQ: 1\nDevice Minor:253"), Some(253));
    assert_eq!(nvidia_minor("Device Minor: 254"), None);
    assert_eq!(nvidia_minor("Minor: 1"), None);
}

#[test]
fn a_long_information_file_is_read_up_to_its_limit() {
    let tree = Tree::new();
    let mut text = "x".repeat(60 * 1024);
    text.push_str("\nDevice Minor: \t 2\n");
    tree.nvidia_information(&text);
    let gpu = look_up(&tree, "renderD128").unwrap();
    assert!(gpu.devices().any(|d| d == tree.dev.join("nvidia2")));
}

#[test]
fn a_long_information_file_is_read_only_so_far() {
    let tree = Tree::new();
    let mut text = "x".repeat(70 * 1024);
    text.push_str("\nDevice Minor: \t 0\n");
    tree.nvidia_information(&text);
    assert!(matches!(
        look_up(&tree, "renderD128"),
        Err(GpuError::NoNvidiaMinor)
    ));
}

#[test]
fn the_system_roots_are_the_real_folders() {
    // Nothing to compare on a machine without a GPU: the lookup of a
    // node that cannot exist fails the same way there.
    assert!(matches!(
        Gpu::for_render_node(Path::new("/dev/dri/renderD999")),
        Err(GpuError::NoDevice(_))
    ));
    assert!(matches!(
        Gpu::for_render_node(Path::new("/srv/dri/renderD128")),
        Err(GpuError::NotARenderNode)
    ));
    // This machine's render nodes: NVIDIA's are found with their
    // device node, the others refused by their driver's name.
    let Ok(entries) = fs::read_dir("/dev/dri") else {
        return;
    };
    for node in entries.filter_map(Result::ok).map(|e| e.path()) {
        if !node
            .file_name()
            .is_some_and(|n| is_render_name(&n.to_string_lossy()))
        {
            continue;
        }
        let name = node.file_name().unwrap().to_owned();
        let driver = fs::read_link(
            PathBuf::from("/sys/class/drm")
                .join(&name)
                .join("device/driver"),
        )
        .ok()
        .and_then(|l| l.file_name().map(|n| n.to_string_lossy().into_owned()));
        match (Gpu::for_render_node(&node), driver.as_deref()) {
            (Ok(gpu), Some("nvidia")) => {
                assert_eq!(gpu.driver(), Driver::Nvidia);
                assert!(gpu.pci_device().starts_with("/sys/devices"));
                assert!(gpu.devices().any(|d| d == Path::new("/dev/nvidiactl")));
            }
            (Err(GpuError::Unsupported(d)), Some(want)) => assert_eq!(d, want),
            (got, want) => panic!("{}: {got:?} for {want:?}", node.display()),
        }
    }
}
