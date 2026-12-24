// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Library folders, works, volumes and chapters, and merging a scan into
//! them.
//!
//! The matching rules are in the crate documentation.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use domain::episode::Season;
use domain::ids::{ChapterId, FolderId, VolumeId, WorkId};
use domain::library::{
    Chapter, ChapterExtras, ChapterFile, Companion, HashScheme, LibraryFolder, ScannedChapter,
    ScannedLibrary, Volume, Work,
};
use domain::playback::{MAX_LABEL_LEN, MAX_LANGUAGE_LEN};
use domain::time::Timestamp;
use rusqlite::{OptionalExtension, Row, Transaction, params};

use crate::codec::{
    blob_to_path, hash_from_blob, normalize_folder, normalize_relative, number_from_sql,
    number_to_sql, path_to_blob, size_from_sql, size_to_sql, to_u32,
};
use crate::error::{Error, Result};
use crate::store::Store;

/// What a call to [`Store::upsert_library`] changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScanReport {
    /// The folder the scan was merged into.
    pub folder: Option<FolderId>,
    /// Works seen for the first time.
    pub works_added: usize,
    /// Works found under a new path, recognised by their files' content.
    pub works_moved: usize,
    /// Works that were present before and are not in this scan.
    pub works_missing: usize,
    /// Chapters seen for the first time.
    pub chapters_added: usize,
    /// Chapters at the same path whose file or metadata changed.
    pub chapters_changed: usize,
    /// Chapters found under a new path, recognised by their content hash.
    /// They keep their id, so they keep their progress.
    pub chapters_moved: usize,
    /// Chapters that were present before and are not in this scan.
    pub chapters_missing: usize,
}

impl ScanReport {
    /// Whether the scan changed nothing.
    #[must_use]
    pub fn is_unchanged(&self) -> bool {
        Self {
            folder: self.folder,
            ..Self::default()
        } == *self
    }
}

/// A chapter row loaded for the merge.
struct Known {
    id: i64,
    work: i64,
    volume: Option<i64>,
    number: Option<i64>,
    title: Option<String>,
    path: PathBuf,
    size: i64,
    modified: i64,
    hash: Vec<u8>,
    missing: bool,
    /// `hash_scheme`, `season` and the companions, as stored.
    extras: Extras,
}

/// What V9 stores of a chapter beyond [`CHAPTER_COLUMNS`]: its hash
/// scheme, its season and its companions in path order, as SQL values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Extras {
    pub(crate) scheme: i64,
    pub(crate) season: Option<i64>,
    pub(crate) companions: Vec<CompanionRow>,
}

/// A `chapter_companions` row without its chapter: path, role, language,
/// label.
pub(crate) type CompanionRow = (Vec<u8>, String, Option<String>, Option<String>);

impl Extras {
    /// What a new chapter row holds before [`write_extras`].
    fn default_whole() -> Self {
        Self {
            scheme: HashScheme::Whole.code().into(),
            season: None,
            companions: Vec::new(),
        }
    }

    /// What a scanned chapter should store.
    fn of(chapter: &ScannedChapter) -> Self {
        let Some(video) = &chapter.video else {
            return Self {
                scheme: HashScheme::Whole.code().into(),
                season: None,
                companions: Vec::new(),
            };
        };
        let mut companions: Vec<CompanionRow> = video
            .companions
            .iter()
            .map(|c| {
                (
                    path_to_blob(&c.path),
                    c.role.as_str().to_owned(),
                    c.language.clone(),
                    c.label.clone(),
                )
            })
            .collect();
        companions.sort();
        Self {
            scheme: HashScheme::Partial.code().into(),
            season: video.season.map(|s| i64::from(s.get())),
            companions,
        }
    }
}

