// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Property tests for the parsers and the validator, from spike S5d.
//!
//! - The parsers never panic on random bytes, round-trip every message,
//!   and whatever they accept re-encodes byte for byte.
//! - Every frame the validator accepts satisfies an **independent**
//!   statement of `linux-dmabuf-v1`'s and smithay's preconditions,
//!   written here from the spec without calling the validator's helpers.
//!   The run counts how many inputs were accepted and fails below a
//!   floor, so the property cannot pass on nothing.
//!
//! Cases come from `PROPTEST_CASES` (256 by default). S5d ran 2 000 000.

use std::cell::RefCell;
use std::collections::BTreeMap;

use frame::validate::{
    AB24, AB30, DMA_BUF_MAGIC, I915_X_TILED, I915_Y_TILED, MAX_DIMENSION, MAX_FRAME_DURATION,
    MAX_LEAD_NS, MOD_INVALID, MOD_LINEAR, XB24,
};
use frame::wire::{MAX_FORMATS, MAX_MESSAGE_LEN, MAX_PLANES, VERSION};
use frame::{
    ErrorCode, Fate, FdFacts, Feedback, FileId, FormatList, FormatPair, FrameReady, Plane,
    ReceivedFd, Request, Size, ToHelper, ToTeno, Tranche, ValidatedFrame, validate,
};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};

const NV: u64 = 0x0300_0000_00e0_8014;
const NV_H0: u64 = 0x0300_0000_0060_6010;
const MAIN: u64 = 0xe280;

fn cases() -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(256)
}

/// The oracle: what must hold for `add` x n and `create` to raise no
/// protocol error, per linux-dmabuf-v1 v4+ and smithay's checks
/// (docs/spikes/s5d.md, "Where the fatal errors come from"). The planes'
/// fds are their facts, so this also checks that each plane carries the
/// fd that was checked.
fn protocol_ok(v: &ValidatedFrame<FdFacts>, fb: &Feedback, req: &Request) -> Result<(), String> {
    if v.width() < 1 || v.height() < 1 {
        return Err("non-positive dimensions (invalid_dimensions)".into());
    }
    if (i64::from(v.width()), i64::from(v.height()))
        != (i64::from(req.size.width), i64::from(req.size.height))
    {
        return Err("not the requested size (wp_viewport out_of_buffer)".into());
    }
    if v.planes().is_empty() || v.planes().len() > 4 {
        return Err("plane count (plane_idx / incomplete)".into());
    }
    // The allowed formats have exactly one plane: more is `incomplete`.
    if v.planes().len() != 1 {
        return Err("plane count for the format".into());
    }
    if v.modifier() == MOD_INVALID {
        return Err("implicit modifier".into());
    }
    let advertised = fb.tranches.iter().any(|t| {
        t.target_device == fb.main_device
            && t.pairs.contains(&FormatPair {
                fourcc: v.fourcc(),
                modifier: v.modifier(),
            })
    });
    if !advertised {
        return Err("pair not advertised (invalid_format since v4)".into());
    }
    if v.serial() != req.serial {
        return Err("not the request's generation".into());
    }
    if v.slot() >= req.pool_slots.min(4) {
        return Err("slot outside the pool".into());
    }
    let h = u64::try_from(v.height()).map_err(|e| e.to_string())?;
    let w = u64::try_from(v.width()).map_err(|e| e.to_string())?;
    for p in v.planes() {
        let fd = p.fd();
        if fd.fs_magic() != DMA_BUF_MAGIC {
            return Err("not a dmabuf".into());
        }
        // The S5d incident: only the main device's own buffers.
        if fd.exporter().is_none() || fd.exporter() != fb.main_exporter.as_deref() {
            return Err("not exported by the main device's driver".into());
        }
        if fd.id() != Some(p.id()) {
            return Err("not the identity of the fd checked".into());
        }
        let size = fd.size().ok_or("no size")?;
        let (off, stride) = (u64::from(p.offset()), u64::from(p.stride()));
        // smithay: offset + stride * height in u32.
        let end = off + stride * h;
        if end > u64::from(u32::MAX) {
            return Err("u32 overflow (out_of_bounds)".into());
        }
        if off > size || off + stride > size || end > size {
            return Err("out_of_bounds".into());
        }
        if stride < w * 4 {
            return Err("stride below a row".into());
        }
    }
    Ok(())
}

