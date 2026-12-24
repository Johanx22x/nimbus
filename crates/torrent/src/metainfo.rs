// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Validation of .torrent files and of the metadata a magnet link fetches.
//!
//! Runs before the engine sees anything: spike S3 found metainfo that
//! panics the engine (piece length 0), fills the disk (a sparse file of
//! 2^62 bytes, 200,000 empty files) or carries names that break later
//! (docs/spikes/s3.md, finding 8). Everything is checked against
//! [`Limits`]; names follow [`crate::names`].
//!
//! The engine should be handed [`Metainfo::to_torrent`], not the bytes
//! received: it holds the validated info dictionary byte for byte (so the
//! info hash is unchanged) and only the trackers that passed
//! [`domain::magnet::check_tracker`]. Web seeds and other top-level keys
//! are dropped.

use std::collections::HashSet;
use std::fmt;

use sha1::{Digest as _, Sha1};
use sha2::Sha256;

use domain::download::InfoHashes;
use domain::magnet::{MAX_TRACKERS, check_tracker};

use crate::bencode::{self, DecodeError, Dict, Value};
use crate::names::{NameError, check_component, collision_key};

/// Caps applied to one torrent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Largest .torrent file or metadata, in bytes, checked before parsing.
    pub max_bytes: usize,
    /// Most files, pad files included.
    pub max_files: usize,
    /// Most components in one path, the torrent's own folder included.
    pub max_depth: usize,
    /// Longest path, in bytes, components and separators counted.
    pub max_path_bytes: usize,
    /// Largest total size of the files, in bytes.
    pub max_total_size: u64,
}

impl Limits {
    /// The defaults for manga volumes: 8 MiB of metadata, 10,000 files,
    /// 16 levels, 4 KiB paths, 256 GiB in all.
    pub const DEFAULT: Self = Self {
        max_bytes: 8 * 1024 * 1024,
        max_files: 10_000,
        max_depth: 16,
        max_path_bytes: 4096,
        max_total_size: 256 * 1024 * 1024 * 1024,
    };
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Smallest piece length accepted: 16 KiB.
pub const MIN_PIECE_LENGTH: u64 = 16 * 1024;
/// Largest piece length accepted: 64 MiB.
pub const MAX_PIECE_LENGTH: u64 = 64 * 1024 * 1024;

/// Why metainfo is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetainfoError {
    /// More bytes than [`Limits::max_bytes`]; nothing was parsed.
    TooLarge,
    /// Not valid bencode.
    Bencode(DecodeError),
    /// A required key is missing or has the wrong type.
    Missing(&'static str),
    /// A key has a value outside what BEP 3 or BEP 52 allow.
    Invalid(&'static str),
    /// `meta version` other than 2.
    UnsupportedVersion(i64),
    /// The piece length is not a power of two from 16 KiB to 64 MiB.
    PieceLength(i64),
    /// The number of piece hashes does not match the size.
    PieceCount {
        /// Pieces the size needs.
        expected: u64,
        /// Hashes present.
        found: u64,
    },
    /// More files than [`Limits::max_files`].
    TooManyFiles,
    /// A path deeper than [`Limits::max_depth`] or longer than
    /// [`Limits::max_path_bytes`].
    PathTooLong,
    /// The files add up to more than [`Limits::max_total_size`], or to
    /// nothing.
    TotalSize,
    /// A file or folder name breaks a rule.
    Name(NameError),
    /// Two files with the same path (compared without case and
    /// normalisation, as [`crate::names`] folds them), or a file whose
    /// path is another file's folder.
    DuplicatePath,
    /// A symbolic link entry.
    Symlink,
    /// A hybrid torrent whose v1 and v2 file lists disagree.
    HybridMismatch,
}

impl fmt::Display for MetainfoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("the torrent is larger than allowed"),
            Self::Bencode(e) => write!(f, "the torrent is malformed: {e}"),
            Self::Missing(key) => write!(f, "the torrent has no valid '{key}'"),
            Self::Invalid(key) => write!(f, "the torrent's '{key}' is invalid"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported torrent version {v}"),
            Self::PieceLength(len) => write!(f, "unsupported piece length {len}"),
            Self::PieceCount { expected, found } => {
                write!(f, "{found} piece hashes where {expected} are needed")
            }
            Self::TooManyFiles => f.write_str("the torrent has too many files"),
            Self::PathTooLong => f.write_str("a path in the torrent is too deep or too long"),
            Self::TotalSize => f.write_str("the torrent's total size is empty or too large"),
            Self::Name(e) => write!(f, "the torrent has {e}"),
            Self::DuplicatePath => f.write_str("the torrent has two files with the same path"),
            Self::Symlink => f.write_str("the torrent has a symbolic link"),
            Self::HybridMismatch => f.write_str("the torrent's v1 and v2 file lists differ"),
        }
    }
}

