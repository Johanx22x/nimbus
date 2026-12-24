// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A strict, bounded bencode decoder (BEP 3).
//!
//! Every value borrows from the input. Nesting depth and the number of
//! values are capped, integers must be canonical (`i0e`, no leading zeros,
//! no `-0`) and fit an `i64`, string lengths must be canonical and fit the
//! input, a dictionary may not repeat a key, and nothing may follow the
//! top-level value. Dictionaries keep the raw bytes they were read from,
//! so the info hash is computed over exactly what was received.

use std::fmt;

/// Deepest nesting accepted. A metainfo file needs 6 at most (v2 file
/// trees add one level per path component, capped separately).
pub(crate) const MAX_DEPTH: usize = 48;

/// Most values in one document. Bounds memory to tens of MiB whatever the
/// input: a 10,000-file torrent needs about 200,000.
pub(crate) const MAX_VALUES: usize = 500_000;

/// A decoded value, borrowing from the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Value<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<Value<'a>>),
    Dict(Dict<'a>),
}

/// A dictionary: its entries in input order and its raw encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Dict<'a> {
    pub(crate) entries: Vec<(&'a [u8], Value<'a>)>,
    pub(crate) raw: &'a [u8],
}

impl<'a> Dict<'a> {
    pub(crate) fn get(&self, key: &str) -> Option<&Value<'a>> {
        self.entries
            .iter()
            .find(|(k, _)| *k == key.as_bytes())
            .map(|(_, v)| v)
    }
}

impl<'a> Value<'a> {
    pub(crate) fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(i) => Some(*i),
            _ => None,
        }
    }

    pub(crate) fn as_bytes(&self) -> Option<&'a [u8]> {
        match self {
            Self::Bytes(b) => Some(b),
            _ => None,
        }
    }

    pub(crate) fn as_list(&self) -> Option<&[Value<'a>]> {
        match self {
            Self::List(l) => Some(l),
            _ => None,
        }
    }

    pub(crate) fn as_dict(&self) -> Option<&Dict<'a>> {
        match self {
            Self::Dict(d) => Some(d),
            _ => None,
        }
    }
}

/// Why a document is not valid bencode. Positions are byte offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// The input ended inside a value.
    UnexpectedEnd,
    /// A byte that cannot start or continue a value here.
    UnexpectedByte(usize),
    /// An integer or a length that is not canonical or overflows.
    BadNumber(usize),
    /// A string longer than the rest of the input.
    StringTooLong(usize),
    /// A dictionary key that is not a string, or that repeats.
    BadKey(usize),
    /// Nesting deeper than the decoder accepts.
    TooDeep,
    /// More values than the decoder accepts.
    TooManyValues,
    /// Bytes after the top-level value.
    TrailingData(usize),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEnd => f.write_str("the data ends inside a value"),
            Self::UnexpectedByte(at) => write!(f, "unexpected byte at offset {at}"),
            Self::BadNumber(at) => write!(f, "malformed number at offset {at}"),
            Self::StringTooLong(at) => write!(f, "string longer than the data at offset {at}"),
            Self::BadKey(at) => write!(f, "missing or repeated dictionary key at offset {at}"),
            Self::TooDeep => write!(f, "nested deeper than {MAX_DEPTH} levels"),
            Self::TooManyValues => write!(f, "more than {MAX_VALUES} values"),
            Self::TrailingData(at) => write!(f, "data after the end at offset {at}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Decodes one complete document.
pub(crate) fn decode(input: &[u8]) -> Result<Value<'_>, DecodeError> {
    let mut decoder = Decoder {
        input,
        at: 0,
        values: 0,
    };
    let value = decoder.value(0)?;
    if decoder.at != input.len() {
        return Err(DecodeError::TrailingData(decoder.at));
    }
    Ok(value)
}

struct Decoder<'a> {
    input: &'a [u8],
    at: usize,
    values: usize,
}

impl<'a> Decoder<'a> {
    fn peek(&self) -> Result<u8, DecodeError> {
        self.input
            .get(self.at)
            .copied()
            .ok_or(DecodeError::UnexpectedEnd)
    }

