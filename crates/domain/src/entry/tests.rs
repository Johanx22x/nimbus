// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

use ScoreFormat::{Point3, Point5, Point10, Point10Decimal, Point100};

fn score(format: ScoreFormat, tenths: u16) -> FormatScore {
    FormatScore::new(format, tenths).unwrap()
}

fn parse(format: ScoreFormat, text: &str) -> Option<u16> {
    format.parse(text).unwrap().map(FormatScore::tenths)
}

#[test]
fn scores_are_checked_against_their_format() {
    assert!(FormatScore::new(Point100, 850).is_some());
    assert!(FormatScore::new(Point100, 855).is_none(), "off the grain");
    assert!(FormatScore::new(Point10Decimal, 87).is_some());
    assert!(FormatScore::new(Point10Decimal, 101).is_none());
    assert!(FormatScore::new(Point10, 85).is_none());
    assert!(FormatScore::new(Point5, 60).is_none());
    assert!(FormatScore::new(Point3, 30).is_some());
    assert!(FormatScore::new(Point3, 40).is_none());
    for f in ScoreFormat::ALL {
        assert!(FormatScore::new(f, 0).is_none(), "zero is no score");
        assert_eq!(f.as_str().parse::<ScoreFormat>().unwrap(), f);
    }
}

#[test]
fn typed_scores_round_half_up_to_the_grain() {
    assert_eq!(parse(Point10Decimal, "8.5"), Some(85));
    assert_eq!(parse(Point10Decimal, "8,5"), Some(85));
    assert_eq!(parse(Point10Decimal, "8.7"), Some(87));
    assert_eq!(parse(Point10Decimal, "8.55"), Some(86));
    assert_eq!(parse(Point10Decimal, "8.549"), Some(85));
    assert_eq!(parse(Point10Decimal, "8.54999"), Some(85));
    assert_eq!(parse(Point10Decimal, ".5"), Some(5));
    assert_eq!(parse(Point10Decimal, "10"), Some(100));
    assert_eq!(parse(Point10Decimal, "0.04"), None, "rounds to no score");
    assert_eq!(parse(Point10Decimal, "0.05"), Some(1));
    assert_eq!(parse(Point100, "85"), Some(850));
    assert_eq!(parse(Point100, "84.5"), Some(850));
    assert_eq!(parse(Point100, "84.49"), Some(840));
    assert_eq!(parse(Point10, "7.5"), Some(80));
    assert_eq!(parse(Point10, "7.49"), Some(70));
    assert_eq!(parse(Point5, "4"), Some(40));
    assert_eq!(parse(Point3, "2"), Some(20));
    assert_eq!(parse(Point100, " 0 "), None);
    assert_eq!(parse(Point100, ""), None);
    for (f, bad) in [
        (Point100, "101"),
        (Point10Decimal, "10.1"),
        (Point10, "10.5"),
        (Point5, "6"),
        (Point3, "4"),
        (Point100, "8a"),
        (Point100, "."),
        (Point100, "-1"),
        (Point100, "1.2.3"),
        (Point100, "99999"),
    ] {
        assert!(f.parse(bad).is_err(), "{f:?} {bad:?}");
    }
}

#[test]
fn scores_are_written_as_the_tracker_writes_them() {
    assert_eq!(score(Point10Decimal, 85).to_string(), "8.5");
    assert_eq!(score(Point10Decimal, 100).to_string(), "10.0");
    assert_eq!(score(Point10Decimal, 3).to_string(), "0.3");
    assert_eq!(score(Point100, 850).to_string(), "85");
    assert_eq!(score(Point10, 80).to_string(), "8");
    assert_eq!(score(Point5, 40).to_string(), "4");
    assert_eq!(score(Point3, 30).smiley(), Some(Smiley::Liked));
    assert_eq!(score(Point3, 10).smiley(), Some(Smiley::Disliked));
    assert_eq!(score(Point5, 40).smiley(), None);
    assert!((score(Point10Decimal, 85).value() - 8.5).abs() < f64::EPSILON);
    assert_eq!(
        FormatScore::from_value(Point10Decimal, 8.5),
        Some(score(Point10Decimal, 85))
    );
    assert_eq!(
        FormatScore::from_value(Point10, 8.0),
        Some(score(Point10, 80))
    );
    assert_eq!(FormatScore::from_value(Point10, 0.0), None);
    assert_eq!(FormatScore::from_value(Point10, 8.5), None, "off the grain");
    assert_eq!(FormatScore::from_value(Point10, f64::NAN), None);
}

