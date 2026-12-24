// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A local copy of the user's lists, written before the first list change
//! of a session, and a planner that turns it back into writes.
//!
//! The file holds list settings and, for every entry, its ids, status,
//! progress, score and lists. It is the user's data, not a secret, and it
//! never holds the token. It is written atomically with mode 0600 in a
//! 0700 folder, and only the newest [`KEEP`] are kept.
//!
//! [`plan_restore`] only plans: the app shows the steps and decides.

use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{
    AccessToken, EntryDetails, EntryUpdate, Error, ListEntry, ListStatus, MediaKind, Progress,
    RemoteId, Score, Tracker, UserId,
};

/// Backups kept per tracker and user.
pub const KEEP: usize = 5;
/// The format version written.
pub const VERSION: u32 = 2;

/// One entry, as saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryRecord {
    /// The entry's own id.
    pub entry_id: Option<u64>,
    /// The work's id.
    pub media_id: u64,
    /// Its status.
    pub status: ListStatus,
    /// Episodes or chapters.
    pub progress: u32,
    /// Volumes.
    pub volumes: u32,
    /// Score from 1 to 100.
    pub score: Option<u8>,
    /// Custom lists it is in.
    pub custom_lists: Vec<String>,
    /// Shown only in custom lists.
    pub hidden_from_status_lists: bool,
    /// Notes, dates, repeats, priority, privacy and section scores.
    pub details: EntryDetails,
}

impl From<&ListEntry> for EntryRecord {
    fn from(e: &ListEntry) -> Self {
        Self {
            entry_id: e.entry_id.map(|i| i.0),
            media_id: e.media.id.0,
            status: e.status,
            progress: e.progress.count,
            volumes: e.progress.volumes,
            score: e.score.map(Score::points),
            custom_lists: e.custom_lists.clone(),
            hidden_from_status_lists: e.hidden_from_status_lists,
            details: e.details.clone(),
        }
    }
}

/// One kind's lists, as saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindBackup {
    /// Anime or manga.
    pub kind: MediaKind,
    /// The custom list names, in the tracker's order.
    pub custom_lists: Vec<String>,
    /// Every entry.
    pub entries: Vec<EntryRecord>,
}

/// A whole backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backup {
    /// [`VERSION`].
    pub version: u32,
    /// Seconds since the epoch.
    pub created_at: u64,
    /// [`Tracker::id`].
    pub tracker: String,
    /// The user's id.
    pub user: u64,
    /// [`Tracker::list_settings`], in the adapter's shape.
    pub settings: serde_json::Value,
    /// Both kinds.
    pub kinds: Vec<KindBackup>,
}

/// Reads everything a backup holds: the settings, then both kinds' names
/// and entries.
///
/// # Errors
///
/// The errors of the reads.
pub fn collect(tracker: &dyn Tracker, token: &AccessToken, user: UserId) -> Result<Backup, Error> {
    let settings = tracker.list_settings(token)?;
    let mut kinds = Vec::new();
    for kind in [MediaKind::Anime, MediaKind::Manga] {
        let custom_lists = tracker.custom_lists(token, kind)?;
        let entries = tracker
            .list(token, user, kind)?
            .iter()
            .map(EntryRecord::from)
            .collect();
        kinds.push(KindBackup {
            kind,
            custom_lists,
            entries,
        });
    }
    Ok(Backup {
        version: VERSION,
        created_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        tracker: tracker.id().to_owned(),
        user: user.0,
        settings,
        kinds,
    })
}

/// The folder for backups: `$XDG_DATA_HOME/<binary>/backups`, or
/// `~/.local/share/<binary>/backups`. `None` without either variable.
#[must_use]
pub fn default_dir() -> Option<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|h| h.join(".local/share"))
        })?;
    Some(data.join(domain::product::BINARY).join("backups"))
}

fn prefix(tracker: &str, user: u64) -> String {
    format!("{tracker}-{user}-")
}

