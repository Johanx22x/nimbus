// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use parser::languages::Variant;
use proptest::prelude::*;
use sources::fake::release;
use tracker::{MediaFormat, RemoteId};

use super::*;
use crate::{
    feeds::{
        FeedId,
        find::anime::{AnimeWork, score},
        find::tests::titles,
    },
    services::anime::tests::fake_chain,
};

const SEASON_1: RemoteId = RemoteId(1);
const SEASON_2: RemoteId = RemoteId(2);
const EN: Lang = Lang::plain(Language::English);
const ES: Lang = Lang::plain(Language::Spanish);
const LATINO: Lang = Lang::with(Language::Spanish, Variant::Latino);
const CASTELLANO: Lang = Lang::with(Language::Spanish, Variant::Castellano);

fn on(target: RemoteId) -> Episodes {
    let chain = fake_chain(&[(1, Some(12), true), (2, Some(12), true)]);
    Episodes::new(target, Some(MediaFormat::Tv), None, Some(&chain))
}

fn ep(n: u32) -> EpisodeNumber {
    EpisodeNumber::whole(n).unwrap()
}

/// The releases `(title, seeders)` as a search on `target`'s page finds
/// them.
fn results(target: RemoteId, items: &[(&str, u32)]) -> AnimeResults {
    let work = AnimeWork::new(&titles("Example Anime"), on(target));
    let feed = FeedId::parse("feed").unwrap();
    let mut r = AnimeResults::default();
    for (title, seeders) in items {
        let mut item = release("x", title, 1);
        item.item.seeders = Some(*seeders);
        r.found.push(score(&feed, item, &work));
        r.chosen.push(0);
    }
    r
}

fn prefs(subtitles: &[Lang]) -> PlayPrefs {
    PlayPrefs {
        subtitles: subtitles.to_vec(),
        ..PlayPrefs::default()
    }
}

/// The title of what is picked for episode 3 of season 1, or why not.
fn pick(
    items: &[(&str, u32)],
    prefs: &PlayPrefs,
    last: Option<&str>,
) -> Result<String, NeedsChoice> {
    let r = results(SEASON_1, items);
    match pick_for_play(&r, &on(SEASON_1), ep(3), prefs, last) {
        PlayChoice::Pick(p) => Ok(r.found[p.index].release.item.title.clone()),
        PlayChoice::NeedsChoice(why) => Err(why),
    }
}

#[test]
fn the_defaults_are_the_owners() {
    let d = PlayPrefs::default();
    assert_eq!(d.subtitles, [EN]);
    assert_eq!(d.quality, Resolution::P1080);
    assert_eq!(d.min_seeders, 5);
    assert!(!d.always_choose);
}

#[test]
fn the_subtitles_follow_the_ui_language() {
    let es = PlayPrefs::for_ui_language("es");
    assert_eq!(es.subtitles, [LATINO, ES, EN]);
    assert_eq!(
        PlayPrefs::for_ui_language("es-MX").subtitles,
        [LATINO, ES, EN]
    );
    assert_eq!(PlayPrefs::for_ui_language("ES").subtitles, [LATINO, ES, EN]);
    for other in ["en", "en-GB", "", "esperanto", "fr"] {
        assert_eq!(
            PlayPrefs::for_ui_language(other),
            PlayPrefs::default(),
            "{other}"
        );
    }
    // Only the subtitles change.
    let d = PlayPrefs::default();
    assert_eq!(
        (es.quality, es.min_seeders, es.always_choose),
        (d.quality, d.min_seeders, d.always_choose)
    );
}

#[test]
fn subtitle_languages_go_in_the_users_order() {
    let items = [
        ("[A] Example Anime - 03 [1080p][Sub EN]", 50),
        ("[B] Example Anime - 03 [1080p][Sub ES]", 20),
        ("[C] Example Anime - 03 [1080p][Sub ES Latino]", 10),
    ];
    let wish = prefs(&[LATINO, ES, EN]);
    assert_eq!(pick(&items, &wish, None).unwrap(), items[2].0);
    assert_eq!(pick(&items[..2], &wish, None).unwrap(), items[1].0);
    assert_eq!(pick(&items[..1], &wish, None).unwrap(), items[0].0);
    // Plain ES takes any Spanish; Latino is not Castellano.
    let castellano = [("[D] Example Anime - 03 [1080p][Sub ES Castellano]", 9)];
    assert_eq!(
        pick(&castellano, &prefs(&[ES]), None).unwrap(),
        castellano[0].0
    );
    assert_eq!(
        pick(&castellano, &prefs(&[LATINO]), None),
        Err(NeedsChoice::NoLanguage)
    );
    assert_eq!(
        pick(&castellano, &prefs(&[CASTELLANO]), None).unwrap(),
        castellano[0].0
    );
    // A language with no role counts; an audio language does not.
    let unsaid = [("[E] Example Anime - 03 [1080p][ENG]", 9)];
    assert!(pick(&unsaid, &prefs(&[EN]), None).is_ok());
    let dub = [("[F] Example Anime - 03 [1080p][Dub EN]", 9)];
    assert_eq!(
        pick(&dub, &prefs(&[EN]), None),
        Err(NeedsChoice::NoLanguage)
    );
    // No languages listed: no language filter.
    assert_eq!(pick(&dub, &prefs(&[]), None).unwrap(), dub[0].0);
}

