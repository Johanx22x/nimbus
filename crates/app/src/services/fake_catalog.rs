// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A tracker with a scripted catalogue, for tests: the list calls go to
//! the tracker crate's fake, and the catalogue reads answer from works
//! and episodes put in, recording what each call asked for. Discover
//! lists answer with the works put in, in that order, whatever the list.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use tracker::{
    AccessToken, AdultContent, AiringEpisode, AiringQuery, AiringScope, BrowseQuery, CoverImages,
    EntryUpdate, Error, Genre, ImageUrl, ListEntry, LoginFlow, Media, MediaCard, MediaDetails,
    MediaKind, ReleaseStatus, RemoteId, ResultPage, SearchQuery, Tag, Title, Tracker, UserId,
    Viewer,
    fake::{FakeTracker, WorkPage},
    sync::WorkKey as RemoteKey,
};

use super::catalog::lock;

/// The image host the fake's covers are on.
pub(crate) const IMAGE_HOST: &str = "img.example.test";

/// One catalogue call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Call {
    /// `details`, `search`, `browse`, `genres` or `airing`.
    pub what: &'static str,
    /// Whether a token went with it.
    pub token: bool,
    /// The adult policy it carried.
    pub adult: AdultContent,
}

#[derive(Default)]
struct State {
    works: Vec<MediaDetails>,
    airing: Vec<AiringEpisode>,
    failures: VecDeque<Error>,
    calls: Vec<Call>,
    /// Searches whose text contains this wait this long first.
    slow: Option<(String, Duration)>,
    /// Every Discover query, in order.
    browses: Vec<BrowseQuery>,
    /// What `genres` answers.
    genres: Vec<Genre>,
    /// Discover lists ignore the adult policy, as a broken adapter would.
    leaky: bool,
    /// Genre reads still to fail.
    genre_failures: usize,
    /// What `tags` answers.
    tags: Vec<Tag>,
    /// The tags of each work, by id, for the tag filter.
    work_tags: Vec<(RemoteId, Vec<String>)>,
    /// Each studio's pages of work ids, as the tracker sends them.
    studio_pages: Vec<(tracker::StudioId, Vec<Vec<RemoteId>>)>,
    /// Every page of a studio's works asked for, in order.
    studio_reads: Vec<(tracker::StudioId, u32)>,
    /// Pages of a studio's works that fail once, and how.
    studio_failures: Vec<(u32, Error)>,
}

/// The fake. Share it behind an [`Arc`].
pub(crate) struct CatalogFake {
    inner: FakeTracker,
    state: Mutex<State>,
}

fn allowed(media: &Media, adult: AdultContent) -> bool {
    adult == AdultContent::Include || media.is_adult == Some(false)
}

impl CatalogFake {
    pub(crate) fn new() -> Self {
        Self {
            inner: FakeTracker::new(Viewer {
                id: UserId(7),
                name: "example-reader".into(),
                display_adult: None,
                title_language: None,
                avatar: None,
            }),
            state: Mutex::new(State::default()),
        }
    }

    /// Adds a work and returns its key.
    pub(crate) fn put_work(&self, kind: MediaKind, id: u64, title: &str, adult: bool) -> RemoteKey {
        let media = Media {
            id: RemoteId(id),
            kind,
            title: Title {
                romaji: Some(title.to_owned()),
                ..Title::default()
            },
            synonyms: Vec::new(),
            episodes: (kind == MediaKind::Anime).then_some(12),
            chapters: (kind == MediaKind::Manga).then_some(40),
            volumes: None,
            start_year: Some(2031),
            is_adult: Some(adult),
        };
        let cover = CoverImages {
            large: ImageUrl::parse(
                &format!("https://{IMAGE_HOST}/cover/{id}.png"),
                &[IMAGE_HOST],
            ),
            ..CoverImages::default()
        };
        lock(&self.state).works.push(MediaDetails {
            card: MediaCard {
                media,
                format: None,
                status: Some(ReleaseStatus::Releasing),
                season: None,
                season_year: None,
                genres: vec!["Drama".into(), "Slice of Life".into()],
                average_score: Some(80),
                cover,
                next_airing: None,
            },
            synopsis: Some(format!("The story of {title}.")),
            banner: None,
            started: None,
            ended: None,
            list_entry: None,
            favourite: None,
            updated_at: Some(1),
        });
        RemoteKey {
            kind,
            id: RemoteId(id),
        }
    }

