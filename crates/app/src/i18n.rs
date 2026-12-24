// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! UI strings, in Fluent files under `crates/app/locales/`.
//!
//! The language comes from the settings override, else from the POSIX
//! locale variables in gettext's order (`LANGUAGE` unless the locale is C,
//! then `LC_ALL`, `LC_MESSAGES`, `LANG`), else English. Every bundle falls
//! back to English for a message it lacks; a test keeps the files in step,
//! so that fallback is only a safety net.
//!
//! The product name is never written in the `.ftl` files: each bundle gets
//! a `-app-name` term built from [`domain::product::NAME`] (ADR 0003).

use std::borrow::Cow;

use domain::product;
use fluent_bundle::{FluentArgs, FluentResource, concurrent::FluentBundle};
use gpui::{App, Global, SharedString};
use unic_langid::LanguageIdentifier;

/// The languages the app ships, with their Fluent source. English first: it
/// is the fallback.
pub const LOCALES: [(&str, &str); 2] = [
    ("en", include_str!("../locales/en/main.ftl")),
    ("es", include_str!("../locales/es/main.ftl")),
];

/// The fallback language.
pub const FALLBACK: &str = "en";

/// Picks the UI language. `requested` is the settings override; `env` reads
/// an environment variable (injected so tests need not change the process
/// environment).
#[must_use]
pub fn negotiate(requested: Option<&str>, env: &dyn Fn(&str) -> Option<String>) -> &'static str {
    let mut candidates: Vec<String> = Vec::new();
    candidates.extend(requested.map(str::to_owned));
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|var| env(var).filter(|v| !v.is_empty()));
    let is_c = locale
        .as_deref()
        .is_none_or(|l| l == "C" || l == "POSIX" || l.starts_with("C."));
    if !is_c && let Some(list) = env("LANGUAGE") {
        candidates.extend(list.split(':').map(str::to_owned));
    }
    candidates.extend(locale);

    candidates
        .iter()
        .filter_map(|c| parse_posix(c))
        .find_map(|id| {
            LOCALES
                .iter()
                .map(|(code, _)| *code)
                .find(|code| *code == id.language.as_str())
        })
        .unwrap_or(FALLBACK)
}

/// `es_MX.UTF-8@euro` → `es-MX`. Returns `None` for C and garbage.
fn parse_posix(value: &str) -> Option<LanguageIdentifier> {
    let base = value.split(['.', '@']).next()?.replace('_', "-");
    if base.is_empty() || base == "C" || base == "POSIX" {
        return None;
    }
    base.parse().ok()
}

/// The loaded strings for one language, with English behind them.
pub struct I18n {
    language: &'static str,
    bundles: Vec<FluentBundle<FluentResource>>,
}

impl Global for I18n {}

impl I18n {
    /// Loads `language` (one of [`LOCALES`]), falling back to English.
    #[must_use]
    pub fn new(language: &str) -> Self {
        Self::with_locales(language, &LOCALES)
    }

    fn with_locales(language: &str, locales: &'static [(&'static str, &'static str)]) -> Self {
        let mut chain: Vec<&(&str, &str)> =
            locales.iter().filter(|(c, _)| *c == language).collect();
        if language != FALLBACK {
            chain.extend(locales.iter().filter(|(c, _)| *c == FALLBACK));
        }
        let language = chain.first().map_or(FALLBACK, |(code, _)| code);
        let bundles = chain
            .into_iter()
            .map(|(code, source)| bundle(code, source))
            .collect();
        Self { language, bundles }
    }

    /// The language in use.
    #[must_use]
    pub fn language(&self) -> &'static str {
        self.language
    }

    /// The message `id`, or the id itself if no bundle has it.
    #[must_use]
    pub fn message(&self, id: &str, args: Option<&FluentArgs<'_>>) -> String {
        for bundle in &self.bundles {
            if let Some(pattern) = bundle.get_message(id).and_then(|m| m.value()) {
                let mut errors = Vec::new();
                let text: Cow<'_, str> = bundle.format_pattern(pattern, args, &mut errors);
                if !errors.is_empty() {
                    tracing::warn!("message {id}: {errors:?}");
                }
                return text.into_owned();
            }
        }
        tracing::warn!("missing message {id}");
        id.to_owned()
    }
}

