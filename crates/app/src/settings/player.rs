// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings → Player, saved as `[player]` (M3 plan, "Configuration"):
//! which mpv, how it runs, where video plays, the languages, when an episode counts as
//! watched, and how one-click Play picks a release (ADR 0030).
//!
//! As everywhere in the file, a value a hand edit broke, or one a newer
//! build wrote that this one does not know, reads as its default and
//! never makes the file unreadable. A language list keeps the languages
//! it knows, in order, each once.

use std::path::{Path, PathBuf};

use domain::{episode::WatchedThreshold, product};
use parser::{
    anime::Resolution,
    languages::{self, Lang, Variant},
    release::Language,
};
use serde::{Deserialize, Serialize};

use super::{Lenient, Stored, lenient_off, lenient_on};
use crate::feeds::find::anime::play::{DEFAULT_MIN_SEEDERS, PlayPrefs};
use crate::ui::video_controls::MAX_VOLUME;

/// The most seeders "Minimum seeders" takes: more than any swarm needs,
/// so a typo cannot make Play never pick.
pub const MAX_MIN_SEEDERS: u32 = 9_999;

/// The languages the lists offer, in the order the Add menu shows them:
/// each one a tag can say ([`lang_tag`]). Spanish comes three ways, as
/// release names say it (the design's "ES", "ES Castellano",
/// "ES Latino").
pub const LANGUAGES: [Lang; 12] = [
    Lang::plain(Language::English),
    Lang::plain(Language::Japanese),
    Lang::plain(Language::Spanish),
    Lang::with(Language::Spanish, Variant::Castellano),
    Lang::with(Language::Spanish, Variant::Latino),
    Lang::plain(Language::Portuguese),
    Lang::with(Language::Portuguese, Variant::Brazilian),
    Lang::plain(Language::French),
    Lang::plain(Language::German),
    Lang::plain(Language::Italian),
    Lang::plain(Language::Chinese),
    Lang::plain(Language::Korean),
];

/// The audio languages when none are saved: the original audio.
pub const DEFAULT_AUDIO: [Lang; 1] = [Lang::plain(Language::Japanese)];

/// The qualities Settings → Player offers, best first.
pub const QUALITIES: [Resolution; 3] = [Resolution::P2160, Resolution::P1080, Resolution::P720];

/// Where video plays (ADR 0034), saved as `player.video`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VideoPlace {
    /// Inside Nimbus's window, drawn by the sandboxed helper; saved as
    /// `"in-window"`.
    InWindow,
    /// mpv in a window of its own (the M3 player); saved as
    /// `"separate"`.
    Separate,
}

/// The player's settings, saved as `[player]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches, saved under the plan's keys"
)]
pub struct PlayerSettings {
    /// The mpv binary chosen, absolute; `None` (or a relative path) looks
    /// for `mpv` on `PATH` each time.
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_path"
    )]
    pub mpv: Option<PathBuf>,
    /// Hardware decoding where mpv knows it to be safe.
    #[serde(deserialize_with = "lenient_on")]
    pub hwdec: bool,
    /// "Use my mpv configuration": `mpv.conf` and `input.conf` only
    /// (ADR 0022, Q5).
    #[serde(deserialize_with = "lenient_off")]
    pub own_config: bool,
    /// Where video plays; `None` until the user chooses, and the in-window
    /// player is used then whenever it is available. A value this build
    /// does not know reads as `None`.
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_video"
    )]
    pub video: Option<VideoPlace>,
    /// Where mpv's screenshot key saves, absolute; `None` (or a relative
    /// path) means `~/Pictures/<product>`.
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_path"
    )]
    pub screenshots: Option<PathBuf>,
    /// Subtitle languages, most wanted first: they rank releases for
    /// Play and pick the subtitle track. `None` until the user changes
    /// them: they then follow the UI language
    /// ([`PlayPrefs::for_ui_language`]). An empty list is no preference.
    #[serde(skip_serializing_if = "Option::is_none", with = "lang_list")]
    pub subtitle_languages: Option<Vec<Lang>>,
    /// Audio languages, most wanted first; `None` for [`DEFAULT_AUDIO`].
    #[serde(skip_serializing_if = "Option::is_none", with = "lang_list")]
    pub audio_languages: Option<Vec<Lang>>,
    /// Subtitles show by default.
    #[serde(deserialize_with = "lenient_on")]
    pub subtitles: bool,
    /// The share of an episode that counts as watched (ADR 0024), saved
    /// as a fraction from 0.5 to 1.0.
    #[serde(with = "watched_at")]
    pub watched_at: WatchedThreshold,
    /// The next episode plays after a countdown (Q9).
    #[serde(deserialize_with = "lenient_on")]
    pub auto_next: bool,
    /// The resolution Play prefers, saved as `1080p`.
    #[serde(with = "quality")]
    pub quality: Resolution,
    /// The fewest seeders a release Play picks on its own has; held to
    /// [`MAX_MIN_SEEDERS`].
    #[serde(deserialize_with = "lenient_seeders")]
    pub min_seeders: u32,
    /// "Always let me choose": Play always opens the release list.
    #[serde(deserialize_with = "lenient_off")]
    pub always_choose: bool,
    /// The volume last set in the Now playing bar, 0 to
    /// [`MAX_VOLUME`]; `None` until it is, for mpv's own. Each file
    /// starts at it.
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_volume"
    )]
    pub volume: Option<u8>,
}

