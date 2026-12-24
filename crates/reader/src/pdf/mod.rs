// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! PDF books: each page is either its scanned image, taken out as stored,
//! or the page rendered with hayro (ADR 0027).
//!
//! A page that is nothing but one upright image covering it, stored as a
//! Huffman JPEG or as Flate or raw gray or RGB samples, is taken out
//! without loss: a JPEG passes through to the reader's decoder untouched,
//! and samples are handed over as a PNG. Every other page is rendered on
//! a thread of its own, at [`PdfLimits::render_width`] ×
//! [`PdfLimits::render_height`] or the size asked for
//! ([`PageSource::read_page_at`]), and handed over as a PNG.
//!
//! The file is untrusted. Before the library parses it, it is held to a
//! size, every stream in it is decompressed here under a cap
//! ([`guard`]), and an encrypted file is refused as protected. Before a
//! page renders, every image it reaches is held to [`ImageLimits`] by its
//! declared size. A render that takes longer than
//! [`PdfLimits::render_timeout_ms`] fails the page; the library cannot be
//! stopped midway, so its thread finishes on its own and at most
//! [`MAX_RENDERS`] run at once per book and [`MAX_RENDERS_IN_ALL`] in the
//! process, stuck ones included. Pages the
//! reader stops wanting ([`PageSource::want`]) are dropped while they wait
//! for a render slot. A panic in the library fails the page or the open.

mod guard;
mod page;
mod render;

use std::io::{Cursor, Read};
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use hayro::hayro_syntax::page::PageLimits;
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use image::ExtendedColorType;
use image::ImageEncoder as _;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};

use crate::source::check_index;
use crate::{BookLimits, ImageLimits, Page, PageSource, PdfLimits, ReaderError, TargetSize};

use page::Extracted;

/// Renders running at once for one book, stuck ones included.
pub const MAX_RENDERS: usize = 2;

/// Renders running at once in the whole process, stuck ones included: a
/// render that timed out keeps its thread, a core and its book's file in
/// memory until it ends, and covers open one book after another.
pub const MAX_RENDERS_IN_ALL: usize = 4;

/// The render slots every book shares.
static POOL: LazyLock<Arc<Pool>> = LazyLock::new(|| Arc::new(Pool::new(MAX_RENDERS_IN_ALL)));

/// Render slots shared by books: how many run in all, and the limit.
pub(crate) struct Pool {
    running: Mutex<usize>,
    freed: Condvar,
    size: usize,
}

impl Pool {
    pub(crate) fn new(size: usize) -> Self {
        Self {
            running: Mutex::new(0),
            freed: Condvar::new(),
            size,
        }
    }
}

/// How often a wait for a render looks at the clock and at what the
/// reader still wants.
const TICK: Duration = Duration::from_millis(25);

/// Stack for a render thread: the page check walks nested objects.
const RENDER_STACK: usize = 16 * 1024 * 1024;

/// Whether `head`, the start of a file, is a PDF: the header may follow up
/// to 1024 bytes of other data, as readers accept (ISO 32000-1, annex H).
#[must_use]
pub fn is_pdf(head: &[u8]) -> bool {
    head.get(..1024)
        .unwrap_or(head)
        .windows(5)
        .any(|w| w == b"%PDF-")
}

/// A PDF whose pages are read as images.
pub struct PdfSource {
    shared: Arc<Shared>,
    pages: Vec<Page>,
}

struct Shared {
    pdf: Pdf,
    pdf_limits: PdfLimits,
    image_limits: ImageLimits,
    /// Renders of this book running now, finished or not; changed only
    /// under the pool's lock.
    running: AtomicUsize,
    pool: Arc<Pool>,
    /// The pages the reader wants, and a count of how often it said so.
    wanted: Mutex<Range<usize>>,
    wanted_generation: AtomicU64,
    /// By page: rendered from vector content when last read.
    rendered: Vec<AtomicBool>,
}

