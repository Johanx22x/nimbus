// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Catalogue reads against the local fake server. No live calls; every
//! title, text and id here is fictional.

use serde_json::{Value, json};

use super::{catalog::*, *};
use crate::{
    AdultContent, AiringQuery, AiringScope, BrowseQuery, DiscoverFilters, DiscoverList,
    DiscoverSort, ImageUrl, MediaFormat, PageRequest, ReleaseStatus, Rgb, SearchQuery, Season,
    SeasonYear, TimeRange, TitleOrder,
    http::tests::{FakeClock, test_settings},
    test_server::{Canned, FakeServer},
};

fn client(responses: Vec<Canned>) -> (Client, FakeServer) {
    let server = FakeServer::start(responses);
    let http = Http::new(&server.url(), 30, test_settings(FakeClock::new()));
    (Client::with_http(http), server)
}

fn token() -> AccessToken {
    AccessToken::parse("FICTIONAL-token-for-catalogue-tests").unwrap()
}

fn sent(server: &FakeServer, i: usize) -> Value {
    serde_json::from_str(&server.requests()[i].body).unwrap()
}

fn img(path: &str) -> String {
    format!("https://{}/fictional/{path}", IMAGE_HOSTS[0])
}

fn card_json(id: u64, adult: bool, episodes: Option<u32>) -> Value {
    json!({
        "id": id, "type": "ANIME", "isAdult": adult,
        "title": { "romaji": format!("Kyokou {id}"), "english": format!("Fiction {id}"), "native": null },
        "synonyms": [], "episodes": episodes, "chapters": null, "volumes": null,
        "startDate": { "year": 2031 },
        "format": "TV", "status": "RELEASING", "season": "SPRING", "seasonYear": 2031,
        "weightedScore": 77, "genres": ["Drama", null, "Mystery"],
        "coverImage": {
            "extraLarge": img("xl.jpg"), "large": img("l.jpg"), "medium": img("m.jpg"),
            "color": "#a1b2c3"
        },
        "nextAiringEpisode": { "airingAt": 1_900_000_000, "episode": 4 }
    })
}

fn page_json(root: &str, items: &[Value], has_next: bool) -> String {
    json!({ "data": { "Page": { "pageInfo": { "hasNextPage": has_next }, root: items } } })
        .to_string()
}

// --- Work page --------------------------------------------------------------

fn details_json() -> String {
    let mut m = card_json(5, false, Some(12));
    let o = m.as_object_mut().unwrap();
    o.insert(
        "description".into(),
        json!("A <i>made-up</i> tale &amp; more.<br>\n<br>\n<script>x()</script>(Source: none)"),
    );
    o.insert("bannerImage".into(), json!(img("banner.jpg")));
    o.insert(
        "startDate".into(),
        json!({ "year": 2031, "month": 4, "day": null }),
    );
    o.insert(
        "endDate".into(),
        json!({ "year": null, "month": null, "day": null }),
    );
    o.insert(
        "mediaListEntry".into(),
        json!({ "id": 900, "status": "CURRENT", "progress": 3, "score": 80,
                "media": { "id": 5, "type": "ANIME" } }),
    );
    o.insert("updatedAt".into(), json!(1_900_000_500));
    json!({ "data": { "Media": m } }).to_string()
}

#[test]
fn long_titles_and_genre_floods_are_cut() {
    let mut m = card_json(5, false, Some(12));
    let o = m.as_object_mut().unwrap();
    o.insert(
        "title".into(),
        json!({ "romaji": "ä".repeat(5000), "english": null, "native": null }),
    );
    o.insert("synonyms".into(), json!(vec!["x".repeat(900); 100]));
    let mut genres: Vec<String> = (0..100).map(|i| format!("Genre {i}")).collect();
    genres[0] = "g".repeat(300);
    o.insert("genres".into(), json!(genres));
    let body = json!({ "data": { "Media": m } }).to_string();
    let (c, _server) = client(vec![Canned::json(200, &body)]);
    let d = c
        .media_details(None, MediaKind::Anime, RemoteId(5), AdultContent::Exclude)
        .unwrap();
    let media = &d.card.media;
    assert_eq!(media.title.romaji.as_ref().unwrap().chars().count(), 512);
    assert_eq!(media.synonyms.len(), 32);
    assert!(media.synonyms.iter().all(|s| s.chars().count() == 512));
    assert_eq!(d.card.genres.len(), 32);
    assert_eq!(d.card.genres[0].chars().count(), 64);
    assert_eq!(d.card.genres[1], "Genre 1");
}

#[test]
fn a_work_page_carries_its_synonyms_into_the_cache() {
    let mut m = card_json(5, false, None);
    m["type"] = json!("MANGA");
    m["synonyms"] = json!([
        "Example Manga",
        null,
        "The Example\u{202e} Book",
        "\u{200b}",
        "Example\nTales"
    ]);
    let body = json!({ "data": { "Media": m } }).to_string();
    let (c, server) = client(vec![Canned::json(200, &body)]);
    let d = c
        .media_details(None, MediaKind::Manga, RemoteId(5), AdultContent::Exclude)
        .unwrap();
    assert!(
        sent(&server, 0)["query"]
            .as_str()
            .unwrap()
            .contains(" synonyms ")
    );
    let synonyms = ["Example Manga", "The Example Book", "Example Tales"];
    assert_eq!(d.card.media.synonyms, synonyms);
    // The catalogue cache keeps pages as their serialised form.
    let kept: crate::MediaDetails =
        serde_json::from_str(&serde_json::to_string(&d).unwrap()).unwrap();
    assert_eq!(kept.card.media.synonyms, synonyms);
}

#[test]
fn a_work_page_is_read_whole() {
    let (c, server) = client(vec![Canned::json(200, &details_json())]);
    let d = c
        .media_details(
            Some(&token()),
            MediaKind::Anime,
            RemoteId(5),
            AdultContent::Exclude,
        )
        .unwrap();
    let body = sent(&server, 0);
    assert_eq!(body["query"], queries::MEDIA_DETAILS);
    assert_eq!(body["variables"], json!({ "id": 5, "type": "ANIME" }));
    assert_eq!(
        server.requests()[0].header("authorization").as_deref(),
        Some("Bearer FICTIONAL-token-for-catalogue-tests")
    );

    assert_eq!(
        d.synopsis.as_deref(),
        Some("A made-up tale & more.\n\n(Source: none)")
    );
    assert_eq!(
        d.banner.as_ref().map(ImageUrl::as_str),
        Some(img("banner.jpg").as_str())
    );
    assert_eq!(
        d.started,
        Some(crate::PartialDate {
            year: Some(2031),
            month: Some(4),
            day: None
        })
    );
    assert_eq!(d.ended, None);
    assert_eq!(d.updated_at, Some(1_900_000_500));
    // A copy of the page written out leaves the user's entry behind.
    let kept: crate::MediaDetails =
        serde_json::from_str(&serde_json::to_string(&d).unwrap()).unwrap();
    assert_eq!(kept.list_entry, None);
    assert_eq!(kept.card, d.card);
    let entry = d.list_entry.unwrap();
    assert_eq!(entry.status, ListStatus::Current);
    assert_eq!(entry.progress.count, 3);

    let card = d.card;
    assert_eq!(card.media.id, RemoteId(5));
    assert_eq!(card.media.title.english.as_deref(), Some("Fiction 5"));
    assert_eq!(card.media.episodes, Some(12));
    assert_eq!(card.format, Some(MediaFormat::Tv));
    assert_eq!(card.status, Some(ReleaseStatus::Releasing));
    assert_eq!(card.season, Some(Season::Spring));
    assert_eq!(card.season_year, Some(2031));
    assert_eq!(card.genres, ["Drama", "Mystery"]);
    assert_eq!(card.average_score, Some(77));
    assert_eq!(
        card.cover.extra_large.as_ref().map(ImageUrl::as_str),
        Some(img("xl.jpg").as_str())
    );
    assert_eq!(
        card.cover.large.as_ref().map(ImageUrl::path),
        Some("/fictional/l.jpg")
    );
    assert_eq!(
        card.cover.medium.as_ref().map(ImageUrl::path),
        Some("/fictional/m.jpg")
    );
    assert_eq!(card.cover.color, Some(Rgb(0xa1, 0xb2, 0xc3)));
    assert_eq!(
        card.next_airing,
        Some(crate::NextAiring {
            episode: 4,
            airing_at: 1_900_000_000
        })
    );
}

