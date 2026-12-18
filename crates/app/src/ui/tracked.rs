// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a page knows of a work from the tracker: its page, read once per
//! session, and the sections under it ([`work_details`](super::work_details)),
//! read only after the page arrived and only while the page is shown.
//! Each work's sections are kept in memory under the session they were
//! read with, so coming back to a work or a tab draws at once.
//!
//! What the last run kept on disk ([`Catalog::peek_details`] and its
//! kin) is drawn at once, before the read; the read then replaces it
//! only if the tracker's answer differs. The kept page has no list
//! entry, so the user's entry comes from the lists already synced. When
//! the next episode airs, the page and its episodes are read again.
//!
//! Both the tracker's own work page ([`RemoteWorkView`](super::remote_work::RemoteWorkView))
//! and the page of a work in the user's lists ([`WorkView`](super::work::WorkView))
//! keep one, and draw it with the same components. Everything here
//! reads: nothing writes to the tracker.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    rc::Rc,
    sync::Arc,
};

use gpui::{Context, Entity, EventEmitter, FocusHandle, Pixels, ScrollHandle, Task, Window};
use tracker::{Error, MediaDetails, MediaKind as RemoteKind, sync::WorkKey as RemoteKey};

use super::{
    Navigate,
    remote_work::{Failure, PageState},
    work_details::{self as details, Load, Part, Sections, Tab},
};
use crate::services::{
    Services,
    catalog::{Catalog, ReadTag},
    catalog_cache::{
        Kept,
        ttl::{AIRED_GRACE, AIRED_RECHECK},
    },
};

/// Most works whose sections are kept.
const KEPT_WORKS: usize = 16;

/// Reads again, a little further apart each time, while the tracker
/// still names an episode whose time has passed as the next: 5, 10, 20
/// and 40 minutes after it.
const MAX_AIRED_RETRIES: u32 = 4;

/// Seconds after a failure that could pass (offline, a read that did not
/// finish) before showing the page again reads it again.
const RETRY_AFTER: u64 = 30;

/// A view that keeps a [`Tracked`] and draws its sections.
pub trait TrackedHost: EventEmitter<Navigate> + Sized + 'static {
    /// Its tracker part.
    fn tracked(&mut self) -> &mut Tracked;

    /// Something the tracker part shows has just changed, before the view
    /// is notified: the section `part`, or the page itself (`None`).
    fn tracked_changed(&mut self, _part: Option<Part>, _cx: &mut Context<Self>) {}
}

/// The tracker part of a page: the work's page and its sections.
#[allow(clippy::struct_excessive_bools)] // Separate switches of what the page shows.
pub struct Tracked {
    services: Entity<Services>,
    key: Option<RemoteKey>,
    state: PageState,
    /// The session's tag when the page was read: a page read under one
    /// policy or account is not shown under another.
    loaded: Option<ReadTag>,
    load: Option<Task<()>>,
    /// When the page last failed to be read.
    failed_at: Option<u64>,
    /// The tab under the header.
    tab: Tab,
    /// Whether spoiler tags are shown.
    spoilers: bool,
    /// Whether the whole synopsis is shown.
    synopsis_open: bool,
    /// Whether the last synopsis measured runs past its lines, with the
    /// width and text it was measured at.
    synopsis_fit: RefCell<Option<(SynopsisFit, bool)>>,
    /// Episode or chapter rows drawn.
    rows: usize,
    /// Rows drawn above the window around the next episode.
    earlier: usize,
    /// Whether to bring the next episode into view on the next frame.
    reveal: Rc<Cell<bool>>,
    /// Where the last frame painted the episode rows; and where they
    /// should be once rows are added above.
    rows_painted: Rc<Cell<Option<RowsAt>>>,
    rows_held: Rc<Cell<Option<RowsAt>>>,
    /// How far frames had to move the rows after rows were added above,
    /// for tests: the click should already have put them in place.
    rows_corrected: Rc<Cell<f32>>,
    /// The focus of a row, and which row holds it: once nothing above is
    /// left to show, the first row in view takes it from the button.
    row_focus: FocusHandle,
    focus_at: Option<usize>,
    /// Whether the page is on screen: sections are read only then.
    visible: bool,
    /// Whether the page shows an anime's airing schedule.
    episodes_wanted: bool,
    /// The tab a work opens on.
    first_tab: Tab,
    /// The sections read so far, per work, under [`Self::sections_tag`].
    sections: HashMap<RemoteKey, Sections>,
    /// The works in [`Self::sections`], most recently opened last.
    recent: VecDeque<RemoteKey>,
    /// The session the kept sections were read under.
    sections_tag: Option<ReadTag>,
    /// The section reads under way, for the open work.
    reads: Vec<Task<()>>,
    /// Reads the page again when its next episode airs.
    airing_timer: Option<Task<()>>,
    /// Reads again since the next episode's time passed with the tracker
    /// still naming it, at most [`MAX_AIRED_RETRIES`].
    aired_retries: u32,
    /// Now, for tests; the clock otherwise.
    now: Option<u64>,
}

