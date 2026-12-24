// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! "Find episodes" on an anime's page (flows G3 and G4): the feeds marked
//! Anime searched for the work, and what came back grouped by the
//! episodes it covers, with what the user has of them. The same centred
//! dialog as "Find volumes" ([`super::find_volumes`]), whose query row,
//! weak matches toggle and virtual list it shares; its feeds are chips
//! on one wrapping line.
//!
//! The query is the work's main title, its other titles one pick away;
//! beside it an optional episode, which narrows the list to the groups
//! holding it without searching again. Releases are placed on the
//! entry's season chain ([`crate::feeds::find::anime`]), read once when
//! the dialog opens, before the first search; without one they are
//! placed on the entry alone.
//!
//! Each group says what it covers ("Episode 4", "Season 1 · Episodes
//! 1–12" with a Batch tag), then on a line of its own what the user has
//! of it (New, "4 of 12 on disk", On disk, Watched, "Watching · 12:40"),
//! how sure the match is when it is not exact (Likely, Ambiguous) and its
//! best release's chips; under them the release's name on up to two
//! lines and its facts, the seeders coloured by how healthy the swarm
//! is. A release read more than one way shows a compact select of its
//! readings in place of the coverage, preselected as
//! [`AnimeResults::apply`] does; the groups follow the chosen reading.
//! Every row is as tall as the tallest needs, its tags and buttons
//! wrapped as they are drawn. Every row has Download and Play
//! ([`FindEpisodesEvent`]): both open the file selection next, Play
//! streaming into the cache.
//!
//! Every feed call and every read runs off the UI thread; closing the
//! dialog stops the search, as in "Find volumes".

#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use domain::{
    episode::{EpisodeNumber, EpisodeRange, Season},
    ids::WorkId,
    tracker::TrackerKey,
};
use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, HighlightStyle,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Pixels, Render, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled, StyledText, Task,
    UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, px, relative, uniform_list,
};
use parser::{
    anime::{BitDepth, Resolution, Source, VideoCodec},
    episode_match::{Confidence, Coverage, ExtraKind, Span},
    languages::{Lang, Variant},
};
use storage::Store;
use tracker::{MediaFormat, RemoteId, SeasonChain};

use super::{
    ButtonKind, FocusNext, FocusPrevious, action_button,
    activity::tooltip,
    button,
    discover::filters::{flow, text_width},
    entry::dialog::dialog_width,
    feeds::tag,
    find_volumes::{FEEDS_MAX, MAX_QUERY, PANEL_MAX, age, failure_text},
    icons::{Icon, icon, icon_button},
    input::{FieldEvent, TextField},
    scrollbar,
    select::{Select, SelectEvent},
    state_panel,
};
use crate::{
    feeds::{
        find::{
            FeedRow, FeedState, LeftOut, Picked,
            anime::{
                self as find, AnimeFound, AnimeResults, AnimeWork, CoverageTag, Covers,
                EpisodeGroup, Tag,
                play::{NeedsChoice, PlayPrefs},
            },
        },
        service::FeedsService,
    },
    i18n::Translate as _,
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        anime::{AnimeHoldings, Episodes},
        match_titles::MatchTitles,
    },
    theme::Theme,
};

/// Below this width of the list, the buttons go under the text: three of
/// them take more room than "Find volumes"' two.
const NARROW_BELOW: f32 = 520.0;

/// Room between two rows.
const ROW_GAP: f32 = 8.0;

/// A row's title line: what it covers, or the select of its readings.
const TITLE_H: f32 = 24.0;

/// A line of tags, as [`tag`] draws them.
const TAG_H: f32 = 18.0;

/// Room each side of a tag's text, as [`tag`] draws it.
const TAG_PAD: f32 = 7.0;

/// Room between the lines of a row's text, and between its tags.
const LINE_GAP: f32 = 4.0;

/// A button, as [`button`] draws it.
const BUTTON_H: f32 = 36.0;

/// Room between buttons, and above them when they go under the text.
const BUTTON_GAP: f32 = 8.0;

/// Room between the text and the buttons beside it.
const TEXT_GAP: f32 = 12.0;

/// Width kept free when tags are measured, for what text measures a
/// pixel off.
const SLACK: f32 = 8.0;

/// A row, its gap below included, with one line of tags and the
/// buttons beside the text: the title line, the tags, two lines of
/// name and the facts, each [`LINE_GAP`] apart, in the card's padding.
const ROW_BASE: f32 = 134.0;

/// [`ROW_BASE`] with the buttons on a line of their own under the text.
const ROW_NARROW: f32 = ROW_BASE + BUTTON_GAP + BUTTON_H;

/// How far a release of an open group sits in from its group.
const ITEM_INSET: f32 = 16.0;

/// Room on each side of the dialog's content.
const SIDE: f32 = 22.0;

/// Longest episode number typed, in characters.
const MAX_EPISODE: usize = 6;

/// What a work page asks for when "Find episodes" is pressed, or when
/// Play found no release to pick on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFindEpisodes {
    /// The work's title, as the page shows it.
    pub title: String,
    /// Its titles to match releases against.
    pub titles: MatchTitles,
    /// The work in the library, for what is on disk already.
    pub local: Option<WorkId>,
    /// The work's entry on the tracker: releases are placed on its season
    /// chain, and what the local works linked to it have is on disk too.
    pub remote: Option<tracker::sync::WorkKey>,
    /// The entry's format, when the page knows it.
    pub format: Option<MediaFormat>,
    /// The entry's episode count, when the page knows it.
    pub episodes: Option<u32>,
    /// The episode wanted, to fill the episode field.
    pub episode: Option<EpisodeNumber>,
    /// Play found no release to pick on its own, and why: the title's
    /// badge says it ([`why_text`]).
    pub unsure: Option<NeedsChoice>,
    /// One-click Play (ADR 0030): once the search ends, the release
    /// [`crate::feeds::find::anime::play::pick_for_play`] picks by these preferences is played without
    /// showing the dialog; when none passes, the dialog shows, saying why.
    pub auto: Option<PlayPrefs>,
    /// The control that asked, to take focus back when the dialog closes.
    pub from: Option<FocusHandle>,
}

/// Reads an anime's season chain; blocks.
pub type ChainReader = Arc<dyn Fn(RemoteId) -> Option<SeasonChain> + Send + Sync>;

/// What the dialog works with.
#[derive(Clone)]
pub struct EpisodesBackend {
    /// The feeds.
    pub feeds: FeedsService,
    /// The library database, for what is on disk.
    pub store: Option<Store>,
    /// The tracker whose links the library keeps.
    pub tracker: Option<TrackerKey>,
    /// Reads the entry's season chain, if there is a tracker.
    pub chain: Option<ChainReader>,
    /// The tracker's progress of each anime on the user's lists.
    pub progress: Vec<(RemoteId, u32)>,
}

/// A release the user chose in the dialog: what is picked, the reading
/// chosen for it, and the episode wanted.
#[derive(Debug, Clone, PartialEq)]
pub struct EpisodePick {
    /// The release and its feed.
    pub picked: Picked,
    /// The reading chosen for it, when it could be placed.
    pub reading: Option<Coverage<RemoteId>>,
    /// The episode wanted: the episode field's, else the one episode of
    /// the page's entry the release covers.
    pub episode: Option<EpisodeNumber>,
    /// Picked by one-click Play, not by the user: its episode starts with
    /// no file to choose.
    pub auto: bool,
}

/// What the dialog tells its host.
#[derive(Debug, Clone, PartialEq)]
pub enum FindEpisodesEvent {
    /// Close it.
    Close,
    /// Open Settings → Feeds: there is no anime feed to search.
    AddFeed,
    /// Download this release: its files are chosen next.
    Download(Box<EpisodePick>),
    /// Play this release: its episode is chosen next, or played at once
    /// when it holds one video.
    Play(Box<EpisodePick>),
    /// One-click Play found no release sure enough: show the dialog.
    Choose,
}

/// A row of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    /// The group at this index.
    Group(usize),
    /// A release of an open group.
    Item {
        /// The group's index.
        group: usize,
        /// The release's place in the group.
        item: usize,
    },
}

/// A group, named by what it covers so it keeps its name when the groups
/// change order.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct GroupKey(String);

impl GroupKey {
    fn of(covers: &Covers) -> Self {
        Self(format!("{covers:?}"))
    }
}

