// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Title search over the FTS5 trigram index.

use domain::library::Work;
use rusqlite::types::Value;

use crate::error::Result;
use crate::library::query_works;
use crate::store::Store;

/// Terms this long or longer use the trigram index; shorter ones cannot.
const TRIGRAM: usize = 3;

/// Quotes a term as an FTS5 string, so its characters are matched literally.
fn fts_phrase(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

/// A LIKE pattern matching `term` anywhere, with `\` as the escape.
fn like_pattern(term: &str) -> String {
    let mut pattern = String::with_capacity(term.len() + 2);
    pattern.push('%');
    for c in term.chars() {
        if matches!(c, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

impl Store {
    /// Works present on disk whose title contains every word of `query`,
    /// in any script, ignoring case and diacritics. Best matches first,
    /// at most `limit` of them. An empty query matches nothing.
    ///
    /// Words of one or two characters are matched as plain substrings,
    /// which folds case only for ASCII and does not fold diacritics.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<Work>> {
        let terms: Vec<&str> = query.split_whitespace().collect();
        if terms.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let (long, short): (Vec<&str>, Vec<&str>) = terms
            .into_iter()
            .partition(|t| t.chars().count() >= TRIGRAM);

        let mut params: Vec<Value> = Vec::new();
        let mut filters = vec!["w.missing_since IS NULL".to_owned()];
        let (from, order) = if long.is_empty() {
            ("works w", "w.title COLLATE NOCASE, w.id")
        } else {
            let phrases: Vec<String> = long.iter().map(|t| fts_phrase(t)).collect();
            params.push(Value::Text(phrases.join(" ")));
            filters.push(format!("works_fts MATCH ?{}", params.len()));
            (
                "works_fts JOIN works w ON w.id = works_fts.rowid",
                "works_fts.rank, w.title COLLATE NOCASE, w.id",
            )
        };
        for term in short {
            params.push(Value::Text(like_pattern(term)));
            filters.push(format!("w.title LIKE ?{} ESCAPE '\\'", params.len()));
        }
        params.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
        let sql = format!(
            "SELECT w.id, w.folder_id, w.kind, w.title, w.path, w.missing_since
             FROM {from} WHERE {} ORDER BY {order} LIMIT ?{}",
            filters.join(" AND "),
            params.len()
        );
        self.read(|tx| query_works(tx, &sql, rusqlite::params_from_iter(params)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases_and_patterns_escape_their_syntax() {
        assert_eq!(fts_phrase(r#"a"b"#), r#""a""b""#);
        assert_eq!(like_pattern(r"5%_\"), r"%5\%\_\\%");
    }
}
