// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The palette's tracker search over the catalogue: both kinds at once,
//! each on its own thread, with a deadline. An answer that comes after
//! the deadline is dropped, so a slow tracker never shows results for a
//! query the user has moved on from, and the palette's background thread
//! is free again after [`SEARCH_TIMEOUT`] whatever the network does.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use tracker::MediaKind;

use super::{
    catalog::{Catalog, ReadTag},
    search::{RemoteHit, SearchSource},
};

/// How long a search waits for the tracker.
pub const SEARCH_TIMEOUT: Duration = Duration::from_secs(8);

/// Searches still waiting on the tracker at most, across queries. Past
/// this, a new query answers nothing at once rather than piling up
/// threads behind a stalled connection.
pub const MAX_IN_FLIGHT: usize = 4;

/// The real [`SearchSource`].
pub struct TrackerSearch {
    catalog: Arc<Catalog>,
    timeout: Duration,
    in_flight: Arc<AtomicUsize>,
}

impl TrackerSearch {
    /// A search over `catalog` with the [`SEARCH_TIMEOUT`].
    #[must_use]
    pub fn new(catalog: Arc<Catalog>) -> Self {
        Self::with_timeout(catalog, SEARCH_TIMEOUT)
    }

    /// A search that waits at most `timeout`.
    #[must_use]
    pub fn with_timeout(catalog: Arc<Catalog>, timeout: Duration) -> Self {
        Self {
            catalog,
            timeout,
            in_flight: Arc::default(),
        }
    }
}