/// A control of the list that takes focus, named by what it acts on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Control {
    /// Opens or folds a group.
    Expand(GroupKey),
    /// The select of release `.0`'s readings.
    Reading(usize),
    /// Downloads a release.
    Download(usize),
    /// Plays a release.
    Play(usize),
}

/// A search under way. Dropping it stops what it would still report.
struct Running {
    cancel: sources::Cancel,
    query: String,
    _search: Task<()>,
    _apply: Task<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// The dialog.
pub struct FindEpisodes {
    request: OpenFindEpisodes,
    backend: EpisodesBackend,
    query: Entity<TextField>,
    episode_field: Entity<TextField>,
    titles: Option<Entity<Select>>,
    /// The entry and its chain, as releases are placed.
    on: Episodes,
    results: AnimeResults,
    have: AnimeHoldings,
    /// The episode the list is narrowed to.
    episode: Option<EpisodeNumber>,
    with_weak: bool,
    expanded: HashSet<GroupKey>,
    groups: Option<Rc<Vec<EpisodeGroup>>>,
    rows: Option<Rc<Vec<Row>>>,
    running: Option<Running>,
    /// The chain is being read: the first search waits for it.
    chain_task: Option<Task<()>>,
    holdings_task: Option<Task<()>>,
    feeds_scroll: SmoothScrollHandle,
    list: UniformListScrollHandle,
    smooth: SmoothScrollHandle,
    focus: HashMap<Control, FocusHandle>,
    /// The reading select of each release read more than one way, by
    /// its index, made as it is first drawn.
    selects: HashMap<usize, Entity<Select>>,
    shown: Option<(Control, usize)>,
    narrow: bool,
    /// Every row's height, as [`FindEpisodes::measure`] found it.
    row_h: f32,
    /// What [`FindEpisodes::row_h`] was measured for: the rows'
    /// generation and the list's width.
    measured: Option<(u64, Pixels)>,
    /// Counts each change of the rows.
    generation: u64,
    trap: FocusHandle,
    frames: usize,
    /// Searches started, for tests.
    started: usize,
    /// One-click Play asked ahead of time, for the next episode while
    /// one still plays (ADR 0038): what it picks is kept, not played.
    held: Option<Held>,
}

/// What one-click Play asked ahead found ([`FindEpisodes::hold`]).
#[derive(Debug, Clone, PartialEq)]
enum Held {
    /// The search is under way.
    Looking,
    /// It picked this release.
    Picked(Box<EpisodePick>),
    /// It found none it is sure of, for this reason.
    Unsure(NeedsChoice),
}

/// Where one-click Play asked ahead stands, as the next-episode card
/// says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldPick {
    /// The search is under way.
    Looking,
    /// A release is picked: the episode plays once it is let go.
    Sure,
    /// No release it is sure of.
    Unsure,
}

impl EventEmitter<FindEpisodesEvent> for FindEpisodes {}

impl FindEpisodes {
    /// The dialog for `request`: the entry's chain is read first, then
    /// the feeds are searched.
    pub fn new(
        request: OpenFindEpisodes,
        backend: EpisodesBackend,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let main = request
            .titles
            .main()
            .map_or_else(|| request.title.clone(), str::to_owned);
        let query = cx.new(|cx| {
            let mut f = TextField::new(cx.t("find-query-placeholder"), MAX_QUERY, cx);
            f.insert(&main, cx);
            f
        });
        cx.subscribe(&query, |this, _, event, cx| match event {
            FieldEvent::Submit => this.search(cx),
            FieldEvent::Cancel => this.close(cx),
            FieldEvent::Changed => {}
        })
        .detach();
        let episode_field = cx.new(|cx| {
            let mut f = TextField::new(cx.t("find-ep-episode-placeholder"), MAX_EPISODE, cx);
            if let Some(e) = request.episode {
                f.insert(&e.to_string(), cx);
            }
            f
        });
        cx.subscribe(&episode_field, |this, field, event, cx| match event {
            FieldEvent::Submit => this.search(cx),
            FieldEvent::Cancel => this.close(cx),
            FieldEvent::Changed => {
                let typed = parse_episode(field.read(cx).text());
                this.set_episode(typed, cx);
            }
        })
        .detach();
        let options: Vec<SharedString> = request
            .titles
            .iter()
            .map(|t| SharedString::from(t.to_owned()))
            .collect();
        let titles = (options.len() > 1).then(|| {
            let select = cx.new(|cx| {
                Select::new("find-ep-titles", options, Some(0), cx.t("find-titles"), cx).compact()
            });
            cx.subscribe(&select, |this, _, SelectEvent::Picked(ix), cx| {
                let picked = this.request.titles.iter().nth(*ix).map(str::to_owned);
                if let Some(title) = picked {
                    this.query.update(cx, |f, cx| {
                        f.clear(cx);
                        f.insert(&title, cx);
                    });
                    this.search(cx);
                }
            })
            .detach();
            select
        });
        let trap = cx.focus_handle();
        super::hold_focus(&trap, cx);
        let focus = gpui::Focusable::focus_handle(query.read(cx), cx);
        window.focus(&focus, cx);
        let list = UniformListScrollHandle::new();
        let smooth = SmoothScrollHandle::from_handle(list.0.borrow().base_handle.clone());
        let on = entry_of(&request, None);
        let episode = request.episode;
        let mut this = Self {
            request,
            backend,
            query,
            episode_field,
            titles,
            on,
            results: AnimeResults::default(),
            have: AnimeHoldings::default(),
            episode,
            with_weak: false,
            expanded: HashSet::new(),
            groups: None,
            rows: None,
            running: None,
            chain_task: None,
            holdings_task: None,
            feeds_scroll: SmoothScrollHandle::new(),
            list,
            smooth,
            focus: HashMap::new(),
            selects: HashMap::new(),
            shown: None,
            narrow: false,
            row_h: ROW_BASE,
            measured: None,
            generation: 0,
            trap,
            frames: 0,
            started: 0,
            held: None,
        };
        this.read_chain(cx);
        this
    }

    /// Reads the entry's season chain off the UI thread, then what the
    /// user has and the feeds; with no chain to read, those at once.
    fn read_chain(&mut self, cx: &mut Context<Self>) {
        let (Some(reader), Some(key)) = (self.backend.chain.clone(), self.request.remote) else {
            self.chain_ready(None, cx);
            return;
        };
        let read = cx.background_spawn(async move { reader(key.id) });
        self.chain_task = Some(cx.spawn(async move |this, cx| {
            let chain = read.await;
            let _ = this.update(cx, |this, cx| {
                this.chain_task = None;
                this.chain_ready(chain.as_ref(), cx);
            });
        }));
    }

    fn chain_ready(&mut self, chain: Option<&SeasonChain>, cx: &mut Context<Self>) {
        self.on = entry_of(&self.request, chain);
        self.load_holdings(cx);
        self.search(cx);
    }

    /// Reads what the user has of the chain, off the UI thread.
    fn load_holdings(&mut self, cx: &mut Context<Self>) {
        let (Some(store), Some(tracker)) =
            (self.backend.store.clone(), self.backend.tracker.clone())
        else {
            return;
        };
        let local = self.request.local;
        let on = self.on.clone();
        let progress = self.backend.progress.clone();
        let read = cx.background_spawn(async move {
            crate::services::anime::holdings(&store, &tracker, local, &on, &progress)
        });
        self.holdings_task = Some(cx.spawn(async move |this, cx| {
            let have = read.await;
            let _ = this.update(cx, |this, cx| {
                this.holdings_task = None;
                match have {
                    Ok(have) => this.have = have,
                    Err(e) => tracing::warn!("cannot read what the library has: {e}"),
                }
                this.regroup();
                cx.notify();
            });
        }));
    }