/// Writes `backup` into `dir` atomically (a temporary file, synced, then
/// renamed) with mode 0600, and removes all but the newest [`KEEP`] of
/// this tracker and user. Returns the file.
///
/// # Errors
///
/// I/O errors.
pub fn write(dir: &Path, backup: &Backup) -> io::Result<PathBuf> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pre = prefix(&backup.tracker, backup.user);
    let name = format!("{pre}{stamp:024}.json");
    let path = dir.join(&name);
    let tmp = dir.join(format!(".{name}.tmp"));
    let body = serde_json::to_vec_pretty(backup).map_err(io::Error::other)?;
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let written = f.write_all(&body).and_then(|()| f.sync_all());
    drop(f);
    if let Err(e) = written.and_then(|()| fs::rename(&tmp, &path)) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    prune(dir, &pre, &path)?;
    Ok(path)
}

/// The backups of one tracker and user in `dir`, oldest first; none when
/// the folder does not exist yet.
///
/// # Errors
///
/// I/O errors.
pub fn list(dir: &Path, tracker: &str, user: UserId) -> io::Result<Vec<PathBuf>> {
    matching(dir, &prefix(tracker, user.0))
}

/// The files `prefix*.json` in `dir`, sorted, which is by time: the
/// stamp in the name is zero-padded.
fn matching(dir: &Path, prefix: &str) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let mut out: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.starts_with(prefix) && Path::new(n).extension().is_some_and(|x| x == "json")
            })
        })
        .collect();
    out.sort();
    Ok(out)
}

/// Removes the oldest backups beyond [`KEEP`], never `written`: a clock
/// that went back could make the newest file sort first.
fn prune(dir: &Path, pre: &str, written: &Path) -> io::Result<()> {
    let others: Vec<PathBuf> = matching(dir, pre)?
        .into_iter()
        .filter(|p| p != written)
        .collect();
    let extra = (others.len() + 1).saturating_sub(KEEP);
    for old in others.iter().take(extra) {
        fs::remove_file(old)?;
    }
    Ok(())
}

/// Reads a backup file.
///
/// # Errors
///
/// I/O errors, or a file that is not a backup.
pub fn read(path: &Path) -> io::Result<Backup> {
    let body = fs::read(path)?;
    serde_json::from_slice(&body).map_err(io::Error::other)
}

/// Collects and writes a backup. This is what [`crate::editor::ListEditor`]
/// calls before the first change of a session; the app may call it too.
///
/// # Errors
///
/// [`Error::Backup`] for either step.
pub fn export(
    tracker: &dyn Tracker,
    token: &AccessToken,
    user: UserId,
    dir: &Path,
) -> Result<PathBuf, Error> {
    let backup = collect(tracker, token, user).map_err(|e| Error::Backup(e.to_string()))?;
    write(dir, &backup).map_err(|e| Error::Backup(e.to_string()))
}

/// One write that brings the current state back towards a backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreStep {
    /// A custom list in the backup is missing now.
    CreateList {
        /// Anime or manga.
        kind: MediaKind,
        /// Its name.
        name: String,
    },
    /// An entry that is gone: add it back with everything saved.
    Recreate {
        /// Anime or manga.
        kind: MediaKind,
        /// The entry as saved, with its score, notes and dates.
        record: EntryRecord,
    },
    /// An entry's status or progress differs; progress stays or rises.
    Entry(EntryUpdate),
    /// An entry whose saved progress is below what it has now: restoring
    /// it would lower progress, which sync never does on its own. Only
    /// send it after the user confirmed this step explicitly.
    LowerProgress {
        /// The write, as for [`RestoreStep::Entry`].
        update: EntryUpdate,
        /// The progress the entry has now, to show what would be lost.
        current: Progress,
    },
    /// An entry's custom lists differ.
    SetEntryLists {
        /// Anime or manga.
        kind: MediaKind,
        /// The work.
        media: RemoteId,
        /// The lists it had, plus any it is in now that are new since
        /// the backup.
        lists: Vec<String>,
    },
    /// Something the planner does not write back, for the user to see:
    /// scores, details, settings, and lists or entries that are new since
    /// the backup (never deleted automatically). Also a refusal.
    Note(String),
}