/// The extras of every chapter of `folder`, by chapter id.
fn folder_extras(tx: &Transaction<'_>, folder: i64) -> Result<HashMap<i64, Extras>> {
    let mut out: HashMap<i64, Extras> = HashMap::new();
    let mut stmt = tx.prepare(
        "SELECT c.id, c.hash_scheme, c.season FROM chapters c JOIN works w ON w.id = c.work_id
         WHERE w.folder_id = ?1",
    )?;
    for row in stmt.query_map([folder], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))? {
        let (id, scheme, season): (i64, i64, Option<i64>) = row?;
        out.insert(
            id,
            Extras {
                scheme,
                season,
                companions: Vec::new(),
            },
        );
    }
    let mut stmt = tx.prepare(
        "SELECT k.chapter_id, k.path, k.role, k.language, k.label
         FROM chapter_companions k JOIN chapters c ON c.id = k.chapter_id
         JOIN works w ON w.id = c.work_id
         WHERE w.folder_id = ?1 ORDER BY k.chapter_id, k.path",
    )?;
    for row in stmt.query_map([folder], |r| {
        Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
    })? {
        let (id, companion): (i64, CompanionRow) = row?;
        if let Some(extras) = out.get_mut(&id) {
            extras.companions.push(companion);
        }
    }
    Ok(out)
}

/// Stores `extras` for chapter `id`: its scheme and season, and its
/// companions in place of the ones it had.
fn write_extras(tx: &Transaction<'_>, id: i64, extras: &Extras) -> Result<()> {
    tx.execute(
        "UPDATE chapters SET hash_scheme = ?2, season = ?3 WHERE id = ?1",
        params![id, extras.scheme, extras.season],
    )?;
    tx.execute("DELETE FROM chapter_companions WHERE chapter_id = ?1", [id])?;
    let mut stmt = tx.prepare(
        "INSERT INTO chapter_companions (chapter_id, path, role, language, label)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (path, role, language, label) in &extras.companions {
        stmt.execute(params![id, path, role, language, label])?;
    }
    Ok(())
}

/// Checks a companion and puts its path in its canonical spelling.
fn normalize_companion(companion: &mut Companion) -> Result<()> {
    companion.path = normalize_relative(&companion.path)?;
    if let Some(language) = &companion.language
        && (language.is_empty()
            || language.len() > MAX_LANGUAGE_LEN
            || language.chars().any(domain::text::is_hidden))
    {
        return Err(Error::Invalid(format!(
            "a companion's language has 1 to {MAX_LANGUAGE_LEN} bytes and no hidden characters"
        )));
    }
    if let Some(label) = &companion.label {
        check_label("companion", label)?;
    }
    Ok(())
}

/// A label shown to the user: 1 to [`MAX_LABEL_LEN`] characters, none of
/// them hidden (`domain::text::is_hidden`).
pub(crate) fn check_label(what: &str, label: &str) -> Result<()> {
    let chars = label.chars().count();
    if chars == 0 || chars > MAX_LABEL_LEN || label.chars().any(domain::text::is_hidden) {
        return Err(Error::Invalid(format!(
            "a {what} label has 1 to {MAX_LABEL_LEN} characters and no hidden characters"
        )));
    }
    Ok(())
}

const CHAPTER_COLUMNS: &str = "c.id, c.work_id, c.volume_id, c.number, c.title, c.path, c.size, \
                               c.modified, c.hash, c.missing_since";

const WORK_COLUMNS: &str = "id, folder_id, kind, title, path, missing_since";

type RawChapter = (
    i64,
    i64,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Vec<u8>,
    i64,
    i64,
    Vec<u8>,
    Option<i64>,
);

fn raw_chapter(row: &Row<'_>) -> rusqlite::Result<RawChapter> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
    ))
}

fn chapter_from_raw(raw: RawChapter) -> Result<Chapter> {
    let (id, work, volume, number, title, path, size, modified, hash, missing) = raw;
    Ok(Chapter {
        id: ChapterId::from_raw(id),
        work: WorkId::from_raw(work),
        volume: volume.map(VolumeId::from_raw),
        number: number_from_sql(number)?,
        title,
        file: ChapterFile {
            path: blob_to_path(path),
            size: size_from_sql(size)?,
            modified: Timestamp::from_millis(modified),
            hash: hash_from_blob(&hash)?,
        },
        missing_since: missing.map(Timestamp::from_millis),
    })
}

type RawWork = (i64, i64, String, String, Vec<u8>, Option<i64>);

fn raw_work(row: &Row<'_>) -> rusqlite::Result<RawWork> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
    ))
}

