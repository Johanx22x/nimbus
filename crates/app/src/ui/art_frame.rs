// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Artwork with layers over it, every one with the same corners.
//!
//! GPUI clips a box's children to a rectangle, never to its rounded
//! corners, so a rounded parent does not round what is drawn in it: the
//! image has to be rounded itself, and so does every layer drawn over it
//! that reaches its edge (a shade, a gradient, a tint). A layer with other
//! corners, or other bounds, than the image lets the image poke out at a
//! corner, or leaves its own corner standing past the image's. Nothing is
//! drawn under the image either: two shapes with the same rounded edge
//! blend their anti-aliased pixels, and the one under shows as a fringe.
//!
//! [`ArtFrame`] holds the corners once and gives them to the art (through
//! [`ArtFrame::corners`]) and to each layer, all laid over the same
//! bounds. A child flush inside a bordered box follows the border's inner
//! edge: round it by [`inner_radius`].

use gpui::{
    AnyElement, Corners, Div, InteractiveElement as _, IntoElement, ParentElement, Pixels, Styled,
    div, px,
};

/// The width of a hairline border, `border_1`.
pub const HAIRLINE: Pixels = px(1.0);

/// The radius of a child flush inside a box rounded `outer` with a
/// border `border` wide: the border's inner edge, so the child's corner
/// neither pokes over the border nor leaves a gap inside it.
#[must_use]
pub fn inner_radius(outer: Pixels, border: Pixels) -> Pixels {
    (outer - border).max(px(0.0))
}

/// All four corners rounded by `r`.
#[must_use]
pub fn all(r: Pixels) -> Corners<Pixels> {
    Corners::all(r)
}

/// Only the top corners rounded by `r`: art at the top of a card.
#[must_use]
pub fn top(r: Pixels) -> Corners<Pixels> {
    Corners {
        top_left: r,
        top_right: r,
        bottom_right: px(0.0),
        bottom_left: px(0.0),
    }
}

/// Only the left corners rounded by `r`: art at the left of a row.
#[must_use]
pub fn left(r: Pixels) -> Corners<Pixels> {
    Corners {
        top_left: r,
        top_right: px(0.0),
        bottom_right: px(0.0),
        bottom_left: r,
    }
}

/// Only the right corners rounded by `r`: art at the right of a row.
#[must_use]
pub fn right(r: Pixels) -> Corners<Pixels> {
    Corners {
        top_left: px(0.0),
        top_right: r,
        bottom_right: r,
        bottom_left: px(0.0),
    }
}

/// `element` with its corners rounded as `corners`.
pub fn round<E: Styled>(element: E, corners: Corners<Pixels>) -> E {
    element
        .rounded_tl(corners.top_left)
        .rounded_tr(corners.top_right)
        .rounded_br(corners.bottom_right)
        .rounded_bl(corners.bottom_left)
}

/// Artwork filling a box, with layers over it that share its corners and
/// its bounds, then children that sit inside it (chips, badges, a back
/// button) and so need no rounding of their own.
///
/// Build the art with [`ArtFrame::corners`]; size and place the frame
/// with the [`Styled`] methods of the [`Div`] that [`ArtFrame::render`]
/// gives. The frame draws no background of its own: see the module docs.
pub struct ArtFrame {
    corners: Corners<Pixels>,
    selector: Option<&'static str>,
    art: Option<AnyElement>,
    layers: Vec<(&'static str, Div)>,
    children: Vec<AnyElement>,
}

impl ArtFrame {
    /// A frame with `corners`.
    #[must_use]
    pub fn new(corners: impl Into<Corners<Pixels>>) -> Self {
        Self {
            corners: corners.into(),
            selector: None,
            art: None,
            layers: Vec::new(),
            children: Vec::new(),
        }
    }

    /// The corners: draw the art with them.
    #[must_use]
    pub fn corners(&self) -> Corners<Pixels> {
        self.corners
    }

    /// Names the frame for tests: the art is `{selector}-art` and each
    /// layer `{selector}-{name}`.
    #[must_use]
    pub fn selector(mut self, selector: &'static str) -> Self {
        self.selector = Some(selector);
        self
    }

    /// The art, drawn with [`ArtFrame::corners`].
    #[must_use]
    pub fn art(mut self, art: AnyElement) -> Self {
        self.art = Some(art);
        self
    }

    /// A layer over the art and the layers before it: `layer` (a shade,
    /// a gradient) is laid over the art's whole box with its corners.
    #[must_use]
    pub fn layer(mut self, name: &'static str, layer: Div) -> Self {
        self.layers.push((name, layer));
        self
    }

    /// Something over the art and its layers, inside its box, placed by
    /// the caller.
    #[must_use]
    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }

    /// The frame: a relative box rounded as the art, for its shadow.
    #[must_use]
    pub fn render(self) -> Div {
        let corners = self.corners;
        let fill = |selector: Option<String>| {
            let d = round(div().absolute().inset_0(), corners);
            #[cfg(test)]
            let d = testing::record(selector.as_deref(), d);
            match selector {
                Some(s) => d.debug_selector(move || s.clone()),
                None => d,
            }
        };
        let name = |part: &str| self.selector.map(|s| format!("{s}-{part}"));
        let art = self.art.map(|art| fill(name("art")).child(art));
        let layers: Vec<Div> = self
            .layers
            .into_iter()
            .map(|(part, layer)| {
                let d = round(layer.absolute().inset_0(), corners);
                let selector = name(part);
                #[cfg(test)]
                let d = testing::record(selector.as_deref(), d);
                match selector {
                    Some(s) => d.debug_selector(move || s.clone()),
                    None => d,
                }
            })
            .collect();
        round(div().relative(), corners)
            .children(art)
            .children(layers)
            .children(self.children)
    }
}

