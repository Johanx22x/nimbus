// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! One GPU, found from its render node: what the helper profile grants
//! of `/dev` and `/sys` (ADR 0031, "Helper profile"; spike S5c).
//!
//! The lookup reads sysfs and procfs only: the render node's PCI
//! device (`/sys/class/drm/<node>/device`), the kernel driver bound to
//! it (that device's `driver` link), and for NVIDIA the device minor of
//! its `/dev/nvidia<N>` node (`/proc/driver/nvidia/gpus/<pci>/
//! information`). No device is opened.
//!
//! Only NVIDIA's proprietary driver is accepted, because only it was
//! measured (S5c): the render node, `nvidiactl`, `nvidia<N>` and
//! `nvidia-uvm` (CUDA, for NVDEC), and in sysfs the PCI device and the
//! `nvidia` and `nvidia_uvm` modules. Mesa drivers (`i915`, `xe`,
//! `amdgpu`, ...) are refused with [`GpuError::Unsupported`] rather than
//! given a guessed list: a guess that was never run would show up as a
//! helper that cannot start or decodes in software, which is what the
//! refusal gives anyway, but without saying why; and Nimbus has the
//! window profile to fall back on. A driver is added once a run like
//! S5c's has measured what it needs.

use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

#[cfg(test)]
#[path = "gpu_fake.rs"]
pub(crate) mod fake;
#[cfg(test)]
#[path = "gpu_tests.rs"]
mod tests;

/// The most read of a procfs information file.
const INFO_LIMIT: u64 = 64 * 1024;

/// NVIDIA's `/dev/nvidia<N>` minors: 254 is `nvidia-modeset`, 255
/// `nvidiactl`.
const NVIDIA_MAX_MINOR: u32 = 253;

/// The kernel driver of a GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Driver {
    /// NVIDIA's proprietary driver (`nvidia`).
    Nvidia,
}

/// Why a render node cannot be granted.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GpuError {
    /// Not a path of the form `/dev/dri/renderD<N>`, or a link.
    #[error("not a DRM render node")]
    NotARenderNode,
    /// The node or its device could not be looked up.
    #[error("the render node's device could not be found")]
    NoDevice(#[source] io::Error),
    /// The device is not a PCI device.
    #[error("the render node is not a PCI device")]
    NotPci,
    /// No kernel driver is bound to the device.
    #[error("the render node has no driver")]
    NoDriver,
    /// A driver whose needs have not been measured.
    #[error("the {0} driver is not supported by the helper's sandbox")]
    Unsupported(String),
    /// NVIDIA's information file did not give a device minor.
    #[error("the NVIDIA device number could not be read")]
    NoNvidiaMinor,
}

/// One GPU's paths, as the helper profile grants them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gpu {
    render_node: PathBuf,
    pci_device: PathBuf,
    driver: Driver,
    /// `/dev` entries besides the render node.
    nodes: Vec<PathBuf>,
    /// sysfs paths besides the PCI device and `/sys/class/drm`.
    sys: Vec<PathBuf>,
}

/// Where `/dev`, `/sys` and `/proc` are: the system's, or a test's
/// fake tree.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Roots<'a> {
    pub(crate) dev: &'a Path,
    pub(crate) sys: &'a Path,
    pub(crate) proc: &'a Path,
}

impl Roots<'static> {
    fn system() -> Self {
        Self {
            dev: Path::new("/dev"),
            sys: Path::new("/sys"),
            proc: Path::new("/proc"),
        }
    }
}

impl Gpu {
    /// The GPU of `node` (`/dev/dri/renderD128`): normally the
    /// compositor's main device, from its dmabuf feedback.
    ///
    /// # Errors
    ///
    /// [`GpuError`]; [`GpuError::Unsupported`] for every driver but
    /// NVIDIA's.
    pub fn for_render_node(node: &Path) -> Result<Self, GpuError> {
        Self::look_up(node, Roots::system())
    }