    /// Searches the feeds for the query as typed, dropping a search
    /// still under way; the same query still under way goes on. Waits
    /// for the chain when it is still being read.
    pub fn search(&mut self, cx: &mut Context<Self>) {
        if self.chain_task.is_some() {
            return;
        }
        let query = self.query.read(cx).text().trim().to_owned();
        if query.is_empty() {
            return;
        }
        if self.results.running() && self.running.as_ref().is_some_and(|r| r.query == query) {
            return;
        }
        self.running = None;
        self.results = AnimeResults::default();
        self.expanded.clear();
        self.focus.clear();
        self.selects.clear();
        self.shown = None;
        self.regroup();
        self.list.scroll_to_item(0, ScrollStrategy::Top);
        self.started += 1;
        let asked = query.clone();
        let cancel = sources::Cancel::default();
        let (tx, rx) = async_channel::unbounded();
        let service = self.backend.feeds.clone();
        let work = AnimeWork::new(&self.request.titles, self.on.clone());
        let stop = cancel.clone();
        let search = cx.background_spawn(async move {
            find::run(&service, &query, &work, &stop, |update| {
                let _ = tx.send_blocking(update);
            });
        });
        let apply = cx.spawn(async move |this, cx| {
            while let Ok(update) = rx.recv().await {
                let applied = this.update(cx, |this, cx| {
                    this.results.apply(update);
                    this.regroup();
                    this.settle_auto(cx);
                    cx.notify();
                });
                if applied.is_err() {
                    break;
                }
            }
        });
        self.running = Some(Running {
            cancel,
            query: asked,
            _search: search,
            _apply: apply,
        });
        cx.notify();
    }

    /// One-click Play, once the search has ended: plays the release
    /// picked, else shows the dialog saying why none was.
    fn settle_auto(&mut self, cx: &mut Context<Self>) {
        if self.results.running() {
            return;
        }
        let Some(prefs) = self.request.auto.take() else {
            return;
        };
        let choice = self.episode.map(|episode| {
            find::play::pick_for_play(&self.results, &self.on, episode, &prefs, None)
        });
        let pick = match choice {
            Some(find::play::PlayChoice::Pick(p)) => {
                self.pick_of(p.index).ok_or(NeedsChoice::NoRelease)
            }
            Some(find::play::PlayChoice::NeedsChoice(why)) => Err(why),
            None => Err(NeedsChoice::NoRelease),
        };
        if self.held.is_some() {
            if let Err(why) = &pick {
                tracing::info!(reason = ?why, "one-click play asked ahead found no sure release");
            }
            self.held = Some(match pick {
                Ok(pick) => Held::Picked(Box::new(EpisodePick { auto: true, ..pick })),
                Err(why) => Held::Unsure(why),
            });
            cx.notify();
            return;
        }
        match pick {
            Ok(pick) => cx.emit(FindEpisodesEvent::Play(Box::new(EpisodePick {
                auto: true,
                ..pick
            }))),
            Err(why) => {
                // The reason and counts only: names and titles are the
                // feeds' and the user's.
                tracing::info!(
                    reason = ?why,
                    releases = self.results.found.len(),
                    "one-click play found no sure release; showing the list"
                );
                self.request.unsure = Some(why);
                cx.emit(FindEpisodesEvent::Choose);
            }
        }
    }

    /// One-click Play asked ahead: once the search ends, what it picks
    /// is kept until [`FindEpisodes::let_go`], and nothing shows. Only
    /// before the search ends; without one-click Play it does nothing.
    pub fn hold(&mut self) {
        if self.request.auto.is_some() {
            self.held = Some(Held::Looking);
        }
    }

    /// Where one-click Play asked ahead stands; `None` when it was not.
    #[must_use]
    pub fn held(&self) -> Option<HeldPick> {
        self.held.as_ref().map(|h| match h {
            Held::Looking => HeldPick::Looking,
            Held::Picked(_) => HeldPick::Sure,
            Held::Unsure(_) => HeldPick::Unsure,
        })
    }

    /// The episode asked ahead is wanted now: the release picked plays,
    /// one still being looked for plays once found, and with none sure
    /// the dialog shows, saying why, as one-click Play does.
    pub fn let_go(&mut self, cx: &mut Context<Self>) {
        match self.held.take() {
            Some(Held::Picked(pick)) => cx.emit(FindEpisodesEvent::Play(pick)),
            Some(Held::Unsure(why)) => {
                self.request.unsure = Some(why);
                cx.emit(FindEpisodesEvent::Choose);
            }
            Some(Held::Looking) | None => {}
        }
        cx.notify();
    }

    /// One-click Play gives way to the user: the dialog shows, and
    /// nothing is picked on its own.
    pub fn choose_by_hand(&mut self, cx: &mut Context<Self>) {
        if let Some(Held::Unsure(why)) = self.held.take() {
            self.request.unsure = Some(why);
        }
        self.held = None;
        self.request.auto = None;
        cx.emit(FindEpisodesEvent::Choose);
        cx.notify();
    }

    /// One-click Play is still picking a release, or holds what it
    /// picked ahead: the dialog is not shown.
    #[must_use]
    pub fn picking(&self) -> bool {
        self.request.auto.is_some() || self.held.is_some()
    }

    /// Stops the search under way, as leaving the page does.
    pub fn stop(&mut self) {
        self.running = None;
    }

    /// What the dialog was opened for.
    #[must_use]
    pub fn request(&self) -> &OpenFindEpisodes {
        &self.request
    }

    /// The entry and its chain, as releases are placed.
    #[must_use]
    pub fn episodes(&self) -> &Episodes {
        &self.on
    }

    /// What the user has of the chain, as read so far.
    #[must_use]
    pub fn holdings(&self) -> &AnimeHoldings {
        &self.have
    }

    /// The search as it stands.
    #[must_use]
    pub fn results(&self) -> &AnimeResults {
        &self.results
    }

    /// The episode the list is narrowed to.
    #[must_use]
    pub fn episode(&self) -> Option<EpisodeNumber> {
        self.episode
    }

    /// The query field's focus, for when the dialog is shown again.
    #[must_use]
    pub fn query_focus(&self, cx: &App) -> FocusHandle {
        gpui::Focusable::focus_handle(self.query.read(cx), cx)
    }

    /// The episode field, for tests.
    #[must_use]
    pub fn episode_field(&self) -> &Entity<TextField> {
        &self.episode_field
    }

    /// Frames drawn, for tests.
    #[must_use]
    pub fn frames(&self) -> usize {
        self.frames
    }

    /// Searches started, for tests.
    #[must_use]
    pub fn searches(&self) -> usize {
        self.started
    }

    /// Narrows the list to the groups holding `episode`, or shows all.
    pub fn set_episode(&mut self, episode: Option<EpisodeNumber>, cx: &mut Context<Self>) {
        if self.episode != episode {
            self.episode = episode;
            self.regroup();
            cx.notify();
        }
    }

    /// Shows or hides the weak matches.
    pub fn set_weak(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.with_weak != on {
            self.with_weak = on;
            self.regroup();
            cx.notify();
        }
    }

    /// Opens or folds group `gi` as drawn.
    pub fn toggle(&mut self, gi: usize, cx: &mut Context<Self>) {
        let Some(group) = self.groups().get(gi).cloned() else {
            return;
        };
        let key = GroupKey::of(&group.covers);
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
        self.rows = None;
        self.generation += 1;
        cx.notify();
    }

    /// Chooses reading `reading` of release `ix`: it moves to the group
    /// of what that reading covers.
    pub fn choose(&mut self, ix: usize, reading: usize, cx: &mut Context<Self>) {
        if self.results.choose(ix, reading) {
            self.regroup();
            cx.notify();
        }
    }

    /// What picking release `ix` hands on.
    fn pick_of(&self, ix: usize) -> Option<EpisodePick> {
        let found = self.results.found.get(ix)?;
        let reading = match self.results.covers(ix)? {
            Covers::Placed(c) => Some(c),
            Covers::Raw { .. } => None,
        };
        let episode = self
            .episode
            .or_else(|| reading.as_ref().and_then(|r| single(r, self.on.target.id)));
        Some(EpisodePick {
            picked: found.picked(),
            reading,
            episode,
            auto: false,
        })
    }

    /// Download on release `ix`.
    pub fn download(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(pick) = self.pick_of(ix) {
            cx.emit(FindEpisodesEvent::Download(Box::new(pick)));
        }
    }

