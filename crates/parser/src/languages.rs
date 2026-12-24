// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The audio and subtitle languages an anime release name says (M3 plan,
//! PR 16; the "Find episodes" tag chips).
//!
//! [`read`] looks for language words and codes in a release name and
//! tells which ones are the audio and which the subtitles, so that
//! `Audio JP` and `Sub EN` are never mixed up:
//!
//! - **Languages** are words (`English`, `Español`, `Castellano`,
//!   `Latino`) or codes (`EN`, `ESP`, `JPN`, `es-419`, `pt-BR`). Spanish
//!   and Portuguese keep the variant the name says
//!   ([`Variant::Castellano`], [`Variant::Latino`], [`Variant::Brazilian`]);
//!   plain `ES` stays plain when the name does not say which.
//! - **Roles** come from the words next to a language: `Sub`, `Subs`,
//!   `Subtitles`, `Subtitulado`, `Softsub` make the languages after them
//!   (or, when nothing follows, the run of languages right before them:
//!   `English Subs`) subtitles; `Audio`, `Dual`, `Dub`, `Dubbed`,
//!   `Doblaje` make them audio. A marker reaches only the words of its
//!   own bracket, or of the text between two brackets.
//! - **A Spanish variant alone** (`[Latino]`, `[Castellano]`) is the
//!   audio: that is how such names say a dub.
//! - Any other language with no role is [`Languages::unsaid`].
//! - **Where** a language counts: inside a bracket that is not the group,
//!   or outside brackets after the first word with a digit (the title
//!   comes before it, and may hold any word). A code of two or three
//!   letters is a common word too (`es`, `por`), so outside brackets it
//!   counts only next to a role marker.
//!
//! Untrusted input, as for [`crate::anime`]: the name is cut to
//! [`MAX_INPUT`] bytes and cleaned the same way. Each language looks
//! along its own segment for a role, so the read is quadratic in the
//! words of one segment at worst, a bound the cut keeps small.
//! Shown to the user, and read by one-click Play (ADR 0030) to match
//! the user's subtitle languages.

use crate::anime;
use crate::release::{self, Language, MAX_INPUT};

/// Which variant of a language a name says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Variant {
    /// Spanish of Spain (`Castellano`, `es-ES`).
    Castellano,
    /// Latin American Spanish (`Latino`, `Latam`, `es-419`, `es-MX`).
    Latino,
    /// Brazilian Portuguese (`pt-BR`, `Brasileiro`).
    Brazilian,
}

/// A language and, when the name says it, its variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Lang {
    /// The language.
    pub language: Language,
    /// The variant, if the name says one.
    pub variant: Option<Variant>,
}

impl Lang {
    /// `language` with no variant.
    #[must_use]
    pub const fn plain(language: Language) -> Self {
        Self {
            language,
            variant: None,
        }
    }

    /// `language` in `variant`.
    #[must_use]
    pub const fn with(language: Language, variant: Variant) -> Self {
        Self {
            language,
            variant: Some(variant),
        }
    }
}

/// The languages a name says, by role, each once in the order first
/// said. A language with a variant replaces the same language without
/// one in its list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Languages {
    /// Audio languages: dubs and the original audio.
    pub audio: Vec<Lang>,
    /// Subtitle languages.
    pub subtitles: Vec<Lang>,
    /// Languages said with no role, and in neither list above.
    pub unsaid: Vec<Lang>,
}

impl Languages {
    /// Whether the name says no language.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.audio.is_empty() && self.subtitles.is_empty() && self.unsaid.is_empty()
    }
}

/// A role marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Audio,
    Subtitles,
}

