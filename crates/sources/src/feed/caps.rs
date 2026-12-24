// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Torznab capabilities (`t=caps`): what an indexer can search and which
//! categories it has.

use quick_xml::events::{BytesStart, Event};

use super::{FeedError, MAX_NAME_BYTES};
use crate::Limits;
use crate::text;

/// Most search modes kept.
const MAX_SEARCHES: usize = 16;
/// Most parameters kept per search mode.
const MAX_PARAMS: usize = 32;

/// What an indexer says it supports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Caps {
    /// The `server` element's `title`.
    pub server_title: Option<String>,
    /// The `limits` element, when present.
    pub limits: Option<CapsLimits>,
    /// The search modes (`search`, `tv-search`, `movie-search`, …).
    pub searches: Vec<SearchCapability>,
    /// The categories, in document order.
    pub categories: Vec<CapsCategory>,
    /// Categories past [`Limits::max_items`] were dropped.
    pub truncated: bool,
}

/// How many results an indexer returns per request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CapsLimits {
    /// The most it allows.
    pub max: Option<u32>,
    /// What it returns when not asked for a number.
    pub default: Option<u32>,
}

/// One search mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchCapability {
    /// Its element name, lower-cased: `search`, `tv-search`, ….
    pub mode: String,
    /// Whether it is available (`available="yes"`).
    pub available: bool,
    /// Its supported parameters (`q`, `season`, `ep`, …), lower-cased.
    pub params: Vec<String>,
}

/// A category and its subcategories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapsCategory {
    /// Its numeric id.
    pub id: u32,
    /// Its name, as the indexer gives it.
    pub name: String,
    /// Its subcategories (empty for a subcategory).
    pub subcategories: Vec<CapsCategory>,
}

/// Parses a Torznab capabilities document.
///
/// # Errors
///
/// A [`FeedError`] when the document is too large or too deep, broken
/// before its root, not a `caps` document, or an indexer error response.
/// A syntax error after the root ends parsing with what was read.
pub fn parse_caps(bytes: &[u8], limits: &Limits) -> Result<Caps, FeedError> {
    if bytes.len() > limits.max_document_bytes {
        return Err(FeedError::TooLarge {
            size: bytes.len(),
            limit: limits.max_document_bytes,
        });
    }
    let text = text::decode(bytes);
    let mut reader = text::reader(&text);
    let mut stack: Vec<String> = Vec::new();
    let mut caps = Caps::default();
    let mut count = 0usize;
    loop {
        let (tag, empty) = match reader.read_event() {
            Ok(Event::Start(tag)) => (tag, false),
            Ok(Event::Empty(tag)) => (tag, true),
            Ok(Event::End(_)) => {
                stack.pop();
                if stack.is_empty() {
                    break;
                }
                continue;
            }
            Ok(Event::Eof) if stack.is_empty() && caps == Caps::default() => {
                return Err(FeedError::NotAFeed);
            }
            Ok(Event::Eof) => break,
            Ok(_) => continue,
            Err(_) if stack.is_empty() => return Err(FeedError::Malformed),
            Err(_) => break,
        };
        if stack.len() >= limits.max_depth {
            return Err(FeedError::TooDeep {
                limit: limits.max_depth,
            });
        }
        let name = text::local_name(&tag);
        let parent = stack.last().map(String::as_str);
        match (parent, name.as_str()) {
            (None, "caps") => {}
            (None, "error") => {
                return Err(FeedError::Indexer {
                    code: text::attribute(&tag, "code", MAX_NAME_BYTES).unwrap_or_default(),
                    description: text::attribute(&tag, "description", limits.max_field_bytes)
                        .unwrap_or_default(),
                });
            }
            (None, _) => return Err(FeedError::NotAFeed),
            (Some("caps"), "server") => {
                caps.server_title = text::attribute(&tag, "title", limits.max_field_bytes);
            }
            (Some("caps"), "limits") => {
                caps.limits = Some(CapsLimits {
                    max: number(&tag, "max"),
                    default: number(&tag, "default"),
                });
            }
            (Some("searching"), mode) if caps.searches.len() < MAX_SEARCHES => {
                caps.searches.push(search(&tag, mode));
            }
            (Some("categories"), "category") => {
                if let Some(category) = category(&tag, limits) {
                    if count < limits.max_items {
                        count += 1;
                        caps.categories.push(category);
                    } else {
                        caps.truncated = true;
                    }
                }
            }
            (Some("category"), "subcat") => {
                if let (Some(sub), Some(parent)) =
                    (category(&tag, limits), caps.categories.last_mut())
                {
                    if count < limits.max_items {
                        count += 1;
                        parent.subcategories.push(sub);
                    } else {
                        caps.truncated = true;
                    }
                }
            }
            _ => {}
        }
        if empty && stack.is_empty() {
            break;
        }
        if !empty {
            stack.push(name);
        }
    }
    Ok(caps)
}

fn number(tag: &BytesStart<'_>, name: &str) -> Option<u32> {
    text::attribute(tag, name, MAX_NAME_BYTES)?.parse().ok()
}

fn search(tag: &BytesStart<'_>, mode: &str) -> SearchCapability {
    let available = text::attribute(tag, "available", MAX_NAME_BYTES)
        .is_some_and(|a| a.eq_ignore_ascii_case("yes"));
    let params = text::attribute(tag, "supportedparams", 1024).map_or_else(Vec::new, |list| {
        list.split(',')
            .map(|p| p.trim().to_ascii_lowercase())
            .filter(|p| !p.is_empty() && p.len() <= MAX_NAME_BYTES)
            .take(MAX_PARAMS)
            .collect()
    });
    let mut capped = text::Capped::new(MAX_NAME_BYTES);
    capped.push_str(mode);
    SearchCapability {
        mode: capped.finish(),
        available,
        params,
    }
}

fn category(tag: &BytesStart<'_>, limits: &Limits) -> Option<CapsCategory> {
    Some(CapsCategory {
        id: number(tag, "id")?,
        name: text::attribute(tag, "name", limits.max_field_bytes).unwrap_or_default(),
        subcategories: Vec::new(),
    })
}
