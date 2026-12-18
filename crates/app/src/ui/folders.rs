// SPDX-FileCopyrightText: 2026 The Teno contributors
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
    /// The system has no folder picker; type the path instead.
    NoPicker,
}

/// Longest path the field takes.
const MAX_PATH_CHARS: usize = 4096;

/// The folder `typed` names, with a leading `~` as the home folder,
/// checked: it must be an existing folder that is not in `existing`.
/// Links are resolved, so one folder is never added twice.
///
/// # Errors
///
/// [`FolderError`] when it cannot be added.
pub fn check_new(
    typed: &str,
    home: Option<&Path>,
    existing: &[PathBuf],
) -> Result<PathBuf, FolderError> {
    let typed = typed.trim();
    let path = match (typed.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
            home.join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(typed),
    };
    if !path.is_absolute() {
        return Err(FolderError::NotAbsolute);
    }
    let path = path.canonicalize().map_err(|_| FolderError::NotAFolder)?;
    if !path.is_dir() {
        return Err(FolderError::NotAFolder);
    }
    if existing.contains(&path) {
        return Err(FolderError::AlreadyAdded);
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
        let mut folders = Self::folders(cx);
        let path = check_new(typed, home().as_deref(), &folders).inspect_err(|e| {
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
                        for path in paths {
                            if let Some(text) = path.to_str()
                                && this.add(text, cx) == Err(FolderError::AlreadyAdded)
                            {
                                // A folder already listed is fine to pick again.
                                this.error = None;
                            }
                        }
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
            .child(muted(cx.t("folders-type-note"), cx))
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

        assert_eq!(
            check_new("~/Books", Some(home.path()), &[]),
            Ok(books.clone())
        );
        assert_eq!(
            check_new(&format!("  {}/  ", books.display()), None, &[]),
            Ok(books.clone())
        );
        assert_eq!(
            check_new("Books", Some(home.path()), &[]),
            Err(FolderError::NotAbsolute)
        );
        assert_eq!(
            check_new("~other/Books", Some(home.path()), &[]),
            Err(FolderError::NotAbsolute)
        );
        assert_eq!(
            check_new("~/missing", Some(home.path()), &[]),
            Err(FolderError::NotAFolder)
        );
        assert_eq!(
            check_new("~/file.txt", Some(home.path()), &[]),
            Err(FolderError::NotAFolder)
        );
        assert_eq!(
            check_new(
                "~/Books/../Books",
                Some(home.path()),
                std::slice::from_ref(&books)
            ),
            Err(FolderError::AlreadyAdded)
        );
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
    fn removing_a_folder_asks_first(cx: &mut TestAppContext) {
        init(cx);
        let dir = tempfile::tempdir().unwrap();
        let services = cx.new(|_| Services::detached());
        let view = cx.new(|cx| FoldersView::new(services, cx));
        let path = dir.path().display().to_string();
        view.update(cx, |v, cx| v.add(&path, cx)).unwrap();
        let added = cx.update(|cx| Prefs::settings(cx).library.folders[0].clone());
        view.update(cx, |v, cx| v.remove(&added, cx));
        assert_eq!(
            cx.update(|cx| Prefs::settings(cx).library.folders.len()),
            1,
            "the first click only asks"
        );
        view.update(cx, |v, cx| v.remove(&added, cx));
        assert!(cx.update(|cx| Prefs::settings(cx).library.folders.is_empty()));
    }
}