/// Role words, in lowercase.
const ROLE_WORDS: &[(&str, Role)] = &[
    ("audio", Role::Audio),
    ("dual", Role::Audio),
    ("dub", Role::Audio),
    ("dubs", Role::Audio),
    ("dubbed", Role::Audio),
    ("doblaje", Role::Audio),
    ("doblado", Role::Audio),
    ("doblada", Role::Audio),
    ("dublado", Role::Audio),
    ("dublagem", Role::Audio),
    ("sub", Role::Subtitles),
    ("subs", Role::Subtitles),
    ("subbed", Role::Subtitles),
    ("subtitle", Role::Subtitles),
    ("subtitles", Role::Subtitles),
    ("subtitulado", Role::Subtitles),
    ("subtitulada", Role::Subtitles),
    ("subtitulos", Role::Subtitles),
    ("subtítulos", Role::Subtitles),
    ("softsub", Role::Subtitles),
    ("softsubs", Role::Subtitles),
    ("hardsub", Role::Subtitles),
    ("hardsubs", Role::Subtitles),
    ("legendado", Role::Subtitles),
    ("legendas", Role::Subtitles),
];

/// Language words, in lowercase: they count wherever a language counts.
const WORDS: &[(&str, Lang)] = &[
    ("english", Lang::plain(Language::English)),
    ("ingles", Lang::plain(Language::English)),
    ("inglés", Lang::plain(Language::English)),
    ("japanese", Lang::plain(Language::Japanese)),
    ("japones", Lang::plain(Language::Japanese)),
    ("japonés", Lang::plain(Language::Japanese)),
    ("spanish", Lang::plain(Language::Spanish)),
    ("español", Lang::plain(Language::Spanish)),
    ("espanol", Lang::plain(Language::Spanish)),
    (
        "castellano",
        Lang::with(Language::Spanish, Variant::Castellano),
    ),
    ("latino", Lang::with(Language::Spanish, Variant::Latino)),
    ("latam", Lang::with(Language::Spanish, Variant::Latino)),
    (
        "latinoamericano",
        Lang::with(Language::Spanish, Variant::Latino),
    ),
    ("french", Lang::plain(Language::French)),
    ("français", Lang::plain(Language::French)),
    ("francais", Lang::plain(Language::French)),
    ("german", Lang::plain(Language::German)),
    ("deutsch", Lang::plain(Language::German)),
    ("italian", Lang::plain(Language::Italian)),
    ("italiano", Lang::plain(Language::Italian)),
    ("portuguese", Lang::plain(Language::Portuguese)),
    ("português", Lang::plain(Language::Portuguese)),
    ("portugues", Lang::plain(Language::Portuguese)),
    (
        "brasileiro",
        Lang::with(Language::Portuguese, Variant::Brazilian),
    ),
    (
        "brazilian",
        Lang::with(Language::Portuguese, Variant::Brazilian),
    ),
    ("chinese", Lang::plain(Language::Chinese)),
    ("korean", Lang::plain(Language::Korean)),
];

/// Language codes, in lowercase, with a region where one is written
/// (`es-419`): they count where a code counts.
const CODES: &[(&str, Lang)] = &[
    ("en", Lang::plain(Language::English)),
    ("eng", Lang::plain(Language::English)),
    ("en-us", Lang::plain(Language::English)),
    ("en-gb", Lang::plain(Language::English)),
    ("jp", Lang::plain(Language::Japanese)),
    ("jpn", Lang::plain(Language::Japanese)),
    ("ja", Lang::plain(Language::Japanese)),
    ("jap", Lang::plain(Language::Japanese)),
    ("es", Lang::plain(Language::Spanish)),
    ("esp", Lang::plain(Language::Spanish)),
    ("spa", Lang::plain(Language::Spanish)),
    ("es-es", Lang::with(Language::Spanish, Variant::Castellano)),
    ("es-419", Lang::with(Language::Spanish, Variant::Latino)),
    ("es-la", Lang::with(Language::Spanish, Variant::Latino)),
    ("es-mx", Lang::with(Language::Spanish, Variant::Latino)),
    ("lat", Lang::with(Language::Spanish, Variant::Latino)),
    ("fr", Lang::plain(Language::French)),
    ("fre", Lang::plain(Language::French)),
    ("fra", Lang::plain(Language::French)),
    ("de", Lang::plain(Language::German)),
    ("ger", Lang::plain(Language::German)),
    ("deu", Lang::plain(Language::German)),
    ("it", Lang::plain(Language::Italian)),
    ("ita", Lang::plain(Language::Italian)),
    ("pt", Lang::plain(Language::Portuguese)),
    ("por", Lang::plain(Language::Portuguese)),
    (
        "pt-br",
        Lang::with(Language::Portuguese, Variant::Brazilian),
    ),
    ("ptbr", Lang::with(Language::Portuguese, Variant::Brazilian)),
    ("pt-pt", Lang::plain(Language::Portuguese)),
    ("zh", Lang::plain(Language::Chinese)),
    ("chi", Lang::plain(Language::Chinese)),
    ("zho", Lang::plain(Language::Chinese)),
    ("ko", Lang::plain(Language::Korean)),
    ("kor", Lang::plain(Language::Korean)),
];