pub(crate) fn work_from_raw(raw: RawWork) -> Result<Work> {
    let (id, folder, kind, title, path, missing) = raw;
    Ok(Work {
        id: WorkId::from_raw(id),
        folder: FolderId::from_raw(folder),
        kind: kind
            .parse()
            .map_err(|e: domain::ParseError| Error::Invalid(e.to_string()))?,
        title,
        path: blob_to_path(path),
        missing_since: missing.map(Timestamp::from_millis),
    })
}

/// Runs `sql` with `params` and converts each row of [`WORK_COLUMNS`].
pub(crate) fn query_works(
    tx: &Transaction<'_>,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<Work>> {
    let mut stmt = tx.prepare(sql)?;
    let raws = stmt
        .query_map(params, raw_work)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raws.into_iter().map(work_from_raw).collect()
}

/// Checks a scan and puts every path in its canonical spelling.
fn normalize(mut scan: ScannedLibrary) -> Result<ScannedLibrary> {
    scan.folder = normalize_folder(&scan.folder)?;
    let mut works = HashSet::new();
    let mut chapters = HashSet::new();
    for work in &mut scan.works {
        work.path = normalize_relative(&work.path)?;
        if !works.insert(work.path.clone()) {
            return Err(Error::Invalid(format!(
                "work {} appears twice in the scan",
                work.path.display()
            )));
        }
        for chapter in &mut work.chapters {
            chapter.file.path = normalize_relative(&chapter.file.path)?;
            size_to_sql(chapter.file.size)?;
            if !chapters.insert(chapter.file.path.clone()) {
                return Err(Error::Invalid(format!(
                    "file {} appears twice in the scan",
                    chapter.file.path.display()
                )));
            }
            if let Some(video) = &mut chapter.video {
                let mut paths = HashSet::new();
                for companion in &mut video.companions {
                    normalize_companion(companion)?;
                    if !paths.insert(companion.path.clone()) {
                        return Err(Error::Invalid(format!(
                            "companion {} appears twice beside {}",
                            companion.path.display(),
                            chapter.file.path.display()
                        )));
                    }
                }
            }
        }
    }
    Ok(scan)
}

/// A work row loaded for the merge.
struct KnownWork {
    id: i64,
    path: PathBuf,
    missing: bool,
}