    /// [`Gpu::for_render_node`] in `roots`.
    pub(crate) fn look_up(node: &Path, roots: Roots<'_>) -> Result<Self, GpuError> {
        let name = node
            .file_name()
            .and_then(OsStr::to_str)
            .filter(|n| is_render_name(n))
            .ok_or(GpuError::NotARenderNode)?;
        if node.parent() != Some(roots.dev.join("dri").as_path()) {
            return Err(GpuError::NotARenderNode);
        }
        let meta = std::fs::symlink_metadata(node).map_err(GpuError::NoDevice)?;
        if meta.file_type().is_symlink() {
            return Err(GpuError::NotARenderNode);
        }
        let pci_device =
            std::fs::canonicalize(roots.sys.join("class/drm").join(name).join("device"))
                .map_err(GpuError::NoDevice)?;
        let address = pci_device
            .file_name()
            .and_then(OsStr::to_str)
            .filter(|a| is_pci_address(a))
            .filter(|_| pci_device.starts_with(roots.sys.join("devices")))
            .ok_or(GpuError::NotPci)?
            .to_owned();
        let driver = std::fs::read_link(pci_device.join("driver"))
            .ok()
            .and_then(|link| link.file_name().map(|n| n.to_string_lossy().into_owned()))
            .ok_or(GpuError::NoDriver)?;
        match driver.as_str() {
            "nvidia" => {
                let info = roots
                    .proc
                    .join("driver/nvidia/gpus")
                    .join(&address)
                    .join("information");
                let minor = read_limited(&info)
                    .ok()
                    .and_then(|text| nvidia_minor(&text))
                    .ok_or(GpuError::NoNvidiaMinor)?;
                Ok(Self {
                    render_node: node.to_path_buf(),
                    nodes: vec![
                        roots.dev.join("nvidiactl"),
                        roots.dev.join(format!("nvidia{minor}")),
                        roots.dev.join("nvidia-uvm"),
                    ],
                    sys: vec![
                        roots.sys.join("module/nvidia"),
                        roots.sys.join("module/nvidia_uvm"),
                    ],
                    pci_device,
                    driver: Driver::Nvidia,
                })
            }
            _ => Err(GpuError::Unsupported(driver)),
        }
    }

    /// The render node.
    #[must_use]
    pub fn render_node(&self) -> &Path {
        &self.render_node
    }

    /// The PCI device's sysfs folder (canonical).
    #[must_use]
    pub fn pci_device(&self) -> &Path {
        &self.pci_device
    }

    /// The kernel driver.
    #[must_use]
    pub fn driver(&self) -> Driver {
        self.driver
    }

    /// The devices to open: the render node and the driver's own.
    pub(crate) fn devices(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.render_node.as_path()).chain(self.nodes.iter().map(PathBuf::as_path))
    }

    /// The sysfs paths to read: the PCI device and the driver's own.
    pub(crate) fn sys_paths(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.pci_device.as_path()).chain(self.sys.iter().map(PathBuf::as_path))
    }
}

/// `renderD` and a number of at most three digits.
fn is_render_name(name: &str) -> bool {
    name.strip_prefix("renderD")
        .is_some_and(|n| (1..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A PCI address: `dddd:bb:dd.f`, hexadecimal.
fn is_pci_address(s: &str) -> bool {
    let b = s.as_bytes();
    let hex = |range: std::ops::Range<usize>| b[range].iter().all(u8::is_ascii_hexdigit);
    b.len() == 12
        && b[4] == b':'
        && b[7] == b':'
        && b[10] == b'.'
        && hex(0..4)
        && hex(5..7)
        && hex(8..10)
        && b[11].is_ascii_digit()
}

/// The `Device Minor:` line of NVIDIA's information file.
fn nvidia_minor(text: &str) -> Option<u32> {
    text.lines()
        .find_map(|line| line.strip_prefix("Device Minor:"))
        .and_then(|n| n.trim().parse().ok())
        .filter(|&n| n <= NVIDIA_MAX_MINOR)
}

fn read_limited(path: &Path) -> io::Result<String> {
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(INFO_LIMIT)
        .read_to_string(&mut text)?;
    Ok(text)
}