impl Lang {
    /// Whether a release in `self` is what a user asking for `wanted`
    /// gets: the same language, and the same variant when `wanted` names
    /// one (plain `ES` takes any Spanish; `ES Latino` only Latino).
    #[must_use]
    pub fn satisfies(self, wanted: Self) -> bool {
        self.language == wanted.language && wanted.variant.is_none_or(|v| self.variant == Some(v))
    }
}

/// The language of a tag as file names write it (`en`, `jpn`, `es-419`,
/// `pt-BR`, or a word such as `English`), ignoring case: what the
/// library scanner keeps as a companion's language.
#[must_use]
pub fn from_tag(tag: &str) -> Option<Lang> {
    let lower = tag.trim().to_lowercase();
    code_of(&lower).or_else(|| word_of(&lower))
}

fn code_of(lower: &str) -> Option<Lang> {
    CODES.iter().find(|(c, _)| *c == lower).map(|(_, l)| *l)
}

fn word_of(lower: &str) -> Option<Lang> {
    WORDS.iter().find(|(w, _)| *w == lower).map(|(_, l)| *l)
}

fn role_of(lower: &str) -> Option<Role> {
    ROLE_WORDS
        .iter()
        .find(|(w, _)| *w == lower)
        .map(|(_, r)| *r)
}

/// One word of a name.
struct Word {
    /// In lowercase.
    text: String,
    /// The part of the name it is in: each bracket is one, and so is
    /// the text between two brackets.
    segment: usize,
    /// Inside a bracket.
    bracketed: bool,
    /// Inside the group's bracket.
    group: bool,
    /// After the first word with a digit outside brackets.
    after_title: bool,
}

/// What one word is.
#[derive(Clone, Copy)]
enum Token {
    Lang(Lang),
    Role(Role),
    Other,
}

/// The audio and subtitle languages `name` says, by the rules of the
/// [module](self).
///
/// ```
/// use parser::languages::{read, Lang, Variant};
/// use parser::release::Language;
/// let l = read("[Example Subs] Example Anime - 05 [1080p][Dual Audio Latino][Sub ESP]");
/// assert_eq!(l.audio, [Lang { language: Language::Spanish, variant: Some(Variant::Latino) }]);
/// assert_eq!(l.subtitles, [Lang::plain(Language::Spanish)]);
/// ```
#[must_use]
pub fn read(name: &str) -> Languages {
    let name = release::cut(name, MAX_INPUT);
    let group = anime::parse(name).group;
    let words = words(name, group.as_deref());
    let tokens: Vec<Token> = words.iter().map(token).collect();
    let mut out = Languages::default();
    let mut unsaid = Vec::new();
    for (i, word) in words.iter().enumerate() {
        let Token::Lang(lang) = tokens[i] else {
            continue;
        };
        let code = word_of(&word.text).is_none();
        let near_role = |j: Option<usize>| {
            j.and_then(|j| tokens.get(j).zip(words.get(j)))
                .is_some_and(|(t, w)| matches!(t, Token::Role(_)) && w.segment == word.segment)
        };
        let counts = if word.group {
            false
        } else if word.bracketed {
            true
        } else if code {
            near_role(i.checked_sub(1)) || near_role(Some(i + 1))
        } else {
            word.after_title
        };
        if !counts {
            continue;
        }
        match role(&words, &tokens, i) {
            Some(Role::Audio) => add(&mut out.audio, lang),
            Some(Role::Subtitles) => add(&mut out.subtitles, lang),
            None if lang.language == Language::Spanish && lang.variant.is_some() => {
                add(&mut out.audio, lang);
            }
            None => add(&mut unsaid, lang),
        }
    }
    for lang in unsaid {
        let said = |list: &[Lang]| list.iter().any(|l| l.language == lang.language);
        if !said(&out.audio) && !said(&out.subtitles) {
            add(&mut out.unsaid, lang);
        }
    }
    out
}