    fn value(&mut self, depth: usize) -> Result<Value<'a>, DecodeError> {
        if depth > MAX_DEPTH {
            return Err(DecodeError::TooDeep);
        }
        self.values += 1;
        if self.values > MAX_VALUES {
            return Err(DecodeError::TooManyValues);
        }
        match self.peek()? {
            b'i' => {
                self.at += 1;
                let value = self.number(b'e', true)?;
                Ok(Value::Int(value))
            }
            b'0'..=b'9' => self.bytes().map(Value::Bytes),
            b'l' => {
                self.at += 1;
                let mut items = Vec::new();
                while self.peek()? != b'e' {
                    items.push(self.value(depth + 1)?);
                }
                self.at += 1;
                Ok(Value::List(items))
            }
            b'd' => {
                let start = self.at;
                self.at += 1;
                let mut entries: Vec<(&'a [u8], Value<'a>)> = Vec::new();
                while self.peek()? != b'e' {
                    let key_at = self.at;
                    if !self.peek()?.is_ascii_digit() {
                        return Err(DecodeError::BadKey(key_at));
                    }
                    let key = self.bytes()?;
                    let value = self.value(depth + 1)?;
                    entries.push((key, value));
                }
                self.at += 1;
                // BEP 3 asks for sorted keys; real files do not always
                // follow it, so order is not checked, but a repeated key
                // is ambiguous and refused.
                let mut keys: Vec<&[u8]> = entries.iter().map(|(k, _)| *k).collect();
                keys.sort_unstable();
                if keys.windows(2).any(|w| w[0] == w[1]) {
                    return Err(DecodeError::BadKey(start));
                }
                Ok(Value::Dict(Dict {
                    entries,
                    raw: &self.input[start..self.at],
                }))
            }
            _ => Err(DecodeError::UnexpectedByte(self.at)),
        }
    }

    /// A string: a canonical length, `:`, then that many bytes.
    fn bytes(&mut self) -> Result<&'a [u8], DecodeError> {
        let at = self.at;
        let len = self.number(b':', false)?;
        let len = usize::try_from(len).map_err(|_| DecodeError::BadNumber(at))?;
        let end = self
            .at
            .checked_add(len)
            .filter(|&end| end <= self.input.len())
            .ok_or(DecodeError::StringTooLong(at))?;
        let bytes = &self.input[self.at..end];
        self.at = end;
        Ok(bytes)
    }

    /// A canonical decimal number up to `end`, which is consumed.
    fn number(&mut self, end: u8, signed: bool) -> Result<i64, DecodeError> {
        let start = self.at;
        let negative = signed && self.peek()? == b'-';
        if negative {
            self.at += 1;
        }
        let digits_start = self.at;
        let mut value: i64 = 0;
        loop {
            let b = self.peek()?;
            if b == end {
                break;
            }
            if !b.is_ascii_digit() {
                return Err(DecodeError::BadNumber(start));
            }
            let digit = i64::from(b - b'0');
            value = value
                .checked_mul(10)
                .and_then(|v| {
                    if negative {
                        v.checked_sub(digit)
                    } else {
                        v.checked_add(digit)
                    }
                })
                .ok_or(DecodeError::BadNumber(start))?;
            self.at += 1;
        }
        let digits = &self.input[digits_start..self.at];
        let canonical = match digits {
            [b'0'] => !negative,
            [] | [b'0', ..] => false,
            _ => true,
        };
        if !canonical {
            return Err(DecodeError::BadNumber(start));
        }
        self.at += 1;
        Ok(value)
    }
}

/// Appends `bytes` as a bencode string.
pub(crate) fn encode_bytes(bytes: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(bytes.len().to_string().as_bytes());
    out.push(b':');
    out.extend_from_slice(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(input: &[u8]) -> Value<'_> {
        decode(input).unwrap_or_else(|e| panic!("{input:?}: {e}"))
    }

    #[test]
    fn values() {
        assert_eq!(ok(b"i0e"), Value::Int(0));
        assert_eq!(ok(b"i-42e"), Value::Int(-42));
        assert_eq!(ok(b"i9223372036854775807e"), Value::Int(i64::MAX));
        assert_eq!(ok(b"i-9223372036854775808e"), Value::Int(i64::MIN));
        assert_eq!(ok(b"0:"), Value::Bytes(b""));
        assert_eq!(ok(b"4:spam"), Value::Bytes(b"spam"));
        assert_eq!(
            ok(b"l4:spami1ee"),
            Value::List(vec![Value::Bytes(b"spam"), Value::Int(1)])
        );
        let dict = ok(b"d3:cow3:moo4:spam4:eggse");
        let dict = dict.as_dict().unwrap();
        assert_eq!(dict.get("cow"), Some(&Value::Bytes(b"moo")));
        assert_eq!(dict.raw, b"d3:cow3:moo4:spam4:eggse");
    }

    #[test]
    fn non_canonical_numbers() {
        for input in [
            &b"i-0e"[..],
            b"i01e",
            b"ie",
            b"i-e",
            b"i+1e",
            b"i 1e",
            b"i9223372036854775808e",
            b"i-9223372036854775809e",
            b"01:a",
            b"99999999999999999999999:a",
        ] {
            assert!(
                matches!(decode(input), Err(DecodeError::BadNumber(_))),
                "{input:?}: {:?}",
                decode(input)
            );
        }
    }

    #[test]
    fn structural_errors() {
        assert_eq!(decode(b""), Err(DecodeError::UnexpectedEnd));
        assert_eq!(decode(b"l"), Err(DecodeError::UnexpectedEnd));
        assert_eq!(decode(b"i1"), Err(DecodeError::UnexpectedEnd));
        assert_eq!(decode(b"-1:a"), Err(DecodeError::UnexpectedByte(0)));
        assert_eq!(decode(b"5:abc"), Err(DecodeError::StringTooLong(0)));
        assert_eq!(decode(b"x"), Err(DecodeError::UnexpectedByte(0)));
        assert_eq!(decode(b"i1ei2e"), Err(DecodeError::TrailingData(3)));
        assert_eq!(decode(b"di1ei2ee"), Err(DecodeError::BadKey(1)));
        assert_eq!(decode(b"d1:ai1e1:ai2ee"), Err(DecodeError::BadKey(0)));
        // Unsorted keys are accepted.
        assert!(decode(b"d1:bi1e1:ai2ee").is_ok());
    }

    #[test]
    fn depth_and_count_caps() {
        let deep = |n: usize| [vec![b'l'; n], vec![b'e'; n]].concat();
        assert!(decode(&deep(MAX_DEPTH + 1)).is_ok());
        assert_eq!(decode(&deep(MAX_DEPTH + 2)), Err(DecodeError::TooDeep));
        // A million nested opens stop at the cap, without recursion past it.
        assert_eq!(decode(&vec![b'l'; 1_000_000]), Err(DecodeError::TooDeep));
        let mut many = vec![b'l'];
        many.extend(b"i0e".repeat(MAX_VALUES));
        many.push(b'e');
        assert_eq!(decode(&many), Err(DecodeError::TooManyValues));
    }

    #[test]
    fn encodes_strings() {
        let mut out = Vec::new();
        encode_bytes(b"spam", &mut out);
        encode_bytes(b"", &mut out);
        assert_eq!(out, b"4:spam0:");
    }
}
