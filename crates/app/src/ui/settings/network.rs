// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings → Network and downloads (M2 plan, PR 17): where downloads go,
//! when they stop seeding, the rate caps, and how the engine reaches the
//! network. Everything is saved to `settings.toml` (`[network]`,
//! `library.downloads_folder`) and applied to the running engine at once,
//! off the UI thread, through [`NetworkControl`]:
//!
//! - a switch applies on the click;
//! - a typed number applies once typing pauses ([`DEBOUNCE`]), on
//!   Enter, when its field loses focus or when the section goes, and
//!   only when every number on the screen is valid; one that is not says
//!   why under its field and nothing is applied;
//! - a rate cap the engine raised (below 16 KiB/s, ADR 0019) is shown,
//!   and saved, as the engine reports it.
//! - a change the engine refuses is said once, under the tabs, and
//!   undone: the saved choices and the fields go back to those in force.
//!
//! A new manga or anime folder (`library.downloads_folder`,
//! `library.anime_downloads_folder`) takes the downloads started after
//! it; the service refuses the move while any download still lives in
//! an engine root
//! ([`crate::services::downloads::DownloadService::set_engine_root`],
//! [`crate::services::downloads::DownloadService::set_anime_engine_root`]),
//! so an existing download never loses its folder. The two folders never
//! hold one another nor the stream cache, and a new anime folder is
//! scanned with the library.

#[cfg(test)]
mod tests;

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use fluent_bundle::FluentArgs;
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement, PathPromptOptions, Render, SharedString, Styled, Subscription, Task, Window,
    div, prelude::FluentBuilder as _, px,
};

use super::{panel, row};
use crate::{
    i18n::Translate,
    prefs::Prefs,
    services::{
        Services,
        downloads::{DownloadError, NetworkControl},
    },
    settings::{MAX_RATE_KIB, MAX_SEED_HOURS, MAX_SEED_RATIO, NetworkPrefs, PortRange},
    theme::Theme,
    ui::{
        button,
        entry::controls::switch_row,
        icons::{Icon, icon},
        input::{FieldEvent, TextField},
        section_title, segmented,
    },
};

/// How long typing must pause before a typed number is applied.
pub const DEBOUNCE: Duration = Duration::from_millis(700);

/// The longest number a field takes.
const NUMBER_CHARS: usize = 10;
/// Longest typed path.
const MAX_PATH_CHARS: usize = 4096;

/// The two halves of the section, as the design's tabs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    /// The folder, seeding and speed.
    #[default]
    General,
    /// Listening, peers and the local network.
    Connection,
}

/// A typed number on the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Number {
    /// The receive cap, KiB/s.
    Download,
    /// The send cap, KiB/s.
    Upload,
    /// The seeding ratio limit.
    Ratio,
    /// The seeding time limit, hours.
    Hours,
    /// The first listening port.
    PortFrom,
    /// The last listening port.
    PortTo,
}

impl Number {
    /// Every field.
    pub const ALL: [Self; 6] = [
        Self::Download,
        Self::Upload,
        Self::Ratio,
        Self::Hours,
        Self::PortFrom,
        Self::PortTo,
    ];

    fn index(self) -> usize {
        self as usize
    }

    /// The name tests and the layout find it by.
    #[must_use]
    pub fn selector(self) -> &'static str {
        match self {
            Self::Download => "network-download",
            Self::Upload => "network-upload",
            Self::Ratio => "network-ratio",
            Self::Hours => "network-hours",
            Self::PortFrom => "network-port-from",
            Self::PortTo => "network-port-to",
        }
    }

    fn error_selector(self) -> &'static str {
        match self {
            Self::Download => "network-download-error",
            Self::Upload => "network-upload-error",
            Self::Ratio => "network-ratio-error",
            Self::Hours => "network-hours-error",
            Self::PortFrom => "network-port-from-error",
            Self::PortTo => "network-port-to-error",
        }
    }

    /// What the field shows for `prefs`.
    #[must_use]
    pub fn text(self, prefs: &NetworkPrefs) -> String {
        let limit = |v: Option<u32>| v.map_or_else(String::new, |v| v.to_string());
        let cap = |kib: u32| {
            if kib == 0 {
                String::new()
            } else {
                kib.to_string()
            }
        };
        match self {
            Self::Download => cap(prefs.download_kib),
            Self::Upload => cap(prefs.upload_kib),
            Self::Ratio => prefs.seed_ratio.map_or_else(String::new, ratio_text),
            Self::Hours => limit(prefs.seed_hours),
            // As saved, even when broken: it shows with its error.
            Self::PortFrom => prefs
                .ports
                .ends()
                .0
                .map_or_else(String::new, |p| p.to_string()),
            Self::PortTo => prefs
                .ports
                .ends()
                .1
                .map_or_else(String::new, |p| p.to_string()),
        }
    }
}

/// A ratio in hundredths as typed: `1`, `1.5`, `0.75`.
#[must_use]
pub fn ratio_text(hundredths: u32) -> String {
    let (whole, part) = (hundredths / 100, hundredths % 100);
    match part {
        0 => whole.to_string(),
        p if p % 10 == 0 => format!("{whole}.{}", p / 10),
        p => format!("{whole}.{p:02}"),
    }
}

/// Reads a whole number up to `max`; `None` for empty text.
///
/// # Errors
///
/// The message id for text that is not one, or a larger one.
fn whole(text: &str, max: u32, too_high: &'static str) -> Result<Option<u32>, &'static str> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err("network-error-whole");
    }
    match text.parse::<u64>() {
        Ok(n) if n <= u64::from(max) => Ok(Some(u32::try_from(n).unwrap_or(max))),
        _ => Err(too_high),
    }
}

