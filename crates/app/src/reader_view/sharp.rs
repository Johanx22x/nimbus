// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sharper renders of zoomed pages a book draws itself, such as PDF pages
//! of vector content ([`PageSource::renders_page`]).
//!
//! A page is first read at its base size. Once the zoom has rested for
//! [`SHARPEN_DELAY`] with the page drawn larger than its pixels, it is
//! rendered again at the size it is drawn, rounded up to a zoom bucket
//! (half-octave steps over the base), through the image cache under a key
//! of its own per bucket: zooming back to a bucket finds it there. The
//! base image is drawn until the sharper one is ready, and the last sharp
//! one while another bucket's loads.
//!
//! One sharper render is in flight at a time, so it holds at most one of
//! the cache's two page decode slots and of the book's two renders: the
//! pages themselves always find the other. One no longer wanted that has
//! not started is dropped from the cache's queue; one that has started
//! runs to its end, as the source cannot stop it, and the next waits for
//! it. A page left behind is dropped by the source itself
//! ([`PageSource::want`]). A page whose sharper render failed, as one too
//! heavy to render larger within the time limit, is not asked again at
//! any bucket until it is read again or left behind.
//!
//! The size asked for stays within the texture limit on each side and
//! [`SHARP_PIXELS`] in all, the reader's own render cap; the reader then
//! holds it to its limits again.

use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, RenderImage, SharedString};
use reader::TargetSize;

use super::{Extent, Mode, ReaderView};
use crate::images::{ImageInput, ImageState};

/// How long the zoom must rest before a sharper render is asked for.
pub const SHARPEN_DELAY: Duration = Duration::from_millis(200);

/// Most pixels a sharper render is asked for, as the reader's own cap
/// (`reader::PdfLimits::max_render_pixels`).
pub const SHARP_PIXELS: u64 = 32 * 1024 * 1024;

/// How much larger than its pixels a page must be drawn before it is
/// rendered again.
const THRESHOLD: f32 = 1.1;

/// A sharper render of one page.
pub(super) struct Sharp {
    /// The bucket wanted now.
    bucket: u32,
    /// The bucket [`Sharp::shown`] was rendered for.
    ready: Option<u32>,
    /// The sharpest image ready, drawn in place of the base one.
    shown: Option<Arc<RenderImage>>,
}

/// The zoom bucket for a page whose base image is `base` pixels, drawn
/// `drawn` device pixels large: `b` renders it at 2^(b/2) times the base.
/// Within `max_side` pixels a side and `max_pixels` in all; `None` when
/// the base is sharp enough or no bucket fits.
pub(super) fn bucket(base: Extent, drawn: Extent, max_side: u32, max_pixels: u64) -> Option<u32> {
    if !(base.w > 0.0 && base.h > 0.0) {
        return None;
    }
    let ratio = (drawn.w / base.w).max(drawn.h / base.h);
    // Not a number counts as small enough.
    if ratio.is_nan() || ratio <= THRESHOLD {
        return None;
    }
    #[allow(clippy::cast_precision_loss)]
    let side = max_side as f32 / base.w.max(base.h);
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let pixels = (max_pixels as f64 / (f64::from(base.w) * f64::from(base.h))).sqrt() as f32;
    let cap = (2.0 * side.min(pixels).log2()).floor();
    let wanted = (2.0 * ratio.log2()).ceil();
    let b = wanted.min(cap);
    // At least 1 and at most a few dozen here, so the cast is exact.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (b >= 1.0).then_some(b as u32)
}

/// The box a page whose base image is `base` pixels is rendered into for
/// bucket `b`.
pub(super) fn target(base: Extent, b: u32) -> TargetSize {
    #[allow(clippy::cast_precision_loss)]
    let scale = 2f32.powf(b as f32 / 2.0);
    // Within the bucket's cap, so far below u32::MAX.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let side = |v: f32| ((v * scale).floor() as u32).max(1);
    TargetSize {
        max_width: side(base.w),
        max_height: side(base.h),
    }
}

impl ReaderView {
    /// The image cache key of page `index` rendered for bucket `b`.
    fn sharp_key(&self, index: usize, b: u32) -> SharedString {
        format!("reader:{}:{index}@{b}", self.book.key).into()
    }

    /// The pages drawn now that want a sharper render, with their bucket.
    pub(super) fn sharp_wanted(&self) -> Vec<(usize, u32)> {
        let boxes: Vec<(usize, Extent)> = if self.paging() == Mode::Webtoon {
            self.strip_visible
                .clone()
                .map(|i| (i, self.strip_box(i)))
                .collect()
        } else {
            self.visible().zip(self.view_boxes()).collect()
        };
        let device = self.device_scale;
        boxes
            .into_iter()
            .filter_map(|(index, drawn)| {
                if !self.decoded.contains_key(&index) || !self.book.source.renders_page(index) {
                    return None;
                }
                let base = *self.sizes.get(&index)?;
                let drawn = Extent::new(drawn.w * device, drawn.h * device);
                bucket(base, drawn, self.texture_limit, SHARP_PIXELS).map(|b| (index, b))
            })
            .collect()
    }

