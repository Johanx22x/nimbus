// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Resized artwork kept on disk, so a cover drawn last time is read back
//! at its final size instead of being decoded and resized again.
//!
//! Each thumbnail is one file named by the SHA-256 of its key (the key,
//! which may hold an address, is never written down), holding:
//!
//! - [`MAGIC`];
//! - three bytes with the image's average colour (red, green, blue), its
//!   placeholder while it loads ([`ThumbStore::tone`]);
//! - one byte with the length of the source's version, then the version:
//!   the content hash of the downloaded original, or a file's size and
//!   modification time. A thumbnail whose version no longer matches its
//!   source is out of date and is made again;
//! - the image, as JPEG when it is opaque and PNG when it is not.
//!
//! Files of the first format, [`MAGIC_V1`], have no colour and are read
//! as they are; the image cache writes the colour in once it has decoded
//! one ([`ThumbStore::retone`]), without encoding the image again.
//!
//! The colours of every thumbnail are read when the folder opens, so a
//! placeholder can take its image's colour before the image is read.
//!
//! The folder is bounded: after each write the least recently used files
//! are deleted until it holds at most its budget ([`DEFAULT_BUDGET`]).
//! "Used" is the file's modification time, set again on every read, so
//! the order survives a restart. Damaged files are deleted when read.
//!
//! The store is safe to share between threads. Only one process may use
//! a folder: the app opens it next to the cover cache, whose lock it
//! holds ([`crate::services::covers`]).

use std::{
    collections::HashMap,
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use platform::fs::OpenOptionsExt as _;
use sha2::{Digest as _, Sha256};

/// The first bytes of every thumbnail file written now.
pub const MAGIC: &[u8; 8] = b"TENOTHB2"; // Format tag: keeps the former name (ADR 0036).

/// The first bytes of a thumbnail file of the first format, without a
/// colour.
pub const MAGIC_V1: &[u8; 8] = b"TENOTHB1"; // Format tag: keeps the former name (ADR 0036).

/// The bytes before the version: the magic and, from the second format
/// on, the colour.
const HEADER: usize = 8 + 3;

/// The default budget of the folder: about 2,000 covers at 480×720.
pub const DEFAULT_BUDGET: u64 = 192 * 1024 * 1024;

/// Thumbnail files larger than this are not read.
pub const MAX_FILE: u64 = 16 * 1024 * 1024;

/// The JPEG quality thumbnails are written at: no visible loss at the
/// size they are drawn.
const JPEG_QUALITY: u8 = 90;

const SUFFIX: &str = ".thumb";
const TMP_PREFIX: &str = ".tmp-";

/// A thumbnail read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thumb {
    /// The version of the source it was made from.
    pub version: String,
    /// The image's average colour, unless the file is of the first format.
    pub tone: Option<[u8; 3]>,
    /// The encoded image.
    pub bytes: Vec<u8>,
}

struct Entry {
    size: u64,
    /// The image's average colour, if the file has one.
    tone: Option<[u8; 3]>,
    /// When it was last used: wall-clock seconds, then the order of use
    /// within this run, so two uses in one second are told apart.
    used: (u64, u64),
}

#[derive(Default)]
struct Index {
    files: HashMap<String, Entry>,
    total: u64,
    /// Counts uses in this run.
    uses: u64,
}

impl Index {
    /// The use time for a use now.
    fn use_now(&mut self) -> (u64, u64) {
        self.uses += 1;
        (seconds(SystemTime::now()), self.uses)
    }

    fn insert(&mut self, name: String, file: Entry) {
        self.total += file.size;
        if let Some(old) = self.files.insert(name, file) {
            self.total -= old.size;
        }
    }

    fn remove(&mut self, name: &str) {
        if let Some(old) = self.files.remove(name) {
            self.total -= old.size;
        }
    }
}

/// The thumbnail folder.
pub struct ThumbStore {
    dir: PathBuf,
    budget: u64,
    index: Mutex<Index>,
    /// Names temporary files apart within this process.
    next_tmp: AtomicU64,
}