/// Plans the writes that would bring `current` back to `saved`. Executes
/// nothing. Lists are created before entries are put in them. A backup
/// of another tracker, user or format is refused with a single note.
#[must_use]
pub fn plan_restore(saved: &Backup, current: &Backup) -> Vec<RestoreStep> {
    if saved.version != current.version
        || saved.tracker != current.tracker
        || saved.user != current.user
    {
        return vec![RestoreStep::Note(format!(
            "refused: the backup is of {} user {} (format {}), the current state of {} \
             user {} (format {})",
            saved.tracker,
            saved.user,
            saved.version,
            current.tracker,
            current.user,
            current.version
        ))];
    }
    let mut lists = Vec::new();
    let mut entries = Vec::new();
    if saved.settings != current.settings {
        lists.push(RestoreStep::Note(
            "list settings differ from the backup; they are not written back".into(),
        ));
    }
    for sk in &saved.kinds {
        let empty = KindBackup {
            kind: sk.kind,
            custom_lists: vec![],
            entries: vec![],
        };
        let ck = current
            .kinds
            .iter()
            .find(|k| k.kind == sk.kind)
            .unwrap_or(&empty);
        for name in &sk.custom_lists {
            if !ck.custom_lists.contains(name) {
                lists.push(RestoreStep::CreateList {
                    kind: sk.kind,
                    name: name.clone(),
                });
            }
        }
        let new_lists: Vec<&String> = ck
            .custom_lists
            .iter()
            .filter(|n| !sk.custom_lists.contains(n))
            .collect();
        for name in &new_lists {
            lists.push(RestoreStep::Note(format!(
                "{:?} list {name:?} is new since the backup; it is kept",
                sk.kind
            )));
        }
        for se in &sk.entries {
            let now = ck.entries.iter().find(|e| e.media_id == se.media_id);
            plan_entry(sk.kind, se, now, &new_lists, &mut entries);
        }
        for ce in &ck.entries {
            if !sk.entries.iter().any(|e| e.media_id == ce.media_id) {
                entries.push(RestoreStep::Note(format!(
                    "{:?} work {} is new since the backup; it is kept",
                    sk.kind, ce.media_id
                )));
            }
        }
    }
    lists.extend(entries);
    lists
}

/// The steps for one saved entry, against the same work now.
fn plan_entry(
    kind: MediaKind,
    se: &EntryRecord,
    now: Option<&EntryRecord>,
    new_lists: &[&String],
    entries: &mut Vec<RestoreStep>,
) {
    let Some(c) = now else {
        entries.push(RestoreStep::Recreate {
            kind,
            record: se.clone(),
        });
        entries.push(RestoreStep::Note(format!(
            "{:?} work {} was removed since the backup; it is added back with score \
                 {:?}, its notes, dates, repeats and lists{}",
            kind,
            se.media_id,
            se.score,
            if se.details.has_advanced_scores() {
                ", but not its section scores, which cannot be written back yet"
            } else {
                ""
            }
        )));
        return;
    };
    if c.status != se.status || c.progress != se.progress || c.volumes != se.volumes {
        let update = EntryUpdate {
            entry: c.entry_id.map(crate::EntryId),
            kind,
            media: RemoteId(se.media_id),
            status: Some(se.status),
            progress: Some(Progress {
                count: se.progress,
                volumes: se.volumes,
            }),
        };
        // Lowering either count needs the user's word for it.
        if se.progress < c.progress || se.volumes < c.volumes {
            entries.push(RestoreStep::LowerProgress {
                update,
                current: Progress {
                    count: c.progress,
                    volumes: c.volumes,
                },
            });
        } else {
            entries.push(RestoreStep::Entry(update));
        }
    }
    // Lists made after the backup keep their entries.
    let mut want = se.custom_lists.clone();
    want.extend(
        c.custom_lists
            .iter()
            .filter(|l| new_lists.contains(l))
            .cloned(),
    );
    let mut sorted_want = want.clone();
    sorted_want.sort();
    let mut have = c.custom_lists.clone();
    have.sort();
    if sorted_want != have {
        entries.push(RestoreStep::SetEntryLists {
            kind,
            media: RemoteId(se.media_id),
            lists: want,
        });
    }
    if c.score != se.score {
        entries.push(RestoreStep::Note(format!(
            "{:?} work {}: score was {:?}, now {:?}; not written back",
            kind, se.media_id, se.score, c.score
        )));
    }
    if c.details != se.details {
        entries.push(RestoreStep::Note(format!(
            "{:?} work {}: notes, dates, repeats, priority, privacy or section scores \
                 differ; not written back",
            kind, se.media_id
        )));
    }
}

