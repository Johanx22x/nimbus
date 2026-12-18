// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{fs, os::unix::fs::PermissionsExt, sync::Barrier, thread, time::Duration};

use super::*;
use crate::test_support::{Body, Canned, FakeClock, Mock, Seen, Step, image};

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
        self.dir.path().join("teno").join("images")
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
        self.names().into_iter().filter(|n| n != "index").collect()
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
    assert_eq!(rig.names(), [cache::key(URL), "index".into()]);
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
        [cache::key(URL), "index".into(), "notes.txt".into()]
    );
}

// --- Corruption ----------------------------------------------------------

fn refetches_after(damage: impl FnOnce(&Path)) {
    let bytes = png(2000);
    let rig = Rig::new([ok(bytes.clone()), ok(bytes.clone())]);
    let f = rig.fetcher();
    let img = f.fetch(URL).unwrap();
    damage(&img.path);
    let again = f.fetch(URL).unwrap();
    assert_eq!(fs::read(&again.path).unwrap(), bytes);
    assert_eq!(rig.mock.calls(), 2);
}

#[test]
fn a_truncated_file_is_refetched() {
    refetches_after(|p| {
        let b = fs::read(p).unwrap();
        fs::write(p, &b[..b.len() / 2]).unwrap();
    });
}

#[test]
fn a_flipped_byte_is_refetched() {
    refetches_after(|p| {
        let mut b = fs::read(p).unwrap();
        b[1000] ^= 0xFF;
        fs::write(p, &b).unwrap();
    });
}

#[test]
fn a_missing_file_is_refetched() {
    refetches_after(|p| fs::remove_file(p).unwrap());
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
            if l.starts_with(&bad) {
                format!("{bad}\tnot-a-number\n")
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
    let rig = Rig::new((0..2).map(|_| {
        Canned::ok(png(100))
            .delayed(Duration::from_millis(400))
            .into()
    }));
    let f = rig.fetcher();
    let started = std::time::Instant::now();
    thread::scope(|s| {
        let a = s.spawn(|| f.fetch(&url(0)));
        let b = s.spawn(|| f.fetch(&url(1)));
        a.join().unwrap().unwrap();
        b.join().unwrap().unwrap();
    });
    assert!(
        started.elapsed() < Duration::from_millis(750),
        "{:?}",
        started.elapsed()
    );
}