impl std::error::Error for MetainfoError {}

impl From<DecodeError> for MetainfoError {
    fn from(e: DecodeError) -> Self {
        Self::Bencode(e)
    }
}

impl From<NameError> for MetainfoError {
    fn from(e: NameError) -> Self {
        Self::Name(e)
    }
}

/// One file of a torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    /// Its index in the torrent's file list, as the engine numbers files.
    pub index: usize,
    /// Its path inside the torrent's folder, one checked component each.
    /// For a single-file torrent, the one component is the torrent's name.
    pub path: Vec<String>,
    /// Its size in bytes.
    pub length: u64,
    /// A padding file (BEP 47): never shown or selected.
    pub pad: bool,
}

/// Validated metainfo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metainfo {
    /// The v1 and v2 info hashes the torrent has.
    pub info_hashes: InfoHashes,
    /// The torrent's name: the file name for a single file, the folder
    /// name otherwise. Checked as a path component.
    pub name: String,
    /// Bytes per piece.
    pub piece_length: u64,
    /// Total size of all files, pad files included.
    pub total_size: u64,
    /// The files, in the torrent's order.
    pub files: Vec<File>,
    /// Whether the files sit in a folder named [`Metainfo::name`].
    pub multi_file: bool,
    /// The private flag (BEP 27): peers come from the trackers only.
    pub private: bool,
    /// Trackers that passed [`check_tracker`], at most
    /// [`MAX_TRACKERS`], in order, without repeats.
    pub trackers: Vec<String>,
    info: Vec<u8>,
}

impl Metainfo {
    /// Validates a .torrent file with the default limits.
    ///
    /// # Errors
    ///
    /// See [`MetainfoError`].
    pub fn from_torrent(bytes: &[u8]) -> Result<Self, MetainfoError> {
        Self::from_torrent_with(bytes, &Limits::DEFAULT)
    }

    /// Validates a .torrent file.
    ///
    /// # Errors
    ///
    /// See [`MetainfoError`].
    pub fn from_torrent_with(bytes: &[u8], limits: &Limits) -> Result<Self, MetainfoError> {
        Self::parse_torrent(bytes, limits, true)
    }

    /// Validates a .torrent Nimbus wrote itself with [`Metainfo::to_torrent`]
    /// (the engine's saved copy, the database's) from metainfo it had
    /// already validated, under [`Metainfo::SAVED_LIMITS`].
    ///
    /// Checked as [`Metainfo::from_torrent_with`] checks a file, except
    /// that `piece layers` may be missing, since [`Metainfo::to_torrent`]
    /// does not keep them and metadata fetched for a magnet link never
    /// has them. Layers that are there are still checked. Nothing is lost
    /// by it: the engine checks a hybrid torrent's data against its v1
    /// pieces, and refuses a v2-only one. Never use it on a file from
    /// outside: that is [`Metainfo::from_torrent`].
    ///
    /// # Errors
    ///
    /// See [`MetainfoError`].
    pub fn from_saved(bytes: &[u8]) -> Result<Self, MetainfoError> {
        Self::from_saved_with(bytes, &Self::SAVED_LIMITS)
    }

    /// The caps a .torrent [`Metainfo::to_torrent`] wrote is read back
    /// under: the defaults, with room for the trackers it adds.
    pub const SAVED_LIMITS: Limits = Limits {
        max_bytes: Limits::DEFAULT.max_bytes + 64 * 1024,
        ..Limits::DEFAULT
    };

    /// [`Metainfo::from_saved`] under `limits`; inside the crate, also
    /// for the .torrent librqbit builds from metadata fetched for a
    /// magnet link (BEP 9), which is only the info dictionary and the
    /// magnet's trackers, so has no `piece layers` either.
    pub(crate) fn from_saved_with(bytes: &[u8], limits: &Limits) -> Result<Self, MetainfoError> {
        Self::parse_torrent(bytes, limits, false)
    }

