// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The vertical strip's geometry. The strip remembers where it is as an
//! [`Anchor`], a page and how far into it the top edge sits, rather than
//! as pixels: pages change height as they load and when the window is
//! resized, and the page being read must stay where it is.

use std::ops::Range;

/// A position in the strip: the page at the top edge and the fraction of
/// it scrolled past.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Anchor {
    /// The page at the top edge.
    pub page: usize,
    /// How much of it is above the edge, from 0 to 1.
    pub fraction: f32,
}

impl Anchor {
    /// The top of `page`.
    #[must_use]
    pub const fn top_of(page: usize) -> Self {
        Self {
            page,
            fraction: 0.0,
        }
    }
}

/// Page tops laid out one under another.
#[derive(Clone, Debug)]
pub struct Strip {
    /// `tops[i]` is the top of page `i`; one more entry ends the last page.
    tops: Vec<f32>,
}

impl Default for Strip {
    /// A strip without pages.
    fn default() -> Self {
        Self { tops: vec![0.0] }
    }
}

impl Strip {
    /// A strip of pages with these heights.
    pub fn new(heights: impl IntoIterator<Item = f32>) -> Self {
        let mut tops = vec![0.0];
        let mut y = 0.0;
        for h in heights {
            y += h.max(0.0);
            tops.push(y);
        }
        Self { tops }
    }

    /// The number of pages.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tops.len() - 1
    }

    /// Whether there are no pages.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The strip's height.
    #[must_use]
    pub fn total(&self) -> f32 {
        self.tops.last().copied().unwrap_or(0.0)
    }

    /// The top of page `index`.
    #[must_use]
    pub fn top(&self, index: usize) -> f32 {
        self.tops[index.min(self.len())]
    }

    /// The height of page `index`.
    #[must_use]
    pub fn height(&self, index: usize) -> f32 {
        if index >= self.len() {
            return 0.0;
        }
        self.tops[index + 1] - self.tops[index]
    }

    /// The farthest the top edge goes for a viewport `view` tall.
    #[must_use]
    pub fn max_offset(&self, view: f32) -> f32 {
        (self.total() - view).max(0.0)
    }

    /// The offset of `anchor`, kept within the strip.
    #[must_use]
    pub fn offset_of(&self, anchor: Anchor, view: f32) -> f32 {
        if self.is_empty() {
            return 0.0;
        }
        let page = anchor.page.min(self.len() - 1);
        (self.top(page) + anchor.fraction * self.height(page)).clamp(0.0, self.max_offset(view))
    }

    /// The anchor at `offset`.
    #[must_use]
    pub fn anchor_at(&self, offset: f32) -> Anchor {
        if self.is_empty() {
            return Anchor::default();
        }
        // The first page that ends below the offset, so that of pages
        // sharing a top (empty ones) the first wins. Past the end: the last
        // page, or the first when every page is empty.
        let ends_below = self.tops[1..].partition_point(|bottom| *bottom <= offset);
        let page = if ends_below < self.len() {
            ends_below
        } else if self.total() > 0.0 {
            self.len() - 1
        } else {
            0
        };
        let height = self.height(page);
        let fraction = if height > 0.0 {
            ((offset - self.top(page)) / height).clamp(0.0, 1.0)
        } else {
            0.0
        };
        Anchor { page, fraction }
    }

    /// Whether a viewport at `offset` shows the end of the strip.
    #[must_use]
    pub fn at_end(&self, offset: f32, view: f32) -> bool {
        offset >= self.max_offset(view) - 0.5
    }

    /// The pages a viewport `view` tall at `offset` touches.
    #[must_use]
    pub fn visible(&self, offset: f32, view: f32) -> Range<usize> {
        if self.is_empty() {
            return 0..0;
        }
        let first = self.anchor_at(offset).page;
        let bottom = offset + view;
        let end = self
            .tops
            .partition_point(|top| *top < bottom)
            .min(self.len());
        first..end.max(first + 1)
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;

    #[test]
    fn anchors_and_offsets_agree() {
        let strip = Strip::new([100.0, 200.0, 50.0, 400.0]);
        assert_eq!(strip.total(), 750.0);
        assert_eq!(strip.anchor_at(0.0), Anchor::top_of(0));
        assert_eq!(
            strip.anchor_at(200.0),
            Anchor {
                page: 1,
                fraction: 0.5
            }
        );
        assert_eq!(strip.anchor_at(300.0), Anchor::top_of(2));
        let anchor = strip.anchor_at(400.0);
        assert_eq!(strip.offset_of(anchor, 0.0), 400.0);
        // Past the end, the offset stops where the last page fills the view.
        assert_eq!(strip.offset_of(Anchor::top_of(3), 300.0), 350.0);
        assert_eq!(strip.offset_of(Anchor::top_of(3), 500.0), 250.0);
        assert!(strip.at_end(250.0, 500.0));
        assert!(!strip.at_end(200.0, 500.0));
    }

    #[test]
    fn an_anchor_survives_pages_changing_height() {
        let before = Strip::new([100.0; 40]);
        let anchor = before.anchor_at(before.top(30) + 25.0);
        // The pages above load and grow; the anchor still names page 30.
        let after = Strip::new((0..40).map(|i| if i < 30 { 900.0 } else { 100.0 }));
        let offset = after.offset_of(anchor, 500.0);
        assert_eq!(after.anchor_at(offset), anchor);
    }

    #[test]
    fn tied_tops_resolve_to_the_first_page() {
        // Before layout every page is empty: the strip is at page 0, not
        // at the last of the pages that all start at 0.
        let empty = Strip::new([0.0; 40]);
        assert_eq!(empty.anchor_at(0.0), Anchor::top_of(0));
        assert_eq!(empty.visible(0.0, 0.0), 0..1);
        // An empty page before a real one gives way to it.
        let strip = Strip::new([0.0, 100.0, 100.0]);
        assert_eq!(strip.anchor_at(0.0), Anchor::top_of(1));
        assert_eq!(strip.anchor_at(250.0).page, 2);
        assert_eq!(strip.anchor_at(100.0), Anchor::top_of(2));
        assert!(Strip::default().is_empty());
    }

    #[test]
    fn the_visible_range_covers_the_viewport() {
        let strip = Strip::new([100.0; 10]);
        assert_eq!(strip.visible(0.0, 250.0), 0..3);
        assert_eq!(strip.visible(150.0, 100.0), 1..3);
        assert_eq!(strip.visible(900.0, 500.0), 9..10);
        assert_eq!(Strip::new([]).visible(0.0, 100.0), 0..0);
        assert_eq!(Strip::new([]).offset_of(Anchor::top_of(4), 100.0), 0.0);
    }
}