/// Decrements the count when the thread ends, however it ends.
struct InFlight(Arc<AtomicUsize>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl SearchSource for TrackerSearch {
    fn run(&self, job: super::catalog::Job) {
        self.catalog.run(job);
    }

    fn search(&self, query: &str) -> Vec<RemoteHit> {
        self.search_tagged(query).0
    }

    fn tag(&self) -> Option<ReadTag> {
        Some(self.catalog.tag())
    }

    /// Both kinds, tagged with the session they were read under. If the
    /// session changed between the two reads, only the kind read under
    /// the session as it is now is kept.
    fn search_tagged(&self, query: &str) -> (Vec<RemoteHit>, Option<ReadTag>) {
        let text = query.trim();
        if text.is_empty() {
            return (Vec::new(), self.tag());
        }
        let kinds = [MediaKind::Anime, MediaKind::Manga];
        if self.in_flight.load(Ordering::Relaxed) + kinds.len() > MAX_IN_FLIGHT {
            tracing::info!("tracker search skipped: earlier searches are still waiting");
            return (Vec::new(), self.tag());
        }
        let (tx, rx) = mpsc::channel();
        for (slot, kind) in kinds.into_iter().enumerate() {
            let catalog = Arc::clone(&self.catalog);
            let tx = tx.clone();
            let text = text.to_owned();
            self.in_flight.fetch_add(1, Ordering::Relaxed);
            let guard = InFlight(Arc::clone(&self.in_flight));
            let started = std::thread::Builder::new()
                .name("search".into())
                .spawn(move || {
                    let _guard = guard;
                    let _ = tx.send((slot, catalog.search_tagged(kind, &text)));
                });
            if let Err(e) = started {
                tracing::warn!("cannot start a tracker search: {e}");
            }
        }
        drop(tx);
        let deadline = Instant::now() + self.timeout;
        let mut by_kind: [Vec<RemoteHit>; 2] = [Vec::new(), Vec::new()];
        let mut tags: [Option<ReadTag>; 2] = [None, None];
        for _ in 0..kinds.len() {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok((slot, (Ok(page), tag))) => {
                    tags[slot] = Some(tag);
                    let language = self.catalog.title_language();
                    by_kind[slot] = page
                        .items
                        .iter()
                        .map(|c| RemoteHit::from_card_in(c, language))
                        .collect();
                }
                Ok((_, (Err(e), _))) => tracing::info!("tracker search failed: {e}"),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    tracing::info!("tracker search timed out");
                    break;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        let now = self.catalog.tag();
        for (hits, tag) in by_kind.iter_mut().zip(tags) {
            if tag.is_some_and(|t| t != now) {
                hits.clear();
            }
        }
        // Anime and manga take turns, each in the tracker's order.
        let [anime, manga] = by_kind;
        let mut out = Vec::with_capacity(anime.len() + manga.len());
        let (mut a, mut m) = (anime.into_iter(), manga.into_iter());
        loop {
            match (a.next(), m.next()) {
                (None, None) => break,
                (x, y) => out.extend(x.into_iter().chain(y)),
            }
        }
        (out, Some(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::{
        catalog::tests::catalog,
        fake_catalog::{self},
    };

    #[test]
    fn both_kinds_are_searched_and_take_turns() {
        let fake = fake_catalog::shared();
        fake.put_work(MediaKind::Anime, 1, "Ember Days", false);
        fake.put_work(MediaKind::Anime, 2, "Ember Nights", false);
        fake.put_work(MediaKind::Manga, 3, "Ember Library", false);
        fake.put_work(MediaKind::Manga, 4, "Ember Adult", true);
        let s = TrackerSearch::new(catalog(&fake, None));
        let titles: Vec<_> = s.search("ember").into_iter().map(|h| h.title).collect();
        assert_eq!(titles, ["Ember Days", "Ember Library", "Ember Nights"]);
        assert_eq!(fake.count("search"), 2);
        assert_eq!(s.search("   "), []);
        assert_eq!(fake.count("search"), 2, "blank text asks nothing");
    }

    #[test]
    fn hits_carry_the_cover_the_cards_show() {
        let fake = fake_catalog::shared();
        fake.put_work(MediaKind::Anime, 1, "Ember Days", false);
        fake.put_work(MediaKind::Manga, 2, "Ember Library", false);
        fake.edit_card(2, |c| c.cover = tracker::CoverImages::default());
        let s = TrackerSearch::new(catalog(&fake, None));
        let hits = s.search("ember");
        let host = fake_catalog::IMAGE_HOST;
        let cover = tracker::ImageUrl::parse(&format!("https://{host}/cover/1.png"), &[host]);
        assert_eq!(hits[0].cover, cover);
        assert!(hits[0].cover.is_some());
        assert_eq!(hits[1].cover, None, "a work with no cover has none");
    }

    #[test]
    fn hits_are_titled_in_the_accounts_language() {
        let fake = fake_catalog::shared();
        fake.put_work(MediaKind::Anime, 1, "Ember Days", false);
        fake.edit_card(1, |c| c.media.title.native = Some("燃える日々".into()));
        let mut session = crate::services::catalog::tests::session(None);
        let titles = |s: &TrackerSearch| -> Vec<String> {
            s.search("ember").into_iter().map(|h| h.title).collect()
        };
        assert_eq!(
            titles(&TrackerSearch::new(catalog(&fake, None))),
            ["Ember Days"]
        );
        session.viewer.title_language = Some(tracker::TitleLanguage::Native);
        let s = TrackerSearch::new(catalog(&fake, Some(session)));
        assert_eq!(titles(&s), ["燃える日々"]);
    }

    #[test]
    fn a_slow_tracker_times_out_and_its_late_answer_is_dropped() {
        let fake = fake_catalog::shared();
        fake.put_work(MediaKind::Anime, 1, "Slow Boat", false);
        fake.put_work(MediaKind::Anime, 2, "Quick Fox", false);
        fake.slow_search("slow", Duration::from_millis(600));
        let s = TrackerSearch::with_timeout(catalog(&fake, None), Duration::from_millis(100));
        let started = Instant::now();
        assert_eq!(s.search("slow"), [], "nothing within the timeout");
        assert!(started.elapsed() < Duration::from_millis(500));
        // The next query gets its own answer, not the late one.
        let titles: Vec<_> = s.search("quick").into_iter().map(|h| h.title).collect();
        assert_eq!(titles, ["Quick Fox"]);
        std::thread::sleep(Duration::from_millis(700));
        let again: Vec<_> = s.search("quick").into_iter().map(|h| h.title).collect();
        assert_eq!(again, ["Quick Fox"]);
    }

    #[test]
    fn hits_read_for_a_session_that_ended_meanwhile_are_dropped() {
        let fake = fake_catalog::shared();
        fake.put_work(MediaKind::Anime, 1, "Slow Boat", false);
        fake.slow_search("slow", Duration::from_millis(300));
        let shared = crate::services::session::SharedSession::default();
        shared.set(Some(crate::services::catalog::tests::session(Some(true))));
        let c = Arc::new(Catalog::new(
            fake,
            shared.clone(),
            crate::services::catalog::inline_runner(),
            Arc::new(|| {}),
        ));
        let s = TrackerSearch::with_timeout(c, Duration::from_secs(5));
        let signed_in = s.tag();
        assert_eq!(signed_in.map(|t| t.viewer.is_some()), Some(true));
        let ends = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            shared.set(None);
        });
        let (hits, tag) = s.search_tagged("slow");
        ends.join().unwrap();
        assert_eq!(hits, [], "read for the account that signed out");
        assert_eq!(tag, Some(ReadTag::anonymous()));
        // Read under the session as it is now, they are kept.
        let (hits, tag) = s.search_tagged("slow");
        assert_eq!(hits.len(), 1);
        assert_eq!(tag, s.tag());
    }

    #[test]
    fn searches_run_on_the_catalogue_runner() {
        let fake = fake_catalog::shared();
        let jobs: Arc<std::sync::Mutex<Vec<crate::services::catalog::Job>>> = Arc::default();
        let q = jobs.clone();
        let c = Arc::new(Catalog::new(
            fake,
            crate::services::session::SharedSession::default(),
            Arc::new(move |job| q.lock().unwrap().push(job)),
            Arc::new(|| {}),
        ));
        let s = TrackerSearch::new(c);
        s.run(Box::new(|| {}));
        assert_eq!(jobs.lock().unwrap().len(), 1);
    }

    #[test]
    fn stalled_searches_do_not_pile_up() {
        let fake = fake_catalog::shared();
        fake.put_work(MediaKind::Anime, 1, "Slow Boat", false);
        fake.slow_search("slow", Duration::from_millis(500));
        let s = TrackerSearch::with_timeout(catalog(&fake, None), Duration::from_millis(20));
        s.search("slow one");
        s.search("slow two");
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(fake.count("search"), 4);
        s.search("slow three");
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(fake.count("search"), 4, "skipped while four wait");
    }
}
