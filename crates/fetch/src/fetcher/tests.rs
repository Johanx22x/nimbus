// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::{
    fs,
    sync::Barrier,
    thread,
    time::{Duration, Instant},
};

use super::*;
use crate::{
    test_support::{Body, Canned, FakeClock, Mock, Seen, Server, Step, image},
    transport::Ureq,
};

const HOST: &str = "img.example.test";
const URL: &str = "https://img.example.test/covers/1.png";
const DAY: Duration = Duration::from_hours(24);

struct Rig {
    dir: tempfile::TempDir,
    mock: Mock,
    clock: FakeClock,
}

impl Rig {
    fn new(steps: impl IntoIterator<Item = Step>) -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            mock: Mock::new(steps),
            clock: FakeClock::new(),
        }
    }

    fn cache_dir(&self) -> PathBuf {
        self.dir.path().join(domain::product::BINARY).join("images")
    }

    fn fetcher(&self) -> Fetcher {
        self.fetcher_with(Limits::new([HOST]))
    }

    fn fetcher_with(&self, limits: Limits) -> Fetcher {
        Fetcher::with_parts(
            &self.cache_dir(),
            limits,
            Box::new(self.mock.clone()),
            Box::new(self.clock.clone()),
        )
        .unwrap()
    }

    /// Every name in the cache folder.
    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(self.cache_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    /// Names other than the index: images and leftovers.
    fn files(&self) -> Vec<String> {
        self.names()
            .into_iter()
            .filter(|n| n != "index" && n != "lock")
            .collect()
    }
}

fn png(len: usize) -> Vec<u8> {
    image(MediaType::Png, len)
}

fn ok(bytes: Vec<u8>) -> Step {
    Canned::ok(bytes).into()
}

// --- Basics --------------------------------------------------------------

#[test]
fn a_fetch_downloads_once_and_then_serves_from_disk() {
    let bytes = png(1000);
    let rig = Rig::new([ok(bytes.clone())]);
    let f = rig.fetcher();
    let a = f.fetch(URL).unwrap();
    assert_eq!(a.media_type, MediaType::Png);
    assert_eq!(fs::read(&a.path).unwrap(), bytes);
    let b = f.fetch(URL).unwrap();
    assert_eq!(a, b);
    assert_eq!(rig.mock.calls(), 1);
}

#[test]
fn each_format_is_typed_from_its_bytes() {
    for m in [
        MediaType::Jpeg,
        MediaType::Png,
        MediaType::WebP,
        MediaType::Gif,
    ] {
        let rig = Rig::new([ok(image(m, 300))]);
        assert_eq!(rig.fetcher().fetch(URL).unwrap().media_type, m);
    }
}

#[test]
fn the_cache_survives_a_restart() {
    let rig = Rig::new([ok(png(500))]);
    let path = rig.fetcher().fetch(URL).unwrap().path;
    let again = rig.fetcher().fetch(URL).unwrap();
    assert_eq!(again.path, path);
    assert_eq!(rig.mock.calls(), 1);
}

// --- URL limits ----------------------------------------------------------

#[test]
fn plain_http_is_refused_without_a_request() {
    let rig = Rig::new([]);
    let e = rig
        .fetcher()
        .fetch("http://img.example.test/a.png")
        .unwrap_err();
    assert!(matches!(e, Error::NotHttps), "{e:?}");
    assert_eq!(rig.mock.calls(), 0);
}

#[test]
fn hosts_off_the_allowlist_are_refused_without_a_request() {
    let rig = Rig::new([]);
    let e = rig
        .fetcher()
        .fetch("https://other.example.test/a.png")
        .unwrap_err();
    assert!(
        matches!(e, Error::HostNotAllowed(ref h) if h == "other.example.test"),
        "{e:?}"
    );
    assert_eq!(rig.mock.calls(), 0);
}

#[test]
fn the_default_limits_allow_no_host() {
    let rig = Rig::new([]);
    let e = rig.fetcher_with(Limits::default()).fetch(URL).unwrap_err();
    assert!(matches!(e, Error::HostNotAllowed(_)), "{e:?}");
}

// --- Redirects -----------------------------------------------------------

#[test]
fn redirects_on_the_same_host_are_followed() {
    let rig = Rig::new([
        Canned::redirect("/b.png").into(),
        Canned::redirect("https://img.example.test/c.png").into(),
        Canned::redirect("d.png").into(),
        ok(png(100)),
    ]);
    rig.fetcher().fetch(URL).unwrap();
    let urls: Vec<String> = rig.mock.seen().into_iter().map(|s| s.url).collect();
    assert_eq!(
        urls,
        [
            URL,
            "https://img.example.test/b.png",
            "https://img.example.test/c.png",
            "https://img.example.test/d.png",
        ]
    );
}

#[test]
fn a_fourth_redirect_is_refused() {
    let rig = Rig::new([
        Canned::redirect("/1.png").into(),
        Canned::redirect("/2.png").into(),
        Canned::redirect("/3.png").into(),
        Canned::redirect("/4.png").into(),
    ]);
    let e = rig.fetcher().fetch(URL).unwrap_err();
    assert!(matches!(e, Error::TooManyRedirects), "{e:?}");
    assert_eq!(rig.mock.calls(), 4);
}