/// Where a frame painted the episode rows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowsAt {
    /// The first row drawn.
    pub from: usize,
    /// The top of the rows, on screen.
    pub top: f32,
    /// The scroll offset then.
    pub offset: f32,
}

/// What a synopsis was measured at: a change to any of them may wrap it
/// to another number of lines.
#[derive(PartialEq)]
struct SynopsisFit {
    width: Pixels,
    font: gpui::SharedString,
    size: Pixels,
    text: String,
}

impl Tracked {
    /// Nothing open, reading through `services`' catalogue.
    #[must_use]
    pub fn new(services: Entity<Services>, cx: &mut gpui::App) -> Self {
        Self {
            services,
            key: None,
            state: PageState::Idle,
            loaded: None,
            load: None,
            failed_at: None,
            tab: Tab::Overview,
            spoilers: false,
            synopsis_open: false,
            synopsis_fit: RefCell::new(None),
            rows: details::ROWS_STEP,
            earlier: 0,
            reveal: Rc::default(),
            rows_painted: Rc::default(),
            rows_held: Rc::default(),
            rows_corrected: Rc::default(),
            row_focus: cx.focus_handle(),
            focus_at: None,
            visible: true,
            episodes_wanted: true,
            first_tab: Tab::Overview,
            sections: HashMap::new(),
            recent: VecDeque::new(),
            sections_tag: None,
            reads: Vec::new(),
            airing_timer: None,
            aired_retries: 0,
            now: None,
        }
    }

    /// The work open.
    #[must_use]
    pub fn key(&self) -> Option<RemoteKey> {
        self.key
    }

    /// The work's page, as read so far.
    #[must_use]
    pub fn state(&self) -> &PageState {
        &self.state
    }

    /// The work's page, once it arrived.
    #[must_use]
    pub fn details(&self) -> Option<&MediaDetails> {
        match &self.state {
            PageState::Ready(d) => Some(d),
            _ => None,
        }
    }

    /// The tab shown.
    #[must_use]
    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// Whether spoiler tags are shown.
    #[must_use]
    pub fn spoilers(&self) -> bool {
        self.spoilers
    }

    /// Episode or chapter rows drawn.
    #[must_use]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Rows drawn above the window around the next episode.
    #[must_use]
    pub fn earlier(&self) -> usize {
        self.earlier
    }

    /// Where the last frame painted the episode rows, and from which.
    #[must_use]
    pub fn rows_painted(&self) -> Rc<Cell<Option<RowsAt>>> {
        Rc::clone(&self.rows_painted)
    }

    /// Where the rows should be after rows were added above, until the
    /// next frame checks them there.
    #[must_use]
    pub fn rows_held(&self) -> Rc<Cell<Option<RowsAt>>> {
        Rc::clone(&self.rows_held)
    }

    /// How far frames had to move the rows after rows were added above.
    #[must_use]
    pub fn rows_corrected(&self) -> Rc<Cell<f32>> {
        Rc::clone(&self.rows_corrected)
    }

    /// The focus an episode row takes from "Show earlier".
    #[must_use]
    pub fn row_focus(&self) -> FocusHandle {
        self.row_focus.clone()
    }

    /// Which row, counted from the first, holds [`Self::row_focus`].
    #[must_use]
    pub fn focus_at(&self) -> Option<usize> {
        self.focus_at
    }

    /// Whether to bring the next episode into view on the next frame;
    /// the list clears it once it has.
    #[must_use]
    pub fn reveal(&self) -> Rc<Cell<bool>> {
        Rc::clone(&self.reveal)
    }