    /// After a frame: once what wants sharpening has stayed the same for
    /// [`SHARPEN_DELAY`], asks for it. Each change starts the wait again.
    pub(super) fn sharpen_later(&mut self, cx: &mut Context<Self>) {
        let wanted = self.sharp_wanted();
        if wanted == self.sharp_planned {
            return;
        }
        self.sharp_planned = wanted;
        self.sharpen = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SHARPEN_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                this.sharpen = None;
                this.sharpen_now(cx);
            });
        }));
    }

    /// Takes the sharper renders planned as wanted, lets go of the
    /// others, and asks for the next one.
    pub(super) fn sharpen_now(&mut self, cx: &mut Context<Self>) {
        let planned = self.sharp_planned.clone();
        let unplanned: Vec<usize> = self
            .sharp
            .keys()
            .copied()
            .filter(|i| !planned.iter().any(|(p, _)| p == i))
            .collect();
        for index in unplanned {
            self.drop_sharp(index, cx);
        }
        for (index, b) in planned {
            if self.sharp_failed.contains(&index) {
                continue;
            }
            self.sharp
                .entry(index)
                .and_modify(|s| s.bucket = b)
                .or_insert(Sharp {
                    bucket: b,
                    ready: None,
                    shown: None,
                });
        }
        self.sharp_next(cx);
    }

    /// Asks for the next sharper render wanted, unless one is in flight:
    /// one at a time, so that sharper renders take at most one of the
    /// cache's page decode slots, and of the book's renders, and the
    /// pages themselves always find the other.
    fn sharp_next(&mut self, cx: &mut Context<Self>) {
        loop {
            if let Some((index, b)) = self.sharp_flight {
                let key = self.sharp_key(index, b);
                let wanted = self.sharp.get(&index).is_some_and(|s| s.bucket == b);
                if wanted || self.images.read(cx).is_running(&key) {
                    // A render that started runs to its end: stopping it
                    // here would not stop the source.
                    return;
                }
                // Not started yet: it never will be.
                self.images.update(cx, |cache, cx| cache.forget(&key, cx));
                self.sharp_flight = None;
            }
            let next = self.sharp_planned.iter().copied().find(|(index, b)| {
                !self.sharp_failed.contains(index)
                    && self
                        .sharp
                        .get(index)
                        .is_some_and(|s| s.bucket == *b && s.ready != Some(*b))
            });
            let Some((index, b)) = next else {
                return;
            };
            let Some(base) = self.sizes.get(&index).copied() else {
                self.sharp.remove(&index);
                continue;
            };
            let source = Arc::clone(&self.book.source);
            let size = target(base, b);
            let key = self.sharp_key(index, b);
            let state = self.images.update(cx, |cache, cx| {
                cache.request(
                    key,
                    || {
                        ImageInput::Load(Arc::new(move || {
                            source.read_page_at(index, size).map_err(|e| e.to_string())
                        }))
                    },
                    cx,
                )
            });
            if matches!(state, ImageState::Loading) {
                self.sharp_flight = Some((index, b));
                return;
            }
            self.sharp_arrived(index, b, state, cx);
        }
    }

    /// Records what the cache says of page `index`'s render for bucket
    /// `b`, which is no longer in flight.
    fn sharp_arrived(&mut self, index: usize, b: u32, state: ImageState, cx: &mut Context<Self>) {
        match state {
            ImageState::Loading => {}
            ImageState::Ready(image) => {
                // Still drawn, if at another bucket now: sharper than its
                // base all the same, until the bucket wanted is ready.
                if let Some(sharp) = self.sharp.get_mut(&index) {
                    sharp.ready = Some(b);
                    sharp.shown = Some(image);
                    cx.notify();
                }
            }
            ImageState::Failed(err) => {
                tracing::debug!("page {index} could not be rendered sharper: {err}");
                let key = self.sharp_key(index, b);
                self.images.update(cx, |cache, cx| cache.forget(&key, cx));
                // A page too heavy to render larger in time is not asked
                // again, at any bucket, until it is read again or left
                // behind: each try would hold a render as long. One left
                // behind failed for that.
                if self.sharp.contains_key(&index) {
                    self.sharp_failed.insert(index);
                }
            }
        }
    }

    /// The image cache changed: takes the sharper render in flight if it
    /// ended, and asks for the next.
    pub(super) fn sharp_changed(&mut self, cx: &mut Context<Self>) {
        let Some((index, b)) = self.sharp_flight else {
            return;
        };
        let key = self.sharp_key(index, b);
        let state = self.images.update(cx, |cache, cx| {
            // Only ever asked for once it is queued, so never loaded
            // from here: a key the cache dropped fails.
            cache.request(
                key,
                || ImageInput::Load(Arc::new(|| Err("dropped".into()))),
                cx,
            )
        });
        if matches!(state, ImageState::Loading) {
            return;
        }
        self.sharp_flight = None;
        self.sharp_arrived(index, b, state, cx);
        self.sharp_next(cx);
    }

    /// Forgets the sharper render of page `index`; one in flight that has
    /// not started is dropped.
    pub(super) fn drop_sharp(&mut self, index: usize, cx: &mut Context<Self>) {
        self.sharp.remove(&index);
        if let Some((i, b)) = self.sharp_flight
            && i == index
        {
            let key = self.sharp_key(i, b);
            if !self.images.read(cx).is_running(&key) {
                self.images.update(cx, |cache, cx| cache.forget(&key, cx));
                self.sharp_flight = None;
            }
        }
    }

    /// Lets page `index` be rendered sharper again after a failure, as
    /// when it is read again or left behind.
    pub(super) fn forgive_sharp(&mut self, index: usize) {
        self.sharp_failed.remove(&index);
    }

    /// The sharper image to draw for page `index`, if one is ready.
    pub(super) fn sharp_image(&self, index: usize) -> Option<Arc<RenderImage>> {
        self.sharp.get(&index).and_then(|s| s.shown.clone())
    }

    /// The bucket page `index` is wanted at, for tests.
    #[cfg(test)]
    pub(crate) fn sharp_bucket(&self, index: usize) -> Option<u32> {
        self.sharp.get(&index).map(|s| s.bucket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: Extent = Extent::new(400.0, 600.0);

    #[test]
    fn a_page_drawn_at_its_size_or_smaller_is_not_rendered_again() {
        assert_eq!(bucket(BASE, BASE, 16_384, SHARP_PIXELS), None);
        assert_eq!(
            bucket(BASE, Extent::new(200.0, 300.0), 16_384, SHARP_PIXELS),
            None
        );
        // Within a tenth: not worth a render.
        assert_eq!(
            bucket(BASE, Extent::new(440.0, 660.0), 16_384, SHARP_PIXELS),
            None
        );
        // A size not known yet, on either side.
        for unknown in [
            Extent::default(),
            Extent::new(0.0, 600.0),
            Extent::new(400.0, 0.0),
        ] {
            assert_eq!(bucket(unknown, BASE, 16_384, SHARP_PIXELS), None);
        }
    }

    #[test]
    fn buckets_are_half_octaves_rounded_up() {
        let at = |scale: f32| {
            bucket(
                BASE,
                Extent::new(BASE.w * scale, BASE.h * scale),
                16_384,
                SHARP_PIXELS,
            )
        };
        assert_eq!(at(1.2), Some(1));
        assert_eq!(at(1.41), Some(1));
        assert_eq!(at(1.5), Some(2));
        assert_eq!(at(2.0), Some(2));
        assert_eq!(at(2.1), Some(3));
        assert_eq!(at(4.0), Some(4));
        // Either side counts: the larger share.
        assert_eq!(
            bucket(BASE, Extent::new(400.0, 1200.0), 16_384, SHARP_PIXELS),
            Some(2)
        );
    }

    #[test]
    fn buckets_stay_within_the_side_and_pixel_caps() {
        let huge = Extent::new(BASE.w * 50.0, BASE.h * 50.0);
        // 1000 px a side over a 600 px tall base: 1.67, one half octave.
        assert_eq!(bucket(BASE, huge, 1000, SHARP_PIXELS), Some(1));
        // 240,000 px base, 1,000,000 px cap: 2.04 a side, two.
        assert_eq!(bucket(BASE, huge, 16_384, 1_000_000), Some(2));
        // No room at all.
        assert_eq!(bucket(BASE, huge, 600, SHARP_PIXELS), None);
        let b = bucket(BASE, huge, 16_384, SHARP_PIXELS).unwrap();
        let t = target(BASE, b);
        assert!(u64::from(t.max_width) * u64::from(t.max_height) <= SHARP_PIXELS);
        assert!(t.max_height <= 16_384);
    }

    #[test]
    fn a_bucket_renders_at_its_scale_of_the_base() {
        assert_eq!(
            target(BASE, 2),
            TargetSize {
                max_width: 800,
                max_height: 1200
            }
        );
        assert_eq!(
            target(BASE, 1),
            TargetSize {
                max_width: 565,
                max_height: 848
            }
        );
    }

    #[test]
    fn the_pixel_cap_is_the_readers() {
        assert_eq!(SHARP_PIXELS, reader::PdfLimits::default().max_render_pixels);
    }
}
