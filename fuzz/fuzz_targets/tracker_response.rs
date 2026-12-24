// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Tracker responses from arbitrary bytes: every read the adapter makes,
//! decoded from one canned body, with no network. The first byte picks
//! the HTTP status.

#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use tracker::anilist::{Client, ClientIds};
use tracker::catalog::{
    AiringQuery, AiringScope, BrowseQuery, DiscoverFilters, DiscoverList, PageRequest, SearchQuery,
    TimeRange,
};
use tracker::editor::ListOp;
use tracker::model::{EntryUpdate, ListStatus, MediaKind, Progress, RemoteId, UserId};
use tracker::{AccessToken, AdultContent, StudioId, Tracker as _};

const STATUSES: [u16; 6] = [200, 200, 400, 401, 404, 500];

fn client() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(|| Client::new(ClientIds::default()))
}

fuzz_target!(|data: &[u8]| {
    let Some((&first, body)) = data.split_first() else {
        return;
    };
    let c = client();
    c.fuzz_respond(STATUSES[usize::from(first) % STATUSES.len()], body);
    let token = AccessToken::parse("fuzz.token.0123456789abcdef").expect("a valid shape");
    let t = Some(&token);
    let user = UserId(1);
    let id = RemoteId(1);
    let page = PageRequest::first(20);
    for kind in [MediaKind::Anime, MediaKind::Manga] {
        for adult in [AdultContent::Exclude, AdultContent::Include] {
            let _ = c.media_details(t, kind, id, adult);
            let _ = c.media_facts(t, kind, id, adult);
            let _ = c.search_page(
                t,
                &SearchQuery {
                    kind,
                    text: "lantern".into(),
                    adult,
                    page,
                },
            );
            let _ = c.browse(
                t,
                &BrowseQuery {
                    kind: Some(kind),
                    list: DiscoverList::Trending,
                    filters: DiscoverFilters::default(),
                    adult,
                    page,
                },
            );
            let _ = c.airing(
                t,
                &AiringQuery {
                    range: TimeRange {
                        start: 0,
                        end: 604_800,
                    },
                    scope: AiringScope::All,
                    adult,
                    page,
                },
            );
        }
        let _ = c.list(&token, user, kind);
        let _ = c.media(t, kind, id);
        let _ = c.search(t, kind, "lantern");
        let _ = c.entry(&token, user, kind, id);
        let _ = c.remove_entry(&token, user, kind, id);
        let _ = c.update_entry(
            &token,
            &EntryUpdate {
                entry: None,
                kind,
                media: id,
                status: Some(ListStatus::Current),
                progress: Some(Progress {
                    count: 3,
                    volumes: 1,
                }),
            },
        );
        let _ = c.characters(t, kind, id, page);
        let _ = c.staff(t, kind, id, page);
        let _ = c.media_versions(t, kind, &[id, RemoteId(2)]);
        let _ = c.custom_lists(&token, kind);
        let _ = c.create_custom_list(&token, kind, "Later");
        let _ = c.rename_custom_list(&token, user, kind, "Later", "Soon", false);
        let _ = c.delete_custom_list(&token, user, kind, "Soon");
        let _ = c.set_entry_lists(&token, user, kind, id, &["Later".into()]);
        let _ = c.dry_run(
            &token,
            user,
            &ListOp::CreateList {
                kind,
                name: "Later".into(),
            },
        );
    }
    let _ = c.viewer(&token);
    let _ = c.genres();
    let _ = c.tags();
    let _ = c.episodes(t, id);
    let _ = c.studio_media(t, StudioId(1), page);
    let _ = c.list_settings(&token);
});
