// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An in-memory [`Tracker`] for other crates' tests, behind the
//! `test-support` feature. It never touches the network, so tests that
//! sync or edit lists can never reach a real account.
//!
//! It keeps one signed-in user's lists ([`FakeTracker::switch_account`]
//! signs another in), applies writes the way a tracker would, and
//! records every write in [`FakeTracker::writes`]. Failures are scripted:
//! [`FakeTracker::fail_next`] fails the next call, and
//! [`FakeTracker::set_offline`] fails every call with a transport error.
//!
//! The work page's reads answer from what [`FakeTracker::put_work_page`]
//! put in, paginated as a tracker would. Season chains are walked over
//! the works [`FakeTracker::put_chain_node`] and
//! [`FakeTracker::put_seasons`] put in, one call per work read.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Mutex, MutexGuard, PoisonError},
    time::SystemTime,
};

use serde_json::json;

use crate::{
    AccessToken, AdultContent, Capabilities, ChainNode, ChainWork, CharacterCredit, Credits,
    EntryDetails, EntryId, EntryUpdate, EntryWrite, EpisodeInfo, Error, Favourite, ListEntry,
    ListOp, ListOptions, ListStatus, LoginFlow, Media, MediaKind, PageRequest, PlannedMutation,
    Progress, RemoteId, ResultPage, ScoreFormat, SeasonChain, StaffCredit, Title, Tracker, UserId,
    Viewer, WorkFacts, same_list_name, valid_list_name,
};

/// The host the fake's image addresses are on.
pub const IMAGE_HOST: &str = "img.example.test";

/// A write the fake accepted, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeWrite {
    /// [`Tracker::update_entry`].
    UpdateEntry(EntryUpdate),
    /// [`Tracker::create_custom_list`].
    CreateList {
        /// Anime or manga.
        kind: MediaKind,
        /// The name.
        name: String,
    },
    /// [`Tracker::set_entry_lists`].
    SetEntryLists {
        /// Anime or manga.
        kind: MediaKind,
        /// The work.
        media: RemoteId,
        /// The lists it is in now.
        lists: Vec<String>,
    },
    /// [`Tracker::save_entry`].
    SaveEntry(EntryWrite),
    /// [`Tracker::remove_entry`].
    RemoveEntry {
        /// Anime or manga.
        kind: MediaKind,
        /// The work.
        media: RemoteId,
    },
    /// One flip of a favourite, as the real toggle does.
    ToggleFavourite {
        /// Anime or manga.
        kind: MediaKind,
        /// The work.
        media: RemoteId,
    },
}

/// One account's lists and list names.
type Account = (
    BTreeMap<MediaKind, Vec<ListEntry>>,
    BTreeMap<MediaKind, Vec<String>>,
);

#[derive(Default)]
struct State {
    lists: BTreeMap<MediaKind, Vec<ListEntry>>,
    custom: BTreeMap<MediaKind, Vec<String>>,
    /// The lists of the accounts not signed in.
    others: BTreeMap<u64, Account>,
    failures: VecDeque<Error>,
    refused: BTreeMap<RemoteId, Error>,
    /// The next write is made, but its answer fails with this.
    lost_answer: Option<Error>,
    offline: bool,
    list_failure: Option<Error>,
    writes: Vec<FakeWrite>,
    calls: usize,
    next_entry: u64,
    pages: BTreeMap<RemoteId, WorkPage>,
    chains: BTreeMap<RemoteId, ChainNode>,
    score_format: Option<ScoreFormat>,
    favourites: BTreeMap<(MediaKind, RemoteId), bool>,
    /// The next favourite toggles are undone at once, as by a toggle
    /// made elsewhere at the same moment.
    raced_toggles: u32,
    /// Reads of one entry fail with this.
    failed_reads: BTreeMap<RemoteId, Error>,
    /// The next saves answer but keep nothing.
    ignored_saves: u32,
}

/// What the work page's reads answer for one work.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkPage {
    /// What [`Tracker::media_facts`] answers; while adult works are
    /// excluded, it leaves out the related and recommended works not
    /// marked as safe, as the real tracker does.
    pub facts: WorkFacts,
    /// Every character, in order; [`Tracker::characters`] pages them.
    pub characters: Vec<CharacterCredit>,
    /// Every member of the staff, in order.
    pub staff: Vec<StaffCredit>,
    /// What [`Tracker::episodes`] answers.
    pub episodes: Vec<EpisodeInfo>,
    /// The facts of an adult work are refused while adult works are
    /// excluded.
    pub adult: bool,
}

