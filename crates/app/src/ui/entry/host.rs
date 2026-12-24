// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The entry controls wired to the services, for both work pages: what
//! the header shows, read from [`Services::entry_view`] and its checks;
//! what its actions do, sent to the services at once; and the line that
//! says why an edit did not stay.

use fluent_bundle::FluentArgs;
use gpui::{
    App, Context, Entity, EventEmitter, InteractiveElement, IntoElement, ParentElement, Pixels,
    SharedString, StatefulInteractiveElement, Styled, div,
};
use tracker::{ImageUrl, ListEntry, Media, MediaKind as RemoteKind, sync::WorkKey as RemoteKey};

use super::header::{Blocked, EntryAction, EntryHeader, HeaderData};
use crate::{
    i18n::Translate as _,
    services::{
        Services, convert,
        entry::{Refused, values_of},
    },
    theme::Theme,
    ui::{ButtonKind, action_button},
};

/// A page asks for the "Edit entry" dialog of a work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenEntryDialog {
    /// The work.
    pub key: RemoteKey,
    /// Its title, as the page shows it.
    pub title: String,
    /// Its cover, for the dialog's thumbnail.
    pub cover: Option<ImageUrl>,
}

/// The work's length, from what the page read of it.
#[must_use]
pub fn facts_of_media(media: &Media) -> domain::entry::WorkFacts {
    let manga = media.kind == RemoteKind::Manga;
    domain::entry::WorkFacts {
        total: if manga {
            media.chapters
        } else {
            media.episodes
        },
        volumes: if manga { media.volumes } else { None },
        manga,
    }
}

/// What the header shows for `key`: the services' view of the entry,
/// edits included, when the account's lists are shown; else the entry
/// the page read (`page_entry`), drawn with the reason it cannot be
/// changed. `page_favourite` is what the page read of the favourite.
#[must_use]
pub fn header_data(
    s: &Services,
    key: RemoteKey,
    media: Option<&Media>,
    page_entry: Option<&ListEntry>,
    page_favourite: Option<bool>,
    width: Pixels,
) -> HeaderData {
    let view = s.entry_view(key);
    let blocked = s.can_edit(key).err();
    let entry = match &view {
        // A removal waiting for its undo window is gone from the lists.
        Some(v) => (v.listed && v.deleting.is_none()).then(|| v.values.clone()),
        None => page_entry.map(|e| values_of(e, s.score_format())),
    };
    let facts = match (&view, media) {
        (Some(v), _) if v.listed && v.deleting.is_none() => v.facts,
        (_, Some(m)) => facts_of_media(m),
        _ => page_entry.map_or_else(Default::default, |e| facts_of_media(&e.media)),
    };
    let can_favourite = s.can_favourite(key).is_ok();
    HeaderData {
        tab: convert::remote_tab(key.kind),
        entry,
        facts,
        format: s.score_format(),
        // Not read yet while it can be set: drawn off, as a click on it
        // asks for what the user wants either way.
        favourite: s
            .favourite(key, page_favourite)
            .or(can_favourite.then_some(false)),
        can_favourite,
        available: s.custom_list_names(key.kind).to_vec(),
        blocked: blocked.and_then(Blocked::of),
        width,
    }
}

/// Sends what the header asks for `key` to the services; "Edit entry"
/// goes to the page as `open`.
pub fn act<P: EventEmitter<OpenEntryDialog>>(
    services: &Entity<Services>,
    key: RemoteKey,
    action: &EntryAction,
    open: impl FnOnce() -> OpenEntryDialog,
    cx: &mut Context<P>,
) {
    match action {
        EntryAction::Change(change) => services.update(cx, |s, cx| {
            // A refusal at once leaves nothing to undo: the header still
            // shows the value it had.
            let _ = s.edit_entry(key, change, cx);
        }),
        EntryAction::Favourite(on) => services.update(cx, |s, cx| {
            let _ = s.set_favourite(key, *on, cx);
        }),
        EntryAction::Edit => cx.emit(open()),
    }
}

/// Watches `header` for its actions, sent as [`act`] does; `target`
/// names the work open and how the dialog shows it.
pub fn wire<P: EventEmitter<OpenEntryDialog>>(
    header: &Entity<EntryHeader>,
    services: Entity<Services>,
    target: impl Fn(&P, &App) -> Option<OpenEntryDialog> + 'static,
    cx: &mut Context<P>,
) {
    cx.subscribe(header, move |page, _, action: &EntryAction, cx| {
        let Some(open) = target(page, cx) else {
            return;
        };
        let key = open.key;
        act(&services, key, action, move || open, cx);
    })
    .detach();
}

/// The message id of why an edit did not stay.
#[must_use]
pub const fn refusal_message(why: &Refused) -> &'static str {
    match why {
        Refused::Tracker(_) => "entry-refused",
        Refused::ListGone => "entry-refused-list-gone",
        Refused::TooLate => "entry-refused-too-late",
        Refused::Invalid(_) => "entry-refused-invalid",
        Refused::Hidden => "entry-blocked-hidden",
        Refused::Deleting => "entry-blocked-deleting",
        Refused::NotListed => "entry-blocked-not-listed",
        Refused::SignedOut => "entry-blocked-signed-out",
        Refused::Store => "entry-failed",
    }
}

/// Why the last edit of `key` did not stay, with a button that forgets
/// it; `None` when every edit stayed.
pub fn refusal_line<P: 'static>(
    services: &Entity<Services>,
    key: RemoteKey,
    cx: &mut Context<P>,
) -> Option<gpui::AnyElement> {
    let message = refusal_message(&services.read(cx).edit_refusal(key)?.why);
    let theme = Theme::get(cx).clone();
    let s = services.clone();
    let dismiss = action_button(
        "entry-refusal-dismiss",
        cx.t("notice-dismiss"),
        ButtonKind::Ghost,
        cx,
    )
    .debug_selector(|| "entry-refusal-dismiss".into())
    .on_click(move |_, _, cx| {
        s.update(cx, |s, cx| s.dismiss_edit_refusal(key, cx));
    });
    Some(
        div()
            .debug_selector(move || format!("entry-refusal:{message}"))
            .flex()
            .items_center()
            .gap(theme.spacing.sm)
            .child(
                div()
                    .text_size(theme.text.small)
                    .text_color(theme.colors.error)
                    .child(cx.t(message)),
            )
            .child(dismiss)
            .into_any_element(),
    )
}

/// The undo line's text for a removed `title`.
#[must_use]
pub fn deleted_text(title: &str, cx: &App) -> SharedString {
    let mut args = FluentArgs::new();
    args.set("title", title.to_owned());
    cx.t_args("entry-deleted", &args)
}
