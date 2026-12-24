// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The library as the screens show it: local works and tracker entries
//! joined into [`Item`]s, and the lists, filters and order on top. Pure:
//! no I/O, no GPUI.
//!
//! A local work linked to an entry is one item. A local work with no
//! entry shows in the status its own progress implies ([`local_status`]),
//! so nothing on disk is ever hidden; an entry with no local work is
//! "tracker only".

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::SystemTime,
};

use tracker::{ListEntry, ListStatus, sync::WorkKey as RemoteKey};

use super::{
    convert,
    model::{LocalSnapshot, LocalWork, RemoteSnapshot},
};
use crate::nav::{MediaKind, WorkKey};

/// One work in the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// How to open it.
    pub key: WorkKey,
    /// Anime or manga.
    pub tab: MediaKind,
    /// Display title.
    pub title: String,
    /// Its status list.
    pub status: ListStatus,
    /// The user's own lists it is in.
    pub custom_lists: Vec<String>,
    /// Episodes watched or chapters read.
    pub progress: u32,
    /// Episodes or chapters in all, if known.
    pub total: Option<u32>,
    /// Some of it is on disk.
    pub on_disk: bool,
    /// Its entry on the tracker, if it has one.
    pub remote: Option<RemoteKey>,
    /// The tracker's entry, if any.
    pub entry: Option<ListEntry>,
    /// The local work, if any.
    pub local: Option<LocalWork>,
    /// The file whose first page is the cover.
    pub cover: Option<PathBuf>,
    /// The last change, for "last read" order.
    pub activity: Option<SystemTime>,
    /// When its newest file arrived on disk, for "recently added".
    pub added: Option<SystemTime>,
}

impl Item {
    /// The cover the tracker sent with its list entry, if any.
    #[must_use]
    pub fn list_cover(&self) -> Option<&tracker::ImageUrl> {
        self.entry.as_ref().and_then(|e| e.cover.as_ref())
    }

    /// The tracker's cover: the one sent with its list entry, else the
    /// one kept with its local work's link, so a linked work whose entry
    /// left the lists keeps it with no request for the entry.
    #[must_use]
    pub fn tracker_cover(&self) -> Option<&tracker::ImageUrl> {
        self.list_cover()
            .or_else(|| self.local.as_ref().and_then(|l| l.link_cover.as_ref()))
    }

    /// The cover's dominant colour the tracker sent with its list entry,
    /// if any: the cover's placeholder before it was ever downloaded.
    #[must_use]
    pub fn list_cover_color(&self) -> Option<tracker::Rgb> {
        self.entry.as_ref().and_then(|e| e.cover_color)
    }

    /// The banner the tracker sent with its list entry, if any.
    #[must_use]
    pub fn list_banner(&self) -> Option<&tracker::ImageUrl> {
        self.entry.as_ref().and_then(|e| e.banner.as_ref())
    }
}

/// Which list is selected.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ListSel {
    /// A status list.
    Status(ListStatus),
    /// One of the user's own lists, by name.
    Custom(String),
}

impl Default for ListSel {
    fn default() -> Self {
        Self::Status(ListStatus::Current)
    }
}

/// The filter chips.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Filter {
    /// Everything in the list.
    #[default]
    All,
    /// Works with files on disk.
    OnDisk,
    /// Works only on the tracker.
    TrackerOnly,
}

impl Filter {
    /// The chips, in display order.
    pub const ALL: [Self; 3] = [Self::All, Self::OnDisk, Self::TrackerOnly];

    fn keeps(self, item: &Item) -> bool {
        match self {
            Self::All => true,
            Self::OnDisk => item.on_disk,
            Self::TrackerOnly => !item.on_disk,
        }
    }
}

/// The status lists, in display order.
pub const STATUS_LISTS: [ListStatus; 6] = [
    ListStatus::Current,
    ListStatus::Planning,
    ListStatus::Paused,
    ListStatus::Completed,
    ListStatus::Dropped,
    ListStatus::Repeating,
];

/// The status of a local work no entry describes: completed when every
/// chapter on disk is read, current once one is, planned before that.
#[must_use]
pub fn local_status(w: &LocalWork) -> ListStatus {
    let p = &w.progress;
    if p.chapters_total > 0 && p.chapters_completed == p.chapters_total {
        ListStatus::Completed
    } else if p.chapters_completed > 0 || p.last_read.is_some() {
        ListStatus::Current
    } else {
        ListStatus::Planning
    }
}