    /// The sections of the open work, as read so far.
    #[must_use]
    pub fn sections(&self) -> Option<&Sections> {
        self.sections.get(self.key.as_ref()?)
    }

    /// Now, in seconds since the Unix epoch.
    #[must_use]
    pub fn now(&self) -> u64 {
        self.now.unwrap_or_else(details::unix_now)
    }

    /// Sets the clock the sections read, for tests.
    #[cfg(test)]
    pub(crate) fn set_now(&mut self, now: u64) {
        self.now = Some(now);
    }

    /// The work's page, to change in tests.
    #[cfg(test)]
    pub(crate) fn state_mut(&mut self) -> &mut PageState {
        &mut self.state
    }

    /// Opens `key`, as the user does by going to its page: reads its page
    /// unless it is already shown, or failed in a way reading again would
    /// not change (until the session does), or failed only just now.
    /// Returns whether it is another work than the one open.
    pub fn open<V: TrackedHost>(&mut self, key: RemoteKey, cx: &mut Context<V>) -> bool {
        let other = self.key != Some(key);
        if other {
            self.stop_reads();
            self.aired_retries = 0;
            self.tab = self.first_tab;
            self.spoilers = false;
            self.synopsis_open = false;
            self.rows = details::ROWS_STEP;
            self.earlier = 0;
            self.focus_at = None;
            self.reveal.set(self.tab == Tab::Episodes);
        }
        if other || self.stale(cx) || self.state == PageState::Idle || self.may_retry() {
            self.key = Some(key);
            self.load(cx);
        } else {
            self.ensure_sections(cx);
        }
        other
    }

    /// Follows `key` when the lists or the library changed: opens it if
    /// it is another work, reads it again under a new session, and
    /// otherwise never asks the tracker for a page that failed.
    pub fn follow<V: TrackedHost>(&mut self, key: RemoteKey, cx: &mut Context<V>) {
        if self.key != Some(key) || self.state == PageState::Idle {
            self.open(key, cx);
        } else if self.stale(cx) {
            self.load(cx);
        } else {
            self.ensure_sections(cx);
        }
    }

    /// Whether the page failed in a way that may pass, long enough ago
    /// to try again.
    fn may_retry(&self) -> bool {
        let PageState::Failed(why) = self.state else {
            return false;
        };
        matches!(why, Failure::Offline | Failure::Other)
            && self
                .failed_at
                .is_none_or(|at| self.now() >= at.saturating_add(RETRY_AFTER))
    }

    /// Closes the work open, if any: the page has nothing of the tracker
    /// to show. The sections read are kept.
    pub fn close(&mut self) {
        self.stop_reads();
        self.airing_timer = None;
        self.load = None;
        self.key = None;
        self.state = PageState::Idle;
        self.loaded = None;
        self.tab = Tab::Overview;
    }

    /// Reads the page again if it was read under another session than
    /// the one now; returns whether it did.
    pub fn reload_if_stale<V: TrackedHost>(&mut self, cx: &mut Context<V>) -> bool {
        if self.key.is_some() && self.stale(cx) {
            self.load(cx);
            true
        } else {
            false
        }
    }

    /// Tells the part whether its page is on screen. Hidden, it stops its
    /// section reads; shown again, it reads what it still lacks.
    pub fn set_visible<V: TrackedHost>(&mut self, visible: bool, cx: &mut Context<V>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if visible {
            if self.key.is_some() && self.may_retry() {
                self.load(cx);
            }
            self.ensure_sections(cx);
            cx.notify();
        } else {
            self.stop_reads();
        }
    }

    /// Says whether the page shows an anime's airing schedule on its
    /// Episodes tab: not when it lists the episodes on disk.
    pub fn want_episodes(&mut self, wanted: bool) {
        self.episodes_wanted = wanted;
    }

    /// Sets the tab the next work opened opens on.
    pub fn set_first_tab(&mut self, tab: Tab) {
        self.first_tab = tab;
    }

    /// Whether its page is on screen.
    #[must_use]
    pub fn visible(&self) -> bool {
        self.visible
    }

    /// Drops the section reads under way; they are asked for again next
    /// time.
    fn stop_reads(&mut self) {
        self.reads.clear();
        for s in self.sections.values_mut() {
            s.forget_pending();
        }
    }

