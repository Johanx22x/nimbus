// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Property tests for the wire parser and the validator.
//!
//! Properties: parsing and validating never panic, and every buffer the
//! validator accepts satisfies an independent statement of the
//! protocol's (and smithay's) preconditions, written here from the spec
//! without calling into the validator's helpers.
//!
//! The number of cases comes from `PROPTEST_CASES` (default 256); the
//! spike's numbers were taken with `PROPTEST_CASES=200000`.

use proptest::prelude::*;
use s5d_dmabuf_validate::validate::{
    self, AB24, AB30, DMA_BUF_MAGIC, FdFacts, Feedback, I915_X_TILED, I915_Y_TILED, MOD_INVALID,
    MOD_LINEAR, Policy, Tranche, ValidBuffer, XB24,
};
use s5d_dmabuf_validate::wire::{self, FrameMsg, LEN, MAX_PLANES, WirePlane};

const NV: u64 = 0x0300_0000_00e0_8014;
const NV_H0: u64 = 0x0300_0000_0060_6010;
const MAIN: u64 = 0xe280;

/// Independent oracle: what must hold for `add` x n + `create` to raise
/// no protocol error, per linux-dmabuf-v1 v4+ and smithay's checks.
fn protocol_ok(v: &ValidBuffer, fds: &[FdFacts], fb: &Feedback) -> Result<(), String> {
    if v.width < 1 || v.height < 1 {
        return Err("non-positive dimensions".into());
    }
    if v.planes.is_empty() || v.planes.len() > MAX_PLANES {
        return Err("plane count".into());
    }
    // AB24 & co. have exactly one plane: more is `incomplete` per spec.
    if v.planes.len() != 1 {
        return Err("plane count for format".into());
    }
    if v.modifier == MOD_INVALID {
        return Err("implicit modifier".into());
    }
    let advertised = fb
        .tranches
        .iter()
        .any(|t| t.target_device == fb.main_device && t.pairs.contains(&(v.fourcc, v.modifier)));
    if !advertised {
        return Err("pair not advertised (invalid_format since v4)".into());
    }
    let h = v.height as u64;
    for p in &v.planes {
        let fd = fds.get(p.fd_index).ok_or("fd index")?;
        if fd.fs_magic != DMA_BUF_MAGIC {
            return Err("not a dmabuf".into());
        }
        let size = fd.seek_end.ok_or("no size")?;
        let (off, stride) = (p.offset as u64, p.stride as u64);
        // smithay: stride * height + offset computed in u32.
        let end = off + stride * h;
        if end > u32::MAX as u64 {
            return Err("u32 overflow".into());
        }
        if off > size || off + stride > size || end > size {
            return Err("out_of_bounds".into());
        }
        if stride < v.width as u64 * 4 {
            return Err("stride below a row".into());
        }
    }
    Ok(())
}

fn feedback() -> impl Strategy<Value = Feedback> {
    let pair = (
        prop::sample::select(vec![AB24, XB24, AB30, 0x2020_3843, 0x2020_2020]),
        prop::sample::select(vec![
            MOD_LINEAR,
            NV,
            NV_H0,
            I915_X_TILED,
            I915_Y_TILED,
            MOD_INVALID,
        ]),
    );
    (
        prop_oneof![9 => 4u32..=6, 1 => 0u32..4],
        prop::bool::weighted(0.8),
        prop::collection::vec(
            (
                prop::sample::select(vec![MAIN, 0xe281]),
                prop::collection::vec(pair, 0..12),
            ),
            0..3,
        ),
    )
        .prop_map(|(interface_version, with_real, tranches)| {
            let mut tranches: Vec<Tranche> = tranches
                .into_iter()
                .map(|(target_device, pairs)| Tranche {
                    target_device,
                    flags: 0,
                    pairs,
                })
                .collect();
            if with_real {
                tranches.extend(real_feedback().tranches);
            }
            Feedback {
                interface_version,
                main_device: MAIN,
                tranches,
            }
        })
}