impl Default for PlayerSettings {
    fn default() -> Self {
        let prefs = PlayPrefs::default();
        Self {
            mpv: None,
            hwdec: true,
            own_config: false,
            video: None,
            screenshots: None,
            subtitle_languages: None,
            audio_languages: None,
            subtitles: true,
            watched_at: WatchedThreshold::DEFAULT,
            auto_next: true,
            quality: prefs.quality,
            min_seeders: prefs.min_seeders,
            always_choose: prefs.always_choose,
            volume: None,
        }
    }
}

impl PlayerSettings {
    /// The mpv binary to check and start: the chosen one if absolute,
    /// else `None`, to look on `PATH`.
    #[must_use]
    pub fn mpv_path(&self) -> Option<&Path> {
        self.mpv.as_deref().filter(|p| p.is_absolute())
    }

    /// Where screenshots go: the chosen folder if mpv can take it
    /// ([`mpv_takes_folder`]), else `~/Pictures/<product>`, or `None`
    /// without a home directory.
    #[must_use]
    pub fn screenshot_folder(&self) -> Option<PathBuf> {
        match &self.screenshots {
            Some(path) if mpv_takes_folder(path) => Some(path.clone()),
            _ => directories::UserDirs::new().map(|dirs| {
                dirs.picture_dir()
                    .map_or_else(|| dirs.home_dir().join("Pictures"), Path::to_path_buf)
                    .join(product::NAME)
            }),
        }
    }

    /// The subtitle languages in force for a UI in `ui_language`: the
    /// saved ones, else the UI language's defaults.
    #[must_use]
    pub fn subtitle_languages(&self, ui_language: &str) -> Vec<Lang> {
        self.subtitle_languages
            .clone()
            .unwrap_or_else(|| PlayPrefs::for_ui_language(ui_language).subtitles)
    }

    /// The audio languages in force.
    #[must_use]
    pub fn audio_languages(&self) -> Vec<Lang> {
        self.audio_languages
            .clone()
            .unwrap_or_else(|| DEFAULT_AUDIO.to_vec())
    }

    /// What playback takes from these settings for a UI in
    /// `ui_language`: the watched share, the next episode, and the
    /// languages a work with no saved track choice starts in.
    #[must_use]
    pub fn play_settings(&self, ui_language: &str) -> crate::services::playback::PlaySettings {
        crate::services::playback::PlaySettings {
            watched_at: self.watched_at,
            auto_next: self.auto_next,
            audio: self.audio_languages(),
            subtitles: self.subtitle_languages(ui_language),
            subtitles_on: self.subtitles,
            keeps: crate::settings::PlayKeeps::default(),
        }
    }

