// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! EPUB books whose pages are images: manga EPUBs and fixed layout.
//!
//! # What is read, and how
//!
//! The archive passes the same checks as a CBZ first. The EPUB parser then
//! sees only a copy of the package files (`mimetype`,
//! `META-INF/container.xml` and the `.opf` package documents), each under
//! [`BookLimits::max_document_size`] and all together under twice that: it
//! cannot reach a bomb that the checks did not cover. Page markup and
//! images are read through the checked archive.
//!
//! Each spine item, in order, gives at most one page: the item itself when
//! it is a raster image, or else the first `<img src>` or SVG
//! `<image href>` in its markup (XHTML or a standalone SVG page). Items
//! with no image, such as a text title page, are skipped. A repeated item
//! is repeated as a page, as fixed-layout books do with blank pages to
//! pair spreads; each document is still scanned only once. The spine may
//! list at most [`BookLimits::max_entries`] items, and the page markup read
//! at open has a budget of its own.
//!
//! # Reflowable text
//!
//! Reflowable text needs an HTML layout engine, which the manga reader does
//! not have. Showing only the illustrations of a text book would silently
//! drop its text, so a reflowable EPUB is refused with
//! [`ReaderError::ReflowableEpub`] as soon as one of its spine documents
//! carries real text, and also when it has no images at all. Fixed-layout
//! (`pre-paginated`) books are read as images whatever text they carry.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{Cursor, Write};
use std::path::Path;

use quick_xml::events::{BytesStart, Event};
use rbook::Epub;
use rbook::ebook::spine::PageDirection;
use zip::write::SimpleFileOptions;

use crate::archive::{GuardedZip, ReadSeek};
use crate::source::{check_index, extension, is_image_name};
use crate::{BookLimits, Direction, Page, PageSource, ReaderError};

/// Visible characters in one reflowable spine document beyond which it is a
/// text page rather than an image page with a caption or a page number.
const TEXT_PAGE_CHARS: usize = 200;

/// Page markup read at open may add up to this many times
/// [`BookLimits::max_document_size`]: 64 MiB by default, where a
/// 10,000-page fixed-layout book needs about 20 MiB.
const MARKUP_BUDGET_DOCUMENTS: u64 = 16;

/// An EPUB whose pages are images.
pub struct EpubSource {
    zip: GuardedZip,
    pages: Vec<Page>,
    /// Index into the checked archive's entries, per page.
    entries: Vec<usize>,
    direction: Option<Direction>,
}

impl EpubSource {
    /// Opens the EPUB at `path`.
    ///
    /// # Errors
    ///
    /// The archive limits, [`ReaderError::ReflowableEpub`],
    /// [`ReaderError::UnsupportedEpub`] or [`ReaderError::NoPages`].
    pub fn open(path: &Path, limits: BookLimits) -> Result<Self, ReaderError> {
        Self::from_zip(GuardedZip::open(path, limits)?, limits)
    }

    /// Opens an EPUB from any seekable reader, such as bytes in memory.
    ///
    /// # Errors
    ///
    /// As [`EpubSource::open`].
    pub fn from_reader(reader: Box<dyn ReadSeek>, limits: BookLimits) -> Result<Self, ReaderError> {
        Self::from_zip(GuardedZip::new(reader, limits)?, limits)
    }

