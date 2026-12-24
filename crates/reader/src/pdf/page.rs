// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What one PDF page draws: a scanned image to take out as it is, or
//! anything else, which is rendered after its images are checked.

use std::collections::HashSet;

use hayro::hayro_syntax::Filter;
use hayro::hayro_syntax::content::TypedIter;
use hayro::hayro_syntax::content::ops::TypedInstruction;
use hayro::hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, ObjectIdentifier, Stream};
use hayro::hayro_syntax::page::{Page, Rotation};
use hayro::hayro_syntax::xref::XRef;

use super::guard::decoded_len;
use crate::{DecodeError, ImageLimits, ReaderError};

/// How close, in points, the image must come to each edge of the page.
const EDGE_TOLERANCE: f64 = 1.5;

/// Most operators a page drawing one scanned image is looked through for
/// it. A scan's page has a handful; past this many it is rendered, which
/// also bounds the transforms kept for nested `q`.
const MAX_SCAN_OPERATORS: usize = 256;

/// A page image taken out of the file without rendering.
#[derive(Debug)]
pub(crate) enum Extracted {
    /// A JPEG stream, as stored: the reader's decoder reads it.
    Jpeg(Vec<u8>),
    /// Decompressed samples, 8 bits per channel, no padding.
    Pixels {
        width: u32,
        height: u32,
        channels: u8,
        samples: Vec<u8>,
    },
}

/// The page's single image when the page is nothing but one image
/// covering it, upright, in a format and colour space taken out without
/// loss; `None` when it must be rendered.
///
/// # Errors
///
/// The image declares more pixels than `limits` allow.
pub(crate) fn extract(
    page: &Page<'_>,
    limits: &ImageLimits,
) -> Result<Option<Extracted>, ReaderError> {
    if !matches!(page.rotation(), Rotation::None) {
        return Ok(None);
    }
    let Some((image, ctm)) = sole_image(page) else {
        return Ok(None);
    };
    if !covers(&ctm, page) {
        return Ok(None);
    }
    let dict = image.dict();
    let (Some(width), Some(height)) = (dict.get::<u32>(b"Width"), dict.get::<u32>(b"Height"))
    else {
        return Ok(None);
    };
    check_size(width, height, limits)?;
    if dict.get::<bool>(b"ImageMask") == Some(true)
        || dict.contains_key(b"SMask")
        || dict.contains_key(b"Mask")
        || dict.contains_key(b"Decode")
        || dict.get::<i32>(b"SMaskInData").is_some_and(|v| v != 0)
    {
        return Ok(None);
    }
    let Some(channels) = channels(dict) else {
        return Ok(None);
    };
    let bits = dict.get::<u8>(b"BitsPerComponent");
    let filters = image.filters();
    match filters.as_slice() {
        [Filter::DctDecode] => {
            let data = image.raw_data();
            Ok(jpeg_matches(&data, width, height, channels)
                .then(|| Extracted::Jpeg(data.into_owned())))
        }
        [] | [Filter::FlateDecode] => {
            let unpacked = match (bits, channels) {
                (Some(8), _) => false,
                (Some(1), 1) => true,
                _ => return Ok(None),
            };
            let Ok(data) = image.decoded() else {
                return Ok(None);
            };
            Ok(samples(&data, width, height, channels, unpacked))
        }
        _ => Ok(None),
    }
}

