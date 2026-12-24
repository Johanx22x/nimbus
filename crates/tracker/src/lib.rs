// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Tracker trait and its adapters: login, lists, metadata and progress sync.
//!
//! - [`Tracker`] is what the app talks to; every adapter maps its API to
//!   the types in [`model`]. Calls block: run them off the UI thread.
//! - [`login`] holds the login flow pieces of ADR 0006, as functions; the
//!   app owns the window, the URI scheme and the handoff.
//! - [`secret`] keeps the token in the Secret Service, or in memory only
//!   when there is none, and says which.
//! - [`sync`] decides, without I/O, what to push and what to pull.
//! - [`limiter`] paces requests by the server's rate-limit headers.
//! - [`catalog`] holds the read-only views: a work's page, search,
//!   Discover and the airing schedule. Their image URLs are checked
//!   [`image::ImageUrl`]s, and their text is plain ([`text`]).
//! - [`details`] holds the rest of a work's page: facts, tags, related
//!   works, cast, staff and episodes.
//! - [`chain`] builds an anime's season chain, to map absolute episode
//!   numbers onto the right season's entry.
//!
//! Security baseline (docs/process.md): tokens live only in
//! [`AccessToken`]; HTTP is HTTPS-only, never follows redirects, and has
//! bounded bodies and timeouts.

pub mod anilist;
pub mod backup;
pub mod catalog;
pub mod chain;
pub mod details;
pub mod editor;
mod error;
#[cfg(any(test, feature = "test-support"))]
pub mod fake;
mod http;
pub mod image;
pub mod limiter;
pub mod login;
pub mod model;
pub mod secret;
pub mod sync;
#[cfg(test)]
mod test_server;
pub mod text;
pub mod token;

pub use catalog::{
    AdultContent, AiringEpisode, AiringQuery, AiringScope, BrowseQuery, CountRange, Country,
    DiscoverFilters, DiscoverList, DiscoverSort, Genre, MediaCard, MediaDetails, MediaFormat,
    NextAiring, PageRequest, ReleaseStatus, ResultPage, SearchQuery, Season, SeasonYear, Studio,
    StudioId, Tag, TimeRange, TitleOrder,
};
pub use chain::{ChainEntry, ChainNode, ChainWork, SeasonChain};
pub use details::{
    CharacterCredit, CharacterRole, Credits, EpisodeInfo, Person, RankKind, RankScope, Ranking,
    RelatedWork, Relation, SourceMaterial, StaffCredit, Trailer, VoiceCredit, WorkFacts, WorkTag,
};
pub use editor::{ListOp, PlannedMutation};
pub use error::{Error, UnexpectedChange};
pub use image::{CoverImages, ImageUrl, Rgb};
pub use model::{
    Capabilities, EntryDetails, EntryId, EntryUpdate, EntryWrite, Favourite, FormatScore,
    ListEntry, ListOptions, ListStatus, MAX_LIST_NAME, Media, MediaKind, PartialDate, Progress,
    RemoteId, Score, ScoreFormat, Title, TitleForm, TitleLanguage, UserId, Viewer, same_list_name,
    valid_list_name,
};
pub use token::AccessToken;

/// Id of the adapter [`default_client`] returns, e.g. for its secret
/// store entry, so the app needs no adapter's name.
pub const DEFAULT_ID: &str = anilist::ID;

/// The hosts the image URLs of the [`default_client`] adapter may point
/// to, for an image fetcher's allowlist, so the app needs no adapter's
/// name.
pub const DEFAULT_IMAGE_HOSTS: &[&str] = anilist::catalog::IMAGE_HOSTS;

/// Most works one [`Tracker::media_versions`] call asks about.
pub const MAX_VERSION_IDS: u8 = 50;

/// The adapter the app uses, with its registered client ids read from
/// the environment (ADR 0006).
#[must_use]
pub fn default_client() -> std::sync::Arc<dyn Tracker> {
    std::sync::Arc::new(anilist::Client::new(anilist::ClientIds::from_env()))
}