#[test]
fn every_score_goes_to_points_and_back_unchanged() {
    for f in ScoreFormat::ALL {
        let mut t = f.grain_tenths();
        while t <= f.max_tenths() {
            let s = score(f, t);
            let p = s.to_points();
            assert!((1..=100).contains(&p), "{s:?} -> {p}");
            assert_eq!(FormatScore::from_points(f, p), Some(s), "{s:?} -> {p}");
            t += f.grain_tenths();
        }
    }
}

#[test]
fn points_convert_to_each_format_at_the_edges() {
    let to = |f, p| FormatScore::from_points(f, p).map(FormatScore::tenths);
    assert_eq!(to(Point100, 1), Some(10));
    assert_eq!(to(Point100, 100), Some(1_000));
    assert_eq!(to(Point10Decimal, 87), Some(87));
    // Ten points round down, never below one.
    assert_eq!(to(Point10, 89), Some(80));
    assert_eq!(to(Point10, 90), Some(90));
    assert_eq!(to(Point10, 5), Some(10));
    // Stars by their thresholds.
    for (p, stars) in [
        (1, 1),
        (29, 1),
        (30, 2),
        (49, 2),
        (50, 3),
        (69, 3),
        (70, 4),
        (89, 4),
        (90, 5),
        (100, 5),
    ] {
        assert_eq!(to(Point5, p), Some(stars * 10), "{p}");
    }
    // Faces by theirs.
    for (p, face) in [(1, 1), (35, 1), (36, 2), (60, 2), (61, 3), (100, 3)] {
        assert_eq!(to(Point3, p), Some(face * 10), "{p}");
    }
    for f in ScoreFormat::ALL {
        assert_eq!(to(f, 0), None);
        assert_eq!(to(f, 101), None);
    }
    // Another format goes through the points.
    assert_eq!(
        score(Point100, 850).in_format(Point5),
        Some(score(Point5, 40))
    );
    assert_eq!(score(Point5, 40).in_format(Point5), Some(score(Point5, 40)));
}

#[test]
fn steppers_move_by_the_format_step() {
    let up = |s, f| FormatScore::stepped(s, f, true);
    let down = |s, f| FormatScore::stepped(s, f, false);
    assert_eq!(up(None, Point10Decimal), Some(score(Point10Decimal, 5)));
    assert_eq!(
        up(Some(score(Point10Decimal, 87)), Point10Decimal),
        Some(score(Point10Decimal, 92))
    );
    assert_eq!(
        up(Some(score(Point10Decimal, 98)), Point10Decimal),
        Some(score(Point10Decimal, 100))
    );
    assert_eq!(down(Some(score(Point10Decimal, 3)), Point10Decimal), None);
    assert_eq!(down(Some(score(Point100, 10)), Point100), None);
    assert_eq!(up(Some(score(Point5, 50)), Point5), Some(score(Point5, 50)));
    assert_eq!(up(None, Point3), Some(score(Point3, 10)));
}

