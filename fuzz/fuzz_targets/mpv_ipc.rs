// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What mpv sends over its JSON IPC socket, from arbitrary bytes: a
//! `get_property` waits for each property (request ids 1 to 13) and an
//! observer watches each one (observer ids 1 to 13), so replies and
//! property changes reach every decoder. Whatever comes out keeps the
//! crate's caps and checks.

#![no_main]

use std::io::{self, Cursor};
use std::time::Duration;

use libfuzzer_sys::fuzz_target;
use player::ipc::{
    Command, Event, MAX_LIST_ENTRIES, MAX_MEDIA_SECONDS, MAX_METADATA_ENTRIES, MAX_TAG_BYTES,
    MAX_TEXT_BYTES, MediaTime, OptionName, Property, PropertyValue, Scalar, connect,
};

const PROPERTIES: [Property; 13] = [
    Property::TimePos,
    Property::Duration,
    Property::Pause,
    Property::Volume,
    Property::Speed,
    Property::CacheBufferingState,
    Property::Chapter,
    Property::Sid,
    Property::TrackList,
    Property::ChapterList,
    Property::MediaTitle,
    Property::Metadata,
    Property::Option(OptionName::new("options/vo")),
];

fn shown(s: &str, max: usize) {
    assert!(s.len() <= max);
    assert!(!s.is_empty() && s.trim() == s);
    assert!(
        !s.chars()
            .any(|c| c.is_control() || domain::text::is_invisible(c))
    );
}

fn maybe_shown(s: Option<&str>, max: usize) {
    if let Some(s) = s {
        shown(s, max);
    }
}

fn time(t: MediaTime) {
    let s = t.as_secs();
    assert!(s.is_finite() && (0.0..MAX_MEDIA_SECONDS).contains(&s));
}

fn check(value: &PropertyValue) {
    match value {
        PropertyValue::Time(t) => time(*t),
        PropertyValue::Number(n) => assert!(n.is_finite()),
        PropertyValue::Percent(p) => assert!(*p <= 100),
        PropertyValue::Chapter(c) => assert!(c.is_none_or(|c| usize::from(c) < MAX_LIST_ENTRIES)),
        PropertyValue::Text(t) => maybe_shown(t.as_deref(), MAX_TEXT_BYTES),
        PropertyValue::Tracks(list) => {
            assert!(list.tracks.len() <= MAX_LIST_ENTRIES);
            for t in &list.tracks {
                assert!(t.id.get() > 0);
                maybe_shown(t.title.as_deref(), MAX_TEXT_BYTES);
                maybe_shown(t.lang.as_deref(), MAX_TAG_BYTES);
            }
        }
        PropertyValue::Chapters(list) => {
            assert!(list.chapters.len() <= MAX_LIST_ENTRIES);
            for c in &list.chapters {
                time(c.time);
                maybe_shown(c.title.as_deref(), MAX_TEXT_BYTES);
            }
        }
        PropertyValue::Metadata(meta) => {
            assert!(meta.tags.len() <= MAX_METADATA_ENTRIES);
            for (k, v) in &meta.tags {
                shown(k, MAX_TAG_BYTES);
                shown(v, MAX_TEXT_BYTES);
            }
        }
        PropertyValue::Scalar(Scalar::Text(t)) => {
            if !t.is_empty() {
                shown(t, MAX_TEXT_BYTES);
            }
        }
        PropertyValue::Scalar(Scalar::Float(f)) => assert!(f.is_finite()),
        PropertyValue::Scalar(Scalar::Pairs(pairs)) => {
            assert!(pairs.len() <= MAX_METADATA_ENTRIES);
            for (k, v) in pairs {
                shown(k, MAX_TAG_BYTES);
                if !v.is_empty() {
                    shown(v, MAX_TEXT_BYTES);
                }
            }
        }
        PropertyValue::Scalar(Scalar::List(items)) => {
            assert!(items.len() <= MAX_METADATA_ENTRIES);
            for v in items {
                if !v.is_empty() {
                    shown(v, MAX_TEXT_BYTES);
                }
            }
        }
        _ => {}
    }
}

fuzz_target!(|data: &[u8]| {
    let (client, event_loop) = connect(Cursor::new(data.to_vec()), io::sink());
    let tickets: Vec<_> = PROPERTIES
        .iter()
        .map(|p| client.send(&Command::Get(*p)).unwrap())
        .collect();
    let observers: Vec<_> = PROPERTIES
        .iter()
        .map(|p| client.observe(*p).unwrap().0)
        .collect();
    let mut events = 0usize;
    let ended = event_loop.run(|event| {
        events += 1;
        match event {
            Event::PropertyChange {
                observer,
                property,
                value,
            } => {
                let at = observers.iter().position(|o| *o == observer).unwrap();
                assert_eq!(PROPERTIES[at], property);
                if let Some(value) = value {
                    check(&value);
                }
            }
            Event::EndFile { error, .. } => maybe_shown(error.as_deref(), 128),
            _ => {}
        }
    });
    let stats = ended.stats;
    assert!(stats.lines >= events as u64);
    assert!(client.is_closed());
    assert_eq!(client.pending(), 0);
    for ticket in tickets {
        if let Ok(Some(value)) = ticket.wait(Duration::ZERO) {
            check(&value);
        }
    }
});
