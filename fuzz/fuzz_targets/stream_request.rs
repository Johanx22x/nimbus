// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A stream server request head from arbitrary bytes, after an 8-byte file
//! length: the head is found and parsed, its `Range` (or, without one, the
//! whole input as text) is resolved against the length, and the target's
//! last segment is tried as a route name. Accepted heads keep to the
//! strict grammar and ranges stay inside the file (`torrent::stream`).

#![no_main]

use libfuzzer_sys::fuzz_target;
use torrent::stream::{
    RouteName,
    request::{self, MAX_HEAD, Ranged},
};

fuzz_target!(|data: &[u8]| {
    let Some((len, rest)) = data.split_first_chunk::<8>() else {
        return;
    };
    let len = u64::from_le_bytes(*len);
    let rest = &rest[..rest.len().min(MAX_HEAD + 64)];

    let end = request::head_end(rest);
    if let Some(end) = end {
        assert!(end >= 4 && end <= rest.len());
        assert_eq!(&rest[end - 4..end], b"\r\n\r\n");
    }
    let head = request::parse_head(&rest[..end.unwrap_or(rest.len())]);
    let range = match head {
        Ok(head) => {
            assert!(head.target.starts_with('/'));
            assert!(head.target.bytes().all(|b| b.is_ascii_graphic()));
            for value in [head.host].into_iter().chain(head.range) {
                assert!(!value.contains(['\r', '\n']));
                assert!(!value.starts_with([' ', '\t']) && !value.ends_with([' ', '\t']));
            }
            if let Some((_, last)) = head.target.rsplit_once('/')
                && let Ok(name) = RouteName::new(last)
            {
                assert!(!name.as_str().starts_with('.'));
                assert!(!name.as_str().contains('/'));
            }
            head.range.map(str::to_owned)
        }
        Err(_) => std::str::from_utf8(rest).ok().map(str::to_owned),
    };
    if let Some(range) = range
        && let Ranged::Part { first, last } = request::parse_range(&range, len)
    {
        assert!(first <= last);
        assert!(last < len);
    }
});