fn pair(fourcc: u32, modifier: u64) -> FormatPair {
    FormatPair { fourcc, modifier }
}

fn real_feedback() -> Feedback {
    Feedback {
        interface_version: 5,
        main_device: MAIN,
        main_exporter: Some("drm".to_owned()),
        tranches: vec![Tranche {
            target_device: MAIN,
            pairs: vec![
                pair(AB24, MOD_LINEAR),
                pair(AB24, NV),
                pair(AB24, NV_H0),
                pair(AB30, NV),
            ],
        }],
    }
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
    )
        .prop_map(|(f, m)| self::pair(f, m));
    (
        prop_oneof![9 => 4u32..=6, 1 => 0u32..4],
        prop::bool::weighted(0.8),
        prop_oneof![
            8 => Just(Some("drm".to_owned())),
            1 => Just(Some("i915".to_owned())),
            1 => Just(None),
        ],
        prop::collection::vec(
            (
                prop::sample::select(vec![MAIN, 0xe281]),
                prop::collection::vec(pair, 0..12),
            ),
            0..3,
        ),
    )
        .prop_map(|(interface_version, with_real, main_exporter, tranches)| {
            let mut tranches: Vec<Tranche> = tranches
                .into_iter()
                .map(|(target_device, pairs)| Tranche {
                    target_device,
                    pairs,
                })
                .collect();
            if with_real {
                tranches.extend(real_feedback().tranches);
            }
            Feedback {
                interface_version,
                main_device: MAIN,
                main_exporter,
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
        Just(MAX_DIMENSION),
        Just(MAX_DIMENSION + 1),
        Just(15360),
        Just(15424),
        Just(0x7fff_ffff),
        Just(0x8000_0000),
        Just(u32::MAX),
        0u32..20000,
        any::<u32>(),
    ]
}

fn exporter() -> impl Strategy<Value = Option<&'static str>> {
    prop_oneof![
        8 => Just(Some("drm")),
        1 => prop::sample::select(vec![Some("i915"), Some("udmabuf"), None]),
    ]
}

fn id() -> impl Strategy<Value = Option<FileId>> {
    prop_oneof![
        9 => (0u64..3).prop_map(|ino| Some(FileId { dev: 0xe, ino })),
        1 => Just(None),
    ]
}

fn fd_facts() -> impl Strategy<Value = FdFacts> {
    (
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
        exporter(),
        id(),
    )
        .prop_map(|(fs_magic, size, exporter, id)| FdFacts::for_tests(fs_magic, size, exporter, id))
}

fn modifier() -> impl Strategy<Value = u64> {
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
        // The NVIDIA vendor with random low bits.
        any::<u64>().prop_map(|x| (0x03u64 << 56) | (x & 0x00ff_ffff_ffff_ffff)),
    ]
}

fn frame_ready() -> impl Strategy<Value = FrameReady> {
    (
        (0u32..5, edge_u32(), edge_u32()),
        prop::sample::select(vec![AB24, XB24, AB30, 0x2020_3843, 0]),
        modifier(),
        prop_oneof![8 => Just(1u32), 2 => 1u32..=4],
        prop::array::uniform4((edge_u32(), edge_u32())),
        (any::<u64>(), any::<u64>(), any::<u64>()),
    )
        .prop_map(
            |(
                (slot, width, height),
                fourcc,
                modifier,
                n_planes,
                pl,
                (pts_ns, duration_ns, sequence),
            )| {
                let mut planes = [Plane::default(); MAX_PLANES];
                for (i, (offset, stride)) in pl.into_iter().enumerate().take(n_planes as usize) {
                    planes[i] = Plane { offset, stride };
                }
                FrameReady {
                    slot,
                    size: Size { width, height },
                    fourcc,
                    modifier,
                    n_planes,
                    planes,
                    pts_ns,
                    duration_ns,
                    sequence,
                }
            },
        )
}