    fn parse_torrent(
        bytes: &[u8],
        limits: &Limits,
        require_layers: bool,
    ) -> Result<Self, MetainfoError> {
        if bytes.len() > limits.max_bytes {
            return Err(MetainfoError::TooLarge);
        }
        let root = bencode::decode(bytes)?;
        let root = root.as_dict().ok_or(MetainfoError::Missing("root"))?;
        let info = root
            .get("info")
            .and_then(Value::as_dict)
            .ok_or(MetainfoError::Missing("info"))?;
        let mut metainfo = validate_info(info, limits)?;
        if let Some(layers) = root.get("piece layers") {
            check_piece_layers(layers, info, metainfo.piece_length)?;
        } else if require_layers
            && metainfo.info_hashes.v2().is_some()
            && metainfo
                .files
                .iter()
                .any(|f| !f.pad && f.length > metainfo.piece_length)
        {
            // BEP 52: a file larger than a piece needs its layer, or its
            // pieces cannot be checked.
            return Err(MetainfoError::Missing("piece layers"));
        }
        metainfo.trackers = trackers(root);
        Ok(metainfo)
    }

    /// Validates the info dictionary a magnet link fetched (BEP 9), with
    /// the default limits. Trackers then come from the magnet link.
    ///
    /// # Errors
    ///
    /// See [`MetainfoError`].
    pub fn from_info(bytes: &[u8]) -> Result<Self, MetainfoError> {
        Self::from_info_with(bytes, &Limits::DEFAULT)
    }

    /// Validates the info dictionary a magnet link fetched.
    ///
    /// # Errors
    ///
    /// See [`MetainfoError`].
    pub fn from_info_with(bytes: &[u8], limits: &Limits) -> Result<Self, MetainfoError> {
        if bytes.len() > limits.max_bytes {
            return Err(MetainfoError::TooLarge);
        }
        let root = bencode::decode(bytes)?;
        let info = root.as_dict().ok_or(MetainfoError::Missing("info"))?;
        validate_info(info, limits)
    }

    /// The info dictionary exactly as received.
    #[must_use]
    pub fn info_bytes(&self) -> &[u8] {
        &self.info
    }

    /// A minimal .torrent for the engine: the trackers that passed, then
    /// the info dictionary as received. Nothing else from the original
    /// file is kept, `piece layers` included: a v2 torrent with a file
    /// larger than a piece then fails [`Metainfo::from_torrent`], and is
    /// read back with [`Metainfo::from_saved`].
    #[must_use]
    pub fn to_torrent(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.info.len() + 64);
        out.push(b'd');
        if let Some(first) = self.trackers.first() {
            bencode::encode_bytes(b"announce", &mut out);
            bencode::encode_bytes(first.as_bytes(), &mut out);
            bencode::encode_bytes(b"announce-list", &mut out);
            out.push(b'l');
            for tracker in &self.trackers {
                out.push(b'l');
                bencode::encode_bytes(tracker.as_bytes(), &mut out);
                out.push(b'e');
            }
            out.push(b'e');
        }
        bencode::encode_bytes(b"info", &mut out);
        out.extend_from_slice(&self.info);
        out.push(b'e');
        out
    }

    /// The files a user may pick: every file but padding.
    pub fn selectable(&self) -> impl Iterator<Item = &File> {
        self.files.iter().filter(|f| !f.pad)
    }
}