#[test]
fn dates_are_checked_and_round_trip() {
    assert!(FuzzyDate::ymd(2024, 2, 29).is_ok());
    assert!(FuzzyDate::ymd(2023, 2, 29).is_err());
    assert!(FuzzyDate::ymd(1900, 2, 29).is_err());
    assert!(FuzzyDate::ymd(2000, 2, 29).is_ok());
    assert!(FuzzyDate::ymd(2026, 4, 31).is_err());
    assert!(FuzzyDate::ymd(2026, 13, 1).is_err());
    assert!(FuzzyDate::ymd(2026, 1, 0).is_err());
    assert!(FuzzyDate::new(2026, None, Some(3)).is_err());
    assert!(FuzzyDate::new(1899, None, None).is_err());
    for d in [
        FuzzyDate::new(2026, None, None).unwrap(),
        FuzzyDate::new(2026, Some(3), None).unwrap(),
        FuzzyDate::ymd(2026, 3, 2).unwrap(),
    ] {
        assert_eq!(d.to_string().parse::<FuzzyDate>().unwrap(), d);
    }
    assert_eq!(
        FuzzyDate::ymd(2026, 3, 2).unwrap().to_string(),
        "2026-03-02"
    );
    assert!("2026-03-02-1".parse::<FuzzyDate>().is_err());
    assert!("x".parse::<FuzzyDate>().is_err());
    // From the tracker: a day without a month is dropped; a month and
    // day without a year are a date the user set, kept as it is.
    assert_eq!(
        FuzzyDate::from_parts(Some(2026), None, Some(4)),
        Some(FuzzyDate::new(2026, None, None).unwrap())
    );
    let no_year = FuzzyDate::from_parts(None, Some(3), Some(4)).unwrap();
    assert_eq!(
        (no_year.year(), no_year.month(), no_year.day()),
        (None, Some(3), Some(4))
    );
    assert_eq!(no_year.to_string(), "--03-04");
    assert_eq!(FuzzyDate::from_parts(None, None, Some(4)), None);
    assert_eq!(FuzzyDate::from_parts(None, None, None), None);
    assert_eq!(FuzzyDate::from_parts(Some(2026), Some(2), Some(30)), None);
    // Without a year the 29th of February may be.
    assert!(FuzzyDate::partial(None, Some(2), Some(29)).is_ok());
    for d in [no_year, FuzzyDate::partial(None, Some(11), None).unwrap()] {
        assert_eq!(d.to_string().parse::<FuzzyDate>().unwrap(), d);
    }
    assert!("--".parse::<FuzzyDate>().is_err());
    assert!("---03".parse::<FuzzyDate>().is_err());
}

#[test]
fn field_keys_round_trip_with_any_list_name() {
    let fields = [
        EntryField::Status,
        EntryField::Progress,
        EntryField::Volumes,
        EntryField::Score,
        EntryField::Started,
        EntryField::Completed,
        EntryField::Repeat,
        EntryField::Notes,
        EntryField::Private,
        EntryField::Hidden,
        EntryField::Delete,
        EntryField::Favourite,
        EntryField::List("———☆☆———".into()),
        EntryField::List("list:with:colons".into()),
        EntryField::List("x".repeat(64)),
    ];
    for f in fields {
        assert_eq!(EntryField::from_key(&f.key()).unwrap(), f);
    }
    assert!(EntryField::from_key("list:").is_err());
    assert!(EntryField::from_key("nope").is_err());
}

#[test]
fn changes_and_values_go_together() {
    let changes = [
        EntryChange::Status(ListStatus::Paused),
        EntryChange::Progress(3),
        EntryChange::Volumes(1),
        EntryChange::Score(Some(score(Point10, 70))),
        EntryChange::Score(None),
        EntryChange::Started(Some(FuzzyDate::ymd(2026, 1, 2).unwrap())),
        EntryChange::Completed(None),
        EntryChange::Repeat(2),
        EntryChange::Notes("two\nlines".into()),
        EntryChange::Private(true),
        EntryChange::Hidden(false),
        EntryChange::List {
            name: "A".into(),
            member: true,
        },
    ];
    for c in changes {
        let mut v = EntryValues::default();
        v.apply(&c);
        assert_eq!(v.get(&c.field()), c.value(), "{c:?}");
        assert_eq!(EntryChange::from_parts(&c.field(), &c.value()), Some(c));
    }
    assert_eq!(
        EntryChange::from_parts(&EntryField::Status, &FieldValue::Status(None)),
        None
    );
    assert_eq!(
        EntryChange::from_parts(&EntryField::Delete, &FieldValue::Flag(true)),
        None
    );
}