    fn from_zip(zip: GuardedZip, limits: BookLimits) -> Result<Self, ReaderError> {
        let package = package_copy(&zip, limits)?;
        let epub = Epub::options()
            .strict(false)
            .skip_toc(true)
            .read(Cursor::new(package))
            .map_err(|e| ReaderError::UnsupportedEpub(e.to_string()))?;

        let fixed_layout = epub
            .metadata()
            .by_property("rendition:layout")
            .any(|m| m.value().trim() == "pre-paginated");
        let direction = match epub.spine().page_direction() {
            PageDirection::LeftToRight => Some(Direction::LeftToRight),
            PageDirection::RightToLeft => Some(Direction::RightToLeft),
            _ => None,
        };

        let spine_len = epub.spine().len() as u64;
        if spine_len > limits.max_entries {
            return Err(ReaderError::TooManyEntries {
                count: spine_len,
                limit: limits.max_entries,
            });
        }

        // A spine may list one document many times, on purpose: fixed-layout
        // books repeat a blank page to keep spreads paired. Every item is
        // a page, but each document is scanned once and pages share the
        // entry's name, so repeats cost neither decompression nor copies.
        let markup_budget = limits
            .max_document_size
            .saturating_mul(MARKUP_BUDGET_DOCUMENTS);
        let mut markup_read: u64 = 0;
        let mut scanned: HashMap<usize, Option<usize>> = HashMap::new();
        // The page each manifest item resolves to, so a repeated itemref
        // costs a lookup, not a decode and hash of its (maybe long) href.
        let mut resolved: HashMap<usize, Option<usize>> = HashMap::new();
        let mut pages = Vec::new();
        let mut entries = Vec::new();
        for item in epub.spine() {
            let Some(manifest) = item.manifest_entry() else {
                continue;
            };
            let page = if let Some(&page) = resolved.get(&manifest.index()) {
                page
            } else {
                let page = resolve_item(
                    &zip,
                    &manifest,
                    &mut scanned,
                    &mut markup_read,
                    markup_budget,
                    fixed_layout,
                    limits,
                )?;
                resolved.insert(manifest.index(), page);
                page
            };
            let Some(position) = page else {
                continue;
            };
            let entry = &zip.entries()[position];
            pages.push(Page {
                name: entry.name.clone(),
                size: Some(entry.size),
            });
            entries.push(position);
        }

        if pages.is_empty() {
            return Err(if fixed_layout {
                ReaderError::NoPages
            } else {
                ReaderError::ReflowableEpub
            });
        }
        Ok(Self {
            zip,
            pages,
            entries,
            direction,
        })
    }
}

impl std::fmt::Debug for EpubSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EpubSource")
            .field("pages", &self.pages.len())
            .finish_non_exhaustive()
    }
}

impl PageSource for EpubSource {
    fn pages(&self) -> &[Page] {
        &self.pages
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, ReaderError> {
        check_index(index, self.pages.len())?;
        self.zip
            .read(&self.zip.entries()[self.entries[index]], u64::MAX)
    }

    fn direction(&self) -> Option<Direction> {
        self.direction
    }
}

/// The archive position of the page image that one manifest item shows,
/// scanning its markup once per document.
fn resolve_item(
    zip: &GuardedZip,
    manifest: &rbook::epub::manifest::EpubManifestEntry<'_>,
    scanned: &mut HashMap<usize, Option<usize>>,
    markup_read: &mut u64,
    markup_budget: u64,
    fixed_layout: bool,
    limits: BookLimits,
) -> Result<Option<usize>, ReaderError> {
    let href = manifest.href().decode();
    let doc_name = href.trim_start_matches('/');
    let Some(doc) = zip.position(doc_name) else {
        return Ok(None);
    };
    let media_type = manifest.media_type();
    // SVG pages are markup that wraps an image, not images.
    let image = if media_type.starts_with("image/") && media_type != "image/svg+xml" {
        Some(doc)
    } else if let Some(&image) = scanned.get(&doc) {
        image
    } else {
        let entry = &zip.entries()[doc];
        *markup_read = markup_read.saturating_add(entry.size);
        if *markup_read > markup_budget {
            return Err(ReaderError::TotalSizeTooLarge {
                total: *markup_read,
                limit: markup_budget,
            });
        }
        let markup = zip.read(entry, limits.max_document_size)?;
        let scan = scan_markup(&markup);
        if !fixed_layout && scan.text_chars > TEXT_PAGE_CHARS {
            return Err(ReaderError::ReflowableEpub);
        }
        let image = scan
            .image
            .and_then(|reference| resolve(doc_name, &reference))
            .and_then(|name| zip.position(&name));
        scanned.insert(doc, image);
        image
    };
    Ok(image.filter(|&p| is_image_name(&zip.entries()[p].name)))
}

/// Copies the package files into a new in-memory archive for the EPUB
/// parser, each read under the document limit.
fn package_copy(zip: &GuardedZip, limits: BookLimits) -> Result<Vec<u8>, ReaderError> {
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let budget = limits.max_document_size.saturating_mul(2);
    let mut total: u64 = 0;
    let mut copied = false;
    for entry in zip.entries() {
        let package_file = &*entry.name == "mimetype"
            || &*entry.name == "META-INF/container.xml"
            || extension(&entry.name).as_deref() == Some("opf");
        if !package_file {
            continue;
        }
        total = total.saturating_add(entry.size);
        if total > budget {
            return Err(ReaderError::TotalSizeTooLarge {
                total,
                limit: budget,
            });
        }
        let bytes = zip.read(entry, limits.max_document_size)?;
        out.start_file(&*entry.name, options)
            .and_then(|()| out.write_all(&bytes).map_err(Into::into))
            .map_err(|e| ReaderError::UnsupportedEpub(e.to_string()))?;
        copied = true;
    }
    if !copied {
        return Err(ReaderError::UnsupportedEpub("no package document".into()));
    }
    out.finish()
        .map(Cursor::into_inner)
        .map_err(|e| ReaderError::UnsupportedEpub(e.to_string()))
}

/// What one spine document holds.
#[derive(Debug, Default, PartialEq, Eq)]
struct MarkupScan {
    /// The first image reference, as written.
    image: Option<String>,
    /// Visible characters in the body, outside scripts and styles.
    text_chars: usize,
}

/// Scans XHTML or SVG markup for its first image and its amount of text.
/// Malformed markup ends the scan with what was found so far.
fn scan_markup(markup: &[u8]) -> MarkupScan {
    let text = String::from_utf8_lossy(markup);
    let mut reader = quick_xml::Reader::from_str(&text);
    let mut scan = MarkupScan::default();
    let mut in_body = false;
    let mut skip_depth = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Start(tag)) => {
                let name = tag.local_name();
                match name.as_ref() {
                    "body" => in_body = true,
                    "script" | "style" | "title" => skip_depth += 1,
                    _ => {}
                }
                take_image(&tag, &mut scan);
            }
            Ok(Event::Empty(tag)) => take_image(&tag, &mut scan),
            Ok(Event::End(tag)) => match tag.local_name().as_ref() {
                "body" => in_body = false,
                "script" | "style" | "title" => skip_depth = skip_depth.saturating_sub(1),
                _ => {}
            },
            Ok(Event::Text(t)) if in_body && skip_depth == 0 => {
                scan.text_chars += t.chars().filter(|c| !c.is_whitespace()).count();
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    scan
}

fn take_image(tag: &BytesStart<'_>, scan: &mut MarkupScan) {
    if scan.image.is_some() {
        return;
    }
    let wanted: &[&str] = match tag.local_name().as_ref() {
        "img" => &["src"],
        "image" => &["href"],
        _ => return,
    };
    for attr in tag.attributes().flatten() {
        if wanted.contains(&attr.key.local_name().as_ref())
            && let Ok(value) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)
        {
            scan.image = Some(value.into_owned());
            return;
        }
    }
}