    /// How Play picks a release ([`crate::feeds::find::anime::play::pick_for_play`])
    /// for a UI in `ui_language`.
    #[must_use]
    pub fn play_prefs(&self, ui_language: &str) -> PlayPrefs {
        PlayPrefs {
            subtitles: self.subtitle_languages(ui_language),
            quality: self.quality,
            min_seeders: self.min_seeders.min(MAX_MIN_SEEDERS),
            always_choose: self.always_choose,
        }
    }
}

/// The longest folder path mpv is started with (`player::process`).
const MAX_FOLDER_BYTES: usize = 1024;

/// Whether mpv can be started with `path` as a folder: absolute, UTF-8,
/// no control characters and at most 1024 bytes, as `player::process`
/// checks before it starts mpv. A folder it refuses would make every
/// Play fail.
#[must_use]
pub fn mpv_takes_folder(path: &Path) -> bool {
    path.is_absolute()
        && path
            .to_str()
            .is_some_and(|s| s.len() <= MAX_FOLDER_BYTES && !s.chars().any(char::is_control))
}

/// The tag a language is saved as, as release and track names write it
/// (`en`, `es-419`, `pt-BR`), which [`languages::from_tag`] reads back;
/// `None` for one with no tag (untranslated raws, or a variant of
/// another language).
#[must_use]
pub fn lang_tag(lang: Lang) -> Option<&'static str> {
    Some(match (lang.language, lang.variant) {
        (Language::English, None) => "en",
        (Language::Japanese, None) => "ja",
        (Language::Spanish, None) => "es",
        (Language::Spanish, Some(Variant::Castellano)) => "es-ES",
        (Language::Spanish, Some(Variant::Latino)) => "es-419",
        (Language::Portuguese, None) => "pt",
        (Language::Portuguese, Some(Variant::Brazilian)) => "pt-BR",
        (Language::French, None) => "fr",
        (Language::German, None) => "de",
        (Language::Italian, None) => "it",
        (Language::Chinese, None) => "zh",
        (Language::Korean, None) => "ko",
        _ => return None,
    })
}

/// A change to a language list (Settings → Player's ordered chips).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LangEdit {
    /// Adds a language at the end, unless it is there.
    Add(Lang),
    /// Takes away the language at this place.
    Remove(usize),
    /// Moves the language at this place one place earlier.
    Earlier(usize),
}

/// `list` after `edit`; an edit that points past the list, or moves the
/// first one earlier, changes nothing.
#[must_use]
pub fn edit_langs(list: &[Lang], edit: LangEdit) -> Vec<Lang> {
    let mut out = list.to_vec();
    match edit {
        LangEdit::Add(lang) => {
            if !out.contains(&lang) {
                out.push(lang);
            }
        }
        LangEdit::Remove(ix) => {
            if ix < out.len() {
                out.remove(ix);
            }
        }
        LangEdit::Earlier(ix) => {
            if ix > 0 && ix < out.len() {
                out.swap(ix - 1, ix);
            }
        }
    }
    out
}

/// The offered languages `list` does not hold yet, in [`LANGUAGES`]
/// order: what Add lists.
#[must_use]
pub fn addable(list: &[Lang]) -> Vec<Lang> {
    LANGUAGES
        .into_iter()
        .filter(|lang| !list.contains(lang))
        .collect()
}

/// The languages of `tags` this build knows, in order, each once.
fn known_langs<'a>(tags: impl IntoIterator<Item = &'a str>) -> Vec<Lang> {
    let mut out: Vec<Lang> = Vec::new();
    for lang in tags.into_iter().filter_map(languages::from_tag) {
        if lang_tag(lang).is_some() && !out.contains(&lang) {
            out.push(lang);
        }
    }
    out
}

/// A path; one that is not text reads as none.
fn lenient_path<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<PathBuf>, D::Error> {
    Ok(Lenient::<PathBuf>::deserialize(d)?.0)
}

/// Where video plays; anything but a known place reads as none chosen.
fn lenient_video<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<VideoPlace>, D::Error> {
    Ok(Lenient::<VideoPlace>::deserialize(d)?.0)
}