fn to_helper() -> impl Strategy<Value = ToHelper> {
    let list = (
        any::<u64>(),
        prop::collection::vec(
            (any::<u32>(), any::<u64>()).prop_map(|(f, m)| pair(f, m)),
            0..=MAX_FORMATS,
        ),
    )
        .prop_map(|(dev, pairs)| ToHelper::Formats(FormatList::new(dev, pairs).unwrap()));
    prop_oneof![
        (1u16..=u16::MAX)
            .prop_flat_map(|min| (Just(min), min..=u16::MAX))
            .prop_map(|(min_version, max_version)| ToHelper::Hello {
                min_version,
                max_version
            }),
        (any::<u32>(), any::<u32>(), any::<u32>()).prop_map(|(serial, width, height)| {
            ToHelper::SetSize {
                serial,
                size: Size { width, height },
            }
        }),
        list,
        (any::<u32>(), any::<u64>())
            .prop_map(|(slot, sequence)| ToHelper::FrameReleased { slot, sequence }),
        Just(ToHelper::Shutdown),
        (
            any::<u32>(),
            any::<u32>(),
            any::<u64>(),
            prop_oneof![
                any::<u64>().prop_map(|time_ns| Fate::Presented { time_ns }),
                Just(Fate::Discarded),
                Just(Fate::NotShown),
            ]
        )
            .prop_map(|(serial, slot, sequence, fate)| ToHelper::FramePresented {
                serial,
                slot,
                sequence,
                fate
            }),
    ]
}

fn to_teno() -> impl Strategy<Value = ToTeno> {
    prop_oneof![
        (1u16..=u16::MAX, 1u32..=4).prop_map(|(version, pool_slots)| ToTeno::Hello {
            version,
            pool_slots
        }),
        frame_ready().prop_map(ToTeno::FrameReady),
        any::<u32>().prop_map(|serial| ToTeno::PoolReset { serial }),
        (
            prop::sample::select(vec![
                ErrorCode::Allocation,
                ErrorCode::Render,
                ErrorCode::Media,
                ErrorCode::NoUsableFormat,
                ErrorCode::Internal,
            ]),
            any::<u32>()
        )
            .prop_map(|(code, detail)| ToTeno::Error { code, detail }),
    ]
}

proptest! {
    #[test]
    fn parsers_never_panic_on_random_bytes(
        bytes in prop::collection::vec(any::<u8>(), 0..=MAX_MESSAGE_LEN + 1),
    ) {
        let _ = ToTeno::parse(&bytes);
        let _ = ToHelper::parse(&bytes);
    }

    #[test]
    fn parsers_never_panic_on_random_bodies(
        kind in prop::sample::select(vec![1u16, 2, 3, 4, 5, 0x101, 0x102, 0x103, 0x104]),
        body in prop::collection::vec(any::<u8>(), 0..=MAX_MESSAGE_LEN),
    ) {
        // A valid header in front, so the random bytes reach the bodies.
        let mut b = b"TNFP".to_vec();
        b.extend_from_slice(&VERSION.to_le_bytes());
        b.extend_from_slice(&kind.to_le_bytes());
        b.extend_from_slice(&u32::try_from(16 + body.len()).unwrap().to_le_bytes());
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&body);
        if let Ok(m) = ToTeno::parse(&b) {
            prop_assert_eq!(m.encode(), b.clone());
        }
        if let Ok(m) = ToHelper::parse(&b) {
            prop_assert_eq!(m.encode(), b);
        }
    }

    #[test]
    fn to_teno_round_trips_and_has_one_meaning(
        msg in to_teno(),
        flips in prop::collection::vec((0..96usize, any::<u8>()), 0..4),
    ) {
        let mut b = msg.encode();
        prop_assert_eq!(ToTeno::parse(&b), Ok(msg));
        for (at, x) in flips {
            let at = at % b.len();
            b[at] ^= x;
        }
        if let Ok(m) = ToTeno::parse(&b) {
            prop_assert_eq!(m.encode(), one_meaning(b));
        }
    }

    #[test]
    fn to_helper_round_trips_and_has_one_meaning(
        msg in to_helper(),
        flips in prop::collection::vec((any::<usize>(), any::<u8>()), 0..4),
    ) {
        let mut b = msg.encode();
        prop_assert_eq!(ToHelper::parse(&b), Ok(msg));
        for (at, x) in flips {
            let at = at % b.len();
            b[at] ^= x;
        }
        if let Ok(m) = ToHelper::parse(&b) {
            prop_assert_eq!(m.encode(), one_meaning(b));
        }
    }
}

