// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The video area (M4, ADR 0035): where the helper's frames show, in
//! the content column while a file plays in the window.
//!
//! The area is black, with the video's 16:9 rectangle fitted and
//! centred in it (`video::fit`). Once a frame is on the subsurface, that
//! rectangle is a hole: nothing of GPUI's is painted there, the root's
//! background included ([`Hole`]), and the window is transparent, so
//! the subsurface below shows through. Until then it is black too, and
//! the window opaque. GPUI draws again when a frame starts or stops
//! showing (`crate::in_window::keep_in_step`), so the area needs no
//! animation frames.
//!
//! Each frame the area is drawn, it tells the subsurface where it is
//! (`place`) and that GPUI is drawing (`painted`, the watchdog's clock).
//! When a session is on but the area is not drawn, the root hides the
//! subsurface ([`not_drawn`]).

use std::cell::Cell;
use std::rc::Rc;

use gpui::{Bounds, Hsla, Pixels, Window, fill, point, px, size};
#[cfg(target_os = "linux")]
use gpui::{IntoElement, Styled as _, canvas};

/// Where the video's hole is this frame, in window pixels: set while the
/// area is laid out, read when the root paints its background.
#[derive(Clone, Default)]
pub struct Hole(Rc<Cell<Option<Bounds<Pixels>>>>);

impl Hole {
    /// No hole this frame (until the area says otherwise).
    pub fn clear(&self) {
        self.0.set(None);
    }

    /// The hole this frame.
    #[must_use]
    pub fn get(&self) -> Option<Bounds<Pixels>> {
        self.0.get()
    }

    #[cfg(target_os = "linux")]
    fn set(&self, hole: Option<Bounds<Pixels>>) {
        self.0.set(hole);
    }
}

/// The area, filling its parent.
#[cfg(target_os = "linux")]
#[must_use]
pub fn video_area(surface: video::VideoSurface, hole: Hole) -> impl IntoElement {
    canvas(
        move |bounds, window, _| {
            let fitted = video::fit(whole_pixels(bounds));
            surface.painted();
            surface.place(fitted, window.scale_factor());
            let showing = surface.showing();
            let fitted = overlap(to_bounds(fitted), window.scale_factor());
            hole.set((showing && fitted.size.width > px(0.0)).then_some(fitted));
            showing.then_some(fitted)
        },
        |bounds, fitted, window, _| {
            paint_around(bounds, fitted, gpui::black(), window);
        },
    )
    .size_full()
}

/// No video in the window here (`crate::in_window`).
#[cfg(not(target_os = "linux"))]
#[must_use]
#[expect(
    clippy::needless_pass_by_value,
    reason = "the Linux one's signature; no value ever reaches it"
)]
pub fn video_area(surface: crate::in_window::Surface, _hole: Hole) -> gpui::Div {
    match surface {}
}

/// The hole for the video at `fitted`, at `scale`. At a fractional
/// scale, the video's edges fall inside physical pixels that the
/// compositor and GPUI each cover only in part, so the window's
/// backdrop showed through as a line around the video. There GPUI's
/// black overlaps the video by one logical pixel on each side.
///
/// Rejected: snapping the video to whole physical pixels. The viewport's
/// destination is in logical pixels, so that is possible only at some
/// positions and sizes, and a resize would jump.
#[must_use]
pub fn overlap(fitted: Bounds<Pixels>, scale: f32) -> Bounds<Pixels> {
    if scale.fract() == 0.0 || fitted.size.width <= px(2.0) || fitted.size.height <= px(2.0) {
        return fitted;
    }
    Bounds::new(
        point(fitted.origin.x + px(1.0), fitted.origin.y + px(1.0)),
        size(fitted.size.width - px(2.0), fitted.size.height - px(2.0)),
    )
}

/// A session is on but no area is drawn this frame: the subsurface is
/// unmapped, so no video shows over a screen that is not the player's.
#[cfg(target_os = "linux")]
pub fn not_drawn(surface: &video::VideoSurface, scale: f32) {
    if surface.live() {
        surface.place(video::Rect::default(), scale);
    }
}

/// No video in the window here (`crate::in_window`).
#[cfg(not(target_os = "linux"))]
pub fn not_drawn(surface: &crate::in_window::Surface, _scale: f32) {
    match *surface {}
}

/// Paints `bounds` in `colour`, all but `hole`.
pub fn paint_around(
    bounds: Bounds<Pixels>,
    hole: Option<Bounds<Pixels>>,
    colour: impl Into<Hsla>,
    window: &mut Window,
) {
    let colour = colour.into();
    for part in around(bounds, hole) {
        window.paint_quad(fill(part, colour));
    }
}