    /// Play on release `ix`.
    pub fn play(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(pick) = self.pick_of(ix) {
            cx.emit(FindEpisodesEvent::Play(Box::new(pick)));
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.running = None;
        cx.emit(FindEpisodesEvent::Close);
    }

    fn key_down(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if e.keystroke.key == "escape" && !e.keystroke.modifiers.modified() {
            self.close(cx);
            cx.stop_propagation();
        }
    }

    fn regroup(&mut self) {
        self.groups = None;
        self.rows = None;
        self.generation += 1;
    }

    /// The groups as drawn.
    pub fn groups(&mut self) -> Rc<Vec<EpisodeGroup>> {
        if let Some(g) = &self.groups {
            return Rc::clone(g);
        }
        let g =
            Rc::new(
                self.results
                    .groups_for(self.with_weak, &self.have, &self.on, self.episode),
            );
        self.groups = Some(Rc::clone(&g));
        g
    }

    fn rows(&mut self) -> Rc<Vec<Row>> {
        if let Some(r) = &self.rows {
            return Rc::clone(r);
        }
        let groups = self.groups();
        let mut rows = Vec::with_capacity(groups.len());
        for (gi, g) in groups.iter().enumerate() {
            rows.push(Row::Group(gi));
            if g.items.len() > 1 && self.expanded.contains(&GroupKey::of(&g.covers)) {
                rows.extend((0..g.items.len()).map(|item| Row::Item { group: gi, item }));
            }
        }
        let rows = Rc::new(rows);
        self.rows = Some(Rc::clone(&rows));
        rows
    }

    /// The controls of release `ix` in Tab order: its reading select,
    /// Download and Play.
    fn release_controls(&self, ix: usize, row: usize, out: &mut Vec<(Control, usize)>) {
        if self.results.found[ix].episodes.readings().len() > 1 {
            out.push((Control::Reading(ix), row));
        }
        out.push((Control::Download(ix), row));
        out.push((Control::Play(ix), row));
    }

    /// Every control of the list in Tab order, with its row.
    fn controls(&mut self) -> Vec<(Control, usize)> {
        let groups = self.groups();
        let rows = self.rows();
        let mut out = Vec::with_capacity(rows.len() * 3);
        for (ix, row) in rows.iter().enumerate() {
            match *row {
                Row::Group(gi) => {
                    let g = &groups[gi];
                    if g.items.len() > 1 {
                        out.push((Control::Expand(GroupKey::of(&g.covers)), ix));
                    }
                    self.release_controls(g.best(), ix, &mut out);
                }
                Row::Item { group, item } => {
                    self.release_controls(groups[group].items[item], ix, &mut out);
                }
            }
        }
        out
    }

    fn handle(&mut self, control: Control, cx: &mut Context<Self>) -> FocusHandle {
        if let Control::Reading(ix) = control
            && let Some(select) = self.reading_select(ix, cx)
        {
            return gpui::Focusable::focus_handle(select.read(cx), cx);
        }
        self.focus
            .entry(control)
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }

    fn focused(&self, window: &Window) -> Option<Control> {
        self.focus
            .iter()
            .find(|(_, h)| h.is_focused(window))
            .map(|(c, _)| c.clone())
    }

    /// Tab or Shift+Tab on a control of the list, as in "Find volumes".
    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.controls();
        let at = self
            .focused(window)
            .and_then(|f| order.iter().position(|(c, _)| *c == f));
        let next = at.and_then(|i| {
            if forward {
                order.get(i + 1)
            } else {
                i.checked_sub(1).and_then(|j| order.get(j))
            }
        });
        let Some((control, row)) = next.cloned() else {
            cx.propagate();
            return;
        };
        let handle = self.handle(control.clone(), cx);
        self.list.scroll_to_item(row, ScrollStrategy::Nearest);
        self.shown = Some((control, row));
        window.focus(&handle, cx);
        cx.notify();
    }

    fn follow(&mut self, window: &Window) {
        let now = self
            .focused(window)
            .and_then(|control| self.controls().into_iter().find(|(c, _)| *c == control));
        if let Some((_, row)) = &now
            && now != self.shown
        {
            self.list.scroll_to_item(*row, ScrollStrategy::Nearest);
        }
        self.shown = now;
    }

