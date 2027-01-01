//! Shared RFC 8259 lexical scanning, container nesting, and value skipping for [`super::body`],
//! [`super::session_key`], [`super::upstream_error`], and [`super::usage`].

use std::ops::ControlFlow;

/// Depth cap for [`skip_value`] on hot paths; deeper valid values fall back to `serde_json`.
pub(super) const MAX_SKIP_DEPTH: u32 = 64;

/// Advances past RFC 8259 whitespace (`SP`, `HT`, `LF`, `CR`).
pub(super) fn skip_ws(bytes: &[u8], pos: &mut usize) {
    while matches!(bytes.get(*pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        *pos += 1;
    }
}

/// Parses and validates an RFC 8259 string, returning its quoted byte span and whether it
/// contained any backslash escape.
pub(super) fn parse_string(bytes: &[u8], pos: &mut usize) -> Option<((usize, usize), bool)> {
    let start = *pos;
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    *pos = start + 1;
    let mut has_escape = false;
    while let Some(rest) = bytes.get(*pos..) {
        let offset = memchr::memchr2(b'"', b'\\', rest)?;
        let before = rest.get(..offset)?;
        if has_control_byte(before) {
            return None;
        }
        *pos += offset;
        match rest.get(offset) {
            Some(&b'"') => {
                *pos += 1;
                return Some(((start, *pos), has_escape));
            }
            Some(&b'\\') => {
                has_escape = true;
                *pos += 1;
                skip_escape(bytes, pos)?;
            }
            _ => return None,
        }
    }
    None
}

fn has_control_byte(bytes: &[u8]) -> bool {
    let (chunks, remainder) = bytes.as_chunks::<16>();
    for chunk in chunks {
        let mut bad = false;
        for &byte in chunk {
            bad |= byte < 0x20;
        }
        if bad {
            return true;
        }
    }
    remainder.iter().any(|&byte| byte < 0x20)
}

fn skip_escape(bytes: &[u8], pos: &mut usize) -> Option<()> {
    match bytes.get(*pos) {
        Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => {
            *pos += 1;
            Some(())
        }
        Some(b'u') => {
            let hex = bytes.get(*pos + 1..).and_then(|rest| rest.get(..4))?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            *pos += 5;
            Some(())
        }
        _ => None,
    }
}

/// Parses and validates an RFC 8259 number.
pub(super) fn parse_number(bytes: &[u8], pos: &mut usize) -> Option<()> {
    if bytes.get(*pos) == Some(&b'-') {
        *pos += 1;
    }
    match bytes.get(*pos) {
        Some(b'0') => *pos += 1,
        Some(b'1'..=b'9') => {
            *pos += 1;
            consume_digits(bytes, pos);
        }
        _ => return None,
    }
    if bytes.get(*pos) == Some(&b'.') {
        *pos += 1;
        if !bytes.get(*pos).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        consume_digits(bytes, pos);
    }
    if matches!(bytes.get(*pos), Some(b'e' | b'E')) {
        *pos += 1;
        if matches!(bytes.get(*pos), Some(b'+' | b'-')) {
            *pos += 1;
        }
        if !bytes.get(*pos).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        consume_digits(bytes, pos);
    }
    Some(())
}

fn consume_digits(bytes: &[u8], pos: &mut usize) {
    while bytes.get(*pos).is_some_and(u8::is_ascii_digit) {
        *pos += 1;
    }
}

/// Iterates elements of a JSON array or object between `open` and `close`, calling `on_item` at
/// the start of each item until `close` or `ControlFlow::Break(())`.
pub(super) fn scan_delimited(
    bytes: &[u8],
    pos: &mut usize,
    open: u8,
    close: u8,
    mut on_item: impl FnMut(&mut usize) -> Option<ControlFlow<()>>,
) -> Option<()> {
    skip_ws(bytes, pos);
    if bytes.get(*pos) != Some(&open) {
        return None;
    }
    *pos += 1;
    let mut first = true;
    loop {
        skip_ws(bytes, pos);
        if bytes.get(*pos) == Some(&close) {
            *pos += 1;
            return Some(());
        }
        if !first {
            if bytes.get(*pos) != Some(&b',') {
                return None;
            }
            *pos += 1;
            skip_ws(bytes, pos);
        }
        first = false;
        if on_item(pos)?.is_break() {
            return Some(());
        }
    }
}

/// Parses an unescaped JSON object key followed by `:` and optional whitespace, returning the raw
/// unquoted key bytes.
pub(super) fn scan_plain_key<'a>(bytes: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let ((start, end), has_escape) = parse_string(bytes, pos)?;
    if has_escape {
        return None;
    }
    skip_ws(bytes, pos);
    if bytes.get(*pos) != Some(&b':') {
        return None;
    }
    *pos += 1;
    skip_ws(bytes, pos);
    bytes.get(start + 1..end - 1)
}

