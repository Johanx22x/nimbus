// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Artwork: covers, banners and the blurred backdrop a cover makes when
//! a work has no banner. Each [`Kind`] has its own target size and its
//! own cache keys, so a banner is never squeezed into a cover's box.
//! Nothing is ever scaled up past its source.
//!
//! A tracker image goes through the lanes of the image cache
//! ([`super::Lane`]):
//!
//! 1. [`Lane::Thumb`]: the resized copy on disk ([`super::thumbs`]) if
//!    it was made from the downloaded original, which only the cover
//!    cache's index is asked about ([`CoverFetch::version`]). Shown at
//!    once. No network, and the original is not read.
//! 2. [`Lane::Art`]: else the original, if it is on disk, resized now and
//!    shown at once. No network.
//! 3. [`Lane::Fetch`]: the download, or the revalidation of a copy that
//!    is a week old ([`fetch::Limits::revalidate_after`]) while that copy
//!    is on screen. An unchanged image stops here. A cover never
//!    downloaded comes here straight from step 1.
//! 4. [`Lane::Art`]: decoding and resizing what came, and keeping the
//!    resized copy on disk.
//!
//! The decoded pixels go to GPUI as they are ([`super::decode::from_rgba`]),
//! with no encoding in between.

use std::{io::Cursor, path::Path, sync::Arc, time::Instant};

use image::ImageReader;

use tracker::ImageUrl;

use super::{
    Job, Lane, Step,
    decode::{self, DecodeError, DecodeLimits},
};
use crate::{
    images::thumbs::{self, Thumb, ThumbStore},
    services::covers::CoverFetch,
};

/// The largest slot a cover is drawn in, in logical pixels: the work
/// page's cover, with room for the widest grid card.
pub const COVER_SLOT: (u32, u32) = (240, 360);

/// The box a banner fits in, in pixels, whatever the display: wider than
/// a full-bleed band on a 2560-pixel screen needs, and tracker banners
/// are smaller still, so they keep their own size.
pub const BANNER_BOX: (u32, u32) = (2560, 1440);

/// The slot a banner drawn in a card fills, in logical pixels: the 16:9
/// top of the widest card that draws one, the schedule's agenda cards
/// being at most about 410 wide and its week columns about 200.
pub const CARD_BANNER_SLOT: (u32, u32) = (240, 135);

/// The box of a cover standing in for a banner: so small that scaling it
/// up to the band blurs it, which is how it should be drawn.
pub const BACKDROP_BOX: (u32, u32) = (40, 60);

/// The highest display scale artwork is sized for.
pub const MAX_SCALE: f32 = 3.0;

/// Most pixels a source image may declare: far more than any cover or
/// banner, and a fraction of what a reader page may have, as up to
/// [`super::MAX_ART_DECODES`] of them decode at once.
pub const MAX_PIXELS: u64 = 32 * 1024 * 1024;

/// What a piece of artwork is drawn as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A portrait cover, at most [`COVER_SLOT`] times the display scale.
    Cover,
    /// A wide banner, at most [`BANNER_BOX`].
    Banner,
    /// A banner drawn at the top of a card: cropped to the card's slot,
    /// [`CARD_BANNER_SLOT`] times the display scale, as the card would
    /// crop it, so it weighs what the card shows and not the whole band.
    /// A tracker banner of 1900 × 400 is 3 MB decoded as a [`Kind::Banner`]
    /// and half a megabyte as this at a scale of 2.
    CardBanner,
    /// A cover drawn as a banner's blurred backdrop, at most
    /// [`BACKDROP_BOX`].
    Backdrop,
}

impl Kind {
    /// The box this kind is fitted into on a display at `scale`. The
    /// scale is rounded up to a half step, so few sizes exist.
    #[must_use]
    pub fn target(self, scale: f32) -> reader::TargetSize {
        let (max_width, max_height) = match self {
            Self::Cover => {
                let step = step(scale);
                (side(COVER_SLOT.0, step), side(COVER_SLOT.1, step))
            }
            Self::Banner => BANNER_BOX,
            Self::CardBanner => {
                let step = step(scale);
                (
                    side(CARD_BANNER_SLOT.0, step),
                    side(CARD_BANNER_SLOT.1, step),
                )
            }
            Self::Backdrop => BACKDROP_BOX,
        };
        reader::TargetSize {
            max_width,
            max_height,
        }
    }

