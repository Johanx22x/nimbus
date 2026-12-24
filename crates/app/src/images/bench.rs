// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A benchmark, ignored by default: how soon a Library-sized grid of
//! covers is drawn on a cold start of the app with a warm disk cache,
//! every cover's resized copy already on disk.
//!
//! ```text
//! cargo nextest run -p app --run-ignored only bench --no-capture
//! cargo test -p app --release -- --ignored bench --nocapture
//! ```
//!
//! The fixture is [`COVERS`] synthetic covers (gradients and noise, our
//! own test media) at the size a 2× display draws them. The run starts
//! with the thumbnail folder closed, as at launch, and hands every cover's
//! first job to as many threads as its lane has slots, the grid's
//! [`VISIBLE`] covers first and newest first, as the image cache does.
//! It reports when the first cover and the whole visible grid were ready,
//! and when all of them were, plus what each stage costs on its own.

use std::{
    collections::VecDeque,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tracker::ImageUrl;

use super::{
    Job, Lane, Lanes, Step,
    art::{self, Kind},
    decode,
    thumbs::{self, ThumbStore},
};
use crate::services::covers::{CoverFetch, Peeked};

/// Covers in the library: a large one.
const COVERS: usize = 300;

/// Covers the grid shows on the first screen: six columns of five rows.
const VISIBLE: usize = 30;

/// Distinct pictures in the fixture: encoding is slow in a debug build,
/// so the covers share them, each under its own key and file.
const PICTURES: usize = 8;

const HOST: &str = "img.example.test";

/// A cover of the fixture: 480×720, a gradient with noise, opaque so it is
/// kept as JPEG, as real covers are.
fn picture(seed: u32) -> image::RgbaImage {
    let (w, h) = (480, 720);
    image::RgbaImage::from_fn(w, h, |x, y| {
        let mut n = x
            .wrapping_mul(374_761_393)
            .wrapping_add(y.wrapping_mul(668_265_263))
            .wrapping_add(seed.wrapping_mul(2_246_822_519));
        n = (n ^ (n >> 13)).wrapping_mul(1_274_126_177);
        let noise = (n >> 24) & 0x3f;
        let pick = |base: u32| u8::try_from((base + noise).min(255)).unwrap_or(u8::MAX);
        image::Rgba([
            pick(x * 160 / w + seed * 20),
            pick(y * 160 / h),
            pick((x + y) * 80 / (w + h) + 40),
            u8::MAX,
        ])
    })
}

fn url(i: usize) -> ImageUrl {
    ImageUrl::parse(&format!("https://{HOST}/cover/{i}.jpg"), &[HOST]).unwrap()
}

fn key(i: usize) -> String {
    art::key(
        Kind::Cover,
        Kind::Cover.target(2.0),
        &format!("url:{}", url(i)),
    )
}

/// Every cover's original was downloaded and is fresh; its resized copy
/// is in the thumbnail folder, which opens on first use as the app's does.
struct Warm {
    dir: std::path::PathBuf,
    thumbs: std::sync::OnceLock<Option<ThumbStore>>,
}

impl CoverFetch for Warm {
    fn fetch(&self, _: &ImageUrl) -> Result<Vec<u8>, String> {
        Err("the benchmark never downloads".into())
    }

    fn cached(&self, _: &ImageUrl, _: u64) -> Option<Peeked> {
        Some(Peeked {
            path: self.dir.join("no-original"),
            version: "v1".into(),
            stale: false,
        })
    }

    fn thumbs(&self) -> Option<&ThumbStore> {
        self.thumbs
            .get_or_init(|| ThumbStore::open(&self.dir.join("thumbs"), thumbs::DEFAULT_BUDGET).ok())
            .as_ref()
    }
}

/// Writes the fixture into `dir`.
fn fixture(dir: &Path) {
    let store = ThumbStore::open(&dir.join("thumbs"), thumbs::DEFAULT_BUDGET).unwrap();
    for (p, seed) in (0..PICTURES).zip(0u32..) {
        store.put(&key(p), "v1", &picture(seed)).unwrap();
    }
    for i in PICTURES..COVERS {
        let from = dir
            .join("thumbs")
            .join(thumbs::file_name(&key(i % PICTURES)));
        let to = dir.join("thumbs").join(thumbs::file_name(&key(i)));
        // Written out, not copied: a copy may share the first file's
        // blocks, which reads back unlike a file of its own.
        std::fs::write(to, std::fs::read(from).unwrap()).unwrap();
    }
}

/// The slots the first job of a cover gets.
fn slots(lane: Lane) -> usize {
    let lanes = Lanes::for_machine();
    match lane {
        Lane::Page => lanes.pages,
        Lane::Fetch => lanes.fetches,
        Lane::Thumb => lanes.artwork,
        Lane::Art => lanes.art,
    }
}

/// When each cover was ready, in request order, from the start.
fn run_grid(fetch: &Arc<Warm>) -> Vec<Duration> {
    let fetch: Arc<dyn CoverFetch> = fetch.clone();
    let target = Kind::Cover.target(2.0);
    let jobs: Vec<(usize, Job)> = (0..COVERS)
        .map(|i| {
            let job = art::remote_job(url(i), key(i), target, Arc::clone(&fetch), 0);
            (i, job)
        })
        .collect();
    let lane = jobs[0].1.lane;
    // The visible covers are asked for in one frame and the newest runs
    // first; the rest come later, as the grid scrolls or is prefetched.
    let mut queue: VecDeque<(usize, Job)> = VecDeque::new();
    let mut rest: Vec<(usize, Job)> = jobs;
    let later = rest.split_off(VISIBLE);
    for job in rest.into_iter().rev() {
        queue.push_back(job);
    }
    queue.extend(later);
    let queue = Mutex::new(queue);
    let ready = Mutex::new(vec![Duration::ZERO; COVERS]);
    let start = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..slots(lane) {
            s.spawn(|| {
                loop {
                    let Some((i, job)) = queue.lock().unwrap().pop_front() else {
                        return;
                    };
                    match (job.run)() {
                        Ok(Step::Done(_) | Step::Show(..)) => {}
                        Ok(_) => panic!("cover {i} was not on disk"),
                        Err(e) => panic!("cover {i}: {e}"),
                    }
                    ready.lock().unwrap()[i] = start.elapsed();
                }
            });
        }
    });
    ready.into_inner().unwrap()
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