fn validate_info(info: &Dict<'_>, limits: &Limits) -> Result<Metainfo, MetainfoError> {
    let name_raw = info
        .get("name")
        .and_then(Value::as_bytes)
        .ok_or(MetainfoError::Missing("name"))?;
    let name = check_component(name_raw)?.to_owned();

    let piece_length = info
        .get("piece length")
        .and_then(Value::as_int)
        .ok_or(MetainfoError::Missing("piece length"))?;
    let piece_length = u64::try_from(piece_length)
        .ok()
        .filter(|&p| p.is_power_of_two() && (MIN_PIECE_LENGTH..=MAX_PIECE_LENGTH).contains(&p))
        .ok_or(MetainfoError::PieceLength(piece_length))?;

    let version = match info.get("meta version") {
        None => 1,
        Some(v) => {
            let v = v.as_int().ok_or(MetainfoError::Invalid("meta version"))?;
            if v != 2 {
                return Err(MetainfoError::UnsupportedVersion(v));
            }
            2
        }
    };
    let private = match info.get("private") {
        None => false,
        Some(v) => match v.as_int() {
            Some(0) => false,
            Some(1) => true,
            _ => return Err(MetainfoError::Invalid("private")),
        },
    };

    let has_v1 = info.get("pieces").is_some() || version == 1;
    let has_v2 = version == 2;

    let v1_files = if has_v1 {
        Some(v1_files(info, &name, limits)?)
    } else {
        None
    };
    let v2_files = if has_v2 {
        let tree = info
            .get("file tree")
            .and_then(Value::as_dict)
            .ok_or(MetainfoError::Missing("file tree"))?;
        Some(v2_files(tree, &name, limits)?)
    } else {
        None
    };

    if let (Some((v1, v1_multi)), Some((v2, v2_multi))) = (&v1_files, &v2_files) {
        if v1_multi != v2_multi {
            return Err(MetainfoError::HybridMismatch);
        }
        let real: Vec<(&[String], u64)> = v1
            .iter()
            .filter(|f| !f.pad)
            .map(|f| (f.path.as_slice(), f.length))
            .collect();
        let tree: Vec<(&[String], u64)> =
            v2.iter().map(|f| (f.path.as_slice(), f.length)).collect();
        if real != tree {
            return Err(MetainfoError::HybridMismatch);
        }
    }

    let (files, multi_file) = match (v1_files, v2_files) {
        (Some(v1), _) => v1,
        (None, Some(v2)) => v2,
        (None, None) => return Err(MetainfoError::Missing("pieces")),
    };

    if files.len() > limits.max_files {
        return Err(MetainfoError::TooManyFiles);
    }
    let total_size = files
        .iter()
        .try_fold(0u64, |sum, f| sum.checked_add(f.length))
        .filter(|&t| t > 0 && t <= limits.max_total_size)
        .ok_or(MetainfoError::TotalSize)?;
    check_paths(&files, multi_file.then_some(name.as_str()), limits)?;

    if has_v1 {
        check_v1_pieces(info, total_size, piece_length)?;
    }
    let info_hashes = InfoHashes::new(
        has_v1.then(|| Sha1::digest(info.raw).into()),
        has_v2.then(|| Sha256::digest(info.raw).into()),
    )
    .ok_or(MetainfoError::Missing("pieces"))?;

    Ok(Metainfo {
        info_hashes,
        name,
        piece_length,
        total_size,
        files,
        multi_file,
        private,
        trackers: Vec::new(),
        info: info.raw.to_vec(),
    })
}

/// BEP 3 `pieces`: 20 bytes of SHA-1 per piece, exactly as many pieces
/// as the size needs.
fn check_v1_pieces(
    info: &Dict<'_>,
    total_size: u64,
    piece_length: u64,
) -> Result<(), MetainfoError> {
    let pieces = info
        .get("pieces")
        .and_then(Value::as_bytes)
        .ok_or(MetainfoError::Missing("pieces"))?;
    if pieces.len() % 20 != 0 {
        return Err(MetainfoError::Invalid("pieces"));
    }
    let expected = total_size.div_ceil(piece_length);
    let found = (pieces.len() / 20) as u64;
    if expected != found {
        return Err(MetainfoError::PieceCount { expected, found });
    }
    Ok(())
}

fn length(dict: &Dict<'_>) -> Result<u64, MetainfoError> {
    let length = dict
        .get("length")
        .and_then(Value::as_int)
        .ok_or(MetainfoError::Missing("length"))?;
    u64::try_from(length).map_err(|_| MetainfoError::Invalid("length"))
}

/// The `attr` string (BEP 47): `p` pad, `l` symlink, `x` and `h` ignored.
fn attributes(dict: &Dict<'_>) -> Result<(bool, bool), MetainfoError> {
    match dict.get("attr") {
        None => Ok((false, false)),
        Some(v) => {
            let attr = v.as_bytes().ok_or(MetainfoError::Invalid("attr"))?;
            Ok((attr.contains(&b'p'), attr.contains(&b'l')))
        }
    }
}

