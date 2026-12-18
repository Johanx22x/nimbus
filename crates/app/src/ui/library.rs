// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Library screen (placeholder): a long virtualised list, so smooth
//! scrolling and the image cache have something to work on until the
//! storage crate provides real entries.

use std::{io::Cursor, sync::Arc};

use fluent_bundle::FluentArgs;
use gpui::{
    Context, Entity, EventEmitter, ImageSource, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, UniformListScrollHandle, Window, div, img, px,
    uniform_list,
};

use super::{Navigate, headline, muted};
use crate::{
    i18n::Translate,
    images::{ImageCache, ImageInput, ImageState},
    nav::{Route, WorkKey},
    scroll::{SmoothScrollHandle, smooth_scroll},
    theme::Theme,
};

const ENTRIES: usize = 500;
const ROW_HEIGHT: f32 = 96.0;
const COVER: (u32, u32) = (56, 84);
const COVER_PX: (f32, f32) = (56.0, 84.0);
/// Distinct placeholder covers; entries reuse them, so the cache is hit.
const PLACEHOLDER_COVERS: usize = 12;

/// The library screen.
pub struct LibraryView {
    list: UniformListScrollHandle,
    smooth: SmoothScrollHandle,
    images: Entity<ImageCache>,
    covers: Vec<Arc<[u8]>>,
}

impl EventEmitter<Navigate> for LibraryView {}

impl LibraryView {
    /// A library that draws covers through `images`.
    pub fn new(images: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        let list = UniformListScrollHandle::new();
        let smooth = SmoothScrollHandle::from_handle(list.0.borrow().base_handle.clone());
        Self {
            list,
            smooth,
            images,
            covers: (0..PLACEHOLDER_COVERS).map(placeholder_cover).collect(),
        }
    }
}

impl Render for LibraryView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let list = uniform_list(
            "library",
            ENTRIES,
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                let theme = Theme::get(cx).clone();
                range
                    .map(|ix| {
                        let key = format!("placeholder-cover-{}", ix % PLACEHOLDER_COVERS);
                        let bytes = Arc::clone(&this.covers[ix % PLACEHOLDER_COVERS]);
                        let state = this.images.update(cx, |cache, cx| {
                            cache.request(key, || ImageInput::Bytes(bytes), cx)
                        });
                        let cover = match state {
                            ImageState::Ready(image) => img(ImageSource::Render(image))
                                .w(px(COVER_PX.0))
                                .h(px(COVER_PX.1))
                                .rounded(theme.radii.sm)
                                .into_any_element(),
                            _ => div()
                                .w(px(COVER_PX.0))
                                .h(px(COVER_PX.1))
                                .rounded(theme.radii.sm)
                                .bg(theme.colors.placeholder)
                                .into_any_element(),
                        };
                        let mut args = FluentArgs::new();
                        args.set("number", ix + 1);
                        let label = cx.t_args("library-item", &args);
                        let key = WorkKey::Local(domain::ids::WorkId::from_raw(
                            i64::try_from(ix).unwrap_or(0) + 1,
                        ));
                        div()
                            .id(ix)
                            .h(px(ROW_HEIGHT))
                            .px(theme.spacing.lg)
                            .flex()
                            .items_center()
                            .gap(theme.spacing.md)
                            .hover(|s| s.bg(theme.colors.surface_hover))
                            .cursor_pointer()
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(Navigate(Route::Work(key)));
                            }))
                            .child(cover)
                            .child(
                                div()
                                    .text_size(theme.text.body)
                                    .text_color(theme.colors.text)
                                    .child(label),
                            )
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.list)
        .flex_1();

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .p(theme.spacing.lg)
                    .flex()
                    .flex_col()
                    .gap(theme.spacing.xs)
                    .child(headline(cx.t("library-title"), cx))
                    .child(muted(cx.t("library-hint"), cx)),
            )
            .child(smooth_scroll(&self.smooth, list))
    }
}

/// A generated grey gradient: our own placeholder art.
fn placeholder_cover(ix: usize) -> Arc<[u8]> {
    let base = 48 + u8::try_from(ix * 11 % 64).unwrap_or(0);
    let image = image::RgbaImage::from_fn(COVER.0, COVER.1, |_, y| {
        let v = base.saturating_add(u8::try_from(y * 48 / COVER.1).unwrap_or(48));
        image::Rgba([v, v, v, 0xff])
    });
    let mut out = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encoding an in-memory image cannot fail");
    out.into()
}