/// `bounds` less `hole`, as up to four rectangles: above, below, left
/// and right of it.
#[must_use]
pub fn around(bounds: Bounds<Pixels>, hole: Option<Bounds<Pixels>>) -> Vec<Bounds<Pixels>> {
    let Some(hole) = hole
        .map(|h| h.intersect(&bounds))
        .filter(|h| h.size.width > px(0.0) && h.size.height > px(0.0))
    else {
        return vec![bounds];
    };
    let (left, top) = (bounds.origin.x, bounds.origin.y);
    let (right, bottom) = (left + bounds.size.width, top + bounds.size.height);
    let (h_left, h_top) = (hole.origin.x, hole.origin.y);
    let (h_right, h_bottom) = (h_left + hole.size.width, h_top + hole.size.height);
    let rect = |x0: Pixels, y0: Pixels, x1: Pixels, y1: Pixels| {
        Bounds::new(point(x0, y0), size(x1 - x0, y1 - y0))
    };
    [
        rect(left, top, right, h_top),
        rect(left, h_bottom, right, bottom),
        rect(left, h_top, h_left, h_bottom),
        rect(h_right, h_top, right, h_bottom),
    ]
    .into_iter()
    .filter(|r| r.size.width > px(0.0) && r.size.height > px(0.0))
    .collect()
}

/// The whole logical pixels inside `bounds`.
#[cfg(target_os = "linux")]
#[expect(
    clippy::cast_possible_truncation,
    reason = "window coordinates, far inside i32"
)]
pub(crate) fn whole_pixels(bounds: Bounds<Pixels>) -> video::Rect {
    let x0 = f32::from(bounds.origin.x).ceil();
    let y0 = f32::from(bounds.origin.y).ceil();
    let x1 = f32::from(bounds.origin.x + bounds.size.width).floor();
    let y1 = f32::from(bounds.origin.y + bounds.size.height).floor();
    video::Rect {
        x: x0 as i32,
        y: y0 as i32,
        width: (x1 - x0).max(0.0) as i32,
        height: (y1 - y0).max(0.0) as i32,
    }
}

#[cfg(target_os = "linux")]
#[expect(clippy::cast_precision_loss, reason = "window coordinates")]
fn to_bounds(rect: video::Rect) -> Bounds<Pixels> {
    Bounds::new(
        point(px(rect.x as f32), px(rect.y as f32)),
        size(px(rect.width as f32), px(rect.height as f32)),
    )
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px, size};

    use super::{around, overlap};
    #[cfg(target_os = "linux")]
    use super::{not_drawn, whole_pixels};

    #[test]
    fn the_hole_overlaps_the_video_only_at_a_fractional_scale() {
        let fitted = b(10.0, 20.0, 640.0, 360.0);
        assert_eq!(overlap(fitted, 1.0), fitted);
        assert_eq!(overlap(fitted, 2.0), fitted);
        assert_eq!(overlap(fitted, 1.25), b(11.0, 21.0, 638.0, 358.0));
        let tiny = b(0.0, 0.0, 2.0, 2.0);
        assert_eq!(overlap(tiny, 1.5), tiny);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_live_session_not_drawn_is_hidden() {
        let surface = video::VideoSurface::without_wayland();
        not_drawn(&surface, 1.0);
        assert_eq!(surface.stats().placed, 0, "no session: nothing to hide");
        let _sink = surface.sink();
        surface.place(
            video::Rect {
                x: 0,
                y: 0,
                width: 640,
                height: 360,
            },
            1.0,
        );
        assert_eq!(surface.stats().placed, 1);
        not_drawn(&surface, 1.0);
        assert_eq!(surface.stats().placed, 2, "hidden");
        not_drawn(&surface, 1.0);
        assert_eq!(surface.stats().placed, 2, "already hidden");
    }

    fn b(x: f32, y: f32, w: f32, h: f32) -> Bounds<gpui::Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn the_background_goes_around_the_hole_and_never_under_it() {
        let all = b(0.0, 0.0, 100.0, 80.0);
        let hole = b(10.0, 20.0, 50.0, 30.0);
        let parts = around(all, Some(hole));
        assert_eq!(parts.len(), 4);
        // Every part misses the hole, and together they cover the rest.
        let area: f32 = parts
            .iter()
            .map(|p| {
                let common = p.intersect(&hole);
                assert!(
                    common.size.width <= px(0.0) || common.size.height <= px(0.0),
                    "{p:?}"
                );
                f32::from(p.size.width) * f32::from(p.size.height)
            })
            .sum();
        assert!((area - (100.0 * 80.0 - 50.0 * 30.0)).abs() < 0.01);
        // No hole: all of it.
        assert_eq!(around(all, None), vec![all]);
        // A hole flush with an edge leaves no empty part.
        assert_eq!(around(all, Some(b(0.0, 0.0, 100.0, 40.0))).len(), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_area_is_taken_in_whole_pixels_inside_it() {
        let r = whole_pixels(b(10.4, 20.0, 100.2, 50.9));
        assert_eq!((r.x, r.y, r.width, r.height), (11, 20, 99, 50));
    }
}