#[test]
fn the_nearest_quality_wins_the_higher_on_a_tie() {
    let items = [
        ("[A] Example Anime - 03 [720p][Sub EN]", 9),
        ("[B] Example Anime - 03 [2160p][Sub EN]", 9),
        ("[C] Example Anime - 03 [Sub EN]", 99),
    ];
    let mut wish = prefs(&[EN]);
    assert_eq!(pick(&items, &wish, None).unwrap(), items[0].0);
    wish.quality = Resolution::P1440;
    let tie = [
        ("[A] Example Anime - 03 [1080p][Sub EN]", 9),
        ("[B] Example Anime - 03 [1800p][Sub EN]", 9),
    ];
    assert_eq!(pick(&tie, &wish, None).unwrap(), tie[1].0);
    // Unknown resolution comes last, whatever its seeders.
    wish.quality = Resolution::P2160;
    assert_eq!(pick(&items, &wish, None).unwrap(), items[1].0);
}

#[test]
fn then_the_last_group_then_seeders_then_a_single_episode() {
    let items = [
        ("[Example Subs] Example Anime - 03 [1080p][Sub EN]", 10),
        ("[Other Subs] Example Anime - 03 [1080p][Sub EN]", 200),
    ];
    let wish = prefs(&[EN]);
    assert_eq!(
        pick(&items, &wish, Some("Example Subs")).unwrap(),
        items[0].0
    );
    assert_eq!(pick(&items, &wish, None).unwrap(), items[1].0);
    assert_eq!(pick(&items, &wish, Some("Nobody")).unwrap(), items[1].0);
    let batch = [
        ("[A] Example Anime (01-12) [1080p][Sub EN]", 30),
        ("[B] Example Anime - 03 [1080p][Sub EN]", 30),
    ];
    assert_eq!(pick(&batch, &wish, None).unwrap(), batch[1].0);
    // A batch alone is picked, for its one file.
    let r = results(SEASON_1, &batch[..1]);
    let PlayChoice::Pick(p) = pick_for_play(&r, &on(SEASON_1), ep(3), &wish, None) else {
        panic!("a pick");
    };
    assert!(p.batch);
    assert_eq!(p.subtitles, Some(EN));
}