/// The one image the page's content draws, with the transform it is
/// drawn under, when the content does nothing else that shows.
fn sole_image<'a>(page: &Page<'a>) -> Option<(Stream<'a>, [f64; 6])> {
    let resources = page.resources();
    let mut ctm = IDENTITY;
    let mut saved = Vec::new();
    let mut found = None;
    let mut ops = page.typed_operations();
    let mut seen = 0;
    while let Some(op) = ops.next() {
        seen += 1;
        if seen > MAX_SCAN_OPERATORS {
            return None;
        }
        match op {
            TypedInstruction::SaveState(_) => saved.push(ctm),
            TypedInstruction::RestoreState(_) => ctm = saved.pop().unwrap_or(IDENTITY),
            TypedInstruction::Transform(t) => {
                let m = [t.0, t.1, t.2, t.3, t.4, t.5].map(|n| n.as_f64());
                ctm = multiply(&m, &ctm);
            }
            TypedInstruction::XObject(name) => {
                let stream = resources.get_x_object(name.0)?;
                if found.is_some() || !is_named(stream.dict(), b"Subtype", b"Image") {
                    return None;
                }
                found = Some((stream, ctm));
            }
            // A clip to a rectangle that holds the whole page changes nothing.
            TypedInstruction::RectPath(r) => {
                let x = r.0.as_f64();
                let y = r.1.as_f64();
                let rect = [r.2.as_f64(), 0.0, 0.0, r.3.as_f64(), x, y];
                if !covers(&multiply(&rect, &ctm), page) {
                    return None;
                }
            }
            TypedInstruction::ClipNonZero(_)
            | TypedInstruction::ClipEvenOdd(_)
            | TypedInstruction::EndPath(_)
            | TypedInstruction::BeginCompatibility(_)
            | TypedInstruction::EndCompatibility(_)
            | TypedInstruction::LineWidth(_)
            | TypedInstruction::LineCap(_)
            | TypedInstruction::LineJoin(_)
            | TypedInstruction::MiterLimit(_)
            | TypedInstruction::DashPattern(_)
            | TypedInstruction::RenderingIntent(_)
            | TypedInstruction::FlatnessTolerance(_)
            | TypedInstruction::ColorSpaceStroke(_)
            | TypedInstruction::ColorSpaceNonStroke(_)
            | TypedInstruction::StrokeColor(_)
            | TypedInstruction::StrokeColorNamed(_)
            | TypedInstruction::NonStrokeColor(_)
            | TypedInstruction::NonStrokeColorNamed(_)
            | TypedInstruction::StrokeColorDeviceGray(_)
            | TypedInstruction::NonStrokeColorDeviceGray(_)
            | TypedInstruction::StrokeColorDeviceRgb(_)
            | TypedInstruction::NonStrokeColorDeviceRgb(_)
            | TypedInstruction::StrokeColorCmyk(_)
            | TypedInstruction::NonStrokeColorCmyk(_)
            | TypedInstruction::MarkedContentPoint(_)
            | TypedInstruction::MarkedContentPointWithProperties(_)
            | TypedInstruction::BeginMarkedContent(_)
            | TypedInstruction::BeginMarkedContentWithProperties(_)
            | TypedInstruction::EndMarkedContent(_) => {}
            // Anything that paints, and graphics states, which can blend or
            // mask: render.
            _ => return None,
        }
    }
    found
}

const IDENTITY: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// `m × ctm`, the CTM after `m cm` (ISO 32000-1, 8.3.4).
fn multiply(m: &[f64; 6], ctm: &[f64; 6]) -> [f64; 6] {
    [
        m[0] * ctm[0] + m[1] * ctm[2],
        m[0] * ctm[1] + m[1] * ctm[3],
        m[2] * ctm[0] + m[3] * ctm[2],
        m[2] * ctm[1] + m[3] * ctm[3],
        m[4] * ctm[0] + m[5] * ctm[2] + ctm[4],
        m[4] * ctm[1] + m[5] * ctm[3] + ctm[5],
    ]
}

/// Whether the unit square under `ctm` is upright and covers the page's
/// visible area, edge to edge within [`EDGE_TOLERANCE`].
fn covers(ctm: &[f64; 6], page: &Page<'_>) -> bool {
    let [sx, kx, ky, sy, tx, ty] = *ctm;
    let crop = page.intersected_crop_box();
    let near = |x: f64, y: f64| (x - y).abs() <= EDGE_TOLERANCE;
    ctm.iter().all(|v| v.is_finite())
        && kx.abs() < 1e-6
        && ky.abs() < 1e-6
        && sx > 0.0
        && sy > 0.0
        && near(tx, crop.x0)
        && near(tx + sx, crop.x1)
        && near(ty, crop.y0)
        && near(ty + sy, crop.y1)
}