impl PdfSource {
    /// Opens the PDF at `path`.
    ///
    /// # Errors
    ///
    /// [`ReaderError::FileTooLarge`], [`ReaderError::Protected`],
    /// [`ReaderError::DecompressionBomb`], [`ReaderError::TooManyPages`],
    /// [`ReaderError::NoPages`], or [`ReaderError::MalformedPdf`].
    pub fn open(path: &Path, limits: BookLimits) -> Result<Self, ReaderError> {
        let file = crate::open_file(path)?;
        let size = file.metadata()?.len();
        let max = limits.pdf.max_file_size;
        if size > max {
            return Err(ReaderError::FileTooLarge { size, limit: max });
        }
        let mut data = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
        // One byte more than allowed, in case the file grew.
        file.take(max + 1).read_to_end(&mut data)?;
        Self::from_bytes(data, limits)
    }

    /// Opens a PDF held in memory.
    ///
    /// # Errors
    ///
    /// As [`PdfSource::open`].
    pub fn from_bytes(data: Vec<u8>, limits: BookLimits) -> Result<Self, ReaderError> {
        let pdf_limits = limits.pdf;
        let size = data.len() as u64;
        if size > pdf_limits.max_file_size {
            return Err(ReaderError::FileTooLarge {
                size,
                limit: pdf_limits.max_file_size,
            });
        }
        if !is_pdf(&data) {
            return Err(ReaderError::MalformedPdf("no PDF header".into()));
        }
        if guard::is_encrypted(&data) {
            return Err(ReaderError::Protected);
        }
        guard::check_streams(&data, &pdf_limits)?;
        // The library builds the whole page list while it opens the file;
        // our patched copy stops the walk at the page limit and at its own
        // node and kid limits (vendor/hayro-syntax/LOCAL-PATCH.md).
        let page_limits = PageLimits {
            max_pages: pdf_limits.max_pages,
            ..PageLimits::default()
        };
        let pdf = catch_unwind(AssertUnwindSafe(|| Pdf::new_with_limits(data, page_limits)))
            .map_err(|_| ReaderError::MalformedPdf("the PDF library failed".into()))?
            .map_err(|e| match e {
                LoadPdfError::Decryption(_) => ReaderError::Protected,
                LoadPdfError::Invalid => ReaderError::MalformedPdf("not a readable PDF".into()),
                // The walk stops at the first page past the limit.
                LoadPdfError::TooManyPages => ReaderError::TooManyPages {
                    count: pdf_limits.max_pages.saturating_add(1),
                    limit: pdf_limits.max_pages,
                },
                LoadPdfError::PageTreeTooLarge => {
                    ReaderError::MalformedPdf("the page tree is too large".into())
                }
            })?;
        let count = catch_unwind(AssertUnwindSafe(|| pdf.pages().len()))
            .map_err(|_| ReaderError::MalformedPdf("the page tree is broken".into()))?;
        if count == 0 {
            return Err(ReaderError::NoPages);
        }
        if count > pdf_limits.max_pages {
            return Err(ReaderError::TooManyPages {
                count,
                limit: pdf_limits.max_pages,
            });
        }
        let pages = (1..=count)
            .map(|n| Page {
                name: Arc::from(format!("page {n}")),
                size: None,
            })
            .collect();
        Ok(Self {
            shared: Arc::new(Shared {
                pdf,
                pdf_limits,
                image_limits: ImageLimits::default(),
                running: AtomicUsize::new(0),
                pool: Arc::clone(&POOL),
                wanted: Mutex::new(0..usize::MAX),
                wanted_generation: AtomicU64::new(0),
                rendered: (0..count).map(|_| AtomicBool::new(false)).collect(),
            }),
            pages,
        })
    }

