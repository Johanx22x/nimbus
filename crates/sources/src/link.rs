// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The link rules: which item links a feed may hand on.
//!
//! A feed item chooses its own links, so a hostile feed could point the
//! app at the user's router, a file, or a page that is not a torrent.
//! An item is kept only with a link of one of these kinds, tried in this
//! order:
//!
//! 1. its magnet link (`domain::magnet`, which already dropped trackers
//!    on this machine or the local network);
//! 2. its torrent link, when it is on the same origin as the feed (scheme,
//!    host and port all equal: the host the user chose), or an `https`
//!    link whose path ends in `.torrent`, to a host that is not this
//!    machine or the local network (`domain::net`);
//! 3. a magnet made from its info hash alone.
//!
//! Everything else is dropped and counted under a [`DropReason`]. Links
//! never carry credentials. The URL of a kept torrent link is a
//! [`TorrentUrl`], which prints with the feed's key redacted: same-origin
//! links often hold the key in their query.

use std::fmt;

use domain::download::InfoHash;
use domain::magnet::Magnet;
use domain::net::{is_ambiguous_ipv4, is_local_host, is_local_ip};
use url::{Host, Url};
use zeroize::Zeroizing;

use crate::feed::FeedItem;
use crate::template::{ApiKey, redact};

/// Where a kept item's torrent comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseLink {
    /// A magnet link.
    Magnet(Magnet),
    /// A .torrent file to fetch, through the same feed's rules.
    Torrent(TorrentUrl),
}

/// A torrent file's URL. It may hold the feed's key: `Debug` and
/// [`TorrentUrl::shown`] give it redacted, [`TorrentUrl::expose`] only
/// for the request.
#[derive(Clone, PartialEq, Eq)]
pub struct TorrentUrl {
    full: Zeroizing<String>,
    shown: String,
}

impl TorrentUrl {
    pub(crate) fn new(full: String, key: Option<&ApiKey>) -> Self {
        let shown = key.map_or_else(|| full.clone(), |k| redact(&full, k));
        Self {
            full: Zeroizing::new(full),
            shown,
        }
    }

    /// The full URL, for the request only.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.full
    }

    /// The URL with the feed's key redacted.
    #[must_use]
    pub fn shown(&self) -> &str {
        &self.shown
    }
}

impl fmt::Debug for TorrentUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("TorrentUrl").field(&self.shown).finish()
    }
}

/// Why an item was dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DropReason {
    /// No magnet, no info hash and no link.
    NoLink,
    /// A link that is not a valid absolute URL.
    Malformed,
    /// A link on another origin with a scheme other than `https`.
    Scheme,
    /// An `https` link on another origin whose path does not end in
    /// `.torrent`.
    NotTorrent,
    /// A link on another origin to this machine or the local network, or
    /// to a numeric host that is not a plain address.
    LocalHost,
    /// A link with a user name or password.
    Credentials,
}

impl DropReason {
    /// Every reason, in the order [`DropCounts`] keeps them.
    pub const ALL: [Self; 6] = [
        Self::NoLink,
        Self::Malformed,
        Self::Scheme,
        Self::NotTorrent,
        Self::LocalHost,
        Self::Credentials,
    ];

    fn index(self) -> usize {
        self as usize
    }
}

impl fmt::Display for DropReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoLink => "no magnet or torrent link",
            Self::Malformed => "a link that is not a valid URL",
            Self::Scheme => "a link that is not https",
            Self::NotTorrent => "a link that is not a .torrent file",
            Self::LocalHost => "a link to this computer or the local network",
            Self::Credentials => "a link with a user name or password",
        })
    }
}

/// How many items were dropped, per [`DropReason`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DropCounts([usize; DropReason::ALL.len()]);

impl DropCounts {
    /// Counts one more item dropped for `reason`.
    pub fn add(&mut self, reason: DropReason) {
        self.0[reason.index()] += 1;
    }

    /// Items dropped for `reason`.
    #[must_use]
    pub fn get(&self, reason: DropReason) -> usize {
        self.0[reason.index()]
    }

    /// Items dropped for any reason.
    #[must_use]
    pub fn total(&self) -> usize {
        self.0.iter().sum()
    }

    /// Each reason with its count, the ones with none left out.
    pub fn iter(&self) -> impl Iterator<Item = (DropReason, usize)> + '_ {
        DropReason::ALL
            .into_iter()
            .map(|r| (r, self.get(r)))
            .filter(|&(_, n)| n > 0)
    }
}