#[test]
fn a_redirect_to_another_host_is_refused_even_if_allowed() {
    let rig = Rig::new([Canned::redirect("https://cdn.example.test/a.png").into()]);
    let e = rig
        .fetcher_with(Limits::new([HOST, "cdn.example.test"]))
        .fetch(URL)
        .unwrap_err();
    assert!(matches!(e, Error::RedirectToOtherHost), "{e:?}");
    assert_eq!(rig.mock.calls(), 1);
}

#[test]
fn a_redirect_to_plain_http_is_refused() {
    let rig = Rig::new([Canned::redirect("http://img.example.test/a.png").into()]);
    let e = rig.fetcher().fetch(URL).unwrap_err();
    assert!(matches!(e, Error::NotHttps), "{e:?}");
    assert_eq!(rig.mock.calls(), 1);
}

#[test]
fn a_redirect_without_location_is_refused() {
    let rig = Rig::new([Canned::status(301).into()]);
    let e = rig.fetcher().fetch(URL).unwrap_err();
    assert!(matches!(e, Error::BadRedirect), "{e:?}");
}

#[test]
fn error_statuses_are_errors() {
    for status in [404, 500, 204, 206] {
        let rig = Rig::new([Canned::status(status).into()]);
        let e = rig.fetcher().fetch(URL).unwrap_err();
        assert!(matches!(e, Error::Status(s) if s == status), "{e:?}");
        assert!(rig.files().is_empty(), "left behind: {:?}", rig.files());
    }
}

// --- Body limits ---------------------------------------------------------

#[test]
fn the_body_cap_is_inclusive_and_8_mib_by_default() {
    assert_eq!(Limits::default().max_body, 8 * 1024 * 1024);
    let limits = Limits {
        max_body: 4096,
        ..Limits::new([HOST])
    };
    let rig = Rig::new([ok(png(4096))]);
    rig.fetcher_with(limits.clone()).fetch(URL).unwrap();
    let rig = Rig::new([ok(png(4097))]);
    let e = rig.fetcher_with(limits).fetch(URL).unwrap_err();
    assert!(matches!(e, Error::TooLarge { limit: 4096 }), "{e:?}");
}

#[test]
fn a_body_over_the_cap_is_cut_off_without_a_length() {
    let rig = Rig::new([Canned {
        body: Body::Endless {
            prefix: png(16),
            len: 64 * 1024 * 1024,
        },
        ..Canned::ok(Vec::new()).length(None)
    }
    .into()]);
    let limits = Limits {
        max_body: 4096,
        ..Limits::new([HOST])
    };
    let e = rig.fetcher_with(limits).fetch(URL).unwrap_err();
    assert!(matches!(e, Error::TooLarge { limit: 4096 }), "{e:?}");
    assert!(rig.files().is_empty(), "left behind: {:?}", rig.files());
}

#[test]
fn a_small_content_length_is_not_believed() {
    let rig = Rig::new([Canned::ok(png(10_000)).length(Some(100)).into()]);
    let limits = Limits {
        max_body: 4096,
        ..Limits::new([HOST])
    };
    let e = rig.fetcher_with(limits).fetch(URL).unwrap_err();
    assert!(matches!(e, Error::TooLarge { .. }), "{e:?}");
}

#[test]
fn a_large_content_length_is_refused_before_reading() {
    let rig = Rig::new([Canned {
        body: Body::Untouchable,
        ..Canned::ok(Vec::new()).length(Some(1 << 30))
    }
    .into()]);
    let e = rig.fetcher().fetch(URL).unwrap_err();
    assert!(matches!(e, Error::TooLarge { .. }), "{e:?}");
}

#[test]
fn a_body_shorter_than_its_length_is_refused() {
    let rig = Rig::new([Canned::ok(png(100)).length(Some(200)).into()]);
    let e = rig.fetcher().fetch(URL).unwrap_err();
    assert!(matches!(e, Error::LengthMismatch), "{e:?}");
    assert!(rig.files().is_empty(), "left behind: {:?}", rig.files());
}

// --- Content type --------------------------------------------------------

#[test]
fn non_images_are_refused_whatever_the_header_says() {
    for body in [
        b"<!DOCTYPE html><html><body>not an image</body></html>".to_vec(),
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".to_vec(),
        b"\x00\x00\x00\x1cftypavif\x00\x00\x00\x00".to_vec(),
        b"GIF".to_vec(),
        Vec::new(),
    ] {
        let rig = Rig::new([ok(body.clone())]);
        let e = rig.fetcher().fetch(URL).unwrap_err();
        assert!(matches!(e, Error::UnsupportedType), "{body:?}: {e:?}");
        assert!(rig.files().is_empty(), "left behind: {:?}", rig.files());
    }
}

#[test]
fn a_non_image_is_refused_after_the_first_bytes() {
    // An endless HTML body is stopped at the sniff, not at the cap.
    let rig = Rig::new([Canned {
        body: Body::Endless {
            prefix: b"<html><head>".to_vec(),
            len: 64 * 1024 * 1024,
        },
        ..Canned::ok(Vec::new()).length(None)
    }
    .into()]);
    let e = rig.fetcher().fetch(URL).unwrap_err();
    assert!(matches!(e, Error::UnsupportedType), "{e:?}");
}

// --- Disk layout ---------------------------------------------------------

