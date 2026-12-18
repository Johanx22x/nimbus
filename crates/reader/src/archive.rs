// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! ZIP archives read under limits, and the CBZ page source on top.
//!
//! The archive is never extracted: entries are read into memory one at a
//! time, after the whole central directory has been checked.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use zip::CompressionMethod;
use zip::ZipArchive;

use crate::error::from_zip;
use crate::natural::natural_cmp;
use crate::source::{check_index, is_hidden, is_image_name};
use crate::{BookLimits, Page, PageSource, ReaderError};

/// General-purpose flag bit 11: the name is UTF-8 (APPNOTE 4.4.4).
const FLAG_UTF8: u16 = 0x0800;

/// Anything an archive can be read from.
pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

/// One checked file entry of an archive.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub(crate) name: Arc<str>,
    index: usize,
    pub(crate) size: u64,
}

/// A ZIP archive whose central directory passed every limit.
pub(crate) struct GuardedZip {
    archive: Mutex<ZipArchive<Box<dyn ReadSeek>>>,
    /// Every file entry, in archive order. Directories and symbolic links
    /// are left out: they are never read.
    entries: Vec<Entry>,
    /// Entry position by name; the first entry wins for duplicate names.
    by_name: HashMap<Arc<str>, usize>,
    limits: BookLimits,
}

impl GuardedZip {
    pub(crate) fn open(path: &Path, limits: BookLimits) -> Result<Self, ReaderError> {
        let file = File::open(path)?;
        Self::new(Box::new(BufReader::new(file)), limits)
    }

    pub(crate) fn new(
        mut reader: Box<dyn ReadSeek>,
        limits: BookLimits,
    ) -> Result<Self, ReaderError> {
        // The ZIP library holds the whole central directory in memory, so
        // its declared size and entry count are checked before parsing.
        if let Some(directory) = directory_info(&mut reader)? {
            check_directory(directory, limits)?;
        }
        reader.seek(SeekFrom::Start(0))?;
        let archive = ZipArchive::new(reader).map_err(|e| from_zip(e, ""))?;
        let count = archive.len() as u64;
        if count > limits.max_entries {
            return Err(ReaderError::TooManyEntries {
                count,
                limit: limits.max_entries,
            });
        }

        let mut entries = Vec::new();
        let mut total: u64 = 0;
        for index in 0..archive.len() {
            let data = archive.by_index_data(index).map_err(|e| from_zip(e, ""))?;
            check_name_encoding(data.name_raw(), data.flags().as_u16())?;
            let name = data.name().map_err(|e| from_zip(e, ""))?.into_owned();
            check_path(&name)?;
            if data.is_dir() || data.is_symlink() {
                continue;
            }

            let size = data.size();
            total = total.saturating_add(size);
            if total > limits.max_total_uncompressed {
                return Err(ReaderError::TotalSizeTooLarge {
                    total,
                    limit: limits.max_total_uncompressed,
                });
            }
            if size > limits.ratio_check_min_size
                && size / data.compressed_size().max(1) > limits.max_compression_ratio
            {
                return Err(ReaderError::CompressionRatio {
                    name,
                    limit: limits.max_compression_ratio,
                });
            }
            if size > limits.max_entry_size {
                return Err(ReaderError::EntryTooLarge {
                    name,
                    size,
                    limit: limits.max_entry_size,
                });
            }
            entries.push(Entry {
                name: Arc::from(name),
                index,
                size,
            });
        }

        let mut by_name = HashMap::with_capacity(entries.len());
        for (position, entry) in entries.iter().enumerate() {
            by_name.entry(Arc::clone(&entry.name)).or_insert(position);
        }
        Ok(Self {
            archive: Mutex::new(archive),
            entries,
            by_name,
            limits,
        })
    }

    pub(crate) fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The position in [`GuardedZip::entries`] of the entry called `name`.
    pub(crate) fn position(&self, name: &str) -> Option<usize> {
        self.by_name.get(name).copied()
    }