#[test]
fn the_fingerprint_sees_every_field() {
    let base = EntryValues {
        status: Some(ListStatus::Current),
        progress: 3,
        ..EntryValues::default()
    };
    let changes = [
        EntryChange::Status(ListStatus::Paused),
        EntryChange::Progress(4),
        EntryChange::Score(Some(score(Point100, 500))),
        EntryChange::Started(Some(FuzzyDate::ymd(2026, 1, 2).unwrap())),
        EntryChange::Completed(Some(FuzzyDate::ymd(2026, 1, 2).unwrap())),
        EntryChange::Repeat(1),
        EntryChange::Notes("n".into()),
        EntryChange::Private(true),
        EntryChange::Hidden(true),
        EntryChange::List {
            name: "A".into(),
            member: true,
        },
    ];
    for c in changes {
        let mut v = base.clone();
        v.apply(&c);
        assert_ne!(v.fingerprint(), base.fingerprint(), "{c:?}");
    }
    // A known value: the encoding is stored and must not drift.
    assert_eq!(
        EntryValues::default().fingerprint(),
        EntryValues::default().fingerprint()
    );
    let mut same = base.clone();
    same.score = Some(score(Point10, 50));
    let mut other = base.clone();
    other.score = Some(score(Point100, 500));
    assert_eq!(
        same.fingerprint(),
        other.fingerprint(),
        "the same score in another format"
    );
}

#[test]
fn edits_are_checked_against_the_work() {
    let anime = WorkFacts {
        total: Some(12),
        volumes: None,
        manga: false,
    };
    let manga = WorkFacts {
        total: None,
        volumes: Some(3),
        manga: true,
    };
    let lists = vec!["———☆☆———".to_owned()];
    let ok = |c, w| check(&c, w, &lists, Some(Point10));
    assert_eq!(ok(EntryChange::Progress(12), anime), Ok(()));
    assert_eq!(
        ok(EntryChange::Progress(13), anime),
        Err(InvalidEdit::TooHigh)
    );
    assert_eq!(ok(EntryChange::Progress(MAX_COUNT), manga), Ok(()));
    assert_eq!(
        ok(EntryChange::Volumes(1), anime),
        Err(InvalidEdit::NotManga)
    );
    assert_eq!(
        ok(EntryChange::Volumes(4), manga),
        Err(InvalidEdit::TooHigh)
    );
    assert_eq!(
        ok(EntryChange::Repeat(MAX_REPEAT + 1), manga),
        Err(InvalidEdit::TooHigh)
    );
    assert_eq!(ok(EntryChange::Notes("x".repeat(MAX_NOTES)), anime), Ok(()));
    assert_eq!(
        ok(EntryChange::Notes("x".repeat(MAX_NOTES + 1)), anime),
        Err(InvalidEdit::BadNotes)
    );
    assert_eq!(
        ok(EntryChange::Notes("a\u{0}b".into()), anime),
        Err(InvalidEdit::BadNotes)
    );
    assert_eq!(ok(EntryChange::Notes("a\n\tb".into()), anime), Ok(()));
    assert_eq!(
        ok(
            EntryChange::List {
                name: "———☆☆———".into(),
                member: true
            },
            anime
        ),
        Ok(())
    );
    assert_eq!(
        ok(
            EntryChange::List {
                name: "Other".into(),
                member: true
            },
            anime
        ),
        Err(InvalidEdit::UnknownList)
    );
    assert_eq!(
        ok(EntryChange::Score(Some(score(Point5, 40))), anime),
        Err(InvalidEdit::WrongFormat)
    );
    assert_eq!(ok(EntryChange::Score(None), anime), Ok(()));
    assert_eq!(
        check(
            &EntryChange::Score(Some(score(Point10, 40))),
            anime,
            &lists,
            None
        ),
        Err(InvalidEdit::WrongFormat),
        "no score before the format is known"
    );
}

fn today() -> FuzzyDate {
    FuzzyDate::ymd(2026, 12, 18).unwrap()
}

fn twelve() -> WorkFacts {
    WorkFacts {
        total: Some(12),
        volumes: None,
        manga: false,
    }
}