/// BEP 3 files: `length` for one file, or `files` with paths.
fn v1_files(
    info: &Dict<'_>,
    name: &str,
    limits: &Limits,
) -> Result<(Vec<File>, bool), MetainfoError> {
    match (info.get("length"), info.get("files")) {
        (Some(_), None) => {
            let (pad, link) = attributes(info)?;
            if link {
                return Err(MetainfoError::Symlink);
            }
            let file = File {
                index: 0,
                path: vec![name.to_owned()],
                length: length(info)?,
                pad,
            };
            Ok((vec![file], false))
        }
        (None, Some(files)) => {
            let list = files.as_list().ok_or(MetainfoError::Invalid("files"))?;
            if list.is_empty() {
                return Err(MetainfoError::Invalid("files"));
            }
            if list.len() > limits.max_files {
                return Err(MetainfoError::TooManyFiles);
            }
            let mut out = Vec::with_capacity(list.len());
            for (index, entry) in list.iter().enumerate() {
                let entry = entry.as_dict().ok_or(MetainfoError::Invalid("files"))?;
                let (pad, link) = attributes(entry)?;
                if link || entry.get("symlink path").is_some() {
                    return Err(MetainfoError::Symlink);
                }
                let parts = entry
                    .get("path")
                    .and_then(Value::as_list)
                    .ok_or(MetainfoError::Missing("path"))?;
                if parts.is_empty() {
                    return Err(MetainfoError::Name(NameError::Empty));
                }
                if parts.len() >= limits.max_depth {
                    return Err(MetainfoError::PathTooLong);
                }
                let path = parts
                    .iter()
                    .map(|p| {
                        let raw = p.as_bytes().ok_or(MetainfoError::Invalid("path"))?;
                        Ok(check_component(raw)?.to_owned())
                    })
                    .collect::<Result<Vec<_>, MetainfoError>>()?;
                out.push(File {
                    index,
                    path,
                    length: length(entry)?,
                    pad,
                });
            }
            Ok((out, true))
        }
        _ => Err(MetainfoError::Invalid("files")),
    }
}

/// BEP 52 file tree: nested dictionaries, a file being a dictionary with
/// one empty key. The order is the tree's, which BEP 52 makes the order
/// of the v1 list in hybrid torrents.
fn v2_files(
    tree: &Dict<'_>,
    name: &str,
    limits: &Limits,
) -> Result<(Vec<File>, bool), MetainfoError> {
    // A single-file v2 torrent has a tree of one file named as the
    // torrent: one entry, whose node holds the empty key and nothing else.
    // Anything more is a folder and is walked, so every name in it is
    // checked.
    if let [(key, Value::Dict(node))] = tree.entries.as_slice()
        && *key == name.as_bytes()
        && node.entries.len() == 1
        && node.get("").is_some()
    {
        let file = v2_leaf(node, vec![name.to_owned()], 0)?;
        return Ok((vec![file], false));
    }
    let mut files = Vec::new();
    let mut path = Vec::new();
    walk(tree, &mut path, &mut files, limits)?;
    if files.is_empty() {
        return Err(MetainfoError::Invalid("file tree"));
    }
    Ok((files, true))
}

