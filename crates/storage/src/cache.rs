// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The stream cache's bookkeeping (ADR 0026): how much it holds, and in
//! which order it lets go of its downloads.
//!
//! A cached download is one torrent the user played episodes of. Its size
//! is what it received, at most its selected bytes: an unfinished stream
//! holds only part of them, and a piece fetched twice is not on disk
//! twice. Eviction goes by download, since it ends seeding and deletes
//! the engine copy: watched ones first (every video it selected was
//! watched), then the ones played longest ago, never one the caller says
//! is playing. Removed downloads are no longer the cache's.

use domain::download::CacheEntry;
use domain::ids::DownloadId;
use domain::time::Timestamp;
use rusqlite::Transaction;

use crate::codec::size_from_sql;
use crate::error::Result;
use crate::store::Store;

impl Store {
    /// The bytes the stream cache holds.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn cache_size(&self) -> Result<u64> {
        self.read(size_in)
    }

    /// Every cached download but those in `keep` (the one playing), in
    /// the order eviction takes them: watched first, then by when one of
    /// its files was last played (or when it was added, if none was),
    /// oldest first.
    ///
    /// # Errors
    ///
    /// Database errors, or [`crate::Error::Invalid`] for a stored value
    /// out of range.
    pub fn cache_eviction_order(&self, keep: &[DownloadId]) -> Result<Vec<CacheEntry>> {
        self.read(|tx| order_in(tx, keep))
    }

    /// The cached downloads to evict, in order, so the cache holds at most
    /// `cap` bytes, keeping those in `keep` whatever their size; empty
    /// when it already fits. With `keep` alone over `cap`, every other
    /// download is listed.
    ///
    /// # Errors
    ///
    /// As [`Store::cache_eviction_order`].
    pub fn cache_to_evict(&self, cap: u64, keep: &[DownloadId]) -> Result<Vec<CacheEntry>> {
        self.read(|tx| {
            let mut total = size_in(tx)?;
            let mut out = Vec::new();
            for entry in order_in(tx, keep)? {
                if total <= cap {
                    break;
                }
                total = total.saturating_sub(entry.bytes);
                out.push(entry);
            }
            Ok(out)
        })
    }
}

fn size_in(tx: &Transaction<'_>) -> Result<u64> {
    let bytes: i64 = tx.query_row(
        "SELECT coalesce(sum(min(downloaded, selected_bytes)), 0) FROM downloads
         WHERE purpose = 'cache' AND state != 'removed'",
        [],
        |r| r.get(0),
    )?;
    size_from_sql(bytes)
}

fn order_in(tx: &Transaction<'_>, keep: &[DownloadId]) -> Result<Vec<CacheEntry>> {
    let mut stmt = tx.prepare(
        "SELECT d.id, min(d.downloaded, d.selected_bytes),
                EXISTS (SELECT 1 FROM download_files f
                        WHERE f.download_id = d.id AND f.selected = 1 AND f.role = 'video')
                AND NOT EXISTS (SELECT 1 FROM download_files f
                                WHERE f.download_id = d.id AND f.selected = 1
                                  AND f.role = 'video' AND f.watched_at IS NULL) AS watched,
                coalesce((SELECT max(f.last_played_at) FROM download_files f
                          WHERE f.download_id = d.id), d.added_at) AS played
         FROM downloads d
         WHERE d.purpose = 'cache' AND d.state != 'removed'
         ORDER BY watched DESC, played, d.id",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, bool>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, bytes, watched, played) in rows {
        let id = DownloadId::from_raw(id);
        if keep.contains(&id) {
            continue;
        }
        out.push(CacheEntry {
            id,
            bytes: size_from_sql(bytes)?,
            watched,
            last_played_at: Timestamp::from_millis(played),
        });
    }
    Ok(out)
}