fn bundle(code: &str, source: &str) -> FluentBundle<FluentResource> {
    let lang: LanguageIdentifier = code.parse().expect("shipped language codes are valid");
    let mut bundle = FluentBundle::new_concurrent(vec![lang]);
    // GPUI draws the Unicode isolation marks Fluent adds around variables.
    bundle.set_use_isolating(false);
    let name = FluentResource::try_new(format!("-app-name = {}", product::NAME))
        .expect("the product name is a valid Fluent term");
    bundle
        .add_resource(name)
        .expect("the -app-name term is defined only here");
    let resource =
        FluentResource::try_new(source.to_owned()).unwrap_or_else(|(resource, errors)| {
            tracing::error!("locale {code} has syntax errors: {errors:?}");
            resource
        });
    if let Err(errors) = bundle.add_resource(resource) {
        tracing::error!("locale {code} redefines messages: {errors:?}");
    }
    bundle
}

/// Translation lookups on the app context.
pub trait Translate {
    /// The message `id` in the current language.
    fn t(&self, id: &str) -> SharedString;
    /// The message `id` with arguments.
    fn t_args(&self, id: &str, args: &FluentArgs<'_>) -> SharedString;
}

impl Translate for App {
    fn t(&self, id: &str) -> SharedString {
        self.global::<I18n>().message(id, None).into()
    }