/// Reads a ratio with at most two decimals, into hundredths; `None` for
/// empty text.
///
/// # Errors
///
/// The message id for text that is not one, or one above the limit.
pub fn parse_ratio(text: &str) -> Result<Option<u32>, &'static str> {
    let text = text.trim().replace(',', ".");
    if text.is_empty() {
        return Ok(None);
    }
    let (whole_part, part) = text.split_once('.').unwrap_or((&text, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if (whole_part.is_empty() && part.is_empty())
        || !digits(whole_part)
        || !digits(part)
        || part.len() > 2
    {
        return Err("network-error-ratio");
    }
    let whole_value: u64 = if whole_part.is_empty() {
        0
    } else {
        whole_part.parse().map_err(|_| "network-error-ratio-high")?
    };
    let fraction: u64 = format!("{part:0<2}").parse().unwrap_or(0);
    let hundredths = whole_value.saturating_mul(100).saturating_add(fraction);
    if hundredths > u64::from(MAX_SEED_RATIO) {
        return Err("network-error-ratio-high");
    }
    Ok(Some(u32::try_from(hundredths).unwrap_or(MAX_SEED_RATIO)))
}

/// Reads a port.
///
/// # Errors
///
/// The message id for anything but a port from
/// [`PortRange::MIN_PORT`] to 65535.
pub fn parse_port(text: &str) -> Result<u16, &'static str> {
    match whole(text, u32::from(u16::MAX), "network-error-port") {
        Ok(Some(n)) if n >= u32::from(PortRange::MIN_PORT) => {
            u16::try_from(n).map_err(|_| "network-error-port")
        }
        _ => Err("network-error-port"),
    }
}

/// The numbers typed, read into `base`.
///
/// # Errors
///
/// For each field that is wrong, its message id.
pub fn read_numbers(
    texts: &[String; 6],
    base: NetworkPrefs,
) -> Result<NetworkPrefs, [Option<&'static str>; 6]> {
    let mut errors = [None; 6];
    let mut out = base;
    let mut take = |which: Number, result: Result<(), &'static str>| {
        if let Err(e) = result {
            errors[which.index()] = Some(e);
        }
    };
    let text = |which: Number| texts[which.index()].as_str();
    take(
        Number::Download,
        whole(
            text(Number::Download),
            MAX_RATE_KIB,
            "network-error-rate-high",
        )
        .map(|v| out.download_kib = v.unwrap_or(0)),
    );
    take(
        Number::Upload,
        whole(
            text(Number::Upload),
            MAX_RATE_KIB,
            "network-error-rate-high",
        )
        .map(|v| out.upload_kib = v.unwrap_or(0)),
    );
    take(
        Number::Ratio,
        parse_ratio(text(Number::Ratio)).map(|v| out.seed_ratio = v),
    );
    take(
        Number::Hours,
        whole(
            text(Number::Hours),
            MAX_SEED_HOURS,
            "network-error-hours-high",
        )
        .map(|v| out.seed_hours = v),
    );
    // A range is checked only while it is used, so a stale one never
    // blocks a change elsewhere.
    if base.listen {
        let from = parse_port(text(Number::PortFrom));
        let to = parse_port(text(Number::PortTo));
        match (from, to) {
            (Ok(from), Ok(to)) if from <= to => out.ports = PortRange { from, to }.into(),
            (Ok(_), Ok(_)) => errors[Number::PortTo.index()] = Some("network-error-port-order"),
            (from, to) => {
                errors[Number::PortFrom.index()] = from.err();
                errors[Number::PortTo.index()] = to.err();
            }
        }
    }
    if errors.iter().any(Option::is_some) {
        Err(errors)
    } else {
        Ok(out)
    }
}

/// A managed folder downloads go to (ADR 0020).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Folder {
    /// Manga, `library.downloads_folder` (`~/Manga`).
    Manga,
    /// Anime, `library.anime_downloads_folder` (`~/Anime`).
    Anime,
}

/// The element ids and test selectors of a folder row.
#[derive(Clone, Copy)]
struct FolderIds {
    label: &'static str,
    path: &'static str,
    change: &'static str,
    typed: &'static str,
    use_typed: &'static str,
    error: &'static str,
}

impl Folder {
    /// Both, in the order the rows show.
    pub const ALL: [Self; 2] = [Self::Manga, Self::Anime];

    fn index(self) -> usize {
        match self {
            Self::Manga => 0,
            Self::Anime => 1,
        }
    }

    fn other(self) -> Self {
        match self {
            Self::Manga => Self::Anime,
            Self::Anime => Self::Manga,
        }
    }

    fn ids(self) -> FolderIds {
        match self {
            Self::Manga => FolderIds {
                label: "network-folder",
                path: "network-folder-path",
                change: "network-folder-change",
                typed: "network-folder-typed",
                use_typed: "network-folder-use",
                error: "network-folder-error",
            },
            Self::Anime => FolderIds {
                label: "network-anime-folder",
                path: "network-anime-folder-path",
                change: "network-anime-folder-change",
                typed: "network-anime-folder-typed",
                use_typed: "network-anime-folder-use",
                error: "network-anime-folder-error",
            },
        }
    }
}

/// A folder row's state.
struct FolderRow {
    /// The typed path, shown once the picker turned out to be missing.
    field: Entity<TextField>,
    /// Why the last change failed.
    error: Option<FolderProblem>,
    /// The picker turned out to be missing: the path is typed instead.
    typing: bool,
    picking: Option<Task<()>>,
    moving: Option<Task<()>>,
}

