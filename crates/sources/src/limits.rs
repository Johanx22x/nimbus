// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Bounds for untrusted feed documents.

/// Bounds applied while parsing a feed or a capabilities document.
///
/// Documents over `max_document_bytes` or nested deeper than `max_depth`
/// are refused. Items past `max_items` are dropped and the feed is marked
/// truncated. Text fields are cut at `max_field_bytes` (on a character
/// boundary); text past the cut is never buffered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Largest document accepted, in bytes.
    pub max_document_bytes: usize,
    /// Most items (or capability categories) kept.
    pub max_items: usize,
    /// Longest text field kept, in bytes of UTF-8.
    pub max_field_bytes: usize,
    /// Deepest element nesting accepted.
    pub max_depth: usize,
    /// Most extra Torznab attributes kept per item.
    pub max_attributes: usize,
}

impl Limits {
    /// The bounds used by [`Default`]: 8 MiB, 2000 items, 4 KiB fields,
    /// 32 levels, 32 extra attributes.
    pub const DEFAULT: Self = Self {
        max_document_bytes: 8 * 1024 * 1024,
        max_items: 2000,
        max_field_bytes: 4096,
        max_depth: 32,
        max_attributes: 32,
    };
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}