    /// Shows `tab`, reading what it needs.
    pub fn pick_tab<V: TrackedHost>(&mut self, tab: Tab, cx: &mut Context<V>) {
        if self.tab != tab {
            self.tab = tab;
            self.rows = details::ROWS_STEP;
            self.earlier = 0;
            self.focus_at = None;
            self.reveal.set(tab == Tab::Episodes);
            self.ensure_sections(cx);
            cx.notify();
        }
    }

    /// Shows or hides the spoiler tags.
    pub fn toggle_spoilers<V: TrackedHost>(&mut self, cx: &mut Context<V>) {
        self.spoilers = !self.spoilers;
        cx.notify();
    }

    /// Whether the whole synopsis is shown.
    #[must_use]
    pub fn synopsis_open(&self) -> bool {
        self.synopsis_open
    }

    /// Shows the whole synopsis, or cuts it short again.
    pub fn toggle_synopsis<V: TrackedHost>(&mut self, cx: &mut Context<V>) {
        self.synopsis_open = !self.synopsis_open;
        cx.notify();
    }

    /// Shows the whole synopsis, for tests.
    #[cfg(test)]
    pub(crate) fn open_synopsis(&mut self) {
        self.synopsis_open = true;
    }

    /// Whether `text` runs past the synopsis' lines at `width`; measured
    /// again only when either changed.
    #[must_use]
    pub fn synopsis_long(
        &self,
        text: &str,
        width: Pixels,
        window: &Window,
        theme: &crate::theme::Theme,
    ) -> bool {
        let fit = SynopsisFit {
            width,
            font: theme.font_family.clone(),
            size: theme.text.body,
            text: text.to_owned(),
        };
        if let Some((key, long)) = &*self.synopsis_fit.borrow()
            && *key == fit
        {
            return *long;
        }
        let long = details::synopsis_lines(text, width, window, theme) > details::SYNOPSIS_LINES;
        *self.synopsis_fit.borrow_mut() = Some((fit, long));
        long
    }