    /// Shares render slots with the books of `pool` instead of every
    /// other book's.
    #[cfg(test)]
    fn with_pool(mut self, pool: Arc<Pool>) -> Self {
        if let Some(shared) = Arc::get_mut(&mut self.shared) {
            shared.pool = pool;
        }
        self
    }

    /// Holds images to `limits` instead of the defaults.
    #[must_use]
    pub fn with_image_limits(mut self, limits: ImageLimits) -> Self {
        if let Some(shared) = Arc::get_mut(&mut self.shared) {
            shared.image_limits = limits;
        }
        self
    }

    /// Whether page `index` is one image taken out as stored, without
    /// rendering. For tests and measurements.
    ///
    /// # Errors
    ///
    /// As [`PageSource::read_page`].
    pub fn is_extracted(&self, index: usize) -> Result<bool, ReaderError> {
        check_index(index, self.pages.len())?;
        Ok(self.shared.extract(index)?.is_some())
    }

    fn read(&self, index: usize, target: TargetSize) -> Result<Vec<u8>, ReaderError> {
        check_index(index, self.pages.len())?;
        let asked = self.shared.wanted_generation.load(Ordering::SeqCst);
        let extracted = self.shared.extract(index)?;
        self.shared.rendered[index].store(extracted.is_none(), Ordering::SeqCst);
        match extracted {
            Some(Extracted::Jpeg(bytes)) => Ok(bytes),
            Some(Extracted::Pixels {
                width,
                height,
                channels,
                samples,
            }) => {
                let color = if channels == 1 {
                    ExtendedColorType::L8
                } else {
                    ExtendedColorType::Rgb8
                };
                png(&samples, width, height, color, index)
            }
            None => {
                let page = render_on_thread(&self.shared, index, target, asked)?;
                png(
                    &page.rgb,
                    page.width,
                    page.height,
                    ExtendedColorType::Rgb8,
                    index,
                )
            }
        }
    }
}

impl Shared {
    fn extract(&self, index: usize) -> Result<Option<Extracted>, ReaderError> {
        let limits = self.image_limits;
        catch_unwind(AssertUnwindSafe(|| {
            page::extract(&self.pdf.pages()[index], &limits)
        }))
        .map_err(|_| ReaderError::MalformedPdf(format!("page {} is broken", index + 1)))?
        .map_err(|e| with_index(e, index))
    }

    /// Whether page `index` is no longer wanted, asked at `asked`: only a
    /// [`PageSource::want`] after the page was asked for drops it.
    fn dropped(&self, index: usize, asked: u64) -> bool {
        self.wanted_generation.load(Ordering::SeqCst) != asked
            && !self
                .wanted
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&index)
    }
}

