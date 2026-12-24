// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Loops over every pixel of a decoded image, kept apart from the app so
//! the workspace can build them optimised in debug builds too (see the
//! `[profile.dev.package.pixels]` section of the workspace manifest): an
//! unoptimised loop over a cover's 345,600 pixels took longer than
//! decoding the cover itself.

/// Turns 8-bit RGBA pixels into BGRA in place, the order GPUI's sprite
/// atlas takes, by swapping each pixel's red and blue. A trailing partial
/// pixel is left as it is.
pub fn rgba_to_bgra(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let v = u32::from_le_bytes(*pixel);
        // Green and alpha stay; red (byte 0) and blue (byte 2) trade places.
        let swapped = (v & 0xff00_ff00) | ((v & 0x0000_00ff) << 16) | ((v >> 16) & 0x0000_00ff);
        *pixel = swapped.to_le_bytes();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn red_and_blue_trade_places_and_the_rest_stays() {
        let mut pixels = vec![1, 2, 3, 4, 10, 20, 30, 40, 9];
        rgba_to_bgra(&mut pixels);
        assert_eq!(pixels, [3, 2, 1, 4, 30, 20, 10, 40, 9]);
        rgba_to_bgra(&mut []);
    }
}
