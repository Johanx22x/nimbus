// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Anime placement (M3 plan, scope 13): the files of a complete anime
//! download put into the anime folder, by the rules of ADR 0020 that
//! [`super`] keeps for manga (intent first, a temporary file created new,
//! a clone or a copy, a rename that never replaces, the record).
//!
//! What is placed, and how each file is told:
//!
//! - **Videos** by their first bytes on the open file that is then
//!   copied: Matroska, `WebM` or MP4 ([`media::sniff`]), whatever their
//!   extension says, and placed with the extension of the container
//!   found. Named by the work and our numbers ([`names::episode`]):
//!   those [`AnimeFile`] records when it has episodes, else what
//!   [`parser::anime`] reads in the file name, with the season of the
//!   nearest torrent folder that gives one, as the scanner does.
//! - **Subtitles and audio** (the scanner's extensions) paired with one
//!   video of the torrent: [`AnimeFile::companion_of`] when it is
//!   recorded, else the scanner's own rules ([`video::pair`]). Placed only
//!   when that video was placed, within the scanner's size caps, and when
//!   their first bytes are their format; next to the video, under its
//!   placed stem with their label and language ([`names::companion`]),
//!   so a scan pairs them back the same way.
//! - **Fonts** (`.ttf`, `.otf`, `.ttc`, at most [`MAX_FONT_BYTES`], told
//!   by their first four bytes) only into the work's `Fonts/` folder, and
//!   only once a video of the download is placed.
//! - Anything else, or anything that fails its check, is marked
//!   unreadable and stays in the engine's copy.

use std::fs::File;
use std::io::{self, Read as _};
use std::os::fd::OwnedFd;
use std::path::{Component, Path, PathBuf};

use domain::download::{AnimeFile, DownloadFile, FileStatus};
use domain::episode::Season;
use domain::library::{CompanionRole, Number};
use domain::media;
use parser::anime;
use parser::manga::Confidence;
use rustix::io::Errno;

use super::names::{self, EpisodeNumbers};
use super::{
    Job, PlaceError, Placement, errno, extension, file_name, io_error, open_rel_dir, open_source,
};
use crate::services::scan::video::{self, Class, Target, Targets};

/// Largest font file placed.
pub const MAX_FONT_BYTES: u64 = 64 << 20;

/// What one file of an anime torrent is, by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sort {
    Video,
    Companion(CompanionRole),
    Font,
    Other,
}

fn sort(f: &DownloadFile) -> Sort {
    match video::class(&file_name(&f.rel_path)) {
        Some(Class::Video) => Sort::Video,
        Some(Class::Companion(role)) => Sort::Companion(role),
        Some(Class::Left)
            if extension(&f.rel_path).is_some_and(|e| video::FONTS.contains(&e.as_str())) =>
        {
            Sort::Font
        }
        _ => Sort::Other,
    }
}

/// Whether the first bytes of a font are a TrueType, OpenType or
/// TrueType collection header.
fn looks_like_font(head: &[u8]) -> bool {
    matches!(
        head.get(..4),
        Some([0, 1, 0, 0] | b"true" | b"OTTO" | b"ttcf")
    )
}

/// The first `len` bytes of the engine's open file, fewer only at its
/// end. [`super::put`] goes back to its start before copying.
fn head(file: &File, len: usize) -> Result<Vec<u8>, PlaceError> {
    let mut out = Vec::with_capacity(len);
    file.take(len as u64)
        .read_to_end(&mut out)
        .map_err(io_error("read a downloaded file"))?;
    Ok(out)
}

/// The engine's file at `source`, open, when it is a regular file of
/// `size` bytes; `None` when something else has its name, as a link,
/// which is never followed.
fn open_regular(source: &Path, size: u64) -> Result<Option<File>, PlaceError> {
    let meta = std::fs::symlink_metadata(source).map_err(io_error("read a downloaded file"))?;
    if !meta.is_file() {
        return Ok(None);
    }
    open_source(source, size).map(Some)
}

/// The name without its last extension.
fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// Our numbers for the video `f`: those its record gives when it has
/// episodes (they are our parser's, or a match made on them), else the
/// file name's, with the season of the nearest torrent folder that gives
/// one when the name has none.
fn numbers_of(f: &DownloadFile) -> EpisodeNumbers {
    let name = file_name(&f.rel_path);
    let parsed = anime::parse(&name);
    if let Some(AnimeFile {
        season,
        episodes: episodes @ Some(_),
        ..
    }) = f.anime
    {
        return EpisodeNumbers {
            kind: parsed.kind,
            season,
            episodes,
            sure: true,
        };
    }
    let (season, episodes) = parser::episodes::file_numbers(&parsed);
    let season = season.or_else(|| folder_season(&f.rel_path));
    EpisodeNumbers {
        kind: parsed.kind,
        season,
        episodes,
        sure: parsed
            .episodes
            .is_some_and(|p| p.confidence >= Confidence::Medium),
    }
}