/// Resolves an image reference against the archive path of the document
/// that holds it. External, `data:` and root-escaping references give None.
fn resolve(doc_name: &str, reference: &str) -> Option<String> {
    let reference = reference.split(['#', '?']).next()?.trim();
    if reference.is_empty() || reference.contains(':') {
        return None;
    }
    let reference = percent_decode(reference)?;
    let mut parts: Vec<&str> = if reference.starts_with('/') {
        Vec::new()
    } else {
        let mut base: Vec<&str> = doc_name.split('/').collect();
        base.pop();
        base
    };
    for part in reference.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

/// Decodes `%XX` escapes; None when they do not form UTF-8.
fn percent_decode(s: &str) -> Option<Cow<'_, str>> {
    if !s.contains('%') {
        return Some(Cow::Borrowed(s));
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok().map(Cow::Owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_references() {
        assert_eq!(
            resolve("OEBPS/text/p1.xhtml", "../img/p%201.jpg").as_deref(),
            Some("OEBPS/img/p 1.jpg")
        );
        assert_eq!(resolve("p1.xhtml", "./a.png").as_deref(), Some("a.png"));
        assert_eq!(
            resolve("a/p1.xhtml", "/b/c.png").as_deref(),
            Some("b/c.png")
        );
        assert_eq!(resolve("p1.xhtml", "../../x.png"), None);
        assert_eq!(resolve("p1.xhtml", "data:image/png;base64,AAAA"), None);
        assert_eq!(resolve("p1.xhtml", "%zz.png"), None);
        assert_eq!(resolve("p1.xhtml", "%2"), None);
    }

    #[test]
    fn scan_finds_html_and_svg_images() {
        let html = br#"<html><head><title>A long title that is not body text</title></head>
            <body><div><img alt="" src="../i/p1.jpg"/></div><p>12</p></body></html>"#;
        assert_eq!(
            scan_markup(html),
            MarkupScan {
                image: Some("../i/p1.jpg".into()),
                text_chars: 2
            }
        );
        let svg = br#"<html><body><svg xmlns:xlink="http://www.w3.org/1999/xlink">
            <image width="10" height="10" xlink:href="p2.png"/></svg></body></html>"#;
        assert_eq!(scan_markup(svg).image.as_deref(), Some("p2.png"));
    }

    #[test]
    fn scan_survives_garbage() {
        assert_eq!(scan_markup(b"<<<\xff\xfe<img src=").image, None);
    }
}