#[test]
fn files_are_named_by_a_hash_and_the_url_is_not_on_disk() {
    let rig = Rig::new([ok(png(100))]);
    let img = rig.fetcher().fetch(URL).unwrap();
    let name = img.path.file_name().unwrap().to_str().unwrap().to_owned();
    assert_eq!(name, cache::key(URL));
    assert_eq!(name.len(), 64);
    assert!(name.bytes().all(|b| b.is_ascii_hexdigit()));
    for n in rig.names() {
        assert!(!n.contains("covers"), "{n}");
        let text = fs::read(rig.cache_dir().join(&n)).unwrap();
        let text = String::from_utf8_lossy(&text);
        assert!(!text.contains("example.test"), "the URL leaked into {n}");
    }
}

#[cfg(unix)]
#[test]
fn files_are_0600_and_folders_0700() {
    let rig = Rig::new([ok(png(100))]);
    let img = rig.fetcher().fetch(URL).unwrap();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&img.path), 0o600);
    assert_eq!(mode(&rig.cache_dir().join("index")), 0o600);
    assert_eq!(mode(&rig.cache_dir()), 0o700);
    assert_eq!(mode(rig.cache_dir().parent().unwrap()), 0o700);
}

#[cfg(unix)]
#[test]
fn a_loose_existing_folder_is_tightened() {
    let rig = Rig::new([]);
    fs::create_dir_all(rig.cache_dir()).unwrap();
    fs::set_permissions(rig.cache_dir(), fs::Permissions::from_mode(0o755)).unwrap();
    let _f = rig.fetcher();
    let mode = fs::metadata(rig.cache_dir()).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
}

#[test]
fn a_failed_refresh_keeps_the_old_file_and_leaves_no_temporary() {
    let old = png(300);
    let rig = Rig::new([Canned::ok(old.clone()).etag("\"v1\"").into()]);
    let f = rig.fetcher_with(Limits {
        max_body: 1000,
        ..Limits::new([HOST])
    });
    f.fetch(URL).unwrap();
    rig.clock.advance(8 * DAY);
    rig.mock.push([ok(png(5000))]);
    let img = f.fetch(URL).unwrap();
    assert_eq!(fs::read(&img.path).unwrap(), old);
    assert_eq!(
        rig.names(),
        [cache::key(URL), "index".into(), "lock".into()]
    );
}

#[test]
fn stale_temporaries_and_unknown_files_are_swept_on_open() {
    let rig = Rig::new([ok(png(100))]);
    rig.fetcher().fetch(URL).unwrap();
    let dir = rig.cache_dir();
    let orphan = cache::key("https://img.example.test/never-indexed.png");
    fs::write(dir.join(".tmp-1-1"), b"half").unwrap();
    fs::write(dir.join(&orphan), b"orphan").unwrap();
    fs::write(dir.join("notes.txt"), b"not ours").unwrap();
    let _f = rig.fetcher();
    assert_eq!(
        rig.names(),
        [
            cache::key(URL),
            "index".into(),
            "lock".into(),
            "notes.txt".into()
        ]
    );
}

// --- Corruption ----------------------------------------------------------

/// Damages the file, optionally reopens the cache, and expects a refetch.
fn refetches_after(reopen: bool, damage: impl FnOnce(&Path)) {
    let bytes = png(2000);
    let rig = Rig::new([ok(bytes.clone()), ok(bytes.clone())]);
    let mut f = rig.fetcher();
    let img = f.fetch(URL).unwrap();
    damage(&img.path);
    if reopen {
        drop(f);
        f = rig.fetcher();
    }
    let again = f.fetch(URL).unwrap();
    assert_eq!(fs::read(&again.path).unwrap(), bytes);
    assert_eq!(rig.mock.calls(), 2);
}

#[test]
fn a_truncated_file_is_refetched() {
    refetches_after(false, |p| {
        let b = fs::read(p).unwrap();
        fs::write(p, &b[..b.len() / 2]).unwrap();
    });
}

#[test]
fn a_flipped_byte_is_refetched_after_a_restart() {
    refetches_after(true, |p| {
        let mut b = fs::read(p).unwrap();
        b[1000] ^= 0xFF;
        fs::write(p, &b).unwrap();
    });
}

#[test]
fn a_missing_file_is_refetched() {
    refetches_after(false, |p| fs::remove_file(p).unwrap());
}

#[test]
fn a_damaged_signature_is_refetched_at_once() {
    refetches_after(false, |p| {
        let mut b = fs::read(p).unwrap();
        b[0] = b'<';
        fs::write(p, &b).unwrap();
    });
}

#[test]
fn the_hash_is_checked_once_per_session() {
    // A flipped byte past the signature keeps size and type: within the
    // session it is not re-hashed on every hit, only after a reopen.
    let bytes = png(2000);
    let rig = Rig::new([ok(bytes.clone())]);
    let f = rig.fetcher();
    let img = f.fetch(URL).unwrap();
    let mut b = fs::read(&img.path).unwrap();
    b[1000] ^= 0xFF;
    fs::write(&img.path, &b).unwrap();
    f.fetch(URL).unwrap();
    assert_eq!(rig.mock.calls(), 1, "re-hashed on a hit");
    drop(f);
    rig.mock.push([ok(bytes.clone())]);
    let f = rig.fetcher();
    let again = f.fetch(URL).unwrap();
    assert_eq!(fs::read(&again.path).unwrap(), bytes);
    assert_eq!(rig.mock.calls(), 2);
    // Now hashed in this session: the next hit does not read it all again.
    f.fetch(URL).unwrap();
    assert_eq!(rig.mock.calls(), 2);
}