fn entry_title(e: &ListEntry, language: tracker::TitleLanguage) -> String {
    e.media
        .title
        .preferred_in(language)
        .unwrap_or("?")
        .to_owned()
}

fn remote_key(e: &ListEntry) -> RemoteKey {
    RemoteKey {
        kind: e.media.kind,
        id: e.media.id,
    }
}

fn entry_total(e: &ListEntry) -> Option<u32> {
    match e.media.kind {
        tracker::MediaKind::Anime => e.media.episodes,
        tracker::MediaKind::Manga => e.media.chapters,
    }
}

/// Joins both snapshots into items of one tab.
#[must_use]
pub fn items(local: &LocalSnapshot, remote: &RemoteSnapshot, tab: MediaKind) -> Vec<Item> {
    let kind = convert::tab_kind(tab);
    let mut out = Vec::new();
    let mut linked = HashSet::new();
    // By id, so joining stays linear in a library of thousands. The first
    // entry for an id wins, as a search from the front would find.
    let mut by_id: HashMap<tracker::RemoteId, &ListEntry> = HashMap::new();
    for e in remote.entries.iter().filter(|e| e.media.kind == kind) {
        by_id.entry(e.media.id).or_insert(e);
    }
    for w in local
        .works
        .iter()
        .filter(|w| convert::local_tab(w.work.kind) == tab)
    {
        let remote_id = w
            .link
            .as_ref()
            .and_then(|l| convert::to_remote_id(&l.remote_id));
        let entry = remote_id.and_then(|id| by_id.get(&id).copied());
        let read = w
            .progress
            .highest_completed
            .map_or(0, domain::library::Number::floor);
        let link_status = w
            .link
            .as_ref()
            .and_then(|l| l.status)
            .map(convert::to_remote_status);
        let local_activity = w.progress.updated_at.map(convert::to_system_time);
        if let Some(id) = remote_id {
            linked.insert(id);
        }
        out.push(Item {
            key: WorkKey::Local(w.work.id),
            tab,
            title: w.work.title.clone(),
            status: entry
                .map(|e| e.status)
                .or(link_status)
                .unwrap_or_else(|| local_status(w)),
            custom_lists: entry.map_or_default(|e| e.custom_lists.clone()),
            progress: read
                .max(entry.map_or(0, |e| e.progress.count))
                .max(w.link.as_ref().and_then(|l| l.remote_progress).unwrap_or(0)),
            total: entry
                .and_then(entry_total)
                .or((w.progress.chapters_total > 0).then_some(w.progress.chapters_total)),
            on_disk: true,
            remote: remote_id.map(|id| RemoteKey { kind, id }),
            entry: entry.cloned(),
            local: Some(w.clone()),
            cover: w.cover.clone(),
            activity: local_activity.max(entry.and_then(|e| e.updated_at)),
            added: w.added.map(convert::to_system_time),
        });
    }
    for e in remote
        .entries
        .iter()
        .filter(|e| e.media.kind == kind && !linked.contains(&e.media.id))
    {
        out.push(Item {
            key: WorkKey::Remote(remote_key(e)),
            tab,
            title: entry_title(e, remote.title_language.unwrap_or_default()),
            status: e.status,
            custom_lists: e.custom_lists.clone(),
            progress: e.progress.count,
            total: entry_total(e),
            on_disk: false,
            remote: Some(remote_key(e)),
            entry: Some(e.clone()),
            local: None,
            cover: None,
            activity: e.updated_at,
            added: None,
        });
    }
    out
}

/// Whether `item` is in `list`. An entry hidden from the status lists
/// shows only in its own lists.
#[must_use]
pub fn in_list(item: &Item, list: &ListSel) -> bool {
    match list {
        ListSel::Status(s) => {
            item.status == *s
                && !item
                    .entry
                    .as_ref()
                    .is_some_and(|e| e.hidden_from_status_lists)
        }
        ListSel::Custom(name) => item.custom_lists.iter().any(|l| l == name),
    }
}

/// The items of `list` that pass `filter`, most recent activity first,
/// then by title.
#[must_use]
pub fn select<'a>(items: &'a [Item], list: &ListSel, filter: Filter) -> Vec<&'a Item> {
    select_indices(items, list, filter)
        .into_iter()
        .map(|ix| &items[ix])
        .collect()
}

