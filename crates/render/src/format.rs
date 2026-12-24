// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which buffer format and modifier the pool renders into.
//!
//! The caller (in the end Nimbus, from the compositor's
//! `zwp_linux_dmabuf_feedback_v1`) supplies an ordered allow-list of
//! format and modifier pairs. S5a found that a buffer is only usable on
//! the GPU that rendered it unless it is LINEAR, and that NVIDIA cannot
//! render into LINEAR at all, so the pool must never guess: it renders
//! only into a pair that is on the list.
//!
//! [`strategies`] turns the list and what the driver can render into an
//! ordered list of ways to allocate. For each format, in the list's
//! order:
//!
//! 1. **Export**: a GL texture whose memory is exported with
//!    `EGL_MESA_image_dma_buf_export`. The driver picks the modifier (its
//!    best tiling); the result is kept only if that pair is on the list
//!    ([`AllowList::accepts`]).
//! 2. **Allocate**: a GBM buffer created with the modifiers that are both
//!    on the list and renderable by the driver, then imported as the
//!    texture. LINEAR is only among them when the driver lists it as not
//!    external-only, which is "only when the driver allows it": NVIDIA
//!    lists LINEAR for sampling only.
//!
//! Rejected alternatives:
//! - *GBM first*: one more library call per buffer and a modifier the
//!   driver did not prefer, for the same result in the common case
//!   (S5a: on NVIDIA both give the same block-linear modifier).
//! - *Always LINEAR*: impossible on NVIDIA, and ~50 % more GPU time on
//!   the Intel iGPU (S5a).
//! - *Implicit modifiers* (`DRM_FORMAT_MOD_INVALID`): the frame message
//!   must carry the exact layout so that Nimbus can validate it before
//!   importing; an implicit layout cannot be validated, so the allow-list
//!   drops it.

use std::fmt;

/// A DRM fourcc format code, as in `drm_fourcc.h`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fourcc(pub u32);

impl Fourcc {
    /// `DRM_FORMAT_ABGR8888` (`AB24`): what a `GL_RGBA8` texture exports
    /// as on both drivers S5a tried.
    pub const ABGR8888: Self = Self::from_code(*b"AB24");
    /// `DRM_FORMAT_ABGR2101010` (`AB30`): what a `GL_RGB10_A2` texture
    /// exports as (S5a finding 7).
    pub const ABGR2101010: Self = Self::from_code(*b"AB30");

    /// The fourcc from its four characters.
    #[must_use]
    pub const fn from_code(code: [u8; 4]) -> Self {
        Self(u32::from_le_bytes(code))
    }

    /// The GL internal format that renders into this fourcc, if the pool
    /// supports it.
    #[must_use]
    pub fn gl_internal_format(self) -> Option<u32> {
        // GL_RGBA8 and GL_RGB10_A2 from glcorearb.h.
        match self {
            Self::ABGR8888 => Some(0x8058),
            Self::ABGR2101010 => Some(0x8059),
            _ => None,
        }
    }
}

impl fmt::Debug for Fourcc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bytes = self.0.to_le_bytes();
        if bytes.iter().all(u8::is_ascii_graphic) {
            // Checked ASCII just above: one byte is one char.
            let s: String = bytes.iter().map(|&b| char::from(b)).collect();
            write!(f, "{s}")
        } else {
            write!(f, "{:#010x}", self.0)
        }
    }
}

/// A DRM format modifier, as in `drm_fourcc.h`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Modifier(pub u64);

impl Modifier {
    /// `DRM_FORMAT_MOD_LINEAR`: rows one after the other.
    pub const LINEAR: Self = Self(0);
    /// `DRM_FORMAT_MOD_INVALID`: "the driver's implicit layout".
    pub const INVALID: Self = Self(0x00ff_ffff_ffff_ffff);
}

impl fmt::Debug for Modifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#018x}", self.0)
    }
}

/// One format and modifier pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FormatModifier {
    /// The format.
    pub fourcc: Fourcc,
    /// Its memory layout.
    pub modifier: Modifier,
}

/// The pairs the consumer can import, most preferred first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowList {
    entries: Vec<FormatModifier>,
}

impl AllowList {
    /// Keeps the given order, drops repeats and drops
    /// [`Modifier::INVALID`] (see the module docs).
    #[must_use]
    pub fn new(pairs: impl IntoIterator<Item = FormatModifier>) -> Self {
        let mut entries: Vec<FormatModifier> = Vec::new();
        for pair in pairs {
            if pair.modifier != Modifier::INVALID && !entries.contains(&pair) {
                entries.push(pair);
            }
        }
        Self { entries }
    }