    /// Draws more episode or chapter rows above those drawn.
    pub fn earlier_rows<V: TrackedHost>(&mut self, scroll: &ScrollHandle, cx: &mut Context<V>) {
        // The rows on screen stay where they are: the rows added are all
        // one height, so the scroll moves by theirs now, before the next
        // frame places anything.
        let last = self
            .rows_painted
            .get()
            .is_none_or(|at| at.from <= details::ROWS_STEP);
        if last {
            // The button goes: focus goes to the first row in view, which
            // stays where it is, rather than nowhere.
            self.focus_at = Some(self.rows_painted.get().map_or(0, |at| {
                let above = (scroll.bounds().top().as_f32() - at.top) / details::ROW_PITCH;
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "clamped to a small count of rows first"
                )]
                let skip = above.ceil().clamp(0.0, 1e6) as usize;
                at.from + skip
            }));
        }
        if let Some(at) = self.rows_painted.get() {
            let added = at.from - at.from.saturating_sub(details::ROWS_STEP);
            #[expect(clippy::cast_precision_loss, reason = "row counts are small")]
            let dy = added as f32 * details::ROW_PITCH;
            let offset = scroll.offset();
            scroll.set_offset(gpui::point(offset.x, offset.y - gpui::px(dy)));
            self.rows_held.set(Some(RowsAt {
                from: at.from - added,
                top: at.top - dy,
                offset: at.offset - dy,
            }));
        }
        self.earlier = self.earlier.saturating_add(details::ROWS_STEP);
        cx.notify();
    }

    /// Draws more episode or chapter rows.
    pub fn more_rows<V: TrackedHost>(&mut self, cx: &mut Context<V>) {
        self.rows = self.rows.saturating_add(details::ROWS_STEP);
        cx.notify();
    }

    /// Reads a failed section again.
    pub fn retry<V: TrackedHost>(&mut self, part: Part, cx: &mut Context<V>) {
        let Some(s) = self.key.and_then(|k| self.sections.get_mut(&k)) else {
            return;
        };
        match part {
            Part::Facts => s.facts = Load::Idle,
            Part::Episodes => s.episodes = Load::Idle,
            Part::Characters => s.characters.state = Load::Idle,
            Part::Staff => s.staff.state = Load::Idle,
        }
        match part {
            // A later page that failed: read it again.
            Part::Characters if !s.characters.items.is_empty() => self.more(part, cx),
            Part::Staff if !s.staff.items.is_empty() => self.more(part, cx),
            _ => self.ensure_sections(cx),
        }
        cx.notify();
    }

    /// Reads the next page of the characters or the staff.
    pub fn more<V: TrackedHost>(&mut self, part: Part, cx: &mut Context<V>) {
        let Some(key) = self.key else { return };
        let Some(s) = self.sections.get(&key) else {
            return;
        };
        let list_page = |next: Option<u32>, empty: bool, loading: bool| {
            (!loading).then(|| next.or(empty.then_some(1))).flatten()
        };
        let page = match part {
            Part::Characters => list_page(
                s.characters.next,
                s.characters.items.is_empty(),
                s.characters.state == Load::Loading,
            ),
            Part::Staff => list_page(
                s.staff.next,
                s.staff.items.is_empty(),
                s.staff.state == Load::Loading,
            ),
            Part::Facts | Part::Episodes => None,
        };
        if let Some(page) = page {
            self.read_credits(key, part, page, cx);
            cx.notify();
        }
    }

    /// The work's page arrived under `tag`: keeps the sections read
    /// under it, forgets those of another session, and reads the rest.
    fn details_ready<V: TrackedHost>(&mut self, tag: ReadTag, cx: &mut Context<V>) {
        if self.sections_tag != Some(tag) {
            self.sections.clear();
            self.recent.clear();
            self.reads.clear();
            self.sections_tag = Some(tag);
        }
        self.ensure_sections(cx);
    }

    /// Starts the reads the open work's page lacks for what it shows.
    fn ensure_sections<V: TrackedHost>(&mut self, cx: &mut Context<V>) {
        let PageState::Ready(d) = &self.state else {
            return;
        };
        let Some(key) = self.key else { return };
        if !self.visible || self.sections_tag.is_none() {
            return;
        }
        let anime = d.card.media.kind == RemoteKind::Anime;
        if !self.sections.contains_key(&key) {
            if self.recent.len() >= KEPT_WORKS
                && let Some(old) = self.recent.pop_front()
            {
                self.sections.remove(&old);
            }
            self.sections.insert(key, Sections::default());
        }
        self.recent.retain(|k| *k != key);
        self.recent.push_back(key);
        let Some(s) = self.sections.get(&key) else {
            return;
        };
        let facts = s.facts == Load::Idle;
        let characters = s.characters.state == Load::Idle && s.characters.items.is_empty();
        let staff = s.staff.state == Load::Idle && s.staff.items.is_empty();
        let episodes =
            anime && self.episodes_wanted && self.tab == Tab::Episodes && s.episodes == Load::Idle;
        if facts {
            self.read_part(
                key,
                Part::Facts,
                move |c: &Catalog| c.peek_facts(key),
                move |c: &Catalog| c.facts_tagged(key),
                |s| s.facts = Load::Loading,
                |s, r| s.facts = r.map_or_else(Load::Failed, |f| Load::Ready(Arc::new(f))),
                cx,
            );
        }
        if characters {
            self.read_credits(key, Part::Characters, 1, cx);
        }
        if staff {
            self.read_credits(key, Part::Staff, 1, cx);
        }
        if episodes {
            self.read_part(
                key,
                Part::Episodes,
                move |c: &Catalog| c.peek_episodes(key),
                move |c: &Catalog| c.episodes_tagged(key),
                |s| s.episodes = Load::Loading,
                |s, r| s.episodes = r.map_or_else(Load::Failed, |e| Load::Ready(Arc::new(e))),
                cx,
            );
        }
    }

    fn read_credits<V: TrackedHost>(
        &mut self,
        key: RemoteKey,
        part: Part,
        page: u32,
        cx: &mut Context<V>,
    ) {
        let at = tracker::PageRequest {
            page,
            per_page: details::CREDITS_PER_PAGE,
        };
        if part == Part::Staff {
            self.read_part(
                key,
                part,
                move |c: &Catalog| c.peek_staff(key, at),
                move |c: &Catalog| c.staff_tagged(key, at),
                |s| s.staff.state = Load::Loading,
                |s, r| fill(&mut s.staff, r),
                cx,
            );
        } else {
            self.read_part(
                key,
                part,
                move |c: &Catalog| c.peek_characters(key, at),
                move |c: &Catalog| c.characters_tagged(key, at),
                |s| s.characters.state = Load::Loading,
                |s, r| fill(&mut s.characters, r),
                cx,
            );
        }
    }

    /// Hands `apply` what the disk kept for the section (`peek`), if
    /// anything; unless that is fresh, runs `read` on the catalogue's
    /// runner and hands its answer to `apply`, if it was read under the
    /// session the kept sections were. The page is told only of a change.
    #[allow(clippy::too_many_arguments)] // One read, its peek and its two steps.
    fn read_part<V: TrackedHost, T: Send + 'static>(
        &mut self,
        key: RemoteKey,
        part: Part,
        peek: impl FnOnce(&Catalog) -> Option<Kept<T>>,
        read: impl FnOnce(&Catalog) -> (Result<T, Error>, ReadTag) + Send + 'static,
        mark: impl FnOnce(&mut Sections),
        apply: impl Fn(&mut Sections, Result<T, Failure>) + 'static,
        cx: &mut Context<V>,
    ) {
        let Some(catalog) = self.services.read(cx).catalog().cloned() else {
            return;
        };
        let Some(s) = self.sections.get_mut(&key) else {
            return;
        };
        let kept = (Some(catalog.tag()) == self.sections_tag)
            .then(|| peek(&catalog))
            .flatten();
        match kept {
            Some(k) => {
                apply(s, Ok(k.value));
                if k.fresh {
                    return;
                }
            }
            None => mark(s),
        }
        let (tx, rx) = async_channel::bounded(1);
        let reader = Arc::clone(&catalog);
        catalog.run(Box::new(move || {
            let _ = tx.send_blocking(read(&reader));
        }));
        self.reads.push(cx.spawn(async move |this, cx| {
            let got = rx.recv().await;
            let _ = this.update(cx, |v: &mut V, cx| {
                let this = v.tracked();
                let result = match got {
                    Ok((r, tag)) if Some(tag) == this.sections_tag => r.map_err(|e| {
                        tracing::info!("cannot read a section of the work's page: {e}");
                        Failure::of(&e)
                    }),
                    // Read under another session: not this page's to show.
                    Ok(_) => Err(Failure::Other),
                    Err(_) => {
                        tracing::warn!("a work page section read did not finish");
                        Err(Failure::Other)
                    }
                };
                if let Some(s) = this.sections.get_mut(&key) {
                    let before = s.clone();
                    // A failure to read again leaves what is drawn.
                    if result.is_err() && before.ready(part) {
                        return;
                    }
                    apply(s, result);
                    if *s != before {
                        v.tracked_changed(Some(part), cx);
                        cx.notify();
                    }
                }
            });
        }));
    }

    /// Whether the page was read under another session than the one now.
    fn stale(&self, cx: &gpui::App) -> bool {
        let now = self.services.read(cx).catalog().map(|c| c.tag());
        now != self.loaded
    }

    /// Reads the open work's page from the tracker.
    pub fn load<V: TrackedHost>(&mut self, cx: &mut Context<V>) {
        let Some(key) = self.key else { return };
        let Some(catalog) = self.services.read(cx).catalog().cloned() else {
            self.state = PageState::Failed(Failure::Unavailable);
            return;
        };
        // What it is read under now; the read says what it used.
        let tag = catalog.tag();
        // The page drawn stays while the read runs, if it is this work's
        // under this session; a page of another session never does.
        let showing = self.loaded == Some(tag)
            && matches!(&self.state, PageState::Ready(d) if same_work(d, key));
        self.loaded = Some(tag);
        if !showing {
            // What the last run kept, drawn at once; the read below
            // replaces it only if the tracker's answer differs.
            match catalog.peek_details(key) {
                Some(k) => {
                    let d = self.with_list_entry(k.value, tag, cx);
                    self.state = PageState::Ready(Box::new(d));
                    self.details_ready(tag, cx);
                    self.follow_airing(cx);
                }
                None => self.state = PageState::Loading,
            }
        }
        // A blocking read: on the catalogue's own runner, not GPUI's pool.
        let (tx, rx) = async_channel::bounded(1);
        let reader = Arc::clone(&catalog);
        catalog.run(Box::new(move || {
            let _ = tx.send_blocking(reader.details_tagged(key));
        }));
        self.load = Some(cx.spawn(async move |this, cx| {
            let Ok((result, tag)) = rx.recv().await else {
                // The read never ran or never answered (a thread that
                // could not start, a panic): a failure, read again on the
                // next open, not a page loading for good.
                let _ = this.update(cx, |v: &mut V, cx| {
                    let this = v.tracked();
                    if this.key == Some(key) {
                        tracing::warn!("a work page read did not finish");
                        this.state = PageState::Failed(Failure::Other);
                        this.failed_at = Some(this.now());
                        v.tracked_changed(None, cx);
                        cx.notify();
                    }
                });
                return;
            };
            let _ = this.update(cx, |v: &mut V, cx| {
                let this = v.tracked();
                if this.key != Some(key) {
                    return;
                }
                this.loaded = Some(tag);
                let state = match result {
                    Ok(details) => {
                        PageState::Ready(Box::new(this.with_list_entry(details, tag, cx)))
                    }
                    Err(e) => {
                        tracing::info!("cannot read the work's page: {e}");
                        this.failed_at = Some(this.now());
                        PageState::Failed(Failure::of(&e))
                    }
                };
                // The same page as drawn: nothing to tell.
                if state == this.state {
                    this.follow_airing(cx);
                    this.ensure_sections(cx);
                    return;
                }
                this.state = state;
                if matches!(this.state, PageState::Ready(_)) {
                    this.details_ready(tag, cx);
                    this.follow_airing(cx);
                }
                v.tracked_changed(None, cx);
                cx.notify();
            });
        }));
    }
}