/// [`select`], as indices into `items`.
#[must_use]
pub fn select_indices(items: &[Item], list: &ListSel, filter: Filter) -> Vec<usize> {
    #[cfg(test)]
    calls::count(|c| c.select += 1);
    let mut out: Vec<(usize, String)> = items
        .iter()
        .enumerate()
        .filter(|(_, i)| in_list(i, list) && filter.keeps(i))
        .map(|(ix, i)| (ix, i.title.to_lowercase()))
        .collect();
    out.sort_by(|(a, at), (b, bt)| {
        items[*b]
            .activity
            .cmp(&items[*a].activity)
            .then_with(|| at.cmp(bt))
    });
    out.into_iter().map(|(ix, _)| ix).collect()
}

/// How many items `list` holds, before filtering.
#[must_use]
pub fn count(items: &[Item], list: &ListSel) -> usize {
    items.iter().filter(|i| in_list(i, list)).count()
}

/// The item behind `key`, from both snapshots.
#[must_use]
pub fn find(local: &LocalSnapshot, remote: &RemoteSnapshot, key: WorkKey) -> Option<Item> {
    #[cfg(test)]
    calls::count(|c| c.find += 1);
    MediaKind::ALL
        .into_iter()
        .flat_map(|tab| items(local, remote, tab))
        .find(|i| i.key == key || matches!(key, WorkKey::Remote(r) if i.remote == Some(r)))
}

/// How often the costly reads ran on this thread, for the tests that
/// views do not run them on every frame.
#[cfg(test)]
pub(crate) mod calls {
    use std::cell::Cell;