fn token(word: &Word) -> Token {
    if let Some(r) = role_of(&word.text) {
        Token::Role(r)
    } else if let Some(l) = word_of(&word.text).or_else(|| code_of(&word.text)) {
        Token::Lang(l)
    } else {
        Token::Other
    }
}

/// The role of the language at `i`: the last role marker before it in
/// its segment; else, when only languages lie between it and the next
/// marker of its segment and no language follows that marker there, that
/// marker.
fn role(words: &[Word], tokens: &[Token], i: usize) -> Option<Role> {
    let segment = words[i].segment;
    let before = (0..i)
        .rev()
        .take_while(|&j| words[j].segment == segment)
        .find_map(|j| match tokens[j] {
            Token::Role(r) => Some(r),
            _ => None,
        });
    if before.is_some() {
        return before;
    }
    let mut j = i + 1;
    while j < words.len() && words[j].segment == segment {
        match tokens[j] {
            Token::Lang(_) => j += 1,
            Token::Role(r) => {
                let follows = (j + 1..words.len())
                    .take_while(|&k| words[k].segment == segment)
                    .any(|k| matches!(tokens[k], Token::Lang(_)));
                return (!follows).then_some(r);
            }
            Token::Other => return None,
        }
    }
    None
}

/// Adds `lang` to `list`, once: a variant replaces the plain language,
/// and the plain language adds nothing to a list holding a variant.
fn add(list: &mut Vec<Lang>, lang: Lang) {
    if list.contains(&lang) {
        return;
    }
    let same = |l: &Lang| l.language == lang.language;
    if lang.variant.is_some() {
        if let Some(plain) = list.iter_mut().find(|l| same(l) && l.variant.is_none()) {
            *plain = lang;
            return;
        }
    } else if list.iter().any(same) {
        return;
    }
    list.push(lang);
}