/// `b` as the message it parsed to re-encodes: a hello parses whatever
/// its header's version (each peer must read the other's), and is
/// written with this one.
fn one_meaning(mut b: Vec<u8>) -> Vec<u8> {
    let kind = u16::from_le_bytes([b[6], b[7]]);
    if kind == 0x0001 || kind == 0x0101 {
        b[4..6].copy_from_slice(&VERSION.to_le_bytes());
    }
    b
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
    Magic(u64),
    Exporter(Option<&'static str>),
    Id(Option<FileId>),
}

fn mutation() -> impl Strategy<Value = Mutation> {
    prop_oneof![
        edge_u32().prop_map(Mutation::Width),
        edge_u32().prop_map(Mutation::Height),
        edge_u32().prop_map(Mutation::Offset),
        edge_u32().prop_map(Mutation::Stride),
        modifier().prop_map(Mutation::Modifier),
        prop::sample::select(vec![AB24, XB24, AB30, 0]).prop_map(Mutation::Fourcc),
        (0u32..6).prop_map(Mutation::Slot),
        prop::option::of(any::<u64>()).prop_map(Mutation::Size),
        (0u32..300_000).prop_map(Mutation::Grow),
        prop::sample::select(vec![0x0102_1994u64, 0, DMA_BUF_MAGIC + 1]).prop_map(Mutation::Magic),
        exporter().prop_map(Mutation::Exporter),
        id().prop_map(Mutation::Id),
    ]
}

fn one_plane(width: u32, height: u32, modifier: u64, stride: u32) -> FrameReady {
    let mut planes = [Plane::default(); MAX_PLANES];
    planes[0] = Plane { offset: 0, stride };
    FrameReady {
        slot: 0,
        size: Size { width, height },
        fourcc: AB24,
        modifier,
        n_planes: 1,
        planes,
        pts_ns: 0,
        duration_ns: 0,
        sequence: 0,
    }
}

type Input = (FrameReady, Vec<FdFacts>, bool, Feedback, Request);

/// A real buffer (S5a and S5d) with 0..3 fields replaced by edge values:
/// most inputs land right at the validator's boundaries. The request is
/// the template's size, so a size mutation also tests that rule.
fn near_valid() -> impl Strategy<Value = Input> {
    let templates = vec![
        (one_plane(3840, 2160, NV, 15360), 33_423_360u64),
        (one_plane(1920, 1080, NV, 7680), 8_847_360),
        (one_plane(3840, 2160, MOD_LINEAR, 15360), 33_177_600),
        (one_plane(32, 32, MOD_LINEAR, 128), 4096),
    ];
    (
        prop::sample::select(templates),
        prop::collection::vec(mutation(), 0..3),
        prop::bool::weighted(0.3),
    )
        .prop_map(|((mut f, mut size), muts, follow)| {
            let request = Request {
                size: f.size,
                pool_slots: 4,
                serial: 3,
            };
            let mut sz = Some(size);
            let mut fs_magic = DMA_BUF_MAGIC;
            let mut exporter = Some("drm");
            let mut id = Some(FileId { dev: 0xe, ino: 1 });
            for mu in muts {
                match mu {
                    Mutation::Width(v) => f.size.width = v,
                    Mutation::Height(v) => f.size.height = v,
                    Mutation::Offset(v) => f.planes[0].offset = v,
                    Mutation::Stride(v) => f.planes[0].stride = v,
                    Mutation::Modifier(v) => f.modifier = v,
                    Mutation::Fourcc(v) => f.fourcc = v,
                    Mutation::Slot(v) => f.slot = v,
                    Mutation::Size(v) => sz = v,
                    Mutation::Grow(v) => {
                        size += u64::from(v);
                        sz = Some(size);
                    }
                    Mutation::Magic(v) => fs_magic = v,
                    Mutation::Exporter(v) => exporter = v,
                    Mutation::Id(v) => id = v,
                }
            }
            // Sometimes the request follows the frame, so that frames
            // of every size reach the per-plane checks.
            let request = if follow {
                Request {
                    size: f.size,
                    ..request
                }
            } else {
                request
            };
            let fd = FdFacts::for_tests(fs_magic, sz, exporter, id);
            (f, vec![fd], false, real_feedback(), request)
        })
}

fn random_input() -> impl Strategy<Value = Input> {
    (
        frame_ready(),
        prop::bool::weighted(0.05),
        feedback(),
        (prop::option::of((edge_u32(), edge_u32())), 0u32..=6),
    )
        .prop_flat_map(|(f, truncated, fb, (size, pool_slots))| {
            let n = f.n_planes as usize;
            let fds = prop_oneof![
                9 => prop::collection::vec(fd_facts(), n..=n),
                1 => prop::collection::vec(fd_facts(), 0..5),
            ];
            let request = Request {
                size: size.map_or(f.size, |(width, height)| Size { width, height }),
                pool_slots,
                serial: 3,
            };
            (Just(f), fds, Just(truncated), Just(fb), Just(request))
        })
}

/// Runs the oracle over `strategy` and returns the count of each outcome
/// ("accepted" or the reject reason's name).
fn run_oracle(strategy: impl Strategy<Value = Input>) -> BTreeMap<String, u64> {
    let stats = RefCell::new(BTreeMap::<String, u64>::new());
    let mut runner = TestRunner::new(Config {
        cases: cases(),
        failure_persistence: None,
        ..Config::default()
    });
    runner
        .run(&strategy, |(f, facts, truncated, fb, req)| {
            let fds: Vec<_> = facts
                .iter()
                .map(|facts| ReceivedFd::for_tests(facts.clone(), facts.clone()))
                .collect();
            let r = validate(&f, fds, truncated, &fb, &req);
            let key = match &r {
                Ok(_) => "accepted".to_string(),
                Err(e) => format!("{e:?}")
                    .split([' ', '(', '{'])
                    .next()
                    .unwrap_or_default()
                    .to_string(),
            };
            *stats.borrow_mut().entry(key).or_default() += 1;
            if let Ok(v) = r {
                prop_assert!(!truncated);
                prop_assert!(fb.interface_version >= 4);
                prop_assert_eq!(facts.len(), v.planes().len());
                prop_assert_eq!(v.slot(), f.slot);
                prop_assert!(v.present_at(1_000) >= 1_000);
                prop_assert!(v.present_at(1_000) <= 1_000 + MAX_LEAD_NS);
                prop_assert!(
                    v.duration()
                        .is_none_or(|d| d <= MAX_FRAME_DURATION && !d.is_zero())
                );
                for (p, (w, fact)) in v.planes().iter().zip(f.planes.iter().zip(&facts)) {
                    prop_assert_eq!((p.offset(), p.stride()), (w.offset, w.stride));
                    prop_assert_eq!(p.fd(), fact);
                }
                if let Err(e) = protocol_ok(&v, &fb, &req) {
                    return Err(TestCaseError::fail(format!("accepted but {e}: {v:?}")));
                }
            }
            Ok(())
        })
        .unwrap();
    stats.into_inner()
}

/// The floor: at least 0.5 % of inputs accepted (S5d saw 40 %), or the
/// property above says nothing.
fn assert_not_vacuous(stats: &BTreeMap<String, u64>) {
    let total: u64 = stats.values().sum();
    let accepted = stats.get("accepted").copied().unwrap_or(0);
    eprintln!("{total} inputs: {stats:?}");
    assert!(
        accepted * 200 >= total && accepted > 0,
        "{accepted} of {total} accepted: the property is nearly vacuous"
    );
}

#[test]
fn accepted_frames_meet_the_protocol_preconditions() {
    let stats = run_oracle(prop_oneof![1 => random_input(), 3 => near_valid()]);
    assert_not_vacuous(&stats);
}

/// The near-valid inputs alone must reach most reject reasons, so the
/// boundaries really are being probed and not only the early checks.
#[test]
fn near_valid_inputs_reach_the_plane_checks() {
    let stats = run_oracle(near_valid());
    assert_not_vacuous(&stats);
    let reached = [
        "OutOfBounds",
        "StrideTooSmall",
        "Dimensions",
        "ModifierNotAllowed",
    ]
    .iter()
    .filter(|k| stats.contains_key(**k))
    .count();
    assert!(
        reached >= 3,
        "only {reached} of 4 boundary reasons hit: {stats:?}"
    );
}

/// What Teno tells the helper it may use is accepted when the helper
/// uses it with a sane layout: the list and the validator agree.
#[test]
fn every_listed_pair_is_accepted_with_a_fitting_buffer() {
    let mut runner = TestRunner::new(Config {
        cases: cases(),
        failure_persistence: None,
        ..Config::default()
    });
    let strategy = (
        feedback(),
        any::<prop::sample::Index>(),
        (1u32..=MAX_DIMENSION, 1u32..=MAX_DIMENSION),
    );
    let accepted = RefCell::new(0u32);
    runner
        .run(&strategy, |(fb, which, (width, height))| {
            let list = FormatList::from_feedback(&fb);
            prop_assert!(list.pairs().len() <= MAX_FORMATS);
            for p in list.pairs() {
                prop_assert!(fb.supports(*p));
            }
            if list.pairs().is_empty() || fb.interface_version < 4 || fb.main_exporter.is_none() {
                return Ok(());
            }
            let p = *which.get(list.pairs());
            // Generous: stride a multiple of 512 (every tile width), rows
            // padded to 256 (the tallest NVIDIA block).
            let stride = (width * 4).div_ceil(512) * 512;
            let rows = u64::from(height.div_ceil(256) * 256);
            let mut f = one_plane(width, height, p.modifier, stride);
            f.fourcc = p.fourcc;
            let facts = FdFacts::for_tests(
                DMA_BUF_MAGIC,
                Some(u64::from(stride) * rows),
                fb.main_exporter.as_deref(),
                Some(FileId { dev: 0xe, ino: 1 }),
            );
            let req = Request {
                size: f.size,
                pool_slots: 1,
                serial: 1,
            };
            let r = validate(&f, vec![ReceivedFd::for_tests((), facts)], false, &fb, &req);
            // Only the u32 bound may refuse a listed pair.
            if stride.checked_mul(height).is_some() {
                prop_assert!(r.is_ok(), "{:?} refused: {:?}", p, r);
                *accepted.borrow_mut() += 1;
            }
            Ok(())
        })
        .unwrap();
    assert!(accepted.into_inner() > 0, "no listed pair was ever tried");
}

#[derive(Clone, Debug)]
enum Op {
    Frame { slot: u32, ino: u64, replay: bool },
    Release { slot: u32, stale: bool },
    SetSize,
    PoolReset { right: bool },
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        6 => (0u32..5, 0u64..4, prop::bool::weighted(0.1))
            .prop_map(|(slot, ino, replay)| Op::Frame { slot, ino, replay }),
        3 => (0u32..5, prop::bool::weighted(0.2))
            .prop_map(|(slot, stale)| Op::Release { slot, stale }),
        1 => Just(Op::SetSize),
        1 => prop::bool::weighted(0.9).prop_map(|right| Op::PoolReset { right }),
    ]
}