fn edge_u32() -> impl Strategy<Value = u32> {
    prop_oneof![
        Just(0u32),
        Just(1),
        Just(4),
        Just(64),
        Just(1080),
        Just(2160),
        Just(3840),
        Just(7680),
        Just(15360),
        Just(15424),
        Just(0x7fff_ffff),
        Just(0x8000_0000),
        Just(u32::MAX),
        0u32..20000,
        any::<u32>(),
    ]
}

fn fd_facts() -> impl Strategy<Value = FdFacts> {
    (
        prop::sample::select(vec![0u32, 0o100000]),
        prop_oneof![9 => Just(DMA_BUF_MAGIC), 1 => Just(0x0102_1994u64)],
        prop_oneof![
            Just(None),
            Just(Some(33_423_360u64)),
            Just(Some(33_177_600)),
            Just(Some(4096)),
            Just(Some(0)),
            Just(Some(u64::MAX)),
            any::<u64>().prop_map(Some),
        ],
    )
        .prop_map(|(file_type, fs_magic, seek_end)| FdFacts {
            file_type,
            fs_magic,
            seek_end,
        })
}

fn frame_msg() -> impl Strategy<Value = FrameMsg> {
    (
        0u32..5,
        edge_u32(),
        edge_u32(),
        prop::sample::select(vec![AB24, XB24, AB30, 0x2020_3843, 0]),
        prop_oneof![
            prop::sample::select(vec![
                MOD_LINEAR,
                NV,
                NV_H0,
                I915_X_TILED,
                I915_Y_TILED,
                MOD_INVALID
            ]),
            any::<u64>(),
            // NVIDIA vendor with random low bits.
            any::<u64>().prop_map(|x| (0x03u64 << 56) | (x & 0x00ff_ffff_ffff_ffff)),
        ],
        prop_oneof![8 => Just(1u32), 2 => 1u32..=4],
        prop::array::uniform4((edge_u32(), edge_u32())),
    )
        .prop_map(|(slot, width, height, fourcc, modifier, n_planes, pl)| {
            let mut planes = [WirePlane::default(); MAX_PLANES];
            for (i, (o, s)) in pl.into_iter().enumerate() {
                if i < n_planes as usize {
                    planes[i] = WirePlane {
                        offset: o,
                        stride: s,
                    };
                }
            }
            FrameMsg {
                slot,
                width,
                height,
                fourcc,
                modifier,
                n_planes,
                planes,
            }
        })
}

fn policy() -> impl Strategy<Value = Policy> {
    (
        prop::sample::select(vec![8192u32, u32::MAX, 0]),
        prop::option::of((edge_u32(), edge_u32())),
    )
        .prop_map(|(max, expected_size)| Policy {
            max_width: max,
            max_height: max,
            pool_slots: 4,
            expected_size,
        })
}

proptest! {
    #[test]
    fn parse_never_panics(bytes in prop::collection::vec(any::<u8>(), 0..200)) {
        let _ = wire::parse(&bytes);
    }

    #[test]
    fn parse_mutated_valid(msg in frame_msg(), flips in prop::collection::vec((0..LEN, any::<u8>()), 0..4)) {
        let mut b = wire::encode(&msg);
        prop_assert_eq!(wire::parse(&b), Ok(msg));
        for (at, x) in flips {
            b[at] ^= x;
        }
        if let Ok(m) = wire::parse(&b) {
            // Whatever parses re-encodes to the same bytes: one meaning per byte.
            prop_assert_eq!(wire::encode(&m), b);
        }
    }
}

#[derive(Clone, Debug)]
enum Mutation {
    Width(u32),
    Height(u32),
    Offset(u32),
    Stride(u32),
    Modifier(u64),
    Fourcc(u32),
    Slot(u32),
    Size(Option<u64>),
    Grow(u32),
}