    fn header(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let unsure =
            self.request.unsure.and_then(|why| {
                let key = why_key(why)?;
                Some(div().debug_selector(|| "find-ep-unsure".into()).child(
                    div().debug_selector(|| key.into()).child(tag(
                        cx.t(key),
                        theme.colors.accent,
                        cx,
                    )),
                ))
            });
        div()
            .flex_none()
            .px(px(SIDE))
            .flex()
            .items_start()
            .gap(theme.spacing.md)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .child(
                        div()
                            .debug_selector(|| "find-ep-title".into())
                            .text_size(theme.text.title)
                            .font_weight(theme.weights.bold)
                            .child(cx.t("find-ep-title")),
                    )
                    .children(unsure),
            )
            .child(
                icon_button("find-ep-close", Icon::Close, cx.t("find-close"), 34.0, cx)
                    .debug_selector(|| "find-ep-close".into())
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            )
    }

    fn query_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        div()
            .flex_none()
            .px(px(SIDE))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.sm)
            .child(
                div()
                    .debug_selector(|| "find-ep-query".into())
                    .flex_1()
                    .min_w(px(200.0))
                    .child(self.query.clone()),
            )
            .children(self.titles.clone())
            .child(
                div()
                    .debug_selector(|| "find-ep-episode".into())
                    .w(px(96.0))
                    .flex_none()
                    .child(self.episode_field.clone()),
            )
            .child(
                action_button(
                    "find-ep-search",
                    cx.t("find-search"),
                    ButtonKind::Primary,
                    cx,
                )
                .debug_selector(|| "find-ep-search".into())
                .on_click(cx.listener(|this, _, _, cx| this.search(cx))),
            )
    }

    fn weak_toggle(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let weak = self.results.weak_for(&self.on, self.episode);
        if weak == 0 {
            return None;
        }
        let mut a = FluentArgs::new();
        a.set("count", weak);
        let on = self.with_weak;
        Some(
            super::chip_with(
                "find-ep-weak",
                "find-ep-weak".to_owned(),
                cx.t_args("find-show-weak", &a),
                on,
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.set_weak(!on, cx)))
            .into_any_element(),
        )
    }

    fn row(&mut self, ix: usize, now: SystemTime, cx: &mut Context<Self>) -> AnyElement {
        let groups = self.groups();
        let rows = self.rows();
        let theme = Theme::get(cx).clone();
        let shell = div()
            .debug_selector(move || format!("find-ep-row-{ix}"))
            .w_full()
            .h(px(self.row_h))
            .pb(px(ROW_GAP))
            .flex()
            .flex_col();
        let Some(&row) = rows.get(ix) else {
            return shell.into_any_element();
        };
        let c = theme.colors;
        let card = match row {
            Row::Group(gi) => self.group(gi, &groups[gi], now, cx),
            Row::Item { group, item } => self.item(group, item, groups[group].items[item], now, cx),
        };
        let item = matches!(row, Row::Item { .. });
        shell
            .when(item, |d| d.pl(px(ITEM_INSET)))
            .child(
                card.flex_1()
                    .min_h_0()
                    .px(theme.spacing.md)
                    .py(theme.spacing.sm)
                    .rounded(theme.radii.lg)
                    .overflow_hidden()
                    .border_1()
                    .when(!item, |d| {
                        d.bg(c.surface_raised).border_color(c.surface_raised)
                    })
                    .when(item, |d| d.border_color(c.border)),
            )
            .into_any_element()
    }

    fn layout(&self, text: gpui::Div, buttons: gpui::Div) -> gpui::Div {
        let text = text.flex_1().min_w_0().flex().flex_col().gap(px(LINE_GAP));
        if self.narrow {
            div()
                .w_full()
                .h_full()
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(BUTTON_GAP))
                .child(text.w_full())
                .child(buttons.w_full().flex_wrap().justify_end())
        } else {
            div()
                .w_full()
                .h_full()
                .flex()
                .items_center()
                .gap(px(TEXT_GAP))
                .child(text)
                .child(buttons.flex_none())
        }
    }

    /// The box of a row's buttons: "N releases" when the group holds
    /// more than one, then Download and Play.
    fn buttons() -> gpui::Div {
        div().flex().items_center().gap(px(BUTTON_GAP))
    }

    /// Download and Play for release `index`; `at` names them for tests.
    fn actions(&mut self, index: usize, at: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let me = cx.entity().downgrade();
        let me2 = me.clone();
        let download_focus = self.handle(Control::Download(index), cx);
        let play_focus = self.handle(Control::Play(index), cx);
        let d_id = format!("find-ep-download-{at}");
        let p_id = format!("find-ep-play-{at}");
        vec![
            div()
                .debug_selector({
                    let d = d_id.clone();
                    move || d
                })
                .child(
                    button(
                        SharedString::from(d_id),
                        cx.t("find-ep-download"),
                        false,
                        cx,
                        move |_, _, cx| {
                            let _ = me.update(cx, |this, cx| this.download(index, cx));
                        },
                    )
                    .track_focus(&download_focus),
                )
                .into_any_element(),
            div()
                .debug_selector({
                    let p = p_id.clone();
                    move || p
                })
                .child(
                    button(
                        SharedString::from(p_id),
                        cx.t("find-ep-play"),
                        true,
                        cx,
                        move |_, _, cx| {
                            let _ = me2.update(cx, |this, cx| this.play(index, cx));
                        },
                    )
                    .track_focus(&play_focus),
                )
                .into_any_element(),
        ]
    }

    /// The select of the readings of release `index`, made the first
    /// time it is drawn; none when it reads one way.
    fn reading_select(&mut self, index: usize, cx: &mut Context<Self>) -> Option<Entity<Select>> {
        if let Some(select) = self.selects.get(&index) {
            return Some(select.clone());
        }
        let readings = self.results.found.get(index)?.episodes.readings();
        if readings.len() < 2 {
            return None;
        }
        let options: Vec<SharedString> = readings
            .iter()
            .map(|r| reading_text(r, &self.on, true, cx))
            .collect();
        let chosen = self.results.reading(index);
        let select = cx.new(|cx| {
            Select::new(
                format!("find-ep-reading-{index}"),
                options,
                Some(chosen),
                cx.t("find-ep-reading"),
                cx,
            )
            .compact()
            .height(px(TITLE_H))
        });
        cx.subscribe(&select, move |this, _, SelectEvent::Picked(r), cx| {
            this.choose(index, *r, cx);
        })
        .detach();
        let focus = gpui::Focusable::focus_handle(select.read(cx), cx);
        self.focus.insert(Control::Reading(index), focus);
        self.selects.insert(index, select.clone());
        Some(select)
    }

    /// The reading select of release `index`, showing the reading chosen,
    /// when it has more than one; `at` names it for tests.
    fn readings(&mut self, index: usize, at: &str, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let select = self.reading_select(index, cx)?;
        let chosen = self.results.reading(index);
        if select.read(cx).selected() != Some(chosen) {
            select.update(cx, |s, cx| s.set_selected(Some(chosen), cx));
        }
        let at = at.to_owned();
        Some(
            div()
                .debug_selector(move || format!("find-ep-readings-{at}"))
                .flex_none()
                .min_w_0()
                .child(select),
        )
    }

    /// A row's tags, in order: Batch, what the user has of the group,
    /// how sure the match is, then the release's chips. `group` is the
    /// group's index and itself on a group's row; `at` names the chips.
    fn row_tags(
        &self,
        group: Option<(usize, &EpisodeGroup)>,
        index: usize,
        at: &str,
        cx: &App,
    ) -> Vec<RowTag> {
        let c = Theme::get(cx).colors;
        let found = &self.results.found[index];
        let mut out = Vec::new();
        if let Some((gi, g)) = group {
            if g.batch {
                out.push(RowTag::new(
                    cx.t("find-ep-batch"),
                    c.text_sub,
                    Some(format!("find-ep-batch-{gi}")),
                ));
            }
            if let Some((text, color)) = coverage_badge(g.tag, cx) {
                out.push(RowTag::new(text, color, Some(format!("find-ep-have-{gi}"))));
            }
        }
        if let Some(sure) = confidence_badge(found.episodes.confidence(), cx) {
            let selector = match group {
                Some((gi, _)) => format!("find-ep-sure-{gi}"),
                None => format!("find-ep-item-sure-{at}"),
            };
            out.push(RowTag::new(sure, c.accent, Some(selector)));
        }
        let chips = match group {
            Some((gi, _)) => format!("find-ep-tag-{gi}"),
            None => format!("find-ep-item-tag-{at}"),
        };
        out.extend(
            found.tags.iter().enumerate().map(|(i, t)| {
                RowTag::new(tag_text(*t, cx), c.text_sub, Some(format!("{chips}-{i}")))
            }),
        );
        out
    }

    fn group(
        &mut self,
        gi: usize,
        group: &EpisodeGroup,
        now: SystemTime,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let best = group.best();
        let key = GroupKey::of(&group.covers);
        let open = self.expanded.contains(&key);
        let at = gi.to_string();
        let readings = self.readings(best, &at, cx);
        let title = self.group_title(gi, group, readings, cx);
        let tags = tag_line(
            self.row_tags(Some((gi, group)), best, &at, cx),
            format!("find-ep-tags-{gi}"),
            cx,
        );
        let found = &self.results.found[best];
        let name = release_line(format!("find-ep-release-{gi}"), found, cx);
        let facts = self
            .facts(found, now, cx)
            .debug_selector(move || format!("find-ep-facts-{gi}"));
        let more = group.items.len() > 1;
        let expand = more.then(|| {
            let focus = self.handle(Control::Expand(key), cx);
            super::chip_with(
                ("find-ep-expand", gi),
                format!("find-ep-expand-{gi}"),
                releases_label(group.items.len(), cx),
                open,
                cx,
            )
            .track_focus(&focus)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(gi, cx)))
        });
        let buttons = Self::buttons()
            .debug_selector(move || format!("find-ep-actions-{gi}"))
            .children(expand)
            .children(self.actions(best, &at, cx));
        let text = div().child(title).children(tags).child(name).child(facts);
        self.layout(text, buttons)
            .debug_selector(move || format!("find-ep-group-{gi}"))
    }

    /// A group's title line: what it covers, or the reading select of its
    /// best release when it reads more than one way.
    fn group_title(
        &self,
        gi: usize,
        group: &EpisodeGroup,
        readings: Option<gpui::Div>,
        cx: &App,
    ) -> gpui::Div {
        let theme = Theme::get(cx);
        let line = div()
            .h(px(TITLE_H))
            .flex()
            .items_center()
            .min_w_0()
            .overflow_hidden();
        match readings {
            Some(select) => line.child(select),
            None => line.child(
                div()
                    .debug_selector(move || format!("find-ep-group-title-{gi}"))
                    .min_w_0()
                    .truncate()
                    .text_size(theme.text.body)
                    .font_weight(theme.weights.bold)
                    .text_color(theme.colors.text)
                    .child(group_text(group, &self.on, cx)),
            ),
        }
    }

    fn item(
        &mut self,
        gi: usize,
        ii: usize,
        index: usize,
        now: SystemTime,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let at = format!("{gi}-{ii}");
        let readings = self.readings(index, &at, cx).map(|select| {
            div()
                .h(px(TITLE_H))
                .flex()
                .items_center()
                .min_w_0()
                .child(select)
        });
        let tags = tag_line(
            self.row_tags(None, index, &at, cx),
            format!("find-ep-item-tags-{at}"),
            cx,
        );
        let found = &self.results.found[index];
        let name = release_line(format!("find-ep-item-release-{at}"), found, cx);
        let facts = self.facts(found, now, cx).debug_selector({
            let at = at.clone();
            move || format!("find-ep-item-facts-{at}")
        });
        let text = div()
            .children(readings)
            .children(tags)
            .child(name)
            .child(facts);
        let buttons = Self::buttons()
            .debug_selector({
                let at = at.clone();
                move || format!("find-ep-item-actions-{at}")
            })
            .children(self.actions(index, &at, cx));
        self.layout(text, buttons)
            .debug_selector(move || format!("find-ep-item-{at}"))
    }

    /// Size, seeders by how healthy they are, leechers, age, then the
    /// feed's name.
    fn facts(&self, found: &AnimeFound, now: SystemTime, cx: &App) -> gpui::Div {
        let theme = Theme::get(cx);
        let feed = self.results.feeds.as_ref().and_then(|rows| {
            rows.iter()
                .find(|r| r.id == found.feed)
                .map(|r| r.name.clone())
        });
        let (text, seeders) = facts_parts(found, feed.as_deref(), now, cx);
        let styled = match (seeders, found.release.item.seeders) {
            (Some(range), Some(n)) => match seeders_color(seeder_health(n), theme) {
                Some(color) => StyledText::new(text).with_highlights([(
                    range,
                    HighlightStyle {
                        color: Some(color.into()),
                        font_weight: Some(theme.weights.semibold),
                        ..HighlightStyle::default()
                    },
                )]),
                None => StyledText::new(text),
            },
            _ => StyledText::new(text),
        };
        div()
            .text_size(theme.text.small)
            .line_height(relative(theme.line.card))
            .text_color(theme.colors.text_muted)
            .truncate()
            .child(styled)
    }

    /// The height of every row as drawn in a list `list_w` wide: the
    /// tallest row's, its tags and buttons wrapped as they will be.
    fn measure(&mut self, list_w: Pixels, window: &Window, cx: &mut Context<Self>) -> f32 {
        let groups = self.groups();
        let rows = self.rows();
        let theme = Theme::get(cx).clone();
        let narrow = self.narrow;
        let pill = |text: &str, weight| text_width(text, theme.text.micro, weight, window, &theme);
        let label = |text: &str| {
            text_width(
                text,
                theme.text.caption,
                theme.weights.semibold,
                window,
                &theme,
            ) + theme.spacing.md * 2.0
                + px(2.0)
        };
        let download = label(&cx.t("find-ep-download"));
        let play = label(&cx.t("find-ep-play"));
        let mut tallest = if narrow { ROW_NARROW } else { ROW_BASE };
        for row in rows.iter() {
            let (group, index, inset) = match *row {
                Row::Group(gi) => (Some((gi, &groups[gi])), groups[gi].best(), 0.0),
                Row::Item { group, item } => (None, groups[group].items[item], ITEM_INSET),
            };
            let tags: Vec<Pixels> = self
                .row_tags(group, index, "", cx)
                .iter()
                .map(|t| pill(&t.text, theme.weights.bold) + px(TAG_PAD * 2.0))
                .collect();
            let mut buttons = Vec::with_capacity(3);
            if let Some((_, g)) = group
                && g.items.len() > 1
            {
                buttons.push(label(&releases_label(g.items.len(), cx)));
            }
            buttons.extend([download, play]);
            let card = list_w - px(inset) - theme.spacing.md * 2.0 - px(2.0) - px(SLACK);
            let (text_w, button_lines) = if narrow {
                (card, flow(&buttons, card, px(BUTTON_GAP)).len())
            } else {
                let used =
                    buttons.iter().fold(px(0.0), |a, w| a + *w + px(BUTTON_GAP)) - px(BUTTON_GAP);
                (card - used - px(TEXT_GAP), 1)
            };
            let tag_lines = flow(&tags, text_w, px(LINE_GAP)).len().max(1);
            #[expect(clippy::cast_precision_loss, reason = "a handful of lines")]
            let h = if narrow { ROW_NARROW } else { ROW_BASE }
                + (tag_lines - 1) as f32 * (TAG_H + LINE_GAP)
                + (button_lines.max(1) - 1) as f32 * (BUTTON_H + BUTTON_GAP);
            tallest = tallest.max(h);
        }
        tallest
    }

    fn status(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        if let Some(rows) = &self.results.feeds
            && rows.is_empty()
        {
            let none = self.results.total == 0;
            let panel = state_panel(
                "find-ep-no-feeds",
                Some(Icon::Feeds),
                cx.t(if none {
                    "find-ep-no-feeds"
                } else {
                    "find-ep-feeds-off"
                }),
                None,
                cx,
            )
            .child(
                div().pt(theme.spacing.sm).child(
                    action_button(
                        "find-ep-add-feed",
                        cx.t("find-open-feeds"),
                        ButtonKind::Primary,
                        cx,
                    )
                    .debug_selector(|| "find-ep-add-feed".into())
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FindEpisodesEvent::AddFeed))),
                ),
            );
            return vec![panel.into_any_element()];
        }
        let feeds = smooth_scroll(
            &self.feeds_scroll,
            div()
                .id("find-ep-feeds")
                .debug_selector(|| "find-ep-feeds".into())
                .max_h(px(FEEDS_MAX))
                .overflow_y_scroll()
                .track_scroll(self.feeds_scroll.handle())
                .flex()
                .flex_wrap()
                .gap(theme.spacing.xs)
                .children(feed_chips(self.results.feeds.as_deref(), cx)),
        );
        let mut out: Vec<AnyElement> = vec![
            scrollbar::scrollbar("find-ep-feeds", self.feeds_scroll.handle(), feeds)
                .into_any_element(),
        ];
        out.extend(self.weak_toggle(cx));
        if self.groups().is_empty() && !self.results.running() && self.chain_task.is_none() {
            out.push(
                div()
                    .debug_selector(|| "find-ep-nothing".into())
                    .py(theme.spacing.lg)
                    .text_center()
                    .text_size(theme.text.body)
                    .text_color(c.text_muted)
                    .child(cx.t("find-nothing"))
                    .into_any_element(),
            );
        }
        out
    }
}

