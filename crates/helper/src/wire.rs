// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Between the frame crate's messages and the session's own types: the
//! one module that changes when the protocol does (`session.rs` does not
//! know the wire).

use frame::{ErrorCode, Fate, FrameReady, Plane, Size, ToHelper, ToTeno};
use render::BufferLayout;

use crate::session::{Failure, Incoming, Outgoing};

/// A message from Teno as the session sees it.
#[must_use]
pub fn incoming(message: ToHelper) -> Incoming {
    match message {
        ToHelper::Hello {
            min_version,
            max_version,
        } => Incoming::Hello {
            min: min_version,
            max: max_version,
        },
        ToHelper::SetSize { serial, size } => Incoming::SetSize {
            serial,
            width: size.width,
            height: size.height,
        },
        ToHelper::Formats(list) => Incoming::Formats(
            list.pairs()
                .iter()
                .map(|p| (p.fourcc, p.modifier))
                .collect(),
        ),
        ToHelper::FrameReleased { slot, sequence } => Incoming::Released {
            slot,
            sequence: Some(sequence),
        },
        ToHelper::Shutdown => Incoming::Shutdown,
        // The slot is Teno's business; the A/V sync needs the frame, its
        // pool and when it was shown.
        ToHelper::FramePresented {
            serial,
            sequence,
            fate,
            ..
        } => Incoming::Presented {
            serial,
            sequence,
            time_ns: match fate {
                Fate::Presented { time_ns } => Some(time_ns),
                Fate::Discarded | Fate::NotShown => None,
            },
        },
    }
}

/// A session message as it goes on the wire.
#[must_use]
pub fn outgoing(message: &Outgoing) -> ToTeno {
    match *message {
        Outgoing::Hello {
            version,
            pool_slots,
        } => ToTeno::Hello {
            version,
            pool_slots,
        },
        Outgoing::PoolReset { serial } => ToTeno::PoolReset { serial },
        Outgoing::Error { failure, detail } => ToTeno::Error {
            code: match failure {
                Failure::Allocation => ErrorCode::Allocation,
                Failure::Render => ErrorCode::Render,
                Failure::NoUsableFormat => ErrorCode::NoUsableFormat,
                Failure::Internal => ErrorCode::Internal,
            },
            detail,
        },
    }
}