/// What frames were built with, for tests: GPUI's test bounds say where
/// a layer is, not how it is rounded.
#[cfg(test)]
pub(crate) mod testing {
    use std::{cell::RefCell, collections::HashMap};

    use gpui::{AbsoluteLength, Corners, Div, Pixels, Styled as _};

    thread_local! {
        static BUILT: RefCell<HashMap<String, Corners<Option<AbsoluteLength>>>> =
            RefCell::new(HashMap::new());
    }

    /// Notes the corner radii `part` (a frame's art or layer, by its
    /// selector) was given, as its style holds them.
    pub(super) fn record(part: Option<&str>, mut d: Div) -> Div {
        let Some(part) = part else { return d };
        let c = d.style().corner_radii.clone();
        let corners = Corners {
            top_left: c.top_left,
            top_right: c.top_right,
            bottom_right: c.bottom_right,
            bottom_left: c.bottom_left,
        };
        BUILT.with(|b| b.borrow_mut().insert(part.to_owned(), corners));
        d
    }

    /// The corners the frame part `selector` was last built with; `None`
    /// for a part never built, and for a corner left unrounded.
    pub(crate) fn corners_of(selector: &str) -> Option<Corners<Option<Pixels>>> {
        BUILT.with(|b| {
            b.borrow().get(selector).map(|c| {
                let px = |l: &Option<AbsoluteLength>| match l {
                    Some(AbsoluteLength::Pixels(p)) => Some(*p),
                    _ => None,
                };
                Corners {
                    top_left: px(&c.top_left),
                    top_right: px(&c.top_right),
                    bottom_right: px(&c.bottom_right),
                    bottom_left: px(&c.bottom_left),
                }
            })
        })
    }

    /// `corners` as [`corners_of`] gives them.
    pub(crate) fn expected(corners: Corners<Pixels>) -> Corners<Option<Pixels>> {
        Corners {
            top_left: Some(corners.top_left),
            top_right: Some(corners.top_right),
            bottom_right: Some(corners.bottom_right),
            bottom_left: Some(corners.bottom_left),
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Context, IntoElement, Render, TestAppContext, Window};

    use super::*;

    #[test]
    fn a_child_inside_a_border_follows_its_inner_edge() {
        assert_eq!(inner_radius(px(12.0), HAIRLINE), px(11.0));
        assert_eq!(inner_radius(px(12.0), px(2.0)), px(10.0));
        // A border wider than the radius leaves a square corner, never a
        // negative one.
        assert_eq!(inner_radius(px(1.0), px(3.0)), px(0.0));
    }

    #[test]
    fn the_side_helpers_round_only_their_side() {
        let r = px(8.0);
        let z = px(0.0);
        assert_eq!(all(r), Corners::all(r));
        let t = top(r);
        assert_eq!(
            (t.top_left, t.top_right, t.bottom_right, t.bottom_left),
            (r, r, z, z)
        );
        let l = left(r);
        assert_eq!(
            (l.top_left, l.top_right, l.bottom_right, l.bottom_left),
            (r, z, z, r)
        );
        let rt = right(r);
        assert_eq!(
            (rt.top_left, rt.top_right, rt.bottom_right, rt.bottom_left),
            (z, r, r, z)
        );
    }

    #[test]
    fn round_sets_every_corner() {
        let corners = Corners {
            top_left: px(1.0),
            top_right: px(2.0),
            bottom_right: px(3.0),
            bottom_left: px(4.0),
        };
        let mut d = round(div(), corners);
        let set = d.style().corner_radii.clone();
        let got = [
            set.top_left,
            set.top_right,
            set.bottom_right,
            set.bottom_left,
        ];
        let want = [1.0, 2.0, 3.0, 4.0].map(|v| Some(gpui::AbsoluteLength::Pixels(px(v))));
        assert_eq!(got, want);
    }

    #[test]
    fn the_frame_gives_the_art_its_corners() {
        let frame = ArtFrame::new(top(px(10.0)));
        assert_eq!(frame.corners(), top(px(10.0)));
        assert_eq!(ArtFrame::new(px(6.0)).corners(), all(px(6.0)));
    }

    /// A frame, padded inside a bordered card, with a shade and a chip.
    struct Probe;

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let frame = ArtFrame::new(top(px(12.0))).selector("probe");
            let art = round(div().size_full(), frame.corners()).into_any_element();
            div().p(px(20.0)).child(
                frame
                    .art(art)
                    .layer("shade", div())
                    .layer("tint", div())
                    .child(
                        div()
                            .debug_selector(|| "probe-chip".into())
                            .absolute()
                            .top(px(7.0))
                            .left(px(7.0))
                            .size(px(10.0)),
                    )
                    .render()
                    .debug_selector(|| "probe".into())
                    .w(px(160.0))
                    .h(px(90.0)),
            )
        }
    }

    #[gpui::test]
    fn every_layer_covers_exactly_the_arts_bounds(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| Probe);
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let frame = cx.debug_bounds("probe").expect("the frame");
        let art = cx.debug_bounds("probe-art").expect("the art");
        assert_eq!(art, frame);
        for layer in ["probe-shade", "probe-tint"] {
            assert_eq!(cx.debug_bounds(layer), Some(art), "{layer}");
        }
        // And every one is rounded as the frame.
        let want = testing::expected(top(px(12.0)));
        for part in ["probe-art", "probe-shade", "probe-tint"] {
            assert_eq!(testing::corners_of(part), Some(want), "{part}");
        }
        let chip = cx.debug_bounds("probe-chip").expect("the chip");
        assert!(art.contains(&chip.origin) && chip.right() <= art.right());
    }
}