    /// Sets what the work page's reads answer for the work `id`.
    pub(crate) fn put_page(&self, id: u64, page: WorkPage) {
        self.inner.put_work_page(RemoteId(id), page);
    }

    /// Puts in `works` as one season chain in order.
    pub(crate) fn put_seasons(&self, works: &[tracker::ChainWork]) {
        self.inner.put_seasons(works);
    }

    /// Adds an episode of the work `id`, airing at `at` (Unix seconds).
    pub(crate) fn put_airing(&self, id: u64, episode: u32, at: u64) {
        let mut s = lock(&self.state);
        let card = s
            .works
            .iter()
            .find(|w| w.card.media.id == RemoteId(id))
            .map(|w| w.card.clone());
        s.airing.push(AiringEpisode {
            media_id: RemoteId(id),
            episode,
            airing_at: at,
            card,
            banner: None,
        });
    }

    /// Changes the card of the work `id`.
    pub(crate) fn edit_card(&self, id: u64, edit: impl FnOnce(&mut MediaCard)) {
        let mut s = lock(&self.state);
        if let Some(w) = s.works.iter_mut().find(|w| w.card.media.id == RemoteId(id)) {
            edit(&mut w.card);
        }
    }

    /// The page of the work `id`, as put in.
    ///
    /// # Panics
    ///
    /// When there is no such work.
    pub(crate) fn details(&self, id: u64) -> MediaDetails {
        lock(&self.state)
            .works
            .iter()
            .find(|w| w.card.media.id == RemoteId(id))
            .cloned()
            .expect("a work put in")
    }

    /// Changes the whole page of the work `id`.
    pub(crate) fn edit_work(&self, id: u64, edit: impl FnOnce(&mut MediaDetails)) {
        let mut s = lock(&self.state);
        if let Some(w) = s.works.iter_mut().find(|w| w.card.media.id == RemoteId(id)) {
            edit(w);
        }
    }

    /// The genres `genres` answers with: names, and whether each is
    /// adult-only.
    pub(crate) fn set_genres(&self, genres: &[(&str, bool)]) {
        lock(&self.state).genres = genres
            .iter()
            .map(|(name, adult_only)| Genre {
                name: (*name).to_owned(),
                label: (*name).to_owned(),
                adult_only: *adult_only,
            })
            .collect();
    }

    /// The tags `tags` answers with: names, and whether each is adult.
    pub(crate) fn set_tags(&self, tags: &[(&str, bool)]) {
        lock(&self.state).tags = tags
            .iter()
            .map(|(name, adult)| Tag {
                name: (*name).to_owned(),
                label: (*name).to_owned(),
                category: None,
                adult: *adult,
            })
            .collect();
    }

    /// Gives the tag `name` the label `label` to show.
    pub(crate) fn label_tag(&self, name: &str, label: &str) {
        for t in lock(&self.state).tags.iter_mut().filter(|t| t.name == name) {
            label.clone_into(&mut t.label);
        }
    }

    /// Gives the work `id` these tags, for the tag filter.
    pub(crate) fn tag_work(&self, id: u64, tags: &[&str]) {
        lock(&self.state)
            .work_tags
            .push((RemoteId(id), tags.iter().map(|t| (*t).to_owned()).collect()));
    }

    /// The next `n` genre reads fail as if offline.
    pub(crate) fn fail_genres(&self, n: usize) {
        lock(&self.state).genre_failures = n;
    }

    /// Discover lists leave adult works in whatever the policy says.
    pub(crate) fn leak_adult(&self) {
        lock(&self.state).leaky = true;
    }

