// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Checks the hand-written operations against a schema read by
//! introspection, so a schema change is caught without committing the
//! schema (ADR 0006). Test-only.
//!
//! The parser covers the GraphQL subset our operations use: one
//! operation, variables, aliases, arguments with variables, enum, number
//! and string literals, and nested selections. No fragments or
//! directives: an operation that uses them fails to parse, which is the
//! safe outcome.
//!
//! The live tests at the bottom run only with `TRACKER_LIVE_TESTS=1`, from
//! the scheduled workflow `.github/workflows/tracker-schema.yml`. They are
//! read-only and need no token: the mutation is validated by introspection
//! and never sent.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::Deserialize;

// ---------------------------------------------------------------------------
// Schema, from the introspection result.

/// The introspection query: every type, with fields, arguments and enum
/// values, deprecated ones included so their use is reported.
pub(super) const INTROSPECTION: &str = "query Introspect { __schema {
  queryType { name } mutationType { name }
  types { name kind
    enumValues(includeDeprecated: true) { name isDeprecated }
    inputFields { name }
    fields(includeDeprecated: true) { name isDeprecated
      args { name defaultValue type { ...T } } type { ...T } } } } }
fragment T on __Type { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name } } } } }";

#[derive(Debug, Clone, PartialEq, Eq)]
enum TypeRef {
    Named(String),
    List(Box<TypeRef>),
    NonNull(Box<TypeRef>),
}

impl TypeRef {
    fn base(&self) -> &str {
        match self {
            Self::Named(n) => n,
            Self::List(t) | Self::NonNull(t) => t.base(),
        }
    }
}

impl fmt::Display for TypeRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Named(n) => f.write_str(n),
            Self::List(t) => write!(f, "[{t}]"),
            Self::NonNull(t) => write!(f, "{t}!"),
        }
    }
}

#[derive(Deserialize)]
struct WireRef {
    kind: String,
    name: Option<String>,
    #[serde(rename = "ofType")]
    of_type: Option<Box<WireRef>>,
}

impl WireRef {
    fn to_ref(&self) -> Result<TypeRef, String> {
        let inner = || {
            self.of_type
                .as_ref()
                .ok_or_else(|| format!("{} without ofType", self.kind))
                .and_then(|t| t.to_ref())
        };
        Ok(match self.kind.as_str() {
            "NON_NULL" => TypeRef::NonNull(Box::new(inner()?)),
            "LIST" => TypeRef::List(Box::new(inner()?)),
            _ => TypeRef::Named(self.name.clone().ok_or("named type without a name")?),
        })
    }
}

#[derive(Deserialize)]
struct WireArg {
    name: String,
    #[serde(rename = "defaultValue")]
    default_value: Option<String>,
    #[serde(rename = "type")]
    ty: WireRef,
}

#[derive(Deserialize)]
struct WireField {
    name: String,
    #[serde(rename = "isDeprecated", default)]
    is_deprecated: bool,
    #[serde(default)]
    args: Vec<WireArg>,
    #[serde(rename = "type")]
    ty: WireRef,
}

#[derive(Deserialize)]
struct WireEnumValue {
    name: String,
    #[serde(rename = "isDeprecated", default)]
    is_deprecated: bool,
}

#[derive(Deserialize)]
struct WireType {
    name: String,
    kind: String,
    #[serde(rename = "enumValues")]
    enum_values: Option<Vec<WireEnumValue>>,
    fields: Option<Vec<WireField>>,
    #[serde(rename = "inputFields", default)]
    input_fields: Option<Vec<WireName>>,
}

#[derive(Deserialize)]
struct WireName {
    name: String,
}

#[derive(Deserialize)]
struct WireSchema {
    #[serde(rename = "queryType")]
    query_type: WireName,
    #[serde(rename = "mutationType")]
    mutation_type: Option<WireName>,
    types: Vec<WireType>,
}

struct Arg {
    ty: TypeRef,
    has_default: bool,
}

struct Field {
    deprecated: bool,
    args: BTreeMap<String, Arg>,
    ty: TypeRef,
}

struct TypeDef {
    kind: String,
    fields: BTreeMap<String, Field>,
    /// Name to "is deprecated".
    enum_values: BTreeMap<String, bool>,
    input_fields: BTreeSet<String>,
}

pub(super) struct Schema {
    query: String,
    mutation: Option<String>,
    types: BTreeMap<String, TypeDef>,
}

impl Schema {
    /// Reads the `data` of [`INTROSPECTION`].
    pub(super) fn from_introspection(data: &serde_json::Value) -> Result<Self, String> {
        let wire: WireSchema = serde_json::from_value(data["__schema"].clone())
            .map_err(|e| format!("introspection result: {e}"))?;
        let mut types = BTreeMap::new();
        for t in wire.types {
            let mut fields = BTreeMap::new();
            for f in t.fields.unwrap_or_default() {
                let mut args = BTreeMap::new();
                for a in f.args {
                    args.insert(
                        a.name,
                        Arg {
                            ty: a.ty.to_ref()?,
                            has_default: a.default_value.is_some(),
                        },
                    );
                }
                fields.insert(
                    f.name,
                    Field {
                        deprecated: f.is_deprecated,
                        args,
                        ty: f.ty.to_ref()?,
                    },
                );
            }
            let enum_values = t
                .enum_values
                .unwrap_or_default()
                .into_iter()
                .map(|v| (v.name, v.is_deprecated))
                .collect();
            let input_fields = t
                .input_fields
                .unwrap_or_default()
                .into_iter()
                .map(|f| f.name)
                .collect();
            types.insert(
                t.name,
                TypeDef {
                    kind: t.kind,
                    fields,
                    enum_values,
                    input_fields,
                },
            );
        }
        Ok(Self {
            query: wire.query_type.name,
            mutation: wire.mutation_type.map(|m| m.name),
            types,
        })
    }

    /// The output fields of a type, deprecated ones excluded.
    pub(super) fn field_names(&self, ty: &str) -> BTreeSet<String> {
        self.types.get(ty).map_or_else(BTreeSet::new, |t| {
            t.fields
                .iter()
                .filter(|(_, f)| !f.deprecated)
                .map(|(n, _)| n.clone())
                .collect()
        })
    }

    /// The type of `field` on `ty`, without list or non-null wrappers;
    /// `None` when there is no such field.
    pub(super) fn field_type(&self, ty: &str, field: &str) -> Option<&str> {
        self.types
            .get(ty)
            .and_then(|t| t.fields.get(field))
            .map(|f| f.ty.base())
    }

    /// The argument names of `field` on `ty`; empty when there is no
    /// such field.
    pub(super) fn field_args(&self, ty: &str, field: &str) -> BTreeSet<String> {
        self.types
            .get(ty)
            .and_then(|t| t.fields.get(field))
            .map_or_else(BTreeSet::new, |f| f.args.keys().cloned().collect())
    }

    /// The fields of an input type.
    pub(super) fn input_field_names(&self, ty: &str) -> BTreeSet<String> {
        self.types
            .get(ty)
            .map_or_else(BTreeSet::new, |t| t.input_fields.clone())
    }