#[test]
#[ignore = "a benchmark: run it on its own, with --run-ignored"]
fn bench_warm_start_grid() {
    let root = tempfile::tempdir().unwrap();
    fixture(root.path());
    let thumb_bytes = std::fs::read(root.path().join("thumbs").join(thumbs::file_name(&key(0))))
        .unwrap()
        .len();

    // Each stage on its own, averaged over the visible grid.
    let at = Instant::now();
    let store = ThumbStore::open(&root.path().join("thumbs"), thumbs::DEFAULT_BUDGET).unwrap();
    let open = at.elapsed();
    let (mut read, mut decoded) = (Duration::ZERO, Duration::ZERO);
    for i in 0..VISIBLE {
        let at = Instant::now();
        let thumb = store.get(&key(i)).unwrap();
        read += at.elapsed();
        let at = Instant::now();
        let image = decode::decode(&thumb.bytes, decode::DecodeLimits::default()).unwrap();
        decoded += at.elapsed();
        assert_eq!(image.size(0).width.0, 480);
    }
    drop(store);
    let original = {
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(picture(1))
            .into_rgb8()
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let at = Instant::now();
        let _ = art::shrink(&bytes, Kind::Cover.target(1.0)).unwrap();
        at.elapsed()
    };
    let per = |d: Duration| d / u32::try_from(VISIBLE).unwrap();

    // The grid, through the cover jobs.
    let warm = Arc::new(Warm {
        dir: root.path().to_owned(),
        thumbs: std::sync::OnceLock::new(),
    });
    let ready = run_grid(&warm);
    let first = ready[..VISIBLE].iter().min().copied().unwrap();
    let grid = ready[..VISIBLE].iter().max().copied().unwrap();
    let all = ready.iter().max().copied().unwrap();

    let build = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    println!(
        "warm start, {build} build, {COVERS} covers of 480x720 ({} KiB each on disk), \
         {} slots:",
        thumb_bytes / 1024,
        slots(art::remote_job(url(0), key(0), Kind::Cover.target(2.0), warm.clone(), 0).lane)
    );
    println!("  thumbnail folder open: {}", ms(open));
    println!(
        "  per cover: thumbnail read {}, decode {}",
        ms(per(read)),
        ms(per(decoded))
    );
    println!(
        "  per cover without a thumbnail: original decode and resize {}",
        ms(original)
    );
    println!("  first cover ready: {}", ms(first));
    println!("  visible grid ({VISIBLE}) ready: {}", ms(grid));
    println!("  all {COVERS} ready: {}", ms(all));
}