#[test]
fn a_damaged_index_starts_over() {
    let rig = Rig::new([ok(png(100)), ok(png(100))]);
    rig.fetcher().fetch(URL).unwrap();
    fs::write(rig.cache_dir().join("index"), b"\x00garbage\n").unwrap();
    rig.fetcher().fetch(URL).unwrap();
    assert_eq!(rig.mock.calls(), 2);
}

#[test]
fn a_bad_index_line_drops_only_that_entry() {
    let other = "https://img.example.test/covers/2.png";
    let rig = Rig::new([ok(png(100)), ok(png(120)), ok(png(120))]);
    let f = rig.fetcher();
    f.fetch(URL).unwrap();
    f.fetch(other).unwrap();
    drop(f);
    let path = rig.cache_dir().join("index");
    let text = fs::read_to_string(&path).unwrap();
    let bad = cache::key(other);
    let text: String = text
        .lines()
        .map(|l| {
            if l.starts_with(&format!("put\t{bad}")) {
                format!("put\t{bad}\tnot-a-number\n")
            } else {
                format!("{l}\n")
            }
        })
        .collect();
    fs::write(&path, text).unwrap();
    let f = rig.fetcher();
    f.fetch(URL).unwrap();
    f.fetch(other).unwrap();
    assert_eq!(rig.mock.calls(), 3);
}

// --- Revalidation --------------------------------------------------------

#[test]
fn entries_are_revalidated_after_a_week_and_not_before() {
    let rig = Rig::new([Canned::ok(png(100))
        .etag("\"v1\"")
        .last_modified("Tue, 01 Dec 2026 00:00:00 GMT")
        .into()]);
    let f = rig.fetcher();
    f.fetch(URL).unwrap();
    rig.clock.advance(6 * DAY);
    f.fetch(URL).unwrap();
    assert_eq!(rig.mock.calls(), 1, "revalidated within the week");

    rig.clock.advance(2 * DAY);
    rig.mock.push([Canned::status(304).into()]);
    f.fetch(URL).unwrap();
    assert_eq!(
        rig.mock.seen()[1],
        Seen {
            url: URL.into(),
            if_none_match: Some("\"v1\"".into()),
            if_modified_since: Some("Tue, 01 Dec 2026 00:00:00 GMT".into()),
        }
    );

    // The 304 starts a new week.
    rig.clock.advance(6 * DAY);
    f.fetch(URL).unwrap();
    assert_eq!(rig.mock.calls(), 2);
}

#[test]
fn a_cached_copy_is_found_without_a_request_and_marked_stale_after_a_week() {
    let bytes = png(100);
    let rig = Rig::new([ok(bytes.clone())]);
    let f = rig.fetcher();
    assert_eq!(f.cached(URL).unwrap(), None, "nothing cached yet");
    assert_eq!(rig.mock.calls(), 0, "looking does not download");

    let fetched = f.fetch(URL).unwrap();
    let fresh = f.cached(URL).unwrap().unwrap();
    assert_eq!(fresh.image, fetched);
    assert!(!fresh.stale);
    assert_eq!(fs::read(&fresh.image.path).unwrap(), bytes);
    assert_eq!(fresh.image.sha256.len(), 64);

    rig.clock.advance(8 * DAY);
    let before = f.entry(URL).unwrap().accessed;
    let stale = f.cached(URL).unwrap().unwrap();
    assert!(stale.stale, "a week old: shown, then revalidated");
    assert_eq!(
        f.entry(URL).unwrap().accessed,
        before + 8 * DAY.as_secs(),
        "looking it up counts as a use for pruning"
    );
    assert_eq!(rig.mock.calls(), 1, "still no request");

    // A host off the allowlist is refused here too.
    assert!(matches!(
        f.cached("https://elsewhere.example.test/a.png"),
        Err(Error::HostNotAllowed { .. })
    ));
}

#[test]
fn a_changed_image_has_a_new_hash() {
    let rig = Rig::new([ok(png(100))]);
    let f = rig.fetcher();
    let old = f.fetch(URL).unwrap().sha256;
    rig.clock.advance(8 * DAY);
    rig.mock.push([ok(png(200))]);
    let new = f.fetch(URL).unwrap().sha256;
    assert_ne!(old, new);
}

#[test]
fn looking_up_a_copy_does_not_wait_for_its_download() {
    let rig = Rig::new([Canned::ok(png(1000))
        .delayed(Duration::from_millis(500))
        .into()]);
    let f = rig.fetcher();
    thread::scope(|s| {
        let download = s.spawn(|| f.fetch(URL));
        // Let the download take the URL's claim.
        while f.inflight.lock().unwrap().is_empty() {
            thread::yield_now();
        }
        let started = Instant::now();
        assert_eq!(f.cached(URL).unwrap(), None);
        assert!(started.elapsed() < Duration::from_millis(400));
        download.join().unwrap().unwrap();
    });
    assert!(f.cached(URL).unwrap().is_some());
}

#[test]
fn validators_survive_a_restart() {
    let rig = Rig::new([Canned::ok(png(100)).etag("W/\"abc\"").into()]);
    rig.fetcher().fetch(URL).unwrap();
    rig.clock.advance(8 * DAY);
    rig.mock.push([Canned::status(304).into()]);
    rig.fetcher().fetch(URL).unwrap();
    assert_eq!(
        rig.mock.seen()[1].if_none_match.as_deref(),
        Some("W/\"abc\"")
    );
}