/// The words of `name` with where each sits. A word is a run of letters
/// and digits; a hyphen joins two runs only when the whole is a code with
/// a region (`es-419`), else it splits them.
fn words(name: &str, group: Option<&str>) -> Vec<Word> {
    let chars = release::sanitise(name);
    let spans = release::brackets(&chars);
    let group_at = group.and_then(|g| {
        spans
            .iter()
            .position(|s| release::clean(&chars[s.inner()]).as_deref() == Some(g))
    });
    // For each char, its bracket and its segment: bracket `k` is segment
    // `2k + 1`, the text after `k` brackets segment `2k`.
    let mut inside: Vec<Option<usize>> = vec![None; chars.len()];
    for (k, span) in spans.iter().enumerate() {
        inside[span.open..=span.close].fill(Some(k));
    }
    let mut closed = 0;
    let segment: Vec<usize> = inside
        .iter()
        .map(|b| match b {
            Some(k) => {
                closed = k + 1;
                2 * k + 1
            }
            None => 2 * closed,
        })
        .collect();

    let mut out = Vec::new();
    let mut digit_seen = false;
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_alphanumeric() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len()
            && (chars[i].is_alphanumeric()
                || (chars[i] == '-' && chars.get(i + 1).is_some_and(|c| c.is_alphanumeric())))
        {
            i += 1;
        }
        let run: String = chars[start..i].iter().collect::<String>().to_lowercase();
        let bracket = inside[start];
        let parts: Vec<String> = if run.contains('-') && code_of(&run).is_none() {
            run.split('-')
                .filter(|p| !p.is_empty())
                .map(str::to_owned)
                .collect()
        } else {
            vec![run]
        };
        for text in parts {
            let has_digit = text.chars().any(|c| c.is_ascii_digit());
            out.push(Word {
                segment: segment[start],
                bracketed: bracket.is_some(),
                group: bracket.is_some() && bracket == group_at,
                after_title: digit_seen,
                text,
            });
            if bracket.is_none() && has_digit {
                digit_seen = true;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const ES: Lang = Lang::plain(Language::Spanish);
    const LATINO: Lang = Lang::with(Language::Spanish, Variant::Latino);
    const CASTELLANO: Lang = Lang::with(Language::Spanish, Variant::Castellano);
    const EN: Lang = Lang::plain(Language::English);
    const JP: Lang = Lang::plain(Language::Japanese);
    const BR: Lang = Lang::with(Language::Portuguese, Variant::Brazilian);

    #[test]
    fn subtitles_and_audio_are_kept_apart() {
        let l = read("[Example Subs] Example Anime - 05 [1080p][Audio JP][Sub EN]");
        assert_eq!(
            (l.audio.as_slice(), l.subtitles.as_slice()),
            (&[JP][..], &[EN][..])
        );
        assert_eq!(l.unsaid, []);
        let l = read("Example Anime - 05 [Audio Latino, Sub Español]");
        assert_eq!((l.audio, l.subtitles), (vec![LATINO], vec![ES]));
    }

    #[test]
    fn spanish_variants_are_read() {
        let l = read("Example Anime S01E05 1080p Castellano");
        assert_eq!(l.audio, [CASTELLANO], "a variant alone is the dub");
        let l = read("Example Anime - 05 [Latino]");
        assert_eq!(l.audio, [LATINO]);
        let l = read("Example Anime - 05 [Sub. Español]");
        assert_eq!(l.subtitles, [ES]);
        let l = read("Example Anime - 05 [Sub Esp]");
        assert_eq!(l.subtitles, [ES]);
        let l = read("Example Anime - 05 [Subs es-419]");
        assert_eq!(l.subtitles, [LATINO]);
        let l = read("Example Anime - 05 [Sub ES Castellano][Sub ES-419]");
        assert_eq!(l.subtitles, [CASTELLANO, LATINO]);
        let l = read("Example Anime - 05 [Spanish Latino Dub]");
        assert_eq!(l.audio, [LATINO], "the variant replaces the plain language");
        let l = read("Example Anime - 05 [Dual Audio Latam/Japones]");
        assert_eq!(l.audio, [LATINO, JP]);
        let l = read("Example Anime - 05 [Legendado PT-BR]");
        assert_eq!(l.subtitles, [BR]);
    }

    #[test]
    fn a_trailing_marker_takes_the_languages_right_before_it() {
        let l = read("Example Anime - 05 (English Subs)");
        assert_eq!(l.subtitles, [EN]);
        let l = read("Example Anime - 05 [ESP-ENG Subs]");
        assert_eq!(l.subtitles, [ES, EN]);
        // A marker followed by a language binds forward only.
        let l = read("Example Anime - 05 [Japones, Sub Español]");
        assert_eq!((l.unsaid, l.subtitles), (vec![JP], vec![ES]));
        // Another word between breaks the run.
        let l = read("Example Anime - 05 [English 1080p Subs]");
        assert_eq!((l.unsaid, l.subtitles), (vec![EN], vec![]));
    }

    #[test]
    fn plain_languages_with_no_role_are_unsaid() {
        let l = read("Example Anime - 05 [1080p][ENG]");
        assert_eq!(l.unsaid, [EN]);
        assert!(!l.is_empty());
        assert!(!read("Example Anime - 05 [Sub EN]").is_empty());
        assert!(!read("Example Anime - 05 [Audio EN]").is_empty());
        // Said with a role elsewhere: not unsaid.
        let l = read("Example Anime - 05 [English][Sub English]");
        assert_eq!((l.subtitles, l.unsaid), (vec![EN], vec![]));
        let l = read("Example Anime - 05 [Spanish]");
        assert_eq!(l.unsaid, [ES], "plain Spanish says no variant and no role");
    }

    #[test]
    fn the_title_and_the_group_never_give_a_language() {
        let l = read("[Example Latino] English Garden - 05 [1080p]");
        assert!(l.is_empty(), "{l:?}");
        let l = read("Example Anime Castellano 1080p");
        assert!(l.is_empty(), "before the first digit is the title");
        // Codes outside brackets count only next to a role.
        let l = read("Example Anime - 05 por la noche es");
        assert!(l.is_empty(), "{l:?}");
        let l = read("Example Anime - 05 Sub ES 1080p");
        assert_eq!(l.subtitles, [ES]);
        let l = read("Example Anime - 05 VOSE es Dub");
        assert_eq!(l.audio, [ES]);
    }

    #[test]
    fn markers_reach_only_their_own_bracket() {
        let l = read("Example Anime - 05 Sub [Latino]");
        assert_eq!((l.subtitles, l.audio), (vec![], vec![LATINO]));
        let l = read("Example Anime - 05 Sub [1080p] Latino");
        assert_eq!((l.subtitles, l.audio), (vec![], vec![LATINO]));
        let l = read("Example Anime - 05 [Sub][Latino]");
        assert_eq!((l.subtitles, l.audio), (vec![], vec![LATINO]));
        let l = read("Example Anime - 05 [Sub][EN]");
        assert_eq!(l.unsaid, [EN]);
    }

    #[test]
    fn a_plain_wish_takes_any_variant_and_a_variant_only_itself() {
        assert!(LATINO.satisfies(ES) && CASTELLANO.satisfies(ES) && ES.satisfies(ES));
        assert!(LATINO.satisfies(LATINO));
        assert!(!ES.satisfies(LATINO) && !CASTELLANO.satisfies(LATINO));
        assert!(!EN.satisfies(ES) && !BR.satisfies(ES));
    }

    #[test]
    fn tags_of_file_names_are_read() {
        assert_eq!(from_tag("en"), Some(EN));
        assert_eq!(from_tag("es-419"), Some(LATINO));
        assert_eq!(from_tag("pt-BR"), Some(BR));
        assert_eq!(from_tag("ES"), Some(ES));
        assert_eq!(from_tag("Castellano"), Some(CASTELLANO));
        assert_eq!(from_tag("jpn"), Some(JP));
        assert_eq!(from_tag("xx"), None);
        assert_eq!(from_tag(""), None);
    }

    #[test]
    fn hyphens_split_words_unless_they_make_a_code() {
        let l = read("Example Anime - 05 [Multi-Subs ENG]");
        assert_eq!(l.subtitles, [EN]);
        let l = read("Example Anime - 05 [Sub-Esp]");
        assert_eq!(l.subtitles, [ES]);
    }

    proptest! {
        #[test]
        fn any_input_reads_without_panic_and_lists_each_language_once(name in "\\PC{0,200}") {
            let l = read(&name);
            for list in [&l.audio, &l.subtitles, &l.unsaid] {
                for (i, a) in list.iter().enumerate() {
                    prop_assert!(list[i + 1..].iter().all(|b| b != a));
                }
            }
            for u in &l.unsaid {
                prop_assert!(!l.audio.iter().chain(&l.subtitles).any(|a| a.language == u.language));
            }
            prop_assert_eq!(read(&name), l.clone());
        }

        /// Names well past the cap, made of the words the reader looks
        /// for: it ends, and what lies past the cap changes nothing.
        #[test]
        fn long_names_of_language_words_end_and_are_cut(
            parts in proptest::collection::vec(
                prop_oneof![
                    Just("sub"), Just("audio"), Just("en"), Just("es-419"), Just("Latino"),
                    Just("-"), Just("["), Just("]"), Just(" "), Just("05"), Just("İ"),
                    Just("ﬀ"), Just("\u{202e}"), Just("--"), Just("pt-br-"),
                ],
                0..1500,
            ),
        ) {
            let name: String = parts.concat();
            let l = read(&name);
            prop_assert_eq!(read(release::cut(&name, MAX_INPUT)), l);
        }

        #[test]
        fn the_cap_is_a_cut(name in "[a-zA-Z \\[\\]-]{1000,1100}") {
            let cut = release::cut(&name, MAX_INPUT);
            prop_assert_eq!(read(&name), read(cut));
        }
    }
}