    /// Reads one entry, refusing more bytes than `cap` or than declared.
    pub(crate) fn read(&self, entry: &Entry, cap: u64) -> Result<Vec<u8>, ReaderError> {
        let cap = cap.min(self.limits.max_entry_size);
        if entry.size > cap {
            return Err(ReaderError::EntryTooLarge {
                name: entry.name.to_string(),
                size: entry.size,
                limit: cap,
            });
        }
        // A poisoned lock only means another reader panicked mid-read; the
        // archive handle is re-positioned on every read, so it is reusable.
        let mut archive = self.archive.lock().unwrap_or_else(PoisonError::into_inner);
        let mut file = archive
            .by_index(entry.index)
            .map_err(|e| from_zip(e, &entry.name))?;
        if file.encrypted() {
            return Err(ReaderError::Encrypted {
                name: entry.name.to_string(),
            });
        }
        if !matches!(
            file.compression(),
            CompressionMethod::Stored | CompressionMethod::Deflated
        ) {
            return Err(ReaderError::UnsupportedCompression {
                name: entry.name.to_string(),
            });
        }

        // `size` is at most `cap`, a few tens of MiB, so it fits in usize.
        let mut bytes = Vec::with_capacity(usize::try_from(entry.size).unwrap_or(0));
        // One byte more than declared, to catch a header that lies.
        let read = (&mut file)
            .take(entry.size + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| match e.kind() {
                io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => {
                    ReaderError::MalformedArchive(format!("entry {:?}: {e}", entry.name))
                }
                _ => ReaderError::Io(e),
            })?;
        if read as u64 != entry.size {
            return Err(ReaderError::SizeMismatch {
                name: entry.name.to_string(),
            });
        }
        Ok(bytes)
    }
}

/// What the end of central directory record declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirectoryInfo {
    pub(crate) entries: u64,
    pub(crate) size: u64,
}

fn check_directory(directory: DirectoryInfo, limits: BookLimits) -> Result<(), ReaderError> {
    if directory.entries > limits.max_entries {
        return Err(ReaderError::TooManyEntries {
            count: directory.entries,
            limit: limits.max_entries,
        });
    }
    if directory.size > limits.max_directory_size {
        return Err(ReaderError::DirectoryTooLarge {
            size: directory.size,
            limit: limits.max_directory_size,
        });
    }
    Ok(())
}

/// The end of central directory record: 22 bytes plus a comment of up to
/// 65,535 (APPNOTE 4.3.16).
const EOCD_SEARCH: u64 = 22 + 0xffff;

/// Reads the entry count and central directory size that the last end of
/// central directory record declares, following the ZIP64 record when
/// the classic fields are saturated. `None` when no record is found: the
/// ZIP library then reports the archive as malformed.
///
/// A hostile file can declare less than its directory holds, but the ZIP
/// library reads only the declared count, so its memory stays bounded.
pub(crate) fn directory_info(reader: &mut dyn ReadSeek) -> io::Result<Option<DirectoryInfo>> {
    let len = reader.seek(SeekFrom::End(0))?;
    let start = len.saturating_sub(EOCD_SEARCH);
    reader.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    reader.take(EOCD_SEARCH).read_to_end(&mut tail)?;
    let Some(at) = tail
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .filter(|&at| at + 22 <= tail.len())
    else {
        return Ok(None);
    };
    let le16 = |b: &[u8]| u64::from(u16::from_le_bytes([b[0], b[1]]));
    let le32 = |b: &[u8]| u64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let le64 = |b: &[u8]| u64::from_le_bytes(b[..8].try_into().unwrap_or([0; 8]));
    let mut info = DirectoryInfo {
        entries: le16(&tail[at + 10..]),
        size: le32(&tail[at + 12..]),
    };
    let saturated = info.entries == 0xffff || info.size == 0xffff_ffff;
    // The ZIP64 locator sits right before the classic record.
    if saturated && at >= 20 && &tail[at - 20..at - 16] == b"PK\x06\x07" {
        let record = le64(&tail[at - 12..]);
        let mut zip64 = [0u8; 56];
        reader.seek(SeekFrom::Start(record))?;
        if reader.read_exact(&mut zip64).is_ok() && &zip64[..4] == b"PK\x06\x06" {
            info = DirectoryInfo {
                entries: le64(&zip64[32..]),
                size: le64(&zip64[40..]),
            };
        }
    }
    Ok(Some(info))
}

/// Refuses a name that the UTF-8 flag marks as UTF-8 but is not. Names
/// without the flag are old archives in CP437, the ZIP default, which the
/// ZIP library decodes.
fn check_name_encoding(raw: &[u8], flags: u16) -> Result<(), ReaderError> {
    if flags & FLAG_UTF8 != 0 && std::str::from_utf8(raw).is_err() {
        return Err(ReaderError::NonUtf8Name {
            name: String::from_utf8_lossy(raw).into_owned(),
        });
    }
    Ok(())
}