#[test]
fn a_changed_image_replaces_the_old_one() {
    let new = image(MediaType::Jpeg, 400);
    let rig = Rig::new([Canned::ok(png(100)).etag("\"v1\"").into()]);
    let f = rig.fetcher();
    f.fetch(URL).unwrap();
    rig.clock.advance(8 * DAY);
    rig.mock
        .push([Canned::ok(new.clone()).etag("\"v2\"").into()]);
    let img = f.fetch(URL).unwrap();
    assert_eq!(img.media_type, MediaType::Jpeg);
    assert_eq!(fs::read(&img.path).unwrap(), new);
    assert_eq!(f.entry(URL).unwrap().etag.as_deref(), Some("\"v2\""));
}

#[test]
fn an_unusable_answer_keeps_the_copy_until_next_week() {
    let rig = Rig::new([ok(png(100))]);
    let f = rig.fetcher();
    f.fetch(URL).unwrap();
    rig.clock.advance(8 * DAY);
    rig.mock.push([Canned::status(500).into()]);
    f.fetch(URL).unwrap();
    f.fetch(URL).unwrap();
    assert_eq!(rig.mock.calls(), 2);
}

#[test]
fn unsafe_validators_are_not_stored() {
    let rig = Rig::new([Canned::ok(png(100))
        .etag("\"a\tb\"")
        .last_modified(&"x".repeat(1000))
        .into()]);
    let f = rig.fetcher();
    f.fetch(URL).unwrap();
    let e = f.entry(URL).unwrap();
    assert_eq!((e.etag, e.last_modified), (None, None));
}

#[test]
fn a_304_without_a_conditional_request_is_an_error() {
    let rig = Rig::new([Canned::status(304).into()]);
    let e = rig.fetcher().fetch(URL).unwrap_err();
    assert!(matches!(e, Error::Status(304)), "{e:?}");
}

// --- Offline -------------------------------------------------------------

#[test]
fn offline_with_nothing_cached_is_a_typed_error() {
    let rig = Rig::new([Step::Fail(|| Error::Offline)]);
    let e = rig.fetcher().fetch(URL).unwrap_err();
    assert!(matches!(e, Error::Offline), "{e:?}");
}

#[test]
fn offline_serves_a_stale_copy_and_retries_later() {
    let bytes = png(100);
    let rig = Rig::new([ok(bytes.clone())]);
    let f = rig.fetcher();
    f.fetch(URL).unwrap();
    rig.clock.advance(30 * DAY);
    rig.mock.push([
        Step::Fail(|| Error::Offline),
        Step::Fail(|| Error::Timeout),
        Canned::status(304).into(),
    ]);
    for _ in 0..3 {
        let img = f.fetch(URL).unwrap();
        assert_eq!(fs::read(&img.path).unwrap(), bytes);
    }
    assert_eq!(rig.mock.calls(), 4);
}

// --- Pruning -------------------------------------------------------------

fn url(n: u32) -> String {
    format!("https://img.example.test/covers/{n}.png")
}

#[test]
fn prune_removes_the_least_recently_used_first() {
    let rig = Rig::new((0..3).map(|_| ok(png(1000))));
    let f = rig.fetcher();
    for n in 0..3 {
        f.fetch(&url(n)).unwrap();
        rig.clock.advance(Duration::from_secs(60));
    }
    // Using 0 again makes 1 the oldest.
    f.fetch(&url(0)).unwrap();
    assert_eq!(f.prune(2000).unwrap(), 1000);
    assert_eq!(f.cached_bytes(), 2000);
    assert!(f.entry(&url(1)).is_none());
    assert!(f.entry(&url(0)).is_some());
    assert!(f.entry(&url(2)).is_some());
    assert!(!rig.cache_dir().join(cache::key(&url(1))).exists());
}

#[test]
fn prune_to_zero_empties_the_cache() {
    let rig = Rig::new((0..2).map(|_| ok(png(500))));
    let f = rig.fetcher();
    f.fetch(&url(0)).unwrap();
    f.fetch(&url(1)).unwrap();
    assert_eq!(f.prune(0).unwrap(), 1000);
    assert!(rig.files().is_empty(), "left behind: {:?}", rig.files());
}

#[test]
fn the_budget_is_kept_after_each_download() {
    assert_eq!(Limits::default().cache_budget, 512 * 1024 * 1024);
    let rig = Rig::new((0..4).map(|_| ok(png(1000))));
    let f = rig.fetcher_with(Limits {
        cache_budget: 2500,
        ..Limits::new([HOST])
    });
    for n in 0..4 {
        f.fetch(&url(n)).unwrap();
        rig.clock.advance(Duration::from_secs(60));
    }
    assert_eq!(f.cached_bytes(), 2000);
    assert!(f.entry(&url(0)).is_none());
    assert!(f.entry(&url(1)).is_none());
    assert!(f.entry(&url(3)).is_some());
}

#[test]
fn the_budget_never_drops_the_image_just_fetched() {
    let rig = Rig::new([ok(png(1000))]);
    let f = rig.fetcher_with(Limits {
        cache_budget: 10,
        ..Limits::new([HOST])
    });
    let img = f.fetch(URL).unwrap();
    assert!(img.path.exists());
}

#[test]
fn access_times_persist_for_pruning_after_a_restart() {
    let rig = Rig::new((0..2).map(|_| ok(png(1000))));
    let f = rig.fetcher();
    f.fetch(&url(0)).unwrap();
    rig.clock.advance(Duration::from_secs(60));
    f.fetch(&url(1)).unwrap();
    rig.clock.advance(Duration::from_secs(60));
    f.fetch(&url(0)).unwrap();
    drop(f);
    let f = rig.fetcher();
    f.prune(1000).unwrap();
    assert!(f.entry(&url(0)).is_some(), "the recent access was lost");
    assert!(f.entry(&url(1)).is_none());
}