/// Merges a scan into the folder's records, in one transaction, following
/// the rules in the module documentation.
#[allow(clippy::too_many_lines)] // One pass over the scan reads best in one place.
fn merge(tx: &Transaction<'_>, scan: &ScannedLibrary, at: Timestamp) -> Result<ScanReport> {
    let mut report = ScanReport::default();
    let folder: i64 = tx.query_row(
        "INSERT INTO folders (path) VALUES (?1)
         ON CONFLICT (path) DO UPDATE SET path = excluded.path RETURNING id",
        [path_to_blob(&scan.folder)],
        |row| row.get(0),
    )?;
    report.folder = Some(FolderId::from_raw(folder));

    // Everything the folder holds now.
    let known_works: Vec<KnownWork> = {
        let mut stmt = tx.prepare(
            "SELECT id, path, missing_since FROM works WHERE folder_id = ?1 ORDER BY id",
        )?;
        stmt.query_map([folder], |row| {
            Ok(KnownWork {
                id: row.get(0)?,
                path: blob_to_path(row.get(1)?),
                missing: row.get::<_, Option<i64>>(2)?.is_some(),
            })
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let known: Vec<Known> = {
        let sql = format!(
            "SELECT {CHAPTER_COLUMNS} FROM chapters c JOIN works w ON w.id = c.work_id
             WHERE w.folder_id = ?1 ORDER BY c.id"
        );
        let mut extras = folder_extras(tx, folder)?;
        let mut stmt = tx.prepare(&sql)?;
        stmt.query_map([folder], raw_chapter)?
            .map(|raw| {
                let (id, work, volume, number, title, path, size, modified, hash, missing) = raw?;
                Ok(Known {
                    extras: extras.remove(&id).unwrap_or_else(Extras::default_whole),
                    id,
                    work,
                    volume,
                    number,
                    title,
                    path: blob_to_path(path),
                    size,
                    modified,
                    hash,
                    missing: missing.is_some(),
                })
            })
            .collect::<rusqlite::Result<_>>()?
    };

    // Distinctive content: non-empty, held by exactly one record and found
    // in exactly one scanned file. Only it may identify a record. A hash
    // names content only under the scheme that took it (ADR 0025).
    let scheme_of = |chapter: &ScannedChapter| {
        if chapter.video.is_some() {
            HashScheme::Partial
        } else {
            HashScheme::Whole
        }
        .code()
    };
    let mut record_hashes: HashMap<(i64, &[u8]), Vec<usize>> = HashMap::new();
    for (i, k) in known.iter().enumerate() {
        record_hashes
            .entry((k.extras.scheme, k.hash.as_slice()))
            .or_default()
            .push(i);
    }
    let mut scanned_hashes: HashMap<(i64, &[u8]), usize> = HashMap::new();
    for chapter in scan.works.iter().flat_map(|w| &w.chapters) {
        *scanned_hashes
            .entry((
                scheme_of(chapter).into(),
                chapter.file.hash.as_bytes().as_slice(),
            ))
            .or_default() += 1;
    }
    let distinctive = |chapter: &ScannedChapter| -> Option<usize> {
        let key = (
            i64::from(scheme_of(chapter)),
            chapter.file.hash.as_bytes().as_slice(),
        );
        if chapter.file.size == 0 || scanned_hashes.get(&key) != Some(&1) {
            return None;
        }
        match record_hashes.get(&key).map(Vec::as_slice) {
            Some(&[only]) => Some(only),
            _ => None,
        }
    };

    // A work's files: those present before this scan, or all of them if
    // the work was already missing.
    let mut present: HashMap<i64, usize> = HashMap::new();
    let mut total: HashMap<i64, usize> = HashMap::new();
    for k in &known {
        *total.entry(k.work).or_default() += 1;
        if !k.missing {
            *present.entry(k.work).or_default() += 1;
        }
    }
    let files_of = |work: i64| match present.get(&work) {
        Some(&n) if n > 0 => n,
        _ => total.get(&work).copied().unwrap_or(0),
    };
    let counts = |k: &Known| !k.missing || present.get(&k.work).copied().unwrap_or(0) == 0;

    // How many of each old work's files each scanned work holds.
    let mut shares: HashMap<(usize, i64), usize> = HashMap::new();
    for (wi, work) in scan.works.iter().enumerate() {
        for chapter in &work.chapters {
            if let Some(i) = distinctive(chapter).filter(|&i| counts(&known[i])) {
                *shares.entry((wi, known[i].work)).or_default() += 1;
            }
        }
    }

    // Rule 2: a scanned work holding most of an old work's files is that
    // work. Distinctive files are in one scanned work each, so an old work
    // has at most one such holder.
    let mut work_ids: Vec<Option<i64>> = vec![None; scan.works.len()];
    let mut works_taken: HashSet<i64> = HashSet::new();
    for (wi, work) in scan.works.iter().enumerate() {
        let best = known_works
            .iter()
            .filter_map(|w| {
                let share = shares.get(&(wi, w.id)).copied().unwrap_or(0);
                (share * 2 > files_of(w.id)).then_some((share, w.path == work.path, w.id))
            })
            .max_by_key(|&(share, same_path, id)| (share, same_path, std::cmp::Reverse(id)));
        if let Some((_, _, id)) = best {
            work_ids[wi] = Some(id);
            works_taken.insert(id);
        }
    }
    // Rule 3: otherwise the old work at the same path, if no other scanned
    // work took it by content, and if it was present before this scan or
    // shares at least one distinctive file with the scanned work.
    for (wi, work) in scan.works.iter().enumerate() {
        if work_ids[wi].is_some() {
            continue;
        }
        let at_path = known_works
            .iter()
            .filter(|w| w.path == work.path && !works_taken.contains(&w.id))
            .filter(|w| !w.missing || shares.get(&(wi, w.id)).is_some_and(|&n| n > 0))
            .min_by_key(|w| (w.missing, w.id));
        if let Some(w) = at_path {
            work_ids[wi] = Some(w.id);
            works_taken.insert(w.id);
        }
    }

    // Write the works.
    let old_path: HashMap<i64, &PathBuf> = known_works.iter().map(|w| (w.id, &w.path)).collect();
    let mut targets: Vec<i64> = Vec::with_capacity(scan.works.len());
    for (wi, work) in scan.works.iter().enumerate() {
        let id = if let Some(id) = work_ids[wi] {
            if old_path.get(&id).is_some_and(|p| **p != work.path) {
                report.works_moved += 1;
            }
            tx.execute(
                "UPDATE works SET path = ?2, title = ?3, kind = ?4, missing_since = NULL
                 WHERE id = ?1 AND (path IS NOT ?2 OR title IS NOT ?3 OR kind IS NOT ?4
                                    OR missing_since IS NOT NULL)",
                params![id, path_to_blob(&work.path), work.title, work.kind.as_str()],
            )?;
            id
        } else {
            report.works_added += 1;
            tx.query_row(
                "INSERT INTO works (folder_id, kind, title, path) VALUES (?1, ?2, ?3, ?4)
                 RETURNING id",
                params![
                    folder,
                    work.kind.as_str(),
                    work.title,
                    path_to_blob(&work.path)
                ],
                |row| row.get(0),
            )?
        };
        targets.push(id);
    }

    // Chapters. Rule 4: distinctive content within the same work, for
    // every file first, so a path cannot take a record its content claims
    // elsewhere. Rule 5: then the same path within the same work.
    let mut claimed = vec![false; known.len()];
    let mut matches: Vec<Vec<Option<usize>>> = scan
        .works
        .iter()
        .map(|w| vec![None; w.chapters.len()])
        .collect();
    for (wi, work) in scan.works.iter().enumerate() {
        for (ci, chapter) in work.chapters.iter().enumerate() {
            if let Some(i) = distinctive(chapter)
                && known[i].work == targets[wi]
                && !claimed[i]
            {
                claimed[i] = true;
                matches[wi][ci] = Some(i);
            }
        }
    }
    let mut by_path: HashMap<(i64, &PathBuf), Vec<usize>> = HashMap::new();
    for (i, k) in known.iter().enumerate() {
        by_path.entry((k.work, &k.path)).or_default().push(i);
    }
    for (wi, work) in scan.works.iter().enumerate() {
        for (ci, chapter) in work.chapters.iter().enumerate() {
            if matches[wi][ci].is_some() {
                continue;
            }
            let pick = by_path
                .get(&(targets[wi], &chapter.file.path))
                .into_iter()
                .flatten()
                .copied()
                .filter(|&i| !claimed[i])
                .min_by_key(|&i| (known[i].missing, known[i].id));
            if let Some(i) = pick {
                claimed[i] = true;
                matches[wi][ci] = Some(i);
            }
        }
    }

    let mut volume_ids: HashMap<(i64, i64), i64> = HashMap::new();
    for (wi, work) in scan.works.iter().enumerate() {
        let work_id = targets[wi];
        for (ci, chapter) in work.chapters.iter().enumerate() {
            let volume = match chapter.volume {
                None => None,
                Some(number) => {
                    let number = i64::from(number.thousandths());
                    if let Some(&id) = volume_ids.get(&(work_id, number)) {
                        Some(id)
                    } else {
                        let id: i64 = tx.query_row(
                            "INSERT INTO volumes (work_id, number) VALUES (?1, ?2)
                             ON CONFLICT (work_id, number) DO UPDATE SET number = excluded.number
                             RETURNING id",
                            params![work_id, number],
                            |row| row.get(0),
                        )?;
                        volume_ids.insert((work_id, number), id);
                        Some(id)
                    }
                }
            };
            let number = number_to_sql(chapter.number);
            let file = &chapter.file;
            let size = size_to_sql(file.size)?;
            let modified = file.modified.as_millis();
            let hash = file.hash.as_bytes().as_slice();
            let extras = Extras::of(chapter);

            if let Some(i) = matches[wi][ci] {
                let k = &known[i];
                let same_extras = k.extras == extras;
                let same = same_extras
                    && k.volume == volume
                    && k.number == number
                    && k.title == chapter.title
                    && k.path == file.path
                    && k.size == size
                    && k.modified == modified
                    && k.hash == hash
                    && !k.missing;
                if !same {
                    tx.execute(
                        "UPDATE chapters SET volume_id = ?2, number = ?3, title = ?4, path = ?5,
                             size = ?6, modified = ?7, hash = ?8, missing_since = NULL
                         WHERE id = ?1",
                        params![
                            k.id,
                            volume,
                            number,
                            chapter.title,
                            path_to_blob(&file.path),
                            size,
                            modified,
                            hash
                        ],
                    )?;
                    if !same_extras {
                        write_extras(tx, k.id, &extras)?;
                    }
                    if k.path == file.path {
                        report.chapters_changed += 1;
                    } else {
                        report.chapters_moved += 1;
                    }
                }
            } else {
                let id: i64 = tx.query_row(
                    "INSERT INTO chapters
                         (work_id, volume_id, number, title, path, size, modified, hash)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) RETURNING id",
                    params![
                        work_id,
                        volume,
                        number,
                        chapter.title,
                        path_to_blob(&file.path),
                        size,
                        modified,
                        hash
                    ],
                    |row| row.get(0),
                )?;
                if extras != Extras::default_whole() {
                    write_extras(tx, id, &extras)?;
                }
                report.chapters_added += 1;
            }
        }
    }

    // Rule 6: what the scan did not see is missing; records and progress stay.
    for (i, k) in known.iter().enumerate() {
        if !claimed[i] && !k.missing {
            tx.execute(
                "UPDATE chapters SET missing_since = ?2 WHERE id = ?1",
                params![k.id, at.as_millis()],
            )?;
            report.chapters_missing += 1;
        }
    }
    for w in &known_works {
        if !works_taken.contains(&w.id) && !w.missing {
            tx.execute(
                "UPDATE works SET missing_since = ?2 WHERE id = ?1",
                params![w.id, at.as_millis()],
            )?;
            report.works_missing += 1;
        }
    }
    tx.execute(
        "DELETE FROM volumes
         WHERE work_id IN (SELECT id FROM works WHERE folder_id = ?1)
           AND id NOT IN (SELECT volume_id FROM chapters WHERE volume_id IS NOT NULL)",
        [folder],
    )?;
    Ok(report)
}

impl Store {
    /// Merges the result of scanning one folder, in one transaction.
    ///
    /// Running it again with the same scan changes nothing. Records are
    /// matched by the rules in the
    /// [crate documentation](crate#how-a-scan-is-matched-to-stored-records), and
    /// records missing from the scan get `missing_since = at` instead of
    /// being deleted. Paths are normalised first, so `/lib/` and `/lib`
    /// are the same folder.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the folder is not absolute or contains `..`, a
    /// path in the scan leaves the folder, or a path appears twice.
    pub fn upsert_library(&self, scan: ScannedLibrary, at: Timestamp) -> Result<ScanReport> {
        let scan = normalize(scan)?;
        self.write(move |tx| merge(tx, &scan, at))
    }

    /// Removes a library folder and everything under it, progress, tracker
    /// links and pending updates included. Returns whether it existed.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn remove_folder(&self, folder: FolderId) -> Result<bool> {
        self.write(move |tx| {
            Ok(tx.execute("DELETE FROM folders WHERE id = ?1", [folder.raw()])? > 0)
        })
    }

    /// Every library folder, oldest first.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn folders(&self) -> Result<Vec<LibraryFolder>> {
        self.read(|tx| {
            let mut stmt = tx.prepare("SELECT id, path FROM folders ORDER BY id")?;
            let rows = stmt.query_map([], |row| {
                Ok(LibraryFolder {
                    id: FolderId::from_raw(row.get(0)?),
                    path: blob_to_path(row.get(1)?),
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Works present on disk, by title; in one folder, or in all of them.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn works(&self, folder: Option<FolderId>) -> Result<Vec<Work>> {
        self.read(|tx| {
            let sql = format!(
                "SELECT {WORK_COLUMNS} FROM works
                 WHERE missing_since IS NULL AND (?1 IS NULL OR folder_id = ?1)
                 ORDER BY title COLLATE NOCASE, id"
            );
            query_works(tx, &sql, [folder.map(FolderId::raw)])
        })
    }

    /// One work, present or missing.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn work(&self, work: WorkId) -> Result<Option<Work>> {
        self.read(|tx| {
            let sql = format!("SELECT {WORK_COLUMNS} FROM works WHERE id = ?1");
            Ok(query_works(tx, &sql, [work.raw()])?.pop())
        })
    }

    /// A work's volumes, by number.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn volumes(&self, work: WorkId) -> Result<Vec<Volume>> {
        self.read(|tx| {
            let mut stmt = tx.prepare(
                "SELECT id, work_id, number FROM volumes WHERE work_id = ?1 ORDER BY number",
            )?;
            let raws = stmt
                .query_map([work.raw()], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            raws.into_iter()
                .map(|(id, work, number)| {
                    Ok(Volume {
                        id: VolumeId::from_raw(id),
                        work: WorkId::from_raw(work),
                        number: number_from_sql(Some(number))?
                            .ok_or_else(|| Error::Invalid("volume without a number".into()))?,
                    })
                })
                .collect()
        })
    }

    /// A work's chapters present on disk, in reading order: by volume, then
    /// chapter number, then path; unnumbered ones last.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn chapters(&self, work: WorkId) -> Result<Vec<Chapter>> {
        self.read(|tx| {
            let sql = format!(
                "SELECT {CHAPTER_COLUMNS} FROM chapters c
                 LEFT JOIN volumes v ON v.id = c.volume_id
                 WHERE c.work_id = ?1 AND c.missing_since IS NULL
                 ORDER BY v.number NULLS LAST, c.number NULLS LAST, c.path"
            );
            let mut stmt = tx.prepare(&sql)?;
            let raws = stmt
                .query_map([work.raw()], raw_chapter)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            raws.into_iter().map(chapter_from_raw).collect()
        })
    }

    /// One chapter, present or missing.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn chapter(&self, chapter: ChapterId) -> Result<Option<Chapter>> {
        self.read(|tx| {
            let sql = format!("SELECT {CHAPTER_COLUMNS} FROM chapters c WHERE c.id = ?1");
            tx.query_row(&sql, [chapter.raw()], raw_chapter)
                .optional()?
                .map(chapter_from_raw)
                .transpose()
        })
    }

    /// How a chapter's hash was taken and, for an episode, its season and
    /// the subtitle and audio files beside it, by path. `None` if the
    /// chapter does not exist.
    ///
    /// # Errors
    ///
    /// Database errors, or [`Error::Invalid`] for a stored value out of range.
    pub fn chapter_extras(&self, chapter: ChapterId) -> Result<Option<ChapterExtras>> {
        self.read(|tx| {
            let row: Option<(i64, Option<i64>)> = tx
                .query_row(
                    "SELECT hash_scheme, season FROM chapters WHERE id = ?1",
                    [chapter.raw()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((scheme, season)) = row else {
                return Ok(None);
            };
            let mut stmt = tx.prepare(
                "SELECT path, role, language, label FROM chapter_companions
                 WHERE chapter_id = ?1 ORDER BY path",
            )?;
            let rows = stmt
                .query_map([chapter.raw()], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<rusqlite::Result<Vec<CompanionRow>>>()?;
            let companions = rows
                .into_iter()
                .map(|(path, role, language, label)| {
                    Ok(Companion {
                        path: blob_to_path(path),
                        role: role
                            .parse()
                            .map_err(|e: domain::ParseError| Error::Invalid(e.to_string()))?,
                        language,
                        label,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(Some(ChapterExtras {
                hash_scheme: u8::try_from(scheme)
                    .ok()
                    .and_then(HashScheme::from_code)
                    .ok_or_else(|| Error::Invalid(format!("stored hash scheme {scheme}")))?,
                season: season
                    .map(|s| to_u32(s, "season").map(Season::new))
                    .transpose()?,
                companions,
            }))
        })
    }
}