/// Samples per pixel for a gray or RGB image; `None` for other colour
/// spaces (CMYK, indexed, separations, Lab), which are rendered.
fn channels(dict: &Dict<'_>) -> Option<u8> {
    if let Some(name) = dict.get::<Name<'_>>(b"ColorSpace") {
        return match &*name {
            b"DeviceGray" | b"G" => Some(1),
            b"DeviceRGB" | b"RGB" => Some(3),
            _ => None,
        };
    }
    let space = dict.get::<Array<'_>>(b"ColorSpace")?;
    let mut items = space.iter::<Object<'_>>();
    let kind = items.next()?.into_name()?;
    if &*kind != b"ICCBased" {
        return None;
    }
    // The profile is not applied: its colours are near enough for pages.
    let profile = items.next()?.into_stream()?;
    match profile.dict().get::<u8>(b"N")? {
        n @ (1 | 3) => Some(n),
        _ => None,
    }
}

fn is_named(dict: &Dict<'_>, key: &[u8], value: &[u8]) -> bool {
    dict.get::<Name<'_>>(key).is_some_and(|n| &*n == value)
}

/// Refuses an image larger than `limits`, before it is decoded.
fn check_size(width: u32, height: u32, limits: &ImageLimits) -> Result<(), ReaderError> {
    let too_big = width == 0
        || height == 0
        || width > limits.max_side
        || height > limits.max_side
        || u64::from(width) * u64::from(height) > limits.max_pixels;
    if too_big {
        return Err(ReaderError::Decode {
            index: 0,
            source: DecodeError::TooManyPixels {
                width,
                height,
                limit: limits.max_pixels,
            },
        });
    }
    Ok(())
}

/// Whether `data` is a Huffman-coded JPEG (baseline, extended or
/// progressive) of the given size and component count: what the reader's
/// decoder reads. Arithmetic-coded, lossless and CMYK JPEGs are rendered.
fn jpeg_matches(data: &[u8], width: u32, height: u32, channels: u8) -> bool {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return false;
    }
    let mut i = 2;
    while i + 4 <= data.len() {
        if data[i] != 0xFF {
            return false;
        }
        let marker = data[i + 1];
        if marker == 0xFF {
            i += 1;
            continue;
        }
        let len = usize::from(u16::from_be_bytes([data[i + 2], data[i + 3]]));
        match marker {
            0xC0..=0xC2 => {
                let Some(frame) = data.get(i + 4..i + 2 + len).filter(|f| f.len() >= 6) else {
                    return false;
                };
                let h = u32::from(u16::from_be_bytes([frame[1], frame[2]]));
                let w = u32::from(u16::from_be_bytes([frame[3], frame[4]]));
                return frame[0] == 8 && w == width && h == height && frame[5] == channels;
            }
            // Other frame types: lossless, hierarchical or arithmetic.
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF | 0xD9 | 0xDA => {
                return false;
            }
            // Markers without a length.
            0x01 | 0xD0..=0xD7 => i += 2,
            // The end of the image or scan data before any frame.
            _ => i += 2 + len,
        }
    }
    false
}

/// The samples of a decompressed image, 8 bits per channel, or `None` when
/// the stream holds fewer bytes than its size needs.
fn samples(
    data: &[u8],
    width: u32,
    height: u32,
    channels: u8,
    unpacked: bool,
) -> Option<Extracted> {
    let (w, h) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
    let samples = if unpacked {
        // 1 bit per pixel, rows padded to a byte; 0 is black.
        let row = w.div_ceil(8);
        let rows = data.get(..row.checked_mul(h)?)?;
        let mut out = Vec::with_capacity(w * h);
        for line in rows.chunks_exact(row) {
            out.extend((0..w).map(|x| {
                if line[x / 8] >> (7 - x % 8) & 1 == 1 {
                    255
                } else {
                    0
                }
            }));
        }
        out
    } else {
        let len = w.checked_mul(h)?.checked_mul(usize::from(channels))?;
        data.get(..len)?.to_vec()
    };
    Some(Extracted::Pixels {
        width,
        height,
        channels,
        samples,
    })
}