#[test]
fn remove_deletes_one_entry() {
    let rig = Rig::new([ok(png(100)), ok(png(100))]);
    let f = rig.fetcher();
    let img = f.fetch(URL).unwrap();
    assert!(f.remove(URL).unwrap());
    assert!(!img.path.exists());
    assert!(!f.remove(URL).unwrap());
    f.fetch(URL).unwrap();
    assert_eq!(rig.mock.calls(), 2);
}

// --- Concurrency ---------------------------------------------------------

#[test]
fn two_fetches_of_one_url_download_once() {
    let rig = Rig::new([Canned::ok(png(1000))
        .delayed(Duration::from_millis(300))
        .into()]);
    let f = rig.fetcher();
    let start = Barrier::new(2);
    let (a, b) = thread::scope(|s| {
        let a = s.spawn(|| {
            start.wait();
            f.fetch(URL)
        });
        let b = s.spawn(|| {
            start.wait();
            f.fetch(URL)
        });
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_eq!(a.unwrap(), b.unwrap());
    assert_eq!(rig.mock.calls(), 1);
    assert!(f.inflight.lock().unwrap().is_empty());
}

#[test]
fn fetches_of_different_urls_run_side_by_side() {
    // Each download waits for the other: if fetches of different URLs were
    // serialised, the first would wait alone and fail.
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let rig = Rig::new((0..2).map(|_| {
        Canned {
            meet: Some((count.clone(), 2)),
            ..Canned::ok(png(100))
        }
        .into()
    }));
    let f = rig.fetcher();
    thread::scope(|s| {
        let a = s.spawn(|| f.fetch(&url(0)));
        let b = s.spawn(|| f.fetch(&url(1)));
        a.join().unwrap().unwrap();
        b.join().unwrap().unwrap();
    });
}

// --- Total timeout -------------------------------------------------------

fn dripping() -> Step {
    // One byte every 100 ms: never a read timeout, 3 s in all.
    Canned {
        body: Body::Drip {
            prefix: png(16),
            every: Duration::from_millis(100),
            count: 30,
        },
        ..Canned::ok(Vec::new()).length(None)
    }
    .into()
}

fn short_total() -> Limits {
    Limits {
        total_timeout: Duration::from_millis(300),
        ..Limits::new([HOST])
    }
}

#[test]
fn the_default_total_timeout_is_a_minute() {
    assert_eq!(Limits::default().total_timeout, Duration::from_mins(1));
}

#[test]
fn a_dripping_body_hits_the_total_timeout() {
    let rig = Rig::new([dripping()]);
    // Timed from the fetch alone: opening the cache syncs its log to
    // disk, which can take a second on a busy machine.
    let f = rig.fetcher_with(short_total());
    let started = Instant::now();
    let e = f.fetch(URL).unwrap_err();
    let took = started.elapsed();
    assert!(matches!(e, Error::Timeout), "{e:?}");
    // The whole timeout ran, and not the 3 s the body would take.
    assert!(took >= short_total().total_timeout, "{took:?}");
    assert!(took < Duration::from_secs(2), "{took:?}");
    assert!(rig.files().is_empty(), "left behind: {:?}", rig.files());
}

#[test]
fn a_dripping_revalidation_serves_the_stale_copy() {
    let bytes = png(100);
    let rig = Rig::new([ok(bytes.clone())]);
    let f = rig.fetcher_with(short_total());
    f.fetch(URL).unwrap();
    rig.clock.advance(8 * DAY);
    rig.mock.push([dripping()]);
    let started = Instant::now();
    let img = f.fetch(URL).unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(fs::read(&img.path).unwrap(), bytes);
}

// --- Index robustness ----------------------------------------------------

#[test]
fn a_non_utf8_index_reads_as_empty() {
    let rig = Rig::new([ok(png(100)), ok(png(100))]);
    rig.fetcher().fetch(URL).unwrap();
    fs::write(rig.cache_dir().join("index"), b"\xff\xfe\x00junk\n").unwrap();
    let f = rig.fetcher();
    f.fetch(URL).unwrap();
    assert_eq!(rig.mock.calls(), 2);
}

#[test]
fn a_second_fetcher_on_the_folder_is_refused() {
    let rig = Rig::new([]);
    let first = rig.fetcher();
    let e = Fetcher::with_parts(
        &rig.cache_dir(),
        Limits::new([HOST]),
        Box::new(rig.mock.clone()),
        Box::new(rig.clock.clone()),
    )
    .err()
    .unwrap();
    assert!(matches!(e, Error::CacheInUse), "{e:?}");
    drop(first);
    let _again = rig.fetcher();
}

#[cfg(unix)]
#[test]
fn a_commit_appends_to_the_index_instead_of_rewriting_it() {
    let rig = Rig::new((0..3).map(|_| ok(png(100))));
    let f = rig.fetcher();
    let index = rig.cache_dir().join("index");
    let inode = fs::metadata(&index).unwrap().ino();
    for n in 0..3 {
        f.fetch(&url(n)).unwrap();
    }
    assert_eq!(fs::metadata(&index).unwrap().ino(), inode, "rewritten");
    drop(f);
    let f = rig.fetcher();
    for n in 0..3 {
        f.fetch(&url(n)).unwrap();
    }
    assert_eq!(rig.mock.calls(), 3);
}

#[test]
fn the_log_is_compacted_and_keeps_its_state() {
    let rig = Rig::new([ok(png(100))]);
    let f = rig.fetcher();
    f.fetch(URL).unwrap();
    // Every hit at a new second appends a line.
    for _ in 0..(cache::COMPACT_SLACK * 3) {
        rig.clock.advance(Duration::from_secs(1));
        f.fetch(URL).unwrap();
    }
    let lines = fs::read_to_string(rig.cache_dir().join("index"))
        .unwrap()
        .lines()
        .count();
    assert!(lines <= cache::COMPACT_SLACK + 4, "{lines} lines");
    let accessed = f.entry(URL).unwrap().accessed;
    drop(f);
    let f = rig.fetcher();
    assert_eq!(f.entry(URL).unwrap().accessed, accessed);
    f.fetch(URL).unwrap();
    assert_eq!(rig.mock.calls(), 1);
}

#[test]
fn a_torn_last_line_is_dropped() {
    let rig = Rig::new([ok(png(100)), ok(png(100))]);
    let f = rig.fetcher();
    f.fetch(URL).unwrap();
    drop(f);
    let path = rig.cache_dir().join("index");
    let text = fs::read_to_string(&path).unwrap();
    // A crash mid-append: the entry's line lost its newline.
    fs::write(&path, text.trim_end_matches('\n')).unwrap();
    rig.fetcher().fetch(URL).unwrap();
    assert_eq!(rig.mock.calls(), 2);
}

#[test]
fn stored_validators_are_checked_when_read_back() {
    let rig = Rig::new([Canned::ok(png(100)).etag("\"v1\"").into()]);
    rig.fetcher().fetch(URL).unwrap();
    let path = rig.cache_dir().join("index");
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("\"v1\"", "\"v\x7f\"");
    fs::write(&path, text).unwrap();
    let f = rig.fetcher();
    assert_eq!(f.entry(URL).unwrap().etag, None);
}

// --- Disk errors ---------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_disk_error_during_revalidation_serves_the_copy() {
    let bytes = png(100);
    let rig = Rig::new([ok(bytes.clone())]);
    let f = rig.fetcher();
    f.fetch(URL).unwrap();
    rig.clock.advance(8 * DAY);
    rig.mock.push([ok(png(200))]);
    // No temporary file can be created: the download fails on our side.
    let dir = rig.cache_dir();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    let got = f.fetch(URL);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let img = got.unwrap();
    assert_eq!(fs::read(&img.path).unwrap(), bytes);
    assert_eq!(rig.mock.calls(), 2);
    // Not counted as an answer from the server: the next fetch tries again.
    rig.mock.push([Canned::status(304).into()]);
    f.fetch(URL).unwrap();
    assert_eq!(rig.mock.calls(), 3);
}

// --- Short bodies --------------------------------------------------------

#[test]
fn a_body_shorter_than_the_sniff_window_is_refused() {
    let rig = Rig::new([ok(vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00])]);
    let e = rig.fetcher().fetch(URL).unwrap_err();
    assert!(matches!(e, Error::UnsupportedType), "{e:?}");
}

