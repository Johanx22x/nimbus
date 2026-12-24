// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Image URLs and redirects against a host allowlist, and the image
//! cache's on-disk index log. The input is a URL, a newline and a
//! redirect location; the whole input is also replayed as an index.

#![no_main]

use libfuzzer_sys::fuzz_target;

const HOST: &str = "img.example.test";
const START: &str = "https://img.example.test/covers/large/1.png";

fuzz_target!(|data: &[u8]| {
    let _ = fetch::fuzzing::replay(data);
    let _ = fetch::fuzzing::sniff(data);
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let hosts = vec![HOST.to_owned()];
    let (url, location) = text.split_once('\n').unwrap_or((text, ""));
    let _ = fetch::fuzzing::normalise(url);
    if let Some((normalised, host)) = fetch::fuzzing::check(url, &hosts) {
        assert_eq!(host, HOST, "{url:?} passed as {normalised:?}");
        assert!(
            normalised.starts_with("https://img.example.test"),
            "{normalised:?}"
        );
        let again = fetch::fuzzing::check(&normalised, &hosts);
        assert_eq!(
            again.map(|(u, _)| u).as_deref(),
            Some(normalised.as_str()),
            "{url:?}"
        );
    }
    if let Some(next) = fetch::fuzzing::follow(location, START, &hosts) {
        let (_, host) = fetch::fuzzing::check(&next, &hosts).expect("a followed URL passes");
        assert_eq!(host, HOST, "{location:?} led to {next:?}");
        let rest = next
            .strip_prefix("https://img.example.test")
            .expect("same host");
        assert!(
            rest.is_empty() || rest.starts_with(['/', '?']),
            "{next:?}: port or userinfo"
        );
    }
});