#[cfg(test)]
mod tests {
    use std::{os::unix::fs::PermissionsExt, sync::Mutex};

    use serde_json::json;

    use super::*;
    use crate::{
        Capabilities, EntryId, LoginFlow, Media, Title, Viewer,
        editor::{Applied, ListEditor, ListOp},
    };

    /// A unique folder under the system temp dir, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let mut r = [0u8; 8];
            getrandom::fill(&mut r).unwrap();
            let hex = u64::from_le_bytes(r);
            let p = std::env::temp_dir().join(format!("tracker-backup-test-{tag}-{hex:016x}"));
            Self(p)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn entry(media: u64, status: ListStatus, count: u32, lists: &[&str]) -> ListEntry {
        ListEntry {
            entry_id: Some(EntryId(media + 100)),
            media: Media {
                id: RemoteId(media),
                kind: MediaKind::Manga,
                title: Title::default(),
                synonyms: vec![],
                episodes: None,
                chapters: None,
                volumes: None,
                start_year: None,
                is_adult: Some(false),
            },
            status,
            progress: Progress { count, volumes: 0 },
            score: Score::new(70),
            format_score: None,
            updated_at: None,
            custom_lists: lists.iter().map(|s| (*s).to_owned()).collect(),
            hidden_from_status_lists: false,
            details: EntryDetails::default(),
            cover: None,
            cover_color: None,
            banner: None,
        }
    }

    /// A tracker with fixed lists that records what it is asked to write.
    #[derive(Default)]
    struct Fixed {
        writes: Mutex<Vec<String>>,
        fail_reads: bool,
    }

    const TOKEN_TEXT: &str = "FICTIONAL-token-never-in-a-backup";