/// The frame message for frame `sequence` in the buffer of `slot` with
/// `layout`, to be shown at `pts_ns` (mpv's target time on
/// `CLOCK_MONOTONIC`, 0 if none). The duration stays 0, unknown: the
/// render API gives the target time only.
///
/// # Errors
/// A layout with no planes or more than the protocol carries.
pub fn frame_ready(
    slot: u8,
    sequence: u64,
    pts_ns: u64,
    layout: &BufferLayout,
) -> Result<ToTeno, &'static str> {
    let n_planes = layout.planes.len();
    if !(1..=frame::wire::MAX_PLANES).contains(&n_planes) {
        return Err("a buffer of one to four planes");
    }
    let mut planes = [Plane {
        offset: 0,
        stride: 0,
    }; frame::wire::MAX_PLANES];
    for (out, plane) in planes.iter_mut().zip(&layout.planes) {
        *out = Plane {
            offset: plane.offset,
            stride: plane.stride,
        };
    }
    Ok(ToTeno::FrameReady(FrameReady {
        slot: u32::from(slot),
        size: Size {
            width: layout.width,
            height: layout.height,
        },
        fourcc: layout.fourcc.0,
        modifier: layout.modifier.0,
        n_planes: u32::try_from(n_planes).unwrap_or(0),
        planes,
        pts_ns,
        duration_ns: 0,
        sequence,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use frame::{FormatList, FormatPair};
    use render::{Fourcc, Modifier, PlaneLayout};

    #[test]
    fn every_message_from_teno_maps_to_the_session() {
        let pair = FormatPair {
            fourcc: 0x3432_4241,
            modifier: 7,
        };
        let cases = [
            (
                ToHelper::Hello {
                    min_version: 1,
                    max_version: 2,
                },
                Incoming::Hello { min: 1, max: 2 },
            ),
            (
                ToHelper::SetSize {
                    serial: 3,
                    size: Size {
                        width: 4,
                        height: 5,
                    },
                },
                Incoming::SetSize {
                    serial: 3,
                    width: 4,
                    height: 5,
                },
            ),
            (
                ToHelper::Formats(FormatList::new(9, vec![pair]).unwrap()),
                Incoming::Formats(vec![(0x3432_4241, 7)]),
            ),
            (
                ToHelper::FrameReleased {
                    slot: 2,
                    sequence: 9,
                },
                Incoming::Released {
                    slot: 2,
                    sequence: Some(9),
                },
            ),
            (ToHelper::Shutdown, Incoming::Shutdown),
            (
                ToHelper::FramePresented {
                    serial: 8,
                    slot: 1,
                    sequence: 4,
                    fate: Fate::Presented { time_ns: 5 },
                },
                Incoming::Presented {
                    serial: 8,
                    sequence: 4,
                    time_ns: Some(5),
                },
            ),
            (
                ToHelper::FramePresented {
                    serial: 8,
                    slot: 1,
                    sequence: 4,
                    fate: Fate::Discarded,
                },
                Incoming::Presented {
                    serial: 8,
                    sequence: 4,
                    time_ns: None,
                },
            ),
            (
                ToHelper::FramePresented {
                    serial: 8,
                    slot: 1,
                    sequence: 4,
                    fate: Fate::NotShown,
                },
                Incoming::Presented {
                    serial: 8,
                    sequence: 4,
                    time_ns: None,
                },
            ),
        ];
        for (wire, session) in cases {
            assert_eq!(incoming(wire), session);
        }
    }

    #[test]
    fn every_session_message_maps_to_the_wire_and_parses_back() {
        let cases = [
            Outgoing::Hello {
                version: 1,
                pool_slots: 3,
            },
            Outgoing::PoolReset { serial: 8 },
            Outgoing::Error {
                failure: Failure::Allocation,
                detail: 1,
            },
            Outgoing::Error {
                failure: Failure::Render,
                detail: 2,
            },
            Outgoing::Error {
                failure: Failure::NoUsableFormat,
                detail: 3,
            },
            Outgoing::Error {
                failure: Failure::Internal,
                detail: 4,
            },
        ];
        let codes = [
            None,
            None,
            Some(ErrorCode::Allocation),
            Some(ErrorCode::Render),
            Some(ErrorCode::NoUsableFormat),
            Some(ErrorCode::Internal),
        ];
        for (message, code) in cases.iter().zip(codes) {
            let wire = outgoing(message);
            assert_eq!(ToTeno::parse(&wire.encode()).unwrap(), wire);
            match (wire, message) {
                (ToTeno::Error { code: got, detail }, Outgoing::Error { detail: d, .. }) => {
                    assert_eq!(Some(got), code);
                    assert_eq!(detail, *d);
                }
                (
                    ToTeno::Hello {
                        version,
                        pool_slots,
                    },
                    Outgoing::Hello {
                        version: v,
                        pool_slots: p,
                    },
                ) => assert_eq!((version, pool_slots), (*v, *p)),
                (ToTeno::PoolReset { serial }, Outgoing::PoolReset { serial: s }) => {
                    assert_eq!(serial, *s);
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn a_frame_carries_the_pools_layout() {
        let layout = BufferLayout {
            width: 1920,
            height: 1080,
            fourcc: Fourcc::ABGR8888,
            modifier: Modifier(0x0300_0000_00e0_8014),
            planes: vec![PlaneLayout {
                offset: 16,
                stride: 7680,
            }],
        };
        let ToTeno::FrameReady(f) = frame_ready(2, 11, 0x0102_0304, &layout).unwrap() else {
            panic!("not a frame");
        };
        assert_eq!(f.slot, 2);
        assert_eq!((f.size.width, f.size.height), (1920, 1080));
        assert_eq!(f.fourcc, Fourcc::ABGR8888.0);
        assert_eq!(f.modifier, 0x0300_0000_00e0_8014);
        assert_eq!(f.n_planes, 1);
        assert_eq!(f.sequence, 11);
        assert_eq!((f.pts_ns, f.duration_ns), (0x0102_0304, 0));
        assert_eq!((f.planes[0].offset, f.planes[0].stride), (16, 7680));
        assert_eq!((f.planes[1].offset, f.planes[1].stride), (0, 0));
        let wire = ToTeno::FrameReady(f);
        assert_eq!(ToTeno::parse(&wire.encode()).unwrap(), wire);
        let mut none = layout.clone();
        none.planes.clear();
        assert!(frame_ready(0, 1, 0, &none).is_err());
        let mut five = layout;
        five.planes = vec![five.planes[0]; 5];
        assert!(frame_ready(0, 1, 0, &five).is_err());
    }
}