#[test]
fn anything_in_doubt_opens_the_list() {
    let wish = prefs(&[EN]);
    let good = ("[A] Example Anime - 03 [1080p][Sub EN]", 50);
    let mut always = wish.clone();
    always.always_choose = true;
    assert_eq!(pick(&[good], &always, None), Err(NeedsChoice::AlwaysChoose));
    assert_eq!(pick(&[], &wish, None), Err(NeedsChoice::NoRelease));
    let other_episode = [("[A] Example Anime - 04 [1080p][Sub EN]", 50)];
    assert_eq!(
        pick(&other_episode, &wish, None),
        Err(NeedsChoice::NoRelease)
    );
    let enough = [("[A] Example Anime - 03 [1080p][Sub EN]", 5)];
    assert!(
        pick(&enough, &wish, None).is_ok(),
        "the minimum itself passes"
    );
    let few = [("[A] Example Anime - 03 [1080p][Sub EN]", 4)];
    assert_eq!(pick(&few, &wish, None), Err(NeedsChoice::FewSeeders));
    let avi = [("[A] Example Anime - 03 [1080p][Sub EN].avi", 50)];
    assert_eq!(pick(&avi, &wish, None), Err(NeedsChoice::NotPlayable));
    // Every container the file selection refuses is refused here too.
    for ext in ["mpeg", "divx", "ogv", "3gp", "mts", "m2ts"] {
        let title = format!("[A] Example Anime - 03 [1080p][Sub EN].{ext}");
        assert_eq!(
            pick(&[(&title, 50)], &wish, None),
            Err(NeedsChoice::NotPlayable),
            "{ext}"
        );
    }
    let french = [("[A] Example Anime - 03 [1080p][Sub FR]", 50)];
    assert_eq!(pick(&french, &wish, None), Err(NeedsChoice::NoLanguage));
    // The reason is the furthest any release got.
    assert_eq!(
        pick(&[few[0], french[0]], &wish, None),
        Err(NeedsChoice::NoLanguage)
    );
    assert_eq!(
        pick(&[few[0], avi[0]], &wish, None),
        Err(NeedsChoice::FewSeeders)
    );
    // A season-less `- 03` on the second season's page is ambiguous.
    let r = results(SEASON_2, &[good]);
    assert_eq!(
        pick_for_play(&r, &on(SEASON_2), ep(3), &wish, None),
        PlayChoice::NeedsChoice(NeedsChoice::NotExact)
    );
    // A film on its own page is matched as likely only; elsewhere it
    // covers nothing.
    let film = Episodes::new(
        RemoteId(900),
        None,
        None,
        Some(&fake_chain(&[(1, Some(12), true), (2, Some(12), true)])),
    );
    let r = results(SEASON_1, &[("[A] Example Anime Movie [1080p][Sub EN]", 50)]);
    assert_eq!(
        pick_for_play(&r, &film, ep(1), &wish, None),
        PlayChoice::NeedsChoice(NeedsChoice::NoRelease),
        "scored for the series page, it has no reading"
    );
    let work = AnimeWork::new(&titles("Example Anime Movie"), film.clone());
    let mut r = AnimeResults::default();
    let mut item = release("x", "[A] Example Anime Movie [1080p][Sub EN]", 1);
    item.item.seeders = Some(50);
    r.found
        .push(score(&FeedId::parse("feed").unwrap(), item, &work));
    r.chosen.push(0);
    assert_eq!(
        pick_for_play(&r, &film, ep(1), &wish, None),
        PlayChoice::NeedsChoice(NeedsChoice::NotExact)
    );
    // A weak title never plays on its own.
    let mut r = results(SEASON_1, &[good]);
    r.found[0].strength = Strength::Weak;
    assert_eq!(
        pick_for_play(&r, &on(SEASON_1), ep(3), &wish, None),
        PlayChoice::NeedsChoice(NeedsChoice::WeakTitle)
    );
}

#[test]
fn the_same_results_in_any_order_give_the_same_pick() {
    let items = [
        ("[A] Example Anime - 03 [1080p][Sub EN]", 30),
        ("[B] Example Anime - 03 [1080p][Sub EN]", 30),
        ("[C] Example Anime - 03 [1080p][Sub EN]", 30),
    ];
    let wish = prefs(&[EN]);
    let first = pick(&items, &wish, None).unwrap();
    let mut reversed = items;
    reversed.reverse();
    assert_eq!(pick(&reversed, &wish, None).unwrap(), first);
    assert_eq!(first, items[0].0);
}

fn lang() -> impl Strategy<Value = Lang> {
    prop_oneof![Just(EN), Just(ES), Just(LATINO), Just(CASTELLANO)]
}

fn sub_tag(l: Lang) -> &'static str {
    match (l.language, l.variant) {
        (Language::English, _) => "Sub EN",
        (_, Some(Variant::Latino)) => "Sub ES Latino",
        (_, Some(Variant::Castellano)) => "Sub ES Castellano",
        _ => "Sub ES",
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// A pick is always an exact, strong match of the wanted episode with
    /// enough seeders, and no other release that passes has an earlier
    /// language of the user's list.
    #[test]
    fn picks_are_never_in_doubt_and_respect_the_language_order(
        items in proptest::collection::vec(
            (1u32..5, proptest::option::of(1u32..3), lang(), 0u32..12, 0usize..3),
            0..12,
        ),
        wish in proptest::collection::vec(lang(), 0..3),
        page in prop_oneof![Just(SEASON_1), Just(SEASON_2)],
        wanted in 1u32..5,
    ) {
        let titles: Vec<(String, u32)> = items
            .iter()
            .map(|(n, season, l, seeders, res)| {
                let s = season.map_or_default(|s| format!("S{s} "));
                let res = ["720p", "1080p", "2160p"][*res];
                (format!("[G{n}] Example Anime {s}- {n:02} [{res}][{}]", sub_tag(*l)), *seeders)
            })
            .collect();
        let refs: Vec<(&str, u32)> = titles.iter().map(|(t, s)| (t.as_str(), *s)).collect();
        let r = results(page, &refs);
        let prefs = prefs(&wish);
        let on = on(page);
        if let PlayChoice::Pick(p) = pick_for_play(&r, &on, ep(wanted), &prefs, None) {
            let f = &r.found[p.index];
            prop_assert_eq!(f.episodes.confidence(), Confidence::Exact);
            prop_assert_eq!(f.strength, Strength::Strong);
            prop_assert!(f.release.item.seeders.unwrap_or(0) >= prefs.min_seeders);
            prop_assert!(covers(f, &on, ep(wanted)).is_some());
            let mine = language(f, &prefs.subtitles);
            for (i, other) in r.found.iter().enumerate() {
                if i != p.index
                    && covers(other, &on, ep(wanted)).is_some()
                    && let Ok(theirs) = check(other, &on, &prefs)
                {
                    prop_assert!(mine <= theirs, "{:?} before {:?}", mine, theirs);
                }
            }
        }
    }
}