/// Which registered client a login goes through (ADR 0006, fallback).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginFlow {
    /// The client whose redirect is the app's URI scheme.
    Redirect,
    /// The client whose redirect is the tracker's PIN page, for the
    /// copy-and-paste fallback.
    Pin,
}

/// A list tracker. Each adapter implements this; the rest of the app never
/// names a tracker.
///
/// Every call blocks until the response arrives, waiting for the rate
/// limiter first. Run them on a background thread.
pub trait Tracker: Send + Sync {
    /// Stable machine id of the adapter, e.g. for the secret store entry.
    fn id(&self) -> &'static str;

    /// The tracker's name, for the UI.
    fn display_name(&self) -> &'static str;

    /// The URL to open in the browser to log in, carrying `state` from
    /// [`login::PendingLogin::state`]. `None` when no client is configured
    /// for `flow`.
    fn authorize_url(&self, flow: LoginFlow, state: &str) -> Option<String>;

    /// Who the token belongs to. Also the check a new token passes before
    /// it is saved.
    ///
    /// # Errors
    ///
    /// [`Error::Unauthorized`] when the token is not (or no longer) valid.
    fn viewer(&self, token: &AccessToken) -> Result<Viewer, Error>;

    /// The user's whole list of one kind.
    ///
    /// # Errors
    ///
    /// See [`Error`].
    fn list(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
    ) -> Result<Vec<ListEntry>, Error>;

    /// One work's details.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] when there is no such work.
    fn media(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
    ) -> Result<Media, Error>;

    /// Works whose title matches `title`, best match first, for linking a
    /// local work to a remote id.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an empty or overlong title; see [`Error`].
    fn search(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        title: &str,
    ) -> Result<Vec<Media>, Error>;

    /// Changes progress and status of one entry, creating it if needed.
    /// Returns the entry as the tracker now has it.
    ///
    /// # Errors
    ///
    /// See [`Error`].
    fn update_entry(&self, token: &AccessToken, update: &EntryUpdate) -> Result<ListEntry, Error>;

    /// Everything a work's page shows. With a token, it includes the
    /// user's own entry.
    ///
    /// # Errors
    ///
    /// - [`Error::NotFound`] when there is no such work.
    /// - [`Error::AdultHidden`] when `adult` excludes it, or the tracker
    ///   does not say whether it is adult.
    /// - [`Error::Unsupported`] when the adapter has no catalogue reads.
    fn media_details(
        &self,
        _token: Option<&AccessToken>,
        _kind: MediaKind,
        _id: RemoteId,
        _adult: AdultContent,
    ) -> Result<MediaDetails, Error> {
        Err(Error::Unsupported("work details"))
    }

    /// One page of a text search, best match first.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an empty or overlong text or a bad page; see
    /// [`Error`].
    fn search_page(
        &self,
        _token: Option<&AccessToken>,
        _query: &SearchQuery,
    ) -> Result<ResultPage<MediaCard>, Error> {
        Err(Error::Unsupported("search"))
    }

    /// One page of a Discover list.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for filters that do not fit together or a bad
    /// page; see [`Error`].
    fn browse(
        &self,
        _token: Option<&AccessToken>,
        _query: &BrowseQuery,
    ) -> Result<ResultPage<MediaCard>, Error> {
        Err(Error::Unsupported("Discover"))
    }

    /// One page of the works of a studio, by id, most popular first:
    /// what [`DiscoverFilters::ids`] narrows a list to. The same work may
    /// come back on more than one page.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] for no such studio, [`Error::Invalid`] for a
    /// bad page; see [`Error`].
    fn studio_media(
        &self,
        _token: Option<&AccessToken>,
        _studio: StudioId,
        _page: PageRequest,
    ) -> Result<ResultPage<RemoteId>, Error> {
        Err(Error::Unsupported("a studio's works"))
    }

    /// The genres [`DiscoverFilters::genres`] accepts, each name once.
    ///
    /// # Errors
    ///
    /// See [`Error`].
    fn genres(&self) -> Result<Vec<Genre>, Error> {
        Err(Error::Unsupported("genres"))
    }