/// Checks what rendering the page would decode: every image it can reach
/// is held to `limits` by its declared size, and every inline image's
/// data to `stream_cap` once decompressed. At most `max_objects` objects
/// are looked at; a page that reaches more is refused. The walk keeps its
/// own list of what is left to look at instead of recursing, so a long
/// chain of references cannot overflow the thread's stack.
///
/// # Errors
///
/// An image larger than `limits`, an inline image past `stream_cap`, or
/// too many objects.
pub(crate) fn preflight(
    page: &Page<'_>,
    limits: &ImageLimits,
    stream_cap: u64,
    max_objects: usize,
) -> Result<(), ReaderError> {
    let mut walk = Walk {
        xref: page.xref(),
        limits,
        stream_cap,
        max_objects,
        seen: HashSet::new(),
        visited: 0,
        pending: Vec::new(),
    };
    if let Some(content) = page.page_stream() {
        walk.inline_images(content)?;
    }
    // The resources as the page inherits them from the page tree.
    let resources = page.resources();
    for dict in [
        &resources.x_objects,
        &resources.patterns,
        &resources.ext_g_states,
        &resources.fonts,
        &resources.shadings,
        &resources.color_spaces,
    ] {
        walk.pending.push((Object::Dict(dict.clone()), false));
    }
    walk.run()
}

struct Walk<'l, 'a> {
    xref: &'a XRef,
    limits: &'l ImageLimits,
    stream_cap: u64,
    max_objects: usize,
    /// Indirect objects already looked at: shared resources are checked
    /// once, and reference cycles end.
    seen: HashSet<ObjectIdentifier>,
    visited: usize,
    /// Objects still to look at, and whether each is drawn as content.
    pending: Vec<(Object<'a>, bool)>,
}

impl<'a> Walk<'_, 'a> {
    fn count(&mut self) -> Result<(), ReaderError> {
        self.visited += 1;
        if self.visited > self.max_objects {
            return Err(ReaderError::MalformedPdf(format!(
                "a page reaches more than {} objects",
                self.max_objects
            )));
        }
        Ok(())
    }

