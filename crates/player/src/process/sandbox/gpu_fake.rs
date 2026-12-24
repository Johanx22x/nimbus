// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A fake `/dev`, `/sys` and `/proc` with an NVIDIA GPU (`renderD128`,
//! `0000:01:00.0`, device minor 0) and an Intel one (`renderD129`,
//! `0000:00:02.0`, `i915`). Device nodes are empty files.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use super::Roots;

pub(crate) struct Tree {
    _dir: tempfile::TempDir,
    pub(crate) root: PathBuf,
    pub(crate) dev: PathBuf,
    pub(crate) sys: PathBuf,
    pub(crate) proc: PathBuf,
    pub(crate) nvidia_pci: PathBuf,
    pub(crate) intel_pci: PathBuf,
}

impl Tree {
    pub(crate) fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("nimbus-gpu-")
            .tempdir()
            .unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let (dev, sys, proc) = (root.join("dev"), root.join("sys"), root.join("proc"));
        fs::create_dir_all(dev.join("dri")).unwrap();
        for node in [
            "dri/renderD128",
            "dri/renderD129",
            "dri/card0",
            "dri/card1",
            "nvidiactl",
            "nvidia0",
            "nvidia-uvm",
            "nvidia-uvm-tools",
            "nvidia-modeset",
        ] {
            fs::write(dev.join(node), "").unwrap();
        }
        for module in ["nvidia", "nvidia_uvm", "nvidia_modeset", "i915"] {
            fs::create_dir_all(sys.join("module").join(module)).unwrap();
            fs::write(sys.join("module").join(module).join("version"), "1").unwrap();
        }
        let tree = Self {
            nvidia_pci: sys.join("devices/pci0000:00/0000:00:01.0/0000:01:00.0"),
            intel_pci: sys.join("devices/pci0000:00/0000:00:02.0"),
            _dir: dir,
            root,
            dev,
            sys,
            proc,
        };
        tree.node("renderD128", &tree.nvidia_pci, "nvidia");
        tree.node("renderD129", &tree.intel_pci, "i915");
        tree.nvidia_information("Model: \t\t Example GPU\nDevice Minor: \t 0\n");
        tree
    }

    pub(crate) fn roots(&self) -> Roots<'_> {
        Roots {
            dev: &self.dev,
            sys: &self.sys,
            proc: &self.proc,
        }
    }

    /// `/sys/class/drm/<name>/device` pointing at `device`, a folder
    /// whose `driver` link names `driver`.
    pub(crate) fn node(&self, name: &str, device: &Path, driver: &str) {
        fs::create_dir_all(device).unwrap();
        fs::write(device.join("vendor"), "0x0000\n").unwrap();
        let drivers = self.sys.join("bus/pci/drivers").join(driver);
        fs::create_dir_all(&drivers).unwrap();
        let _ = fs::remove_file(device.join("driver"));
        symlink(&drivers, device.join("driver")).unwrap();
        let class = self.sys.join("class/drm").join(name);
        fs::create_dir_all(&class).unwrap();
        symlink(device, class.join("device")).unwrap();
        if !self.dev.join("dri").join(name).exists() {
            fs::write(self.dev.join("dri").join(name), "").unwrap();
        }
    }

    pub(crate) fn nvidia_info_path(&self) -> PathBuf {
        self.proc
            .join("driver/nvidia/gpus/0000:01:00.0/information")
    }

    pub(crate) fn nvidia_information(&self, text: &str) {
        let path = self.nvidia_info_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}
