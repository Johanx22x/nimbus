// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Read-only views of the rest of a work's page, beyond
//! [`crate::MediaDetails`]: the facts and tags of its side panel, related
//! works, recommendations, the trailer, the cast and crew, and the list of
//! episodes. Every adapter maps its API to these types; none of them
//! carries anything social (reviews, threads, activity or user stats).

use crate::{ImageUrl, MediaCard, ResultPage, catalog::SeasonYear};

/// What a work was adapted from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum SourceMaterial {
    /// Made for this release.
    Original,
    /// A comic.
    Manga,
    /// A light novel.
    LightNovel,
    /// A visual novel.
    VisualNovel,
    /// A video game.
    VideoGame,
    /// A novel.
    Novel,
    /// A self-published work.
    Doujinshi,
    /// An animated work.
    Anime,
    /// A novel published online.
    WebNovel,
    /// A live action work.
    LiveAction,
    /// A game that is not a video game.
    Game,
    /// A comic that is not a manga.
    Comic,
    /// A project across several media.
    MultimediaProject,
    /// A picture book.
    PictureBook,
    /// Anything else.
    Other,
}

/// What a ranking counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum RankKind {
    /// Best scored.
    Rated,
    /// Most popular.
    Popular,
}

/// Over which works a ranking runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum RankScope {
    /// Every work.
    AllTime,
    /// The works of one year.
    Year(u16),
    /// The works of one season.
    Season(SeasonYear),
}

/// A place in one of the tracker's rankings, such as "#75 highest rated
/// all time".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Ranking {
    /// The place, from 1.
    pub rank: u32,
    /// What it counts.
    pub kind: RankKind,
    /// Over which works.
    pub scope: RankScope,
}

/// A descriptive tag, with how well it fits the work.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct WorkTag {
    /// Its name.
    pub name: String,
    /// How well it fits, 0 to 100.
    pub percent: u8,
    /// It gives away something of the story: hidden until asked for.
    pub spoiler: bool,
}

/// How a related work relates to this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Relation {
    /// An adaptation of this work.
    Adaptation,
    /// It comes before.
    Prequel,
    /// It comes after.
    Sequel,
    /// The work this one belongs to.
    Parent,
    /// A side story.
    SideStory,
    /// Shares characters.
    Character,
    /// A summary.
    Summary,
    /// Another version of the same story.
    Alternative,
    /// A spin-off.
    SpinOff,
    /// What this work was adapted from.
    Source,
    /// A compilation of this work.
    Compilation,
    /// Contained in this work.
    Contains,
    /// Anything else.
    Other,
}

/// A work related to this one.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RelatedWork {
    /// How it relates.
    pub relation: Relation,
    /// What its card shows.
    pub card: MediaCard,
}

/// A trailer, on one of the video hosts the adapter knows.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Trailer {
    /// The page that plays it, for the browser: always `https`, on a
    /// host the adapter lists, with an id of plain characters.
    pub url: String,
    /// A still of it, if it passes the image checks.
    pub thumbnail: Option<ImageUrl>,
}

/// The facts, tags and links of a work's page.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkFacts {
    /// Minutes per episode (anime).
    pub duration: Option<u32>,
    /// What it was adapted from.
    pub source: Option<SourceMaterial>,
    /// Mean score of the tracker's users, 0 to 100.
    pub mean_score: Option<u8>,
    /// How many users have it in a list.
    pub popularity: Option<u32>,
    /// How many users marked it as a favourite.
    pub favourites: Option<u32>,
    /// The studios that made it.
    pub studios: Vec<crate::Studio>,
    /// The other companies behind it.
    pub producers: Vec<crate::Studio>,
    /// Its places in the tracker's rankings, best first.
    pub rankings: Vec<Ranking>,
    /// Its tags, best fitting first.
    pub tags: Vec<WorkTag>,
    /// Works related to it.
    pub related: Vec<RelatedWork>,
    /// Works the tracker's users recommend after it, best first.
    pub recommendations: Vec<MediaCard>,
    /// Its trailer.
    pub trailer: Option<Trailer>,
}

/// A character's or a person's name and picture.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Person {
    /// The tracker's id.
    pub id: u64,
    /// The name, as the tracker writes it in full.
    pub name: String,
    /// The name in its own script, when the tracker has it.
    pub native: Option<String>,
    /// A portrait.
    pub image: Option<ImageUrl>,
}

/// How big a character's part is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum CharacterRole {
    /// A main character.
    Main,
    /// A supporting character.
    Supporting,
    /// A background character.
    Background,
}

/// Who voices a character.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct VoiceCredit {
    /// The actor.
    pub actor: Person,
    /// The language of the performance, as the tracker names it.
    pub language: Option<String>,
}

/// A character of a work.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct CharacterCredit {
    /// The character.
    pub character: Person,
    /// How big the part is, if known.
    pub role: Option<CharacterRole>,
    /// The first voice actor listed (anime only).
    pub voice: Option<VoiceCredit>,
}

/// A member of a work's staff.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct StaffCredit {
    /// The person.
    pub person: Person,
    /// What they did, as the tracker writes it ("Director").
    pub role: Option<String>,
}

/// One page of a work's characters or staff.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Credits<T> {
    /// The page.
    pub page: ResultPage<T>,
    /// How many there are in all, when the tracker says.
    pub total: Option<u32>,
}

/// One episode of a work, as far as the tracker knows it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct EpisodeInfo {
    /// Its number, from 1.
    pub number: u32,
    /// Its title, when the tracker has one.
    pub title: Option<String>,
    /// When it aired or airs, in seconds since the Unix epoch (UTC).
    pub airing_at: Option<u64>,
}