/// Advances past `literal` if it appears at `*pos`.
pub(super) fn skip_literal(bytes: &[u8], pos: &mut usize, literal: &[u8]) -> Option<()> {
    if !bytes.get(*pos..)?.starts_with(literal) {
        return None;
    }
    *pos += literal.len();
    Some(())
}

/// What the next token in an iterative RFC 8259 container loop may be.
#[derive(Clone, Copy)]
pub(super) enum Expect {
    ObjectKeyOrEnd,
    ObjectKey,
    ArrayValueOrEnd,
    Value,
    CommaOrEnd,
}

/// Iterative container-nesting bitset (`{` vs `[`), bounded by up to 128 levels.
#[derive(Default)]
pub(super) struct Nesting {
    depth: u32,
    is_object: u128,
}

impl Nesting {
    pub(super) const fn depth(&self) -> u32 {
        self.depth
    }

    pub(super) const fn is_current_object(&self) -> bool {
        self.depth > 0 && (self.is_object & (1u128 << (self.depth - 1))) != 0
    }

    pub(super) const fn open(&mut self, object: bool, max_depth: u32) -> Option<Expect> {
        if self.depth >= max_depth || self.depth >= u128::BITS {
            return None;
        }
        let bit = 1u128 << self.depth;
        self.depth += 1;
        if object {
            self.is_object |= bit;
            Some(Expect::ObjectKeyOrEnd)
        } else {
            self.is_object &= !bit;
            Some(Expect::ArrayValueOrEnd)
        }
    }

    pub(super) const fn comma(&self) -> Expect {
        if self.is_current_object() {
            Expect::ObjectKey
        } else {
            Expect::Value
        }
    }

    pub(super) const fn close(&mut self, expect_object: bool) -> Option<Expect> {
        if self.depth == 0 || self.is_current_object() != expect_object {
            return None;
        }
        self.depth -= 1;
        Some(Expect::CommaOrEnd)
    }
}

/// Skips and validates one RFC 8259 value iteratively without allocating.
///
/// Container nesting is bounded by `max_depth.min(128)`.
pub(super) fn skip_value(bytes: &[u8], pos: &mut usize, max_depth: u32) -> Option<()> {
    let mut skipper = Skipper {
        bytes,
        pos,
        limit: max_depth.min(u128::BITS),
        nesting: Nesting::default(),
    };
    skipper.run()
}

struct Skipper<'a, 'p> {
    bytes: &'a [u8],
    pos: &'p mut usize,
    limit: u32,
    nesting: Nesting,
}

impl Skipper<'_, '_> {
    fn run(&mut self) -> Option<()> {
        let mut expect = Expect::Value;
        loop {
            skip_ws(self.bytes, self.pos);
            let &byte = self.bytes.get(*self.pos)?;
            expect = match expect {
                Expect::ObjectKeyOrEnd if byte == b'}' => self.close(true)?,
                Expect::ObjectKeyOrEnd | Expect::ObjectKey if byte == b'"' => {
                    self.key()?;
                    Expect::Value
                }
                Expect::ArrayValueOrEnd if byte == b']' => self.close(false)?,
                Expect::ArrayValueOrEnd | Expect::Value => self.value(byte)?,
                Expect::CommaOrEnd if byte == b',' => self.comma(),
                Expect::CommaOrEnd if matches!(byte, b'}' | b']') => self.close(byte == b'}')?,
                _ => return None,
            };
            if self.nesting.depth() == 0 {
                return Some(());
            }
        }
    }

    fn key(&mut self) -> Option<()> {
        parse_string(self.bytes, self.pos)?;
        skip_ws(self.bytes, self.pos);
        if self.bytes.get(*self.pos) != Some(&b':') {
            return None;
        }
        *self.pos += 1;
        Some(())
    }

    fn value(&mut self, byte: u8) -> Option<Expect> {
        match byte {
            b'"' => {
                parse_string(self.bytes, self.pos)?;
                Some(Expect::CommaOrEnd)
            }
            b'{' | b'[' => {
                let next = self.nesting.open(byte == b'{', self.limit)?;
                *self.pos += 1;
                Some(next)
            }
            b'-' | b'0'..=b'9' => {
                parse_number(self.bytes, self.pos)?;
                Some(Expect::CommaOrEnd)
            }
            b't' => {
                skip_literal(self.bytes, self.pos, b"true")?;
                Some(Expect::CommaOrEnd)
            }
            b'f' => {
                skip_literal(self.bytes, self.pos, b"false")?;
                Some(Expect::CommaOrEnd)
            }
            b'n' => {
                skip_literal(self.bytes, self.pos, b"null")?;
                Some(Expect::CommaOrEnd)
            }
            _ => None,
        }
    }