    /// Whether this kind fills its box as a cover-fitted slot would, its
    /// overflow cropped off ([`fill`]), rather than fitting inside it.
    #[must_use]
    pub fn fills(self) -> bool {
        self == Self::CardBanner
    }

    fn tag(self) -> &'static str {
        match self {
            Self::Cover => "cover",
            Self::Banner => "banner",
            Self::CardBanner => "card-banner",
            Self::Backdrop => "backdrop",
        }
    }
}

/// `scale` rounded up to a half step, within 1 and [`MAX_SCALE`].
fn step(scale: f32) -> f32 {
    let scale = if scale.is_finite() { scale } else { 1.0 };
    ((scale * 2.0).ceil() / 2.0).clamp(1.0, MAX_SCALE)
}

fn side(logical: u32, step: f32) -> u32 {
    let side = (f64::from(logical) * f64::from(step)).ceil();
    // At most 360 × 3, and positive: no truncation.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let side = side as u32;
    side
}

/// The cache key of `source` drawn as `kind` within `target`.
#[must_use]
pub fn key(kind: Kind, target: reader::TargetSize, source: &str) -> String {
    format!(
        "{}@{}x{}:{source}",
        kind.tag(),
        target.max_width,
        target.max_height
    )
}

/// Decodes `bytes` within the artwork limits and fits the image into
/// `target`, never scaling it up.
///
/// # Errors
///
/// As [`reader::decode`]: an unknown format, damaged data, or an image
/// over [`MAX_PIXELS`].
pub fn shrink(bytes: &[u8], target: reader::TargetSize) -> Result<image::RgbaImage, DecodeError> {
    let limits = reader::ImageLimits {
        max_pixels: MAX_PIXELS,
        ..reader::ImageLimits::default()
    };
    let page = reader::decode(bytes, Some(target), &limits).map_err(|e| match e {
        reader::DecodeError::TooManyPixels { .. } | reader::DecodeError::LimitExceeded(_) => {
            DecodeError::TooLarge
        }
        reader::DecodeError::UnsupportedFormat => DecodeError::UnknownFormat,
        other => DecodeError::Invalid(other.to_string()),
    })?;
    image::RgbaImage::from_raw(page.width, page.height, page.rgba)
        .ok_or_else(|| DecodeError::Invalid("the image has the wrong size".into()))
}

/// Decodes `bytes` within the artwork limits and scales the image to
/// cover `target`, as an image cover-fitted into a slot of that size is
/// drawn, never scaling it up; then crops what lies outside the slot off
/// both sides equally, as the slot would.
///
/// # Errors
///
/// As [`shrink`].
pub fn fill(bytes: &[u8], target: reader::TargetSize) -> Result<image::RgbaImage, DecodeError> {
    let (width, height) = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok())
        .filter(|&(w, h)| w > 0 && h > 0)
        .unwrap_or((target.max_width, target.max_height));
    let (w, h) = (f64::from(width), f64::from(height));
    let scale = (f64::from(target.max_width) / w)
        .max(f64::from(target.max_height) / h)
        .min(1.0);
    // At most the source's own sides, which are u32: no truncation.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let cover = reader::TargetSize {
        max_width: (w * scale).ceil() as u32,
        max_height: (h * scale).ceil() as u32,
    };
    let image = shrink(bytes, cover)?;
    let (cw, ch) = (
        image.width().min(target.max_width),
        image.height().min(target.max_height),
    );
    if (cw, ch) == image.dimensions() {
        return Ok(image);
    }
    let (x, y) = ((image.width() - cw) / 2, (image.height() - ch) / 2);
    Ok(image::imageops::crop_imm(&image, x, y, cw, ch).to_image())
}

/// [`fill`] when `fills`, else [`shrink`].
fn resize(
    bytes: &[u8],
    target: reader::TargetSize,
    fills: bool,
) -> Result<image::RgbaImage, DecodeError> {
    if fills {
        fill(bytes, target)
    } else {
        shrink(bytes, target)
    }
}

/// The limits a resized copy read back from disk is decoded with: it is
/// no larger than the largest box.
fn thumb_limits() -> DecodeLimits {
    DecodeLimits {
        max_width: BANNER_BOX.0,
        max_height: BANNER_BOX.1.max(side(COVER_SLOT.1, MAX_SCALE)),
        max_pixels: u64::from(BANNER_BOX.0) * u64::from(BANNER_BOX.1),
        max_alloc: 64 * 1024 * 1024,
    }
}