// --- Normalised keys -----------------------------------------------------

#[test]
fn spelling_variants_share_one_entry() {
    let rig = Rig::new([ok(png(100))]);
    let f = rig.fetcher();
    let a = f.fetch(URL).unwrap();
    let b = f
        .fetch("HTTPS://IMG.Example.Test:443/covers/1.png#cover")
        .unwrap();
    assert_eq!(a, b);
    assert_eq!(rig.mock.calls(), 1);
    assert!(f.remove("https://img.EXAMPLE.test/covers/1.png").unwrap());
    assert!(!a.path.exists());
}

// --- End to end on the real transport ------------------------------------

/// A fetcher on the real ureq transport, over plain HTTP to the local
/// server.
fn real(rig: &Rig, limits: Limits) -> Fetcher {
    let transport = Ureq::plain(&limits);
    Fetcher::with_parts(
        &rig.cache_dir(),
        limits,
        Box::new(transport),
        Box::new(rig.clock.clone()),
    )
    .unwrap()
    .plain_http()
}

fn png_reply(bytes: &[u8]) -> crate::test_support::Script {
    let bytes = bytes.to_vec();
    Box::new(move |s| {
        use std::io::Write as _;
        let _ = write!(
            s,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",
            bytes.len()
        );
        let _ = s.write_all(&bytes);
    })
}

fn stalled_reply() -> crate::test_support::Script {
    Box::new(|s| {
        use std::io::Write as _;
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n\x89PNG\r\n\x1a\n");
        let _ = s.flush();
        thread::sleep(Duration::from_secs(3));
    })
}

#[test]
fn ureq_a_chunked_body_over_the_cap_is_cut_off() {
    let server = Server::start(vec![Box::new(|s| {
        use std::io::Write as _;
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
        let mut chunk = png(64 * 1024);
        for _ in 0..4 {
            if write!(s, "{:x}\r\n", chunk.len())
                .and_then(|()| s.write_all(&chunk))
                .and_then(|()| s.write_all(b"\r\n"))
                .is_err()
            {
                return;
            }
            chunk.fill(0);
        }
        let _ = s.write_all(b"0\r\n\r\n");
    })]);
    let rig = Rig::new([]);
    let f = real(
        &rig,
        Limits {
            max_body: 100 * 1024,
            ..Limits::new(["127.0.0.1"])
        },
    );
    let e = f.fetch(&server.url("/a.png")).unwrap_err();
    assert!(
        matches!(e, Error::TooLarge { limit } if limit == 100 * 1024),
        "{e:?}"
    );
    assert!(rig.files().is_empty(), "left behind: {:?}", rig.files());
}