/// Renders page `index` on a thread of its own, waiting for a slot and
/// then for the result, within the render time limit.
fn render_on_thread(
    shared: &Arc<Shared>,
    index: usize,
    target: TargetSize,
    asked: u64,
) -> Result<render::Rendered, ReaderError> {
    let limit_ms = shared.pdf_limits.render_timeout_ms;
    let deadline = Instant::now() + Duration::from_millis(limit_ms);
    let timeout = ReaderError::RenderTimeout { index, limit_ms };
    {
        let pool = &shared.pool;
        let mut all = pool.running.lock().unwrap_or_else(PoisonError::into_inner);
        while *all >= pool.size || shared.running.load(Ordering::SeqCst) >= MAX_RENDERS {
            if shared.dropped(index, asked) {
                return Err(ReaderError::Cancelled { index });
            }
            if Instant::now() >= deadline {
                return Err(timeout);
            }
            all = pool
                .freed
                .wait_timeout(all, TICK)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        if shared.dropped(index, asked) {
            return Err(ReaderError::Cancelled { index });
        }
        *all += 1;
        shared.running.fetch_add(1, Ordering::SeqCst);
    }
    let slot = Slot(Arc::clone(shared));
    let (send, receive) = mpsc::channel();
    let worker = Arc::clone(shared);
    let spawned = std::thread::Builder::new()
        .name("reader-pdf-render".into())
        .stack_size(RENDER_STACK)
        .spawn(move || {
            // The slot is given back when the render ends, whoever waits.
            let _slot = slot;
            let result = catch_unwind(AssertUnwindSafe(|| render_page(&worker, index, target)));
            let _ = send.send(result.unwrap_or_else(|_| {
                Err(ReaderError::MalformedPdf(format!(
                    "page {} could not be rendered",
                    index + 1
                )))
            }));
        });
    // On a failed spawn the closure, and the slot with it, is dropped.
    spawned?;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(timeout);
        }
        match receive.recv_timeout(TICK.min(deadline - now)) {
            Ok(result) => return result,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(ReaderError::MalformedPdf(format!(
                    "page {} could not be rendered",
                    index + 1
                )));
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// A render slot, given back when dropped.
struct Slot(Arc<Shared>);

impl Drop for Slot {
    fn drop(&mut self) {
        let pool = &self.0.pool;
        let mut all = pool.running.lock().unwrap_or_else(PoisonError::into_inner);
        *all = all.saturating_sub(1);
        // Changed only under the pool's lock, held here.
        let book = &self.0.running;
        book.store(
            book.load(Ordering::SeqCst).saturating_sub(1),
            Ordering::SeqCst,
        );
        // Waiters for any book may now find a slot.
        pool.freed.notify_all();
    }
}

fn render_page(
    shared: &Shared,
    index: usize,
    target: TargetSize,
) -> Result<render::Rendered, ReaderError> {
    let page = &shared.pdf.pages()[index];
    let limits = &shared.pdf_limits;
    page::preflight(
        page,
        &shared.image_limits,
        limits.max_stream_size,
        limits.max_page_objects,
    )
    .map_err(|e| with_index(e, index))?;
    let size = render::pixel_size(page.render_dimensions(), target, limits);
    Ok(render::render(page, size))
}

/// Puts the page index into a decode error made without one.
fn with_index(error: ReaderError, index: usize) -> ReaderError {
    match error {
        ReaderError::Decode { source, .. } => ReaderError::Decode { index, source },
        other => other,
    }
}

/// Encodes pixels as a PNG for the reader's decoder: fast compression, as
/// the bytes live only until they are decoded.
fn png(
    pixels: &[u8],
    width: u32,
    height: u32,
    color: ExtendedColorType,
    index: usize,
) -> Result<Vec<u8>, ReaderError> {
    let mut out = Cursor::new(Vec::new());
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Sub)
        .write_image(pixels, width, height, color)
        .map_err(|e| ReaderError::Decode {
            index,
            source: e.into(),
        })?;
    Ok(out.into_inner())
}

impl std::fmt::Debug for PdfSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PdfSource")
            .field("pages", &self.pages.len())
            .finish_non_exhaustive()
    }
}