    /// The values of an enum type, deprecated ones excluded.
    pub(super) fn enum_values(&self, name: &str) -> BTreeSet<String> {
        self.types.get(name).map_or_else(BTreeSet::new, |t| {
            t.enum_values
                .iter()
                .filter(|(_, deprecated)| !**deprecated)
                .map(|(v, _)| v.clone())
                .collect()
        })
    }
}

/// Where the list options round trip no longer covers the schema: a
/// field that can be read but is not sent, one that is sent but cannot be
/// read, or a new field that can only be written.
pub(super) fn round_trip_drift(schema: &Schema) -> Vec<String> {
    use super::lists::{COMPARED_SETTINGS, ROUND_TRIP_FIELDS, WRITE_ONLY_FIELDS};
    let ours: BTreeSet<String> = ROUND_TRIP_FIELDS.iter().map(|s| (*s).to_owned()).collect();
    let read = schema.field_names("MediaListTypeOptions");
    let written = schema.input_field_names("MediaListOptionsInput");
    let mut out = Vec::new();
    for f in read.difference(&ours) {
        out.push(format!(
            "MediaListTypeOptions.{f} can be read but is not sent"
        ));
    }
    for f in ours.difference(&read) {
        out.push(format!(
            "{f} is sent but MediaListTypeOptions cannot read it"
        ));
    }
    for f in ours.difference(&written) {
        out.push(format!(
            "{f} is sent but MediaListOptionsInput has no such field"
        ));
    }
    for f in written.difference(&read) {
        if !WRITE_ONLY_FIELDS.contains(&f.as_str()) {
            out.push(format!(
                "MediaListOptionsInput.{f} is new and cannot be read back"
            ));
        }
    }
    let options = schema.field_names("MediaListOptions");
    for s in COMPARED_SETTINGS {
        if !options.contains(s) {
            out.push(format!("MediaListOptions has no {s}"));
        }
    }
    out
}

/// Where the enums the catalogue and the viewer read differ from the
/// adapter's tables: the sets of formats, release statuses, seasons and
/// title languages must be equal (a new value would otherwise read as
/// unknown), every sort value sent must exist, and the account's title
/// language must still be that enum, and the account's profile picture
/// sizes strings: both are decoded leniently, so a change of their type
/// would otherwise read as unknown without a word.
pub(super) fn catalogue_enum_drift(schema: &Schema) -> Vec<String> {
    use super::{
        TITLE_LANGUAGES,
        catalog::{AIRING_SORTS_USED, FORMATS, MEDIA_SORTS_USED, RELEASE_STATUSES, SEASONS},
    };
    fn names<T>(t: &[(&str, T)]) -> BTreeSet<String> {
        t.iter().map(|(n, _)| (*n).to_owned()).collect()
    }
    let mut out = Vec::new();
    for (ty, ours) in [
        ("MediaFormat", names(&FORMATS)),
        ("MediaStatus", names(&RELEASE_STATUSES)),
        ("MediaSeason", names(&SEASONS)),
        ("UserTitleLanguage", names(&TITLE_LANGUAGES)),
    ] {
        let have = schema.enum_values(ty);
        if have != ours {
            out.push(format!("{ty} is now {have:?}"));
        }
    }
    let language = schema.field_type("UserOptions", "titleLanguage");
    if language != Some("UserTitleLanguage") {
        out.push(format!("UserOptions.titleLanguage is now {language:?}"));
    }
    // The profile picture is decoded leniently too: a size that stopped
    // being a string would read as no picture.
    let avatar = schema.field_type("User", "avatar");
    if avatar != Some("UserAvatar") {
        out.push(format!("User.avatar is now {avatar:?}"));
    }
    for size in ["large", "medium"] {
        let ty = schema.field_type("UserAvatar", size);
        if ty != Some("String") {
            out.push(format!("UserAvatar.{size} is now {ty:?}"));
        }
    }
    let sorts = [
        ("MediaSort", MEDIA_SORTS_USED.concat()),
        ("AiringSort", AIRING_SORTS_USED.to_vec()),
    ];
    for (ty, used) in sorts {
        let have = schema.enum_values(ty);
        for v in used {
            if !have.contains(v) {
                out.push(format!("{ty} has no {v}"));
            }
        }
    }
    out
}

/// Where the Discover filters no longer fit the schema: every argument
/// of `Page.media` the adapter sends must still exist, a studio's works
/// must still be listed by page, and the country filter must still take
/// a `CountryCode`. The operation check reports the same for the
/// arguments in use; this list also catches one dropped from the query
/// by mistake, and says which filter it was.
pub(super) fn discover_argument_drift(schema: &Schema) -> Vec<String> {
    use super::catalog::MEDIA_ARGS_USED;
    let mut out = Vec::new();
    let media = schema.field_args("Page", "media");
    for a in MEDIA_ARGS_USED {
        if !media.contains(a) {
            out.push(format!("Page.media has no argument {a}"));
        }
    }
    let studio = schema.field_args("Studio", "media");
    for a in ["page", "perPage", "sort"] {
        if !studio.contains(a) {
            out.push(format!("Studio.media has no argument {a}"));
        }
    }
    if !schema.field_args(&schema.query, "Studio").contains("id") {
        out.push("Query.Studio has no argument id".into());
    }
    if schema.types.get("CountryCode").map(|t| t.kind.as_str()) != Some("SCALAR") {
        out.push("CountryCode is no longer a scalar".into());
    }
    out
}