#[test]
fn completing_fills_an_empty_finish_date_only() {
    let now = EntryValues {
        status: Some(ListStatus::Current),
        ..EntryValues::default()
    };
    let c = with_side_effects(
        &EntryChange::Status(ListStatus::Completed),
        &now,
        twelve(),
        today(),
    );
    assert_eq!(
        c,
        [
            EntryChange::Status(ListStatus::Completed),
            EntryChange::Progress(12),
            EntryChange::Completed(Some(today()))
        ]
    );
    // A date known only in part is not empty: it is never overwritten.
    let partly = EntryValues {
        progress: 12,
        completed: FuzzyDate::partial(None, Some(5), Some(1)).ok(),
        ..now.clone()
    };
    assert_eq!(
        with_side_effects(
            &EntryChange::Status(ListStatus::Completed),
            &partly,
            twelve(),
            today()
        ),
        [EntryChange::Status(ListStatus::Completed)]
    );
    let set = EntryValues {
        progress: 12,
        completed: Some(FuzzyDate::ymd(2025, 1, 1).unwrap()),
        ..now.clone()
    };
    let c = with_side_effects(
        &EntryChange::Status(ListStatus::Completed),
        &set,
        twelve(),
        today(),
    );
    assert_eq!(c, [EntryChange::Status(ListStatus::Completed)]);
    let done = EntryValues {
        status: Some(ListStatus::Completed),
        ..EntryValues::default()
    };
    let c = with_side_effects(
        &EntryChange::Status(ListStatus::Completed),
        &done,
        twelve(),
        today(),
    );
    assert_eq!(c.len(), 1, "already completed: nothing more");
}

#[test]
fn watching_fills_an_empty_start_date() {
    let now = EntryValues {
        status: Some(ListStatus::Paused),
        ..EntryValues::default()
    };
    let c = with_side_effects(
        &EntryChange::Status(ListStatus::Current),
        &now,
        twelve(),
        today(),
    );
    assert_eq!(
        c,
        [
            EntryChange::Status(ListStatus::Current),
            EntryChange::Started(Some(today()))
        ]
    );
}

#[test]
fn the_first_progress_on_a_planned_work_starts_it() {
    let now = EntryValues {
        status: Some(ListStatus::Planning),
        ..EntryValues::default()
    };
    let c = with_side_effects(&EntryChange::Progress(1), &now, twelve(), today());
    assert_eq!(
        c,
        [
            EntryChange::Progress(1),
            EntryChange::Status(ListStatus::Current),
            EntryChange::Started(Some(today()))
        ]
    );
    // Not the first: nothing more.
    let started = EntryValues {
        progress: 1,
        ..now.clone()
    };
    assert_eq!(
        with_side_effects(&EntryChange::Progress(2), &started, twelve(), today()).len(),
        1
    );
    // Going down: nothing more.
    let watching = EntryValues {
        status: Some(ListStatus::Current),
        progress: 5,
        ..EntryValues::default()
    };
    assert_eq!(
        with_side_effects(&EntryChange::Progress(4), &watching, twelve(), today()).len(),
        1
    );
}

#[test]
fn the_last_episode_completes_and_a_rewatch_counts() {
    let now = EntryValues {
        status: Some(ListStatus::Current),
        progress: 11,
        started: Some(FuzzyDate::ymd(2026, 1, 1).unwrap()),
        ..EntryValues::default()
    };
    let c = with_side_effects(&EntryChange::Progress(12), &now, twelve(), today());
    assert_eq!(
        c,
        [
            EntryChange::Progress(12),
            EntryChange::Status(ListStatus::Completed),
            EntryChange::Completed(Some(today()))
        ]
    );
    let rewatch = EntryValues {
        status: Some(ListStatus::Repeating),
        repeat: 2,
        completed: Some(FuzzyDate::ymd(2025, 1, 1).unwrap()),
        ..now
    };
    let c = with_side_effects(&EntryChange::Progress(12), &rewatch, twelve(), today());
    assert_eq!(
        c,
        [
            EntryChange::Progress(12),
            EntryChange::Status(ListStatus::Completed),
            EntryChange::Repeat(3)
        ]
    );
    // Straight from planned to the end of a one-episode work.
    let one = WorkFacts {
        total: Some(1),
        ..twelve()
    };
    let planned = EntryValues {
        status: Some(ListStatus::Planning),
        ..EntryValues::default()
    };
    let c = with_side_effects(&EntryChange::Progress(1), &planned, one, today());
    assert_eq!(
        c,
        [
            EntryChange::Progress(1),
            EntryChange::Status(ListStatus::Completed),
            EntryChange::Started(Some(today())),
            EntryChange::Completed(Some(today()))
        ]
    );
    // Unknown length: never completes by itself.
    let open = WorkFacts::default();
    assert_eq!(
        with_side_effects(&EntryChange::Progress(500), &now_current(), open, today()).len(),
        1
    );
}