/// A tracker image to draw as one kind.
struct Remote {
    url: ImageUrl,
    key: String,
    target: reader::TargetSize,
    /// Fill `target` and crop, rather than fit inside it; see [`fill`].
    fills: bool,
    fetch: Arc<dyn CoverFetch>,
    /// The cover cache's generation when the image was asked for.
    generation: u64,
}

impl Remote {
    /// Keeps the resized copy on disk, unless the cache was emptied since
    /// the image was asked for.
    fn keep(&self, image: &image::RgbaImage, version: &str) {
        keep(
            self.fetch.thumbs(),
            &*self.fetch,
            self.generation,
            &self.key,
            image,
            version,
        );
    }
}

fn keep(
    thumbs: Option<&ThumbStore>,
    fetch: &dyn CoverFetch,
    generation: u64,
    key: &str,
    image: &image::RgbaImage,
    version: &str,
) {
    let Some(thumbs) = thumbs else { return };
    if fetch.generation() != generation {
        return;
    }
    if let Err(e) = thumbs.put(key, version, image) {
        tracing::debug!("cannot keep a resized copy: {e}");
    }
    // Emptied while it was written: take it out again.
    if fetch.generation() != generation {
        thumbs.remove(key);
    }
}

/// The job for the tracker image at `url`, drawn as `kind` within
/// `target` under the cache key `key` (see [`key`]), downloaded through
/// `fetch`. `generation` is the fetcher's when the image is asked for.
#[must_use]
pub fn remote_job(
    url: ImageUrl,
    key: String,
    target: reader::TargetSize,
    fetch: Arc<dyn CoverFetch>,
    generation: u64,
) -> Job {
    remote_job_as(url, key, target, false, fetch, generation)
}

/// [`remote_job`] for an image drawn as `kind`: one that fills its box
/// ([`Kind::fills`]) is cropped to it.
#[must_use]
pub fn remote_kind_job(
    url: ImageUrl,
    key: String,
    kind: Kind,
    target: reader::TargetSize,
    fetch: Arc<dyn CoverFetch>,
    generation: u64,
) -> Job {
    remote_job_as(url, key, target, kind.fills(), fetch, generation)
}

fn remote_job_as(
    url: ImageUrl,
    key: String,
    target: reader::TargetSize,
    fills: bool,
    fetch: Arc<dyn CoverFetch>,
    generation: u64,
) -> Job {
    let remote = Arc::new(Remote {
        url,
        key,
        target,
        fills,
        fetch,
        generation,
    });
    Job::new(Lane::Thumb, move || Ok(from_thumb(remote)))
}

/// Logs how long one stage of loading `key` took since `since`, at the
/// debug level, naming the key by its [`super::tag`] only.
fn stage(key: &str, stage: &'static str, since: Instant) {
    tracing::debug!(
        image = %super::tag(key),
        stage,
        us = u64::try_from(since.elapsed().as_micros()).unwrap_or(u64::MAX),
        "image stage"
    );
}

/// Decodes `thumb`, read from `thumbs` under `key`. A damaged one is
/// deleted; one of the first format gets its colour written in.
fn show_thumb(
    thumbs: &ThumbStore,
    key: &str,
    thumb: &Thumb,
) -> Result<gpui::RenderImage, DecodeError> {
    let at = Instant::now();
    let decoded = decode::decode(&thumb.bytes, thumb_limits());
    stage(key, "thumb_decode", at);
    match &decoded {
        Ok(image) if thumb.tone.is_none() => {
            let pixels = image.as_bytes(0).unwrap_or_default();
            if let Err(e) = thumbs.retone(key, thumb, thumbs::tone(pixels, true)) {
                tracing::debug!("cannot write a thumbnail's colour: {e}");
            }
        }
        Ok(_) => {}
        Err(_) => thumbs.remove(key),
    }
    decoded
}