    /// The object behind `value`, unless it is a reference already
    /// followed or one that leads nowhere.
    fn resolve(&mut self, value: MaybeRef<Object<'a>>) -> Option<Object<'a>> {
        match value {
            MaybeRef::NotRef(object) => Some(object),
            MaybeRef::Ref(r) => {
                let id = ObjectIdentifier::from(r);
                self.seen
                    .insert(id)
                    .then(|| self.xref.get::<Object<'a>>(id))?
            }
        }
    }

    /// Looks at everything pending, and at what it leads to.
    fn run(&mut self) -> Result<(), ReaderError> {
        while let Some((object, content)) = self.pending.pop() {
            match object {
                Object::Dict(dict) => self.dict(&dict, content)?,
                Object::Array(array) => {
                    self.count()?;
                    for item in array.raw_iter() {
                        if let Some(object) = self.resolve(item) {
                            self.pending.push((object, content));
                        }
                    }
                }
                Object::Stream(stream) => self.stream(&stream, content)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn dict(&mut self, dict: &Dict<'a>, content: bool) -> Result<(), ReaderError> {
        self.count()?;
        for (key, value) in dict.entries() {
            // The page tree and annotations lead back up to pages.
            if matches!(
                &*key,
                b"Parent" | b"P" | b"Annots" | b"StructParent" | b"StructParents"
            ) {
                continue;
            }
            // Glyph procedures of Type 3 fonts are content streams.
            let content = content || &*key == b"CharProcs";
            if let Some(object) = self.resolve(value) {
                self.pending.push((object, content));
            }
        }
        Ok(())
    }

    fn stream(&mut self, stream: &Stream<'a>, content: bool) -> Result<(), ReaderError> {
        self.count()?;
        let dict = stream.dict();
        if is_named(dict, b"Subtype", b"Image") {
            let width = dict.get::<u32>(b"Width").unwrap_or(0);
            let height = dict.get::<u32>(b"Height").unwrap_or(0);
            check_size(width, height, self.limits)?;
        }
        let draws = content
            || is_named(dict, b"Subtype", b"Form")
            || dict.get::<i32>(b"PatternType") == Some(1);
        if draws && let Ok(data) = stream.decoded() {
            self.inline_images(&data)?;
        }
        // Resources, soft masks and colour spaces hang off the dictionary.
        self.dict(dict, false)
    }

    /// Checks every inline image in a content stream.
    fn inline_images(&mut self, content: &[u8]) -> Result<(), ReaderError> {
        let mut ops = TypedIter::new(content);
        while let Some(op) = ops.next() {
            if let TypedInstruction::InlineImage(image) = op {
                self.count()?;
                let stream = image.0;
                let dict = stream.dict();
                let side = |long: &[u8], short: &[u8]| {
                    dict.get::<u32>(long)
                        .or_else(|| dict.get::<u32>(short))
                        .unwrap_or(0)
                };
                check_size(side(b"Width", b"W"), side(b"Height", b"H"), self.limits)?;
                decoded_len(&stream.raw_data(), &stream.filters(), self.stream_cap)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_huffman_jpeg_header_matches_its_declared_size() {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(&[128; 3 * 6 * 4], 6, 4, image::ExtendedColorType::Rgb8)
            .unwrap();
        assert!(jpeg_matches(&jpeg, 6, 4, 3));
        assert!(!jpeg_matches(&jpeg, 4, 6, 3));
        assert!(!jpeg_matches(&jpeg, 6, 4, 1));
        assert!(!jpeg_matches(b"not a jpeg", 6, 4, 3));
        assert!(!jpeg_matches(&jpeg[..20], 6, 4, 3));
    }

    #[test]
    fn transforms_compose_as_the_standard_says() {
        let scale = [2.0, 0.0, 0.0, 3.0, 0.0, 0.0];
        let shift = [1.0, 0.0, 0.0, 1.0, 10.0, 20.0];
        // `shift cm` then `scale cm`: the scale applies first.
        let ctm = multiply(&scale, &multiply(&shift, &IDENTITY));
        assert_eq!(ctm, [2.0, 0.0, 0.0, 3.0, 10.0, 20.0]);
    }

    #[test]
    fn one_bit_samples_unpack_to_gray() {
        let Some(Extracted::Pixels { samples, .. }) =
            samples(&[0b1010_0000, 0b0100_0000], 3, 2, 1, true)
        else {
            panic!("no samples");
        };
        assert_eq!(samples, [255, 0, 255, 0, 255, 0]);
        assert!(super::samples(&[0; 5], 3, 2, 3, false).is_none());
    }

    #[test]
    fn sizes_are_checked_side_by_side_and_in_pixels() {
        let limits = ImageLimits {
            max_pixels: 100,
            max_side: 20,
            ..ImageLimits::default()
        };
        let fits = |w, h| check_size(w, h, &limits).is_ok();
        assert!(fits(20, 5) && fits(5, 20) && fits(10, 10));
        assert!(!fits(20, 6) && !fits(6, 20));
        assert!(!fits(21, 1) && !fits(1, 21));
        assert!(!fits(0, 1) && !fits(1, 0));
    }

    #[test]
    fn jpeg_markers_before_the_frame_are_skipped() {
        // A frame header of 4 × 6 pixels and 3 components (one listed).
        let frame = |kind: u8| {
            vec![
                0xFF, kind, 0x00, 0x0B, 0x08, 0x00, 0x04, 0x00, 0x06, 0x03, 0x01, 0x11, 0x00,
            ]
        };
        let mut jpeg = vec![0xFF, 0xD8];
        // An application segment, fill bytes and a restart marker.
        jpeg.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x04, 0xAA, 0xBB, 0xFF, 0xFF, 0xD0]);
        let mut progressive = jpeg.clone();
        progressive.extend(frame(0xC2));
        assert!(jpeg_matches(&progressive, 6, 4, 3));
        // An arithmetic or lossless frame first: rendered, whatever follows.
        for kind in [0xC3, 0xC9, 0xCF] {
            let mut other = jpeg.clone();
            other.extend(frame(kind));
            other.extend(frame(0xC0));
            assert!(!jpeg_matches(&other, 6, 4, 3), "{kind:x}");
        }
        // A frame too short to hold its size, or not 8-bit.
        let mut short = jpeg.clone();
        short.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x06, 0x08, 0x00, 0x04, 0x00]);
        assert!(!jpeg_matches(&short, 6, 4, 3));
        let mut twelve = jpeg.clone();
        let mut f = frame(0xC0);
        f[4] = 12;
        twelve.extend(f);
        assert!(!jpeg_matches(&twelve, 6, 4, 3));
    }
}