fn mutation() -> impl Strategy<Value = Mutation> {
    prop_oneof![
        edge_u32().prop_map(Mutation::Width),
        edge_u32().prop_map(Mutation::Height),
        edge_u32().prop_map(Mutation::Offset),
        edge_u32().prop_map(Mutation::Stride),
        prop_oneof![
            prop::sample::select(vec![MOD_LINEAR, NV, NV_H0, I915_X_TILED, MOD_INVALID]),
            any::<u64>().prop_map(|x| (0x03u64 << 56) | (x & 0x00ff_ffff_ffff_ffff)),
        ]
        .prop_map(Mutation::Modifier),
        prop::sample::select(vec![AB24, XB24, AB30, 0]).prop_map(Mutation::Fourcc),
        (0u32..6).prop_map(Mutation::Slot),
        prop::option::of(any::<u64>()).prop_map(Mutation::Size),
        (0u32..300_000).prop_map(Mutation::Grow),
    ]
}

/// A real buffer (S5a/S5d) with 0..3 fields replaced by edge values:
/// most inputs land right at the validator's boundaries.
fn near_valid() -> impl Strategy<Value = (FrameMsg, Vec<FdFacts>, bool, Feedback, Policy)> {
    let templates = vec![
        (one_plane(3840, 2160, NV, 0, 15360), 33_423_360u64),
        (one_plane(1920, 1080, NV, 0, 7680), 8_847_360),
        (one_plane(3840, 2160, MOD_LINEAR, 0, 15360), 33_177_600),
        (one_plane(32, 32, MOD_LINEAR, 0, 128), 4096),
    ];
    (
        prop::sample::select(templates),
        prop::collection::vec(mutation(), 0..3),
    )
        .prop_map(|((mut m, mut size), muts)| {
            let mut sz = Some(size);
            for mu in muts {
                match mu {
                    Mutation::Width(v) => m.width = v,
                    Mutation::Height(v) => m.height = v,
                    Mutation::Offset(v) => m.planes[0].offset = v,
                    Mutation::Stride(v) => m.planes[0].stride = v,
                    Mutation::Modifier(v) => m.modifier = v,
                    Mutation::Fourcc(v) => m.fourcc = v,
                    Mutation::Slot(v) => m.slot = v,
                    Mutation::Size(v) => sz = v,
                    Mutation::Grow(v) => {
                        size += u64::from(v);
                        sz = Some(size);
                    }
                }
            }
            let fd = FdFacts {
                file_type: 0,
                fs_magic: DMA_BUF_MAGIC,
                seek_end: sz,
            };
            (m, vec![fd], false, real_feedback(), Policy::default())
        })
}

/// The validator property, run by hand so the test can also count how
/// many inputs were accepted: a property over accepted inputs that
/// accepts nothing would pass vacuously.
#[test]
fn accepted_inputs_meet_protocol_preconditions() {
    use proptest::test_runner::{Config, TestRunner};
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(256u32);
    let stats = RefCell::new(BTreeMap::<String, u64>::new());
    let mut runner = TestRunner::new(Config {
        cases,
        failure_persistence: None,
        ..Config::default()
    });
    let random = (
        frame_msg(),
        prop::bool::weighted(0.05),
        feedback(),
        policy(),
    )
        .prop_flat_map(|(msg, truncated, fb, pol)| {
            let n = msg.n_planes as usize;
            let fds = prop_oneof![
                9 => prop::collection::vec(fd_facts(), n..=n),
                1 => prop::collection::vec(fd_facts(), 0..5),
            ];
            (Just(msg), fds, Just(truncated), Just(fb), Just(pol))
        });
    let strategy = prop_oneof![1 => random, 3 => near_valid()];
    runner
        .run(&strategy, |(msg, fds, truncated, fb, pol)| {
            let r = validate::validate(&msg, &fds, truncated, &fb, &pol);
            let key = match &r {
                Ok(_) => "accepted".to_string(),
                Err(e) => format!("{e:?}")
                    .split([' ', '('])
                    .next()
                    .unwrap()
                    .to_string(),
            };
            *stats.borrow_mut().entry(key).or_default() += 1;
            if let Ok(v) = r {
                prop_assert!(!truncated);
                prop_assert_eq!(fds.len(), v.planes.len());
                prop_assert!(fb.interface_version >= 4);
                if let Err(e) = protocol_ok(&v, &fds, &fb) {
                    return Err(TestCaseError::fail(format!(
                        "accepted but {e}: {v:?} {fds:?}"
                    )));
                }
            }
            Ok(())
        })
        .unwrap();
    let stats = stats.into_inner();
    let total: u64 = stats.values().sum();
    let accepted = stats.get("accepted").copied().unwrap_or(0);
    eprintln!("{total} inputs: {stats:?}");
    assert!(
        accepted * 200 >= total,
        "fewer than 0.5 % accepted: the property is nearly vacuous"
    );
}