/// The link an item may be kept with, under the rules above. `feed` is
/// the URL the feed was requested at (only its origin is read) and `key`
/// the feed's key, redacted from what a [`TorrentUrl`] shows.
///
/// # Errors
///
/// The [`DropReason`] of the item's torrent link, or
/// [`DropReason::NoLink`] when it has none, if no magnet or info hash
/// saves it.
pub fn choose(
    item: &FeedItem,
    feed: &Url,
    key: Option<&ApiKey>,
) -> Result<ReleaseLink, DropReason> {
    if let Some(magnet) = &item.magnet {
        return Ok(ReleaseLink::Magnet(magnet.clone()));
    }
    let torrent = item
        .link
        .as_deref()
        .map_or(Err(DropReason::NoLink), |link| check_torrent(link, feed));
    match torrent {
        Ok(url) => Ok(ReleaseLink::Torrent(TorrentUrl::new(url, key))),
        Err(reason) => item
            .infohash
            .and_then(|hash| Magnet::parse(&bare_magnet(hash)).ok())
            .map(ReleaseLink::Magnet)
            .ok_or(reason),
    }
}

/// A magnet link with nothing but `hash`; a v2 hash goes in a multihash
/// (`1220`: SHA-256, 32 bytes).
fn bare_magnet(hash: InfoHash) -> String {
    match hash {
        InfoHash::V1(_) => format!("magnet:?xt=urn:btih:{hash}"),
        InfoHash::V2(_) => format!("magnet:?xt=urn:btmh:1220{hash}"),
    }
}

