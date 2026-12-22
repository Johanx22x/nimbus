// SPDX-FileCopyrightText: 2026 The Teno contributors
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