/// The season the nearest folder of `rel` (in the torrent) gives.
fn folder_season(rel: &Path) -> Option<Season> {
    rel.parent()?
        .ancestors()
        .take_while(|d| !d.as_os_str().is_empty())
        .find_map(|d| d.file_name()?.to_str().and_then(video::folder_season))
}

/// What pairing knows of one video of the torrent.
struct Known {
    index: u32,
    dir: PathBuf,
    stem: String,
    number: Option<Number>,
    season: Option<Season>,
}

impl Known {
    fn of(f: &DownloadFile) -> Self {
        let numbers = numbers_of(f);
        Self {
            index: f.index,
            dir: f.rel_path.parent().unwrap_or(Path::new("")).to_owned(),
            stem: stem(&file_name(&f.rel_path)).to_owned(),
            number: numbers
                .episodes
                .filter(|_| numbers.kind == anime::Kind::Regular)
                .map(|e| e.start().number()),
            season: numbers.season,
        }
    }
}

/// The index of the video companion `f` goes with, and what of its name
/// is not that video's.
fn companion_of<'a>(f: &DownloadFile, name: &'a str, known: &[Known]) -> Option<(u32, &'a str)> {
    if let Some(index) = f.anime.and_then(|a| a.companion_of) {
        let video = known.iter().find(|k| k.index == index)?;
        let ext_len = extension(Path::new(name)).map_or(0, |e| e.len() + 1);
        let suffix = name
            .strip_prefix(video.stem.as_str())
            .and_then(|rest| rest.strip_prefix('.'))
            .and_then(|rest| rest.get(..rest.len().saturating_sub(ext_len)))
            .unwrap_or_else(|| video::loose_suffix(name));
        return Some((index, suffix));
    }
    let targets = Targets::new(
        known
            .iter()
            .map(|k| Target {
                dir: &k.dir,
                stem: &k.stem,
                number: k.number,
                season: k.season,
            })
            .collect(),
    );
    video::pair(&targets, &f.rel_path, name).map(|(i, suffix)| (known[i].index, suffix))
}

impl Placement {
    /// Places the pending files of an anime download (see the [module
    /// documentation](self)): videos first, then the subtitles and audio
    /// of the videos placed, then the fonts.
    pub(super) fn place_anime(
        &self,
        job: &Job<'_>,
        files: &[DownloadFile],
    ) -> Result<(), PlaceError> {
        let id = job.download.id;
        for f in files.iter().filter(|f| f.status == FileStatus::Pending) {
            match sort(f) {
                Sort::Video => self.place_video(job, f)?,
                Sort::Other => self.mark_unreadable(id, f.index)?,
                Sort::Companion(_) | Sort::Font => {}
            }
        }
        // What the videos became, this run or before.
        let files = self.store.download_files(id)?;
        let known: Vec<Known> = files
            .iter()
            .filter(|f| f.selected && sort(f) == Sort::Video)
            .map(Known::of)
            .collect();
        for f in files.iter().filter(|f| f.status == FileStatus::Pending) {
            if let Sort::Companion(role) = sort(f) {
                self.place_companion(job, f, role, &files, &known)?;
            }
        }
        let any_video = files
            .iter()
            .any(|f| f.status == FileStatus::Placed && sort(f) == Sort::Video);
        // Made at the first font that passes, so no folder is made for
        // fonts that are all refused.
        let rel = Path::new(job.work_name).join(names::FONTS);
        let mut folder: Option<Option<OwnedFd>> = None;
        for f in files.iter().filter(|f| f.status == FileStatus::Pending) {
            if sort(f) != Sort::Font {
                continue;
            }
            let Some(source) = checked_font(job, f, any_video)? else {
                self.mark_unreadable(id, f.index)?;
                continue;
            };
            if folder.is_none() {
                folder =
                    Some(self.dir_at(job.download.kind, job.root, job.work, names::FONTS, &rel)?);
            }
            match folder.as_ref().and_then(Option::as_ref) {
                Some(dir) => {
                    let ext = extension(&f.rel_path).unwrap_or_default();
                    let stem = names::font(&file_name(&f.rel_path));
                    self.place_open(job, f, &source, dir, &rel, &stem, &ext)?;
                }
                // Something else holds the name `Fonts`: fonts go nowhere
                // else.
                None => self.mark_unreadable(id, f.index)?,
            }
        }
        Ok(())
    }

    /// Places the video `f` if its first bytes are a container the player
    /// is given, else marks it unreadable.
    fn place_video(&self, job: &Job<'_>, f: &DownloadFile) -> Result<(), PlaceError> {
        let Some(source) = open_regular(&job.engine.join(&f.rel_path), f.size)? else {
            return self.mark_unreadable(job.download.id, f.index);
        };
        let Some(container) = media::sniff(&head(&source, media::SNIFF_LEN)?) else {
            tracing::info!("a downloaded video is not Matroska, WebM or MP4");
            return self.mark_unreadable(job.download.id, f.index);
        };
        let name = names::episode(job.work_name, &numbers_of(f), &file_name(&f.rel_path));
        let ext = container.extension();
        match &name.folder {
            None => self.place_open(
                job,
                f,
                &source,
                job.work,
                Path::new(job.work_name),
                &name.stem,
                ext,
            ),
            Some(base) => {
                let (dir, rel) = self.sub_dir(job, base)?;
                self.place_open(job, f, &source, &dir, &rel, &name.stem, ext)
            }
        }
    }