    const fn comma(&mut self) -> Expect {
        *self.pos += 1;
        self.nesting.comma()
    }

    const fn close(&mut self, expect_object: bool) -> Option<Expect> {
        let Some(next) = self.nesting.close(expect_object) else {
            return None;
        };
        *self.pos += 1;
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_value_handles_valid_values_and_stops_at_end() {
        for (input, expected_end) in [
            (r#" "hello""#, 8),
            (r#""a\nb\"c\\\/\b\f\r\t\u00e9""#, 27),
            (r#""\u00AB""#, 8),
            ("0", 1),
            ("-0", 2),
            ("42", 2),
            ("1.25e-3", 7),
            ("1E+2", 4),
            ("true", 4),
            ("false", 5),
            ("null", 4),
            ("{}", 2),
            ("[]", 2),
            (r#"[{"a":1},[2]]"#, 13),
            (r#"{"a":[1,{"b":true},"x"],"c":null} tail"#, 33),
            ("123abc", 3),
            ("truefalse", 4),
        ] {
            let mut pos = 0;
            assert_eq!(
                skip_value(input.as_bytes(), &mut pos, 64),
                Some(()),
                "{input}"
            );
            assert_eq!(pos, expected_end, "{input}");
        }

        let mut pos = 0;
        assert_eq!(parse_string(br#""plain""#, &mut pos), Some(((0, 7), false)));
        let mut pos = 0;
        assert_eq!(parse_string(br#""a\nb""#, &mut pos), Some(((0, 6), true)));
    }

    #[test]
    fn skip_value_rejects_malformed_tokens_and_control_bytes() {
        let long_ctrl = format!("\"{}\nb\"", "a".repeat(20));
        for bad in [
            "",
            " \t\r\n",
            "\"unterminated",
            "\"\\",
            "\"a\nb\"",
            "\"a\x00b\"",
            "\"a\x1fb\"",
            long_ctrl.as_str(),
            r#""\a""#,
            r#""\u123g""#,
            r#""\u12""#,
            "-",
            r#"{"a":-01}"#,
            "+1",
            "1.",
            "1e",
            "1e+",
            "1e-",
            ".1",
            "tru",
            "fals",
            "nul",
            "[1,]",
            r#"{"a":1,}"#,
            r#"{"a":}"#,
            r#"{"a" 1}"#,
            "[1 2]",
            "[1}",
            r#"{"a":1]"#,
            r#"{"a":1,2:3}"#,
            r#"{"a":01}"#,
            r#"{"a":truefalse}"#,
            r#"{"a":1"#,
            "[1",
        ] {
            let mut pos = 0;
            assert_eq!(skip_value(bad.as_bytes(), &mut pos, 64), None, "{bad:?}");
        }

        let mut pos = 0;
        assert_eq!(parse_string(b"abc", &mut pos), None);
        assert_eq!(parse_string(b"", &mut pos), None);
    }

    #[test]
    fn skip_value_enforces_depth_limit_capped_at_128() {
        let nested_arrays = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        let nested_objects = |n: usize| format!("{}0{}", r#"{"a":"#.repeat(n), "}".repeat(n));

        for max_depth in [0u32, 1, 64, 128] {
            let n = max_depth as usize;
            let valid = if max_depth == 0 {
                vec!["123".to_owned()]
            } else {
                vec![nested_arrays(n), nested_objects(n)]
            };
            for ok in valid {
                let mut pos = 0;
                assert_eq!(
                    skip_value(ok.as_bytes(), &mut pos, max_depth),
                    Some(()),
                    "max_depth={max_depth}: {ok}"
                );
                assert_eq!(pos, ok.len());
            }
            for too_deep in [nested_arrays(n + 1), nested_objects(n + 1)] {
                let mut pos = 0;
                assert_eq!(
                    skip_value(too_deep.as_bytes(), &mut pos, max_depth),
                    None,
                    "max_depth={max_depth}: {too_deep}"
                );
            }
        }

        let at_cap = nested_arrays(128);
        let over_cap = nested_arrays(129);
        let mut pos = 0;
        assert_eq!(skip_value(at_cap.as_bytes(), &mut pos, 200), Some(()));
        assert_eq!(pos, at_cap.len());
        let mut pos = 0;
        assert_eq!(skip_value(over_cap.as_bytes(), &mut pos, 200), None);
    }
}
