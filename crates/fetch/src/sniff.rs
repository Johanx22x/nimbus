// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The image type, decided from the first bytes. The `Content-Type`
//! header is never consulted.

/// The image formats the cache accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaType {
    /// JPEG (`FF D8 FF`).
    Jpeg,
    /// PNG (the 8-byte PNG signature).
    Png,
    /// WebP (`RIFF` .... `WEBP`).
    WebP,
    /// GIF (`GIF87a` or `GIF89a`).
    Gif,
}

impl MediaType {
    /// The MIME type, e.g. `image/png`.
    #[must_use]
    pub fn mime(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::WebP => "image/webp",
            Self::Gif => "image/gif",
        }
    }

    pub(crate) fn from_mime(s: &str) -> Option<Self> {
        [Self::Jpeg, Self::Png, Self::WebP, Self::Gif]
            .into_iter()
            .find(|m| m.mime() == s)
    }
}

/// Bytes [`sniff`] needs to decide.
pub(crate) const SNIFF_LEN: usize = 12;

/// The type of an image from its first [`SNIFF_LEN`] bytes, or `None`.
pub(crate) fn sniff(head: &[u8]) -> Option<MediaType> {
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(MediaType::Jpeg)
    } else if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(MediaType::Png)
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some(MediaType::Gif)
    } else if head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP" {
        Some(MediaType::WebP)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::image;

    #[test]
    fn the_four_formats_are_recognised() {
        for m in [
            MediaType::Jpeg,
            MediaType::Png,
            MediaType::WebP,
            MediaType::Gif,
        ] {
            assert_eq!(sniff(&image(m, 64)[..SNIFF_LEN]), Some(m), "{m:?}");
            assert_eq!(MediaType::from_mime(m.mime()), Some(m));
        }
    }

    #[test]
    fn anything_else_is_refused() {
        for head in [
            &b"<!DOCTYPE html><html>"[..],
            b"\x00\x00\x00\x1cftypavif",
            b"<svg xmlns=",
            b"BM6\x00\x00\x00\x00\x00",
            b"RIFF\x00\x00\x00\x00WAVE",
            b"GIF88a......",
            b"\x89PNG\r\n",
            b"",
        ] {
            assert_eq!(sniff(head), None, "{head:?}");
        }
    }
}
