// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Library folders, works, volumes and chapters, and merging a scan into
//! them.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use domain::ids::{ChapterId, FolderId, VolumeId, WorkId};
use domain::library::{Chapter, ChapterFile, LibraryFolder, ScannedLibrary, Volume, Work};
use domain::time::Timestamp;
use rusqlite::{OptionalExtension, Row, Transaction, params};

use crate::codec::{
    blob_to_path, check_relative, hash_from_blob, number_from_sql, number_to_sql, path_to_blob,
    size_from_sql, size_to_sql,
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

fn validate(scan: &ScannedLibrary) -> Result<()> {
    if !scan.folder.is_absolute() {
        return Err(Error::Invalid(format!(
            "library folder {} is not an absolute path",
            scan.folder.display()
        )));
    }
    let mut works = HashSet::new();
    let mut chapters = HashSet::new();
    for work in &scan.works {
        check_relative(&work.path)?;
        if !works.insert(&work.path) {
            return Err(Error::Invalid(format!(
                "work {} appears twice in the scan",
                work.path.display()
            )));
        }
        for chapter in &work.chapters {
            check_relative(&chapter.file.path)?;
            size_to_sql(chapter.file.size)?;
            if !chapters.insert(&chapter.file.path) {
                return Err(Error::Invalid(format!(
                    "file {} appears twice in the scan",
                    chapter.file.path.display()
                )));
            }
        }
    }
    Ok(())
}

/// Merges a scan into the folder's records, in one transaction.
///
/// Matching, in order: a work or chapter at the same path is the same
/// record; then a chapter whose content hash matches a record that is no
/// longer at its old path is that record, moved; a new work whose chapters
/// were matched that way takes over their old work. Anything left over is
/// new, and records not seen are marked missing.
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
    let mut known_works: HashMap<PathBuf, i64> = HashMap::new();
    let mut work_missing: HashMap<i64, bool> = HashMap::new();
    {
        let mut stmt =
            tx.prepare("SELECT id, path, missing_since FROM works WHERE folder_id = ?1")?;
        let rows = stmt.query_map([folder], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })?;
        for row in rows {
            let (id, path, missing) = row?;
            known_works.insert(blob_to_path(path), id);
            work_missing.insert(id, missing.is_some());
        }
    }
    let known: Vec<Known> = {
        let sql = format!(
            "SELECT {CHAPTER_COLUMNS} FROM chapters c JOIN works w ON w.id = c.work_id
             WHERE w.folder_id = ?1 ORDER BY c.id"
        );
        let mut stmt = tx.prepare(&sql)?;
        stmt.query_map([folder], raw_chapter)?
            .map(|raw| {
                let (id, work, volume, number, title, path, size, modified, hash, missing) = raw?;
                Ok(Known {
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
    let by_path: HashMap<&PathBuf, usize> = known
        .iter()
        .enumerate()
        .map(|(i, k)| (&k.path, i))
        .collect();

    // Pass 1: same path, same chapter.
    let mut claimed = vec![false; known.len()];
    let mut matches: Vec<Vec<Option<usize>>> = scan
        .works
        .iter()
        .map(|work| {
            work.chapters
                .iter()
                .map(|c| {
                    let found = by_path.get(&c.file.path).copied();
                    if let Some(i) = found {
                        claimed[i] = true;
                    }
                    found
                })
                .collect()
        })
        .collect();

    // Records not at their old path, by content hash, oldest first.
    let mut by_hash: HashMap<&[u8], Vec<usize>> = HashMap::new();
    for (i, k) in known.iter().enumerate() {
        if !claimed[i] {
            by_hash.entry(k.hash.as_slice()).or_default().push(i);
        }
    }

    // Works: same path first, then the old work of their moved chapters.
    let mut work_ids: Vec<Option<i64>> = scan
        .works
        .iter()
        .map(|w| known_works.get(&w.path).copied())
        .collect();
    let mut works_taken: HashSet<i64> = work_ids.iter().flatten().copied().collect();
    for (wi, work) in scan.works.iter().enumerate() {
        if work_ids[wi].is_some() {
            continue;
        }
        let mut votes: HashMap<i64, usize> = HashMap::new();
        for (ci, chapter) in work.chapters.iter().enumerate() {
            if matches[wi][ci].is_some() {
                continue;
            }
            let candidates = by_hash.get(chapter.file.hash.as_bytes().as_slice());
            for &i in candidates.into_iter().flatten() {
                if !works_taken.contains(&known[i].work) {
                    *votes.entry(known[i].work).or_default() += 1;
                }
            }
        }
        // Most shared files wins; ties go to the oldest work.
        let best = votes
            .into_iter()
            .max_by_key(|&(id, count)| (count, std::cmp::Reverse(id)))
            .map(|(id, _)| id);
        if let Some(id) = best {
            tx.execute(
                "UPDATE works SET path = ?2 WHERE id = ?1",
                params![id, path_to_blob(&work.path)],
            )?;
            works_taken.insert(id);
            work_ids[wi] = Some(id);
            report.works_moved += 1;
        }
    }

    let mut volume_ids: HashMap<(i64, i64), i64> = HashMap::new();
    let mut seen_works: HashSet<i64> = HashSet::new();
    for (wi, work) in scan.works.iter().enumerate() {
        let work_id = if let Some(id) = work_ids[wi] {
            tx.execute(
                "UPDATE works SET title = ?2, kind = ?3, missing_since = NULL
                 WHERE id = ?1 AND (title IS NOT ?2 OR kind IS NOT ?3 OR missing_since IS NOT NULL)",
                params![id, work.title, work.kind.as_str()],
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
        seen_works.insert(work_id);

        for (ci, chapter) in work.chapters.iter().enumerate() {
            // Pass 2: a moved file, preferring a record of the same work.
            let mut moved = false;
            if matches[wi][ci].is_none() {
                let candidates = by_hash
                    .get(chapter.file.hash.as_bytes().as_slice())
                    .map_or(&[][..], Vec::as_slice);
                let pick = candidates
                    .iter()
                    .copied()
                    .filter(|&i| !claimed[i])
                    .min_by_key(|&i| known[i].work != work_id);
                if let Some(i) = pick {
                    claimed[i] = true;
                    matches[wi][ci] = Some(i);
                    moved = true;
                }
            }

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

            if let Some(i) = matches[wi][ci] {
                let k = &known[i];
                let same = k.work == work_id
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
                        "UPDATE chapters SET work_id = ?2, volume_id = ?3, number = ?4,
                                 title = ?5, path = ?6, size = ?7, modified = ?8, hash = ?9,
                                 missing_since = NULL
                             WHERE id = ?1",
                        params![
                            k.id,
                            work_id,
                            volume,
                            number,
                            chapter.title,
                            path_to_blob(&file.path),
                            size,
                            modified,
                            hash
                        ],
                    )?;
                    if moved {
                        report.chapters_moved += 1;
                    } else {
                        report.chapters_changed += 1;
                    }
                }
            } else {
                tx.execute(
                    "INSERT INTO chapters
                             (work_id, volume_id, number, title, path, size, modified, hash)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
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
                )?;
                report.chapters_added += 1;
            }
        }
    }

    // What the scan did not see is missing; its records and progress stay.
    for (i, k) in known.iter().enumerate() {
        if !claimed[i] && !k.missing {
            tx.execute(
                "UPDATE chapters SET missing_since = ?2 WHERE id = ?1",
                params![k.id, at.as_millis()],
            )?;
            report.chapters_missing += 1;
        }
    }
    for (&id, &missing) in &work_missing {
        if !seen_works.contains(&id) && !missing {
            tx.execute(
                "UPDATE works SET missing_since = ?2 WHERE id = ?1",
                params![id, at.as_millis()],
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
    /// Running it again with the same scan changes nothing. A file that was
    /// renamed or moved within the folder is recognised by its content
    /// hash and keeps its id and progress. Records missing from the scan
    /// get `missing_since = at` instead of being deleted.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the folder is not absolute, a path in the scan
    /// leaves the folder, or a path appears twice.
    pub fn upsert_library(&self, scan: ScannedLibrary, at: Timestamp) -> Result<ScanReport> {
        validate(&scan)?;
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
}