/// The entry of `request` on `chain`; a page with no tracker entry is
/// matched on an entry of its own, id 0, which no chain holds.
fn entry_of(request: &OpenFindEpisodes, chain: Option<&SeasonChain>) -> Episodes {
    let id = request.remote.map_or(RemoteId(0), |k| k.id);
    Episodes::new(id, request.format, request.episodes, chain)
}

/// The episode typed in the episode field: a whole or decimal number,
/// spaces around it ignored; `None` when empty or not a number.
#[must_use]
pub fn parse_episode(text: &str) -> Option<EpisodeNumber> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    t.parse().ok()
}

/// The one episode `coverage` is of `entry`, if it is one.
fn single(coverage: &Coverage<RemoteId>, entry: RemoteId) -> Option<EpisodeNumber> {
    match coverage {
        Coverage::Episodes(spans) => match spans.as_slice() {
            [s] if s.entry == entry && s.episodes.is_single() => Some(s.episodes.start()),
            _ => None,
        },
        Coverage::Extra(_) => None,
    }
}

/// The release's name as the feed gave it, on at most two lines, whole
/// in its tooltip and to a screen reader.
fn release_line(selector: String, found: &AnimeFound, cx: &App) -> gpui::Stateful<gpui::Div> {
    let theme = Theme::get(cx);
    let text: SharedString = domain::text::single_line(&found.release.item.title).into();
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .role(gpui::Role::Label)
        .aria_label(text.clone())
        .text_size(theme.text.caption)
        .line_height(relative(theme.line.card))
        .text_color(theme.colors.text_sub)
        .line_clamp(2)
        .text_ellipsis()
        .tooltip(tooltip(text.clone()))
        .child(text)
}

/// The facts line of a release: size, seeders and leechers when the
/// feed gives them, its age, and the feed's name.
#[must_use]
pub fn facts_text(
    found: &AnimeFound,
    feed: Option<&str>,
    now: SystemTime,
    cx: &App,
) -> SharedString {
    facts_parts(found, feed, now, cx).0
}

/// What parts of the facts line are joined with.
const SEP: &str = " · ";

/// [`facts_text`], with where the seeders are in it.
fn facts_parts(
    found: &AnimeFound,
    feed: Option<&str>,
    now: SystemTime,
    cx: &App,
) -> (SharedString, Option<std::ops::Range<usize>>) {
    let item = &found.release.item;
    let mut parts: Vec<String> = Vec::new();
    let mut seeders = None;
    if let Some(size) = item.size {
        parts.push(crate::feeds::find::size_text(size));
    }
    let count = |key: &str, n: u32| {
        let mut a = FluentArgs::new();
        a.set("count", n);
        cx.t_args(key, &a).to_string()
    };
    if let Some(s) = item.seeders {
        seeders = Some(parts.len());
        parts.push(count("find-seeders", s));
    }
    if let Some(l) = item.leechers {
        parts.push(count("find-leechers", l));
    }
    if let Some(at) = item.published {
        parts.push(age(SystemTime::from(at), now, cx).to_string());
    }
    if let Some(feed) = feed {
        parts.push(domain::text::single_line(feed));
    }
    let range = seeders.map(|at| {
        let start: usize = parts[..at].iter().map(|p| p.len() + SEP.len()).sum();
        start..start + parts[at].len()
    });
    (parts.join(SEP).into(), range)
}

/// How healthy a release's swarm is, by its seeders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    /// None or one: it may never finish.
    Low,
    /// A few.
    Fair,
    /// Ten or more.
    Good,
}

/// The health of a swarm of `seeders`.
#[must_use]
pub fn seeder_health(seeders: u32) -> Health {
    match seeders {
        0..=1 => Health::Low,
        2..=9 => Health::Fair,
        _ => Health::Good,
    }
}