/// Checks one torrent link against `feed`'s origin; the link as the URL
/// parser normalised it when it passes.
fn check_torrent(link: &str, feed: &Url) -> Result<String, DropReason> {
    let url = Url::parse(link.trim()).map_err(|_| DropReason::Malformed)?;
    if url.cannot_be_a_base() || url.host().is_none() {
        return Err(match url.scheme() {
            "http" | "https" => DropReason::Malformed,
            _ => DropReason::Scheme,
        });
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(DropReason::Credentials);
    }
    if url.origin() == feed.origin() {
        return Ok(url.into());
    }
    if url.scheme() != "https" {
        return Err(DropReason::Scheme);
    }
    let local = match url.host() {
        Some(Host::Ipv4(ip)) => is_local_ip(ip.into()),
        Some(Host::Ipv6(ip)) => is_local_ip(ip.into()),
        Some(Host::Domain(name)) => is_local_host(name) || is_ambiguous_ipv4(name),
        None => true,
    };
    if local {
        return Err(DropReason::LocalHost);
    }
    let is_torrent = url
        .path_segments()
        .and_then(|mut s| s.next_back())
        .is_some_and(|last| {
            last.len() > ".torrent".len()
                && last
                    .get(last.len() - ".torrent".len()..)
                    .is_some_and(|ext| ext.eq_ignore_ascii_case(".torrent"))
        });
    if !is_torrent {
        return Err(DropReason::NotTorrent);
    }
    Ok(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

    fn feed() -> Url {
        Url::parse("https://feed.example.test/api?t=search&q=x").unwrap()
    }

    fn item(link: Option<&str>) -> FeedItem {
        FeedItem {
            title: "Example Manga v01".into(),
            link: link.map(Into::into),
            magnet: None,
            infohash: None,
            size: None,
            published: None,
            seeders: None,
            leechers: None,
            categories: Vec::new(),
            guid: None,
            download_volume_factor: None,
            upload_volume_factor: None,
            attributes: Vec::new(),
            source_feed: "f".into(),
        }
    }

    fn drop_reason(link: &str) -> DropReason {
        choose(&item(Some(link)), &feed(), None).unwrap_err()
    }

    #[test]
    fn a_magnet_wins_over_any_link() {
        let mut it = item(Some("file:///etc/passwd"));
        it.magnet = Some(Magnet::parse(&format!("magnet:?xt=urn:btih:{HASH}")).unwrap());
        assert!(matches!(
            choose(&it, &feed(), None),
            Ok(ReleaseLink::Magnet(_))
        ));
    }

    #[test]
    fn https_torrent_files_and_same_origin_links_are_kept() {
        for link in [
            "https://files.example.test/a/Example%20Manga%20v01.torrent",
            "https://files.example.test/a/b.TORRENT?x=1",
            "https://feed.example.test/api?t=get&id=7",
            "https://feed.example.test:443/download/7",
        ] {
            assert!(
                matches!(
                    choose(&item(Some(link)), &feed(), None),
                    Ok(ReleaseLink::Torrent(_))
                ),
                "{link}"
            );
        }
        // A plain-http feed's own links stay on plain http.
        let local = Url::parse("http://192.168.1.20:9117/api?q=x").unwrap();
        let it = item(Some("http://192.168.1.20:9117/dl/7"));
        assert!(matches!(
            choose(&it, &local, None),
            Ok(ReleaseLink::Torrent(_))
        ));
    }

    #[test]
    fn everything_else_is_dropped_with_its_reason() {
        let cases = [
            ("not a url", DropReason::Malformed),
            ("https://", DropReason::Malformed),
            ("file:///etc/passwd", DropReason::Scheme),
            ("data:text/plain,hi", DropReason::Scheme),
            ("javascript:alert(1)", DropReason::Scheme),
            ("ftp://files.example.test/a.torrent", DropReason::Scheme),
            ("http://files.example.test/a.torrent", DropReason::Scheme),
            // Same host, other scheme or port: another origin.
            ("http://feed.example.test/api?t=get", DropReason::Scheme),
            ("https://feed.example.test:8443/a", DropReason::NotTorrent),
            ("https://files.example.test/a.html", DropReason::NotTorrent),
            (
                "https://files.example.test/.torrent",
                DropReason::NotTorrent,
            ),
            (
                "https://files.example.test/a.torrent/",
                DropReason::NotTorrent,
            ),
            ("https://127.0.0.1/a.torrent", DropReason::LocalHost),
            ("https://0x7f.0.0.1/a.torrent", DropReason::LocalHost),
            ("https://2130706433/a.torrent", DropReason::LocalHost),
            ("https://[::1]/a.torrent", DropReason::LocalHost),
            ("https://192.168.0.1/a.torrent", DropReason::LocalHost),
            ("https://localhost/a.torrent", DropReason::LocalHost),
            ("https://router/a.torrent", DropReason::LocalHost),
            ("https://nas.lan/a.torrent", DropReason::LocalHost),
            (
                "https://u:p@files.example.test/a.torrent",
                DropReason::Credentials,
            ),
            ("https://u@feed.example.test/a", DropReason::Credentials),
        ];
        for (link, reason) in cases {
            assert_eq!(drop_reason(link), reason, "{link}");
        }
        assert_eq!(
            choose(&item(None), &feed(), None).unwrap_err(),
            DropReason::NoLink
        );
    }

    #[test]
    fn an_info_hash_alone_makes_a_magnet() {
        let mut it = item(Some("file:///x"));
        it.infohash = Some(HASH.parse::<InfoHash>().unwrap());
        let Ok(ReleaseLink::Magnet(m)) = choose(&it, &feed(), None) else {
            panic!("expected a magnet");
        };
        assert_eq!(m.info_hashes().primary().to_string(), HASH);
        let v2 = "0123456789abcdef".repeat(4);
        it.infohash = Some(v2.parse::<InfoHash>().unwrap());
        assert!(matches!(
            choose(&it, &feed(), None),
            Ok(ReleaseLink::Magnet(_))
        ));
    }

    #[test]
    fn a_kept_link_prints_without_the_key() {
        let key = ApiKey::new("FICTIONAL-key+1").unwrap();
        let it = item(Some(
            "https://feed.example.test/api?t=get&id=7&apikey=FICTIONAL-key%2B1",
        ));
        let Ok(ReleaseLink::Torrent(url)) = choose(&it, &feed(), Some(&key)) else {
            panic!("expected a torrent link");
        };
        assert!(url.expose().contains("FICTIONAL-key%2B1"));
        for printed in [format!("{url:?}"), url.shown().to_owned()] {
            assert!(!printed.contains("FICTIONAL"), "{printed}");
        }
    }

    #[test]
    fn counts_add_up() {
        let mut c = DropCounts::default();
        c.add(DropReason::Scheme);
        c.add(DropReason::Scheme);
        c.add(DropReason::LocalHost);
        assert_eq!(c.get(DropReason::Scheme), 2);
        assert_eq!(c.total(), 3);
        assert_eq!(
            c.iter().collect::<Vec<_>>(),
            [(DropReason::Scheme, 2), (DropReason::LocalHost, 1)]
        );
    }
}
