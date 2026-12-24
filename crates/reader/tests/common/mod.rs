// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Fixtures built at test time: images, ZIP archives and EPUBs. Nothing
//! here is read from disk, and every name and text is made up.

#![allow(dead_code)]

pub mod pdf;

use std::fmt::Write as _;
use std::io::{Cursor, Write};

use image::{DynamicImage, ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

/// A test image with a gradient and a stripe pattern, so encoders have
/// real work to do.
pub fn pattern_rgb(width: u32, height: u32) -> RgbImage {
    RgbImage::from_fn(width, height, |x, y| {
        let stripe = if (x / 7 + y / 11) % 2 == 0 { 40 } else { 0 };
        #[allow(clippy::cast_possible_truncation)]
        Rgb([
            ((x * 255 / width.max(1)) as u8).saturating_add(stripe),
            (y * 255 / height.max(1)) as u8,
            ((x ^ y) & 0xff) as u8,
        ])
    })
}

/// Encodes an image in `format`.
pub fn encode(image: &DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, format).expect("encode fixture");
    out.into_inner()
}

pub fn png(width: u32, height: u32) -> Vec<u8> {
    encode(
        &DynamicImage::ImageRgba8(RgbaImage::from_pixel(width, height, Rgba([1, 2, 3, 255]))),
        ImageFormat::Png,
    )
}

pub fn jpeg(width: u32, height: u32) -> Vec<u8> {
    encode(
        &DynamicImage::ImageRgb8(pattern_rgb(width, height)),
        ImageFormat::Jpeg,
    )
}

/// One archive entry.
pub struct Item<'a> {
    pub name: &'a str,
    pub data: Vec<u8>,
    pub method: CompressionMethod,
}

pub fn stored(name: &str, data: Vec<u8>) -> Item<'_> {
    Item {
        name,
        data,
        method: CompressionMethod::Stored,
    }
}

pub fn deflated(name: &str, data: Vec<u8>) -> Item<'_> {
    Item {
        name,
        data,
        method: CompressionMethod::Deflated,
    }
}

/// A ZIP archive of the given entries, in order.
pub fn zip(items: &[Item<'_>]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for item in items {
        let options = SimpleFileOptions::default()
            .compression_method(item.method)
            .large_file(item.data.len() > u32::MAX as usize / 2);
        writer.start_file(item.name, options).expect("start entry");
        writer.write_all(&item.data).expect("write entry");
    }
    writer.finish().expect("finish zip").into_inner()
}

/// A ZIP with one deflated entry of `size` zero bytes, written in chunks
/// so the fixture never holds the expanded data.
pub fn zeros_zip(name: &str, size: usize) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .large_file(size >= u32::MAX as usize);
    writer.start_file(name, options).expect("start entry");
    let chunk = vec![0u8; 1 << 20];
    let mut left = size;
    while left > 0 {
        let n = left.min(chunk.len());
        writer.write_all(&chunk[..n]).expect("write zeros");
        left -= n;
    }
    writer.finish().expect("finish zip").into_inner()
}

/// Replaces every occurrence of `from` with `to` (same length), in both the
/// local headers and the central directory.
pub fn patch(bytes: &mut [u8], from: &[u8], to: &[u8]) -> usize {
    assert_eq!(from.len(), to.len());
    let mut count = 0;
    let mut i = 0;
    while i + from.len() <= bytes.len() {
        if &bytes[i..i + from.len()] == from {
            bytes[i..i + from.len()].copy_from_slice(to);
            count += 1;
            i += from.len();
        } else {
            i += 1;
        }
    }
    count
}

/// Offsets of every central directory header (`PK\x01\x02`).
pub fn central_headers(bytes: &[u8]) -> Vec<usize> {
    bytes
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == b"PK\x01\x02")
        .map(|(i, _)| i)
        .collect()
}

