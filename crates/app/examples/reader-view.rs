// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Opens the reader on a generated, fictional CBZ, for development only.
//!
//! ```sh
//! cargo run -p app --example reader-view -- [--pages N] [--mode single|spread|webtoon] [--broken N]
//! ```
//!
//! The book is written to a temporary folder and deleted on exit. The
//! window hosts the reader the way the app will: full, docked beside a
//! stand-in screen, or as a mini card over it. Events are logged to stderr.

#[path = "../tests/fixtures/cbz.rs"]
mod cbz;

use std::{process::ExitCode, sync::Arc};

use app::{
    desktop::portal,
    i18n::Translate,
    images::{DEFAULT_BUDGET, ImageCache},
    prefs::{self, Prefs},
    reader_view::{self, Book, Mode, Presentation, ReaderEvent, ReaderView},
    settings::SettingsStore,
    theme::{FONT_PREFERENCE, Theme, pick_font},
};
use domain::ids::ChapterId;
use gpui::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement, Render,
    Styled, Window, WindowOptions, div,
};

struct Options {
    pages: usize,
    mode: Mode,
    broken: Option<usize>,
}

fn parse() -> Result<Options, String> {
    let mut options = Options {
        pages: 24,
        mode: Mode::Single,
        broken: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = args.next().ok_or_else(|| format!("{arg} needs a value"))?;
        match arg.as_str() {
            "--pages" => options.pages = value.parse().map_err(|_| "bad --pages")?,
            "--broken" => {
                let page: usize = value.parse().map_err(|_| "bad --broken")?;
                options.broken = Some(page.saturating_sub(1));
            }
            "--mode" => {
                options.mode = match value.as_str() {
                    "single" => Mode::Single,
                    "spread" => Mode::Spread,
                    "webtoon" => Mode::Webtoon,
                    _ => return Err("--mode is single, spread or webtoon".into()),
                }
            }
            _ => return Err(format!("unknown option {arg}")),
        }
    }
    if options.pages == 0 {
        return Err("--pages must be at least 1".into());
    }
    Ok(options)
}

/// Stands in for the app around the reader.
struct Host {
    reader: Entity<ReaderView>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let screen = div()
            .flex_1()
            .h_full()
            .p(theme.spacing.xl)
            .flex()
            .flex_col()
            .gap(theme.spacing.sm)
            .child(
                div()
                    .text_size(theme.text.headline)
                    .text_color(theme.colors.text)
                    .child(cx.t("library-title")),
            )
            .child(
                div()
                    .text_size(theme.text.small)
                    .text_color(theme.colors.text_muted)
                    .child(cx.t("library-hint")),
            );
        let reader = self.reader.clone();
        let root = div()
            .size_full()
            .bg(theme.colors.background)
            .font_family(theme.font_family.clone());
        match self.reader.read(cx).presentation() {
            Presentation::Full => root.child(reader),
            Presentation::Docked => root.flex().child(screen).child(reader),
            Presentation::Mini => root.relative().flex().child(screen).child(reader),
        }
    }
}

fn main() -> ExitCode {
    let options = match parse() {
        Ok(options) => options,
        Err(err) => {
            eprintln!("reader-view: {err}");
            return ExitCode::FAILURE;
        }
    };
    let dir = match tempfile::tempdir() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("reader-view: no temporary folder: {err}");
            return ExitCode::FAILURE;
        }
    };
    let path = dir.path().join("fictional-volume.cbz");
    cbz::write_cbz(&path, options.pages, 720, 1080, options.broken);
    let source = match reader::open(&path, reader::BookLimits::default()) {
        Ok(source) => source,
        Err(err) => {
            eprintln!("reader-view: {err}");
            return ExitCode::FAILURE;
        }
    };
    let book = Book {
        source: Arc::from(source),
        chapter: ChapterId::from_raw(1),
        key: "example".into(),
        title: "A Fictional Work".into(),
        chapter_label: "Chapter 1".into(),
    };

    gpui_platform::application().run(move |cx: &mut App| {
        cx.set_global(Prefs::new(SettingsStore::memory()));
        prefs::apply(cx);
        let font = pick_font(FONT_PREFERENCE, &cx.text_system().all_font_names());
        cx.set_global(Theme::shelf_dark(font));
        cx.bind_keys(reader_view::key_bindings());
        let motion = cx
            .background_executor()
            .spawn(async { portal::read_motion_preference() });
        cx.spawn(async move |cx| {
            let preference = motion.await;
            cx.update(|cx| Prefs::set_system_motion(preference, cx));
        })
        .detach();

        let images = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        let opened = cx.open_window(WindowOptions::default(), move |window, cx| {
            let reader = cx.new(|cx| ReaderView::new(book, 0, options.mode, images, cx));
            window.focus(&reader.focus_handle(cx), cx);
            cx.new(|cx| {
                cx.subscribe(&reader, |_, _, event: &ReaderEvent, cx| {
                    eprintln!("reader event: {event:?}");
                    match event {
                        ReaderEvent::Close => cx.quit(),
                        ReaderEvent::Dock | ReaderEvent::Mini | ReaderEvent::Expand => {
                            cx.notify();
                        }
                        _ => {}
                    }
                })
                .detach();
                Host { reader }
            })
        });
        cx.spawn(async move |cx| {
            if let Err(err) = opened.await {
                eprintln!("reader-view: cannot open a window: {err:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
    });
    drop(dir);
    ExitCode::SUCCESS
}
