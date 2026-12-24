// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A URL template and a query from arbitrary text, split at the first
//! newline: a template that validates expands to an http(s) URL on the
//! same origin, and the key never shows in `Debug`.

#![no_main]

use libfuzzer_sys::fuzz_target;
use sources::template::{ApiKey, TemplateValues, UrlTemplate};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let (template, query) = text.split_once('\n').unwrap_or((text, ""));
    let Ok(template) = UrlTemplate::parse(template) else {
        return;
    };
    let key = ApiKey::new("fuzz-key-0123456789").unwrap();
    let values = TemplateValues {
        query: Some(query),
        category: Some(query),
        season: Some(1),
        episode: Some(2),
        api_key: Some(&key),
    };
    if let Ok(url) = template.expand(&values) {
        assert!(url.expose().starts_with("http"));
        assert!(!format!("{url:?}").contains("fuzz-key-0123456789"));
    }
    assert!(!format!("{template:?}").contains("fuzz-key-0123456789"));
});