    /// The tags [`DiscoverFilters::tags`] accepts, each name once, adult
    /// ones included and marked: the caller leaves them out under its
    /// policy.
    ///
    /// # Errors
    ///
    /// See [`Error`].
    fn tags(&self) -> Result<Vec<Tag>, Error> {
        Err(Error::Unsupported("tags"))
    }

    /// One page of the episodes airing in a time range, earliest first.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an empty or out-of-range time range or a bad
    /// page; see [`Error`].
    fn airing(
        &self,
        _token: Option<&AccessToken>,
        _query: &AiringQuery,
    ) -> Result<ResultPage<AiringEpisode>, Error> {
        Err(Error::Unsupported("the airing schedule"))
    }

    /// The facts, tags, related works, recommendations and trailer of a
    /// work's page. Related and recommended works that `adult` excludes
    /// are left out, and so are adult tags.
    ///
    /// # Errors
    ///
    /// As [`Tracker::media_details`].
    fn media_facts(
        &self,
        _token: Option<&AccessToken>,
        _kind: MediaKind,
        _id: RemoteId,
        _adult: AdultContent,
    ) -> Result<WorkFacts, Error> {
        Err(Error::Unsupported("work facts"))
    }

    /// One page of a work's characters, main ones first, each with the
    /// first Japanese voice actor listed. Call it for a work whose page
    /// [`Tracker::media_details`] allowed.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a bad page; see [`Error`].
    fn characters(
        &self,
        _token: Option<&AccessToken>,
        _kind: MediaKind,
        _id: RemoteId,
        _page: PageRequest,
    ) -> Result<Credits<CharacterCredit>, Error> {
        Err(Error::Unsupported("characters"))
    }

    /// One page of a work's staff, most relevant first. Call it for a
    /// work whose page [`Tracker::media_details`] allowed.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a bad page; see [`Error`].
    fn staff(
        &self,
        _token: Option<&AccessToken>,
        _kind: MediaKind,
        _id: RemoteId,
        _page: PageRequest,
    ) -> Result<Credits<StaffCredit>, Error> {
        Err(Error::Unsupported("staff"))
    }

    /// What the tracker knows of an anime's episodes, by number: titles
    /// and airing times. Episodes it knows nothing of are left out.
    ///
    /// # Errors
    ///
    /// See [`Error`].
    fn episodes(
        &self,
        _token: Option<&AccessToken>,
        _id: RemoteId,
    ) -> Result<Vec<EpisodeInfo>, Error> {
        Err(Error::Unsupported("episodes"))
    }

    /// The season chain of an anime: its seasons in order by prequel and
    /// sequel, with their episode counts and the films and specials
    /// around them, built by the rules of [`chain`], adult works left out
    /// unless `adult` allows them. At most [`chain::MAX_CHAIN_READS`]
    /// requests; an adapter may keep what it read for the session, so
    /// asking again for any work of the same chain is cheap, but filters
    /// it again for each call.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] when there is no such anime, or it is left out
    /// as adult; see [`Error`].
    fn season_chain(
        &self,
        _token: Option<&AccessToken>,
        _id: RemoteId,
        _adult: AdultContent,
    ) -> Result<SeasonChain, Error> {
        Err(Error::Unsupported("season chains"))
    }

    /// When the tracker last changed each of `ids` (works of `kind`), in
    /// seconds since the Unix epoch, as [`MediaDetails::updated_at`]
    /// says: one request for up to [`MAX_VERSION_IDS`] works, to tell
    /// which pages kept from an earlier read changed without reading
    /// each again. A work the tracker does not know, or does not date,
    /// is left out of the answer.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for more than [`MAX_VERSION_IDS`] works; see
    /// [`Error`].
    fn media_versions(
        &self,
        _token: Option<&AccessToken>,
        _kind: MediaKind,
        _ids: &[RemoteId],
    ) -> Result<Vec<(RemoteId, u64)>, Error> {
        Err(Error::Unsupported("work versions"))
    }