/// Why a folder cannot be a downloads folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderProblem {
    /// Not an absolute path.
    NotAbsolute,
    /// Nothing there, or not a folder.
    NotAFolder,
    /// The settings file cannot hold its name.
    NotUtf8,
    /// Inside the download engine's own folder.
    InsideEngine,
    /// The root, the home folder itself, or a folder of the system.
    System,
    /// A folder the system empties: in memory (tmpfs, ramfs), or one
    /// for temporary files.
    Volatile,
    /// Not one we can write to.
    NotWritable,
    /// Downloads still live in the current folder.
    InUse,
    /// It holds the anime folder, or is inside it.
    OverlapsAnime,
    /// It holds the manga folder, or is inside it.
    OverlapsManga,
    /// It holds the stream cache, or is inside it.
    OverlapsCache,
    /// The system has no folder picker; type the path instead.
    NoPicker,
    /// The engine could not take it.
    Failed,
}

impl FolderProblem {
    /// The message id that says it.
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::NotAbsolute => "folders-error-not-absolute",
            Self::NotAFolder => "folders-error-not-a-folder",
            Self::NotUtf8 => "folders-error-not-utf8",
            Self::InsideEngine => "network-folder-error-engine",
            Self::System => "network-folder-error-system",
            Self::Volatile => "network-folder-error-volatile",
            Self::NotWritable => "network-folder-error-not-writable",
            Self::InUse => "network-folder-error-in-use",
            Self::OverlapsAnime => "network-folder-error-overlaps-anime",
            Self::OverlapsManga => "network-folder-error-overlaps-manga",
            Self::OverlapsCache => "network-folder-error-overlaps-cache",
            Self::NoPicker => "folders-error-no-picker",
            Self::Failed => "network-folder-error-failed",
        }
    }
}

/// System folders downloads never go into; mounted disks under
/// `/run/media` are the exception to `/run`.
#[cfg(unix)]
const SYSTEM: [&str; 17] = [
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/proc",
    "/run",
    "/sbin",
    "/sys",
    "/usr",
    "/var/cache",
    "/var/lib",
    "/var/log",
    "/var/spool",
];

/// Whether `path`, links resolved, is in a folder of the system.
#[cfg(unix)]
fn is_system(path: &Path) -> bool {
    SYSTEM
        .iter()
        .any(|s| path.starts_with(s) && !path.starts_with("/run/media"))
}

/// Whether `path`, links resolved, is in a folder of the system: Windows,
/// the programs' folders and their shared data. A drive's root is refused
/// as the root is on Unix (it has no parent).
#[cfg(windows)]
fn is_system(path: &Path) -> bool {
    [
        "SystemRoot",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
    ]
    .iter()
    .filter_map(std::env::var_os)
    .filter_map(|dir| Path::new(&dir).canonicalize().ok())
    .any(|dir| path.starts_with(dir))
}

/// Folders for temporary files, which the system clears on its own
/// (at boot, or after some days): never a downloads folder, whatever
/// disk they are on.
const TEMPORARY: [&str; 2] = ["/tmp", "/var/tmp"];

/// Where files do not last: the mounts held in memory and the folders
/// for temporary files. Paths are compared as given; pass them with
/// links resolved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Volatile {
    /// Every mount point, and whether its file system is in memory, in
    /// the order the system lists them: a later mount on the same point
    /// hides an earlier one.
    mounts: Vec<(PathBuf, bool)>,
    temporary: Vec<PathBuf>,
}

impl Volatile {
    /// Nothing is volatile: for tests, whose folders live in the
    /// system's temporary folder.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// This system's mounts, from `/proc/self/mountinfo`, and its
    /// folders for temporary files. Without the mount table only the
    /// folders are known.
    #[must_use]
    pub fn system() -> Self {
        let table = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        Self::from_mountinfo(&table, TEMPORARY.iter().map(PathBuf::from).collect())
    }

    /// The mounts a `mountinfo` table lists, and the folders for
    /// temporary files `temporary`. A line that does not read is
    /// skipped.
    #[must_use]
    pub fn from_mountinfo(table: &str, temporary: Vec<PathBuf>) -> Self {
        let mounts = table
            .lines()
            .filter_map(|line| {
                // id parent major:minor root mount-point options
                // [optional fields…] - type source super-options
                let mut fields = line.split(' ');
                let point = fields.nth(4)?;
                let mut rest = fields.skip_while(|f| *f != "-");
                rest.next()?;
                let kind = rest.next()?;
                Some((
                    PathBuf::from(unescape(point)),
                    matches!(kind, "tmpfs" | "ramfs"),
                ))
            })
            .collect();
        Self { mounts, temporary }
    }

    /// Whether `path` is in memory or in a folder for temporary files.
    #[must_use]
    pub fn contains(&self, path: &Path) -> bool {
        if self.temporary.iter().any(|t| path.starts_with(t)) {
            return true;
        }
        let mut best: Option<(usize, bool)> = None;
        for (point, memory) in &self.mounts {
            if path.starts_with(point) {
                let depth = point.components().count();
                if best.is_none_or(|(d, _)| depth >= d) {
                    best = Some((depth, *memory));
                }
            }
        }
        best.is_some_and(|(_, memory)| memory)
    }
}

