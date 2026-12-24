// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The library folder editor: the list, the system folder picker (the
//! file chooser portal, through GPUI), a typed path for when there is no
//! picker, removal behind a confirmation (the folder stops being
//! scanned; what is stored for its works is kept), and "Rescan". The settings
//! screen and the first run show it.

use std::path::{Path, PathBuf};

use fluent_bundle::FluentArgs;
use gpui::{
    AppContext as _, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    PathPromptOptions, Render, SharedString, Styled, Task, Window, div,
    prelude::FluentBuilder as _, px,
};

use super::{
    button, ghost_button,
    input::{FieldEvent, TextField},
    muted, primary_button,
};
use crate::{i18n::Translate, prefs::Prefs, services::Services, theme::Theme};

/// Why a folder was not added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderError {
    /// Not an absolute path, after `~` is expanded.
    NotAbsolute,
    /// Nothing there, or not a folder.
    NotAFolder,
    /// It is in the list already.
    AlreadyAdded,
    /// The root of the file system: far too much to scan.
    Root,
    /// It is inside a listed folder, or holds one: its books would be
    /// found twice.
    Overlaps,
    /// The path is not valid UTF-8, which the settings file cannot hold.
    NotUtf8,
    /// The system has no folder picker; type the path instead.
    NoPicker,
}

/// Longest path the field takes.
const MAX_PATH_CHARS: usize = 4096;

/// The path a typed folder names: trimmed, with a leading `~` as the
/// home folder. Only typed text is treated so; a picked path is used as
/// it is.
#[must_use]
pub fn expand_typed(typed: &str, home: Option<&Path>) -> PathBuf {
    let typed = typed.trim();
    match (typed.strip_prefix('~'), home) {
        // `~/` on Unix; `~/` or `~\` on Windows.
        (Some(rest), Some(home))
            if rest.is_empty() || rest.starts_with(std::path::is_separator) =>
        {
            home.join(rest.trim_start_matches(std::path::is_separator))
        }
        _ => PathBuf::from(typed),
    }
}

