// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which EGL device is the GPU of a DRM render node.
//!
//! `eglQueryDevicesEXT` lists devices with the DRM node they belong to:
//! the render node (`EGL_DRM_RENDER_NODE_FILE_EXT`) where the driver
//! gives it, else the primary node (`EGL_DRM_DEVICE_FILE_EXT`). Both name
//! the same PCI device, so devices are matched by the canonical
//! `/sys/class/drm/<node>/device` path, not by the node's name.
//!
//! With glvnd one GPU can be listed more than once: S5a saw Mesa list the
//! NVIDIA card too and then fail `eglInitialize` on it. So this returns
//! every match in EGL's order, and the caller takes the first that
//! initialises.
//!
//! Rejected: matching the node's `st_rdev`. A render node and its primary
//! node have different device numbers, so it misses drivers that only
//! give the primary node.

use std::path::{Path, PathBuf};

/// The DRM nodes EGL gave for one device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceNodes {
    /// `EGL_DRM_RENDER_NODE_FILE_EXT`, if the driver has it.
    pub render_node: Option<String>,
    /// `EGL_DRM_DEVICE_FILE_EXT`, if the driver has it.
    pub device_file: Option<String>,
}

/// The canonical sysfs path of the PCI (or platform) device a DRM node
/// belongs to.
#[must_use]
pub fn sysfs_device(node: &Path) -> Option<PathBuf> {
    device_under(Path::new("/sys/class/drm"), node)
}

/// [`sysfs_device`] with the class folder given.
fn device_under(class: &Path, node: &Path) -> Option<PathBuf> {
    let name = node.file_name()?.to_str()?;
    std::fs::canonicalize(class.join(name).join("device")).ok()
}

/// The indices of the devices that are the GPU `wanted` (a device path
/// from `resolve`), in their order, each once. `resolve` maps a node to
/// its device ([`sysfs_device`] outside tests).
pub fn matching_devices(
    devices: &[DeviceNodes],
    wanted: &Path,
    resolve: impl Fn(&Path) -> Option<PathBuf>,
) -> Vec<usize> {
    devices
        .iter()
        .enumerate()
        .filter(|(_, d)| {
            [&d.render_node, &d.device_file]
                .into_iter()
                .flatten()
                .filter(|s| !s.is_empty())
                .any(|s| resolve(Path::new(s)).as_deref() == Some(wanted))
        })
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nodes(render: Option<&str>, device: Option<&str>) -> DeviceNodes {
        DeviceNodes {
            render_node: render.map(str::to_owned),
            device_file: device.map(str::to_owned),
        }
    }

    /// renderD128 and card1 are the NVIDIA GPU, renderD129 and card0 the
    /// Intel one, as on the machine S5a ran on.
    fn resolve(p: &Path) -> Option<PathBuf> {
        let pci = match p.file_name()?.to_str()? {
            "renderD128" | "card1" => "0000:01:00.0",
            "renderD129" | "card0" => "0000:00:02.0",
            _ => return None,
        };
        Some(PathBuf::from(format!("/sys/devices/pci/{pci}")))
    }

    #[test]
    fn every_listing_of_the_gpu_matches_in_order() {
        let devices = [
            nodes(Some("/dev/dri/renderD129"), Some("/dev/dri/card0")),
            // glvnd: NVIDIA's own library, render node only.
            nodes(Some("/dev/dri/renderD128"), None),
            // Mesa listing the NVIDIA card, primary node only.
            nodes(None, Some("/dev/dri/card1")),
            // A software device with no node.
            nodes(None, None),
        ];
        let nvidia = PathBuf::from("/sys/devices/pci/0000:01:00.0");
        assert_eq!(matching_devices(&devices, &nvidia, resolve), vec![1, 2]);
        let intel = PathBuf::from("/sys/devices/pci/0000:00:02.0");
        assert_eq!(matching_devices(&devices, &intel, resolve), vec![0]);
    }

    #[test]
    fn empty_and_unknown_nodes_never_match() {
        let devices = [nodes(Some(""), Some("/dev/dri/renderD200"))];
        let nvidia = PathBuf::from("/sys/devices/pci/0000:01:00.0");
        assert_eq!(
            matching_devices(&devices, &nvidia, resolve),
            Vec::<usize>::new()
        );
        // Not even a wanted path that an unknown node would resolve to.
        assert_eq!(
            matching_devices(&devices, Path::new(""), |_| None),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn a_node_resolves_through_its_class_link() {
        // As sysfs lays it out: class/drm/<node>/device -> the PCI device.
        let root = tempfile::tempdir().unwrap();
        let pci = root.path().join("devices/pci0000:00/0000:01:00.0");
        let class = root.path().join("class/drm");
        std::fs::create_dir_all(&pci).unwrap();
        for node in ["renderD128", "card1"] {
            std::fs::create_dir_all(class.join(node)).unwrap();
            std::os::unix::fs::symlink(&pci, class.join(node).join("device")).unwrap();
        }
        let want = std::fs::canonicalize(&pci).unwrap();
        assert_eq!(
            device_under(&class, Path::new("/dev/dri/renderD128")),
            Some(want.clone())
        );
        assert_eq!(
            device_under(&class, Path::new("/dev/dri/card1")),
            Some(want)
        );
        assert_eq!(device_under(&class, Path::new("/dev/dri/renderD129")), None);
    }

    #[test]
    fn a_node_without_a_name_has_no_device() {
        assert_eq!(sysfs_device(Path::new("/")), None);
        assert_eq!(sysfs_device(Path::new("/dev/dri/no-such-node")), None);
    }
}