/// A mount point as `mountinfo` writes it: space, tab, newline and
/// backslash as three octal digits after a backslash.
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let octal = bytes
            .get(i + 1..i + 4)
            .filter(|d| bytes[i] == b'\\' && d.iter().all(|b| (b'0'..=b'7').contains(b)))
            .map(|d| d.iter().fold(0u32, |n, b| n * 8 + u32::from(b - b'0')))
            .and_then(|n| u8::try_from(n).ok());
        if let Some(b) = octal {
            out.push(b);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether we may make files in `path`: write and search permission,
/// as the kernel grants them to us, a read-only mount included.
#[cfg(unix)]
fn writable(path: &Path) -> bool {
    use rustix::fs::{Access, AtFlags, CWD, accessat};
    accessat(
        CWD,
        path,
        Access::WRITE_OK | Access::EXEC_OK,
        AtFlags::EACCESS,
    )
    .is_ok()
}

/// Whether we may make files in `path`: Windows has no `access`, so a
/// file of a random name is made there and removed.
#[cfg(windows)]
fn writable(path: &Path) -> bool {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        return false;
    }
    let mut name = String::new();
    for b in bytes {
        let _ = std::fmt::Write::write_fmt(&mut name, format_args!("{b:02x}"));
    }
    let probe = path.join(format!(".nimbus-probe-{name}"));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Checks a folder for downloads: an existing folder, links resolved,
/// not the root, the home folder or a system folder, not inside an
/// engine root, the current one (`engine_root`) or any other (a `.engine`
/// folder), not where files do not last (`volatile`), and one we can
/// write to.
///
/// # Errors
///
/// [`FolderProblem`] when it cannot be used.
pub fn check_folder(
    path: &Path,
    engine_root: Option<&Path>,
    home: Option<&Path>,
    volatile: &Volatile,
) -> Result<PathBuf, FolderProblem> {
    if !path.is_absolute() {
        return Err(FolderProblem::NotAbsolute);
    }
    let path = path.canonicalize().map_err(|_| FolderProblem::NotAFolder)?;
    if !path.is_dir() {
        return Err(FolderProblem::NotAFolder);
    }
    if path.to_str().is_none() {
        return Err(FolderProblem::NotUtf8);
    }
    let engine = engine_root.map(|r| r.canonicalize().unwrap_or_else(|_| r.to_owned()));
    if engine.is_some_and(|r| path.starts_with(r))
        || path
            .components()
            .any(|c| c == Component::Normal(".engine".as_ref()))
    {
        return Err(FolderProblem::InsideEngine);
    }
    let home = home.map(|h| h.canonicalize().unwrap_or_else(|_| h.to_owned()));
    if path.parent().is_none() || home.is_some_and(|h| h == path) || is_system(&path) {
        return Err(FolderProblem::System);
    }
    if volatile.contains(&path) {
        return Err(FolderProblem::Volatile);
    }
    if !writable(&path) {
        return Err(FolderProblem::NotWritable);
    }
    Ok(path)
}

/// `path` with the links of its longest existing part resolved, as the
/// engine resolves a root before comparing it: a folder not made yet
/// compares by where it will be.
fn resolve_existing(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut existing = path;
    loop {
        if let Ok(mut found) = existing.canonicalize() {
            found.extend(rest.iter().rev());
            return found;
        }
        match (existing.file_name(), existing.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The section.
pub struct NetworkView {
    services: Entity<Services>,
    /// Set by tests: the engine to apply to instead of the services'.
    control: Option<Arc<dyn NetworkControl>>,
    tab: Tab,
    fields: [Entity<TextField>; 6],
    errors: [Option<&'static str>; 6],
    /// The manga and the anime folder rows, by [`Folder::index`].
    folders: [FolderRow; 2],
    /// Applying failed: the engine did not take the settings.
    apply_error: bool,
    /// The choices the engine last took: a change it refuses goes back
    /// to them.
    applied: NetworkPrefs,
    debounce: Option<Task<()>>,
    /// One apply runs at a time; a change made meanwhile is applied
    /// after it, with the settings as they are then.
    applying: Option<Task<()>>,
    apply_again: bool,
    /// Set by tests: where files do not last, instead of this system's.
    volatile: Option<Volatile>,
    /// A number field losing focus applies what was typed in it.
    blur_watch: Vec<Subscription>,
    /// Frames drawn, for tests.
    #[cfg(test)]
    pub(crate) frames: usize,
}

impl NetworkView {
    /// The section, applying through the services' download service.
    pub fn new(services: Entity<Services>, cx: &mut Context<Self>) -> Self {
        let prefs = Prefs::settings(cx).network;
        let fields = Number::ALL.map(|which| {
            let placeholder = match which {
                Number::PortFrom | Number::PortTo => SharedString::default(),
                _ => cx.t("network-no-limit"),
            };
            let field = cx.new(|cx| {
                let mut f = TextField::new(placeholder, NUMBER_CHARS, cx).centered();
                f.insert(&which.text(&prefs), cx);
                f
            });
            cx.subscribe(&field, move |this, _, event, cx| match event {
                FieldEvent::Changed => this.typed(cx),
                FieldEvent::Submit => this.commit(cx),
                FieldEvent::Cancel => {}
            })
            .detach();
            field
        });
        // A number typed just before the section goes is not lost.
        cx.on_release(Self::commit_now).detach();
        let folders = Folder::ALL.map(|which| {
            let field =
                cx.new(|cx| TextField::new(cx.t("folders-path-placeholder"), MAX_PATH_CHARS, cx));
            cx.subscribe(&field, move |this, _, event, cx| match event {
                FieldEvent::Submit => this.use_typed_folder(which, cx),
                FieldEvent::Changed => {
                    if this.row_mut(which).error.take().is_some() {
                        cx.notify();
                    }
                }
                FieldEvent::Cancel => {}
            })
            .detach();
            FolderRow {
                field,
                error: None,
                typing: false,
                picking: None,
                moving: None,
            }
        });
        // A broken saved range shows with its error from the start, and
        // stays saved as it is until a range is typed.
        let errors = read_numbers(&Number::ALL.map(|w| w.text(&prefs)), prefs)
            .err()
            .unwrap_or([None; 6]);
        Self {
            services,
            control: None,
            tab: Tab::default(),
            fields,
            errors,
            folders,
            apply_error: false,
            applied: prefs,
            debounce: None,
            applying: None,
            apply_again: false,
            volatile: None,
            blur_watch: Vec::new(),
            #[cfg(test)]
            frames: 0,
        }
    }

    /// Takes `volatile` as where files do not last, instead of reading
    /// this system's mounts.
    pub fn set_volatile(&mut self, volatile: Volatile) {
        self.volatile = Some(volatile);
    }

    /// Applies to `control` instead of the services' download service.
    pub fn set_control(&mut self, control: Arc<dyn NetworkControl>) {
        self.control = Some(control);
    }

    fn control(&self, cx: &gpui::App) -> Option<Arc<dyn NetworkControl>> {
        self.control.clone().or_else(|| {
            self.services
                .read(cx)
                .download_service()
                .map(|s| Arc::clone(s) as Arc<dyn NetworkControl>)
        })
    }

    /// The field of `which`.
    #[must_use]
    pub fn field(&self, which: Number) -> &Entity<TextField> {
        &self.fields[which.index()]
    }

    /// The typed-path field of `which` folder.
    #[must_use]
    pub fn path_field(&self, which: Folder) -> &Entity<TextField> {
        &self.folders[which.index()].field
    }

    fn row_mut(&mut self, which: Folder) -> &mut FolderRow {
        &mut self.folders[which.index()]
    }

    /// What is wrong with `which`, if anything.
    #[must_use]
    pub fn error(&self, which: Number) -> Option<&'static str> {
        self.errors[which.index()]
    }

    /// The error under the ports, if either is wrong: while the saved
    /// range is one the engine cannot use, it listens on
    /// [`PortRange::DEFAULT`], and the line says so, so a firewall rule
    /// can follow.
    pub fn ports_line(
        &self,
        prefs: &NetworkPrefs,
        cx: &gpui::App,
    ) -> Option<(&'static str, SharedString, bool)> {
        let fallback = prefs.ports.usable().is_none().then(|| {
            let mut args = FluentArgs::new();
            args.set("from", PortRange::DEFAULT.from.to_string());
            args.set("to", PortRange::DEFAULT.to.to_string());
            cx.t_args("network-ports-default-in-use", &args)
        });
        [Number::PortFrom, Number::PortTo]
            .into_iter()
            .find_map(|w| {
                self.error(w).map(|id| {
                    let text = match &fallback {
                        Some(more) => format!("{} {more}", cx.t(id)).into(),
                        None => cx.t(id),
                    };
                    (w.error_selector(), text, true)
                })
            })
    }

    /// Why the last change of `which` folder failed.
    #[must_use]
    pub fn folder_error(&self, which: Folder) -> Option<FolderProblem> {
        self.folders[which.index()].error
    }

    /// Whether the path of `which` folder is typed, the picker having
    /// turned out to be missing.
    #[must_use]
    pub fn typing(&self, which: Folder) -> bool {
        self.folders[which.index()].typing
    }

    /// The tab on screen.
    #[must_use]
    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// Shows `tab`.
    pub fn show(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            cx.notify();
        }
    }

    fn texts(&self, cx: &gpui::App) -> [String; 6] {
        Number::ALL.map(|w| self.field(w).read(cx).text().to_owned())
    }

    /// A number changed: say at once what is wrong, and apply once
    /// typing pauses.
    fn typed(&mut self, cx: &mut Context<Self>) {
        let errors = match read_numbers(&self.texts(cx), Prefs::settings(cx).network) {
            Ok(_) => [None; 6],
            Err(errors) => errors,
        };
        if errors != self.errors {
            self.errors = errors;
            cx.notify();
        }
        let timer = cx.background_executor().timer(DEBOUNCE);
        self.debounce = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, Self::commit);
        }));
    }

    /// Saves and applies the typed numbers, if they are all valid and
    /// change something.
    pub fn commit(&mut self, cx: &mut Context<Self>) {
        self.debounce = None;
        let current = Prefs::settings(cx).network;
        match read_numbers(&self.texts(cx), current) {
            Ok(next) => {
                if self.errors != [None; 6] {
                    self.errors = [None; 6];
                    cx.notify();
                }
                if next != current {
                    self.change(cx, |p| *p = next);
                }
            }
            Err(errors) => {
                if errors != self.errors {
                    self.errors = errors;
                    cx.notify();
                }
            }
        }
    }

    /// The section goes with a number still waiting for typing to
    /// pause: saved now, if every number is valid, and sent to the
    /// engine. Nothing is left to show a refusal, so one is only logged;
    /// the engine starts with the saved choices next time.
    fn commit_now(&mut self, cx: &mut gpui::App) {
        if self.debounce.take().is_none() {
            return;
        }
        let current = Prefs::settings(cx).network;
        let Ok(next) = read_numbers(&self.texts(cx), current) else {
            return;
        };
        if next == current {
            return;
        }
        Prefs::update(cx, |s| s.network = next);
        if let Some(control) = self.control(cx) {
            let settings = next.engine_settings();
            cx.background_spawn(async move {
                if let Err(e) = control.set_network(settings) {
                    tracing::warn!("cannot apply the network settings: {}", log_text(&e));
                }
            })
            .detach();
        }
    }

    /// Saves a change of the network choices and applies it.
    fn change(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut NetworkPrefs)) {
        Prefs::update(cx, |s| edit(&mut s.network));
        self.apply(cx);
    }

    /// Flips a switch: saved and applied at once, typed numbers too when
    /// they are valid.
    fn flip(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut NetworkPrefs)) {
        self.debounce = None;
        let current = Prefs::settings(cx).network;
        let mut next = read_numbers(&self.texts(cx), current).unwrap_or(current);
        edit(&mut next);
        self.errors = read_numbers(&self.texts(cx), next)
            .err()
            .unwrap_or([None; 6]);
        self.change(cx, |p| *p = next);
    }

    /// Sends the saved choices to the engine, off the UI thread, then
    /// shows what it reports.
    fn apply(&mut self, cx: &mut Context<Self>) {
        let wanted = Prefs::settings(cx).network;
        let Some(control) = self.control(cx) else {
            // No engine yet: it starts with these. The caps are shown as
            // it will raise them.
            self.applied = self.adopt(wanted.engine_settings().rate_limits.raised(), wanted, cx);
            return;
        };
        if self.applying.is_some() {
            self.apply_again = true;
            return;
        }
        let settings = wanted.engine_settings();
        let answer = cx.background_spawn(async move {
            let result = control.set_network(settings);
            (result, control.network())
        });
        self.applying = Some(cx.spawn(async move |this, cx| {
            let (result, reported) = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.applying = None;
                let failed = result.is_err();
                if let Err(e) = &result {
                    tracing::warn!("cannot apply the network settings: {}", log_text(e));
                }
                if failed != this.apply_error {
                    this.apply_error = failed;
                    cx.notify();
                }
                if std::mem::take(&mut this.apply_again) {
                    // A newer change goes next; it is the one kept or
                    // undone.
                    if !failed {
                        this.applied = this.adopt(reported.rate_limits, wanted, cx);
                    }
                    this.apply(cx);
                } else if failed {
                    this.restore(cx);
                } else {
                    this.applied = this.adopt(reported.rate_limits, wanted, cx);
                }
            });
        }));
    }

    /// The engine refused the change: the saved choices, and every
    /// field, go back to those it last took.
    fn restore(&mut self, cx: &mut Context<Self>) {
        let applied = self.applied;
        self.debounce = None;
        Prefs::update(cx, |s| s.network = applied);
        for which in Number::ALL {
            self.field(which).clone().update(cx, |f, cx| {
                f.clear(cx);
                f.insert(&which.text(&applied), cx);
            });
        }
        // A broken range taken back still says what is wrong with it.
        self.errors = read_numbers(&Number::ALL.map(|w| w.text(&applied)), applied)
            .err()
            .unwrap_or([None; 6]);
        cx.notify();
    }

    /// Takes the caps the engine reports for `sent`: a raised cap is
    /// saved and shown as raised, unless the field changed meanwhile.
    /// Returns the choices the engine took.
    fn adopt(
        &mut self,
        reported: torrent::RateLimits,
        sent: NetworkPrefs,
        cx: &mut Context<Self>,
    ) -> NetworkPrefs {
        let kib = |cap: Option<std::num::NonZeroU32>| cap.map_or(0, |c| c.get() / 1024);
        let (download, upload) = (kib(reported.download), kib(reported.upload));
        let shown = NetworkPrefs {
            download_kib: download,
            upload_kib: upload,
            ..sent
        };
        if (download, upload) == (sent.download_kib, sent.upload_kib) {
            return shown;
        }
        for which in [Number::Download, Number::Upload] {
            let field = self.field(which).clone();
            let unchanged = field.read(cx).text().trim() == which.text(&sent);
            if unchanged {
                field.update(cx, |f, cx| {
                    f.clear(cx);
                    f.insert(&which.text(&shown), cx);
                });
            }
        }
        // The typed text changed: no second apply for the same caps.
        self.debounce = None;
        if Prefs::settings(cx).network == sent {
            Prefs::update(cx, |s| {
                s.network.download_kib = download;
                s.network.upload_kib = upload;
            });
        }
        cx.notify();
        shown
    }

    /// Opens the system folder picker for a new `which` folder.
    pub fn pick_folder(&mut self, which: Folder, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(cx.t("network-folder-picker-accept")),
        });
        let task = cx.spawn(async move |this, cx| {
            let answer = chosen.await;
            let _ = this.update(cx, |this, cx| {
                this.row_mut(which).picking = None;
                match answer {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            this.use_folder(which, &path, cx);
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => {
                        tracing::info!("no folder picker: {e:#}");
                        this.no_picker(which, cx);
                    }
                    Err(_) => this.no_picker(which, cx),
                }
            });
        });
        self.row_mut(which).picking = Some(task);
    }

    /// The system has no folder picker: the path is typed instead.
    fn no_picker(&mut self, which: Folder, cx: &mut Context<Self>) {
        let row = self.row_mut(which);
        row.error = Some(FolderProblem::NoPicker);
        row.typing = true;
        cx.notify();
    }

    fn use_typed_folder(&mut self, which: Folder, cx: &mut Context<Self>) {
        let typed = self.path_field(which).read(cx).text().to_owned();
        if typed.trim().is_empty() {
            return;
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let path = crate::ui::folders::expand_typed(&typed, home.as_deref());
        self.use_folder(which, &path, cx);
    }

    /// The folder of `which` in force, and the engine root in it.
    fn current(&self, which: Folder, cx: &gpui::App) -> (Option<PathBuf>, Option<PathBuf>) {
        let control = self.control(cx);
        let library = &Prefs::settings(cx).library;
        match which {
            Folder::Manga => (
                library.downloads_folder(),
                control
                    .as_ref()
                    .map(|c| c.engine_root())
                    .or_else(|| library.engine_root()),
            ),
            Folder::Anime => (
                library.anime_downloads_folder(),
                control
                    .as_ref()
                    .and_then(|c| c.anime_engine_root())
                    .or_else(|| library.anime_engine_root()),
            ),
        }
    }

    /// Makes `path` the `which` folder for the downloads started from
    /// now on, if it can be one, it neither holds nor sits in the other
    /// folder, and nothing lives in the current one.
    pub fn use_folder(&mut self, which: Folder, path: &Path, cx: &mut Context<Self>) {
        let control = self.control(cx);
        let (current, current_root) = self.current(which, cx);
        let (other, _) = self.current(which.other(), cx);
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let volatile = self.volatile.clone().unwrap_or_else(Volatile::system);
        let cache = control
            .as_ref()
            .map_or_else(crate::settings::stream_cache_root, |c| c.cache_root())
            .map(|c| resolve_existing(&c));
        let checked = check_folder(path, current_root.as_deref(), home.as_deref(), &volatile)
            .and_then(|folder| {
                let other = other.map(|o| o.canonicalize().unwrap_or(o));
                let overlaps = |o: &Path| folder.starts_with(o) || o.starts_with(&folder);
                if other.as_deref().is_some_and(overlaps) {
                    Err(match which {
                        Folder::Manga => FolderProblem::OverlapsAnime,
                        Folder::Anime => FolderProblem::OverlapsManga,
                    })
                } else if cache.as_deref().is_some_and(overlaps) {
                    // The engine would refuse every root (`torrent`'s
                    // root check), and no download would run.
                    Err(FolderProblem::OverlapsCache)
                } else {
                    Ok(folder)
                }
            });
        let folder = match checked {
            Ok(folder) => folder,
            Err(e) => {
                self.row_mut(which).error = Some(e);
                cx.notify();
                return;
            }
        };
        if current.as_deref() == Some(folder.as_path()) {
            self.row_mut(which).error = None;
            cx.notify();
            return;
        }
        let Some(control) = control else {
            self.save_folder(which, folder, cx);
            return;
        };
        let root = folder.join(".engine");
        let answer = cx.background_spawn(async move {
            match which {
                Folder::Manga => control.set_engine_root(root),
                Folder::Anime => control.set_anime_engine_root(root),
            }
        });
        let task = cx.spawn(async move |this, cx| {
            let result = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.row_mut(which).moving = None;
                match result {
                    Ok(()) => this.save_folder(which, folder, cx),
                    Err(DownloadError::RootInUse) => {
                        this.row_mut(which).error = Some(FolderProblem::InUse);
                        cx.notify();
                    }
                    Err(e) => {
                        tracing::warn!("cannot move the {which:?} folder: {}", log_text(&e));
                        this.row_mut(which).error = Some(FolderProblem::Failed);
                        cx.notify();
                    }
                }
            });
        });
        self.row_mut(which).moving = Some(task);
    }

    /// Saves `folder` as the `which` folder; a new anime folder is
    /// scanned with the library from now on.
    fn save_folder(&mut self, which: Folder, folder: PathBuf, cx: &mut Context<Self>) {
        match which {
            Folder::Manga => Prefs::update(cx, |s| s.library.downloads_folder = Some(folder)),
            Folder::Anime => {
                Prefs::update(cx, |s| {
                    s.library.anime_downloads_folder = Some(folder.clone());
                });
                self.services.update(cx, |s, _| s.scan_anime_folder(folder));
            }
        }
        let row = self.row_mut(which);
        row.error = None;
        row.typing = false;
        let field = row.field.clone();
        field.update(cx, TextField::clear);
        cx.notify();
    }

    fn number(&self, which: Number, unit: Option<&'static str>, cx: &Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx);
        div()
            .debug_selector(move || which.selector().to_owned())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme.spacing.sm)
            .child(div().w(px(112.0)).child(self.field(which).clone()))
            .when_some(unit, |d, unit| {
                d.child(
                    div()
                        .text_size(theme.text.caption)
                        .text_color(theme.colors.text_muted)
                        .child(cx.t(unit)),
                )
            })
    }

    /// A row with a number, and its error under it.
    fn number_row(
        &self,
        label: &'static str,
        which: Number,
        unit: Option<&'static str>,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let control = self.number(which, unit, cx);
        let error = self.error(which).map(|id| cx.t(id));
        with_line(
            row(div().child(cx.t(label)), Some(control), cx),
            error.map(|e| (which.error_selector(), e, true)),
            cx,
        )
    }

    /// A row that is a switch.
    fn switch(
        id: &'static str,
        label: &'static str,
        on: bool,
        cx: &Context<Self>,
        edit: fn(&mut NetworkPrefs, bool),
    ) -> gpui::AnyElement {
        let me = cx.entity().downgrade();
        div()
            .px(px(12.0))
            .py(px(13.0))
            .child(switch_row(
                id,
                cx.t(label),
                on,
                true,
                cx,
                move |_, _, cx| {
                    let _ = me.update(cx, |this, cx| this.flip(cx, |p| edit(p, !on)));
                },
            ))
            .into_any_element()
    }

    /// A managed folder: its path, Change…, and the typed path once
    /// the picker turned out to be missing.
    fn folder_row(&self, which: Folder, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let (folder, _) = self.current(which, cx);
        let folder = folder.map_or_else(SharedString::default, |p| {
            SharedString::from(p.display().to_string())
        });
        let state = &self.folders[which.index()];
        let ids = which.ids();
        let pick = cx.entity().downgrade();
        let change = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.md)
            .child(
                div()
                    .debug_selector(move || ids.path.to_owned())
                    .min_w_0()
                    .text_size(theme.text.caption)
                    .text_color(theme.colors.text_sub)
                    .child(folder),
            )
            .child(
                div()
                    .debug_selector(move || ids.change.to_owned())
                    .child(button(
                        ids.change,
                        cx.t("network-folder-change"),
                        false,
                        cx,
                        move |_, _, cx| {
                            let _ = pick.update(cx, |n, cx| n.pick_folder(which, cx));
                        },
                    )),
            );
        let typed = state.typing.then(|| {
            let use_it = cx.entity().downgrade();
            div()
                .px(px(18.0))
                .pb(px(12.0))
                .flex()
                .gap(theme.spacing.sm)
                .child(
                    div()
                        .debug_selector(move || ids.typed.to_owned())
                        .flex_1()
                        .child(state.field.clone()),
                )
                .child(
                    div()
                        .debug_selector(move || ids.use_typed.to_owned())
                        .child(button(
                            ids.use_typed,
                            cx.t("network-folder-use"),
                            false,
                            cx,
                            move |_, _, cx| {
                                let _ = use_it.update(cx, |n, cx| n.use_typed_folder(which, cx));
                            },
                        )),
                )
        });
        let folder_row = with_line(
            row(div().child(cx.t(ids.label)), Some(change), cx),
            state.error.map(|e| (ids.error, cx.t(e.id()), true)),
            cx,
        );
        div()
            .flex()
            .flex_col()
            .child(folder_row)
            .children(typed)
            .into_any_element()
    }

    fn general(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let folders = Folder::ALL.map(|which| self.folder_row(which, cx)).into();
        vec![
            block("network-where", cx.t("network-where"), folders, cx),
            block(
                "network-seeding",
                cx.t("network-seeding"),
                vec![
                    self.number_row("network-ratio", Number::Ratio, None, cx),
                    self.number_row(
                        "network-hours",
                        Number::Hours,
                        Some("network-unit-hours"),
                        cx,
                    ),
                ],
                cx,
            ),
            block(
                "network-speed",
                cx.t("network-speed"),
                vec![
                    self.number_row(
                        "network-download",
                        Number::Download,
                        Some("network-unit-rate"),
                        cx,
                    ),
                    self.number_row(
                        "network-upload",
                        Number::Upload,
                        Some("network-unit-rate"),
                        cx,
                    ),
                ],
                cx,
            ),
        ]
    }

    fn connection(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let theme = Theme::get(cx).clone();
        let prefs = Prefs::settings(cx).network;
        let mut listening = vec![Self::switch(
            "network-listen",
            "network-listen",
            prefs.listen,
            cx,
            |p, on| p.listen = on,
        )];
        if prefs.listen {
            let ports = div()
                .debug_selector(|| "network-ports".into())
                .flex()
                .items_center()
                .gap(theme.spacing.sm)
                .child(self.number(Number::PortFrom, None, cx))
                .child(
                    div()
                        .text_color(theme.colors.text_muted)
                        .child(SharedString::from("–")),
                )
                .child(self.number(Number::PortTo, None, cx));
            let error = self.ports_line(&prefs, cx);
            listening.push(with_line(
                row(div().child(cx.t("network-ports")), Some(ports), cx),
                error,
                cx,
            ));
            listening.push(Self::switch(
                "network-upnp",
                "network-upnp",
                prefs.upnp,
                cx,
                |p, on| p.upnp = on,
            ));
        }
        let lan = with_line(
            Self::switch(
                "network-lan",
                "network-lan",
                prefs.allow_lan,
                cx,
                |p, on| p.allow_lan = on,
            ),
            prefs
                .allow_lan
                .then(|| ("network-lan-warning", cx.t("network-lan-warning"), false)),
            cx,
        );
        vec![
            block(
                "network-connections",
                cx.t("network-connections"),
                listening,
                cx,
            ),
            block(
                "network-peers",
                cx.t("network-peers"),
                vec![
                    Self::switch("network-dht", "network-dht", prefs.dht, cx, |p, on| {
                        p.dht = on;
                    }),
                    Self::switch(
                        "network-trackers",
                        "network-trackers",
                        prefs.trackers,
                        cx,
                        |p, on| p.trackers = on,
                    ),
                    lan,
                ],
                cx,
            ),
        ]
    }
}