/// A title for the hostile property below: another show, a near title,
/// or the work's own.
fn show() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        Just("Example Anime"),
        Just("Example Anime"),
        Just("Example Animal"),
        Just("Other Story"),
    ]
}

/// What the name says it holds, as a marker after the number.
fn marker() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        Just(""),
        Just(""),
        Just(" OVA"),
        Just(" Special"),
        Just(" SP"),
        Just(" Movie"),
        Just(" NCOP"),
        Just(" Preview"),
        Just(" Recap"),
    ]
}

/// How the name ends.
fn ending() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        Just(""),
        Just(""),
        Just(".mkv"),
        Just(".avi"),
        Just(".AVI "),
        Just(".ts"),
        Just(".wmv"),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Whatever the feeds return, a pick for a series page is never a
    /// weak title, a match that is not exact, too few seeders, a
    /// container M3 does not play, or anything but a regular episode
    /// holding the wanted one on the page's entry. Checked against the
    /// release itself, not the filters' own code.
    #[test]
    fn nothing_in_doubt_is_ever_picked(
        items in proptest::collection::vec(
            (
                show(),
                proptest::option::of(1u32..4),
                prop_oneof![1u32..4, 1u32..30],
                marker(),
                ending(),
                proptest::option::of(0u32..12),
                lang(),
            ),
            0..10,
        ),
        min_seeders in 0u32..8,
        page in prop_oneof![Just(SEASON_1), Just(SEASON_2)],
        wanted in 1u32..4,
    ) {
        let work = AnimeWork::new(&titles("Example Anime"), on(page));
        let feed = FeedId::parse("feed").unwrap();
        let mut r = AnimeResults::default();
        for (show, season, n, marker, ending, seeders, l) in &items {
            let s = season.map_or_default(|s| format!("S{s} "));
            let title = format!("[G] {show} {s}- {n:02}{marker} [1080p][{}]{ending}", sub_tag(*l));
            let mut item = release("x", &title, 1);
            item.item.seeders = *seeders;
            r.found.push(score(&feed, item, &work));
            r.chosen.push(0);
        }
        let prefs = PlayPrefs { min_seeders, ..prefs(&[]) };
        let on = on(page);
        if let PlayChoice::Pick(p) = pick_for_play(&r, &on, ep(wanted), &prefs, None) {
            let f = &r.found[p.index];
            let title = &f.release.item.title;
            prop_assert_eq!(f.strength, Strength::Strong, "{}", title);
            prop_assert!(f.title.strength == Strength::Strong, "{}", title);
            prop_assert_eq!(f.episodes.confidence(), Confidence::Exact, "{}", title);
            prop_assert_eq!(f.episodes.readings().len(), 1, "{}", title);
            prop_assert!(f.release.item.seeders.unwrap_or(0) >= min_seeders, "{}", title);
            let end = title.trim_end();
            prop_assert!(
                ["avi", "ts", "wmv"].iter().all(|ext| !end.rsplit_once('.')
                    .is_some_and(|(_, e)| e.eq_ignore_ascii_case(ext))),
                "{}", title
            );
            prop_assert!(matches!(f.name.kind, parser::anime::Kind::Regular), "{}", title);
            for extra in [" OVA", " Special", " SP ", " Movie", " NCOP", " Preview", " Recap"] {
                prop_assert!(!title.contains(extra), "{}", title);
            }
            prop_assert!(title.starts_with("[G] Example Anime "), "{}", title);
            let Some(Coverage::Episodes(spans)) = f.episodes.best() else {
                prop_assert!(false, "an extra picked: {}", title);
                unreachable!();
            };
            prop_assert!(
                spans.iter().any(|s| s.entry == on.target.id && s.episodes.contains(ep(wanted))),
                "{}", title
            );
        }
    }
}