    /// The folder `base` in the work folder (`Season 02`, `Specials`),
    /// created if missing; ` (2)` and on when something else has the
    /// name.
    fn sub_dir(&self, job: &Job<'_>, base: &str) -> Result<(OwnedFd, PathBuf), PlaceError> {
        for n in 1..=names::MAX_SUFFIX {
            let name = names::attempt(base, n, "");
            let rel = Path::new(job.work_name).join(&name);
            if let Some(fd) = self.dir_at(job.download.kind, job.root, job.work, &name, &rel)? {
                return Ok((fd, rel));
            }
        }
        Err(PlaceError::Io(
            "find a free folder name",
            io::ErrorKind::AlreadyExists,
        ))
    }

    /// Places the subtitle or audio file `f` next to its placed video,
    /// or marks it unreadable: without a placed video, over its size cap,
    /// or not its format.
    fn place_companion(
        &self,
        job: &Job<'_>,
        f: &DownloadFile,
        role: CompanionRole,
        files: &[DownloadFile],
        known: &[Known],
    ) -> Result<(), PlaceError> {
        let id = job.download.id;
        let name = file_name(&f.rel_path);
        let placed = companion_of(f, &name, known).and_then(|(index, suffix)| {
            let video = files.iter().find(|v| v.index == index)?;
            let path = &video.placed.as_ref()?.path;
            let video_stem = path.file_stem()?.to_str()?;
            Some((path.parent()?.to_owned(), video_stem.to_owned(), suffix))
        });
        let Some((dir_rel, video_stem, suffix)) = placed else {
            return self.mark_unreadable(id, f.index);
        };
        let ext = extension(&f.rel_path).unwrap_or_default();
        if !video::companion_size_ok(role, f.size) {
            return self.mark_unreadable(id, f.index);
        }
        let Some(source) = open_regular(&job.engine.join(&f.rel_path), f.size)? else {
            return self.mark_unreadable(id, f.index);
        };
        if !video::companion_head_ok(role, &ext, &head(&source, video::companion_head_len(role))?) {
            tracing::info!(
                "a downloaded {} file is not what its name says",
                role.as_str()
            );
            return self.mark_unreadable(id, f.index);
        }
        // Each step opened without following a link: the video's folder
        // is one placement made or found as a folder.
        if !within_work(&dir_rel, job.work_name) {
            return self.mark_unreadable(id, f.index);
        }
        let dir = match open_rel_dir(job.root, &dir_rel) {
            Ok(dir) => dir,
            // The video's folder went, or something else has its name now,
            // since the video was placed: the companion stays in the
            // engine's copy, and the rest is placed.
            Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => {
                return self.mark_unreadable(id, f.index);
            }
            Err(e) => return Err(errno("open a work folder")(e)),
        };
        self.place_named(job, f, &source, &dir, &dir_rel, |n| {
            names::attempt(&names::companion(&video_stem, suffix, n), 1, &ext)
        })
    }
}

/// The engine's font file `f`, open, when it may be placed: a video
/// of the download is placed (`any_video`), and it is within
/// [`MAX_FONT_BYTES`] and starts as a font does.
fn checked_font(
    job: &Job<'_>,
    f: &DownloadFile,
    any_video: bool,
) -> Result<Option<File>, PlaceError> {
    if !any_video || f.size == 0 || f.size > MAX_FONT_BYTES {
        return Ok(None);
    }
    let Some(source) = open_regular(&job.engine.join(&f.rel_path), f.size)? else {
        return Ok(None);
    };
    if !looks_like_font(&head(&source, 4)?) {
        tracing::info!("a downloaded font is not a font");
        return Ok(None);
    }
    Ok(Some(source))
}

/// Whether `rel` is the work folder `work` or a folder inside it, with
/// nothing but plain names.
fn within_work(rel: &Path, work: &str) -> bool {
    let mut parts = rel.components();
    parts.next() == Some(Component::Normal(work.as_ref()))
        && parts.all(|c| matches!(c, Component::Normal(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fonts_are_told_by_their_first_bytes() {
        assert!(looks_like_font(&[0, 1, 0, 0, 9]));
        assert!(looks_like_font(b"OTTO"));
        assert!(looks_like_font(b"ttcf\0"));
        assert!(looks_like_font(b"true"));
        assert!(!looks_like_font(b"OTT"));
        assert!(!looks_like_font(b"MZ\x90\0"));
        assert!(!looks_like_font(b"#!/bin/sh"));
    }

    #[test]
    fn the_work_folder_bounds_a_companions_folder() {
        assert!(within_work(Path::new("Kite"), "Kite"));
        assert!(within_work(Path::new("Kite/Season 02"), "Kite"));
        assert!(!within_work(Path::new("Other/Season 02"), "Kite"));
        assert!(!within_work(Path::new("Kite/../x"), "Kite"));
        assert!(!within_work(Path::new(""), "Kite"));
    }
}