impl ThumbStore {
    /// Opens the folder `dir`, creating it (0700) if needed, deleting
    /// leftover temporary files and, if it holds more than `budget`
    /// bytes, the least recently used thumbnails.
    ///
    /// # Errors
    ///
    /// If the folder cannot be created or listed.
    pub fn open(dir: &Path, budget: u64) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        platform::fs::set_mode(dir, 0o700)?;
        let mut index = Index::default();
        for item in fs::read_dir(dir)? {
            let item = item?;
            let name = item.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with(TMP_PREFIX) {
                let _ = fs::remove_file(item.path());
            } else if is_name(name) {
                let meta = item.metadata()?;
                let used = (meta.modified().map_or(0, seconds), 0);
                index.insert(
                    name.to_owned(),
                    Entry {
                        size: meta.len(),
                        tone: read_tone(&item.path()),
                        used,
                    },
                );
            }
        }
        let store = Self {
            dir: dir.to_owned(),
            budget,
            index: Mutex::new(index),
            next_tmp: AtomicU64::new(0),
        };
        store.evict(None);
        Ok(store)
    }

    /// The thumbnail under `key`, if there is an intact one.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<Thumb> {
        let name = name(key);
        if !self.index().files.contains_key(&name) {
            return None;
        }
        let path = self.dir.join(&name);
        let read = || -> io::Result<Option<Thumb>> {
            let bytes = crate::images::read_capped(&path, MAX_FILE)
                .map_err(|e| io::Error::other(e.to_string()))?;
            let thumb = parse(bytes);
            if thumb.is_some() {
                // Counts as a use, here and after a restart.
                let now = SystemTime::now();
                if let Ok(file) = fs::File::options().write(true).open(&path) {
                    let _ = file.set_modified(now);
                }
                let mut index = self.index();
                let used = index.use_now();
                if let Some(file) = index.files.get_mut(&name) {
                    file.used = used;
                    file.tone = thumb.as_ref().and_then(|t| t.tone);
                }
            }
            Ok(thumb)
        };
        if let Ok(Some(thumb)) = read() {
            Some(thumb)
        } else {
            // Damaged, or gone: forget it.
            let _ = fs::remove_file(&path);
            self.index().remove(&name);
            None
        }
    }

    /// Writes `image` as the thumbnail under `key`, made from a source at
    /// `version`, with its average colour, then keeps the folder within
    /// its budget.
    ///
    /// # Errors
    ///
    /// If the image cannot be encoded or the file written.
    pub fn put(&self, key: &str, version: &str, image: &image::RgbaImage) -> io::Result<()> {
        let mut encoded = Vec::with_capacity(64 * 1024);
        encode(image, &mut encoded)?;
        self.write(key, version, tone(image.as_raw(), false), &encoded)
    }

    /// Writes `thumb` again with its colour `tone`, without encoding its
    /// image again: for a file of the first format, once its image is
    /// decoded and its colour known.
    ///
    /// # Errors
    ///
    /// If the file cannot be written.
    pub fn retone(&self, key: &str, thumb: &Thumb, tone: [u8; 3]) -> io::Result<()> {
        self.write(key, &thumb.version, tone, &thumb.bytes)
    }

    /// The average colour of the thumbnail under `key`, if it is held and
    /// has one. No disk access: the colours are read when the folder
    /// opens and kept up as files are written.
    #[must_use]
    pub fn tone(&self, key: &str) -> Option<[u8; 3]> {
        self.index().files.get(&name(key)).and_then(|f| f.tone)
    }

    fn write(&self, key: &str, version: &str, tone: [u8; 3], encoded: &[u8]) -> io::Result<()> {
        let version = version.as_bytes();
        let Ok(len) = u8::try_from(version.len()) else {
            return Err(io::Error::other("the version is too long"));
        };
        let mut out = Vec::with_capacity(HEADER + 1 + version.len() + encoded.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&tone);
        out.push(len);
        out.extend_from_slice(version);
        out.extend_from_slice(encoded);

        let name = name(key);
        let tmp = self.dir.join(format!(
            "{TMP_PREFIX}{}-{}",
            std::process::id(),
            self.next_tmp.fetch_add(1, Ordering::Relaxed)
        ));
        let written = (|| {
            let mut file = fs::File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)?;
            file.write_all(&out)?;
            fs::rename(&tmp, self.dir.join(&name))
        })();
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        let mut index = self.index();
        let used = index.use_now();
        index.insert(
            name.clone(),
            Entry {
                size: out.len() as u64,
                tone: Some(tone),
                used,
            },
        );
        drop(index);
        self.evict(Some(&name));
        Ok(())
    }

    /// Deletes the thumbnail under `key`, if any.
    pub fn remove(&self, key: &str) {
        let name = name(key);
        self.index().remove(&name);
        let _ = fs::remove_file(self.dir.join(&name));
    }

    /// Deletes every thumbnail.
    ///
    /// # Errors
    ///
    /// If a file cannot be deleted.
    pub fn clear(&self) -> io::Result<()> {
        // Unlinked after the lock is let go: the UI thread looks colours up
        // under it, and must not wait on the disk.
        let files = std::mem::take(&mut *self.index()).files;
        for name in files.keys() {
            match fs::remove_file(self.dir.join(name)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    /// Bytes the folder holds now.
    #[must_use]
    pub fn used_bytes(&self) -> u64 {
        self.index().total
    }

    /// Deletes the least recently used files, never `keep`, until the
    /// folder is within its budget.
    fn evict(&self, keep: Option<&str>) {
        let mut gone = Vec::new();
        let mut index = self.index();
        while index.total > self.budget {
            let Some(oldest) = index
                .files
                .iter()
                .filter(|(name, _)| Some(name.as_str()) != keep)
                .min_by_key(|(_, file)| file.used)
                .map(|(name, _)| name.clone())
            else {
                break;
            };
            index.remove(&oldest);
            gone.push(oldest);
        }
        // Unlinked after the lock is let go, as in `clear`.
        drop(index);
        for name in gone {
            let _ = fs::remove_file(self.dir.join(name));
        }
    }

    fn index(&self) -> std::sync::MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Appends `image` to `out`: JPEG when every pixel is opaque, PNG (fast
/// compression) when not.
fn encode(image: &image::RgbaImage, out: &mut Vec<u8>) -> io::Result<()> {
    use image::ImageEncoder as _;
    let opaque = image.pixels().all(|p| p.0[3] == u8::MAX);
    let (w, h) = image.dimensions();
    let result = if opaque {
        let rgb = image::DynamicImage::ImageRgba8(image.clone()).into_rgb8();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut *out, JPEG_QUALITY).write_image(
            rgb.as_raw(),
            w,
            h,
            image::ExtendedColorType::Rgb8,
        )
    } else {
        image::codecs::png::PngEncoder::new_with_quality(
            &mut *out,
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::Adaptive,
        )
        .write_image(image.as_raw(), w, h, image::ExtendedColorType::Rgba8)
    };
    result.map_err(io::Error::other)
}

/// The average colour of `pixels`, four bytes each, red first unless
/// `bgra`, weighted by their alpha. Samples a few thousand of them: a
/// placeholder needs no more.
#[must_use]
pub fn tone(pixels: &[u8], bgra: bool) -> [u8; 3] {
    const SAMPLES: usize = 4096;
    let count = pixels.len() / 4;
    let step = (count / SAMPLES).max(1);
    let mut sum = [0u64; 3];
    let mut weight = 0u64;
    for pixel in pixels.as_chunks::<4>().0.iter().step_by(step) {
        let alpha = u64::from(pixel[3]);
        for (total, channel) in sum.iter_mut().zip(&pixel[..3]) {
            *total += u64::from(*channel) * alpha;
        }
        weight += alpha;
    }
    if weight == 0 {
        return [0; 3];
    }
    let [mut r, g, mut b] = sum.map(|total| u8::try_from(total / weight).unwrap_or(u8::MAX));
    if bgra {
        std::mem::swap(&mut r, &mut b);
    }
    [r, g, b]
}

/// The colour in the header of the file at `path`, if it has one.
fn read_tone(path: &Path) -> Option<[u8; 3]> {
    use std::io::Read as _;
    let mut head = [0; HEADER];
    fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    let tone = head.strip_prefix(MAGIC.as_slice())?;
    tone.try_into().ok()
}

/// The version, colour and image of a thumbnail file, or `None` if it is
/// not one.
fn parse(mut bytes: Vec<u8>) -> Option<Thumb> {
    let (tone, rest) = if let Some(rest) = bytes.strip_prefix(MAGIC.as_slice()) {
        let (tone, rest) = rest.split_first_chunk::<3>()?;
        (Some(*tone), rest)
    } else {
        (None, bytes.strip_prefix(MAGIC_V1.as_slice())?)
    };
    let (&len, rest) = rest.split_first()?;
    let len = usize::from(len);
    if rest.len() <= len {
        return None;
    }
    let version = std::str::from_utf8(&rest[..len]).ok()?.to_owned();
    let start = bytes.len() - rest.len() + len;
    bytes.drain(..start);
    Some(Thumb {
        version,
        tone,
        bytes,
    })
}

/// Fuzzing only: [`parse`], for the fuzz targets (`fuzz/`).
#[cfg(fuzzing)]
#[doc(hidden)]
#[must_use]
pub fn fuzz_parse(bytes: Vec<u8>) -> Option<Thumb> {
    parse(bytes)
}

/// The file name of `key`.
fn name(key: &str) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(key.as_bytes());
    let mut name = String::with_capacity(64 + SUFFIX.len());
    for b in digest {
        let _ = write!(name, "{b:02x}");
    }
    name.push_str(SUFFIX);
    name
}

/// The file name of `key`, for tests that lay out a folder.
#[cfg(test)]
pub(crate) fn file_name(key: &str) -> String {
    name(key)
}

fn is_name(s: &str) -> bool {
    s.strip_suffix(SUFFIX).is_some_and(|hex| {
        hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn seconds(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opaque(w: u32, h: u32) -> image::RgbaImage {
        image::RgbaImage::from_fn(w, h, |x, y| {
            image::Rgba([x.to_le_bytes()[0], y.to_le_bytes()[0], 0x40, 0xff])
        })
    }

    #[test]
    fn a_thumbnail_comes_back_with_its_version_and_size() {
        let dir = tempfile::tempdir().unwrap();
        let store = ThumbStore::open(dir.path(), DEFAULT_BUDGET).unwrap();
        assert_eq!(store.get("cover@240x360:a"), None);
        store.put("cover@240x360:a", "v1", &opaque(24, 36)).unwrap();
        let thumb = store.get("cover@240x360:a").unwrap();
        assert_eq!(thumb.version, "v1");
        let decoded = image::load_from_memory(&thumb.bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (24, 36));
        assert_eq!(
            image::guess_format(&thumb.bytes).unwrap(),
            image::ImageFormat::Jpeg,
            "opaque art is stored as JPEG"
        );

        // Transparent art keeps its alpha.
        let clear = image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 0]));
        store.put("logo", "v1", &clear).unwrap();
        let back = store.get("logo").unwrap();
        assert_eq!(
            image::guess_format(&back.bytes).unwrap(),
            image::ImageFormat::Png
        );

        // It survives a restart; the key is not on disk.
        drop(store);
        let store = ThumbStore::open(dir.path(), DEFAULT_BUDGET).unwrap();
        assert!(store.get("cover@240x360:a").is_some());
        for item in fs::read_dir(dir.path()).unwrap() {
            let name = item.unwrap().file_name().into_string().unwrap();
            assert!(is_name(&name), "{name}");
            assert!(!name.contains("cover"));
        }
    }

    #[test]
    fn the_folder_keeps_the_most_recently_used_within_its_budget() {
        let dir = tempfile::tempdir().unwrap();
        let one = {
            let probe = ThumbStore::open(&dir.path().join("probe"), DEFAULT_BUDGET).unwrap();
            probe.put("x", "v", &opaque(16, 16)).unwrap();
            probe.used_bytes()
        };
        let store = ThumbStore::open(&dir.path().join("t"), one * 3).unwrap();
        for key in ["a", "b", "c"] {
            store.put(key, "v", &opaque(16, 16)).unwrap();
        }
        // Reading `a` counts as a use, so `b` is now the oldest.
        assert!(store.get("a").is_some());
        store.put("d", "v", &opaque(16, 16)).unwrap();
        assert!(store.used_bytes() <= one * 3);
        let held = |key| store.index().files.contains_key(&name(key));
        assert!(!held("b"), "the least recently used goes");
        assert!(held("a") && held("c") && held("d"));
    }

    #[test]
    fn damaged_files_and_leftovers_are_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let store = ThumbStore::open(dir.path(), DEFAULT_BUDGET).unwrap();
        store.put("a", "v1", &opaque(8, 8)).unwrap();
        fs::write(
            dir.path().join(name("a")),
            [&MAGIC_V1[..], b"\x05v1"].concat(),
        )
        .unwrap();
        assert_eq!(store.get("a"), None);
        assert!(!dir.path().join(name("a")).exists());

        fs::write(dir.path().join(".tmp-1-1"), b"half").unwrap();
        let reopened = ThumbStore::open(dir.path(), DEFAULT_BUDGET).unwrap();
        assert!(!dir.path().join(".tmp-1-1").exists());
        assert_eq!(reopened.used_bytes(), 0);
    }

    #[test]
    fn each_thumbnail_keeps_its_colour_known_from_the_moment_the_folder_opens() {
        let dir = tempfile::tempdir().unwrap();
        let store = ThumbStore::open(dir.path(), DEFAULT_BUDGET).unwrap();
        let teal = image::RgbaImage::from_pixel(24, 36, image::Rgba([0, 128, 128, 255]));
        store.put("cover", "v1", &teal).unwrap();
        let near = |got: Option<[u8; 3]>, want: [u8; 3]| {
            let got = got.expect("a colour");
            assert!(
                got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 2),
                "{got:?} is not {want:?}"
            );
        };
        near(store.tone("cover"), [0, 128, 128]);
        near(store.get("cover").unwrap().tone, [0, 128, 128]);
        assert_eq!(store.tone("missing"), None);

        // After a restart, before any image is read.
        drop(store);
        let store = ThumbStore::open(dir.path(), DEFAULT_BUDGET).unwrap();
        near(store.tone("cover"), [0, 128, 128]);
    }

    #[test]
    fn a_thumbnail_of_the_first_format_is_read_and_gets_its_colour() {
        let dir = tempfile::tempdir().unwrap();
        // As the first format wrote it: the magic, the version, the image.
        let mut encoded = Vec::new();
        encode(&opaque(8, 8), &mut encoded).unwrap();
        let mut file = MAGIC_V1.to_vec();
        file.push(2);
        file.extend_from_slice(b"v1");
        file.extend_from_slice(&encoded);
        fs::write(dir.path().join(name("old")), &file).unwrap();

        let store = ThumbStore::open(dir.path(), DEFAULT_BUDGET).unwrap();
        assert_eq!(store.tone("old"), None);
        let thumb = store.get("old").unwrap();
        assert_eq!(
            (thumb.version.as_str(), thumb.tone, &thumb.bytes),
            ("v1", None, &encoded)
        );

        store.retone("old", &thumb, [1, 2, 3]).unwrap();
        assert_eq!(store.tone("old"), Some([1, 2, 3]));
        let again = store.get("old").unwrap();
        assert_eq!(again.tone, Some([1, 2, 3]));
        assert_eq!(again.bytes, encoded, "the image is not encoded again");
        assert!(
            fs::read(dir.path().join(name("old")))
                .unwrap()
                .starts_with(MAGIC)
        );
    }

    #[test]
    fn the_colour_is_the_average_of_what_is_seen() {
        // Half red, half blue: purple.
        let mut pixels = Vec::new();
        for i in 0..100 {
            pixels.extend_from_slice(if i % 2 == 0 {
                &[255, 0, 0, 255]
            } else {
                &[0, 0, 255, 255]
            });
        }
        assert_eq!(tone(&pixels, false), [127, 0, 127]);
        // Clear pixels do not count.
        let mut clear = vec![0, 255, 0, 255];
        clear.extend_from_slice(&[255, 0, 0, 0]);
        assert_eq!(tone(&clear, false), [0, 255, 0]);
        assert_eq!(tone(&[9, 9, 9, 0], false), [0, 0, 0], "nothing seen");
        // Blue first: read the other way round.
        assert_eq!(tone(&[10, 20, 30, 255], true), [30, 20, 10]);
        // A large image is sampled, still evenly.
        let big = image::RgbaImage::from_pixel(1000, 1000, image::Rgba([40, 50, 60, 255]));
        assert_eq!(tone(big.as_raw(), false), [40, 50, 60]);
    }

    #[cfg(unix)]
    #[test]
    fn files_are_private_and_clear_empties_the_folder() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let store = ThumbStore::open(&dir.path().join("t"), DEFAULT_BUDGET).unwrap();
        store.put("a", "v1", &opaque(8, 8)).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.path().join("t")), 0o700);
        assert_eq!(mode(&dir.path().join("t").join(name("a"))), 0o600);
        store.clear().unwrap();
        assert_eq!(store.used_bytes(), 0);
        assert_eq!(fs::read_dir(dir.path().join("t")).unwrap().count(), 0);
        store.remove("never-there");
    }

    /// The tags in files written before the rename (ADR 0036): changing
    /// one makes every existing file unreadable.
    #[test]
    fn the_format_tags_keep_the_former_name() {
        assert_eq!(MAGIC, b"TENOTHB2"); // Format tag: keeps the former name (ADR 0036).
        assert_eq!(MAGIC_V1, b"TENOTHB1"); // Format tag: keeps the former name (ADR 0036).
    }
}