fn real_feedback() -> Feedback {
    Feedback {
        interface_version: 5,
        main_device: MAIN,
        tranches: vec![Tranche {
            target_device: MAIN,
            flags: 0,
            pairs: vec![(AB24, MOD_LINEAR), (AB24, NV), (AB24, NV_H0), (AB30, NV)],
        }],
    }
}

fn one_plane(width: u32, height: u32, modifier: u64, offset: u32, stride: u32) -> FrameMsg {
    let mut planes = [WirePlane::default(); MAX_PLANES];
    planes[0] = WirePlane { offset, stride };
    FrameMsg {
        slot: 0,
        width,
        height,
        fourcc: AB24,
        modifier,
        n_planes: 1,
        planes,
    }
}

fn dmabuf(size: u64) -> FdFacts {
    FdFacts {
        file_type: 0,
        fs_magic: DMA_BUF_MAGIC,
        seek_end: Some(size),
    }
}

#[test]
fn real_buffers_from_s5a_and_s5d() {
    let fb = real_feedback();
    let pol = Policy::default();
    // NVIDIA 4K block-linear as GBM/EGL export gives it.
    let ok = validate::validate(
        &one_plane(3840, 2160, NV, 0, 15360),
        &[dmabuf(33_423_360)],
        false,
        &fb,
        &pol,
    );
    assert!(ok.is_ok(), "{ok:?}");
    // Exactly stride*height bytes is too small for block-linear (rows pad to 128).
    let r = validate::validate(
        &one_plane(3840, 2160, NV, 0, 15360),
        &[dmabuf(33_177_600)],
        false,
        &fb,
        &pol,
    );
    assert!(
        matches!(r, Err(validate::Reject::OutOfBounds { .. })),
        "{r:?}"
    );
    // ...but fine for LINEAR.
    let r = validate::validate(
        &one_plane(3840, 2160, MOD_LINEAR, 0, 15360),
        &[dmabuf(33_177_600)],
        false,
        &fb,
        &pol,
    );
    assert!(r.is_ok(), "{r:?}");
    // Intel X-tiled: not advertised by this compositor.
    let r = validate::validate(
        &one_plane(3840, 2160, I915_X_TILED, 0, 15360),
        &[dmabuf(33_554_432)],
        false,
        &fb,
        &pol,
    );
    assert!(
        matches!(r, Err(validate::Reject::NotAdvertised { .. })),
        "{r:?}"
    );
    // A memfd is not a dmabuf.
    let memfd = FdFacts {
        file_type: 0o100000,
        fs_magic: 0x0102_1994,
        seek_end: Some(33_177_600),
    };
    let r = validate::validate(
        &one_plane(3840, 2160, MOD_LINEAR, 0, 15360),
        &[memfd],
        false,
        &fb,
        &pol,
    );
    assert!(
        matches!(r, Err(validate::Reject::NotDmabuf { .. })),
        "{r:?}"
    );
}