/// A volume, held to [`MAX_VOLUME`]; anything that is not a number
/// reads as none saved.
fn lenient_volume<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
    Ok(match Stored::deserialize(d)? {
        Stored::Number(n) if n.is_finite() => {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "clamped to the range first"
            )]
            let volume = n.clamp(0.0, f64::from(MAX_VOLUME)).round() as u8;
            Some(volume)
        }
        _ => None,
    })
}

/// A seeder count, held to [`MAX_MIN_SEEDERS`]; a negative number or
/// anything that is not a number reads as the default.
fn lenient_seeders<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    Ok(match Stored::deserialize(d)? {
        Stored::Number(n) if n.is_finite() && n >= 0.0 => {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "clamped to the range first"
            )]
            let count = n.min(f64::from(MAX_MIN_SEEDERS)).round() as u32;
            count
        }
        _ => DEFAULT_MIN_SEEDERS,
    })
}

mod lang_list {
    use parser::languages::Lang;
    use serde::{Deserialize as _, Deserializer, Serializer, ser::SerializeSeq as _};

    use super::{Lenient, known_langs, lang_tag};

    #[allow(clippy::ref_option, reason = "serde's signature")]
    pub fn serialize<S: Serializer>(v: &Option<Vec<Lang>>, s: S) -> Result<S::Ok, S::Error> {
        let tags: Vec<&str> = v
            .iter()
            .flatten()
            .filter_map(|&lang| lang_tag(lang))
            .collect();
        let mut seq = s.serialize_seq(Some(tags.len()))?;
        for tag in tags {
            seq.serialize_element(tag)?;
        }
        seq.end()
    }

    /// A list of tags; one that is not a list of text reads as none
    /// saved, and tags this build does not know are left out. A list
    /// with none it knows reads as none saved too, so the defaults
    /// apply; only a list saved empty is "no preference".
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<Lang>>, D::Error> {
        Ok(Lenient::<Vec<Lenient<String>>>::deserialize(d)?
            .0
            .and_then(|tags| {
                let known = known_langs(tags.iter().filter_map(|t| t.0.as_deref()));
                (tags.is_empty() || !known.is_empty()).then_some(known)
            }))
    }
}

mod watched_at {
    use domain::episode::WatchedThreshold;
    use serde::{Deserialize as _, Deserializer, Serializer};

    use super::Stored;

    #[allow(clippy::trivially_copy_pass_by_ref, reason = "serde's signature")]
    pub fn serialize<S: Serializer>(v: &WatchedThreshold, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(v.get())
    }

    /// A fraction, held to 0.5–1.0; anything that is not a number reads
    /// as the default.
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<WatchedThreshold, D::Error> {
        Ok(match Stored::deserialize(d)? {
            Stored::Number(n) if n.is_finite() => {
                let (min, max) = (WatchedThreshold::MIN.get(), WatchedThreshold::MAX.get());
                WatchedThreshold::new(n.clamp(min, max)).unwrap_or_default()
            }
            _ => WatchedThreshold::DEFAULT,
        })
    }
}

mod quality {
    use parser::anime::Resolution;
    use serde::{Deserialize as _, Deserializer, Serializer};

    use super::{Lenient, PlayPrefs};

    #[allow(clippy::trivially_copy_pass_by_ref, reason = "serde's signature")]
    pub fn serialize<S: Serializer>(v: &Resolution, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format!("{}p", v.height()))
    }

    /// `1080p` (or `1080`, any case); anything else, or a height outside
    /// what release names say, reads as the default.
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Resolution, D::Error> {
        let read = Lenient::<String>::deserialize(d)?.0.and_then(|text| {
            let text = text.trim();
            let digits = text.strip_suffix(['p', 'P']).unwrap_or(text);
            digits.parse::<u16>().ok().and_then(Resolution::from_height)
        });
        Ok(read.unwrap_or_else(|| PlayPrefs::default().quality))
    }
}

#[cfg(test)]
mod tests;