/// The colour seeders of `health` are drawn in; none for the facts
/// line's own.
#[must_use]
pub fn seeders_color(health: Health, theme: &Theme) -> Option<gpui::Rgba> {
    match health {
        Health::Low => Some(theme.colors.error),
        Health::Fair => None,
        Health::Good => Some(theme.colors.success),
    }
}

/// One span in words: "Episode 4", "Episodes 1–12", with its season
/// first when it is not the page's entry's, or `always`: "Season 2 ·
/// Episode 1".
fn span_text(span: &Span<RemoteId>, on: &Episodes, always: bool, cx: &App) -> String {
    let season = span.season.filter(|_| always || span.entry != on.target.id);
    numbers_text(season, Some(span.episodes), cx)
}

/// A season and episodes in words; "No episode number" with neither.
fn numbers_text(season: Option<Season>, episodes: Option<EpisodeRange>, cx: &App) -> String {
    let mut a = FluentArgs::new();
    if let Some(s) = season {
        a.set("season", s.get());
    }
    let key = match (season, episodes) {
        (_, Some(r)) if r.is_single() => {
            a.set("number", r.start().to_string());
            if season.is_some() {
                "find-ep-season-episode"
            } else {
                "find-ep-episode"
            }
        }
        (_, Some(r)) => {
            a.set("from", r.start().to_string());
            a.set("to", r.end().to_string());
            if season.is_some() {
                "find-ep-season-episodes"
            } else {
                "find-ep-episodes"
            }
        }
        (Some(_), None) => "find-ep-season",
        (None, None) => "find-ep-no-number",
    };
    cx.t_args(key, &a).to_string()
}

/// What a reading covers, in words: its spans joined, or its extra's
/// kind and numbers ("OVA 2", "Film"). The season is named off the
/// page's entry only.
#[must_use]
pub fn coverage_text(coverage: &Coverage<RemoteId>, on: &Episodes, cx: &App) -> SharedString {
    reading_text(coverage, on, false, cx)
}

/// [`coverage_text`], naming the season of every span when `always`:
/// the readings of an ambiguous release, told apart by it.
fn reading_text(
    coverage: &Coverage<RemoteId>,
    on: &Episodes,
    always: bool,
    cx: &App,
) -> SharedString {
    match coverage {
        Coverage::Episodes(spans) if !spans.is_empty() => spans
            .iter()
            .map(|s| span_text(s, on, always, cx))
            .collect::<Vec<_>>()
            .join(", ")
            .into(),
        Coverage::Episodes(_) => cx.t("find-ep-no-number"),
        Coverage::Extra(e) => {
            let kind = match e.kind {
                ExtraKind::Special => "find-ep-special",
                ExtraKind::Ova => "find-ep-ova",
                ExtraKind::Movie => "find-ep-movie",
                ExtraKind::Recap => "find-ep-recap",
                // Numbered beside the regular episodes: "Episode 12.5".
                ExtraKind::Interstitial | ExtraKind::Prologue => {
                    return numbers_text(None, e.episodes, cx).into();
                }
            };
            let name = cx.t(kind);
            match e.episodes {
                Some(r) if r.is_single() => format!("{name} {}", r.start()).into(),
                Some(r) => format!("{name} {}–{}", r.start(), r.end()).into(),
                None => name,
            }
        }
    }
}

/// What a group covers, in words.
#[must_use]
pub fn covers_text(covers: &Covers, on: &Episodes, cx: &App) -> SharedString {
    match covers {
        Covers::Placed(c) => coverage_text(c, on, cx),
        Covers::Raw { season, episodes } => numbers_text(*season, *episodes, cx).into(),
    }
}

/// A group's title: what it covers, with its season when it is a batch
/// whose reading has one ("Season 1 · Episodes 1–4").
#[must_use]
pub fn group_text(group: &EpisodeGroup, on: &Episodes, cx: &App) -> SharedString {
    match &group.covers {
        Covers::Placed(c) if group.batch => reading_text(c, on, true, cx),
        covers => covers_text(covers, on, cx),
    }
}

/// "N releases", on a group's chip.
fn releases_label(count: usize, cx: &App) -> SharedString {
    let mut a = FluentArgs::new();
    a.set("count", count);
    cx.t_args("find-releases", &a)
}

/// The badge of what the user has of a group; none when there is
/// nothing to compare.
fn coverage_badge(tag: CoverageTag, cx: &App) -> Option<(SharedString, gpui::Rgba)> {
    let c = Theme::get(cx).colors;
    Some(match tag {
        CoverageTag::New => (cx.t("find-new"), c.success),
        CoverageTag::OnDiskOf { have, total } => {
            let mut a = FluentArgs::new();
            a.set("owned", have);
            a.set("total", total);
            (cx.t_args("find-partly-new", &a), c.accent)
        }
        CoverageTag::OnDisk => (cx.t("find-owned"), c.text_muted),
        CoverageTag::Watched => (cx.t("find-ep-watched"), c.text_muted),
        CoverageTag::Watching(p) => {
            let mut a = FluentArgs::new();
            a.set("time", clock(p.position()));
            (cx.t_args("find-ep-watching", &a), c.accent)
        }
        CoverageTag::Unknown => return None,
    })
}

/// How sure an episode match is, when it is not exact.
fn confidence_badge(confidence: Confidence, cx: &App) -> Option<SharedString> {
    match confidence {
        Confidence::Exact | Confidence::NoMatch => None,
        Confidence::Likely => Some(cx.t("find-ep-likely")),
        Confidence::Ambiguous => Some(cx.t("find-ep-ambiguous")),
    }
}

/// A time into an episode: "12:40", "1:02:05".
#[must_use]
pub fn clock(at: Duration) -> String {
    let s = at.as_secs();
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// A tag of a row's tag line.
struct RowTag {
    text: SharedString,
    color: gpui::Rgba,
    /// Names it for tests.
    selector: Option<String>,
}

impl RowTag {
    fn new(text: SharedString, color: gpui::Rgba, selector: Option<String>) -> Self {
        Self {
            text,
            color,
            selector,
        }
    }
}

/// A row's tags on a line of their own, wrapping, never cut; none when
/// there is no tag. `selector` names the line for tests.
fn tag_line(tags: Vec<RowTag>, selector: String, cx: &App) -> Option<gpui::Div> {
    if tags.is_empty() {
        return None;
    }
    Some(
        div()
            .debug_selector(move || selector)
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(LINE_GAP))
            .children(tags.into_iter().map(|t| {
                let chip = tag(t.text, t.color, cx);
                match t.selector {
                    Some(sel) => chip.debug_selector(move || sel),
                    None => chip,
                }
            })),
    )
}

/// Each feed of a search as a chip on one wrapping line: its name and
/// how many items it returned, dimmed when none, or why it failed;
/// "Searching…" until they are listed.
fn feed_chips(feeds: Option<&[FeedRow]>, cx: &App) -> Vec<AnyElement> {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let Some(rows) = feeds else {
        return vec![
            div()
                .debug_selector(|| "find-listing".into())
                .text_size(theme.text.small)
                .text_color(c.text_muted)
                .child(cx.t("find-searching"))
                .into_any_element(),
        ];
    };
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            let name = SharedString::from(domain::text::single_line(&row.name));
            let chip = div()
                .id(("find-ep-feed", i))
                .debug_selector(move || format!("find-feed-{i}"))
                .flex()
                .flex_none()
                .max_w_full()
                .min_w_0()
                .items_center()
                .gap(theme.spacing.xs)
                .px(theme.spacing.sm)
                .py(theme.spacing.xxs)
                .rounded(theme.radii.sm)
                .bg(c.surface_raised)
                .text_size(theme.text.small)
                .line_height(relative(theme.line.control));
            let name_el = |color| {
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(theme.weights.semibold)
                    .text_color(color)
                    .child(name.clone())
            };
            match &row.state {
                FeedState::Searching => chip
                    .child(name_el(c.text))
                    .child(div().text_color(c.text_muted).child(cx.t("find-searching")))
                    .into_any_element(),
                FeedState::Done(n) => {
                    let mut a = FluentArgs::new();
                    a.set("count", *n);
                    let none = *n == 0;
                    let left = row.left_out;
                    let mut label = format!("{name}: {}", cx.t_args("find-feed-found", &a));
                    let badge = left.any().then(|| {
                        let (short, why) = left_out_text(left, cx);
                        label = format!("{label}, {short} ({why})");
                        div()
                            .id(("find-ep-feed-left", i))
                            .debug_selector(move || format!("find-feed-left-out-{i}"))
                            .flex_none()
                            .text_color(c.text_muted)
                            .tooltip(tooltip(why))
                            .child(format!("· {short}"))
                    });
                    chip.role(gpui::Role::Label)
                        .aria_label(label)
                        .child(name_el(if none { c.text_muted } else { c.text }))
                        .child(
                            div()
                                .when(none, |d| {
                                    d.debug_selector(move || format!("find-feed-none-{i}"))
                                })
                                .flex_none()
                                .font_weight(theme.weights.bold)
                                .text_color(if none { c.text_muted } else { c.text_sub })
                                .child(n.to_string()),
                        )
                        .children(badge)
                        .into_any_element()
                }
                FeedState::Failed(why) => chip
                    .debug_selector(move || format!("find-feed-error-{i}"))
                    .bg(c.error_fill)
                    .text_color(c.error)
                    .child(icon(Icon::Alert, 14.0, c.error))
                    .child(name_el(c.error))
                    .child(div().min_w_0().truncate().child(failure_text(why, cx)))
                    .into_any_element(),
            }
        })
        .collect()
}