impl PageSource for PdfSource {
    fn pages(&self) -> &[Page] {
        &self.pages
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, ReaderError> {
        let limits = &self.shared.pdf_limits;
        self.read(
            index,
            TargetSize {
                max_width: limits.render_width,
                max_height: limits.render_height,
            },
        )
    }

    fn read_page_at(&self, index: usize, target: TargetSize) -> Result<Vec<u8>, ReaderError> {
        self.read(index, target)
    }

    fn renders_page(&self, index: usize) -> bool {
        self.shared
            .rendered
            .get(index)
            .is_some_and(|r| r.load(Ordering::SeqCst))
    }

    fn want(&self, pages: Range<usize>) {
        *self
            .shared
            .wanted
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = pages;
        self.shared.wanted_generation.fetch_add(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    /// A one-page PDF with an uncompressed vector page.
    fn tiny() -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 36 54] /Contents 4 0 R >>".to_owned(),
            "<< /Length 17 >>\nstream\n0 0 10 10 re f\nQ\nendstream".to_owned(),
        ];
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            let _ = write!(out, "{} 0 obj\n{object}\nendobj\n", i + 1);
        }
        let xref = out.len();
        let _ = writeln!(out, "xref\n0 5\n0000000000 65535 f ");
        for offset in offsets {
            let _ = writeln!(out, "{offset:010} 00000 n ");
        }
        let _ = writeln!(
            out,
            "trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
        );
        out.into_bytes()
    }

    fn set_running(book: &PdfSource, n: usize) {
        let _all = book.shared.pool.running.lock().unwrap();
        book.shared.running.store(n, Ordering::SeqCst);
        book.shared.pool.freed.notify_all();
    }

    fn set_pool(pool: &Pool, n: usize) {
        *pool.running.lock().unwrap() = n;
        pool.freed.notify_all();
    }

    #[test]
    fn books_share_the_process_render_slots() {
        let pool = Arc::new(Pool::new(1));
        // Only the wait for a slot is timed short: the renders that must
        // succeed get the default limit, so a loaded machine cannot fail
        // them.
        let short = BookLimits {
            pdf: PdfLimits {
                render_timeout_ms: 300,
                ..PdfLimits::default()
            },
            ..BookLimits::default()
        };
        let book = |pool: &Arc<Pool>, limits: BookLimits| {
            PdfSource::from_bytes(tiny(), limits)
                .unwrap()
                .with_pool(Arc::clone(pool))
        };
        let first = book(&pool, BookLimits::default());
        let waiting = book(&pool, short);
        // Another book's render holds the only slot: this one waits, and
        // fails when its time is up, having started no render.
        set_pool(&pool, 1);
        assert!(matches!(
            waiting.read_page(0),
            Err(ReaderError::RenderTimeout { .. })
        ));
        assert_eq!(waiting.shared.running.load(Ordering::SeqCst), 0);
        assert_eq!(*pool.running.lock().unwrap(), 1, "the other's slot only");
        set_pool(&pool, 0);
        let second = book(&pool, BookLimits::default());
        assert!(first.read_page(0).is_ok());
        assert!(second.read_page(0).is_ok());
        assert_eq!(*pool.running.lock().unwrap(), 0);
    }

    #[test]
    fn a_page_no_longer_wanted_stops_waiting_for_a_render_slot() {
        let book = PdfSource::from_bytes(tiny(), BookLimits::default()).unwrap();
        set_running(&book, MAX_RENDERS);
        std::thread::scope(|s| {
            let waiting = s.spawn(|| book.read_page(0));
            std::thread::sleep(Duration::from_millis(200));
            book.want(1..2);
            assert!(matches!(
                waiting.join().unwrap(),
                Err(ReaderError::Cancelled { index: 0 })
            ));
        });
        // What the reader said before asking for a page does not drop it.
        set_running(&book, 0);
        book.want(5..6);
        assert!(book.read_page(0).is_ok());
    }

    #[test]
    fn a_render_that_timed_out_gives_its_slot_back_when_it_ends() {
        let limits = BookLimits {
            pdf: PdfLimits {
                render_timeout_ms: 0,
                ..PdfLimits::default()
            },
            ..BookLimits::default()
        };
        let book = PdfSource::from_bytes(tiny(), limits).unwrap();
        assert!(matches!(
            book.read_page(0),
            Err(ReaderError::RenderTimeout { .. })
        ));
        let started = Instant::now();
        while book.shared.running.load(Ordering::SeqCst) > 0 {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "slot never freed"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_header_may_follow_a_little_junk() {
        assert!(is_pdf(b"%PDF-1.7\n"));
        assert!(is_pdf(
            &[b"junk ".repeat(100), b"%PDF-1.4".to_vec()].concat()
        ));
        assert!(!is_pdf(&[vec![b' '; 1100], b"%PDF-1.4".to_vec()].concat()));
        assert!(!is_pdf(b"PK\x03\x04"));
    }
}