/// Step 1: the resized copy on disk, if it is current. Asks only the
/// cover cache's index about the original.
fn from_thumb(r: Arc<Remote>) -> Step {
    let at = Instant::now();
    let current = r.fetch.version(&r.url, r.generation);
    stage(&r.key, "version", at);
    if let Some(thumbs) = r.fetch.thumbs() {
        let at = Instant::now();
        let thumb = thumbs.get(&r.key);
        stage(&r.key, "thumb_read", at);
        // Without the original to compare with (it is downloading, or was
        // pruned), the copy is shown and the download decides.
        if let Some(thumb) = thumb
            && current.as_ref().is_none_or(|c| c.version == thumb.version)
            && let Ok(image) = show_thumb(thumbs, &r.key, &thumb)
        {
            return if current.is_some_and(|c| !c.stale) {
                Step::Done(image)
            } else {
                Step::Show(image, download(r, Some(thumb.version)))
            };
        }
    }
    Step::Then(if current.is_some() {
        Job::new(Lane::Art, move || from_original(r))
    } else {
        download(r, None)
    })
}

/// Step 2: the original on disk, resized now, without any request.
fn from_original(r: Arc<Remote>) -> Result<Step, DecodeError> {
    let at = Instant::now();
    let peek = r.fetch.cached(&r.url, r.generation);
    stage(&r.key, "original_check", at);
    if let Some(p) = peek
        && let Ok(bytes) = super::read_capped(&p.path, fetch::DEFAULT_MAX_BODY)
    {
        let at = Instant::now();
        let pixels = resize(&bytes, r.target, r.fills)?;
        stage(&r.key, "original_resize", at);
        r.keep(&pixels, &p.version);
        let image = decode::from_rgba(pixels);
        return Ok(if p.stale {
            Step::Show(image, download(r, Some(p.version)))
        } else {
            Step::Done(image)
        });
    }
    Ok(Step::Then(download(r, None)))
}

/// Step 2: the download or revalidation. `shown` is the version of the
/// copy on screen, if any.
fn download(r: Arc<Remote>, shown: Option<String>) -> Job {
    Job::new(Lane::Fetch, move || {
        let at = Instant::now();
        let got = r.fetch.fetch_fresh(&r.url, r.generation);
        stage(&r.key, "network", at);
        let got = got.map_err(DecodeError::Invalid)?;
        if shown.is_some() && got.version == shown {
            return Ok(Step::Keep);
        }
        // Step 3: decoded in its own lane, so the download slot is free.
        Ok(Step::Then(Job::new(Lane::Art, move || {
            let at = Instant::now();
            let pixels = resize(&got.bytes, r.target, r.fills)?;
            stage(&r.key, "original_resize", at);
            if let Some(version) = &got.version {
                r.keep(&pixels, version);
            }
            Ok(Step::Done(decode::from_rgba(pixels)))
        })))
    })
}

/// The version of the file at `path`: its size and modification time.
fn file_version(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(format!("{}:{}", meta.len(), modified.as_nanos()))
}

/// Reads the encoded image a file stands for, such as a book's first
/// page.
pub type ReadFile = fn(&Path) -> Result<Vec<u8>, String>;

/// The job for the image `read` gets out of the file at `path`, drawn
/// within `target` under the cache key `key`. When `fetch` keeps resized
/// copies, the result is kept there too, made again when the file
/// changes. Its resized copy is read in [`Lane::Thumb`], the file itself
/// in [`Lane::Art`]: it never needs the network.
#[must_use]
pub fn file_job(
    path: std::path::PathBuf,
    key: String,
    target: reader::TargetSize,
    fetch: Option<Arc<dyn CoverFetch>>,
    read: ReadFile,
) -> Job {
    let generation = fetch.as_ref().map_or(0, |f| f.generation());
    Job::new(Lane::Thumb, move || {
        let version = file_version(&path);
        let thumbs = fetch.as_ref().and_then(|f| f.thumbs());
        if let (Some(thumbs), Some(version)) = (thumbs, &version)
            && let Some(thumb) = thumbs.get(&key)
            && thumb.version == *version
            && let Ok(image) = show_thumb(thumbs, &key, &thumb)
        {
            return Ok(Step::Done(image));
        }
        Ok(Step::Then(Job::new(Lane::Art, move || {
            from_file(&path, &key, target, fetch.as_deref(), generation, read)
        })))
    })
}