/// Checks a folder to add: an existing folder, not `/`, not listed in
/// `existing` and not inside or around a listed one. Links are resolved
/// on both sides, so one folder is never listed twice.
///
/// # Errors
///
/// [`FolderError`] when it cannot be added.
pub fn check_new(path: &Path, existing: &[PathBuf]) -> Result<PathBuf, FolderError> {
    if !path.is_absolute() {
        return Err(FolderError::NotAbsolute);
    }
    let path = path.canonicalize().map_err(|_| FolderError::NotAFolder)?;
    if !path.is_dir() {
        return Err(FolderError::NotAFolder);
    }
    if path.to_str().is_none() {
        return Err(FolderError::NotUtf8);
    }
    if path.parent().is_none() {
        return Err(FolderError::Root);
    }
    for listed in existing {
        let listed = listed.canonicalize().unwrap_or_else(|_| listed.clone());
        if listed == path {
            return Err(FolderError::AlreadyAdded);
        }
        if path.starts_with(&listed) || listed.starts_with(&path) {
            return Err(FolderError::Overlaps);
        }
    }
    Ok(path)
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// The folder editor.
pub struct FoldersView {
    services: Entity<Services>,
    field: Entity<TextField>,
    error: Option<FolderError>,
    confirm_remove: Option<PathBuf>,
    picking: Option<Task<()>>,
}

impl FoldersView {
    /// An editor that rescans through `services`.
    pub fn new(services: Entity<Services>, cx: &mut Context<Self>) -> Self {
        cx.observe(&services, |_, _, cx| cx.notify()).detach();
        let field =
            cx.new(|cx| TextField::new(cx.t("folders-path-placeholder"), MAX_PATH_CHARS, cx));
        cx.subscribe(&field, |this, _, event, cx| match event {
            FieldEvent::Submit => this.add_typed(cx),
            FieldEvent::Changed => {
                this.error = None;
                cx.notify();
            }
            FieldEvent::Cancel => {}
        })
        .detach();
        Self {
            services,
            field,
            error: None,
            confirm_remove: None,
            picking: None,
        }
    }

    /// The typed-path field, for tests.
    #[must_use]
    pub fn field(&self) -> &Entity<TextField> {
        &self.field
    }

    /// Why the last add failed, if it did.
    #[must_use]
    pub fn error(&self) -> Option<FolderError> {
        self.error
    }

    fn folders(cx: &gpui::App) -> Vec<PathBuf> {
        Prefs::settings(cx).library.folders.clone()
    }

    /// Adds the folder `typed` names, saves the list and scans it.
    ///
    /// # Errors
    ///
    /// [`FolderError`] when the folder cannot be added; it is also shown.
    pub fn add(&mut self, typed: &str, cx: &mut Context<Self>) -> Result<(), FolderError> {
        self.add_path(&expand_typed(typed, home().as_deref()), cx)
    }

    /// Adds the folder at `path`, as given, saves the list and scans it.
    ///
    /// # Errors
    ///
    /// [`FolderError`] when the folder cannot be added; it is also shown.
    pub fn add_path(&mut self, path: &Path, cx: &mut Context<Self>) -> Result<(), FolderError> {
        let mut folders = Self::folders(cx);
        let path = check_new(path, &folders).inspect_err(|e| {
            self.error = Some(*e);
            cx.notify();
        })?;
        folders.push(path);
        Prefs::update(cx, |s| s.library.folders.clone_from(&folders));
        self.services.read(cx).rescan(folders);
        self.error = None;
        cx.notify();
        Ok(())
    }

    fn add_typed(&mut self, cx: &mut Context<Self>) {
        let typed = self.field.read(cx).text().to_owned();
        if typed.trim().is_empty() {
            return;
        }
        if self.add(&typed, cx).is_ok() {
            self.field.update(cx, TextField::clear);
        }
    }

    /// Opens the system folder picker and adds what is chosen.
    pub fn pick(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some(cx.t("folders-picker-accept")),
        });
        self.picking = Some(cx.spawn(async move |this, cx| {
            let answer = chosen.await;
            let _ = this.update(cx, |this, cx| {
                this.picking = None;
                match answer {
                    Ok(Ok(Some(paths))) => {
                        let mut error = None;
                        for path in paths {
                            match this.add_path(&path, cx) {
                                // A folder already listed is fine to pick again.
                                Ok(()) | Err(FolderError::AlreadyAdded) => {}
                                Err(e) => error = Some(e),
                            }
                        }
                        this.error = error;
                        cx.notify();
                    }
                    // Cancelled.
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => {
                        tracing::info!("no folder picker: {e:#}");
                        this.error = Some(FolderError::NoPicker);
                        cx.notify();
                    }
                    Err(_) => {
                        this.error = Some(FolderError::NoPicker);
                        cx.notify();
                    }
                }
            });
        }));
    }

    /// Asks before removing `path`; a second call removes it.
    pub fn remove(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.confirm_remove.as_deref() != Some(path) {
            self.confirm_remove = Some(path.to_owned());
            cx.notify();
            return;
        }
        self.confirm_remove = None;
        let folders: Vec<PathBuf> = Self::folders(cx)
            .into_iter()
            .filter(|f| f != path)
            .collect();
        Prefs::update(cx, |s| s.library.folders.clone_from(&folders));
        self.services
            .read(cx)
            .remove_folder(path.to_owned(), folders);
        cx.notify();
    }

    fn cancel_remove(&mut self, cx: &mut Context<Self>) {
        self.confirm_remove = None;
        cx.notify();
    }

    /// Scans every folder again.
    pub fn rescan(&self, cx: &Context<Self>) {
        self.services.read(cx).rescan(Self::folders(cx));
    }

    fn row(&self, i: usize, path: &Path, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let asking = self.confirm_remove.as_deref() == Some(path);
        let (remove, cancel) = (path.to_owned(), cx.entity().downgrade());
        let text = SharedString::from(path.display().to_string());
        let mut args = FluentArgs::new();
        args.set("path", text.to_string());
        let remove_label = cx.t(if asking {
            "folders-remove-confirm"
        } else {
            "folders-remove"
        });
        let entity = cx.entity().downgrade();
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.xs)
            .p(theme.spacing.md)
            .rounded(theme.radii.md)
            .bg(c.surface)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(theme.spacing.md)
                    .child(div().min_w_0().text_color(c.text).child(text))
                    .child(
                        div()
                            .flex()
                            .gap(theme.spacing.sm)
                            .child(
                                div()
                                    .debug_selector(move || format!("folder-remove-{i}"))
                                    .child(button(
                                        ("folder-remove", i),
                                        remove_label,
                                        asking,
                                        cx,
                                        move |_, _, cx| {
                                            let _ = entity
                                                .update(cx, |this, cx| this.remove(&remove, cx));
                                        },
                                    )),
                            )
                            .when(asking, |d| {
                                d.child(button(
                                    ("folder-keep", i),
                                    cx.t("dialog-cancel"),
                                    false,
                                    cx,
                                    move |_, _, cx| {
                                        let _ = cancel.update(cx, FoldersView::cancel_remove);
                                    },
                                ))
                            }),
                    ),
            )
            .when(asking, |d| {
                d.child(muted(cx.t_args("folders-remove-warning", &args), cx))
            })
    }
}