/// Refuses names that are absolute, climb out of the root, or carry a NUL.
fn check_path(name: &str) -> Result<(), ReaderError> {
    let bytes = name.as_bytes();
    let absolute = name.starts_with(['/', '\\'])
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':');
    let climbs = name.split(['/', '\\']).any(|part| part == "..");
    if absolute || climbs || name.contains('\0') || name.is_empty() {
        return Err(ReaderError::PathTraversal {
            name: name.to_owned(),
        });
    }
    Ok(())
}

/// A CBZ (or any ZIP of images): pages are the image entries, in natural
/// order of their full paths.
///
/// Nested archives, hidden files and other non-image entries are ignored.
pub struct ArchiveSource {
    zip: GuardedZip,
    pages: Vec<Page>,
    order: Vec<usize>,
}

impl ArchiveSource {
    /// Opens the archive at `path`.
    ///
    /// # Errors
    ///
    /// Any limit in `limits`, a malformed archive, or [`ReaderError::NoPages`].
    pub fn open(path: &Path, limits: BookLimits) -> Result<Self, ReaderError> {
        Self::from_zip(GuardedZip::open(path, limits)?)
    }

    /// Opens an archive from any seekable reader, such as bytes in memory.
    ///
    /// # Errors
    ///
    /// As [`ArchiveSource::open`].
    pub fn from_reader(reader: Box<dyn ReadSeek>, limits: BookLimits) -> Result<Self, ReaderError> {
        Self::from_zip(GuardedZip::new(reader, limits)?)
    }

    fn from_zip(zip: GuardedZip) -> Result<Self, ReaderError> {
        let mut order: Vec<usize> = zip
            .entries()
            .iter()
            .enumerate()
            .filter(|(_, e)| !is_hidden(&e.name) && is_image_name(&e.name))
            .map(|(i, _)| i)
            .collect();
        if order.is_empty() {
            return Err(ReaderError::NoPages);
        }
        order.sort_by(|&a, &b| natural_cmp(&zip.entries()[a].name, &zip.entries()[b].name));
        let pages = order
            .iter()
            .map(|&i| Page {
                name: zip.entries()[i].name.clone(),
                size: Some(zip.entries()[i].size),
            })
            .collect();
        Ok(Self { zip, pages, order })
    }
}

impl std::fmt::Debug for ArchiveSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchiveSource")
            .field("pages", &self.pages.len())
            .finish_non_exhaustive()
    }
}

impl PageSource for ArchiveSource {
    fn pages(&self) -> &[Page] {
        &self.pages
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, ReaderError> {
        check_index(index, self.pages.len())?;
        let entry = &self.zip.entries()[self.order[index]];
        self.zip.read(entry, u64::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traversal_names_are_refused() {
        for name in [
            "../x.png",
            "a/../../x.png",
            "/etc/x",
            "\\x",
            "C:x.png",
            "a\\..\\b",
            "",
        ] {
            assert!(
                matches!(check_path(name), Err(ReaderError::PathTraversal { .. })),
                "{name:?} passed"
            );
        }
        for name in ["a/b.png", "a..b.png", "..a/b.png", "ch1/p1.jpg"] {
            assert!(check_path(name).is_ok(), "{name:?} refused");
        }
    }

    fn zip_with(entries: usize) -> Vec<u8> {
        use std::io::Write as _;
        let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        let options =
            zip::write::SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for i in 0..entries {
            writer.start_file(format!("{i}"), options).unwrap();
            writer.write_all(b"x").unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn directory_info_reads_classic_and_zip64_records() {
        for entries in [3, 70_000] {
            let bytes = zip_with(entries);
            let info = directory_info(&mut io::Cursor::new(bytes))
                .unwrap()
                .unwrap();
            assert_eq!(info.entries, entries as u64);
            assert!(info.size >= 46 * entries as u64, "{info:?}");
        }
        assert_eq!(
            directory_info(&mut io::Cursor::new(b"PK".to_vec())).unwrap(),
            None
        );
    }

    #[test]
    fn invalid_utf8_is_refused_only_under_the_utf8_flag() {
        assert!(check_name_encoding(b"p\x81.png", 0).is_ok());
        assert!(matches!(
            check_name_encoding(b"p\xff.png", FLAG_UTF8),
            Err(ReaderError::NonUtf8Name { .. })
        ));
    }
}