/// The second step of [`file_job`]: the file read and resized, and the
/// resized copy kept.
fn from_file(
    path: &Path,
    key: &str,
    target: reader::TargetSize,
    fetch: Option<&dyn CoverFetch>,
    generation: u64,
    read: ReadFile,
) -> Result<Step, DecodeError> {
    let version = file_version(path);
    let bytes = read(path).map_err(DecodeError::Invalid)?;
    let at = Instant::now();
    let pixels = shrink(&bytes, target)?;
    stage(key, "original_resize", at);
    if let (Some(fetch), Some(version)) = (fetch, &version) {
        keep(fetch.thumbs(), fetch, generation, key, &pixels, version);
    }
    Ok(Step::Done(decode::from_rgba(pixels)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::covers::Version;

    #[test]
    fn covers_follow_the_display_scale_and_banners_keep_their_width() {
        let size = |kind: Kind, scale| {
            let t = kind.target(scale);
            (t.max_width, t.max_height)
        };
        assert_eq!(size(Kind::Cover, 1.0), (240, 360));
        assert_eq!(
            size(Kind::Cover, 1.25),
            (360, 540),
            "rounded up a half step"
        );
        assert_eq!(size(Kind::Cover, 2.0), (480, 720));
        assert_eq!(size(Kind::Cover, 0.5), (240, 360), "never below 1×");
        assert_eq!(size(Kind::Cover, 9.0), (720, 1080), "capped at 3×");
        assert_eq!(size(Kind::Cover, f32::NAN), (240, 360));
        assert_eq!(size(Kind::Banner, 1.0), BANNER_BOX);
        assert_eq!(size(Kind::Banner, 2.0), BANNER_BOX);
        assert_eq!(size(Kind::Backdrop, 2.0), BACKDROP_BOX);
    }

    #[test]
    fn each_kind_and_size_has_its_own_key() {
        let cover = key(Kind::Cover, Kind::Cover.target(1.0), "url:a");
        let hidpi = key(Kind::Cover, Kind::Cover.target(2.0), "url:a");
        let banner = key(Kind::Banner, Kind::Banner.target(1.0), "url:a");
        assert_eq!(cover, "cover@240x360:url:a");
        assert_ne!(cover, hidpi);
        assert_ne!(cover, banner);
    }

    #[test]
    fn a_card_banner_is_cropped_to_the_cards_slot() {
        let t = Kind::CardBanner.target(2.0);
        assert_eq!((t.max_width, t.max_height), (480, 270));
        assert_eq!(Kind::CardBanner.target(1.0).max_width, 240);
        assert!(Kind::CardBanner.fills() && !Kind::Banner.fills());
        // Its own key: never the full banner's pixels.
        assert_ne!(
            key(Kind::CardBanner, t, "url:a"),
            key(Kind::Banner, Kind::Banner.target(2.0), "url:a")
        );
        // A tracker banner: scaled to the slot's height, its sides
        // cropped, the middle kept.
        let source = image::RgbaImage::from_fn(1900, 400, |x, _| {
            image::Rgba([u8::from(x >= 950), 0, 0, 255])
        });
        let mut bytes = Vec::new();
        source
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        let card = fill(&bytes, t).unwrap();
        assert_eq!(card.dimensions(), (480, 270));
        assert_eq!(card.get_pixel(0, 0)[0], 0, "the left half stays left");
        assert_eq!(card.get_pixel(479, 0)[0], 1, "the right half stays right");
        assert!(
            card.as_raw().len() * 5 < 1900 * 400 * 4,
            "a fifth of the full banner"
        );
        // Taller than the slot: cropped top and bottom.
        assert_eq!(fill(&png(600, 600), t).unwrap().dimensions(), (480, 270));
        // Smaller than the slot: never scaled up, nor cropped.
        assert_eq!(fill(&png(300, 100), t).unwrap().dimensions(), (300, 100));
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        crate::images::decode::tests::png(w, h)
    }

    #[test]
    fn a_banner_keeps_its_aspect_and_is_never_scaled_up() {
        // A tracker banner stays as it is: it is smaller than the box.
        let banner = shrink(&png(1900, 400), Kind::Banner.target(2.0)).unwrap();
        assert_eq!(banner.dimensions(), (1900, 400));
        // A wider one is fitted, keeping its aspect.
        let wide = shrink(&png(5120, 1080), Kind::Banner.target(1.0)).unwrap();
        assert_eq!(wide.dimensions(), (2560, 540));
        // A small cover is not blown up.
        let small = shrink(&png(100, 150), Kind::Cover.target(2.0)).unwrap();
        assert_eq!(small.dimensions(), (100, 150));
        let backdrop = shrink(&png(460, 690), Kind::Backdrop.target(1.0)).unwrap();
        assert_eq!(backdrop.dimensions(), (40, 60));
    }

    /// The CRC-32 of PNG chunks.
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = u32::MAX;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn sources_past_the_pixel_cap_are_refused() {
        // Declares 6000 × 6000 = 36 Mpx, over the 32 Mpx cap, before any
        // pixel buffer is allocated.
        let mut header = png(1, 1);
        header[16..20].copy_from_slice(&6000u32.to_be_bytes());
        header[20..24].copy_from_slice(&6000u32.to_be_bytes());
        // The header chunk's checksum covers its type and data.
        let crc = crc32(&header[12..29]);
        header[29..33].copy_from_slice(&crc.to_be_bytes());
        assert_eq!(
            shrink(&header, Kind::Cover.target(1.0)).err(),
            Some(DecodeError::TooLarge)
        );
    }

    /// A downloader with a disk: what it holds is set by the test.
    struct Disk {
        thumbs: ThumbStore,
        peek: std::sync::Mutex<Option<crate::services::covers::Peeked>>,
        fresh: std::sync::Mutex<crate::services::covers::Fetched>,
        fetches: std::sync::atomic::AtomicUsize,
        /// Looks that read the original, as against the index only.
        reads: std::sync::atomic::AtomicUsize,
        /// Whether it answers versions from its index, as the app's does.
        index: bool,
    }

    impl CoverFetch for Disk {
        fn fetch(&self, _: &ImageUrl) -> Result<Vec<u8>, String> {
            Err("use fetch_fresh".into())
        }

        fn cached(&self, _: &ImageUrl, _: u64) -> Option<crate::services::covers::Peeked> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.peek.lock().unwrap().clone()
        }

        fn version(&self, url: &ImageUrl, generation: u64) -> Option<Version> {
            if !self.index {
                let found = self.cached(url, generation)?;
                return Some(Version {
                    version: found.version,
                    stale: found.stale,
                });
            }
            self.peek.lock().unwrap().clone().map(|p| Version {
                version: p.version,
                stale: p.stale,
            })
        }

        fn fetch_fresh(
            &self,
            _: &ImageUrl,
            _: u64,
        ) -> Result<crate::services::covers::Fetched, String> {
            self.fetches
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.fresh.lock().unwrap().clone())
        }

        fn thumbs(&self) -> Option<&ThumbStore> {
            Some(&self.thumbs)
        }
    }

    impl Disk {
        fn new(dir: &Path, index: bool) -> Self {
            Self {
                thumbs: ThumbStore::open(&dir.join("thumbs"), u64::MAX).unwrap(),
                peek: std::sync::Mutex::new(None),
                fresh: std::sync::Mutex::new(crate::services::covers::Fetched {
                    bytes: png(480, 720),
                    version: Some("v1".into()),
                }),
                fetches: std::sync::atomic::AtomicUsize::new(0),
                reads: std::sync::atomic::AtomicUsize::new(0),
                index,
            }
        }

        fn reads(&self) -> usize {
            self.reads.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn fetches(&self) -> usize {
            self.fetches.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn holds(&self, path: &Path, version: &str, stale: bool) {
            *self.peek.lock().unwrap() = Some(crate::services::covers::Peeked {
                path: path.to_owned(),
                version: version.into(),
                stale,
            });
        }

        fn serves(&self, bytes: Vec<u8>, version: &str) {
            *self.fresh.lock().unwrap() = crate::services::covers::Fetched {
                bytes,
                version: Some(version.into()),
            };
        }
    }

    /// Asks `cache` for the cover at `url` through `disk`; the size it
    /// has once everything settled, if any.
    fn load(
        disk: &Arc<Disk>,
        cache: &gpui::Entity<super::super::ImageCache>,
        cx: &mut gpui::TestAppContext,
    ) -> (super::super::ImageState, Option<(i32, i32)>) {
        let url =
            ImageUrl::parse("https://img.example.test/c/1.png", &["img.example.test"]).unwrap();
        let target = Kind::Cover.target(1.0);
        let key = key(Kind::Cover, target, "url:c1");
        let ask = |cx: &mut gpui::TestAppContext| {
            let disk: Arc<dyn CoverFetch> = disk.clone();
            let key = key.clone();
            let url = url.clone();
            cache.update(cx, |cache, cx| {
                cache.request(
                    key.clone(),
                    move || super::super::ImageInput::Job(remote_job(url, key, target, disk, 0)),
                    cx,
                )
            })
        };
        let first = ask(cx);
        cx.run_until_parked();
        let size = match ask(cx) {
            super::super::ImageState::Ready(image) => {
                let s = image.size(0);
                Some((s.width.0, s.height.0))
            }
            _ => None,
        };
        (first, size)
    }

    #[gpui::test]
    fn a_cover_is_shown_from_disk_and_revalidated_behind_it(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let dir = tempfile::tempdir().unwrap();
        let disk = Arc::new(Disk::new(dir.path(), false));
        let fresh_cache = |cx: &mut gpui::TestAppContext| {
            cx.new(|_| super::super::ImageCache::new(64 * 1024 * 1024))
        };

        // 1. Nothing on disk: downloaded, resized to the 1× box, kept.
        let (_, size) = load(&disk, &fresh_cache(cx), cx);
        assert_eq!(size, Some((240, 360)));
        assert_eq!(disk.fetches(), 1);
        let key = key(Kind::Cover, Kind::Cover.target(1.0), "url:c1");
        assert_eq!(disk.thumbs.get(&key).unwrap().version, "v1");

        // 2. Next launch, the original fresh on disk: the resized copy is
        // read back, with no request, and the original is not even read
        // (its path does not exist).
        let gone = dir.path().join("never-written");
        disk.holds(&gone, "v1", false);
        let (_, size) = load(&disk, &fresh_cache(cx), cx);
        assert_eq!(size, Some((240, 360)));
        assert_eq!(disk.fetches(), 1, "no request for a fresh copy");

        // 3. A week later: shown from disk at once, then revalidated; the
        // server says it did not change, so what came is not even decoded
        // (it would have another size).
        disk.holds(&gone, "v1", true);
        disk.serves(png(100, 150), "v1");
        let cache = fresh_cache(cx);
        let (_, size) = load(&disk, &cache, cx);
        assert_eq!(size, Some((240, 360)));
        assert_eq!(disk.fetches(), 2, "revalidated");
        cache.read_with(cx, |c, _| assert_eq!(c.in_flight(), 0));

        // 4. It changed: the copy shown first is replaced.
        disk.serves(png(120, 180), "v2");
        let (_, size) = load(&disk, &fresh_cache(cx), cx);
        assert_eq!(size, Some((120, 180)), "the new image, never scaled up");
        assert_eq!(disk.thumbs.get(&key).unwrap().version, "v2");

        // 5. No resized copy, but the original on disk: resized from it,
        // with no request.
        let original = dir.path().join("original.png");
        std::fs::write(&original, png(600, 900)).unwrap();
        disk.thumbs.clear().unwrap();
        disk.holds(&original, "v3", false);
        let (_, size) = load(&disk, &fresh_cache(cx), cx);
        assert_eq!(size, Some((240, 360)));
        assert_eq!(disk.fetches(), 3, "only the revalidations of 3 and 4");
        assert_eq!(disk.thumbs.get(&key).unwrap().version, "v3");

        // 6. The original changed on disk since the resized copy was made:
        // the copy is out of date and is made again from the original.
        let newer = dir.path().join("newer.png");
        std::fs::write(&newer, png(120, 180)).unwrap();
        disk.holds(&newer, "v4", false);
        let (_, size) = load(&disk, &fresh_cache(cx), cx);
        assert_eq!(size, Some((120, 180)), "not the outdated copy");
        assert_eq!(disk.thumbs.get(&key).unwrap().version, "v4");
        assert_eq!(disk.fetches(), 3);
    }

    #[gpui::test]
    fn a_current_thumbnail_is_shown_without_reading_its_original(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let dir = tempfile::tempdir().unwrap();
        let disk = Arc::new(Disk::new(dir.path(), true));
        let fresh_cache = |cx: &mut gpui::TestAppContext| {
            cx.new(|_| super::super::ImageCache::new(64 * 1024 * 1024))
        };
        // Downloaded once and resized; the original is fresh on disk.
        let (_, size) = load(&disk, &fresh_cache(cx), cx);
        assert_eq!(size, Some((240, 360)));
        disk.holds(&dir.path().join("never-read"), "v1", false);
        let reads = disk.reads();

        // Next launch: the index says the copy is current, and the
        // original is not even looked at.
        let (_, size) = load(&disk, &fresh_cache(cx), cx);
        assert_eq!(size, Some((240, 360)));
        assert_eq!(disk.reads(), reads, "only the index was asked");
        assert_eq!(disk.fetches(), 1);

        // The original changed: the copy is out of date, so the original
        // is read and resized, still with no request.
        let newer = dir.path().join("newer.png");
        std::fs::write(&newer, png(120, 180)).unwrap();
        disk.holds(&newer, "v2", false);
        let (_, size) = load(&disk, &fresh_cache(cx), cx);
        assert_eq!(size, Some((120, 180)));
        assert_eq!(disk.reads(), reads + 1);
        assert_eq!(disk.fetches(), 1);
    }

    #[test]
    fn a_cover_never_downloaded_goes_straight_to_the_network() {
        let dir = tempfile::tempdir().unwrap();
        let disk: Arc<dyn CoverFetch> = Arc::new(Disk::new(dir.path(), true));
        let url =
            ImageUrl::parse("https://img.example.test/c/2.png", &["img.example.test"]).unwrap();
        let target = Kind::Cover.target(1.0);
        let job = remote_job(url, key(Kind::Cover, target, "url:c2"), target, disk, 0);
        assert_eq!(job.lane(), Lane::Thumb);
        let Ok(Step::Then(next)) = (job.run)() else {
            panic!("nothing on disk to show");
        };
        assert_eq!(next.lane(), Lane::Fetch, "no decode slot on the way");
    }

    #[gpui::test]
    fn a_thumbnail_of_the_first_format_gets_its_colour_once_shown(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let dir = tempfile::tempdir().unwrap();
        let disk = Arc::new(Disk::new(dir.path(), true));
        let key = key(Kind::Cover, Kind::Cover.target(1.0), "url:c1");
        // An orange cover, kept in the first format: no colour. Red and
        // blue differ, so a colour read in the wrong channel order shows.
        let orange = image::RgbaImage::from_pixel(24, 36, image::Rgba([200, 90, 30, 255]));
        disk.thumbs.put(&key, "v1", &orange).unwrap();
        let thumb = disk.thumbs.get(&key).unwrap();
        let mut old = crate::images::thumbs::MAGIC_V1.to_vec();
        old.push(2);
        old.extend_from_slice(b"v1");
        old.extend_from_slice(&thumb.bytes);
        let path = dir.path().join("thumbs").join(thumbs::file_name(&key));
        std::fs::write(&path, old).unwrap();
        let disk = Arc::new(Disk::new(dir.path(), true));
        disk.holds(&dir.path().join("never-read"), "v1", false);
        assert_eq!(disk.thumbs.tone(&key), None);

        let cache = cx.new(|_| super::super::ImageCache::new(64 * 1024 * 1024));
        let (_, size) = load(&disk, &cache, cx);
        assert_eq!(size, Some((24, 36)));
        let tone = disk.thumbs.tone(&key).expect("written once decoded");
        let near = tone
            .iter()
            .zip([200u8, 90, 30])
            .all(|(c, want)| c.abs_diff(want) <= 4);
        assert!(near, "{tone:?}: red, green, blue");
        assert_eq!(disk.fetches(), 0);
    }

    /// Counts up on every look at its generation: the cache is emptied
    /// between any two.
    struct Emptying(std::sync::atomic::AtomicU64);

    impl CoverFetch for Emptying {
        fn fetch(&self, _: &ImageUrl) -> Result<Vec<u8>, String> {
            Err("unused".into())
        }

        fn generation(&self) -> u64 {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[test]
    fn a_copy_written_while_the_cache_is_emptied_is_taken_out() {
        let dir = tempfile::tempdir().unwrap();
        let thumbs = ThumbStore::open(dir.path(), u64::MAX).unwrap();
        let image = image::RgbaImage::new(4, 4);
        // Asked at 0, the first look sees 0 and writes; the second sees 1.
        let fetch = Emptying(std::sync::atomic::AtomicU64::new(0));
        keep(Some(&thumbs), &fetch, 0, "k", &image, "v1");
        assert!(thumbs.get("k").is_none(), "removed again");
        // Asked before an emptying: not even written.
        keep(Some(&thumbs), &fetch, 0, "k", &image, "v1");
        assert_eq!(thumbs.used_bytes(), 0);
    }
}
