// SPDX-FileCopyrightText: 2026 The Teno contributors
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

    #[test]
    fn our_operations_parse() {
        for (name, src) in super::super::queries::ALL {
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
        anilist::{Client, ClientIds, GRAPHQL_URL, INITIAL_LIMIT_PER_MIN, STATUS_NAMES, queries},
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
        for (name, src) in queries::ALL {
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