fn walk(
    node: &Dict<'_>,
    path: &mut Vec<String>,
    files: &mut Vec<File>,
    limits: &Limits,
) -> Result<(), MetainfoError> {
    if path.len() >= limits.max_depth {
        return Err(MetainfoError::PathTooLong);
    }
    let mut entries: Vec<&(&[u8], Value<'_>)> = node.entries.iter().collect();
    entries.sort_by_key(|(k, _)| *k);
    for (key, value) in entries {
        let component = check_component(key)?.to_owned();
        let child = value.as_dict().ok_or(MetainfoError::Invalid("file tree"))?;
        path.push(component);
        if child.get("").is_some() {
            if child.entries.len() != 1 {
                return Err(MetainfoError::Invalid("file tree"));
            }
            if files.len() >= limits.max_files {
                return Err(MetainfoError::TooManyFiles);
            }
            let index = files.len();
            files.push(v2_leaf(child, path.clone(), index)?);
        } else {
            if child.entries.is_empty() {
                return Err(MetainfoError::Invalid("file tree"));
            }
            walk(child, path, files, limits)?;
        }
        path.pop();
    }
    Ok(())
}

fn v2_leaf(node: &Dict<'_>, path: Vec<String>, index: usize) -> Result<File, MetainfoError> {
    let leaf = node
        .get("")
        .and_then(Value::as_dict)
        .ok_or(MetainfoError::Invalid("file tree"))?;
    let (_, link) = attributes(leaf)?;
    if link || leaf.get("symlink path").is_some() {
        return Err(MetainfoError::Symlink);
    }
    let length = length(leaf)?;
    if length > 0 {
        let root = leaf
            .get("pieces root")
            .and_then(Value::as_bytes)
            .ok_or(MetainfoError::Missing("pieces root"))?;
        if root.len() != 32 {
            return Err(MetainfoError::Invalid("pieces root"));
        }
    }
    Ok(File {
        index,
        path,
        length,
        pad: false,
    })
}

/// Paths: depth and length caps, and no two files on the same path or one
/// inside another, compared by [`collision_key`] so they stay distinct on
/// file systems that ignore case or Unicode normalisation.
fn check_paths(files: &[File], folder: Option<&str>, limits: &Limits) -> Result<(), MetainfoError> {
    let mut seen: HashSet<Vec<String>> = HashSet::with_capacity(files.len());
    let mut folders: HashSet<Vec<String>> = HashSet::new();
    let folder_bytes = folder.map_or(0, |f| f.len() + 1);
    let folder_depth = usize::from(folder.is_some());
    for file in files {
        if file.path.len() + folder_depth > limits.max_depth {
            return Err(MetainfoError::PathTooLong);
        }
        let bytes = folder_bytes
            + file.path.iter().map(String::len).sum::<usize>()
            + file.path.len().saturating_sub(1);
        if bytes > limits.max_path_bytes {
            return Err(MetainfoError::PathTooLong);
        }
        let key: Vec<String> = file.path.iter().map(|c| collision_key(c)).collect();
        for depth in 1..key.len() {
            folders.insert(key[..depth].to_vec());
        }
        if !seen.insert(key) {
            return Err(MetainfoError::DuplicatePath);
        }
    }
    if seen.iter().any(|path| folders.contains(path)) {
        return Err(MetainfoError::DuplicatePath);
    }
    Ok(())
}

/// BEP 52 `piece layers`, when the file carries them: one entry per file
/// larger than a piece, keyed by its pieces root, with 32 bytes per piece.
fn check_piece_layers(
    layers: &Value<'_>,
    info: &Dict<'_>,
    piece_length: u64,
) -> Result<(), MetainfoError> {
    let layers = layers
        .as_dict()
        .ok_or(MetainfoError::Invalid("piece layers"))?;
    let Some(tree) = info.get("file tree").and_then(Value::as_dict) else {
        return Err(MetainfoError::Invalid("piece layers"));
    };
    let mut leaves = Vec::new();
    collect_leaves(tree, &mut leaves);
    for (length, root) in leaves {
        if length <= piece_length {
            continue;
        }
        let layer = layers
            .get_bytes(root)
            .ok_or(MetainfoError::Missing("piece layers"))?;
        let expected = length.div_ceil(piece_length);
        if layer.len() % 32 != 0 || (layer.len() / 32) as u64 != expected {
            return Err(MetainfoError::Invalid("piece layers"));
        }
    }
    Ok(())
}

/// Lengths and pieces roots of an already validated file tree.
fn collect_leaves<'a>(node: &Dict<'a>, out: &mut Vec<(u64, &'a [u8])>) {
    for (_, value) in &node.entries {
        let Some(child) = value.as_dict() else {
            continue;
        };
        match child.get("").and_then(Value::as_dict) {
            Some(leaf) => {
                let length = leaf
                    .get("length")
                    .and_then(Value::as_int)
                    .and_then(|l| u64::try_from(l).ok())
                    .unwrap_or(0);
                if let Some(root) = leaf.get("pieces root").and_then(Value::as_bytes) {
                    out.push((length, root));
                }
            }
            None => collect_leaves(child, out),
        }
    }
}

/// `announce` and `announce-list` (BEP 12), filtered by
/// [`check_tracker`], in order, without repeats, at most
/// [`MAX_TRACKERS`].
fn trackers(root: &Dict<'_>) -> Vec<String> {
    let mut candidates: Vec<&[u8]> = Vec::new();
    if let Some(list) = root.get("announce-list").and_then(Value::as_list) {
        for tier in list {
            if let Some(tier) = tier.as_list() {
                candidates.extend(tier.iter().filter_map(Value::as_bytes));
            }
        }
    }
    if let Some(announce) = root.get("announce").and_then(Value::as_bytes) {
        candidates.insert(0, announce);
    }
    let mut out: Vec<String> = Vec::new();
    for raw in candidates {
        if out.len() == MAX_TRACKERS {
            break;
        }
        let Ok(text) = std::str::from_utf8(raw) else {
            continue;
        };
        if check_tracker(text) && !out.iter().any(|t| t == text) {
            out.push(text.to_owned());
        }
    }
    out
}

impl Dict<'_> {
    fn get_bytes(&self, key: &[u8]) -> Option<&[u8]> {
        self.entries
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, v)| v.as_bytes())
    }
}