/// An error for the log: the kind, never the engine's own words, which
/// may name a file.
fn log_text(e: &DownloadError) -> &'static str {
    match e {
        DownloadError::Engine(_) => "the engine refused",
        DownloadError::RootInUse => "downloads use the folder",
        DownloadError::FolderUnavailable => "the folder is not there",
        _ => "the download service failed",
    }
}

/// `el` with a line under it: an error, or a warning when not `error`.
pub(super) fn with_line(
    el: impl IntoElement,
    line: Option<(&'static str, SharedString, bool)>,
    cx: &gpui::App,
) -> gpui::AnyElement {
    let theme = Theme::get(cx);
    let c = theme.colors;
    div()
        .flex()
        .flex_col()
        .child(el)
        .when_some(line, |d, (selector, text, error)| {
            let color = if error { c.error } else { c.accent };
            d.child(
                div()
                    .debug_selector(move || selector.to_owned())
                    .px(px(18.0))
                    .pb(px(12.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(theme.text.small)
                    .text_color(color)
                    .child(icon(Icon::Alert, 14.0, color))
                    .child(text),
            )
        })
        .into_any_element()
}

/// A titled panel of rows.
pub(super) fn block(
    selector: &'static str,
    title: SharedString,
    rows: Vec<gpui::AnyElement>,
    cx: &gpui::App,
) -> gpui::AnyElement {
    let theme = Theme::get(cx);
    div()
        .debug_selector(move || selector.to_owned())
        .flex()
        .flex_col()
        .gap(theme.spacing.md)
        .child(div().pt(px(14.0)).child(section_title(title, cx)))
        .child(panel(rows, cx))
        .into_any_element()
}

impl Render for NetworkView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.frames += 1;
        }
        if self.blur_watch.is_empty() {
            self.blur_watch = self
                .fields
                .clone()
                .iter()
                .map(|field| {
                    let focus = field.focus_handle(cx);
                    cx.on_blur(&focus, window, |this, _, cx| {
                        if this.debounce.is_some() {
                            this.commit(cx);
                        }
                    })
                })
                .collect();
        }
        let theme = Theme::get(cx).clone();
        let me = cx.entity().downgrade();
        let tabs = segmented(
            &[
                ("network-tab-general", cx.t("network-tab-general")),
                ("network-tab-connection", cx.t("network-tab-connection")),
            ],
            usize::from(self.tab == Tab::Connection),
            cx,
            move |ix, cx| {
                let tab = if ix == 0 {
                    Tab::General
                } else {
                    Tab::Connection
                };
                let _ = me.update(cx, |this, cx| this.show(tab, cx));
            },
        );
        let blocks = match self.tab {
            Tab::General => self.general(cx),
            Tab::Connection => self.connection(cx),
        };
        let apply_error = self.apply_error.then(|| {
            with_line(
                div(),
                Some(("network-apply-error", cx.t("network-error-apply"), true)),
                cx,
            )
        });
        div()
            .debug_selector(|| "network".into())
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(div().flex().child(tabs))
            .children(apply_error)
            .children(blocks)
    }
}