    /// Makes `studio`'s works these pages of ids, repeats and all.
    pub(crate) fn put_studio(&self, studio: tracker::StudioId, pages: Vec<Vec<u64>>) {
        let pages = pages
            .into_iter()
            .map(|p| p.into_iter().map(RemoteId).collect())
            .collect();
        lock(&self.state).studio_pages.push((studio, pages));
    }

    /// Page `page` of a studio's works fails once, unreachable.
    pub(crate) fn fail_studio_page(&self, page: u32) {
        self.fail_studio_page_with(page, Error::Transport("unreachable".into()));
    }

    /// Page `page` of a studio's works fails once with `e`.
    pub(crate) fn fail_studio_page_with(&self, page: u32, e: Error) {
        lock(&self.state).studio_failures.push((page, e));
    }

    /// Every page of a studio's works asked for: the studio and the page.
    pub(crate) fn studio_reads(&self) -> Vec<(tracker::StudioId, u32)> {
        lock(&self.state).studio_reads.clone()
    }

    /// Every Discover query so far.
    pub(crate) fn browses(&self) -> Vec<BrowseQuery> {
        lock(&self.state).browses.clone()
    }

    /// The next catalogue call fails with `e`.
    pub(crate) fn fail_next(&self, e: Error) {
        lock(&self.state).failures.push_back(e);
    }

    /// Searches for text containing `text` wait `delay` first.
    pub(crate) fn slow_search(&self, text: &str, delay: Duration) {
        lock(&self.state).slow = Some((text.to_owned(), delay));
    }

    /// Every catalogue call so far.
    pub(crate) fn calls(&self) -> Vec<Call> {
        lock(&self.state).calls.clone()
    }

    /// Catalogue calls of one kind so far.
    pub(crate) fn count(&self, what: &str) -> usize {
        lock(&self.state)
            .calls
            .iter()
            .filter(|c| c.what == what)
            .count()
    }

    fn call(
        &self,
        what: &'static str,
        token: Option<&AccessToken>,
        adult: AdultContent,
    ) -> Result<std::sync::MutexGuard<'_, State>, Error> {
        let mut s = lock(&self.state);
        s.calls.push(Call {
            what,
            token: token.is_some(),
            adult,
        });
        match s.failures.pop_front() {
            Some(e) => Err(e),
            None => Ok(s),
        }
    }
}