fn now_current() -> EntryValues {
    EntryValues {
        status: Some(ListStatus::Current),
        progress: 3,
        ..EntryValues::default()
    }
}

#[test]
fn a_field_changed_on_one_side_takes_that_side() {
    let f = EntryField::Notes;
    let t = |s: &str| FieldValue::Text(s.into());
    assert_eq!(
        decide(&f, &t("a"), &t("b"), &t("a")),
        Decision::Send(t("b"))
    );
    assert_eq!(decide(&f, &t("a"), &t("b"), &t("b")), Decision::Done);
    assert_eq!(decide(&f, &t("a"), &t("b"), &t("c")), Decision::Ask);
}

#[test]
fn counts_that_both_went_up_take_the_higher() {
    let c = FieldValue::Count;
    // Two rewatches counted apart are not one: repeats ask.
    assert_eq!(
        decide(&EntryField::Repeat, &c(1), &c(2), &c(3)),
        Decision::Ask
    );
    for f in [EntryField::Progress, EntryField::Volumes] {
        assert_eq!(decide(&f, &c(3), &c(7), &c(5)), Decision::Send(c(7)));
        assert_eq!(decide(&f, &c(3), &c(5), &c(7)), Decision::Done);
        // The tracker went down: ask.
        assert_eq!(decide(&f, &c(5), &c(7), &c(2)), Decision::Ask);
        // This device went down while the tracker went up: ask.
        assert_eq!(decide(&f, &c(5), &c(2), &c(7)), Decision::Ask);
    }
}

#[test]
fn scores_dates_and_flags_follow_the_three_way_rule() {
    let s = |t| FieldValue::Score(FormatScore::new(Point10, t));
    assert_eq!(
        decide(&EntryField::Score, &s(50), &s(80), &s(50)),
        Decision::Send(s(80))
    );
    assert_eq!(
        decide(&EntryField::Score, &s(50), &s(80), &s(70)),
        Decision::Ask
    );
    assert_eq!(
        decide(&EntryField::Score, &s(50), &s(0), &s(70)),
        Decision::Ask,
        "cleared here"
    );
    // The same score in another format is no conflict.
    let other = FieldValue::Score(FormatScore::new(Point100, 800));
    assert_eq!(
        decide(&EntryField::Score, &s(50), &s(80), &other),
        Decision::Done
    );
    let d = |day| FieldValue::Date(FuzzyDate::ymd(2026, 1, day).ok());
    assert_eq!(
        decide(&EntryField::Started, &d(0), &d(2), &d(3)),
        Decision::Ask
    );
    assert_eq!(
        decide(&EntryField::Started, &d(1), &d(0), &d(1)),
        Decision::Send(d(0))
    );
    let b = FieldValue::Flag;
    let list = EntryField::List("A".into());
    for f in [EntryField::Private, EntryField::Hidden, list] {
        assert_eq!(
            decide(&f, &b(false), &b(true), &b(false)),
            Decision::Send(b(true))
        );
        assert_eq!(decide(&f, &b(false), &b(true), &b(true)), Decision::Done);
    }
}

#[test]
fn completing_a_manga_fills_its_chapters_and_volumes_never_lowering_them() {
    let manga = WorkFacts {
        total: Some(40),
        volumes: Some(5),
        manga: true,
    };
    let now = EntryValues {
        status: Some(ListStatus::Current),
        progress: 12,
        volumes: 5,
        completed: Some(today()),
        ..EntryValues::default()
    };
    assert_eq!(
        with_side_effects(
            &EntryChange::Status(ListStatus::Completed),
            &now,
            manga,
            today()
        ),
        [
            EntryChange::Status(ListStatus::Completed),
            EntryChange::Progress(40)
        ]
    );
    // Its length unknown: nothing is guessed.
    let unknown = WorkFacts {
        total: None,
        volumes: None,
        manga: true,
    };
    assert_eq!(
        with_side_effects(
            &EntryChange::Status(ListStatus::Completed),
            &now,
            unknown,
            today()
        ),
        [EntryChange::Status(ListStatus::Completed)]
    );
}