    /// The pairs, most preferred first.
    #[must_use]
    pub fn entries(&self) -> &[FormatModifier] {
        &self.entries
    }

    /// Whether a buffer in this format and layout may be handed out.
    #[must_use]
    pub fn accepts(&self, fourcc: Fourcc, modifier: Modifier) -> bool {
        self.entries.contains(&FormatModifier { fourcc, modifier })
    }

    /// The formats on the list, in order, each once.
    fn formats(&self) -> Vec<Fourcc> {
        let mut out: Vec<Fourcc> = Vec::new();
        for e in &self.entries {
            if !out.contains(&e.fourcc) {
                out.push(e.fourcc);
            }
        }
        out
    }
}

/// A modifier the driver can import for a format, from
/// `eglQueryDmaBufModifiersEXT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriverModifier {
    /// The modifier.
    pub modifier: Modifier,
    /// Only usable as `GL_TEXTURE_EXTERNAL_OES`: can be sampled, not
    /// rendered into.
    pub external_only: bool,
}

/// One way to allocate the pool's buffers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Strategy {
    /// Export a GL texture of this format; keep it only if the driver's
    /// modifier is on the list.
    Export {
        /// The format asked for.
        fourcc: Fourcc,
    },
    /// Allocate with GBM, letting it pick among these modifiers.
    Allocate {
        /// The format asked for.
        fourcc: Fourcc,
        /// On the list and renderable, in the list's order.
        modifiers: Vec<Modifier>,
    },
}