impl Tracker for CatalogFake {
    fn id(&self) -> &'static str {
        self.inner.id()
    }

    fn display_name(&self) -> &'static str {
        self.inner.display_name()
    }

    fn authorize_url(&self, flow: LoginFlow, state: &str) -> Option<String> {
        self.inner.authorize_url(flow, state)
    }

    fn viewer(&self, token: &AccessToken) -> Result<Viewer, Error> {
        self.inner.viewer(token)
    }

    fn list(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
    ) -> Result<Vec<ListEntry>, Error> {
        self.inner.list(token, user, kind)
    }

    fn media(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
    ) -> Result<Media, Error> {
        self.inner.media(token, kind, id)
    }

    fn search(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        title: &str,
    ) -> Result<Vec<Media>, Error> {
        self.inner.search(token, kind, title)
    }

    fn update_entry(&self, token: &AccessToken, update: &EntryUpdate) -> Result<ListEntry, Error> {
        self.inner.update_entry(token, update)
    }

    fn entry(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
        media: RemoteId,
    ) -> Result<Option<ListEntry>, Error> {
        self.inner.entry(token, user, kind, media)
    }

    fn media_details(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
        adult: AdultContent,
    ) -> Result<MediaDetails, Error> {
        let s = self.call("details", token, adult)?;
        let found = s
            .works
            .iter()
            .find(|w| w.card.media.kind == kind && w.card.media.id == id)
            .ok_or(Error::NotFound)?;
        if !allowed(&found.card.media, adult) {
            return Err(Error::AdultHidden);
        }
        Ok(found.clone())
    }

    fn media_versions(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        ids: &[RemoteId],
    ) -> Result<Vec<(RemoteId, u64)>, Error> {
        let s = self.call("versions", token, AdultContent::Exclude)?;
        Ok(s.works
            .iter()
            .filter(|w| w.card.media.kind == kind && ids.contains(&w.card.media.id))
            .filter_map(|w| Some((w.card.media.id, w.updated_at?)))
            .collect())
    }

    fn media_facts(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
        adult: AdultContent,
    ) -> Result<tracker::WorkFacts, Error> {
        drop(self.call("facts", token, adult)?);
        self.inner.media_facts(token, kind, id, adult)
    }

    fn characters(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
        page: tracker::PageRequest,
    ) -> Result<tracker::Credits<tracker::CharacterCredit>, Error> {
        drop(self.call("characters", token, AdultContent::Exclude)?);
        self.inner.characters(token, kind, id, page)
    }

    fn staff(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
        page: tracker::PageRequest,
    ) -> Result<tracker::Credits<tracker::StaffCredit>, Error> {
        drop(self.call("staff", token, AdultContent::Exclude)?);
        self.inner.staff(token, kind, id, page)
    }

    fn episodes(
        &self,
        token: Option<&AccessToken>,
        id: RemoteId,
    ) -> Result<Vec<tracker::EpisodeInfo>, Error> {
        drop(self.call("episodes", token, AdultContent::Exclude)?);
        self.inner.episodes(token, id)
    }

    fn season_chain(
        &self,
        token: Option<&AccessToken>,
        id: RemoteId,
        adult: AdultContent,
    ) -> Result<tracker::SeasonChain, Error> {
        drop(self.call("season_chain", token, adult)?);
        self.inner.season_chain(token, id, adult)
    }

    fn search_page(
        &self,
        token: Option<&AccessToken>,
        query: &SearchQuery,
    ) -> Result<ResultPage<MediaCard>, Error> {
        let s = self.call("search", token, query.adult)?;
        let wait = s
            .slow
            .as_ref()
            .filter(|(t, _)| query.text.contains(t.as_str()))
            .map(|(_, d)| *d);
        let needle = query.text.to_lowercase();
        let items: Vec<MediaCard> = s
            .works
            .iter()
            .map(|w| &w.card)
            .filter(|c| c.media.kind == query.kind && allowed(&c.media, query.adult))
            .filter(|c| {
                c.media
                    .title
                    .preferred()
                    .is_some_and(|t| t.to_lowercase().contains(&needle))
            })
            .take(usize::from(query.page.per_page))
            .cloned()
            .collect();
        drop(s);
        if let Some(d) = wait {
            std::thread::sleep(d);
        }
        Ok(ResultPage {
            items,
            page: query.page.page,
            has_next: false,
            skipped: 0,
        })
    }

    fn browse(
        &self,
        token: Option<&AccessToken>,
        query: &BrowseQuery,
    ) -> Result<ResultPage<MediaCard>, Error> {
        let mut s = self.call("browse", token, query.adult)?;
        s.browses.push(query.clone());
        let leaky = s.leaky;
        let all: Vec<&MediaCard> = s
            .works
            .iter()
            .map(|w| &w.card)
            .filter(|c| {
                query.kind.is_none_or(|k| c.media.kind == k)
                    && (leaky || allowed(&c.media, query.adult))
            })
            .filter(|c| matches(c, &query.filters, &s.work_tags))
            .collect();
        let per = usize::from(query.page.per_page);
        let skip = per * (query.page.page as usize - 1);
        let items: Vec<MediaCard> = all
            .iter()
            .skip(skip)
            .take(per)
            .map(|c| (*c).clone())
            .collect();
        Ok(ResultPage {
            has_next: all.len() > skip + per,
            items,
            page: query.page.page,
            skipped: 0,
        })
    }

    fn studio_media(
        &self,
        token: Option<&AccessToken>,
        studio: tracker::StudioId,
        page: tracker::PageRequest,
    ) -> Result<ResultPage<RemoteId>, Error> {
        let mut s = self.call("studio", token, AdultContent::Exclude)?;
        s.studio_reads.push((studio, page.page));
        if let Some(ix) = s.studio_failures.iter().position(|(p, _)| *p == page.page) {
            return Err(s.studio_failures.remove(ix).1);
        }
        let pages = s
            .studio_pages
            .iter()
            .find(|(id, _)| *id == studio)
            .map(|(_, p)| p.clone())
            .ok_or(Error::NotFound)?;
        let at = page.page as usize - 1;
        Ok(ResultPage {
            items: pages.get(at).cloned().unwrap_or_default(),
            page: page.page,
            has_next: at + 1 < pages.len(),
            skipped: 0,
        })
    }

    fn genres(&self) -> Result<Vec<Genre>, Error> {
        let mut s = self.call("genres", None, AdultContent::Exclude)?;
        if s.genre_failures > 0 {
            s.genre_failures -= 1;
            return Err(Error::Transport("offline".into()));
        }
        Ok(s.genres.clone())
    }

    fn tags(&self) -> Result<Vec<Tag>, Error> {
        let s = self.call("tags", None, AdultContent::Exclude)?;
        Ok(s.tags.clone())
    }

    fn airing(
        &self,
        token: Option<&AccessToken>,
        query: &AiringQuery,
    ) -> Result<ResultPage<AiringEpisode>, Error> {
        let s = self.call("airing", token, query.adult)?;
        let mut all: Vec<AiringEpisode> = s
            .airing
            .iter()
            .filter(|e| e.airing_at >= query.range.start && e.airing_at < query.range.end)
            .filter(|e| match &query.scope {
                AiringScope::All => true,
                AiringScope::Media(ids) => ids.contains(&e.media_id),
            })
            .filter(|e| {
                e.card
                    .as_ref()
                    .is_some_and(|c| allowed(&c.media, query.adult))
            })
            .cloned()
            .collect();
        all.sort_by_key(|e| e.airing_at);
        let per = usize::from(query.page.per_page);
        let skip = per * (query.page.page as usize - 1);
        let items: Vec<_> = all.iter().skip(skip).take(per).cloned().collect();
        Ok(ResultPage {
            has_next: all.len() > skip + per,
            items,
            page: query.page.page,
            skipped: 0,
        })
    }
}