/// Where entry editing no longer fits the schema: the score formats
/// must be the adapter's table exactly (a new one would read as unknown
/// and block score edits), every `SaveMediaListEntry` argument the
/// adapter may send must exist, and so must the date input's parts, the
/// favourite fields and the toggle's arguments. Variables carry these, so
/// the operation check alone would not see a renamed input field.
pub(super) fn entry_edit_drift(schema: &Schema) -> Vec<String> {
    use super::{SCORE_FORMATS, edit::SAVE_ARGS};
    let mut out = Vec::new();
    let ours: BTreeSet<String> = SCORE_FORMATS.iter().map(|(n, _)| (*n).to_owned()).collect();
    let have = schema.enum_values("ScoreFormat");
    if have != ours {
        out.push(format!("ScoreFormat is now {have:?}"));
    }
    let format = schema.field_type("MediaListOptions", "scoreFormat");
    if format != Some("ScoreFormat") {
        out.push(format!("MediaListOptions.scoreFormat is now {format:?}"));
    }
    let mutation = schema.mutation.clone().unwrap_or_default();
    let save = schema.field_args(&mutation, "SaveMediaListEntry");
    for a in SAVE_ARGS {
        if !save.contains(a) {
            out.push(format!("SaveMediaListEntry has no argument {a}"));
        }
    }
    let date = schema.input_field_names("FuzzyDateInput");
    for part in ["year", "month", "day"] {
        if !date.contains(part) {
            out.push(format!("FuzzyDateInput has no {part}"));
        }
    }
    let score = schema.field_type("MediaList", "score");
    if score != Some("Float") {
        out.push(format!("MediaList.score is now {score:?}"));
    }
    for f in ["isFavourite", "isFavouriteBlocked"] {
        let ty = schema.field_type("Media", f);
        if ty != Some("Boolean") {
            out.push(format!("Media.{f} is now {ty:?}"));
        }
    }
    let toggle = schema.field_args(&mutation, "ToggleFavourite");
    for a in ["animeId", "mangaId"] {
        if !toggle.contains(a) {
            out.push(format!("ToggleFavourite has no argument {a}"));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Operations.

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Name(String),
    Punct(char),
    Num(String),
    Str(String),
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let mut out = Vec::new();
    let mut chars = src.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() || c == ',' {
            chars.next();
        } else if c == '#' {
            for c in chars.by_ref() {
                if c == '\n' {
                    break;
                }
            }
        } else if "{}()[]:$!=".contains(c) {
            out.push(Tok::Punct(c));
            chars.next();
        } else if c == '"' {
            chars.next();
            let mut s = String::new();
            loop {
                match chars.next() {
                    Some('"') => break,
                    Some('\\') => s.push(chars.next().ok_or("unterminated string")?),
                    Some(c) => s.push(c),
                    None => return Err("unterminated string".into()),
                }
            }
            out.push(Tok::Str(s));
        } else if c == '-' || c.is_ascii_digit() {
            let mut s = String::new();
            while let Some(&d) = chars.peek() {
                if d == '-' || d == '.' || d.is_ascii_digit() {
                    s.push(d);
                    chars.next();
                } else {
                    break;
                }
            }
            out.push(Tok::Num(s));
        } else if c == '_' || c.is_ascii_alphabetic() {
            let mut s = String::new();
            while let Some(&d) = chars.peek() {
                if d == '_' || d.is_ascii_alphanumeric() {
                    s.push(d);
                    chars.next();
                } else {
                    break;
                }
            }
            out.push(Tok::Name(s));
        } else {
            return Err(format!("unexpected character {c:?}"));
        }
    }
    Ok(out)
}

#[derive(Debug)]
enum Val {
    Var(String),
    Enum(String),
    Num,
    Str,
}

#[derive(Debug)]
struct Selection {
    name: String,
    args: Vec<(String, Val)>,
    children: Option<Vec<Selection>>,
}

#[derive(Debug)]
struct Operation {
    mutation: bool,
    vars: BTreeMap<String, TypeRef>,
    selections: Vec<Selection>,
}

struct Parser {
    toks: Vec<Tok>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }
    fn next(&mut self) -> Result<Tok, String> {
        let t = self.toks.get(self.at).cloned().ok_or("unexpected end")?;
        self.at += 1;
        Ok(t)
    }
    fn punct(&mut self, c: char) -> Result<(), String> {
        match self.next()? {
            Tok::Punct(p) if p == c => Ok(()),
            t => Err(format!("expected {c:?}, found {t:?}")),
        }
    }
    fn is_punct(&self, c: char) -> bool {
        self.peek() == Some(&Tok::Punct(c))
    }
    fn name(&mut self) -> Result<String, String> {
        match self.next()? {
            Tok::Name(n) => Ok(n),
            t => Err(format!("expected a name, found {t:?}")),
        }
    }

    fn operation(&mut self) -> Result<Operation, String> {
        let mutation = match self.name()?.as_str() {
            "query" => false,
            "mutation" => true,
            other => return Err(format!("unsupported operation {other}")),
        };
        if matches!(self.peek(), Some(Tok::Name(_))) {
            self.name()?;
        }
        let mut vars = BTreeMap::new();
        if self.is_punct('(') {
            self.punct('(')?;
            while !self.is_punct(')') {
                self.punct('$')?;
                let n = self.name()?;
                self.punct(':')?;
                let t = self.type_ref()?;
                if self.is_punct('=') {
                    return Err("variable defaults are not supported".into());
                }
                if vars.insert(n.clone(), t).is_some() {
                    return Err(format!("variable ${n} declared twice"));
                }
            }
            self.punct(')')?;
        }
        let selections = self.selection_set()?;
        if self.peek().is_some() {
            return Err("more than one definition".into());
        }
        Ok(Operation {
            mutation,
            vars,
            selections,
        })
    }

    fn type_ref(&mut self) -> Result<TypeRef, String> {
        let t = if self.is_punct('[') {
            self.punct('[')?;
            let inner = self.type_ref()?;
            self.punct(']')?;
            TypeRef::List(Box::new(inner))
        } else {
            TypeRef::Named(self.name()?)
        };
        if self.is_punct('!') {
            self.punct('!')?;
            return Ok(TypeRef::NonNull(Box::new(t)));
        }
        Ok(t)
    }

    fn selection_set(&mut self) -> Result<Vec<Selection>, String> {
        self.punct('{')?;
        let mut out = Vec::new();
        while !self.is_punct('}') {
            let mut name = self.name()?;
            if self.is_punct(':') {
                // An alias: the field name follows.
                self.punct(':')?;
                name = self.name()?;
            }
            let mut args = Vec::new();
            if self.is_punct('(') {
                self.punct('(')?;
                while !self.is_punct(')') {
                    let a = self.name()?;
                    self.punct(':')?;
                    let v = match self.next()? {
                        Tok::Punct('$') => Val::Var(self.name()?),
                        Tok::Name(n) => Val::Enum(n),
                        Tok::Num(_) => Val::Num,
                        Tok::Str(_) => Val::Str,
                        t @ Tok::Punct(_) => {
                            return Err(format!("unsupported argument value {t:?}"));
                        }
                    };
                    args.push((a, v));
                }
                self.punct(')')?;
            }
            let children = if self.is_punct('{') {
                Some(self.selection_set()?)
            } else {
                None
            };
            out.push(Selection {
                name,
                args,
                children,
            });
        }
        self.punct('}')?;
        if out.is_empty() {
            return Err("empty selection".into());
        }
        Ok(out)
    }
}

fn parse(src: &str) -> Result<Operation, String> {
    Parser {
        toks: lex(src)?,
        at: 0,
    }
    .operation()
}

// ---------------------------------------------------------------------------
// Validation.

/// Every problem found in `src`; empty when it is valid against `schema`.
pub(super) fn validate(schema: &Schema, src: &str) -> Vec<String> {
    let op = match parse(src) {
        Ok(op) => op,
        Err(e) => return vec![format!("parse error: {e}")],
    };
    let mut errors = Vec::new();
    let root = if op.mutation {
        match &schema.mutation {
            Some(m) => m.clone(),
            None => return vec!["the schema has no mutations".into()],
        }
    } else {
        schema.query.clone()
    };
    for (name, t) in &op.vars {
        match schema.types.get(t.base()) {
            Some(td) if matches!(td.kind.as_str(), "SCALAR" | "ENUM" | "INPUT_OBJECT") => {}
            Some(_) => errors.push(format!("${name}: {t} is not an input type")),
            None => errors.push(format!("${name}: unknown type {t}")),
        }
    }
    let mut used = BTreeSet::new();
    check_selections(
        schema,
        &op,
        &root,
        &op.selections,
        &root,
        &mut used,
        &mut errors,
    );
    for name in op.vars.keys() {
        if !used.contains(name) {
            errors.push(format!("${name} is declared but not used"));
        }
    }
    errors
}

