// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Tracker text and small values: the plain-text sanitiser and labels,
//! image URLs, colours, tokens and their claims, login redirects, and
//! backup files.

#![no_main]

use std::time::{Duration, UNIX_EPOCH};

use libfuzzer_sys::fuzz_target;
use tracker::{AccessToken, ImageUrl, Rgb, Tracker as _, login, text};

fuzz_target!(|data: &[u8]| {
    let _ = serde_json::from_slice::<tracker::backup::Backup>(data);
    let Ok(s) = std::str::from_utf8(data) else {
        return;
    };

    let plain = text::plain_text(s);
    assert!(
        !plain.chars().any(|c| c.is_control() && c != '\n'),
        "{plain:?}"
    );
    let line = text::single_line(s);
    assert!(!line.chars().any(char::is_control), "{line:?}");
    let label = text::label(s, 40);
    assert!(label.chars().count() <= 41, "{label:?}");
    let _ = text::list_label(s);
    let _ = text::looks_blank(s);

    let client = tracker::anilist::Client::new(tracker::anilist::ClientIds::default());
    if let Some(url) = ImageUrl::parse(s, client.image_hosts()) {
        assert!(url.as_str().starts_with("https://"), "{url:?}");
        assert!(client.image_hosts().contains(&url.host()), "{url:?}");
        assert_eq!(
            ImageUrl::parse(url.as_str(), client.image_hosts()).as_ref(),
            Some(&url)
        );
    }
    let _ = Rgb::parse_hex(s);

    if let Ok(token) = AccessToken::parse(s) {
        let shown = format!("{token:?}");
        assert!(!shown.contains(token.expose()), "Debug shows the token");
        let _ = token.claims();
        let _ = token.expiry(UNIX_EPOCH + Duration::from_secs(1_800_000_000));
    }
    if let Ok(redirect) = login::parse_redirect(s, login::RedirectTarget::app()) {
        let _ = format!("{redirect:?}");
    }
});