/// The page `at` of `all`.
fn page_of<T: Clone>(all: &[T], at: PageRequest) -> Result<Credits<T>, Error> {
    if at.page == 0 || at.per_page == 0 {
        return Err(Error::Invalid("bad page"));
    }
    let per = usize::from(at.per_page);
    let start = usize::try_from(at.page - 1)
        .unwrap_or(usize::MAX)
        .saturating_mul(per);
    let items: Vec<T> = all.iter().skip(start).take(per).cloned().collect();
    Ok(Credits {
        page: ResultPage {
            has_next: start.saturating_add(per) < all.len(),
            items,
            page: at.page,
            skipped: 0,
        },
        total: u32::try_from(all.len()).ok(),
    })
}

/// The fake. Cheap to share behind an `Arc`.
pub struct FakeTracker {
    viewer: Mutex<Viewer>,
    state: Mutex<State>,
    /// Run as the next update starts, outside the state's lock.
    before_update: Mutex<Option<BeforeUpdate>>,
}

/// What [`FakeTracker::before_next_update`] runs.
type BeforeUpdate = Box<dyn FnOnce() + Send>;

impl FakeTracker {
    /// A tracker whose only account is `viewer`, with empty lists. Every
    /// token is taken as that account's.
    #[must_use]
    pub fn new(viewer: Viewer) -> Self {
        Self {
            viewer: Mutex::new(viewer),
            state: Mutex::new(State {
                next_entry: 1,
                ..State::default()
            }),
            before_update: Mutex::new(None),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn current(&self) -> Viewer {
        self.viewer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Every token is taken as `viewer`'s from now on, as when another
    /// account signs in. Each account keeps its own lists: the one signed
    /// in before gets them back when it signs in again, and a new one
    /// starts empty. The write log is shared.
    pub fn switch_account(&self, viewer: Viewer) {
        let mut current = self.viewer.lock().unwrap_or_else(PoisonError::into_inner);
        let mut s = self.lock();
        let mine = (std::mem::take(&mut s.lists), std::mem::take(&mut s.custom));
        s.others.insert(current.id.0, mine);
        let (lists, custom) = s.others.remove(&viewer.id.0).unwrap_or_default();
        s.lists = lists;
        s.custom = custom;
        *current = viewer;
    }

    /// Counts a call and returns the scripted failure, if any.
    fn call(&self) -> Result<MutexGuard<'_, State>, Error> {
        let mut s = self.lock();
        s.calls += 1;
        if s.offline {
            return Err(Error::Transport("offline".into()));
        }
        match s.failures.pop_front() {
            Some(e) => Err(e),
            None => Ok(s),
        }
    }

    /// Puts `entry` in the user's list, replacing one for the same work.
    pub fn put_entry(&self, entry: ListEntry) {
        let mut s = self.lock();
        let list = s.lists.entry(entry.media.kind).or_default();
        list.retain(|e| e.media.id != entry.media.id);
        list.push(entry);
    }

    /// Sets the user's custom list names of one kind.
    pub fn set_custom_lists(&self, kind: MediaKind, names: &[&str]) {
        self.lock()
            .custom
            .insert(kind, names.iter().map(|n| (*n).to_owned()).collect());
    }

    /// Removes the user's entry for `media`, as removing it on the site
    /// does.
    pub fn remove_entry(&self, kind: MediaKind, media: RemoteId) {
        if let Some(list) = self.lock().lists.get_mut(&kind) {
            list.retain(|e| e.media.id != media);
        }
    }

    /// Sets the account's score format.
    pub fn set_score_format(&self, format: Option<ScoreFormat>) {
        self.lock().score_format = format;
    }

    /// Sets whether a work is a favourite, as if changed on the site.
    pub fn put_favourite(&self, kind: MediaKind, media: RemoteId, on: bool) {
        self.lock().favourites.insert((kind, media), on);
    }

    /// The next `n` favourite toggles are undone by another at the same
    /// moment: the state read after is the one before.
    pub fn race_toggles(&self, n: u32) {
        self.lock().raced_toggles = n;
    }

    /// Every read of the entry for `media` fails with `error`, until
    /// cleared with [`clear_refusals`](Self::clear_refusals).
    pub fn fail_reads(&self, media: RemoteId, error: Error) {
        self.lock().failed_reads.insert(media, error);
    }

    /// The next `n` saves answer as if made, but keep nothing.
    pub fn ignore_saves(&self, n: u32) {
        self.lock().ignored_saves = n;
    }

    /// Whether a work is a favourite now.
    #[must_use]
    pub fn is_favourite(&self, kind: MediaKind, media: RemoteId) -> bool {
        self.lock()
            .favourites
            .get(&(kind, media))
            .copied()
            .unwrap_or(false)
    }

    /// The entry for `media` now, if it is listed.
    #[must_use]
    pub fn listed(&self, kind: MediaKind, media: RemoteId) -> Option<ListEntry> {
        let mut s = self.lock();
        find(&mut s, kind, media).cloned()
    }

    /// Makes the next call fail with `error`. Several queue up in order.
    pub fn fail_next(&self, error: Error) {
        self.lock().failures.push_back(error);
    }

    /// Every update of `media` fails with `error`, until cleared with
    /// [`clear_refusals`](Self::clear_refusals). Other calls go through.
    pub fn refuse_updates(&self, media: RemoteId, error: Error) {
        self.lock().refused.insert(media, error);
    }

    /// Makes the next update happen, but fail on the way back with
    /// `error`: the caller cannot tell it was written.
    pub fn lose_next_answer(&self, error: Error) {
        self.lock().lost_answer = Some(error);
    }

    /// Ends every [`refuse_updates`](Self::refuse_updates).
    pub fn clear_refusals(&self) {
        let mut s = self.lock();
        s.refused.clear();
        s.failed_reads.clear();
    }

    /// While set, every list read fails with `error`; other calls go
    /// through, as when a session opens but its lists cannot be read.
    pub fn fail_lists(&self, error: Option<Error>) {
        self.lock().list_failure = error;
    }

    /// Sets what the work page's reads answer for `media`.
    pub fn put_work_page(&self, media: RemoteId, page: WorkPage) {
        self.lock().pages.insert(media, page);
    }

    /// Sets what a read of `node.work` answers in a season chain: the
    /// work and its direct prequels and sequels, as given (links one way
    /// only are kept one way, as a tracker may have them).
    pub fn put_chain_node(&self, node: ChainNode) {
        self.lock().chains.insert(node.work.id, node);
    }

    /// Puts in `works` as one chain in order, each the sequel of the one
    /// before, replacing what [`put_chain_node`](Self::put_chain_node)
    /// held for them.
    pub fn put_seasons(&self, works: &[ChainWork]) {
        let mut s = self.lock();
        for (i, w) in works.iter().enumerate() {
            let prequels = i.checked_sub(1).map(|p| works[p].clone());
            let sequels = works.get(i + 1).cloned();
            s.chains.insert(
                w.id,
                ChainNode {
                    work: w.clone(),
                    prequels: prequels.into_iter().collect(),
                    sequels: sequels.into_iter().collect(),
                },
            );
        }
    }

    /// While on, every call fails with [`Error::Transport`].
    pub fn set_offline(&self, offline: bool) {
        self.lock().offline = offline;
    }

    /// Runs `f` as the next update starts, before it is made: something
    /// the user does while a write is on its way.
    pub fn before_next_update(&self, f: impl FnOnce() + Send + 'static) {
        *self
            .before_update
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(f));
    }

    /// Every write accepted so far.
    #[must_use]
    pub fn writes(&self) -> Vec<FakeWrite> {
        self.lock().writes.clone()
    }

    /// Calls made so far, failed ones included.
    #[must_use]
    pub fn calls(&self) -> usize {
        self.lock().calls
    }

    /// The user's list of one kind as the fake holds it.
    #[must_use]
    pub fn entries(&self, kind: MediaKind) -> Vec<ListEntry> {
        self.lock().lists.get(&kind).cloned().unwrap_or_default()
    }
}

/// A list entry with fictional media, for fixtures.
#[must_use]
pub fn entry(kind: MediaKind, id: u64, title: &str, status: ListStatus, count: u32) -> ListEntry {
    ListEntry {
        entry_id: Some(EntryId(id + 100_000)),
        media: Media {
            id: RemoteId(id),
            kind,
            title: Title {
                romaji: Some(title.to_owned()),
                ..Title::default()
            },
            synonyms: Vec::new(),
            episodes: (kind == MediaKind::Anime).then_some(12),
            chapters: None,
            volumes: None,
            start_year: Some(2020),
            is_adult: Some(false),
        },
        status,
        progress: Progress { count, volumes: 0 },
        score: None,
        format_score: None,
        updated_at: Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)),
        custom_lists: Vec::new(),
        hidden_from_status_lists: false,
        details: EntryDetails::default(),
        cover: None,
        cover_color: None,
        banner: None,
    }
}