impl Render for FoldersView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let folders = Self::folders(cx);
        let (scanning, skipped) = {
            let s = self.services.read(cx);
            (s.scanning(), s.skipped())
        };
        let error = self.error.map(|e| {
            cx.t(match e {
                FolderError::NotAbsolute => "folders-error-not-absolute",
                FolderError::NotAFolder => "folders-error-not-a-folder",
                FolderError::AlreadyAdded => "folders-error-already-added",
                FolderError::Root => "folders-error-root",
                FolderError::Overlaps => "folders-error-overlaps",
                FolderError::NotUtf8 => "folders-error-not-utf8",
                FolderError::NoPicker => "folders-error-no-picker",
            })
        });
        let rows: Vec<_> = folders
            .iter()
            .enumerate()
            .map(|(i, p)| self.row(i, p, cx).into_any_element())
            .collect();
        let (pick, add, rescan) = (
            cx.entity().downgrade(),
            cx.entity().downgrade(),
            cx.entity().downgrade(),
        );
        let mut skipped_args = FluentArgs::new();
        skipped_args.set("count", skipped);
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .when(folders.is_empty(), |d| {
                d.child(muted(cx.t("folders-none"), cx))
            })
            .children(rows)
            .child(
                div()
                    .flex()
                    .gap(theme.spacing.sm)
                    .child(primary_button(
                        "folders-pick",
                        cx.t("folders-pick"),
                        cx,
                        move |_, _, cx| {
                            let _ = pick.update(cx, FoldersView::pick);
                        },
                    ))
                    .when(!folders.is_empty(), |d| {
                        d.child(ghost_button(
                            "folders-rescan",
                            cx.t("folders-rescan"),
                            cx,
                            move |_, _, cx| {
                                let _ = rescan.update(cx, |this, cx| this.rescan(cx));
                            },
                        ))
                    }),
            )
            .child(
                div()
                    .flex()
                    .gap(theme.spacing.sm)
                    .child(div().flex_1().child(self.field.clone()))
                    .child(ghost_button(
                        "folders-add-typed",
                        cx.t("folders-add"),
                        cx,
                        move |_, _, cx| {
                            let _ = add.update(cx, FoldersView::add_typed);
                        },
                    )),
            )
            .when_some(error, |d, text| {
                d.child(
                    div()
                        .debug_selector(|| "folders-error".into())
                        .text_size(theme.text.small)
                        .text_color(theme.colors.accent)
                        .child(text),
                )
            })
            .when(scanning, |d| d.child(muted(cx.t("library-scanning"), cx)))
            .when(skipped > 0 && !scanning, |d| {
                d.child(
                    div()
                        .debug_selector(|| "folders-skipped".into())
                        .child(muted(cx.t_args("folders-skipped", &skipped_args), cx)),
                )
            })
            .child(div().h(px(1.0)))
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::{i18n::I18n, settings::SettingsStore};

    #[test]
    fn typed_paths_are_checked_and_expanded() {
        let home = tempfile::tempdir().unwrap();
        let books = home.path().join("Books");
        std::fs::create_dir(&books).unwrap();
        std::fs::write(home.path().join("file.txt"), b"x").unwrap();
        let books = books.canonicalize().unwrap();
        let typed = |t: &str, existing: &[PathBuf]| {
            check_new(&expand_typed(t, Some(home.path())), existing)
        };

        assert_eq!(typed("~/Books", &[]), Ok(books.clone()));
        #[cfg(windows)]
        assert_eq!(typed("~\\Books", &[]), Ok(books.clone()));
        // As typed: the canonical form may be one nobody types
        // (`\\?\C:\...` on Windows).
        let spelled = home.path().join("Books");
        assert_eq!(
            check_new(
                &expand_typed(
                    &format!("  {}{}  ", spelled.display(), std::path::MAIN_SEPARATOR),
                    None
                ),
                &[]
            ),
            Ok(books.clone())
        );
        assert_eq!(typed("Books", &[]), Err(FolderError::NotAbsolute));
        assert_eq!(typed("~other/Books", &[]), Err(FolderError::NotAbsolute));
        assert_eq!(typed("~/missing", &[]), Err(FolderError::NotAFolder));
        assert_eq!(typed("~/file.txt", &[]), Err(FolderError::NotAFolder));
        assert_eq!(
            typed("~/Books/../Books", std::slice::from_ref(&books)),
            Err(FolderError::AlreadyAdded)
        );
        // `/`, or the drive's root (`C:\`).
        let root = home.path().ancestors().last().unwrap().to_owned();
        assert_eq!(
            typed(&root.display().to_string(), &[]),
            Err(FolderError::Root)
        );
    }

    #[test]
    fn picked_paths_are_used_as_given() {
        let dir = tempfile::tempdir().unwrap();
        // A folder whose name starts with a tilde and ends with a space.
        let odd = dir.path().join("~ odd ");
        std::fs::create_dir(&odd).unwrap();
        assert_eq!(check_new(&odd, &[]), Ok(odd.canonicalize().unwrap()));
    }

    #[cfg(unix)]
    #[test]
    fn listed_folders_are_compared_resolved_and_may_not_nest() {
        let dir = tempfile::tempdir().unwrap();
        let books = dir.path().join("Books");
        let inner = books.join("Inner");
        std::fs::create_dir_all(&inner).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&books, &link).unwrap();
        // Listed through a link: still the same folder.
        assert_eq!(
            check_new(&books, std::slice::from_ref(&link)),
            Err(FolderError::AlreadyAdded)
        );
        assert_eq!(
            check_new(&inner, std::slice::from_ref(&books)),
            Err(FolderError::Overlaps)
        );
        assert_eq!(
            check_new(&books, std::slice::from_ref(&inner)),
            Err(FolderError::Overlaps)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_path_the_settings_cannot_hold_is_refused() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
        std::fs::create_dir(&bad).unwrap();
        assert_eq!(check_new(&bad, &[]), Err(FolderError::NotUtf8));
    }

    fn init(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Prefs::new(SettingsStore::memory()));
            cx.set_global(I18n::new("en"));
            cx.set_global(Theme::shelf_dark("sans-serif".into()));
        });
    }

    #[gpui::test]
    fn the_picker_adds_each_folder_once(cx: &mut TestAppContext) {
        init(cx);
        let dir = tempfile::tempdir().unwrap();
        let chosen = dir.path().canonicalize().unwrap();
        let services = cx.new(|_| Services::detached());
        let view = cx.new(|cx| FoldersView::new(services, cx));
        view.update(cx, super::FoldersView::pick);
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response({
            let chosen = chosen.clone();
            move |options| {
                assert!(options.directories && !options.files);
                Some(vec![chosen])
            }
        });
        cx.run_until_parked();
        let saved = cx.update(|cx| Prefs::settings(cx).library.folders.clone());
        assert_eq!(saved, std::slice::from_ref(&chosen));

        // Picking it again changes nothing.
        view.update(cx, super::FoldersView::pick);
        cx.simulate_path_prompt_response(move |_| Some(vec![chosen]));
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| Prefs::settings(cx).library.folders.len()), 1);

        // Cancelled: nothing changes, no error.
        view.update(cx, super::FoldersView::pick);
        cx.simulate_path_prompt_response(|_| None);
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |v, _| v.error()), None);
    }

    #[gpui::test]
    fn removing_a_folder_asks_first_then_retires_its_works(cx: &mut TestAppContext) {
        init(cx);
        let f = crate::services::sync::tests::fixture();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("Moon Gate")).unwrap();
        std::fs::write(dir.path().join("Moon Gate/Moon Gate c01.cbz"), b"moon").unwrap();
        let config = crate::services::Config {
            store: Some(f.store.clone()),
            tracker: None,
            tokens: Box::new(crate::services::session::Fixed(None)),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: std::time::Duration::ZERO,
        };
        let services = cx.new(|cx| Services::start_inline(config, cx).0);
        let view = cx.new(|cx| FoldersView::new(services.clone(), cx));
        let path = dir.path().display().to_string();
        view.update(cx, |v, cx| v.add(&path, cx)).unwrap();
        cx.run_until_parked();
        let shown = |cx: &mut TestAppContext| {
            services.read_with(cx, |s, _| {
                s.local().works.iter().any(|w| w.work.title == "Moon Gate")
            })
        };
        assert!(shown(cx), "scanned when added");
        let added = cx.update(|cx| Prefs::settings(cx).library.folders[0].clone());
        view.update(cx, |v, cx| v.remove(&added, cx));
        cx.run_until_parked();
        assert_eq!(
            cx.update(|cx| Prefs::settings(cx).library.folders.len()),
            1,
            "the first click only asks"
        );
        assert!(shown(cx), "nothing retired yet");
        view.update(cx, |v, cx| v.remove(&added, cx));
        cx.run_until_parked();
        assert!(cx.update(|cx| Prefs::settings(cx).library.folders.is_empty()));
        assert!(!shown(cx), "its works left the library");
        assert!(
            f.store.folders().unwrap().iter().any(|d| d.path == added),
            "but the folder's records are kept"
        );
    }
}