/// Whether `card` passes `f`: every genre and tag asked for, the status
/// and the format, and the search text in its title. The order is the
/// order the works were put in, whatever the sort.
fn matches(
    card: &MediaCard,
    f: &tracker::DiscoverFilters,
    tags: &[(RemoteId, Vec<String>)],
) -> bool {
    let has_tags = tags
        .iter()
        .find(|(id, _)| *id == card.media.id)
        .map_or(&[][..], |(_, t)| t.as_slice());
    f.genres.iter().all(|g| card.genres.contains(g))
        && !f.genres_excluded.iter().any(|g| card.genres.contains(g))
        && f.tags.iter().all(|t| has_tags.contains(t))
        && !f.tags_excluded.iter().any(|t| has_tags.contains(t))
        && f.status.is_none_or(|s| card.status == Some(s))
        && (f.statuses.is_empty() || card.status.is_some_and(|s| f.statuses.contains(&s)))
        && f.format.is_none_or(|x| card.format == Some(x))
        && (f.formats.is_empty() || card.format.is_some_and(|x| f.formats.contains(&x)))
        && f.ids
            .as_ref()
            .is_none_or(|ids| ids.contains(&card.media.id))
        && f.search.as_ref().is_none_or(|q| {
            card.media
                .title
                .preferred()
                .is_some_and(|t| t.to_lowercase().contains(&q.to_lowercase()))
        })
}

/// Shared, as the services take it.
pub(crate) fn shared() -> Arc<CatalogFake> {
    Arc::new(CatalogFake::new())
}