/// Whatever the helper does, the session never holds more slots than
/// the pool, never accepts a frame for a held slot or one whose
/// sequence is not above the slot's last, frees a slot only for the
/// frame it holds, and keeps each slot's buffer from one pool reset to
/// the next. It counts what it
/// accepted, so it cannot pass on a session that refuses everything.
#[test]
#[allow(clippy::too_many_lines)] // One model of the session, read best whole.
fn the_session_keeps_its_invariants() {
    use std::collections::HashMap;
    use std::time::Instant;

    use frame::{Session, SessionError};

    let mut runner = TestRunner::new(Config {
        cases: cases(),
        failure_persistence: None,
        ..Config::default()
    });
    let accepted = RefCell::new(0u64);
    let strategy = (1u32..=4, prop::collection::vec(op(), 1..60));
    runner
        .run(&strategy, |(pool, ops)| {
            let fb = real_feedback();
            let size = Size {
                width: 32,
                height: 32,
            };
            let mut s = Session::new(pool).unwrap();
            let mut pending = match s.set_size(size) {
                Some(ToHelper::SetSize { serial, .. }) => Some(serial),
                other => return Err(TestCaseError::fail(format!("{other:?}"))),
            };
            // Our own model: held slots and pins of the current pool.
            // Slot -> sequence of the frame held; slot -> last accepted.
            let mut held: HashMap<u32, u64> = HashMap::new();
            let mut last: HashMap<u32, u64> = HashMap::new();
            let mut pins: HashMap<u32, u64> = HashMap::new();
            let mut sequence = 1u64;
            let now = Instant::now();
            for op in ops {
                match op {
                    Op::Frame { slot, ino, replay } => {
                        let facts = FdFacts::for_tests(
                            DMA_BUF_MAGIC,
                            Some(4096),
                            Some("drm"),
                            Some(FileId { dev: 0xe, ino }),
                        );
                        let fds = vec![ReceivedFd::for_tests((), facts)];
                        let mut f = one_plane(32, 32, MOD_LINEAR, 128);
                        f.slot = slot;
                        sequence += 1;
                        f.sequence = if replay { 1 } else { sequence };
                        match s.frame(&f, fds, false, &fb, now) {
                            Err(SessionError::FrameBeforePoolReset) => {
                                prop_assert!(s.request().is_none());
                            }
                            Err(SessionError::TooManyRejects) => return Ok(()),
                            Err(e) => return Err(TestCaseError::fail(format!("{e:?}"))),
                            Ok(Ok(v)) => {
                                prop_assert!(slot < pool);
                                prop_assert!(!held.contains_key(&slot));
                                prop_assert!(last.get(&slot).is_none_or(|&l| f.sequence > l));
                                prop_assert!(pins.get(&slot).is_none_or(|&p| p == ino));
                                prop_assert!(s.is_current(&v));
                                held.insert(slot, f.sequence);
                                last.insert(slot, f.sequence);
                                pins.insert(slot, ino);
                                *accepted.borrow_mut() += 1;
                            }
                            Ok(Err(_)) => {}
                        }
                    }
                    Op::Release { slot, stale } => {
                        let Some(req) = s.request() else { continue };
                        let Some(&h) = held.get(&slot) else {
                            // Nothing held: a release frees nothing.
                            let r = s.release(req.serial, slot, sequence + 1);
                            prop_assert_eq!(r, Err(SessionError::NotHeld(slot)));
                            continue;
                        };
                        if stale {
                            // An older sequence, as a late duplicate.
                            prop_assert_eq!(s.release(req.serial, slot, h - 1), Ok(None));
                            continue;
                        }
                        let r = s.release(req.serial, slot, h);
                        prop_assert_eq!(r, Ok(Some(ToHelper::FrameReleased { slot, sequence: h })));
                        held.remove(&slot);
                    }
                    Op::SetSize => {
                        if let Some(ToHelper::SetSize { serial, .. }) = s.set_size(size) {
                            pending = Some(serial);
                        }
                    }
                    Op::PoolReset { right } => {
                        let Some(p) = pending else {
                            prop_assert!(s.pool_reset(1).is_err());
                            continue;
                        };
                        let serial = if right { p } else { p.wrapping_add(7) };
                        let r = s.pool_reset(serial);
                        prop_assert_eq!(r.is_ok(), right);
                        if let Ok(next) = r {
                            held.clear();
                            last.clear();
                            pins.clear();
                            pending = match next {
                                Some(ToHelper::SetSize { serial, .. }) => Some(serial),
                                _ => None,
                            };
                        }
                    }
                }
                prop_assert!(s.in_flight() <= pool as usize);
                prop_assert_eq!(s.in_flight(), held.len());
            }
            Ok(())
        })
        .unwrap();
    assert!(
        accepted.into_inner() > 0,
        "the session never accepted a frame"
    );
}
