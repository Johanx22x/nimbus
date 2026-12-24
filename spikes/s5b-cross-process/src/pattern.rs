// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reads the frame number back out of a screen capture of the test
//! pattern (`gen-media.sh`): a 32x18 grid whose rows 0-3 and 14-17 hold
//! the frame number in binary (bit b in columns 2b and 2b+1, red = 1,
//! blue = 0), scaled to whatever size the video is shown at.

/// A capture, tightly packed RGB8 rows (grim's PPM).
pub struct Frame {
    pub w: usize,
    pub h: usize,
    pub rgb: Vec<u8>,
}

/// Binary PPM (P6, maxval 255).
pub fn parse_ppm(b: &[u8]) -> Option<Frame> {
    let mut fields = Vec::new();
    let mut i = 0;
    while fields.len() < 4 {
        while b.get(i)?.is_ascii_whitespace() {
            i += 1;
        }
        let s = i;
        while !b.get(i)?.is_ascii_whitespace() {
            i += 1;
        }
        fields.push(std::str::from_utf8(&b[s..i]).ok()?.to_string());
    }
    if fields[0] != "P6" || fields[3] != "255" {
        return None;
    }
    let (w, h): (usize, usize) = (fields[1].parse().ok()?, fields[2].parse().ok()?);
    let rgb = b.get(i + 1..)?.to_vec();
    (rgb.len() == w * h * 3).then_some(Frame { w, h, rgb })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bit {
    One,
    Zero,
    Unknown,
}

fn classify(p: &[u8]) -> Bit {
    let (r, g, b) = (p[0], p[1], p[2]);
    if r > 170 && g < 80 && b < 80 {
        Bit::One
    } else if b > 170 && r < 80 && g < 80 {
        Bit::Zero
    } else {
        Bit::Unknown
    }
}

/// What one capture shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decoded {
    /// No pattern found (nothing shown, or covered).
    Missing,
    /// Found, but a bit could not be read.
    Unreadable,
    /// Top and bottom band disagree: two frames in one picture.
    Torn {
        top: u16,
        bottom: u16,
    },
    Frame(u16),
}

fn read_band(f: &Frame, x0: usize, cw: f64, y: usize) -> Option<u16> {
    let mut n = 0u16;
    for bit in 0..16 {
        // The middle of the two columns of this bit, away from the edges
        // where scaling and chroma subsampling blend neighbours.
        let x = x0 + ((2 * bit + 1) as f64 * cw) as usize;
        let i = (y * f.w + x.min(f.w - 1)) * 3;
        match classify(&f.rgb[i..i + 3]) {
            Bit::One => n |= 1 << bit,
            Bit::Zero => {}
            Bit::Unknown => return None,
        }
    }
    Some(n)
}

pub fn decode(f: &Frame) -> Decoded {
    // The pattern's bounding box: every red or blue pixel.
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    let mut hits = 0usize;
    for y in 0..f.h {
        for x in 0..f.w {
            let i = (y * f.w + x) * 3;
            if classify(&f.rgb[i..i + 3]) != Bit::Unknown {
                hits += 1;
                x0 = x0.min(x);
                x1 = x1.max(x);
                y0 = y0.min(y);
                y1 = y1.max(y);
            }
        }
    }
    if hits < 64 || x1 <= x0 || y1 <= y0 {
        return Decoded::Missing;
    }
    let cw = (x1 - x0 + 1) as f64 / 32.0;
    let ch = (y1 - y0 + 1) as f64 / 18.0;
    let top = read_band(f, x0, cw, y0 + (2.0 * ch) as usize);
    let bottom = read_band(f, x0, cw, y0 + (16.0 * ch) as usize);
    match (top, bottom) {
        (Some(t), Some(b)) if t == b => Decoded::Frame(t),
        (Some(t), Some(b)) => Decoded::Torn { top: t, bottom: b },
        _ => Decoded::Unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pattern for `n` at `scale` px per cell, at (`ox`, `oy`) on a
    /// grey `w`x`h` screen; `bottom` overrides the bottom band's number.
    fn screen(n: u16, bottom: u16, scale: usize, ox: usize, oy: usize) -> Frame {
        let (w, h) = (32 * scale + 2 * ox, 18 * scale + 2 * oy);
        let mut rgb = vec![40u8; w * h * 3];
        for gy in 0..18 {
            for gx in 0..32 {
                let num = if gy >= 14 { bottom } else { n };
                let c: [u8; 3] = if gy < 4 || gy >= 14 {
                    if num >> (gx / 2) & 1 == 1 {
                        [250, 5, 5]
                    } else {
                        [5, 5, 250]
                    }
                } else {
                    [128, 128, 128]
                };
                for y in 0..scale {
                    for x in 0..scale {
                        let i = ((oy + gy * scale + y) * w + ox + gx * scale + x) * 3;
                        rgb[i..i + 3].copy_from_slice(&c);
                    }
                }
            }
        }
        Frame { w, h, rgb }
    }

    #[test]
    fn reads_frames_and_tears() {
        assert_eq!(decode(&screen(5, 5, 20, 30, 17)), Decoded::Frame(5));
        assert_eq!(decode(&screen(0, 0, 9, 3, 3)), Decoded::Frame(0));
        assert_eq!(
            decode(&screen(65535, 65535, 9, 0, 0)),
            Decoded::Frame(65535)
        );
        assert_eq!(
            decode(&screen(1234, 1235, 12, 5, 5)),
            Decoded::Torn {
                top: 1234,
                bottom: 1235
            }
        );
        let grey = Frame {
            w: 100,
            h: 50,
            rgb: vec![40; 100 * 50 * 3],
        };
        assert_eq!(decode(&grey), Decoded::Missing);
        // A few stray red and blue pixels (a cursor, a GPUI label) are not
        // a pattern.
        let mut stray = Frame {
            w: 100,
            h: 50,
            rgb: grey.rgb.clone(),
        };
        for i in 0..20 {
            let p = (10 * 100 + 10 + i) * 3;
            stray.rgb[p..p + 3].copy_from_slice(if i % 2 == 0 {
                &[250, 5, 5]
            } else {
                &[5, 5, 250]
            });
            let q = (40 * 100 + 90 - i) * 3;
            stray.rgb[q..q + 3].copy_from_slice(&[250, 5, 5]);
        }
        assert_eq!(decode(&stray), Decoded::Missing);
    }

    #[test]
    fn ppm_round_trip() {
        let mut b = b"P6\n2 1\n255\n".to_vec();
        b.extend([1, 2, 3, 4, 5, 6]);
        let f = parse_ppm(&b).unwrap();
        assert_eq!((f.w, f.h, f.rgb.len()), (2, 1, 6));
        assert!(parse_ppm(b"P6\n2 1\n255\n\x01").is_none());
    }
}