    impl Tracker for Fixed {
        fn id(&self) -> &'static str {
            "fixed"
        }
        fn display_name(&self) -> &'static str {
            "Fixed"
        }
        fn authorize_url(&self, _: LoginFlow, _: &str) -> Option<String> {
            None
        }
        fn viewer(&self, _: &AccessToken) -> Result<Viewer, Error> {
            Ok(Viewer {
                id: UserId(7),
                name: "Fictional".into(),
                display_adult: None,
                title_language: None,
                avatar: None,
            })
        }
        fn list(
            &self,
            _: &AccessToken,
            _: UserId,
            kind: MediaKind,
        ) -> Result<Vec<ListEntry>, Error> {
            if self.fail_reads {
                return Err(Error::Transport("offline".into()));
            }
            Ok(match kind {
                MediaKind::Anime => vec![],
                MediaKind::Manga => vec![
                    entry(1, ListStatus::Current, 3, &["Shelf A"]),
                    entry(2, ListStatus::Completed, 40, &[]),
                ],
            })
        }
        fn media(
            &self,
            _: Option<&AccessToken>,
            _: MediaKind,
            _: RemoteId,
        ) -> Result<Media, Error> {
            Err(Error::NotFound)
        }
        fn search(
            &self,
            _: Option<&AccessToken>,
            _: MediaKind,
            _: &str,
        ) -> Result<Vec<Media>, Error> {
            Ok(vec![])
        }
        fn update_entry(&self, _: &AccessToken, _: &EntryUpdate) -> Result<ListEntry, Error> {
            Err(Error::Unsupported("test"))
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                custom_lists: true,
                remove_entries: true,
                ..Capabilities::default()
            }
        }
        fn entry(
            &self,
            _: &AccessToken,
            _: UserId,
            _: MediaKind,
            _: RemoteId,
        ) -> Result<Option<ListEntry>, Error> {
            Ok(None)
        }
        fn custom_lists(&self, _: &AccessToken, kind: MediaKind) -> Result<Vec<String>, Error> {
            Ok(match kind {
                MediaKind::Anime => vec![],
                MediaKind::Manga => vec!["Shelf A".into()],
            })
        }
        fn create_custom_list(
            &self,
            _: &AccessToken,
            _: MediaKind,
            name: &str,
        ) -> Result<Vec<String>, Error> {
            self.writes.lock().unwrap().push(format!("create {name}"));
            Ok(vec!["Shelf A".into(), name.into()])
        }
        fn remove_entry(
            &self,
            _: &AccessToken,
            _: UserId,
            _: MediaKind,
            media: RemoteId,
        ) -> Result<bool, Error> {
            self.writes
                .lock()
                .unwrap()
                .push(format!("remove {}", media.0));
            Ok(true)
        }
        fn list_settings(&self, _: &AccessToken) -> Result<serde_json::Value, Error> {
            Ok(json!({ "scoreFormat": "POINT_100" }))
        }
    }

    fn token() -> AccessToken {
        AccessToken::parse(TOKEN_TEXT).unwrap()
    }

    #[test]
    fn export_writes_a_private_file_without_the_token() {
        let dir = TempDir::new("export");
        let path = export(&Fixed::default(), &token(), UserId(7), &dir.0).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dmode = fs::metadata(&dir.0).unwrap().permissions().mode() & 0o777;
        assert_eq!(dmode, 0o700);
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("FICTIONAL-token"),
            "the token leaked into the backup"
        );
        let b = read(&path).unwrap();
        assert_eq!(b.tracker, "fixed");
        assert_eq!(b.user, 7);
        assert_eq!(b.settings, json!({ "scoreFormat": "POINT_100" }));
        let manga = &b.kinds[1];
        assert_eq!(manga.custom_lists, vec!["Shelf A".to_owned()]);
        assert_eq!(
            manga.entries[0],
            EntryRecord {
                entry_id: Some(101),
                media_id: 1,
                status: ListStatus::Current,
                progress: 3,
                volumes: 0,
                score: Some(70),
                custom_lists: vec!["Shelf A".into()],
                hidden_from_status_lists: false,
                details: EntryDetails::default(),
            }
        );
        // No temporary file is left behind.
        let names: Vec<_> = fs::read_dir(&dir.0)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
    }

    #[test]
    fn only_the_newest_five_are_kept() {
        let dir = TempDir::new("prune");
        let t = Fixed::default();
        let mut paths = Vec::new();
        for _ in 0..7 {
            paths.push(export(&t, &token(), UserId(7), &dir.0).unwrap());
        }
        let kept = list(&dir.0, "fixed", UserId(7)).unwrap();
        assert_eq!(kept, paths[2..].to_vec());
        // Another user's backups are not touched.
        let other = export(&t, &token(), UserId(8), &dir.0).unwrap();
        assert_eq!(list(&dir.0, "fixed", UserId(7)).unwrap().len(), KEEP);
        assert!(other.exists());
    }

    #[test]
    fn the_editor_backs_up_once_before_the_first_write() {
        let dir = TempDir::new("editor");
        let t = Fixed::default();
        let tok = token();
        let ed = ListEditor::new(&t, &tok, UserId(7), &dir.0);
        let op = ListOp::CreateList {
            kind: MediaKind::Manga,
            name: "Shelf B".into(),
        };
        assert_eq!(list(&dir.0, "fixed", UserId(7)).unwrap().len(), 0);
        assert!(matches!(ed.apply(&op).unwrap(), Applied::Names(_)));
        assert_eq!(list(&dir.0, "fixed", UserId(7)).unwrap().len(), 1);
        ed.apply(&op).unwrap();
        assert_eq!(
            list(&dir.0, "fixed", UserId(7)).unwrap().len(),
            1,
            "once per process"
        );
        assert_eq!(t.writes.lock().unwrap().len(), 2);
    }

    #[test]
    fn no_backup_no_write() {
        let dir = TempDir::new("nowrite");
        let t = Fixed {
            fail_reads: true,
            ..Fixed::default()
        };
        let tok = token();
        let ed = ListEditor::new(&t, &tok, UserId(7), &dir.0);
        let e = ed
            .apply(&ListOp::CreateList {
                kind: MediaKind::Manga,
                name: "Shelf B".into(),
            })
            .unwrap_err();
        assert!(matches!(e, Error::Backup(_)), "{e:?}");
        assert!(t.writes.lock().unwrap().is_empty());
    }

    fn record(
        media: u64,
        status: ListStatus,
        progress: u32,
        lists: &[&str],
        score: Option<u8>,
    ) -> EntryRecord {
        EntryRecord {
            entry_id: Some(media + 100),
            media_id: media,
            status,
            progress,
            volumes: 0,
            score,
            custom_lists: lists.iter().map(|s| (*s).to_owned()).collect(),
            hidden_from_status_lists: false,
            details: EntryDetails::default(),
        }
    }

    fn snapshot(lists: &[&str], entries: Vec<EntryRecord>) -> Backup {
        Backup {
            version: VERSION,
            created_at: 0,
            tracker: "fixed".into(),
            user: 7,
            settings: json!({}),
            kinds: vec![KindBackup {
                kind: MediaKind::Manga,
                custom_lists: lists.iter().map(|s| (*s).to_owned()).collect(),
                entries,
            }],
        }
    }

    #[test]
    fn restore_plans_lists_first_and_never_deletes() {
        let saved = snapshot(
            &["Shelf A", "Shelf B"],
            vec![
                record(
                    1,
                    ListStatus::Completed,
                    120,
                    &["Shelf A", "Shelf B"],
                    Some(80),
                ),
                record(2, ListStatus::Current, 5, &[], None),
            ],
        );
        let current = snapshot(
            &["Shelf A", "Brand New"],
            vec![
                record(1, ListStatus::Current, 3, &["Shelf A"], Some(60)),
                record(3, ListStatus::Planning, 0, &[], None),
            ],
        );
        let steps = plan_restore(&saved, &current);
        assert_eq!(
            steps[0],
            RestoreStep::CreateList {
                kind: MediaKind::Manga,
                name: "Shelf B".into()
            }
        );
        assert!(matches!(&steps[1], RestoreStep::Note(n) if n.contains("Brand New")));
        assert!(steps.contains(&RestoreStep::Entry(EntryUpdate {
            entry: Some(EntryId(101)),
            kind: MediaKind::Manga,
            media: RemoteId(1),
            status: Some(ListStatus::Completed),
            progress: Some(Progress {
                count: 120,
                volumes: 0
            }),
        })));
        assert!(steps.contains(&RestoreStep::SetEntryLists {
            kind: MediaKind::Manga,
            media: RemoteId(1),
            lists: vec!["Shelf A".into(), "Shelf B".into()],
        }));
        // The removed entry 2 is added back whole.
        assert!(steps.contains(&RestoreStep::Recreate {
            kind: MediaKind::Manga,
            record: record(2, ListStatus::Current, 5, &[], None),
        }));
        assert!(
            steps
                .iter()
                .any(|s| matches!(s, RestoreStep::Note(n) if n.contains("score")))
        );
        assert!(
            steps
                .iter()
                .any(|s| matches!(s, RestoreStep::Note(n) if n.contains("work 3")))
        );
        // Same state: nothing to do.
        assert_eq!(plan_restore(&saved, &saved), Vec::<RestoreStep>::new());
    }

    #[test]
    fn restoring_lower_progress_is_a_step_of_its_own() {
        let saved = snapshot(
            &[],
            vec![
                record(1, ListStatus::Current, 5, &[], None),
                record(2, ListStatus::Current, 9, &[], None),
            ],
        );
        let current = snapshot(
            &[],
            vec![
                record(1, ListStatus::Current, 40, &[], None),
                record(2, ListStatus::Current, 3, &[], None),
            ],
        );
        let steps = plan_restore(&saved, &current);
        let lower: Vec<_> = steps
            .iter()
            .filter_map(|s| match s {
                RestoreStep::LowerProgress { update, current } => Some((
                    update.media,
                    update.progress.map(|p| p.count),
                    current.count,
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            lower,
            [(RemoteId(1), Some(5), 40)],
            "only the one going down"
        );
        assert!(
            !steps
                .iter()
                .any(|s| matches!(s, RestoreStep::Entry(u) if u.media == RemoteId(1))),
            "never as a plain entry step"
        );
        assert!(
            steps
                .iter()
                .any(|s| matches!(s, RestoreStep::Entry(u) if u.media == RemoteId(2))),
            "raising progress is a plain step"
        );
    }

    #[test]
    fn restoring_fewer_volumes_alone_is_lowering_too() {
        let mut saved = record(1, ListStatus::Current, 5, &[], None);
        saved.volumes = 1;
        let mut now = saved.clone();
        now.volumes = 3;
        let steps = plan_restore(&snapshot(&[], vec![saved]), &snapshot(&[], vec![now]));
        assert!(
            steps.iter().any(|s| matches!(
                s,
                RestoreStep::LowerProgress { current, .. } if current.volumes == 3
            )),
            "{steps:?}"
        );
        assert!(!steps.iter().any(|s| matches!(s, RestoreStep::Entry(_))));
    }

    #[test]
    fn restore_keeps_entries_in_lists_made_after_the_backup() {
        let saved = snapshot(
            &["Shelf A"],
            vec![record(1, ListStatus::Current, 3, &["Shelf A"], None)],
        );
        // Since then: "Later" was made, work 1 put in it and taken out
        // of "Shelf A".
        let current = snapshot(
            &["Shelf A", "Later"],
            vec![record(1, ListStatus::Current, 3, &["Later"], None)],
        );
        let steps = plan_restore(&saved, &current);
        assert!(steps.contains(&RestoreStep::SetEntryLists {
            kind: MediaKind::Manga,
            media: RemoteId(1),
            lists: vec!["Shelf A".into(), "Later".into()],
        }));
        // Only in the new list, nothing else changed: nothing to write.
        let same = snapshot(
            &["Shelf A", "Later"],
            vec![record(
                1,
                ListStatus::Current,
                3,
                &["Shelf A", "Later"],
                None,
            )],
        );
        assert!(
            !plan_restore(&saved, &same)
                .iter()
                .any(|s| matches!(s, RestoreStep::SetEntryLists { .. }))
        );
    }

    #[test]
    fn restore_refuses_another_tracker_user_or_format() {
        let saved = snapshot(&["Shelf A"], vec![]);
        let empty = snapshot(&[], vec![]);
        for change in [
            |b: &mut Backup| b.user = 8,
            |b: &mut Backup| b.tracker = "other".into(),
            |b: &mut Backup| b.version = VERSION + 1,
        ] {
            let mut current = empty.clone();
            change(&mut current);
            let steps = plan_restore(&saved, &current);
            assert_eq!(steps.len(), 1, "{steps:?}");
            assert!(matches!(&steps[0], RestoreStep::Note(n) if n.starts_with("refused")));
        }
    }

    #[test]
    fn a_removed_entry_comes_back_with_its_details() {
        let mut gone = record(1, ListStatus::Completed, 40, &["Shelf A"], Some(85));
        gone.details = EntryDetails {
            notes: Some("fictional note".into()),
            started: Some(crate::PartialDate {
                year: Some(2031),
                month: Some(2),
                day: None,
            }),
            completed: None,
            repeat: 2,
            priority: 1,
            private: true,
            advanced_scores: Some(json!({ "Story": 80.0 })),
        };
        let saved = snapshot(&["Shelf A"], vec![gone.clone()]);
        let current = snapshot(&["Shelf A"], vec![]);
        let steps = plan_restore(&saved, &current);
        assert_eq!(
            steps[0],
            RestoreStep::Recreate {
                kind: MediaKind::Manga,
                record: gone,
            }
        );
        let RestoreStep::Note(n) = &steps[1] else {
            panic!("{steps:?}")
        };
        assert!(
            n.contains("Some(85)") && n.contains("section scores"),
            "{n}"
        );
    }

    #[test]
    fn pruning_never_removes_the_backup_just_written() {
        let dir = TempDir::new("clock");
        fs::create_dir_all(&dir.0).unwrap();
        // Five backups stamped in the future: the clock went back since.
        for i in 0..KEEP {
            let name = format!("fixed-7-{:024}.json", u128::MAX / 2 + i as u128);
            fs::write(dir.0.join(name), "{}").unwrap();
        }
        let path = export(&Fixed::default(), &token(), UserId(7), &dir.0).unwrap();
        assert!(path.exists(), "the new backup was pruned");
        assert_eq!(list(&dir.0, "fixed", UserId(7)).unwrap().len(), KEEP);
    }

    #[test]
    fn the_editor_refuses_a_token_of_another_account() {
        let dir = TempDir::new("owner");
        let t = Fixed::default();
        let tok = token();
        // The token is user 7's (see Fixed::viewer).
        let ed = ListEditor::new(&t, &tok, UserId(8), &dir.0);
        let op = ListOp::CreateList {
            kind: MediaKind::Manga,
            name: "Shelf B".into(),
        };
        let wrong = Err(Error::WrongAccount {
            expected: 8,
            token_owner: 7,
        });
        assert_eq!(ed.ensure_backup().map(drop), wrong);
        assert_eq!(ed.apply(&op).map(drop), wrong);
        assert_eq!(ed.dry_run(&op).map(drop), wrong);
        assert!(!dir.0.exists(), "a backup of the wrong account was written");
        assert!(t.writes.lock().unwrap().is_empty());
    }

    #[test]
    fn a_removal_is_always_covered_by_a_backup() {
        let dir = TempDir::new("remove");
        let t = Fixed::default();
        let tok = token();
        let ed = ListEditor::new(&t, &tok, UserId(7), &dir.0);
        let count = || list(&dir.0, "fixed", UserId(7)).unwrap().len();
        let remove = |media| ListOp::RemoveEntry {
            kind: MediaKind::Manga,
            media: RemoteId(media),
        };
        ed.apply(&remove(1)).unwrap();
        assert_eq!(count(), 1);
        // Work 1 is in that backup: no new one.
        ed.apply(&remove(1)).unwrap();
        assert_eq!(count(), 1);
        // Work 99 is not (added since): a fresh backup first.
        ed.apply(&remove(99)).unwrap();
        assert_eq!(count(), 2);
        // The session's backup went away: the next write makes a new one.
        for p in list(&dir.0, "fixed", UserId(7)).unwrap() {
            fs::remove_file(p).unwrap();
        }
        ed.apply(&ListOp::CreateList {
            kind: MediaKind::Manga,
            name: "Shelf B".into(),
        })
        .unwrap();
        assert_eq!(count(), 1);
    }
}
