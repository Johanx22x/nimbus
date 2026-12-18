// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Limits applied to every untrusted book and image.
//!
//! The defaults are generous for real manga (a volume is a few hundred
//! pages of a few megabytes each) and small enough that a hostile file
//! cannot exhaust memory or disk.

/// Limits on archives (CBZ, EPUB) and folders.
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