fn find(s: &mut State, kind: MediaKind, media: RemoteId) -> Option<&mut ListEntry> {
    s.lists
        .get_mut(&kind)
        .and_then(|l| l.iter_mut().find(|e| e.media.id == media))
}

fn check_new_name(s: &State, kind: MediaKind, name: &str) -> Result<(), Error> {
    valid_list_name(name).ok_or(Error::Invalid("list name"))?;
    let names = s.custom.get(&kind).map_or(&[][..], Vec::as_slice);
    if names.iter().any(|n| same_list_name(n, name)) {
        return Err(Error::Conflict("a list with that name exists"));
    }
    Ok(())
}

fn check_lists(s: &State, kind: MediaKind, lists: &[String]) -> Result<(), Error> {
    let names = s.custom.get(&kind).map_or(&[][..], Vec::as_slice);
    for l in lists {
        valid_list_name(l).ok_or(Error::Invalid("list name"))?;
        if !names.iter().any(|n| n == l) {
            return Err(Error::NotFound);
        }
    }
    Ok(())
}

impl Tracker for FakeTracker {
    fn id(&self) -> &'static str {
        "fake"
    }

    fn display_name(&self) -> &'static str {
        "Fake tracker"
    }

    /// A URL on a reserved domain (RFC 6761), so opening it can never
    /// reach a real service. It names the flow and carries the state.
    fn authorize_url(&self, flow: LoginFlow, state: &str) -> Option<String> {
        let flow = match flow {
            LoginFlow::Redirect => "redirect",
            LoginFlow::Pin => "pin",
        };
        Some(format!(
            "https://tracker.invalid/authorize?flow={flow}&state={state}"
        ))
    }

    fn viewer(&self, _token: &AccessToken) -> Result<Viewer, Error> {
        drop(self.call()?);
        Ok(self.current())
    }

    fn list(
        &self,
        _token: &AccessToken,
        user: UserId,
        kind: MediaKind,
    ) -> Result<Vec<ListEntry>, Error> {
        let s = self.call()?;
        if let Some(e) = &s.list_failure {
            return Err(e.clone());
        }
        if user != self.current().id {
            return Err(Error::NotFound);
        }
        Ok(s.lists.get(&kind).cloned().unwrap_or_default())
    }

    fn media(
        &self,
        _token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
    ) -> Result<Media, Error> {
        let s = self.call()?;
        s.lists
            .get(&kind)
            .and_then(|l| l.iter().find(|e| e.media.id == id))
            .map(|e| e.media.clone())
            .ok_or(Error::NotFound)
    }

    fn search(
        &self,
        _token: Option<&AccessToken>,
        kind: MediaKind,
        title: &str,
    ) -> Result<Vec<Media>, Error> {
        let s = self.call()?;
        let want = title.to_lowercase();
        Ok(s.lists
            .get(&kind)
            .into_iter()
            .flatten()
            .filter(|e| {
                e.media
                    .title
                    .preferred()
                    .is_some_and(|t| t.to_lowercase().contains(&want))
            })
            .map(|e| e.media.clone())
            .collect())
    }

    fn update_entry(&self, _token: &AccessToken, update: &EntryUpdate) -> Result<ListEntry, Error> {
        let before = self
            .before_update
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(f) = before {
            f();
        }
        let mut s = self.call()?;
        if let Some(e) = s.refused.get(&update.media) {
            return Err(e.clone());
        }
        s.writes.push(FakeWrite::UpdateEntry(update.clone()));
        let now = SystemTime::now();
        if find(&mut s, update.kind, update.media).is_none() {
            let id = s.next_entry;
            s.next_entry += 1;
            let mut new = entry(
                update.kind,
                update.media.0,
                "Untitled",
                ListStatus::Planning,
                0,
            );
            new.entry_id = Some(EntryId(id));
            s.lists.entry(update.kind).or_default().push(new);
        }
        let e = find(&mut s, update.kind, update.media).ok_or(Error::NotFound)?;
        if let Some(status) = update.status {
            e.status = status;
        }
        if let Some(p) = update.progress {
            e.progress = p;
        }
        e.updated_at = Some(now);
        let e = e.clone();
        match s.lost_answer.take() {
            Some(error) => Err(error),
            None => Ok(e),
        }
    }

    fn media_facts(
        &self,
        _token: Option<&AccessToken>,
        _kind: MediaKind,
        id: RemoteId,
        adult: AdultContent,
    ) -> Result<WorkFacts, Error> {
        let s = self.call()?;
        let page = s.pages.get(&id).ok_or(Error::NotFound)?;
        if page.adult && adult == AdultContent::Exclude {
            return Err(Error::AdultHidden);
        }
        let mut facts = page.facts.clone();
        if adult == AdultContent::Exclude {
            facts
                .related
                .retain(|r| r.card.media.is_adult == Some(false));
            facts
                .recommendations
                .retain(|c| c.media.is_adult == Some(false));
        }
        Ok(facts)
    }

    fn characters(
        &self,
        _token: Option<&AccessToken>,
        _kind: MediaKind,
        id: RemoteId,
        page: PageRequest,
    ) -> Result<Credits<CharacterCredit>, Error> {
        let s = self.call()?;
        page_of(&s.pages.get(&id).ok_or(Error::NotFound)?.characters, page)
    }

    fn staff(
        &self,
        _token: Option<&AccessToken>,
        _kind: MediaKind,
        id: RemoteId,
        page: PageRequest,
    ) -> Result<Credits<StaffCredit>, Error> {
        let s = self.call()?;
        page_of(&s.pages.get(&id).ok_or(Error::NotFound)?.staff, page)
    }

    fn episodes(
        &self,
        _token: Option<&AccessToken>,
        id: RemoteId,
    ) -> Result<Vec<EpisodeInfo>, Error> {
        let s = self.call()?;
        Ok(s.pages.get(&id).ok_or(Error::NotFound)?.episodes.clone())
    }

    fn season_chain(
        &self,
        _token: Option<&AccessToken>,
        id: RemoteId,
        adult: AdultContent,
    ) -> Result<SeasonChain, Error> {
        crate::chain::build(id, adult, |id| {
            self.call()?.chains.get(&id).cloned().ok_or(Error::NotFound)
        })
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            custom_lists: true,
            remove_entries: true,
            edit_entries: true,
            favourites: true,
        }
    }

    fn image_hosts(&self) -> &'static [&'static str] {
        &[IMAGE_HOST]
    }

    fn entry(
        &self,
        _token: &AccessToken,
        _user: UserId,
        kind: MediaKind,
        media: RemoteId,
    ) -> Result<Option<ListEntry>, Error> {
        let mut s = self.call()?;
        if let Some(e) = s.failed_reads.get(&media) {
            return Err(e.clone());
        }
        Ok(find(&mut s, kind, media).cloned())
    }

    fn custom_lists(&self, _token: &AccessToken, kind: MediaKind) -> Result<Vec<String>, Error> {
        let s = self.call()?;
        Ok(s.custom.get(&kind).cloned().unwrap_or_default())
    }

    fn list_options(&self, _token: &AccessToken) -> Result<ListOptions, Error> {
        let s = self.call()?;
        Ok(ListOptions {
            score_format: s.score_format,
            custom_lists: [MediaKind::Anime, MediaKind::Manga]
                .into_iter()
                .map(|k| (k, s.custom.get(&k).cloned().unwrap_or_default()))
                .collect(),
        })
    }

    fn remove_entry(
        &self,
        _token: &AccessToken,
        _user: UserId,
        kind: MediaKind,
        media: RemoteId,
    ) -> Result<bool, Error> {
        let mut s = self.call()?;
        if let Some(e) = s.refused.get(&media) {
            return Err(e.clone());
        }
        let Some(e) = find(&mut s, kind, media) else {
            return Ok(false);
        };
        if e.details.has_advanced_scores() {
            return Err(Error::Unsupported("removing an entry with section scores"));
        }
        s.writes.push(FakeWrite::RemoveEntry { kind, media });
        if let Some(list) = s.lists.get_mut(&kind) {
            list.retain(|e| e.media.id != media);
        }
        Ok(true)
    }

    fn save_entry(&self, _token: &AccessToken, w: &EntryWrite) -> Result<ListEntry, Error> {
        let mut s = self.call()?;
        if let Some(e) = s.refused.get(&w.media) {
            return Err(e.clone());
        }
        if w.is_empty() {
            return Err(Error::Invalid("nothing to save"));
        }
        if let Some(lists) = &w.custom_lists {
            check_lists(&s, w.kind, lists)?;
        }
        s.writes.push(FakeWrite::SaveEntry(w.clone()));
        if find(&mut s, w.kind, w.media).is_none() {
            let id = s.next_entry;
            s.next_entry += 1;
            let mut new = entry(w.kind, w.media.0, "Untitled", ListStatus::Planning, 0);
            new.entry_id = Some(EntryId(id));
            s.lists.entry(w.kind).or_default().push(new);
        }
        if s.ignored_saves > 0 {
            s.ignored_saves -= 1;
            return find(&mut s, w.kind, w.media)
                .cloned()
                .ok_or(Error::NotFound);
        }
        let format = s.score_format;
        let e = find(&mut s, w.kind, w.media).ok_or(Error::NotFound)?;
        if let Some(v) = w.status {
            e.status = v;
        }
        if let Some(v) = w.progress {
            e.progress.count = v;
        }
        if let Some(v) = w.volumes {
            e.progress.volumes = v;
        }
        if let Some(v) = w.score {
            let points = v.map_or(0, domain::entry::FormatScore::to_points);
            e.score = crate::Score::new(points);
            e.format_score = v.and_then(|v| {
                format
                    .and_then(|f| v.in_format(f))
                    .map(domain::entry::FormatScore::tenths)
            });
        }
        if let Some(v) = w.started {
            e.details.started = v;
        }
        if let Some(v) = w.completed {
            e.details.completed = v;
        }
        if let Some(v) = w.repeat {
            e.details.repeat = v;
        }
        if let Some(v) = &w.notes {
            e.details.notes = (!v.is_empty()).then(|| v.clone());
        }
        if let Some(v) = w.private {
            e.details.private = v;
        }
        if let Some(v) = w.hidden {
            e.hidden_from_status_lists = v;
        }
        if let Some(v) = &w.custom_lists {
            e.custom_lists.clone_from(v);
        }
        e.updated_at = Some(SystemTime::now());
        let e = e.clone();
        match s.lost_answer.take() {
            Some(error) => Err(error),
            None => Ok(e),
        }
    }

    fn favourite(
        &self,
        _token: &AccessToken,
        kind: MediaKind,
        media: RemoteId,
    ) -> Result<Favourite, Error> {
        let s = self.call()?;
        Ok(Favourite {
            on: s.favourites.get(&(kind, media)).copied().unwrap_or(false),
            blocked: false,
        })
    }

    fn set_favourite(
        &self,
        _token: &AccessToken,
        kind: MediaKind,
        media: RemoteId,
        on: bool,
    ) -> Result<Favourite, Error> {
        let mut s = self.call()?;
        if let Some(e) = s.refused.get(&media) {
            return Err(e.clone());
        }
        let now = s.favourites.get(&(kind, media)).copied().unwrap_or(false);
        if now != on {
            s.writes.push(FakeWrite::ToggleFavourite { kind, media });
            if s.raced_toggles > 0 {
                s.raced_toggles -= 1;
            } else {
                s.favourites.insert((kind, media), on);
            }
        }
        let after = s.favourites.get(&(kind, media)).copied().unwrap_or(false);
        Ok(Favourite {
            on: after,
            blocked: false,
        })
    }

    fn create_custom_list(
        &self,
        _token: &AccessToken,
        kind: MediaKind,
        name: &str,
    ) -> Result<Vec<String>, Error> {
        let mut s = self.call()?;
        check_new_name(&s, kind, name)?;
        s.writes.push(FakeWrite::CreateList {
            kind,
            name: name.to_owned(),
        });
        let names = s.custom.entry(kind).or_default();
        names.push(name.to_owned());
        Ok(names.clone())
    }

    fn set_entry_lists(
        &self,
        _token: &AccessToken,
        _user: UserId,
        kind: MediaKind,
        media: RemoteId,
        lists: &[String],
    ) -> Result<ListEntry, Error> {
        let mut s = self.call()?;
        check_lists(&s, kind, lists)?;
        s.writes.push(FakeWrite::SetEntryLists {
            kind,
            media,
            lists: lists.to_vec(),
        });
        let e = find(&mut s, kind, media).ok_or(Error::NotFound)?;
        e.custom_lists = lists.to_vec();
        e.updated_at = Some(SystemTime::now());
        Ok(e.clone())
    }

    fn list_settings(&self, _token: &AccessToken) -> Result<serde_json::Value, Error> {
        let s = self.call()?;
        Ok(
            json!({ "custom_lists": s.custom.iter().map(|(k, v)| (format!("{k:?}"), v)).collect::<BTreeMap<_, _>>() }),
        )
    }

    fn dry_run(
        &self,
        _token: &AccessToken,
        _user: UserId,
        op: &ListOp,
    ) -> Result<Vec<PlannedMutation>, Error> {
        let s = self.call()?;
        let (operation, variables) = match op {
            ListOp::CreateList { kind, name } => {
                check_new_name(&s, *kind, name)?;
                let mut names = s.custom.get(kind).cloned().unwrap_or_default();
                names.push(name.clone());
                ("CreateList", json!({ "kind": kind, "lists": names }))
            }
            ListOp::SetEntryLists { kind, media, lists } => {
                check_lists(&s, *kind, lists)?;
                (
                    "SetEntryLists",
                    json!({ "kind": kind, "media": media.0, "lists": lists }),
                )
            }
            _ => return Err(Error::Unsupported("this operation in the fake")),
        };
        Ok(vec![PlannedMutation {
            operation: operation.to_owned(),
            document: format!("fake {operation}"),
            variables,
        }])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token() -> AccessToken {
        AccessToken::parse("fake-token-0123456789").unwrap()
    }

    #[test]
    fn work_pages_are_paged_and_follow_the_adult_policy() {
        use crate::{Person, StaffCredit};
        let fake = FakeTracker::new(Viewer {
            id: UserId(7),
            name: "example-reader".into(),
            display_adult: None,
            title_language: None,
            avatar: None,
        });
        let person = |i: u64| StaffCredit {
            person: Person {
                id: i,
                name: format!("Person {i}"),
                native: None,
                image: None,
            },
            role: None,
        };
        fake.put_work_page(
            RemoteId(3),
            WorkPage {
                staff: (1..=5).map(person).collect(),
                adult: true,
                ..WorkPage::default()
            },
        );
        let p = |page, per_page| PageRequest { page, per_page };
        let first = fake
            .staff(None, MediaKind::Anime, RemoteId(3), p(1, 2))
            .unwrap();
        assert_eq!(first.total, Some(5));
        assert!(first.page.has_next);
        assert_eq!(first.page.items[0].person.id, 1);
        let last = fake
            .staff(None, MediaKind::Anime, RemoteId(3), p(3, 2))
            .unwrap();
        assert_eq!(last.page.items.len(), 1);
        assert!(!last.page.has_next);
        assert_eq!(
            fake.media_facts(None, MediaKind::Anime, RemoteId(3), AdultContent::Exclude),
            Err(Error::AdultHidden)
        );
        assert!(
            fake.media_facts(None, MediaKind::Anime, RemoteId(3), AdultContent::Include)
                .is_ok()
        );
        assert_eq!(fake.episodes(None, RemoteId(4)), Err(Error::NotFound));
    }

    #[test]
    fn the_login_url_is_on_a_reserved_domain_and_carries_the_state() {
        let fake = FakeTracker::new(Viewer {
            id: UserId(7),
            name: "example-reader".into(),
            display_adult: None,
            title_language: None,
            avatar: None,
        });
        let url = fake.authorize_url(LoginFlow::Pin, "s123").unwrap();
        assert!(url.starts_with("https://tracker.invalid/"), "{url}");
        assert!(
            url.contains("flow=pin") && url.ends_with("state=s123"),
            "{url}"
        );
    }

    #[test]
    fn writes_apply_and_are_recorded_and_failures_are_scripted() {
        let viewer = Viewer {
            id: UserId(7),
            name: "example-reader".into(),
            display_adult: None,
            title_language: None,
            avatar: None,
        };
        let fake = FakeTracker::new(viewer);
        fake.put_entry(entry(
            MediaKind::Manga,
            1,
            "Lantern Atlas",
            ListStatus::Current,
            3,
        ));
        fake.set_custom_lists(MediaKind::Manga, &["Shelf A"]);

        let update = EntryUpdate {
            entry: None,
            kind: MediaKind::Manga,
            media: RemoteId(1),
            status: None,
            progress: Some(Progress {
                count: 5,
                volumes: 0,
            }),
        };
        let e = fake.update_entry(&token(), &update).unwrap();
        assert_eq!(e.progress.count, 5);
        assert_eq!(fake.writes(), [FakeWrite::UpdateEntry(update)]);

        let t = token();
        assert!(matches!(
            fake.create_custom_list(&t, MediaKind::Manga, "shelf a"),
            Err(Error::Conflict(_))
        ));
        fake.fail_next(Error::Unauthorized);
        assert_eq!(fake.viewer(&t), Err(Error::Unauthorized));
        assert!(fake.viewer(&t).is_ok());
        fake.set_offline(true);
        assert!(
            fake.list(&t, UserId(7), MediaKind::Manga)
                .unwrap_err()
                .is_transient()
        );
    }

    #[test]
    fn refused_media_fail_every_update_and_nothing_else() {
        let fake = FakeTracker::new(Viewer {
            id: UserId(7),
            name: "example-reader".into(),
            display_adult: None,
            title_language: None,
            avatar: None,
        });
        let update = |id| EntryUpdate {
            entry: None,
            kind: MediaKind::Manga,
            media: RemoteId(id),
            status: None,
            progress: Some(Progress {
                count: 1,
                volumes: 0,
            }),
        };
        fake.refuse_updates(RemoteId(1), Error::NotFound);
        for _ in 0..2 {
            assert_eq!(
                fake.update_entry(&token(), &update(1)),
                Err(Error::NotFound)
            );
        }
        assert!(fake.update_entry(&token(), &update(2)).is_ok());
        fake.clear_refusals();
        assert!(fake.update_entry(&token(), &update(1)).is_ok());
        assert_eq!(fake.writes().len(), 2);
    }

    #[test]
    fn season_chains_are_walked_one_call_per_work() {
        use crate::{MediaFormat, ReleaseStatus};
        let fake = FakeTracker::new(Viewer {
            id: UserId(7),
            name: "example-reader".into(),
            display_adult: None,
            title_language: None,
            avatar: None,
        });
        let tv = |id, episodes| ChainWork {
            id: RemoteId(id),
            format: Some(MediaFormat::Tv),
            status: Some(ReleaseStatus::Finished),
            episodes: Some(episodes),
            season: None,
            season_year: None,
            adult: Some(false),
        };
        fake.put_seasons(&[tv(1, 24), tv(2, 12)]);
        let chain = fake
            .season_chain(None, RemoteId(2), AdultContent::Exclude)
            .unwrap();
        assert_eq!(fake.calls(), 2);
        assert_eq!(chain.map_absolute(27), Some((RemoteId(2), 3)));
        assert_eq!(
            fake.season_chain(None, RemoteId(3), AdultContent::Exclude),
            Err(Error::NotFound)
        );
        fake.fail_next(Error::Transport("offline".into()));
        assert!(
            fake.season_chain(None, RemoteId(1), AdultContent::Exclude)
                .is_err()
        );
    }
}