/// What a feed's answer left out, in words: the badge ("12 filtered",
/// "12+ filtered" when the item cap was reached) and its tooltip, each
/// reason with its count, the ones with none left out.
#[must_use]
pub fn left_out_text(left: LeftOut, cx: &App) -> (SharedString, SharedString) {
    let count = |key: &str, n: usize| {
        let mut a = FluentArgs::new();
        a.set("count", n);
        cx.t_args(key, &a).to_string()
    };
    let short = count(
        if left.capped {
            "find-feed-left-out-capped"
        } else {
            "find-feed-left-out"
        },
        left.total(),
    );
    let mut why: Vec<String> = [
        ("find-feed-left-query", left.query),
        ("find-feed-left-links", left.links),
        ("find-feed-left-unreadable", left.unreadable),
    ]
    .into_iter()
    .filter(|&(_, n)| n > 0)
    .map(|(key, n)| count(key, n))
    .collect();
    if left.capped {
        why.push(cx.t("find-feed-left-capped").to_string());
    }
    (short.into(), why.join(" · ").into())
}

/// A tag's chip text: "1080p", "HEVC", "10-bit", "BD", "Audio JP",
/// "Dub ES Latino", "Sub EN".
#[must_use]
pub fn tag_text(t: Tag, cx: &App) -> SharedString {
    let lang = |key: &str, l: Lang| {
        let mut a = FluentArgs::new();
        a.set("lang", lang_text(l, cx).to_string());
        cx.t_args(key, &a)
    };
    match t {
        Tag::Resolution(r) => resolution_text(r).into(),
        Tag::Codec(v) => codec_text(v).into(),
        Tag::BitDepth(b) => match b {
            BitDepth::Eight => "8-bit",
            BitDepth::Ten => "10-bit",
            BitDepth::Twelve => "12-bit",
        }
        .into(),
        Tag::Source(s) => match s {
            Source::Tv => "TV",
            Source::Web => "WEB",
            Source::Bd => "BD",
            Source::Dvd => "DVD",
        }
        .into(),
        Tag::DualAudio => cx.t("find-tag-dual-audio"),
        Tag::MultiAudio => cx.t("find-tag-multi-audio"),
        Tag::Audio(l) if t.is_dub() => lang("find-tag-dub", l),
        Tag::Audio(l) => lang("find-tag-audio", l),
        Tag::Subtitles(l) => lang("find-tag-sub", l),
        Tag::MultiSubs => cx.t("find-tag-multi-subs"),
        Tag::Raw => cx.t("find-lang-raw"),
        Tag::Language(l) => lang_text(l, cx),
    }
}

/// A resolution as names write it: "1080p".
fn resolution_text(r: Resolution) -> String {
    format!("{}p", r.height())
}

fn codec_text(v: VideoCodec) -> &'static str {
    match v {
        VideoCodec::H264 => "H.264",
        VideoCodec::H265 => "HEVC",
        VideoCodec::Av1 => "AV1",
        VideoCodec::Vp9 => "VP9",
        VideoCodec::Mpeg2 => "MPEG-2",
        VideoCodec::Mpeg4 => "MPEG-4",
    }
}

/// A language with its variant: "EN", "ES Latino", "PT BR".
#[must_use]
pub fn lang_text(l: Lang, cx: &App) -> SharedString {
    let base = super::find_volumes::language_text(l.language, cx);
    match l.variant {
        None => base,
        Some(v) => {
            let variant = cx.t(match v {
                Variant::Castellano => "find-variant-castellano",
                Variant::Latino => "find-variant-latino",
                Variant::Brazilian => "find-variant-brazilian",
            });
            format!("{base} {variant}").into()
        }
    }
}

impl Render for FindEpisodes {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frames += 1;
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let viewport = window.viewport_size();
        let pad = theme.layout.page_pad.0;
        let width = dialog_width(viewport.width, pad, PANEL_MAX);
        let tall = (viewport.height - pad * 2.0).max(px(240.0));
        let list_w = width - px(SIDE * 2.0);
        self.narrow = list_w < px(NARROW_BELOW);
        let status = self.status(cx);
        if self.measured != Some((self.generation, list_w)) {
            self.row_h = self.measure(list_w, window, cx);
            self.measured = Some((self.generation, list_w));
        }
        self.follow(window);
        let count = self.rows().len();
        let now = SystemTime::now();
        let list = uniform_list(
            "find-ep-rows",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range.map(|ix| this.row(ix, now, cx)).collect()
            }),
        )
        .track_scroll(&self.list)
        .size_full();
        #[expect(clippy::cast_precision_loss, reason = "a height in pixels")]
        let full = px(self.row_h * count as f32);
        let body = div()
            .id("find-ep-body")
            .debug_selector(|| "find-ep-body".into())
            .flex_shrink_1()
            .min_h_0()
            .h(full)
            .px(px(SIDE))
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, _: &FocusNext, window, cx| this.step(true, window, cx)))
            .on_action(
                cx.listener(|this, _: &FocusPrevious, window, cx| this.step(false, window, cx)),
            )
            .child(scrollbar::scrollbar(
                "find-ep-rows",
                self.smooth.handle(),
                smooth_scroll(&self.smooth, list),
            ));
        super::focus_trap(div().id("find-episodes"), &self.trap)
            .debug_selector(|| "find-episodes".into())
            .key_context("FindEpisodes")
            .on_key_down(cx.listener(Self::key_down))
            .w(width)
            .max_h(tall)
            .flex()
            .flex_col()
            .gap(px(18.0))
            .py(px(SIDE))
            .rounded(theme.radii.xl)
            .bg(c.surface)
            .border_1()
            .border_color(c.border_strong)
            .shadow(theme.shadows.dialog.clone())
            .overflow_hidden()
            .occlude()
            .child(self.header(cx))
            .child(self.query_row(cx))
            .child(
                div()
                    .flex_none()
                    .px(px(SIDE))
                    .flex()
                    .flex_col()
                    .gap(theme.spacing.md)
                    .children(status),
            )
            .when(count > 0, |d| d.child(body))
    }
}

/// The message key, and the badge's test selector, for why one-click
/// Play opened the list; none for "Always let me choose", which asked
/// for it.
fn why_key(why: NeedsChoice) -> Option<&'static str> {
    Some(match why {
        NeedsChoice::AlwaysChoose => return None,
        NeedsChoice::NoRelease => "find-ep-why-no-release",
        NeedsChoice::WeakTitle => "find-ep-why-weak-title",
        NeedsChoice::NotExact => "find-ep-why-not-exact",
        NeedsChoice::NotRegular => "find-ep-why-not-regular",
        NeedsChoice::NotPlayable => "find-ep-why-not-playable",
        NeedsChoice::FewSeeders => "find-ep-why-few-seeders",
        NeedsChoice::NoLanguage => "find-ep-why-no-language",
    })
}

/// The badge's words for why one-click Play opened the list, if any.
#[must_use]
pub fn why_text(why: NeedsChoice, cx: &App) -> Option<SharedString> {
    why_key(why).map(|key| cx.t(key))
}