fn check_selections(
    schema: &Schema,
    op: &Operation,
    parent: &str,
    selections: &[Selection],
    path: &str,
    used: &mut BTreeSet<String>,
    errors: &mut Vec<String>,
) {
    let Some(pt) = schema.types.get(parent) else {
        errors.push(format!("{path}: unknown type {parent}"));
        return;
    };
    for sel in selections {
        let here = format!("{path}.{}", sel.name);
        if sel.name == "__typename" {
            continue;
        }
        let Some(field) = pt.fields.get(&sel.name) else {
            errors.push(format!("{here}: no such field on {parent}"));
            continue;
        };
        if field.deprecated {
            errors.push(format!("{here}: deprecated"));
        }
        for (name, val) in &sel.args {
            let Some(arg) = field.args.get(name) else {
                errors.push(format!("{here}({name}): no such argument"));
                continue;
            };
            check_value(schema, op, &here, name, arg, val, used, errors);
        }
        for (name, arg) in &field.args {
            let required = matches!(arg.ty, TypeRef::NonNull(_)) && !arg.has_default;
            if required && !sel.args.iter().any(|(a, _)| a == name) {
                errors.push(format!("{here}: required argument {name} missing"));
            }
        }
        let base = field.ty.base();
        let composite = schema
            .types
            .get(base)
            .is_some_and(|t| matches!(t.kind.as_str(), "OBJECT" | "INTERFACE" | "UNION"));
        match (&sel.children, composite) {
            (Some(children), true) => {
                check_selections(schema, op, base, children, &here, used, errors);
            }
            (None, true) => errors.push(format!("{here}: {base} needs a selection")),
            (Some(_), false) => errors.push(format!("{here}: {base} takes no selection")),
            (None, false) => {}
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "test-only helper")]
fn check_value(
    schema: &Schema,
    op: &Operation,
    here: &str,
    name: &str,
    arg: &Arg,
    val: &Val,
    used: &mut BTreeSet<String>,
    errors: &mut Vec<String>,
) {
    let base = arg.ty.base();
    match val {
        Val::Var(v) => {
            used.insert(v.clone());
            match op.vars.get(v) {
                None => errors.push(format!("{here}({name}): ${v} is not declared")),
                Some(t) => {
                    // A variable fits when its type is the argument's, or
                    // the non-null form of a nullable argument.
                    let fits =
                        *t == arg.ty || matches!(t, TypeRef::NonNull(inner) if **inner == arg.ty);
                    if !fits {
                        errors.push(format!(
                            "{here}({name}): ${v} is {t}, the argument is {}",
                            arg.ty
                        ));
                    }
                }
            }
        }
        Val::Enum(e) => match schema.types.get(base) {
            Some(t) if t.kind == "ENUM" => match t.enum_values.get(e) {
                None => errors.push(format!("{here}({name}): {e} is not a value of {base}")),
                Some(true) => errors.push(format!("{here}({name}): {e} is deprecated")),
                Some(false) => {}
            },
            _ if base == "Boolean" && (e == "true" || e == "false") => {}
            _ => errors.push(format!("{here}({name}): {e} given for {}", arg.ty)),
        },
        Val::Num => {
            if !matches!(base, "Int" | "Float") {
                errors.push(format!("{here}({name}): a number given for {}", arg.ty));
            }
        }
        Val::Str => {
            if !matches!(base, "String" | "ID") {
                errors.push(format!("{here}({name}): a string given for {}", arg.ty));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn named(kind: &str, name: &str) -> Value {
        json!({ "kind": kind, "name": name, "ofType": null })
    }
    #[expect(
        clippy::needless_pass_by_value,
        reason = "reads better in the json! tree"
    )]
    fn non_null(inner: Value) -> Value {
        json!({ "kind": "NON_NULL", "name": null, "ofType": inner })
    }
    #[expect(
        clippy::needless_pass_by_value,
        reason = "reads better in the json! tree"
    )]
    fn field(name: &str, ty: Value, args: Value) -> Value {
        json!({ "name": name, "isDeprecated": false, "args": args, "type": ty })
    }

    /// A small fictional schema with the shapes the checks care about.
    fn schema() -> Schema {
        let data = json!({ "__schema": {
            "queryType": { "name": "Query" },
            "mutationType": { "name": "Mutation" },
            "types": [
                { "name": "Query", "kind": "OBJECT", "enumValues": null, "fields": [
                    field("Work", named("OBJECT", "Work"), json!([
                        { "name": "id", "defaultValue": null, "type": named("SCALAR", "Int") },
                        { "name": "kind", "defaultValue": null, "type": named("ENUM", "Kind") },
                    ])),
                    field("Needs", named("SCALAR", "Int"), json!([
                        { "name": "x", "defaultValue": null, "type": non_null(named("SCALAR", "Int")) },
                    ])),
                    { "name": "Old", "isDeprecated": true, "args": [], "type": named("SCALAR", "Int") },
                ]},
                { "name": "Mutation", "kind": "OBJECT", "enumValues": null, "fields": [
                    field("Save", named("SCALAR", "Int"), json!([
                        { "name": "id", "defaultValue": null, "type": named("SCALAR", "Int") },
                    ])),
                ]},
                { "name": "Work", "kind": "OBJECT", "enumValues": null, "fields": [
                    field("id", non_null(named("SCALAR", "Int")), json!([])),
                    field("name", named("SCALAR", "String"), json!([
                        { "name": "style", "defaultValue": "PLAIN", "type": named("ENUM", "Style") },
                    ])),
                    field("child", named("OBJECT", "Work"), json!([])),
                ]},
                { "name": "Kind", "kind": "ENUM", "fields": null,
                  "enumValues": [{ "name": "A", "isDeprecated": false }, { "name": "B", "isDeprecated": true }] },
                { "name": "Style", "kind": "ENUM", "fields": null,
                  "enumValues": [{ "name": "PLAIN", "isDeprecated": false }] },
                { "name": "Int", "kind": "SCALAR", "enumValues": null, "fields": null },
                { "name": "String", "kind": "SCALAR", "enumValues": null, "fields": null },
            ]
        }});
        Schema::from_introspection(&data).unwrap()
    }

    fn errors(src: &str) -> Vec<String> {
        validate(&schema(), src)
    }

    #[test]
    fn a_valid_operation_passes() {
        let e = errors(
            "query Q($id: Int!, $k: Kind) { Work(id: $id, kind: $k) { id name(style: PLAIN) child { id __typename } } }",
        );
        assert!(e.is_empty(), "{e:?}");
        assert_eq!(
            errors("mutation M($id: Int) { Save(id: $id) }"),
            Vec::<String>::new()
        );
        assert_eq!(
            errors("query { w: Work(id: 3, kind: A) { id } }"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn each_kind_of_mistake_is_reported() {
        let cases = [
            ("query { Work { nope } }", "no such field"),
            ("query { Work(nope: 1) { id } }", "no such argument"),
            (
                "query Q($id: String) { Work(id: $id) { id } }",
                "is String, the argument is Int",
            ),
            ("query { Work(id: $id) { id } }", "is not declared"),
            ("query Q($id: Int) { Work { id } }", "declared but not used"),
            (
                "query Q($id: Nope) { Work(id: $id) { id } }",
                "unknown type",
            ),
            ("query { Work }", "needs a selection"),
            ("query { Work { id { x } } }", "takes no selection"),
            ("query { Needs }", "required argument x missing"),
            ("query { Work(kind: C) { id } }", "C is not a value of Kind"),
            ("query { Work(kind: B) { id } }", "B is deprecated"),
            ("query { Work(id: \"x\") { id } }", "a string given"),
            ("query { Old }", "deprecated"),
            ("subscription { Work { id } }", "unsupported operation"),
            ("query { Work { ...F } }", "parse error"),
        ];
        for (src, want) in cases {
            let e = errors(src);
            assert!(e.iter().any(|m| m.contains(want)), "{src}: {e:?}");
        }
    }

    #[test]
    fn a_nullable_variable_cannot_feed_a_required_argument() {
        let e = errors("query Q($x: Int) { Needs(x: $x) }");
        assert!(
            e.iter().any(|m| m.contains("is Int, the argument is Int!")),
            "{e:?}"
        );
        assert_eq!(
            errors("query Q($x: Int!) { Needs(x: $x) }"),
            Vec::<String>::new()
        );
    }

    fn list_options_schema(read: &[&str], written: &[&str]) -> Schema {
        let fields = |names: &[&str]| -> Vec<Value> {
            names
                .iter()
                .map(|n| field(n, named("SCALAR", "String"), json!([])))
                .collect()
        };
        let input: Vec<Value> = written.iter().map(|n| json!({ "name": n })).collect();
        let data = json!({ "__schema": {
            "queryType": { "name": "Query" },
            "mutationType": null,
            "types": [
                { "name": "Query", "kind": "OBJECT", "enumValues": null, "fields": [] },
                { "name": "MediaListTypeOptions", "kind": "OBJECT", "enumValues": null,
                  "fields": fields(read) },
                { "name": "MediaListOptions", "kind": "OBJECT", "enumValues": null,
                  "fields": fields(&["scoreFormat", "rowOrder", "animeList", "mangaList"]) },
                { "name": "MediaListOptionsInput", "kind": "INPUT_OBJECT", "enumValues": null,
                  "fields": null, "inputFields": input },
            ]
        }});
        Schema::from_introspection(&data).unwrap()
    }

    #[test]
    fn the_round_trip_check_catches_each_kind_of_new_field() {
        use super::super::lists::ROUND_TRIP_FIELDS as OURS;
        let with = |extra: &'static str| -> Vec<&'static str> {
            OURS.iter().copied().chain([extra]).collect()
        };
        // Today's shape: our fields both ways, plus the write-only theme.
        let ok = list_options_schema(&OURS, &with("theme"));
        assert_eq!(round_trip_drift(&ok), Vec::<String>::new());
        // A new field on both sides that we would not send.
        let both = list_options_schema(&with("newToggle"), &with("newToggle"));
        assert_eq!(
            round_trip_drift(&both),
            vec!["MediaListTypeOptions.newToggle can be read but is not sent"]
        );
        // A field we send that can no longer be read.
        let gone = list_options_schema(&OURS[1..], &OURS);
        assert_eq!(
            round_trip_drift(&gone),
            vec![
                "sectionOrder is sent but MediaListTypeOptions cannot read it",
                "MediaListOptionsInput.sectionOrder is new and cannot be read back",
            ]
        );
        // A new write-only field.
        let blind = list_options_schema(&OURS, &with("hidden"));
        assert_eq!(
            round_trip_drift(&blind),
            vec!["MediaListOptionsInput.hidden is new and cannot be read back"]
        );
    }

    #[test]
    fn the_selection_sends_exactly_the_round_trip_fields() {
        let selected: Vec<&str> = super::super::queries::TYPE_OPTION_FIELDS
            .split_whitespace()
            .collect();
        assert_eq!(selected, super::super::lists::ROUND_TRIP_FIELDS);
    }

    fn firsts<T>(t: &[(&'static str, T)]) -> Vec<&'static str> {
        t.iter().map(|(n, _)| *n).collect()
    }

    fn enums_schema(drop: &str) -> Schema {
        enums_schema_with(drop, named("ENUM", "UserTitleLanguage"))
    }

    /// [`enums_schema`] with `UserOptions.titleLanguage` of type `language`.
    fn enums_schema_with(drop: &str, language: Value) -> Schema {
        use super::super::{
            TITLE_LANGUAGES,
            catalog::{AIRING_SORTS_USED, FORMATS, MEDIA_SORTS_USED, RELEASE_STATUSES, SEASONS},
        };
        let values = |names: Vec<&str>| -> Vec<Value> {
            names
                .into_iter()
                .filter(|n| *n != drop)
                .map(|n| json!({ "name": n, "isDeprecated": false }))
                .collect()
        };
        let enum_type = |name: &str, v: Vec<Value>| json!({ "name": name, "kind": "ENUM", "fields": null, "enumValues": v });
        let data = json!({ "__schema": {
            "queryType": { "name": "Query" },
            "mutationType": null,
            "types": [
                { "name": "Query", "kind": "OBJECT", "enumValues": null, "fields": [] },
                { "name": "UserOptions", "kind": "OBJECT", "enumValues": null,
                  "fields": [field("titleLanguage", language, json!([]))] },
                { "name": "User", "kind": "OBJECT", "enumValues": null,
                  "fields": [field("avatar", named("OBJECT", "UserAvatar"), json!([]))] },
                { "name": "UserAvatar", "kind": "OBJECT", "enumValues": null,
                  "fields": [
                      field("large", named("SCALAR", "String"), json!([])),
                      field("medium", named("SCALAR", "String"), json!([])),
                  ] },
                enum_type("MediaFormat", values(firsts(&FORMATS))),
                enum_type("MediaStatus", values(firsts(&RELEASE_STATUSES))),
                enum_type("MediaSeason", values(firsts(&SEASONS))),
                enum_type("UserTitleLanguage", values(firsts(&TITLE_LANGUAGES))),
                enum_type("MediaSort", values(MEDIA_SORTS_USED.concat())),
                enum_type("AiringSort", values(AIRING_SORTS_USED.to_vec())),
            ]
        }});
        Schema::from_introspection(&data).unwrap()
    }

    #[test]
    fn the_catalogue_enum_check_catches_drift() {
        assert_eq!(
            catalogue_enum_drift(&enums_schema("")),
            Vec::<String>::new()
        );
        let e = catalogue_enum_drift(&enums_schema("ONE_SHOT"));
        assert_eq!(e.len(), 1);
        assert!(e[0].starts_with("MediaFormat is now"), "{e:?}");
        assert_eq!(
            catalogue_enum_drift(&enums_schema("TRENDING_DESC")),
            vec!["MediaSort has no TRENDING_DESC"]
        );
        assert_eq!(
            catalogue_enum_drift(&enums_schema("TIME")),
            vec!["AiringSort has no TIME"]
        );
        assert!(catalogue_enum_drift(&enums_schema("HIATUS"))[0].starts_with("MediaStatus"));
        assert!(catalogue_enum_drift(&enums_schema("FALL"))[0].starts_with("MediaSeason"));
        assert!(
            catalogue_enum_drift(&enums_schema("NATIVE_STYLISED"))[0]
                .starts_with("UserTitleLanguage")
        );
        // A non-null wrapper is the same type; a scalar or a missing field
        // is drift.
        assert_eq!(
            catalogue_enum_drift(&enums_schema_with(
                "",
                non_null(named("ENUM", "UserTitleLanguage"))
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            catalogue_enum_drift(&enums_schema_with("", named("SCALAR", "String"))),
            vec![r#"UserOptions.titleLanguage is now Some("String")"#]
        );
        let mut no_field = enums_schema("");
        no_field.types.remove("UserOptions");
        assert_eq!(
            catalogue_enum_drift(&no_field),
            vec!["UserOptions.titleLanguage is now None"]
        );
        // The profile picture: its type and the type of each size read.
        let mut no_avatar = enums_schema("");
        no_avatar.types.remove("User");
        assert_eq!(
            catalogue_enum_drift(&no_avatar),
            vec!["User.avatar is now None"]
        );
        let mut no_sizes = enums_schema("");
        no_sizes.types.remove("UserAvatar");
        assert_eq!(
            catalogue_enum_drift(&no_sizes),
            vec![
                "UserAvatar.large is now None",
                "UserAvatar.medium is now None"
            ]
        );
    }

    /// A schema with `Page.media`, `Studio.media` and `Query.Studio`
    /// taking the arguments sent, less `drop`.
    fn arguments_schema(drop: &str) -> Schema {
        use super::super::catalog::MEDIA_ARGS_USED;
        let args = |names: &[&str]| -> Value {
            names
                .iter()
                .filter(|n| **n != drop)
                .map(|n| json!({ "name": n, "defaultValue": null, "type": named("SCALAR", "Int") }))
                .collect()
        };
        let data = json!({ "__schema": {
            "queryType": { "name": "Query" },
            "mutationType": null,
            "types": [
                { "name": "Query", "kind": "OBJECT", "enumValues": null,
                  "fields": [field("Studio", named("OBJECT", "Studio"), args(&["id"]))] },
                { "name": "Page", "kind": "OBJECT", "enumValues": null,
                  "fields": [field("media", named("OBJECT", "Media"), args(&MEDIA_ARGS_USED))] },
                { "name": "Studio", "kind": "OBJECT", "enumValues": null,
                  "fields": [field("media", named("OBJECT", "MediaConnection"),
                                   args(&["page", "perPage", "sort"]))] },
                { "name": "CountryCode", "kind": if drop == "CountryCode" { "ENUM" } else { "SCALAR" },
                  "enumValues": null, "fields": null },
            ]
        }});
        Schema::from_introspection(&data).unwrap()
    }

    #[test]
    fn the_discover_argument_check_catches_drift() {
        assert_eq!(
            discover_argument_drift(&arguments_schema("")),
            Vec::<String>::new()
        );
        for (drop, want) in [
            ("format_in", "Page.media has no argument format_in"),
            ("status_in", "Page.media has no argument status_in"),
            ("genre_not_in", "Page.media has no argument genre_not_in"),
            ("tag_not_in", "Page.media has no argument tag_not_in"),
            (
                "minimumTagRank",
                "Page.media has no argument minimumTagRank",
            ),
            (
                "countryOfOrigin",
                "Page.media has no argument countryOfOrigin",
            ),
            ("source_in", "Page.media has no argument source_in"),
            (
                "episodes_greater",
                "Page.media has no argument episodes_greater",
            ),
            (
                "duration_lesser",
                "Page.media has no argument duration_lesser",
            ),
            (
                "chapters_greater",
                "Page.media has no argument chapters_greater",
            ),
            (
                "volumes_lesser",
                "Page.media has no argument volumes_lesser",
            ),
            ("onList", "Page.media has no argument onList"),
            ("id_in", "Page.media has no argument id_in"),
            ("perPage", "Studio.media has no argument perPage"),
            ("id", "Query.Studio has no argument id"),
            ("CountryCode", "CountryCode is no longer a scalar"),
        ] {
            assert_eq!(
                discover_argument_drift(&arguments_schema(drop)),
                vec![want],
                "{drop}"
            );
        }
    }

    /// Every variable `MEDIA_PAGE` declares feeds one argument the drift
    /// list knows, and every argument the list knows is in the query.
    #[test]
    fn the_media_page_sends_exactly_the_listed_arguments() {
        use super::super::{catalog::MEDIA_ARGS_USED, queries::MEDIA_PAGE};
        let op = parse(MEDIA_PAGE).unwrap();
        let page = op
            .selections
            .iter()
            .find(|s| s.name == "Page")
            .expect("a Page");
        let media = page
            .children
            .iter()
            .flatten()
            .find(|s| s.name == "media")
            .expect("a media field");
        let sent: BTreeSet<&str> = media.args.iter().map(|(n, _)| n.as_str()).collect();
        let listed: BTreeSet<&str> = MEDIA_ARGS_USED.into_iter().collect();
        assert_eq!(sent, listed);
    }

    #[test]
    fn the_save_sends_exactly_the_listed_arguments() {
        use super::super::{edit::SAVE_ARGS, queries::SAVE_ENTRY};
        let op = parse(SAVE_ENTRY).unwrap();
        let save = op
            .selections
            .iter()
            .find(|s| s.name == "SaveMediaListEntry")
            .expect("a save");
        let sent: BTreeSet<&str> = save.args.iter().map(|(n, _)| n.as_str()).collect();
        let listed: BTreeSet<&str> = SAVE_ARGS.into_iter().collect();
        assert_eq!(sent, listed);
    }

    /// A fictional schema with what entry editing needs, less whatever is
    /// named `drop` (a field, an argument, an input field or an enum value).
    fn editing_schema(drop: &str) -> Schema {
        use super::super::{SCORE_FORMATS, edit::SAVE_ARGS};
        let keep = |n: &str| n != drop;
        let args = |names: &[&str]| -> Value {
            names
                .iter()
                .filter(|n| keep(n))
                .map(|a| json!({ "name": a, "defaultValue": null, "type": named("SCALAR", "Int") }))
                .collect()
        };
        let pick = |f: Vec<(&str, Value)>| -> Value {
            f.into_iter()
                .filter(|(n, _)| keep(n))
                .map(|(_, v)| v)
                .collect()
        };
        let formats: Vec<Value> = SCORE_FORMATS
            .iter()
            .map(|(n, _)| *n)
            .filter(|n| keep(n))
            .map(|n| json!({ "name": n, "isDeprecated": false }))
            .collect();
        let parts: Vec<Value> = ["year", "month", "day"]
            .iter()
            .filter(|n| keep(n))
            .map(|n| json!({ "name": n }))
            .collect();
        let mutation = pick(vec![
            (
                "SaveMediaListEntry",
                field(
                    "SaveMediaListEntry",
                    named("OBJECT", "MediaList"),
                    args(&SAVE_ARGS),
                ),
            ),
            (
                "ToggleFavourite",
                field(
                    "ToggleFavourite",
                    named("OBJECT", "Favourites"),
                    args(&["animeId", "mangaId", "characterId"]),
                ),
            ),
        ]);
        let options = pick(vec![(
            "scoreFormat",
            field("scoreFormat", named("ENUM", "ScoreFormat"), json!([])),
        )]);
        let list = pick(vec![(
            "score",
            field("score", named("SCALAR", "Float"), json!([])),
        )]);
        let media = pick(vec![
            (
                "isFavourite",
                field(
                    "isFavourite",
                    non_null(named("SCALAR", "Boolean")),
                    json!([]),
                ),
            ),
            (
                "isFavouriteBlocked",
                field("isFavouriteBlocked", named("SCALAR", "Boolean"), json!([])),
            ),
        ]);
        let data = json!({ "__schema": {
            "queryType": { "name": "Query" },
            "mutationType": { "name": "Mutation" },
            "types": [
                { "name": "Query", "kind": "OBJECT", "enumValues": null, "fields": [] },
                { "name": "Mutation", "kind": "OBJECT", "enumValues": null, "fields": mutation },
                { "name": "ScoreFormat", "kind": "ENUM", "fields": null, "enumValues": formats },
                { "name": "MediaListOptions", "kind": "OBJECT", "enumValues": null,
                  "fields": options },
                { "name": "MediaList", "kind": "OBJECT", "enumValues": null, "fields": list },
                { "name": "Media", "kind": "OBJECT", "enumValues": null, "fields": media },
                { "name": "FuzzyDateInput", "kind": "INPUT_OBJECT", "enumValues": null,
                  "fields": null, "inputFields": parts },
            ]
        }});
        Schema::from_introspection(&data).unwrap()
    }

    #[test]
    fn the_entry_edit_check_catches_drift() {
        assert_eq!(entry_edit_drift(&editing_schema("")), Vec::<String>::new());
        for (drop, says) in [
            ("POINT_3", "ScoreFormat is now"),
            ("scoreFormat", "MediaListOptions.scoreFormat is now None"),
            ("notes", "SaveMediaListEntry has no argument notes"),
            ("scoreRaw", "SaveMediaListEntry has no argument scoreRaw"),
            (
                "completedAt",
                "SaveMediaListEntry has no argument completedAt",
            ),
            ("day", "FuzzyDateInput has no day"),
            ("score", "MediaList.score is now None"),
            ("isFavourite", "Media.isFavourite is now None"),
            ("mangaId", "ToggleFavourite has no argument mangaId"),
        ] {
            let drift = entry_edit_drift(&editing_schema(drop));
            assert!(
                drift.iter().any(|d| d.starts_with(says)),
                "{drop}: {drift:?}"
            );
        }
    }

    #[test]
    fn our_operations_parse() {
        let ours = super::super::queries::ALL
            .iter()
            .chain(super::super::details::QUERIES.iter())
            .chain(super::super::chain::QUERIES.iter());
        for (name, src) in ours {
            parse(src).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }
}

/// Read-only checks against the live API, without a token. Opt-in:
/// `TRACKER_LIVE_TESTS=1 cargo test -p tracker -- --ignored live_`.
#[cfg(test)]
mod live {
    use std::collections::BTreeSet;

    use serde_json::json;

    use super::*;
    use crate::{
        AccessToken, Error, MediaKind, Tracker,
        anilist::{
            Client, ClientIds, GRAPHQL_URL, INITIAL_LIMIT_PER_MIN, STATUS_NAMES, details, queries,
        },
        http::{Http, Settings},
    };

    fn enabled() -> bool {
        let on = std::env::var_os("TRACKER_LIVE_TESTS").is_some_and(|v| v == "1");
        if !on {
            eprintln!("skipped: set TRACKER_LIVE_TESTS=1 to run against the live API");
        }
        on
    }

    #[test]
    #[ignore = "live API; set TRACKER_LIVE_TESTS=1"]
    fn live_queries_match_the_schema() {
        if !enabled() {
            return;
        }
        let http = Http::new(GRAPHQL_URL, INITIAL_LIMIT_PER_MIN, Settings::default());
        let r = http
            .post_json(&json!({ "query": INTROSPECTION }), None)
            .expect("introspection request");
        assert_eq!(r.status, 200, "introspection refused");
        let body = r.body.expect("introspection body");
        let schema = Schema::from_introspection(&body["data"]).expect("introspection result");

        let mut failures = Vec::new();
        // The work page's reads live in their own file, checked the same.
        let ours = queries::ALL
            .iter()
            .chain(details::QUERIES.iter())
            .chain(crate::anilist::chain::QUERIES.iter());
        for (name, src) in ours {
            for e in validate(&schema, src) {
                failures.push(format!("{name}: {e}"));
            }
        }
        let want: BTreeSet<String> = STATUS_NAMES.iter().map(|s| (*s).to_owned()).collect();
        let have = schema.enum_values("MediaListStatus");
        if have != want {
            failures.push(format!("MediaListStatus is now {have:?}"));
        }
        // SET_LIST_OPTIONS sends whole input objects in variables, which
        // the operation check cannot see.
        failures.extend(round_trip_drift(&schema));
        failures.extend(catalogue_enum_drift(&schema));
        failures.extend(discover_argument_drift(&schema));
        failures.extend(details::enum_drift(&schema));
        failures.extend(entry_edit_drift(&schema));
        let kinds = schema.enum_values("MediaType");
        if !(kinds.contains("ANIME") && kinds.contains("MANGA")) {
            failures.push(format!("MediaType is now {kinds:?}"));
        }
        assert!(
            failures.is_empty(),
            "schema drift:\n{}",
            failures.join("\n")
        );
    }

    #[test]
    #[ignore = "live API; set TRACKER_LIVE_TESTS=1"]
    fn live_catalogue_reads_decode() {
        use crate::{
            AdultContent, AiringQuery, AiringScope, BrowseQuery, DiscoverFilters, DiscoverList,
            PageRequest, SearchQuery, TimeRange,
        };
        if !enabled() {
            return;
        }
        let client = Client::new(ClientIds::default());
        let genres = client.genres().expect("genres");
        assert!(!genres.is_empty(), "no genres");

        let mut q = BrowseQuery {
            kind: Some(MediaKind::Anime),
            list: DiscoverList::Trending,
            filters: DiscoverFilters::default(),
            adult: AdultContent::Exclude,
            page: PageRequest::first(5),
        };
        let trending = client.browse(None, &q).expect("trending");
        assert_eq!(trending.items.len(), 5);
        assert!(trending.has_next);
        assert!(
            trending
                .items
                .iter()
                .all(|c| c.media.is_adult == Some(false))
        );
        // Images on an unlisted host would be dropped silently: some cover
        // must survive, or the allowlist is out of date.
        assert!(
            trending.items.iter().any(|c| c.cover.large.is_some()),
            "every cover was dropped; check IMAGE_HOSTS"
        );

        // The year filter's bounds keep exactly that year.
        q.list = DiscoverList::AllTimeTop;
        q.kind = Some(MediaKind::Manga);
        q.filters.year = Some(2020);
        let top = client.browse(None, &q).expect("top of a year");
        assert_ne!(top.items.len(), 0, "no works of 2020");
        for c in &top.items {
            assert_eq!(c.media.start_year, Some(2020), "{:?}", c.media.id);
        }

        // The work pages of the trending works: at least one must have a
        // synopsis, so the markup check below is never skipped.
        let mut checked = 0;
        for card in &trending.items {
            let d = client
                .media_details(None, MediaKind::Anime, card.media.id, AdultContent::Exclude)
                .expect("details");
            assert_eq!(d.card.media.id, card.media.id);
            assert_eq!(d.list_entry, None);
            let Some(s) = &d.synopsis else { continue };
            assert!(
                !s.contains("<br") && !s.contains("<i>") && !s.contains("</"),
                "markup left: {s}"
            );
            assert!(
                !s.contains("&lt;") && !s.contains("&amp;"),
                "undecoded: {s}"
            );
            checked += 1;
            break;
        }
        assert_eq!(checked, 1, "no trending work has a synopsis");

        let search = client
            .search_page(
                None,
                &SearchQuery {
                    kind: MediaKind::Manga,
                    text: "a".into(),
                    adult: AdultContent::Exclude,
                    page: PageRequest::first(5),
                },
            )
            .expect("search page");
        assert_ne!(search.items.len(), 0, "a search for \"a\" found nothing");

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let range = TimeRange {
            start: now,
            end: now + 7 * 86_400,
        };
        let week = client
            .airing(
                None,
                &AiringQuery {
                    range,
                    scope: AiringScope::All,
                    adult: AdultContent::Include,
                    page: PageRequest::first(10),
                },
            )
            .expect("airing");
        assert!(!week.items.is_empty(), "nothing airs in a week");
        let mut last = 0;
        for e in &week.items {
            assert!((range.start..range.end).contains(&e.airing_at));
            assert!(e.airing_at >= last, "not in time order");
            last = e.airing_at;
        }
    }

    #[test]
    #[ignore = "live API; set TRACKER_LIVE_TESTS=1"]
    fn live_discover_filters_decode() {
        use crate::{AdultContent, BrowseQuery, DiscoverFilters, DiscoverList, PageRequest};
        if !enabled() {
            return;
        }
        let client = Client::new(ClientIds::default());
        let genres = client.genres().expect("genres");
        let tags = client.tags().expect("tags");
        assert!(tags.iter().any(|t| !t.adult), "no tag allowed to everyone");
        // Several genres, a tag, a status, a search and a sort of its own.
        let tag = tags.iter().find(|t| !t.adult).map(|t| t.name.clone());
        let narrowed = BrowseQuery {
            kind: Some(MediaKind::Anime),
            list: DiscoverList::Browse,
            filters: DiscoverFilters {
                sort: Some(crate::DiscoverSort::Newest),
                status: Some(crate::ReleaseStatus::Finished),
                genres: genres
                    .iter()
                    .filter(|g| !g.adult_only)
                    .take(1)
                    .map(|g| g.name.clone())
                    .collect(),
                tags: tag.into_iter().collect(),
                ..DiscoverFilters::default()
            },
            adult: AdultContent::Exclude,
            page: PageRequest::first(5),
        };
        client.browse(None, &narrowed).expect("a narrowed list");
        let mut searched = narrowed.clone();
        searched.filters = DiscoverFilters {
            sort: Some(crate::DiscoverSort::Relevance),
            search: Some("a".into()),
            ..DiscoverFilters::default()
        };
        client.browse(None, &searched).expect("a searched list");
        // The newest works with no status asked (announced ones left out),
        // by an English title order, and both kinds in one list.
        let mut newest = narrowed.clone();
        newest.filters = DiscoverFilters {
            sort: Some(crate::DiscoverSort::Newest),
            ..DiscoverFilters::default()
        };
        let page = client.browse(None, &newest).expect("the newest list");
        assert!(
            page.items
                .iter()
                .all(|c| c.status != Some(crate::ReleaseStatus::NotYetReleased)),
            "an announced work in the newest list"
        );
        let mut titled = newest.clone();
        titled.filters.sort = Some(crate::DiscoverSort::Title(crate::TitleOrder::English));
        client
            .browse(None, &titled)
            .expect("an English title order");
        let mixed = BrowseQuery {
            kind: None,
            list: DiscoverList::Trending,
            filters: DiscoverFilters::default(),
            ..narrowed
        };
        client.browse(None, &mixed).expect("a mixed list");
        // Every advanced filter at once, narrowed to one studio's works.
        let ids = client
            .studio_media(None, crate::StudioId(4), PageRequest::first(25))
            .expect("a studio's works");
        assert!(!ids.items.is_empty(), "a studio without works");
        let range = |min, max| crate::CountRange {
            min: Some(min),
            max: Some(max),
        };
        let advanced = BrowseQuery {
            kind: Some(MediaKind::Anime),
            list: DiscoverList::Browse,
            filters: DiscoverFilters {
                formats: vec![crate::MediaFormat::Tv, crate::MediaFormat::Movie],
                statuses: vec![crate::ReleaseStatus::Finished],
                genres_excluded: vec!["Comedy".into()],
                country: Some(crate::Country::Japan),
                sources: vec![
                    crate::SourceMaterial::Original,
                    crate::SourceMaterial::Manga,
                ],
                years: range(1990, 2030),
                episodes: range(1, 200),
                duration: range(1, 200),
                min_tag_rank: Some(50),
                ids: Some(ids.items),
                ..DiscoverFilters::default()
            },
            adult: AdultContent::Exclude,
            page: PageRequest::first(5),
        };
        client
            .browse(None, &advanced)
            .expect("every advanced filter");
    }

    #[test]
    #[ignore = "live API; set TRACKER_LIVE_TESTS=1"]
    fn live_public_reads_decode() {
        if !enabled() {
            return;
        }
        let client = Client::new(ClientIds::default());
        // A one-letter search matches something; no title is written here.
        let found = client.search(None, MediaKind::Manga, "a").expect("search");
        assert!(!found.is_empty(), "a search for \"a\" found nothing");
        let first = &found[0];
        assert_eq!(first.kind, MediaKind::Manga);
        let again = client
            .media(None, MediaKind::Manga, first.id)
            .expect("media by id");
        assert_eq!(again.id, first.id);
        assert_eq!(again.title, first.title);
        // Without a token there is no list, so the entry lookup must say
        // "not in the list" with a null, not an error.
        let v: serde_json::Value = client
            .run(
                queries::ENTRY,
                &json!({ "mediaId": first.id.0, "type": "MANGA" }),
                None,
            )
            .expect("entry lookup");
        assert_eq!(v["Media"]["mediaListEntry"], serde_json::Value::Null);
    }

    #[test]
    #[ignore = "live API; set TRACKER_LIVE_TESTS=1"]
    fn live_a_fictional_token_means_log_in_again() {
        if !enabled() {
            return;
        }
        let client = Client::new(ClientIds::default());
        let token = AccessToken::parse("FICTIONAL.not-a-real-token.0000").unwrap();
        assert_eq!(client.viewer(&token), Err(Error::Unauthorized));
    }
}