/// Whether `d` is the page of `key`.
fn same_work(d: &MediaDetails, key: RemoteKey) -> bool {
    d.card.media.kind == key.kind && d.card.media.id == key.id
}

impl Tracked {
    /// `d` with the user's entry from the synced lists when it has none:
    /// a page kept on disk is kept without it. Only the lists of the
    /// account `tag` was read under.
    fn with_list_entry(&self, mut d: MediaDetails, tag: ReadTag, cx: &gpui::App) -> MediaDetails {
        if d.list_entry.is_some() || tag.viewer.is_none() {
            return d;
        }
        let remote = self.services.read(cx).remote();
        if remote.owner != tag.viewer {
            return d;
        }
        d.list_entry = remote
            .entries
            .iter()
            .find(|e| e.media.kind == d.card.media.kind && e.media.id == d.card.media.id)
            .cloned();
        d
    }

    /// Reads the page and its episodes again a minute after the next
    /// episode airs, while the page is open; and while the tracker still
    /// names it once its time passed, again after a growing wait, at
    /// most [`MAX_AIRED_RETRIES`] times.
    fn follow_airing<V: TrackedHost>(&mut self, cx: &mut Context<V>) {
        let (Some(key), Some(d)) = (self.key, self.details()) else {
            self.airing_timer = None;
            return;
        };
        let Some(next) = d.card.next_airing else {
            self.airing_timer = None;
            return;
        };
        let now = self.now();
        let due = next.airing_at.saturating_add(AIRED_GRACE.as_secs());
        let (wait, retry) = if due > now {
            self.aired_retries = 0;
            (due - now, false)
        } else if self.aired_retries < MAX_AIRED_RETRIES {
            // A second past the catalogue's own recheck, so the read asks.
            let step = AIRED_RECHECK.as_secs() << self.aired_retries;
            (step + 1, true)
        } else {
            self.airing_timer = None;
            return;
        };
        let wait = std::time::Duration::from_secs(wait);
        self.airing_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |v: &mut V, cx| {
                let this = v.tracked();
                if this.key != Some(key) {
                    return;
                }
                this.airing_timer = None;
                if retry {
                    this.aired_retries += 1;
                }
                if let Some(s) = this.sections.get_mut(&key)
                    && matches!(s.episodes, Load::Ready(_) | Load::Failed(_))
                {
                    s.episodes = Load::Idle;
                }
                this.load(cx);
            });
        }));
    }
}

/// Adds a page of credits to `list`, or marks it failed. The first page
/// starts the list again: read again, it replaces what was drawn.
fn fill<T>(list: &mut details::Paged<T>, r: Result<tracker::Credits<T>, Failure>) {
    match r {
        Ok(c) => {
            if c.page.page <= 1 {
                list.items.clear();
            }
            list.items.extend(c.page.items);
            list.total = c.total.or(list.total);
            list.next = c.page.has_next.then(|| c.page.page.saturating_add(1));
            list.state = Load::Ready(());
        }
        Err(f) => list.state = Load::Failed(f),
    }
}