    fn t_args(&self, id: &str, args: &FluentArgs<'_>) -> SharedString {
        self.global::<I18n>().message(id, Some(args)).into()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use fluent_syntax::ast::Entry;

    use super::*;

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn the_override_wins_over_the_system() {
        assert_eq!(
            negotiate(Some("es"), &env(&[("LANG", "en_US.UTF-8")])),
            "es"
        );
        assert_eq!(
            negotiate(Some("en"), &env(&[("LANG", "es_ES.UTF-8")])),
            "en"
        );
    }

    #[test]
    fn the_system_locale_is_read_in_gettext_order() {
        assert_eq!(negotiate(None, &env(&[("LANG", "es_MX.UTF-8")])), "es");
        assert_eq!(
            negotiate(
                None,
                &env(&[("LANG", "en_GB.UTF-8"), ("LC_MESSAGES", "es_AR.UTF-8")])
            ),
            "es"
        );
        assert_eq!(
            negotiate(
                None,
                &env(&[("LC_ALL", "en_US.UTF-8"), ("LC_MESSAGES", "es_ES")])
            ),
            "en"
        );
        assert_eq!(
            negotiate(
                None,
                &env(&[("LANGUAGE", "fr:es"), ("LANG", "fr_FR.UTF-8")])
            ),
            "es",
            "the first shipped language in LANGUAGE wins"
        );
        assert_eq!(
            negotiate(None, &env(&[("LANGUAGE", "es"), ("LANG", "C.UTF-8")])),
            "en",
            "gettext ignores LANGUAGE under the C locale"
        );
    }

    #[test]
    fn unknown_or_missing_languages_fall_back_to_english() {
        assert_eq!(negotiate(None, &env(&[])), "en");
        assert_eq!(negotiate(None, &env(&[("LANG", "de_DE.UTF-8")])), "en");
        assert_eq!(negotiate(Some("xx"), &env(&[("LANG", "C")])), "en");
        assert_eq!(negotiate(Some("not a tag!"), &env(&[])), "en");
        assert_eq!(I18n::new("de").language(), "en");
    }

    fn ids(source: &str) -> BTreeSet<String> {
        let resource = FluentResource::try_new(source.to_owned())
            .unwrap_or_else(|(_, errors)| panic!("syntax errors: {errors:?}"));
        resource
            .entries()
            .filter_map(|entry| match entry {
                Entry::Message(m) => Some((
                    m.id.name.to_owned(),
                    m.attributes.iter().map(|a| a.id.name).collect::<Vec<_>>(),
                )),
                Entry::Term(t) => Some((
                    format!("-{}", t.id.name),
                    t.attributes.iter().map(|a| a.id.name).collect(),
                )),
                _ => None,
            })
            .flat_map(|(id, attrs)| {
                let with_attrs: Vec<String> =
                    attrs.into_iter().map(|a| format!("{id}.{a}")).collect();
                std::iter::once(id).chain(with_attrs)
            })
            .collect()
    }

    #[test]
    fn no_locale_defines_a_message_twice() {
        // A second definition is refused when the bundle is built (logged
        // as an error) and the first one silently wins, so two screens
        // that meant different texts would show the same one.
        for (code, source) in LOCALES {
            let resource = FluentResource::try_new((*source).to_owned())
                .unwrap_or_else(|(_, errors)| panic!("{code}: syntax errors: {errors:?}"));
            let mut seen = BTreeSet::new();
            let twice: Vec<String> = resource
                .entries()
                .filter_map(|entry| match entry {
                    Entry::Message(m) => Some(m.id.name.to_owned()),
                    Entry::Term(t) => Some(format!("-{}", t.id.name)),
                    _ => None,
                })
                .filter(|id| !seen.insert(id.clone()))
                .collect();
            assert!(twice.is_empty(), "{code}: defined twice: {twice:?}");
        }
    }

    #[test]
    fn every_locale_loads_into_its_bundle_without_clashes() {
        // Fluent keeps messages and terms under one name each, so a message
        // `app-name` clashes with the `-app-name` term the bundle adds: the
        // message is dropped and its id shows on screen instead.
        for (code, source) in LOCALES {
            let lang: LanguageIdentifier = code.parse().expect("valid code");
            let mut bundle = FluentBundle::new_concurrent(vec![lang]);
            bundle
                .add_resource(
                    FluentResource::try_new(format!("-app-name = {}", product::NAME))
                        .expect("valid term"),
                )
                .expect("the term loads");
            let resource = FluentResource::try_new((*source).to_owned())
                .unwrap_or_else(|(_, errors)| panic!("{code}: syntax errors: {errors:?}"));
            if let Err(errors) = bundle.add_resource(resource) {
                panic!("{code}: clashes: {errors:?}");
            }
        }
    }

    #[test]
    fn every_locale_has_the_same_message_ids() {
        let english = ids(LOCALES[0].1);
        assert!(!english.is_empty());
        for (code, source) in &LOCALES[1..] {
            let other = ids(source);
            let missing: Vec<_> = english.difference(&other).collect();
            let extra: Vec<_> = other.difference(&english).collect();
            assert!(
                missing.is_empty() && extra.is_empty(),
                "{code}: missing {missing:?}, extra {extra:?}"
            );
        }
    }

    #[test]
    fn every_id_used_in_the_code_exists() {
        let english = ids(LOCALES[0].1);
        let mut used = BTreeSet::new();
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
        let mut stack = vec![std::path::PathBuf::from(root)];
        while let Some(path) = stack.pop() {
            if path.is_dir() {
                stack.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            for marker in [".t(\"", ".t_args(\""] {
                for (at, _) in text.match_indices(marker) {
                    let rest = &text[at + marker.len()..];
                    let id = &rest[..rest.find('"').unwrap()];
                    used.insert(id.to_owned());
                }
            }
        }
        // This test file itself mentions the markers without an id.
        used.remove("");
        assert!(used.len() > 5, "the scan found too few ids: {used:?}");
        let missing: Vec<_> = used.difference(&english).collect();
        assert!(missing.is_empty(), "ids used but not defined: {missing:?}");
    }

    #[test]
    fn the_product_name_comes_from_the_domain() {
        for (code, source) in LOCALES {
            // Comments carry the SPDX copyright line, which names the project.
            let messages: String = source.lines().filter(|l| !l.starts_with('#')).collect();
            assert!(
                !messages.contains(product::NAME),
                "{code}: write {{ -app-name }} instead of the product name"
            );
            assert!(
                !messages.contains(product::FORMER_NAME),
                "{code}: pass the former name as an argument"
            );
        }
        let text = I18n::new("es").message("window-title", None);
        assert!(text.contains(product::NAME), "{text}");
    }

    #[test]
    fn a_missing_message_falls_back_to_english() {
        static PARTIAL: [(&str, &str); 2] = [
            ("en", "only-en = Only English\nboth = Both\n"),
            ("es", "both = Ambos\n"),
        ];
        let i18n = I18n::with_locales("es", &PARTIAL);
        assert_eq!(i18n.language(), "es");
        assert_eq!(i18n.message("both", None), "Ambos");
        assert_eq!(i18n.message("only-en", None), "Only English");
        assert_eq!(i18n.message("no-such-id", None), "no-such-id");
    }
}