/// The ways to allocate, most preferred first (see the module docs).
///
/// `renderable` gives the modifiers the driver lists for a format.
/// Formats the pool cannot render into ([`Fourcc::gl_internal_format`])
/// are skipped. An empty result means nothing on the list can be
/// rendered here.
pub fn strategies(
    allow: &AllowList,
    mut renderable: impl FnMut(Fourcc) -> Vec<DriverModifier>,
) -> Vec<Strategy> {
    let mut out = Vec::new();
    for fourcc in allow.formats() {
        if fourcc.gl_internal_format().is_none() {
            continue;
        }
        out.push(Strategy::Export { fourcc });
        let driver = renderable(fourcc);
        let modifiers: Vec<Modifier> = allow
            .entries
            .iter()
            .filter(|e| e.fourcc == fourcc)
            .map(|e| e.modifier)
            .filter(|m| driver.iter().any(|d| d.modifier == *m && !d.external_only))
            .collect();
        if !modifiers.is_empty() {
            out.push(Strategy::Allocate { fourcc, modifiers });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::{any, prop_assert, proptest};

    const NV_BLOCK: Modifier = Modifier(0x0300_0000_00e0_8014);
    const X_TILED: Modifier = Modifier(0x0100_0000_0000_0001);

    fn pair(fourcc: Fourcc, modifier: Modifier) -> FormatModifier {
        FormatModifier { fourcc, modifier }
    }

    fn renders(m: Modifier) -> DriverModifier {
        DriverModifier {
            modifier: m,
            external_only: false,
        }
    }

    fn samples_only(m: Modifier) -> DriverModifier {
        DriverModifier {
            modifier: m,
            external_only: true,
        }
    }

    #[test]
    fn fourcc_codes_match_drm_fourcc_h() {
        // DRM_FORMAT_ABGR8888 = fourcc_code('A', 'B', '2', '4').
        assert_eq!(Fourcc::ABGR8888.0, 0x3432_4241);
        assert_eq!(Fourcc::ABGR2101010.0, 0x3033_4241);
        assert_eq!(format!("{:?}", Fourcc::ABGR8888), "AB24");
        assert_eq!(format!("{:?}", Fourcc(1)), "0x00000001");
        assert_eq!(format!("{NV_BLOCK:?}"), "0x0300000000e08014");
    }

    #[test]
    fn only_the_two_rgb_formats_render() {
        assert_eq!(Fourcc::ABGR8888.gl_internal_format(), Some(0x8058));
        assert_eq!(Fourcc::ABGR2101010.gl_internal_format(), Some(0x8059));
        assert_eq!(Fourcc::from_code(*b"NV12").gl_internal_format(), None);
    }

    #[test]
    fn the_list_keeps_order_and_drops_repeats_and_implicit_layouts() {
        let a = pair(Fourcc::ABGR8888, NV_BLOCK);
        let b = pair(Fourcc::ABGR8888, Modifier::LINEAR);
        let list = AllowList::new([a, pair(Fourcc::ABGR8888, Modifier::INVALID), b, a]);
        assert_eq!(list.entries(), &[a, b]);
        assert!(list.accepts(Fourcc::ABGR8888, NV_BLOCK));
        assert!(!list.accepts(Fourcc::ABGR8888, Modifier::INVALID));
        assert!(!list.accepts(Fourcc::ABGR2101010, NV_BLOCK));
    }

    #[test]
    fn nvidia_exports_first_and_never_allocates_linear_it_cannot_render() {
        // S5a: NVIDIA lists LINEAR AB24 as external only.
        let list = AllowList::new([
            pair(Fourcc::ABGR8888, Modifier::LINEAR),
            pair(Fourcc::ABGR8888, NV_BLOCK),
        ]);
        let got = strategies(&list, |_| {
            vec![samples_only(Modifier::LINEAR), renders(NV_BLOCK)]
        });
        assert_eq!(
            got,
            vec![
                Strategy::Export {
                    fourcc: Fourcc::ABGR8888
                },
                Strategy::Allocate {
                    fourcc: Fourcc::ABGR8888,
                    modifiers: vec![NV_BLOCK],
                },
            ]
        );
    }

    #[test]
    fn linear_is_allocated_when_the_driver_renders_it() {
        // An Intel iGPU feeding an NVIDIA compositor: only LINEAR crosses.
        let list = AllowList::new([pair(Fourcc::ABGR8888, Modifier::LINEAR)]);
        let got = strategies(&list, |_| vec![renders(X_TILED), renders(Modifier::LINEAR)]);
        assert_eq!(
            got[1],
            Strategy::Allocate {
                fourcc: Fourcc::ABGR8888,
                modifiers: vec![Modifier::LINEAR],
            }
        );
    }

    #[test]
    fn formats_follow_the_list_and_unrenderable_ones_are_skipped() {
        let list = AllowList::new([
            pair(Fourcc::from_code(*b"NV12"), Modifier::LINEAR),
            pair(Fourcc::ABGR2101010, NV_BLOCK),
            pair(Fourcc::ABGR8888, NV_BLOCK),
        ]);
        let mut asked = Vec::new();
        let got = strategies(&list, |f| {
            asked.push(f);
            vec![]
        });
        assert_eq!(
            got,
            vec![
                Strategy::Export {
                    fourcc: Fourcc::ABGR2101010
                },
                Strategy::Export {
                    fourcc: Fourcc::ABGR8888
                },
            ]
        );
        assert_eq!(asked, vec![Fourcc::ABGR2101010, Fourcc::ABGR8888]);
    }

    #[test]
    fn modifiers_of_other_formats_are_not_mixed_in() {
        let list = AllowList::new([
            pair(Fourcc::ABGR8888, X_TILED),
            pair(Fourcc::ABGR2101010, NV_BLOCK),
        ]);
        let got = strategies(&list, |_| vec![renders(X_TILED), renders(NV_BLOCK)]);
        assert!(got.contains(&Strategy::Allocate {
            fourcc: Fourcc::ABGR8888,
            modifiers: vec![X_TILED],
        }));
        assert!(got.contains(&Strategy::Allocate {
            fourcc: Fourcc::ABGR2101010,
            modifiers: vec![NV_BLOCK],
        }));
    }

    proptest! {
        /// Whatever the list and the driver say, every modifier the pool
        /// may allocate is on the list and renderable.
        #[test]
        fn allocation_stays_inside_the_list_and_the_driver(
            list in proptest::collection::vec((0u32..3, 0u64..4), 0..8),
            driver in proptest::collection::vec((0u64..4, any::<bool>()), 0..6),
        ) {
            let fourccs = [Fourcc::ABGR8888, Fourcc::ABGR2101010, Fourcc::from_code(*b"NV12")];
            let allow = AllowList::new(list.iter().map(|&(f, m)| pair(fourccs[f as usize], Modifier(m))));
            let driver: Vec<DriverModifier> = driver
                .iter()
                .map(|&(m, e)| DriverModifier { modifier: Modifier(m), external_only: e })
                .collect();
            for s in strategies(&allow, |_| driver.clone()) {
                match s {
                    Strategy::Export { fourcc } => prop_assert!(fourcc.gl_internal_format().is_some()),
                    Strategy::Allocate { fourcc, modifiers } => {
                        prop_assert!(!modifiers.is_empty());
                        for m in modifiers {
                            prop_assert!(allow.accepts(fourcc, m));
                            prop_assert!(driver.iter().any(|d| d.modifier == m && !d.external_only));
                        }
                    }
                }
            }
        }
    }
}