    /// What this adapter supports beyond the calls above. The calls below
    /// return [`Error::Unsupported`] when their capability is off.
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    /// The hosts this adapter's image addresses may point to, for
    /// [`ImageUrl::parse`] when an address kept earlier is read back.
    /// None by default: an address that cannot be checked is dropped.
    fn image_hosts(&self) -> &'static [&'static str] {
        &[]
    }

    /// One entry of the user's list, read fresh; `None` if the work is not
    /// in the list.
    ///
    /// # Errors
    ///
    /// See [`Error`].
    fn entry(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
        media: RemoteId,
    ) -> Result<Option<ListEntry>, Error>;

    /// Removes a work from the user's list. `Ok(false)` if it was not
    /// there.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] without [`Capabilities::remove_entries`],
    /// or when the entry holds something a backup cannot restore (the
    /// adapter says what).
    fn remove_entry(
        &self,
        _token: &AccessToken,
        _user: UserId,
        _kind: MediaKind,
        _media: RemoteId,
    ) -> Result<bool, Error> {
        Err(Error::Unsupported("removing entries"))
    }

    /// The account's score format and list names, read fresh, in one
    /// request where the tracker allows. The default asks
    /// [`Tracker::custom_lists`] for each kind and knows no format.
    ///
    /// # Errors
    ///
    /// See [`Error`].
    fn list_options(&self, token: &AccessToken) -> Result<ListOptions, Error> {
        let mut out = ListOptions::default();
        if self.capabilities().custom_lists {
            for kind in [MediaKind::Anime, MediaKind::Manga] {
                out.custom_lists
                    .insert(kind, self.custom_lists(token, kind)?);
            }
        }
        Ok(out)
    }

    /// Writes the fields `write` sets on one entry, creating it if
    /// needed, and returns the entry as the tracker now has it. Never
    /// creates a custom list: a name that is not one of the user's lists
    /// is refused.
    ///
    /// # Errors
    ///
    /// - [`Error::Invalid`] for a write that sets nothing, or a value the
    ///   tracker cannot take.
    /// - [`Error::NotFound`] for a list name that is not the user's.
    /// - [`Error::Unsupported`] without [`Capabilities::edit_entries`].
    fn save_entry(&self, _token: &AccessToken, _write: &EntryWrite) -> Result<ListEntry, Error> {
        Err(Error::Unsupported("editing entries"))
    }

    /// Whether a work is one of the user's favourites, read fresh.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] for no such work; [`Error::Unsupported`]
    /// without [`Capabilities::favourites`].
    fn favourite(
        &self,
        _token: &AccessToken,
        _kind: MediaKind,
        _media: RemoteId,
    ) -> Result<Favourite, Error> {
        Err(Error::Unsupported("favourites"))
    }

    /// Makes a work one of the user's favourites, or not, and returns the
    /// state after. Idempotent: the state is read first and changed only
    /// when it differs, and read again after, so asking twice changes it
    /// once. A change made elsewhere at the same moment can leave the
    /// state read after other than `on`: the caller tries again later.
    ///
    /// # Errors
    ///
    /// - [`Error::Conflict`] when the tracker blocks it.
    /// - [`Error::Unsupported`] without [`Capabilities::favourites`].
    fn set_favourite(
        &self,
        _token: &AccessToken,
        _kind: MediaKind,
        _media: RemoteId,
        _on: bool,
    ) -> Result<Favourite, Error> {
        Err(Error::Unsupported("favourites"))
    }

    /// The names of the user's own lists of one kind, read fresh.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] without [`Capabilities::custom_lists`].
    fn custom_lists(&self, _token: &AccessToken, _kind: MediaKind) -> Result<Vec<String>, Error> {
        Err(Error::Unsupported("custom lists"))
    }

    /// Creates a custom list. Returns the names as the tracker now has
    /// them. Use [`editor::ListEditor`], which backs up first.
    ///
    /// # Errors
    ///
    /// - [`Error::Invalid`] for a name [`valid_list_name`] refuses.
    /// - [`Error::Conflict`] when a list of that name exists, in any case.
    /// - [`Error::NameAltered`] when the tracker stored another name.
    /// - [`Error::UnexpectedChange`] when the write changed anything else.
    fn create_custom_list(
        &self,
        _token: &AccessToken,
        _kind: MediaKind,
        _name: &str,
    ) -> Result<Vec<String>, Error> {
        Err(Error::Unsupported("custom lists"))
    }

    /// Renames a custom list, keeping its entries. May take one request
    /// per entry. Returns the names as the tracker now has them.
    ///
    /// Names are compared without regard to case, because the tracker's
    /// case rules are not known: `to` may not match any other list in any
    /// case, and a rename that changes only the case is refused.
    ///
    /// A rename that stopped on an error leaves both lists; call again
    /// with `resume` set to finish it. Without `resume`, an existing `to`
    /// is a collision, never a merge.
    ///
    /// # Errors
    ///
    /// - [`Error::Conflict`] when a list named `to` (in any case) already
    ///   exists and `resume` is not set, or when resuming finds only a
    ///   list whose name differs from `to` in case.
    /// - [`Error::Invalid`] when `to` is not a valid name, or the rename
    ///   only changes case.
    /// - [`Error::NotFound`] when neither name exists.
    fn rename_custom_list(
        &self,
        _token: &AccessToken,
        _user: UserId,
        _kind: MediaKind,
        _from: &str,
        _to: &str,
        _resume: bool,
    ) -> Result<Vec<String>, Error> {
        Err(Error::Unsupported("custom lists"))
    }

    /// Deletes a custom list; its entries stay in the user's list.
    /// `Ok(false)` if there was no such list.
    ///
    /// # Errors
    ///
    /// - [`Error::Conflict`] when another list has the same name in
    ///   another case.
    /// - [`Error::UnexpectedChange`] when the delete changed anything but
    ///   that list and the entries' membership of it.
    fn delete_custom_list(
        &self,
        _token: &AccessToken,
        _user: UserId,
        _kind: MediaKind,
        _name: &str,
    ) -> Result<bool, Error> {
        Err(Error::Unsupported("custom lists"))
    }

    /// Sets the custom lists a work is in, replacing its earlier set. A
    /// work not yet in the user's list is added as planned.
    ///
    /// # Errors
    ///
    /// - [`Error::Invalid`] for a name [`valid_list_name`] refuses, or two
    ///   names that differ only in case.
    /// - [`Error::NotFound`] for a name that is not one of the user's
    ///   lists.
    /// - [`Error::UnexpectedChange`] when the save changed anything else.
    fn set_entry_lists(
        &self,
        _token: &AccessToken,
        _user: UserId,
        _kind: MediaKind,
        _media: RemoteId,
        _lists: &[String],
    ) -> Result<ListEntry, Error> {
        Err(Error::Unsupported("custom lists"))
    }

    /// The user's list settings as the tracker holds them, in the
    /// adapter's own shape, for backups and for showing the user.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] without [`Capabilities::custom_lists`].
    fn list_settings(&self, _token: &AccessToken) -> Result<serde_json::Value, Error> {
        Err(Error::Unsupported("custom lists"))
    }

    /// Runs the reads and the planning of `op` and returns the exact
    /// mutations it would send, with their variables, sending nothing.
    /// The token is never part of the result.
    ///
    /// # Errors
    ///
    /// The errors of `op` that are found before writing, e.g.
    /// [`Error::Conflict`] or [`Error::Invalid`].
    fn dry_run(
        &self,
        _token: &AccessToken,
        _user: UserId,
        _op: &ListOp,
    ) -> Result<Vec<PlannedMutation>, Error> {
        Err(Error::Unsupported("custom lists"))
    }
}

#[cfg(test)]
mod default_tests {
    use super::*;

    #[test]
    fn the_default_client_has_the_default_id() {
        assert_eq!(default_client().id(), DEFAULT_ID);
    }
}