#[test]
fn ureq_a_stalled_body_times_out_then_the_stale_copy_is_served() {
    let bytes = png(500);
    let server = Server::start(vec![png_reply(&bytes), stalled_reply(), stalled_reply()]);
    let rig = Rig::new([]);
    // The read timeout alone would wait 20 s; the total one ends it.
    let f = real(
        &rig,
        Limits {
            total_timeout: Duration::from_millis(500),
            ..Limits::new(["127.0.0.1"])
        },
    );
    let url = server.url("/a.png");
    f.fetch(&url).unwrap();

    let started = Instant::now();
    let e = f.fetch(&server.url("/b.png")).unwrap_err();
    assert!(matches!(e, Error::Timeout), "{e:?}");
    assert!(started.elapsed() < Duration::from_secs(2));

    rig.clock.advance(8 * DAY);
    let started = Instant::now();
    let img = f.fetch(&url).unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(fs::read(&img.path).unwrap(), bytes);
    let heads = server.heads();
    assert_eq!(heads.len(), 3);
    assert!(heads[2].contains("if-none-match: \"v1\""), "{}", heads[2]);
}

#[test]
fn an_unbounded_total_timeout_does_not_panic() {
    let rig = Rig::new([ok(png(100))]);
    let f = rig.fetcher_with(Limits {
        total_timeout: Duration::MAX,
        ..Limits::new([HOST])
    });
    f.fetch(URL).unwrap();
}

#[test]
fn a_peek_reads_the_index_only() {
    let bytes = png(100);
    let rig = Rig::new([ok(bytes)]);
    let f = rig.fetcher();
    assert_eq!(f.peek(URL).unwrap(), None, "nothing cached yet");
    let fetched = f.fetch(URL).unwrap();
    let peek = f.peek(URL).unwrap().unwrap();
    assert_eq!(peek.sha256, fetched.sha256);
    assert!(!peek.stale);

    // A week later it is due a check, and the look counts as a use.
    rig.clock.advance(8 * DAY);
    let before = f.entry(URL).unwrap().accessed;
    assert!(f.peek(URL).unwrap().unwrap().stale);
    assert_eq!(f.entry(URL).unwrap().accessed, before + 8 * DAY.as_secs());

    // The file is not read: a copy damaged after a restart still peeks
    // as stored, while a look that reads it finds the damage.
    drop(f);
    let mut damaged = fs::read(&fetched.path).unwrap();
    let last = damaged.len() - 1;
    damaged[last] ^= 0xff;
    fs::write(&fetched.path, damaged).unwrap();
    let f = rig.fetcher();
    assert_eq!(f.peek(URL).unwrap().unwrap().sha256, fetched.sha256);
    assert_eq!(f.cached(URL).unwrap(), None, "the full check removes it");
    assert_eq!(f.peek(URL).unwrap(), None);
    assert_eq!(rig.mock.calls(), 1, "never a request");

    // A host off the allowlist is refused here too.
    assert!(matches!(
        f.peek("https://elsewhere.example.test/a.png"),
        Err(Error::HostNotAllowed(_))
    ));
}

// --- Benchmark -----------------------------------------------------------

/// How long looking up a library's worth of covers takes on a cold start
/// with a warm cache: the first look in a session checks each file's
/// content hash. Ignored by default:
/// `cargo nextest run -p fetch --run-ignored only bench --no-capture`.
#[test]
#[ignore = "a benchmark: run it on its own, with --run-ignored"]
fn bench_cold_start_lookups() {
    const COVERS: usize = 300;
    const COVERS_U32: u32 = 300;
    // About what a tracker's largest cover weighs.
    const SIZE: usize = 200 * 1024;
    let url = |i: usize| format!("https://{HOST}/covers/{i}.jpg");
    let rig = Rig::new((0..COVERS).map(|i| {
        let mut bytes = image(MediaType::Jpeg, SIZE);
        bytes[100..108].copy_from_slice(&(i as u64).to_le_bytes());
        ok(bytes)
    }));
    {
        let f = rig.fetcher();
        for i in 0..COVERS {
            f.fetch(&url(i)).unwrap();
        }
    }
    let f = rig.fetcher();
    let started = Instant::now();
    for i in 0..COVERS {
        assert!(f.cached(&url(i)).unwrap().is_some());
    }
    let first = started.elapsed();
    let started = Instant::now();
    for i in 0..COVERS {
        assert!(f.cached(&url(i)).unwrap().is_some());
    }
    let again = started.elapsed();
    drop(f);
    let f = rig.fetcher();
    let started = Instant::now();
    for i in 0..COVERS {
        assert!(f.peek(&url(i)).unwrap().is_some());
    }
    let peeked = started.elapsed();
    let build = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    println!(
        "{COVERS} cached covers of {} KiB, {build} build:",
        SIZE / 1024
    );
    println!(
        "  first look this session: {first:.1?} ({:.2?} each)",
        first / COVERS_U32
    );
    println!(
        "  looked up again: {again:.1?} ({:.2?} each)",
        again / COVERS_U32
    );
    println!(
        "  peeked, first look: {peeked:.1?} ({:.2?} each)",
        peeked / COVERS_U32
    );
}