    /// Calls counted so far.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct Calls {
        /// [`super::select_indices`], and so [`super::select`].
        pub(crate) select: usize,
        /// [`super::find`].
        pub(crate) find: usize,
    }

    thread_local! {
        static CALLS: Cell<Calls> = Cell::new(Calls::default());
    }

    pub(super) fn count(f: impl FnOnce(&mut Calls)) {
        CALLS.with(|c| {
            let mut v = c.get();
            f(&mut v);
            c.set(v);
        });
    }

    /// The calls so far.
    pub(crate) fn get() -> Calls {
        CALLS.with(Cell::get)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use domain::{
        ids::{FolderId, WorkId},
        library::{MediaKind as Kind, Work},
        progress::WorkProgress,
        tracker::{RemoteId, TrackerKey, TrackerLink},
    };
    use tracker::{MediaKind as RKind, fake};

    use super::*;

    pub(crate) fn work(
        id: i64,
        title: &str,
        total: u32,
        done: u32,
        link: Option<u64>,
    ) -> LocalWork {
        LocalWork {
            work: Work {
                id: WorkId::from_raw(id),
                folder: FolderId::from_raw(1),
                kind: Kind::Manga,
                title: title.into(),
                path: title.into(),
                missing_since: None,
            },
            progress: WorkProgress {
                work: WorkId::from_raw(id),
                chapters_total: total,
                chapters_completed: done,
                highest_completed: domain::library::Number::whole(done).filter(|_| done > 0),
                last_read: None,
                updated_at: None,
            },
            link: link.map(|r| TrackerLink {
                work: WorkId::from_raw(id),
                tracker: TrackerKey::new("fake").unwrap(),
                remote_id: RemoteId::new(&r.to_string()).unwrap(),
                status: None,
                score: None,
                remote_progress: None,
                synced_at: None,
            }),
            cover: None,
            link_cover: None,
            added: None,
        }
    }

    fn snapshots() -> (LocalSnapshot, RemoteSnapshot) {
        let local = LocalSnapshot {
            works: vec![
                work(1, "Lantern Atlas", 10, 3, Some(10)),
                work(2, "Salt Road", 4, 4, None),
                work(3, "Paper Kite", 2, 0, None),
            ],
        };
        let mut shelf = fake::entry(RKind::Manga, 20, "Glass Orchard", ListStatus::Current, 7);
        shelf.custom_lists = vec!["Weekend reads".into()];
        let mut hidden = fake::entry(RKind::Manga, 21, "Ember Library", ListStatus::Current, 2);
        hidden.hidden_from_status_lists = true;
        hidden.custom_lists = vec!["Weekend reads".into()];
        let remote = RemoteSnapshot {
            entries: vec![
                fake::entry(RKind::Manga, 10, "Lantern Atlas", ListStatus::Current, 5),
                shelf,
                hidden,
                fake::entry(RKind::Anime, 30, "Kite Season", ListStatus::Current, 3),
            ],
            ..RemoteSnapshot::default()
        };
        (local, remote)
    }

    fn titles(v: &[&Item]) -> Vec<String> {
        let mut t: Vec<_> = v.iter().map(|i| i.title.clone()).collect();
        t.sort();
        t
    }

    #[test]
    fn tracker_titles_follow_the_lists_title_language() {
        let mut e = fake::entry(RKind::Anime, 30, "Kaito Shizun", ListStatus::Current, 3);
        e.media.title.english = Some("Kite Season".into());
        e.media.title.native = Some("凧の季節".into());
        let title = |language| {
            let remote = RemoteSnapshot {
                entries: vec![e.clone()],
                title_language: Some(language),
                ..RemoteSnapshot::default()
            };
            items(&LocalSnapshot::default(), &remote, MediaKind::Anime)[0]
                .title
                .clone()
        };
        assert_eq!(title(tracker::TitleLanguage::English), "Kite Season");
        assert_eq!(title(tracker::TitleLanguage::Romaji), "Kaito Shizun");
        assert_eq!(title(tracker::TitleLanguage::Native), "凧の季節");
    }

    #[test]
    fn a_linked_work_is_one_item_with_the_larger_progress() {
        let (local, remote) = snapshots();
        let all = items(&local, &remote, MediaKind::Manga);
        let atlas: Vec<_> = all.iter().filter(|i| i.title == "Lantern Atlas").collect();
        assert_eq!(atlas.len(), 1);
        assert!(atlas[0].on_disk && atlas[0].remote.is_some());
        assert_eq!(atlas[0].progress, 5);
        assert_eq!(atlas[0].key, WorkKey::Local(WorkId::from_raw(1)));
    }

    #[test]
    fn filters_split_disk_and_tracker_and_tabs_split_kinds() {
        let (local, remote) = snapshots();
        let all = items(&local, &remote, MediaKind::Manga);
        let current = ListSel::Status(ListStatus::Current);
        assert_eq!(
            titles(&select(&all, &current, Filter::All)),
            ["Glass Orchard", "Lantern Atlas"]
        );
        assert_eq!(
            titles(&select(&all, &current, Filter::OnDisk)),
            ["Lantern Atlas"]
        );
        assert_eq!(
            titles(&select(&all, &current, Filter::TrackerOnly)),
            ["Glass Orchard"]
        );
        let anime = items(&local, &remote, MediaKind::Anime);
        assert_eq!(
            titles(&select(&anime, &current, Filter::All)),
            ["Kite Season"]
        );
    }

    #[test]
    fn unlinked_works_show_in_the_status_their_progress_implies() {
        let (local, remote) = snapshots();
        let all = items(&local, &remote, MediaKind::Manga);
        let completed = ListSel::Status(ListStatus::Completed);
        let planning = ListSel::Status(ListStatus::Planning);
        assert_eq!(
            titles(&select(&all, &completed, Filter::All)),
            ["Salt Road"]
        );
        assert_eq!(
            titles(&select(&all, &planning, Filter::All)),
            ["Paper Kite"]
        );
    }

    #[test]
    fn custom_lists_hold_their_entries_even_when_hidden_from_status_lists() {
        let (local, remote) = snapshots();
        let all = items(&local, &remote, MediaKind::Manga);
        let shelf = ListSel::Custom("Weekend reads".into());
        assert_eq!(
            titles(&select(&all, &shelf, Filter::All)),
            ["Ember Library", "Glass Orchard"]
        );
        assert_eq!(count(&all, &ListSel::Status(ListStatus::Current)), 2);
    }

    #[test]
    fn recent_activity_comes_first() {
        let (mut local, remote) = snapshots();
        local.works[2].progress.updated_at =
            Some(domain::time::Timestamp::from_millis(i64::MAX / 2));
        local.works[2].progress.chapters_completed = 1;
        let all = items(&local, &remote, MediaKind::Manga);
        let current = select(&all, &ListSel::Status(ListStatus::Current), Filter::All);
        assert_eq!(current[0].title, "Paper Kite");
    }
}
