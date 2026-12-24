// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Limits applied to every untrusted book and image.
//!
//! The defaults are generous for real manga (a volume is a few hundred
//! pages of a few megabytes each) and small enough that a hostile file
//! cannot exhaust memory or disk.

/// Limits on archives (CBZ, EPUB), PDFs and folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BookLimits {
    /// Most entries an archive or folder may list, pages or not.
    pub max_entries: u64,
    /// Most bytes all entries of an archive may declare, uncompressed.
    pub max_total_uncompressed: u64,
    /// Most bytes one entry or file may hold.
    pub max_entry_size: u64,
    /// Highest uncompressed-to-compressed ratio for one entry.
    pub max_compression_ratio: u64,
    /// Entries up to this size skip the ratio check: they cannot do harm,
    /// and tiny text files compress far better than images.
    pub ratio_check_min_size: u64,
    /// Most bytes the central directory of an archive may declare. It is
    /// held in memory whole; 10,000 entries with long names take ~1 MiB.
    pub max_directory_size: u64,
    /// Most bytes one EPUB text document (package, page markup) may hold;
    /// the package files together may hold twice this.
    pub max_document_size: u64,
    /// Limits on PDF files.
    pub pdf: PdfLimits,
}

impl Default for BookLimits {
    fn default() -> Self {
        Self {
            max_entries: 10_000,
            max_total_uncompressed: 2 * 1024 * 1024 * 1024,
            max_entry_size: 64 * 1024 * 1024,
            max_compression_ratio: 100,
            ratio_check_min_size: 1024 * 1024,
            max_directory_size: 16 * 1024 * 1024,
            max_document_size: 4 * 1024 * 1024,
            pdf: PdfLimits::default(),
        }
    }
}

/// Limits on PDF files. A PDF is read into memory whole, and its streams
/// are decompressed by the PDF library without a limit of its own, so the
/// file and every stream in it are checked first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PdfLimits {
    /// Most bytes the file may hold.
    pub max_file_size: u64,
    /// Most pages the file may have.
    pub max_pages: usize,
    /// Most bytes any filter of one stream may produce.
    pub max_stream_size: u64,
    /// Most bytes every filter of every stream of the file may produce
    /// together.
    pub max_total_streams: u64,
    /// Most streams the file may hold.
    pub max_streams: usize,
    /// The box a page drawn from vector content is rendered into, before
    /// any zoom asks for a larger one.
    pub render_width: u32,
    /// See [`PdfLimits::render_width`].
    pub render_height: u32,
    /// Most pixels a rendered page may have, whatever size is asked for.
    pub max_render_pixels: u64,
    /// Longest one page may take to render; the page fails after it.
    pub render_timeout_ms: u64,
    /// Most objects looked at when checking what a page draws.
    pub max_page_objects: usize,
}

impl Default for PdfLimits {
    fn default() -> Self {
        Self {
            // A volume of 200 scanned pages at 2 MB each is 400 MB.
            max_file_size: 1024 * 1024 * 1024,
            max_pages: 5_000,
            max_stream_size: 256 * 1024 * 1024,
            max_total_streams: 4 * 1024 * 1024 * 1024,
            max_streams: 1_000_000,
            // The size of a 300 dpi scan of a tankobon page.
            render_width: 1_600,
            render_height: 2_400,
            // 32 Mpx: RGBA at that size is 128 MiB.
            max_render_pixels: 32 * 1024 * 1024,
            render_timeout_ms: 10_000,
            max_page_objects: 10_000,
        }
    }
}

/// Limits on decoding one image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageLimits {
    /// Most pixels (width × height) an image may declare.
    pub max_pixels: u64,
    /// Longest side an image may declare, in pixels.
    pub max_side: u32,
    /// Most bytes the decoder may allocate at once.
    pub max_alloc: u64,
}

impl Default for ImageLimits {
    fn default() -> Self {
        // 64 Mpx covers a 2-page spread at print resolution; RGBA at that
        // size is 256 MiB, and the decoder may hold one more copy.
        Self {
            max_pixels: 64 * 1024 * 1024,
            max_side: 32_768,
            max_alloc: 512 * 1024 * 1024,
        }
    }
}