#[test]
fn a_release_naming_no_language_counts_as_english_subtitles() {
    // English subtitles are rarely tagged: a name that says no language
    // at all plays for a user who lists English, at English's place.
    let untagged = [("[Example Subs] Example Anime - 01-12 [HEVC][DVD]", 25)];
    assert_eq!(
        pick(&untagged, &prefs(&[LATINO, ES, EN]), None).unwrap(),
        untagged[0].0
    );
    let r = results(SEASON_1, &untagged);
    let PlayChoice::Pick(p) =
        pick_for_play(&r, &on(SEASON_1), ep(3), &prefs(&[LATINO, ES, EN]), None)
    else {
        panic!("a pick");
    };
    assert_eq!(p.subtitles, Some(EN));
    assert!(p.batch);
    // Not for a user who lists no English.
    assert_eq!(
        pick(&untagged, &prefs(&[LATINO, ES]), None),
        Err(NeedsChoice::NoLanguage)
    );
    assert_eq!(
        pick(&untagged, &prefs(&[ES]), None),
        Err(NeedsChoice::NoLanguage)
    );
    // An explicit Spanish match listed first still wins, whatever the
    // seeders; listed after English, English wins.
    let both = [
        untagged[0],
        ("[Other Subs] Example Anime - 03 [1080p][Sub ES]", 6),
    ];
    assert_eq!(
        pick(&both, &prefs(&[LATINO, ES, EN]), None).unwrap(),
        both[1].0
    );
    assert_eq!(pick(&both, &prefs(&[EN, ES]), None).unwrap(), both[0].0);
    // A name tagging another language and not English stays out.
    for other in [
        "[Example Subs] Example Anime - 03 [1080p][Sub FR]",
        "[Example Subs] Example Anime - 03 [1080p][FR]",
        "[Example Subs] Example Anime - 03 [1080p][Dub FR]",
        "[Example Subs] Example Anime - 03 [1080p][Audio JP]",
        "[Example Subs] Example Anime - 03 [1080p][MultiSubs]",
        "[Example Subs] Example Anime - 03 [1080p][RAW]",
        "[Example Subs] Example Anime - 03 [1080p][Dual Audio]",
    ] {
        assert_eq!(
            pick(&[(other, 50)], &prefs(&[EN]), None),
            Err(NeedsChoice::NoLanguage),
            "{other}"
        );
    }
}

#[test]
fn an_extra_read_as_episodes_is_not_regular() {
    // Whatever the reading, a name that says it is an extra never plays
    // on its own on a series page.
    let wish = prefs(&[EN]);
    let mut r = results(SEASON_1, &[("[A] Example Anime - 03 [1080p][Sub EN]", 50)]);
    r.found[0].name.kind = Kind::Special;
    assert_eq!(
        pick_for_play(&r, &on(SEASON_1), ep(3), &wish, None),
        PlayChoice::NeedsChoice(NeedsChoice::NotRegular)
    );
}

/// Play on episode 3 of a single-season show of 26 ("Example Show"),
/// with the releases `(title, seeders)`.
fn pick_single_season(items: &[(&str, u32)]) -> Result<String, NeedsChoice> {
    let chain = fake_chain(&[(1, Some(26), true)]);
    let on = Episodes::new(SEASON_1, Some(MediaFormat::Tv), Some(26), Some(&chain));
    let work = AnimeWork::new(&titles("Example Show"), on.clone());
    let feed = FeedId::parse("feed").unwrap();
    let mut r = AnimeResults::default();
    for (title, seeders) in items {
        let mut item = release("x", title, 1);
        item.item.seeders = Some(*seeders);
        r.found.push(score(&feed, item, &work));
        r.chosen.push(0);
    }
    match pick_for_play(&r, &on, ep(3), &PlayPrefs::default(), None) {
        PlayChoice::Pick(p) => Ok(r.found[p.index].release.item.title.clone()),
        PlayChoice::NeedsChoice(why) => Err(why),
    }
}

#[test]
fn an_unnumbered_season_pack_is_never_played_on_its_own() {
    // The pack is a strong match, but only a likely one: Play opens the
    // list rather than guess.
    let pack = "[Example Subs] Example Show (BD 1080p)";
    assert_eq!(
        pick_single_season(&[(pack, 41)]),
        Err(NeedsChoice::NotExact)
    );
    // An exact episode beside it is played, though it has fewer seeders.
    let single = "[Example Subs] Example Show - 03 [1080p]";
    assert_eq!(
        pick_single_season(&[(pack, 41), (single, 6)]),
        Ok(single.to_owned())
    );
}