#[test]
fn a_work_page_without_a_token_or_an_entry_has_none() {
    let mut m = card_json(5, false, None);
    let o = m.as_object_mut().unwrap();
    o.insert("description".into(), json!("<br>"));
    o.insert("mediaListEntry".into(), Value::Null);
    let (c, server) = client(vec![
        Canned::json(200, &json!({ "data": { "Media": m } }).to_string()),
        Canned::json(200, r#"{"data":{"Media":null}}"#),
    ]);
    let d = c
        .media_details(None, MediaKind::Anime, RemoteId(5), AdultContent::Exclude)
        .unwrap();
    assert_eq!(d.list_entry, None);
    // Markup alone is no synopsis.
    assert_eq!(d.synopsis, None);
    assert_eq!(d.banner, None);
    assert_eq!(server.requests()[0].header("authorization"), None);
    assert_eq!(
        c.media_details(None, MediaKind::Anime, RemoteId(6), AdultContent::Exclude),
        Err(Error::NotFound)
    );
}

#[test]
fn unsafe_image_urls_and_odd_values_are_dropped() {
    let mut m = card_json(5, false, None);
    let o = m.as_object_mut().unwrap();
    o.insert(
        "coverImage".into(),
        json!({
            "extraLarge": format!("http://{}/a.jpg", IMAGE_HOSTS[0]),
            "large": "https://elsewhere.example.test/a.jpg",
            "medium": format!("https://{}@elsewhere.example.test/a.jpg", IMAGE_HOSTS[0]),
            "color": "red"
        }),
    );
    o.insert("bannerImage".into(), json!("javascript:alert(1)"));
    o.insert("format".into(), json!("HOLOGRAM"));
    o.insert("status".into(), json!("SOMEDAY"));
    o.insert("season".into(), json!(null));
    o.insert("weightedScore".into(), json!(101));
    o.insert(
        "nextAiringEpisode".into(),
        json!({ "airingAt": null, "episode": 2 }),
    );
    let (c, _s) = client(vec![Canned::json(
        200,
        &json!({ "data": { "Media": m } }).to_string(),
    )]);
    let d = c
        .media_details(None, MediaKind::Anime, RemoteId(5), AdultContent::Exclude)
        .unwrap();
    assert_eq!(d.card.cover, crate::CoverImages::default());
    assert_eq!(d.banner, None);
    assert_eq!(d.card.format, None);
    assert_eq!(d.card.status, None);
    assert_eq!(d.card.season, None);
    assert_eq!(d.card.average_score, None);
    assert_eq!(d.card.next_airing, None);
}

#[test]
fn the_image_allowlist_is_the_measured_host() {
    assert_eq!(IMAGE_HOSTS.len(), 1);
    assert!(IMAGE_HOSTS.iter().all(|h| *h == h.to_ascii_lowercase()));
    assert!(ImageUrl::parse(&img("a.png"), IMAGE_HOSTS).is_some());
}

// --- Search -----------------------------------------------------------------

fn search(text: &str, adult: AdultContent, page: PageRequest) -> SearchQuery {
    SearchQuery {
        kind: MediaKind::Anime,
        text: text.into(),
        adult,
        page,
    }
}

#[test]
fn search_pages_exclude_adult_works_by_default() {
    let (c, server) = client(vec![
        Canned::json(200, &page_json("media", &[card_json(1, false, None)], true)),
        Canned::json(
            200,
            &page_json(
                "media",
                &[card_json(2, true, None), card_json(3, false, None)],
                false,
            ),
        ),
    ]);
    let p = c
        .search_page(
            None,
            &search(
                "  kyokou  ",
                AdultContent::default(),
                PageRequest::first(20),
            ),
        )
        .unwrap();
    assert_eq!(p.page, 1);
    assert!(p.has_next);
    assert_eq!(p.items[0].media.id, RemoteId(1));
    let body = sent(&server, 0);
    assert_eq!(body["query"], queries::MEDIA_PAGE);
    assert_eq!(
        body["variables"],
        json!({ "page": 1, "perPage": 20, "type": "ANIME", "search": "kyokou",
                "sort": ["SEARCH_MATCH", "ID"], "isAdult": false })
    );

    // Included: the filter is left out, and each result carries its flag.
    let p = c
        .search_page(
            Some(&token()),
            &search(
                "kyokou",
                AdultContent::Include,
                PageRequest {
                    page: 2,
                    per_page: 50,
                },
            ),
        )
        .unwrap();
    assert_eq!(p.page, 2);
    assert!(!p.has_next);
    assert_eq!(p.items[0].media.is_adult, Some(true));
    assert_eq!(p.items[1].media.is_adult, Some(false));
    let vars = &sent(&server, 1)["variables"];
    assert!(vars.get("isAdult").is_none(), "{vars}");
    assert_eq!(vars["page"], 2);
}

#[test]
fn bad_searches_are_refused_before_sending() {
    let (c, server) = client(vec![]);
    let ok = PageRequest::first(10);
    let long = "x".repeat(MAX_SEARCH_LEN + 1);
    for (q, why) in [
        (search("   ", AdultContent::Exclude, ok), "empty search"),
        (
            search(&long, AdultContent::Exclude, ok),
            "search text too long",
        ),
        (
            search(
                "a",
                AdultContent::Exclude,
                PageRequest {
                    page: 0,
                    per_page: 10,
                },
            ),
            "page numbers start at 1",
        ),
        (
            search(
                "a",
                AdultContent::Exclude,
                PageRequest {
                    page: u32::MAX,
                    per_page: 10,
                },
            ),
            "page numbers start at 1",
        ),
        (
            search("a", AdultContent::Exclude, PageRequest::first(0)),
            "page size out of range",
        ),
        (
            search(
                "a",
                AdultContent::Exclude,
                PageRequest::first(MAX_PER_PAGE + 1),
            ),
            "page size out of range",
        ),
    ] {
        assert_eq!(c.search_page(None, &q), Err(Error::Invalid(why)));
    }
    assert!(server.requests().is_empty());
}

#[test]
fn a_page_without_its_page_is_a_decode_error() {
    let (c, _s) = client(vec![
        Canned::json(200, r#"{"data":{"Page":null}}"#),
        Canned::json(200, r#"{"data":{"Page":{"media":[null]}}}"#),
    ]);
    let q = search("a", AdultContent::Exclude, PageRequest::first(5));
    assert!(matches!(c.search_page(None, &q), Err(Error::Decode(_))));
    // No page info means no next page; null items are skipped.
    let p = c.search_page(None, &q).unwrap();
    assert!(p.items.is_empty() && !p.has_next);
}

// --- Discover ---------------------------------------------------------------

fn browse(kind: MediaKind, list: DiscoverList, filters: DiscoverFilters) -> BrowseQuery {
    BrowseQuery {
        kind: Some(kind),
        list,
        filters,
        adult: AdultContent::Exclude,
        page: PageRequest::first(30),
    }
}

/// The variables `q` sends, after the page, kind and adult ones.
fn browse_vars(q: &BrowseQuery) -> Value {
    let (c, server) = client(vec![Canned::json(200, &page_json("media", &[], false))]);
    c.browse(None, q).unwrap();
    let body = sent(&server, 0);
    assert_eq!(body["query"], queries::MEDIA_PAGE);
    let mut vars = body["variables"].as_object().unwrap().clone();
    assert_eq!(vars.remove("page"), Some(json!(1)));
    assert_eq!(vars.remove("perPage"), Some(json!(30)));
    assert_eq!(vars.remove("isAdult"), Some(json!(false)));
    vars.remove("type");
    Value::Object(vars)
}

#[test]
fn each_discover_list_sends_its_order() {
    let none = DiscoverFilters::default;
    let anime = MediaKind::Anime;
    assert_eq!(
        browse_vars(&browse(anime, DiscoverList::Trending, none())),
        json!({ "sort": ["TRENDING_DESC", "POPULARITY_DESC", "ID"] })
    );
    let spring = SeasonYear {
        season: Season::Spring,
        year: 2031,
    };
    assert_eq!(
        browse_vars(&browse(
            anime,
            DiscoverList::PopularInSeason(spring),
            none()
        )),
        json!({ "sort": ["POPULARITY_DESC", "ID"], "season": "SPRING", "seasonYear": 2031 })
    );
    assert_eq!(
        browse_vars(&browse(MediaKind::Manga, DiscoverList::Upcoming, none())),
        json!({ "sort": ["POPULARITY_DESC", "ID"], "status": "NOT_YET_RELEASED" })
    );
    assert_eq!(
        browse_vars(&browse(MediaKind::Manga, DiscoverList::AllTimeTop, none())),
        json!({ "sort": ["SCORE_DESC", "POPULARITY_DESC", "ID"] })
    );
}

#[test]
fn discover_filters_are_sent() {
    let f = DiscoverFilters {
        format: Some(MediaFormat::OneShot),
        genres: vec!["Slice of Life".into(), "Drama".into()],
        tags: vec!["Time Skip".into()],
        year: Some(2031),
        ..DiscoverFilters::default()
    };
    assert_eq!(
        browse_vars(&browse(MediaKind::Manga, DiscoverList::AllTimeTop, f)),
        json!({ "sort": ["SCORE_DESC", "POPULARITY_DESC", "ID"], "format": "ONE_SHOT",
                "genres": ["Slice of Life", "Drama"], "tags": ["Time Skip"],
                "startAfter": 20_309_999, "startBefore": 20_319_999 })
    );
    // A season and its year replace the start-date bounds.
    let f = DiscoverFilters {
        format: Some(MediaFormat::Movie),
        year: Some(2031),
        season: Some(Season::Fall),
        ..DiscoverFilters::default()
    };
    assert_eq!(
        browse_vars(&browse(MediaKind::Anime, DiscoverList::Trending, f)),
        json!({ "sort": ["TRENDING_DESC", "POPULARITY_DESC", "ID"], "format": "MOVIE",
                "season": "FALL", "seasonYear": 2031 })
    );
}

#[test]
fn the_browse_list_takes_its_sort_status_and_search_from_the_filters() {
    let anime = MediaKind::Anime;
    let with = |sort, search: Option<&str>, status| DiscoverFilters {
        sort,
        search: search.map(str::to_owned),
        status,
        ..DiscoverFilters::default()
    };
    assert_eq!(
        browse_vars(&browse(anime, DiscoverList::Browse, with(None, None, None))),
        json!({ "sort": ["TRENDING_DESC", "POPULARITY_DESC", "ID"] }),
        "trending by default"
    );
    for (sort, sent) in [
        (
            DiscoverSort::Trending,
            json!(["TRENDING_DESC", "POPULARITY_DESC", "ID"]),
        ),
        (DiscoverSort::Popularity, json!(["POPULARITY_DESC", "ID"])),
        (
            DiscoverSort::Score,
            json!(["SCORE_DESC", "POPULARITY_DESC", "ID"]),
        ),
        (
            DiscoverSort::Title(TitleOrder::Romaji),
            json!(["TITLE_ROMAJI", "ID"]),
        ),
        (
            DiscoverSort::Title(TitleOrder::English),
            json!(["TITLE_ENGLISH", "ID"]),
        ),
        (
            DiscoverSort::Title(TitleOrder::Native),
            json!(["TITLE_NATIVE", "ID"]),
        ),
    ] {
        assert_eq!(
            browse_vars(&browse(
                anime,
                DiscoverList::Browse,
                with(Some(sort), None, None)
            )),
            json!({ "sort": sent }),
            "{sort:?}"
        );
    }
    // The newest list is of works already out, unless a status is asked.
    assert_eq!(
        browse_vars(&browse(
            anime,
            DiscoverList::Browse,
            with(Some(DiscoverSort::Newest), None, None)
        )),
        json!({ "sort": ["START_DATE_DESC", "ID"], "statusNot": "NOT_YET_RELEASED" })
    );
    assert_eq!(
        browse_vars(&browse(
            anime,
            DiscoverList::Browse,
            with(
                Some(DiscoverSort::Newest),
                None,
                Some(ReleaseStatus::Finished)
            )
        )),
        json!({ "sort": ["START_DATE_DESC", "ID"], "status": "FINISHED" })
    );
    assert_eq!(
        browse_vars(&browse(
            anime,
            DiscoverList::Browse,
            with(
                Some(DiscoverSort::Relevance),
                Some("  kite  "),
                Some(ReleaseStatus::Releasing)
            )
        )),
        json!({ "sort": ["SEARCH_MATCH", "ID"], "search": "kite", "status": "RELEASING" })
    );
    // A list's own order gives way to the one asked for.
    assert_eq!(
        browse_vars(&browse(
            MediaKind::Manga,
            DiscoverList::Upcoming,
            with(Some(DiscoverSort::Title(TitleOrder::Romaji)), None, None)
        )),
        json!({ "sort": ["TITLE_ROMAJI", "ID"], "status": "NOT_YET_RELEASED" })
    );
}

#[test]
fn tags_are_read_once_each_and_unknown_flags_count_as_adult() {
    let body = json!({ "data": { "MediaTagCollection": [
        { "name": "Time Skip", "category": "Setting-Time", "isAdult": false },
        { "name": "Time Skip", "category": "Other", "isAdult": false },
        { "name": "Fictional Adult Tag", "category": "Sexual Content", "isAdult": true },
        { "name": "No Flag", "category": null, "isAdult": null },
        { "name": "Bad\u{7}Name", "category": "Theme", "isAdult": false },
        { "name": "Odd\u{200b}Name", "category": "Theme", "isAdult": false },
        { "name": "\u{200b}", "category": "Theme", "isAdult": false },
        { "name": null, "category": "Theme", "isAdult": false },
        null
    ] } })
    .to_string();
    let (c, server) = client(vec![Canned::json(200, &body)]);
    let tags = c.tags().unwrap();
    assert_eq!(sent(&server, 0)["query"], queries::TAGS);
    assert_eq!(server.requests()[0].header("authorization"), None);
    let got: Vec<_> = tags
        .iter()
        .map(|t| (t.name.as_str(), t.category.as_deref(), t.adult))
        .collect();
    assert_eq!(
        got,
        [
            ("Time Skip", Some("Setting-Time"), false),
            ("Fictional Adult Tag", Some("Sexual Content"), true),
            ("No Flag", None, true),
            ("Odd\u{200b}Name", Some("Theme"), false),
        ]
    );
    // The name goes back exactly as it came; only its label is cleaned.
    assert_eq!(tags[3].label, "OddName");
    assert_eq!(tags[0].label, "Time Skip");
}

#[test]
fn adult_tags_are_refused_while_adult_works_are_out() {
    let body = json!({ "data": { "MediaTagCollection": [
        { "name": "Time Skip", "category": "Theme", "isAdult": false },
        { "name": "Fictional Adult Tag", "category": "Theme", "isAdult": true }
    ] } })
    .to_string();
    let (c, server) = client(vec![
        Canned::json(200, &body),
        Canned::json(200, &page_json("media", &[], false)),
        Canned::json(200, &page_json("media", &[], false)),
    ]);
    c.tags().unwrap();
    let with = |tag: &str, adult| BrowseQuery {
        adult,
        ..browse(
            MediaKind::Anime,
            DiscoverList::Browse,
            DiscoverFilters {
                tags: vec![tag.into()],
                ..DiscoverFilters::default()
            },
        )
    };
    assert!(matches!(
        c.browse(None, &with("Fictional Adult Tag", AdultContent::Exclude)),
        Err(Error::Invalid("an adult tag while adult works are out"))
    ));
    assert_eq!(server.requests().len(), 1, "refused before sending");
    c.browse(None, &with("Time Skip", AdultContent::Exclude))
        .unwrap();
    c.browse(None, &with("Fictional Adult Tag", AdultContent::Include))
        .unwrap();
    assert_eq!(
        sent(&server, 2)["variables"]["tags"],
        json!(["Fictional Adult Tag"])
    );
}

#[test]
fn a_mixed_browse_is_one_read_of_both_kinds() {
    let mut manga = card_json(2, false, None);
    manga["type"] = json!("MANGA");
    manga["format"] = json!("MANGA");
    let mut untyped = card_json(3, false, None);
    untyped["type"] = Value::Null;
    let (c, server) = client(vec![
        Canned::json(
            200,
            &page_json(
                "media",
                &[card_json(1, false, Some(12)), manga, untyped],
                false,
            ),
        ),
        Canned::json(200, &page_json("media", &[], false)),
    ]);
    let q = BrowseQuery {
        kind: None,
        ..browse(
            MediaKind::Anime,
            DiscoverList::Trending,
            DiscoverFilters::default(),
        )
    };
    let page = c.browse(None, &q).unwrap();
    let vars = &sent(&server, 0)["variables"];
    assert_eq!(vars.get("type"), None, "no type: both kinds");
    let kinds: Vec<_> = page.items.iter().map(|c| c.media.kind).collect();
    assert_eq!(kinds, [MediaKind::Anime, MediaKind::Manga]);
    assert_eq!(page.skipped, 1, "a work without a type is skipped");
    // With a kind, the type is sent.
    c.browse(
        None,
        &browse(
            MediaKind::Manga,
            DiscoverList::Trending,
            DiscoverFilters::default(),
        ),
    )
    .unwrap();
    assert_eq!(sent(&server, 1)["variables"]["type"], "MANGA");
    // A format narrows a mixed list to its own kind.
    let q = BrowseQuery {
        kind: None,
        ..browse(
            MediaKind::Anime,
            DiscoverList::Browse,
            DiscoverFilters {
                format: Some(MediaFormat::Movie),
                ..DiscoverFilters::default()
            },
        )
    };
    assert_eq!(browse_vars(&q)["format"], "MOVIE");
}

#[test]
fn filters_that_do_not_fit_are_refused_before_sending() {
    let (c, server) = client(vec![]);
    let winter = SeasonYear {
        season: Season::Winter,
        year: 2031,
    };
    let cases = [
        (
            MediaKind::Anime,
            DiscoverList::PopularInSeason(winter),
            DiscoverFilters {
                year: Some(2030),
                ..DiscoverFilters::default()
            },
            "the seasonal list sets its own season",
        ),
        (
            MediaKind::Manga,
            DiscoverList::PopularInSeason(winter),
            DiscoverFilters::default(),
            "seasons are for anime",
        ),
        (
            MediaKind::Anime,
            DiscoverList::Trending,
            DiscoverFilters {
                season: Some(Season::Summer),
                ..DiscoverFilters::default()
            },
            "a season needs a year",
        ),
        (
            MediaKind::Anime,
            DiscoverList::Trending,
            DiscoverFilters {
                format: Some(MediaFormat::Novel),
                ..DiscoverFilters::default()
            },
            "the format belongs to the other kind",
        ),
        (
            MediaKind::Anime,
            DiscoverList::Trending,
            DiscoverFilters {
                year: Some(0),
                ..DiscoverFilters::default()
            },
            "year out of range",
        ),
        (
            MediaKind::Anime,
            DiscoverList::Trending,
            DiscoverFilters {
                genres: vec![" ".into()],
                ..DiscoverFilters::default()
            },
            "bad genre name",
        ),
        (
            MediaKind::Anime,
            DiscoverList::Trending,
            DiscoverFilters {
                genres: vec!["a\nb".into()],
                ..DiscoverFilters::default()
            },
            "bad genre name",
        ),
        (
            MediaKind::Anime,
            DiscoverList::Trending,
            DiscoverFilters {
                genres: vec!["g".repeat(MAX_GENRE_LEN + 1)],
                ..DiscoverFilters::default()
            },
            "bad genre name",
        ),
    ];
    for (kind, list, filters, why) in cases {
        let q = browse(kind, list, filters);
        assert_eq!(c.browse(None, &q), Err(Error::Invalid(why)), "{q:?}");
    }
    let mut q = browse(
        MediaKind::Anime,
        DiscoverList::Trending,
        DiscoverFilters::default(),
    );
    q.page.per_page = 0;
    assert_eq!(
        c.browse(None, &q),
        Err(Error::Invalid("page size out of range"))
    );
    assert!(server.requests().is_empty());
}

#[test]
fn bad_names_searches_and_sorts_are_refused_before_sending() {
    let (c, server) = client(vec![]);
    let cases = [
        (
            MediaKind::Anime,
            DiscoverList::Browse,
            DiscoverFilters {
                tags: vec!["a\tb".into()],
                ..DiscoverFilters::default()
            },
            "bad tag name",
        ),
        (
            MediaKind::Anime,
            DiscoverList::Browse,
            DiscoverFilters {
                tags: (0..=MAX_FILTER_NAMES).map(|n| format!("Tag {n}")).collect(),
                ..DiscoverFilters::default()
            },
            "too many genres or tags",
        ),
        (
            MediaKind::Anime,
            DiscoverList::Browse,
            DiscoverFilters {
                genres: vec!["hentai".into()],
                ..DiscoverFilters::default()
            },
            "an adult-only genre while adult works are out",
        ),
        (
            MediaKind::Anime,
            DiscoverList::Browse,
            DiscoverFilters {
                sort: Some(DiscoverSort::Relevance),
                ..DiscoverFilters::default()
            },
            "sorting by relevance needs a search",
        ),
        (
            MediaKind::Anime,
            DiscoverList::Browse,
            DiscoverFilters {
                search: Some("   ".into()),
                ..DiscoverFilters::default()
            },
            "empty search",
        ),
        (
            MediaKind::Anime,
            DiscoverList::Browse,
            DiscoverFilters {
                search: Some("s".repeat(MAX_SEARCH_LEN + 1)),
                ..DiscoverFilters::default()
            },
            "search text too long",
        ),
        (
            MediaKind::Anime,
            DiscoverList::Upcoming,
            DiscoverFilters {
                status: Some(ReleaseStatus::Finished),
                ..DiscoverFilters::default()
            },
            "the upcoming list sets its own status",
        ),
    ];
    for (kind, list, filters, why) in cases {
        let q = browse(kind, list, filters);
        assert_eq!(c.browse(None, &q), Err(Error::Invalid(why)), "{q:?}");
    }
    // The account allows adult works: an adult-only genre may go.
    let mut q = browse(
        MediaKind::Anime,
        DiscoverList::Browse,
        DiscoverFilters {
            genres: vec!["Hentai".into()],
            ..DiscoverFilters::default()
        },
    );
    q.adult = AdultContent::Include;
    assert!(server.requests().is_empty());
    let (c, server) = client(vec![Canned::json(200, &page_json("media", &[], false))]);
    c.browse(None, &q).unwrap();
    assert_eq!(sent(&server, 0)["variables"]["genres"], json!(["Hentai"]));
}

#[test]
fn genres_are_read_without_a_token() {
    let (c, server) = client(vec![Canned::json(
        200,
        r#"{"data":{"GenreCollection":["Drama",null,"Mystery"]}}"#,
    )]);
    assert_eq!(names(&c.genres().unwrap()), ["Drama", "Mystery"]);
    assert_eq!(sent(&server, 0)["query"], queries::GENRES);
    assert_eq!(server.requests()[0].header("authorization"), None);
}

fn names(genres: &[crate::Genre]) -> Vec<&str> {
    genres.iter().map(|g| g.name.as_str()).collect()
}

#[test]
fn genres_keep_valid_names_once_and_flag_the_adult_only_one() {
    let mut list = vec![
        json!("Drama"),
        json!("Hentai"),
        json!("Drama"),
        json!("HENTAI"),
        json!("Bad\u{7}Name"),
        json!("x".repeat(65)),
        json!("y".repeat(64)),
        json!("   "),
        json!("Odd\u{200b}Genre"),
        json!("\u{200b}"),
    ];
    list.extend((0..200).map(|n| json!(format!("Genre {n}"))));
    let body = json!({ "data": { "GenreCollection": list } }).to_string();
    let (c, _s) = client(vec![Canned::json(200, &body)]);
    let genres = c.genres().unwrap();
    assert_eq!(genres.len(), super::catalog::MAX_GENRES);
    let y = "y".repeat(64);
    assert_eq!(
        names(&genres[..5]),
        ["Drama", "Hentai", "HENTAI", y.as_str(), "Odd\u{200b}Genre"]
    );
    // Sent back exactly as it came; only the label is cleaned, and a
    // name with nothing to show is not offered.
    assert_eq!(genres[4].label, "OddGenre");
    assert_eq!(genres[5].name, "Genre 0");
    let adult: Vec<_> = genres.iter().filter(|g| g.adult_only).collect();
    let adult: Vec<_> = adult.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(adult, ["Hentai", "HENTAI"], "matched in any case");
}

// --- Airing schedule --------------------------------------------------------

fn airing_json(id: u64, at: i64, episode: i64, card: Option<&Value>) -> Value {
    json!({ "id": 7000 + id, "airingAt": at, "episode": episode, "mediaId": id, "media": card })
}

fn airing(scope: AiringScope, adult: AdultContent) -> AiringQuery {
    AiringQuery {
        range: TimeRange {
            start: 1_900_000_000,
            end: 1_900_604_800,
        },
        scope,
        adult,
        page: PageRequest::first(50),
    }
}

#[test]
fn the_schedule_is_read_and_marks_premieres_and_finales() {
    let items = [
        airing_json(1, 1_900_000_000, 1, Some(&card_json(1, false, Some(12)))),
        airing_json(2, 1_900_000_100, 12, Some(&card_json(2, false, Some(12)))),
        airing_json(3, 1_900_000_200, 5, Some(&card_json(3, false, None))),
        airing_json(4, 1_900_000_300, 2, Some(&card_json(4, true, Some(2)))),
        airing_json(5, 1_900_000_400, 3, None),
    ];
    let (c, server) = client(vec![Canned::json(
        200,
        &page_json("airingSchedules", &items, true),
    )]);
    let p = c
        .airing(None, &airing(AiringScope::All, AdultContent::Exclude))
        .unwrap();
    let body = sent(&server, 0);
    assert_eq!(body["query"], queries::AIRING);
    // The range is half-open; the tracker's bounds are both exclusive.
    assert_eq!(
        body["variables"],
        json!({ "page": 1, "perPage": 50, "after": 1_899_999_999, "before": 1_900_604_800,
                "sort": ["TIME", "ID"] })
    );
    assert!(p.has_next);
    // The adult work, and the one without a work, are left out.
    let ids: Vec<u64> = p.items.iter().map(|e| e.media_id.0).collect();
    assert_eq!(ids, [1, 2, 3]);
    assert_eq!(p.skipped, 0);
    let e = &p.items;
    assert_eq!((e[0].episode, e[0].airing_at), (1, 1_900_000_000));
    assert!(e[0].is_premiere() && !e[0].is_finale());
    assert!(e[1].is_finale() && !e[1].is_premiere());
    assert!(!e[2].is_finale());
    assert_eq!(
        e[2].card.as_ref().unwrap().media.title.english.as_deref(),
        Some("Fiction 3")
    );
}

#[test]
fn the_schedule_reads_each_works_banner_from_allowed_hosts_only() {
    let with_banner = |id: u64, banner: Value| {
        let mut c = card_json(id, false, Some(12));
        c["bannerImage"] = banner;
        c
    };
    let items = [
        airing_json(
            1,
            1_900_000_000,
            1,
            Some(&with_banner(1, json!(img("banner.jpg")))),
        ),
        airing_json(
            2,
            1_900_000_100,
            2,
            Some(&with_banner(2, json!("javascript:alert(1)"))),
        ),
        airing_json(3, 1_900_000_200, 3, Some(&card_json(3, false, Some(12)))),
    ];
    let (c, server) = client(vec![Canned::json(
        200,
        &page_json("airingSchedules", &items, false),
    )]);
    let p = c
        .airing(None, &airing(AiringScope::All, AdultContent::Exclude))
        .unwrap();
    assert!(
        sent(&server, 0)["query"]
            .as_str()
            .unwrap()
            .contains(" bannerImage } } } }")
    );
    let banners: Vec<Option<&str>> = p
        .items
        .iter()
        .map(|e| e.banner.as_ref().map(crate::ImageUrl::as_str))
        .collect();
    assert_eq!(banners, [Some(img("banner.jpg").as_str()), None, None]);
}

#[test]
fn adult_works_stay_in_the_schedule_when_included() {
    let items = [airing_json(
        4,
        1_900_000_300,
        2,
        Some(&card_json(4, true, Some(2))),
    )];
    let (c, _s) = client(vec![Canned::json(
        200,
        &page_json("airingSchedules", &items, false),
    )]);
    let p = c
        .airing(None, &airing(AiringScope::All, AdultContent::Include))
        .unwrap();
    assert_eq!(p.items.len(), 1);
    assert_eq!(p.items[0].card.as_ref().unwrap().media.is_adult, Some(true));
    assert!(p.items[0].is_finale());
}

#[test]
fn the_list_schedule_sends_the_works() {
    let (c, server) = client(vec![Canned::json(
        200,
        &page_json("airingSchedules", &[], false),
    )]);
    let scope = AiringScope::Media(vec![RemoteId(30), RemoteId(10)]);
    let p = c
        .airing(Some(&token()), &airing(scope, AdultContent::Exclude))
        .unwrap();
    assert_eq!(p.items.len(), 0);
    assert_eq!(sent(&server, 0)["variables"]["mediaIds"], json!([30, 10]));
}

#[test]
fn an_empty_list_schedule_sends_nothing() {
    let (c, server) = client(vec![]);
    let p = c
        .airing(
            None,
            &airing(AiringScope::Media(vec![]), AdultContent::Exclude),
        )
        .unwrap();
    assert_eq!(p, crate::ResultPage::empty(1));
    assert!(server.requests().is_empty());
}

#[test]
fn bad_schedules_are_refused_before_sending() {
    let (c, server) = client(vec![]);
    let with_range = |start, end| AiringQuery {
        range: TimeRange { start, end },
        ..airing(AiringScope::All, AdultContent::Exclude)
    };
    let max = u64::try_from(i32::MAX).unwrap();
    assert_eq!(
        c.airing(None, &with_range(10, 10)),
        Err(Error::Invalid("empty time range"))
    );
    assert_eq!(
        c.airing(None, &with_range(20, 10)),
        Err(Error::Invalid("empty time range"))
    );
    assert_eq!(
        c.airing(None, &with_range(10, max + 1)),
        Err(Error::Invalid("time range out of range"))
    );
    let mut q = airing(AiringScope::All, AdultContent::Exclude);
    q.page.page = 0;
    assert_eq!(
        c.airing(None, &q),
        Err(Error::Invalid("page numbers start at 1"))
    );
    assert!(server.requests().is_empty());
}

#[test]
fn a_schedule_from_the_epoch_and_to_the_last_second_is_allowed() {
    let (c, server) = client(vec![Canned::json(
        200,
        &page_json("airingSchedules", &[], false),
    )]);
    let max = u64::try_from(i32::MAX).unwrap();
    let q = AiringQuery {
        range: TimeRange { start: 0, end: max },
        ..airing(AiringScope::All, AdultContent::Exclude)
    };
    c.airing(None, &q).unwrap();
    let vars = &sent(&server, 0)["variables"];
    assert_eq!(
        (vars["after"].clone(), vars["before"].clone()),
        (json!(-1), json!(max))
    );
}

#[test]
fn malformed_schedule_items_are_skipped_and_counted() {
    let good = card_json(1, false, Some(3));
    let items = [
        airing_json(1, -5, 1, Some(&good)),
        airing_json(1, 5, -1, Some(&good)),
        json!({ "id": 1, "airingAt": "soon", "episode": 1, "mediaId": 1 }),
        airing_json(
            1,
            1_900_000_000,
            2,
            Some(&json!({ "id": 1, "type": "PODCAST" })),
        ),
        Value::Null,
        airing_json(1, 1_900_000_000, 3, Some(&good)),
    ];
    let (c, _s) = client(vec![Canned::json(
        200,
        &page_json("airingSchedules", &items, false),
    )]);
    let p = c
        .airing(None, &airing(AiringScope::All, AdultContent::Include))
        .unwrap();
    assert_eq!(p.items.len(), 1);
    assert!(p.items[0].is_finale());
    assert_eq!(p.skipped, 4);
}

#[test]
fn malformed_cards_are_skipped_and_counted() {
    let items = [
        card_json(1, false, None),
        json!({ "id": "one", "type": "ANIME", "isAdult": false }),
        json!({ "id": 3, "type": "PODCAST", "isAdult": false }),
        card_json(4, false, None),
    ];
    let (c, _s) = client(vec![Canned::json(200, &page_json("media", &items, true))]);
    let p = c
        .search_page(
            None,
            &search("a", AdultContent::Exclude, PageRequest::first(5)),
        )
        .unwrap();
    let ids: Vec<u64> = p.items.iter().map(|c| c.media.id.0).collect();
    assert_eq!(ids, [1, 4]);
    assert_eq!(p.skipped, 2);
    assert!(p.has_next);
}

#[test]
fn a_bad_next_episode_is_no_next_episode() {
    for next in [
        json!({ "airingAt": -1, "episode": 2 }),
        json!({ "airingAt": 1_900_000_000, "episode": -2 }),
        json!({ "airingAt": 1_900_000_000, "episode": 5_000_000_000_i64 }),
    ] {
        let mut m = card_json(5, false, None);
        m["nextAiringEpisode"] = next;
        let (c, _s) = client(vec![Canned::json(200, &page_json("media", &[m], false))]);
        let p = c
            .search_page(
                None,
                &search("a", AdultContent::Exclude, PageRequest::first(5)),
            )
            .unwrap();
        assert_eq!(p.skipped, 0);
        assert_eq!(p.items[0].next_airing, None);
    }
}

#[test]
fn hidden_adult_content_fails_closed() {
    // Unknown flag, and an adult work the query should not have returned.
    let mut unknown = card_json(2, false, None);
    unknown["isAdult"] = Value::Null;
    let mut missing = card_json(3, false, None);
    missing.as_object_mut().unwrap().remove("isAdult");
    let cards = [
        card_json(1, false, None),
        unknown.clone(),
        missing,
        card_json(4, true, None),
    ];
    let schedule = [
        airing_json(1, 1_900_000_000, 1, Some(&cards[0])),
        airing_json(2, 1_900_000_001, 1, Some(&unknown)),
        airing_json(4, 1_900_000_002, 1, Some(&cards[3])),
        airing_json(9, 1_900_000_003, 1, None),
    ];
    let (c, _s) = client(vec![
        Canned::json(200, &page_json("media", &cards, false)),
        Canned::json(200, &page_json("media", &cards, false)),
        Canned::json(200, &page_json("airingSchedules", &schedule, false)),
        Canned::json(200, &page_json("airingSchedules", &schedule, false)),
    ]);
    let ids = |p: &crate::ResultPage<crate::MediaCard>| -> Vec<u64> {
        p.items.iter().map(|c| c.media.id.0).collect()
    };
    let q = |adult| search("a", adult, PageRequest::first(5));
    let p = c.search_page(None, &q(AdultContent::Exclude)).unwrap();
    assert_eq!(ids(&p), [1]);
    assert_eq!(p.skipped, 0);
    let p = c.search_page(None, &q(AdultContent::Include)).unwrap();
    assert_eq!(ids(&p), [1, 2, 3, 4]);
    assert_eq!(p.items[1].media.is_adult, None);

    let ep_ids = |p: &crate::ResultPage<crate::AiringEpisode>| -> Vec<u64> {
        p.items.iter().map(|e| e.media_id.0).collect()
    };
    let p = c
        .airing(None, &airing(AiringScope::All, AdultContent::Exclude))
        .unwrap();
    assert_eq!(ep_ids(&p), [1]);
    let p = c
        .airing(None, &airing(AiringScope::All, AdultContent::Include))
        .unwrap();
    assert_eq!(ep_ids(&p), [1, 2, 4, 9]);
}

#[test]
fn a_hidden_adult_work_page_is_refused() {
    let page = |m: Value| Canned::json(200, &json!({ "data": { "Media": m } }).to_string());
    let mut unknown = card_json(2, false, None);
    unknown["isAdult"] = Value::Null;
    let (c, _s) = client(vec![
        page(card_json(1, true, None)),
        page(unknown),
        page(card_json(1, true, None)),
    ]);
    let get = |adult| c.media_details(None, MediaKind::Anime, RemoteId(1), adult);
    assert_eq!(get(AdultContent::Exclude), Err(Error::AdultHidden));
    assert_eq!(get(AdultContent::Exclude), Err(Error::AdultHidden));
    let d = get(AdultContent::Include).unwrap();
    assert_eq!(d.card.media.is_adult, Some(true));
}

#[test]
fn more_works_than_one_request_takes_are_chunked_and_merged_by_time() {
    let ids: Vec<RemoteId> = (1..=MAX_AIRING_MEDIA as u64 + 1).map(RemoteId).collect();
    let first = [
        airing_json(1, 1_900_000_300, 1, Some(&card_json(1, false, None))),
        airing_json(2, 1_900_000_100, 1, Some(&card_json(2, false, None))),
    ];
    // One malformed item in the second chunk: counted in the merged page.
    let second = [
        airing_json(
            10_001,
            1_900_000_200,
            1,
            Some(&card_json(10_001, false, None)),
        ),
        airing_json(10_001, -1, 2, Some(&card_json(10_001, false, None))),
    ];
    let (c, server) = client(vec![
        Canned::json(200, &page_json("airingSchedules", &first, false)),
        Canned::json(200, &page_json("airingSchedules", &second, true)),
    ]);
    let p = c
        .airing(
            None,
            &airing(AiringScope::Media(ids), AdultContent::Exclude),
        )
        .unwrap();
    let got: Vec<u64> = p.items.iter().map(|e| e.media_id.0).collect();
    assert_eq!(got, [2, 10_001, 1]);
    assert!(p.has_next);
    assert_eq!(p.skipped, 1);
    let sizes: Vec<usize> = (0..2)
        .map(|i| {
            sent(&server, i)["variables"]["mediaIds"]
                .as_array()
                .unwrap()
                .len()
        })
        .collect();
    assert_eq!(sizes, [MAX_AIRING_MEDIA, 1]);
    assert_eq!(sent(&server, 1)["variables"]["mediaIds"], json!([10_001]));
    assert_eq!(sent(&server, 1)["variables"]["page"], 1);
}

#[test]
fn titles_and_genres_lose_invisible_characters() {
    let mut m = card_json(1, false, None);
    m["title"]["english"] = json!("\u{202e}Fic\u{200b}tion\n One ");
    m["title"]["native"] = json!("\u{feff}");
    m["genres"] = json!(["Dra\u{2066}ma", "\u{200f}", " Mys\ttery "]);
    m["synonyms"] = json!(["Other\u{202a} Name", "\u{2060}"]);
    let (c, _s) = client(vec![
        Canned::json(200, &page_json("media", &[m], false)),
        Canned::json(
            200,
            r#"{"data":{"GenreCollection":["Ro\u202Emance","\u200B"]}}"#,
        ),
    ]);
    let p = c
        .search_page(
            None,
            &search("a", AdultContent::Exclude, PageRequest::first(5)),
        )
        .unwrap();
    let card = &p.items[0];
    assert_eq!(card.media.title.english.as_deref(), Some("Fiction One"));
    assert_eq!(card.media.title.native, None);
    assert_eq!(card.genres, ["Drama", "Mys tery"]);
    assert_eq!(card.media.synonyms, ["Other Name"]);
    // A genre is sent back as it came and shown by its cleaned label;
    // one with nothing to show is left out.
    let genres = c.genres().unwrap();
    assert_eq!(names(&genres), ["Ro\u{202e}mance"]);
    assert_eq!(genres[0].label, "Romance");
}

#[test]
fn the_enum_tables_have_no_duplicates() {
    fn unique<T: PartialEq>(t: &[(&str, T)]) -> bool {
        t.iter()
            .enumerate()
            .all(|(i, (n, v))| t.iter().skip(i + 1).all(|(n2, v2)| n != n2 && v != v2))
    }
    assert!(unique(&FORMATS));
    assert!(unique(&RELEASE_STATUSES));
    assert!(unique(&SEASONS));
}

// --- Discover's advanced filters ---------------------------------------------

fn range(min: Option<u32>, max: Option<u32>) -> crate::CountRange {
    crate::CountRange { min, max }
}

#[test]
fn several_formats_and_statuses_are_sent_as_lists() {
    let f = DiscoverFilters {
        formats: vec![MediaFormat::Tv, MediaFormat::Movie],
        statuses: vec![ReleaseStatus::Releasing, ReleaseStatus::Finished],
        ..DiscoverFilters::default()
    };
    assert_eq!(
        browse_vars(&browse(MediaKind::Anime, DiscoverList::Browse, f)),
        json!({ "sort": ["TRENDING_DESC", "POPULARITY_DESC", "ID"],
                "formats": ["TV", "MOVIE"], "statuses": ["RELEASING", "FINISHED"] })
    );
    // A status list keeps the announced works the newest order leaves
    // out by default: it says which it wants.
    let f = DiscoverFilters {
        sort: Some(DiscoverSort::Newest),
        statuses: vec![ReleaseStatus::NotYetReleased],
        ..DiscoverFilters::default()
    };
    assert_eq!(
        browse_vars(&browse(MediaKind::Anime, DiscoverList::Browse, f)),
        json!({ "sort": ["START_DATE_DESC", "ID"], "statuses": ["NOT_YET_RELEASED"] })
    );
}

#[test]
fn every_advanced_filter_sends_its_exact_variables() {
    let f = DiscoverFilters {
        genres: vec!["Drama".into()],
        genres_excluded: vec!["Comedy".into()],
        tags: vec!["Time Skip".into()],
        tags_excluded: vec!["Found Family".into()],
        min_tag_rank: Some(60),
        country: Some(crate::Country::SouthKorea),
        sources: vec![
            crate::SourceMaterial::Manga,
            crate::SourceMaterial::WebNovel,
        ],
        years: range(Some(2010), Some(2026)),
        episodes: range(Some(12), Some(26)),
        duration: range(None, Some(30)),
        ..DiscoverFilters::default()
    };
    assert_eq!(
        browse_vars(&browse(MediaKind::Anime, DiscoverList::Browse, f)),
        json!({ "sort": ["TRENDING_DESC", "POPULARITY_DESC", "ID"],
                "genres": ["Drama"], "genresNot": ["Comedy"],
                "tags": ["Time Skip"], "tagsNot": ["Found Family"], "minTagRank": 60,
                "country": "KR", "sources": ["MANGA", "WEB_NOVEL"],
                "startAfter": 20_099_999, "startBefore": 20_269_999,
                "episodesAbove": 11, "episodesBelow": 27, "durationBelow": 31 })
    );
    let f = DiscoverFilters {
        chapters: range(Some(50), None),
        volumes: range(Some(1), Some(10)),
        country: Some(crate::Country::Japan),
        ..DiscoverFilters::default()
    };
    assert_eq!(
        browse_vars(&browse(MediaKind::Manga, DiscoverList::Browse, f)),
        json!({ "sort": ["TRENDING_DESC", "POPULARITY_DESC", "ID"], "country": "JP",
                "chaptersAbove": 49, "volumesAbove": 0, "volumesBelow": 11 })
    );
    // A lower bound of 0 is no bound.
    let f = DiscoverFilters {
        episodes: range(Some(0), None),
        country: Some(crate::Country::China),
        ..DiscoverFilters::default()
    };
    assert_eq!(
        browse_vars(&browse(MediaKind::Anime, DiscoverList::Browse, f)),
        json!({ "sort": ["TRENDING_DESC", "POPULARITY_DESC", "ID"], "country": "CN" })
    );
}

#[test]
fn a_year_and_a_range_of_years_both_hold() {
    let f = DiscoverFilters {
        year: Some(2031),
        years: range(Some(2020), Some(2040)),
        country: Some(crate::Country::Taiwan),
        ..DiscoverFilters::default()
    };
    assert_eq!(
        browse_vars(&browse(MediaKind::Anime, DiscoverList::Browse, f)),
        json!({ "sort": ["TRENDING_DESC", "POPULARITY_DESC", "ID"], "country": "TW",
                "startAfter": 20_309_999, "startBefore": 20_319_999 })
    );
    // With a season, the season's year goes as its own, and the range as
    // start dates.
    let f = DiscoverFilters {
        year: Some(2031),
        season: Some(Season::Fall),
        years: range(None, Some(2035)),
        ..DiscoverFilters::default()
    };
    assert_eq!(
        browse_vars(&browse(MediaKind::Anime, DiscoverList::Browse, f)),
        json!({ "sort": ["TRENDING_DESC", "POPULARITY_DESC", "ID"],
                "season": "FALL", "seasonYear": 2031, "startBefore": 20_359_999 })
    );
}

#[test]
fn the_list_filter_goes_only_with_a_token() {
    for on in [true, false] {
        let (c, server) = client(vec![Canned::json(200, &page_json("media", &[], false))]);
        let q = browse(
            MediaKind::Anime,
            DiscoverList::Browse,
            DiscoverFilters {
                on_list: Some(on),
                ..DiscoverFilters::default()
            },
        );
        c.browse(Some(&token()), &q).unwrap();
        assert_eq!(sent(&server, 0)["variables"]["onList"], json!(on));
        assert_eq!(
            c.browse(None, &q),
            Err(Error::Invalid("the list filter needs a login"))
        );
        assert_eq!(server.requests().len(), 1);
    }
}

#[test]
fn a_list_narrowed_to_works_sends_their_ids() {
    let ids = |n: u64| Some((1..=n).map(RemoteId).collect::<Vec<_>>());
    let f = DiscoverFilters {
        ids: ids(3),
        genres: vec!["Drama".into()],
        ..DiscoverFilters::default()
    };
    assert_eq!(
        browse_vars(&browse(MediaKind::Anime, DiscoverList::Browse, f)),
        json!({ "sort": ["TRENDING_DESC", "POPULARITY_DESC", "ID"], "ids": [1, 2, 3],
                "genres": ["Drama"] })
    );
    // None to narrow to: nothing, without a request; too many: refused.
    let (c, server) = client(vec![]);
    let mut q = browse(
        MediaKind::Anime,
        DiscoverList::Browse,
        DiscoverFilters {
            ids: Some(Vec::new()),
            ..DiscoverFilters::default()
        },
    );
    let page = c.browse(None, &q).unwrap();
    assert!(page.items.is_empty() && !page.has_next);
    q.filters.ids = ids(MAX_IDS as u64 + 1);
    assert_eq!(
        c.browse(None, &q),
        Err(Error::Invalid("too many works to narrow by"))
    );
    assert!(server.requests().is_empty());
}

#[test]
fn bad_advanced_filters_are_refused_before_sending() {
    let (c, server) = client(vec![]);
    let cases = [
        (
            DiscoverFilters {
                episodes: range(Some(30), Some(10)),
                ..DiscoverFilters::default()
            },
            "an empty range of counts",
        ),
        (
            DiscoverFilters {
                years: range(Some(2030), Some(2010)),
                ..DiscoverFilters::default()
            },
            "an empty range of years",
        ),
        (
            DiscoverFilters {
                years: range(Some(0), None),
                ..DiscoverFilters::default()
            },
            "year out of range",
        ),
        (
            DiscoverFilters {
                min_tag_rank: Some(101),
                ..DiscoverFilters::default()
            },
            "a tag rank is a percentage",
        ),
        (
            DiscoverFilters {
                formats: vec![MediaFormat::Tv, MediaFormat::Manga],
                ..DiscoverFilters::default()
            },
            "the format belongs to the other kind",
        ),
        (
            DiscoverFilters {
                genres_excluded: vec!["bad\nname".into()],
                ..DiscoverFilters::default()
            },
            "bad genre name",
        ),
    ];
    for (f, why) in cases {
        let q = browse(MediaKind::Anime, DiscoverList::Browse, f);
        assert_eq!(c.browse(None, &q), Err(Error::Invalid(why)));
    }
    let upcoming = browse(
        MediaKind::Anime,
        DiscoverList::Upcoming,
        DiscoverFilters {
            statuses: vec![ReleaseStatus::Finished],
            ..DiscoverFilters::default()
        },
    );
    assert_eq!(
        c.browse(None, &upcoming),
        Err(Error::Invalid("the upcoming list sets its own status"))
    );
    assert!(server.requests().is_empty());
}

fn studio_json(ids: &[Value], has_next: bool) -> String {
    json!({ "data": { "Studio": { "media": {
        "pageInfo": { "hasNextPage": has_next }, "nodes": ids } } } })
    .to_string()
}

#[test]
fn a_studios_works_are_read_by_page_as_ids() {
    let body = studio_json(
        &[
            json!({ "id": 5 }),
            json!(null),
            json!({ "id": "x" }),
            json!({ "id": 9 }),
        ],
        true,
    );
    let (c, server) = client(vec![Canned::json(200, &body)]);
    let page = c
        .studio_media(
            None,
            crate::StudioId(4),
            PageRequest {
                page: 2,
                per_page: 25,
            },
        )
        .unwrap();
    assert_eq!(page.items, vec![RemoteId(5), RemoteId(9)]);
    assert!(page.has_next);
    assert_eq!((page.page, page.skipped), (2, 1));
    let body = sent(&server, 0);
    assert_eq!(body["query"], queries::STUDIO_MEDIA);
    assert_eq!(
        body["variables"],
        json!({ "id": 4, "page": 2, "perPage": 25, "sort": ["POPULARITY_DESC", "ID"] })
    );
}

#[test]
fn a_missing_studio_is_not_found_and_big_pages_are_refused() {
    let none = json!({ "data": { "Studio": null } }).to_string();
    let (c, server) = client(vec![Canned::json(200, &none)]);
    assert_eq!(
        c.studio_media(None, crate::StudioId(4), PageRequest::first(25)),
        Err(Error::NotFound)
    );
    assert_eq!(
        c.studio_media(None, crate::StudioId(4), PageRequest::first(26)),
        Err(Error::Invalid("page size out of range"))
    );
    assert_eq!(
        c.studio_media(None, crate::StudioId(u64::MAX), PageRequest::first(25)),
        Err(Error::Invalid("studio id out of range"))
    );
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn the_country_table_has_no_duplicates() {
    let names: std::collections::HashSet<_> = COUNTRIES.iter().map(|(n, _)| *n).collect();
    let values: std::collections::HashSet<_> = COUNTRIES.iter().map(|(_, v)| *v).collect();
    assert_eq!(
        (names.len(), values.len()),
        (COUNTRIES.len(), COUNTRIES.len())
    );
}