/// Offsets of every local file header (`PK\x03\x04`).
pub fn local_headers(bytes: &[u8]) -> Vec<usize> {
    bytes
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == b"PK\x03\x04")
        .map(|(i, _)| i)
        .collect()
}

/// How an EPUB fixture lays out its pages.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EpubStyle {
    /// Fixed layout, one XHTML page per image.
    FixedXhtml,
    /// Fixed layout, one XHTML page per image drawn through SVG `<image>`.
    FixedSvg,
    /// Reflowable, one XHTML page per image and no text.
    ReflowableImages,
    /// Reflowable, the images themselves in the spine.
    ImageSpine,
    /// Reflowable text chapters with an illustration each.
    ReflowableText,
}

/// An EPUB 3 with one page per image, in the given order.
pub fn epub(style: EpubStyle, images: &[Vec<u8>], rtl: bool) -> Vec<u8> {
    let layout = match style {
        EpubStyle::FixedXhtml | EpubStyle::FixedSvg => {
            r#"<meta property="rendition:layout">pre-paginated</meta>"#
        }
        _ => "",
    };
    let mut manifest = String::new();
    let mut spine = String::new();
    let mut docs: Vec<(String, Vec<u8>)> = Vec::new();
    for (i, data) in images.iter().enumerate() {
        let n = i + 1;
        let image_href = format!("images/page {n:03}.png");
        let image_encoded = format!("images/page%20{n:03}.png");
        let _ = write!(
            manifest,
            r#"<item id="img{n}" href="{image_encoded}" media-type="image/png"/>"#
        );
        docs.push((format!("OEBPS/{image_href}"), data.clone()));
        if style == EpubStyle::ImageSpine {
            let _ = write!(spine, r#"<itemref idref="img{n}"/>"#);
            continue;
        }
        let body = match style {
            EpubStyle::FixedSvg => format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><image width="10" height="10" xlink:href="../{image_encoded}"/></svg>"#
            ),
            EpubStyle::ReflowableText => format!(
                r#"<h1>Part {n}</h1><p>{}</p><img src="../{image_encoded}" alt=""/>"#,
                "The quiet lighthouse keeper counted the waves again. ".repeat(10)
            ),
            _ => format!(r#"<div><img src="../{image_encoded}" alt=""/></div>"#),
        };
        let xhtml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml"><head><title>Page {n}</title></head><body>{body}</body></html>"#
        );
        let _ = write!(
            manifest,
            r#"<item id="p{n}" href="text/p{n}.xhtml" media-type="application/xhtml+xml"/>"#
        );
        let _ = write!(spine, r#"<itemref idref="p{n}"/>"#);
        docs.push((format!("OEBPS/text/p{n}.xhtml"), xhtml.into_bytes()));
    }
    let direction = if rtl {
        r#" page-progression-direction="rtl""#
    } else {
        ""
    };
    let opf = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
<dc:identifier id="uid">urn:uuid:00000000-0000-4000-8000-000000000000</dc:identifier>
<dc:title>The Paper Lantern Atlas</dc:title><dc:language>en</dc:language>
<meta property="dcterms:modified">2026-01-01T00:00:00Z</meta>{layout}
</metadata>
<manifest>{manifest}</manifest>
<spine{direction}>{spine}</spine>
</package>"#
    );
    let container = r#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
<rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;

    let mut items = vec![
        stored("mimetype", b"application/epub+zip".to_vec()),
        deflated("META-INF/container.xml", container.as_bytes().to_vec()),
        deflated("OEBPS/content.opf", opf.into_bytes()),
    ];
    for (name, data) in &docs {
        items.push(deflated(name, data.clone()));
    }
    zip(&items)
}

/// CRC-32 (IEEE), for hand-built PNG chunks.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A PNG that is only a signature and a valid IHDR claiming the given
/// size, followed by an empty IDAT and IEND.
pub fn png_header_only(width: u32, height: u32) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    // 8-bit RGBA, deflate, adaptive filter, no interlace.
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &[]);
    chunk(b"IEND", &[]);
    out
}
