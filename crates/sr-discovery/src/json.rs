//! Tiny JSON string escaping/writing helpers (no serde dependency).

/// Escape a string as a JSON string literal (with surrounding quotes).
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    push_escaped(&mut out, s);
    out
}

/// Append a JSON string literal to `out`.
pub fn push_escaped(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Build a JSON object from pre-encoded field values.
pub struct Object {
    buf: String,
    first: bool,
}

impl Object {
    /// Start an object.
    pub fn new() -> Self {
        Object {
            buf: String::from("{"),
            first: true,
        }
    }

    fn comma(&mut self) {
        if !self.first {
            self.buf.push(',');
        }
        self.first = false;
    }

    /// Add a field with raw (already valid) JSON value.
    pub fn raw(&mut self, key: &str, value: &str) -> &mut Self {
        self.comma();
        push_escaped(&mut self.buf, key);
        self.buf.push(':');
        self.buf.push_str(value);
        self
    }

    /// Add a string field.
    pub fn str(&mut self, key: &str, value: &str) -> &mut Self {
        self.comma();
        push_escaped(&mut self.buf, key);
        self.buf.push(':');
        push_escaped(&mut self.buf, value);
        self
    }

    /// Add an integer field.
    pub fn int(&mut self, key: &str, value: i64) -> &mut Self {
        self.comma();
        push_escaped(&mut self.buf, key);
        self.buf.push_str(&format!(":{value}"));
        self
    }

    /// Add a boolean field.
    pub fn bool(&mut self, key: &str, value: bool) -> &mut Self {
        self.comma();
        push_escaped(&mut self.buf, key);
        self.buf.push_str(if value { ":true" } else { ":false" });
        self
    }

    /// Finish and return the JSON text.
    pub fn finish(mut self) -> String {
        self.buf.push('}');
        self.buf
    }
}

impl Default for Object {
    fn default() -> Self {
        Self::new()
    }
}

/// Encode a slice of strings as a JSON array.
pub fn array(items: &[&str]) -> String {
    let mut out = String::from("[");
    for (i, s) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_escaped(&mut out, s);
    }
    out.push(']');
    out
}

/// Minimal JSON value parser for request bodies (objects of strings/ints/bools).
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// Null.
    Null,
    /// Boolean.
    Bool(bool),
    /// Number (integer or float stored as i64 when integral).
    Number(f64),
    /// String.
    Str(String),
    /// Array.
    Array(Vec<Value>),
    /// Object with preserved insertion order.
    Object(Vec<(String, Value)>),
}

impl Value {
    /// Look up a key in an object.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

/// Parse a JSON document. Bounded depth (16) and size (caller bounds the input).
/// Parse a small JSON value.
///
/// # Examples
///
/// ```rust
/// use sr_discovery::json::{self, Value};
/// let v = json::parse(r#"{"name":"Host","fps":60}"#).unwrap();
/// assert_eq!(v.get("fps"), Some(&Value::Number(60.0)));
/// ```
pub fn parse(s: &str) -> std::result::Result<Value, String> {
    if s.len() > 1 << 20 {
        return Err("input too large".into());
    }
    let mut p = Parser {
        bytes: s.as_bytes(),
        pos: 0,
        depth: 0,
    };
    p.ws();
    let v = p.value()?;
    p.ws();
    if p.pos != p.bytes.len() {
        return Err("trailing characters after JSON value".into());
    }
    Ok(v)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: u8,
}

impl<'a> Parser<'a> {
    fn ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn value(&mut self) -> std::result::Result<Value, String> {
        self.ws();
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => self.string().map(Value::Str),
            Some(b't') => self.literal("true", Value::Bool(true)),
            Some(b'f') => self.literal("false", Value::Bool(false)),
            Some(b'n') => self.literal("null", Value::Null),
            Some(b'-') | Some(b'0'..=b'9') => self.number(),
            Some(_) => Err("unexpected character in JSON".into()),
            None => Err("unexpected end of JSON".into()),
        }
    }

    fn literal(&mut self, lit: &str, val: Value) -> std::result::Result<Value, String> {
        if self.bytes[self.pos..].starts_with(lit.as_bytes()) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err("invalid literal".into())
        }
    }

    fn number(&mut self) -> std::result::Result<Value, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "bad number")?;
        let n: f64 = text.parse().map_err(|_| "bad number")?;
        Ok(Value::Number(n))
    }

    fn string(&mut self) -> std::result::Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err("expected string".into());
        }
        self.pos += 1;
        let mut out = String::new();
        loop {
            let b = *self.bytes.get(self.pos).ok_or("unterminated string")?;
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let e = *self.bytes.get(self.pos).ok_or("unterminated escape")?;
                    self.pos += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let cp = self.hex4()?;
                            if (0xD800..=0xDBFF).contains(&cp) {
                                if self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u") {
                                    self.pos += 2;
                                    let lo = self.hex4()?;
                                    if (0xDC00..=0xDFFF).contains(&lo) {
                                        let c = 0x10000
                                            + (((cp - 0xD800) as u32) << 10)
                                            + (lo - 0xDC00) as u32;
                                        out.push(char::from_u32(c).ok_or("bad surrogate")?);
                                    } else {
                                        return Err("bad surrogate pair".into());
                                    }
                                } else {
                                    return Err("lone surrogate".into());
                                }
                            } else {
                                out.push(char::from_u32(cp as u32).ok_or("bad code point")?);
                            }
                        }
                        _ => return Err("bad escape".into()),
                    }
                }
                b if b < 0x20 => return Err("control character in string".into()),
                _ => {
                    // Decode UTF-8 sequence starting at pos-1.
                    let start = self.pos - 1;
                    let len = utf8_len(b);
                    let end = start + len;
                    if end > self.bytes.len() {
                        return Err("truncated UTF-8".into());
                    }
                    let s =
                        std::str::from_utf8(&self.bytes[start..end]).map_err(|_| "bad UTF-8")?;
                    out.push_str(s);
                    self.pos = end;
                }
            }
        }
    }

    fn hex4(&mut self) -> std::result::Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("truncated \\u escape".into());
        }
        let s =
            std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]).map_err(|_| "bad escape")?;
        let v = u16::from_str_radix(s, 16).map_err(|_| "bad \\u escape")?;
        self.pos += 4;
        Ok(v)
    }

    fn object(&mut self) -> std::result::Result<Value, String> {
        self.depth += 1;
        if self.depth > 16 {
            return Err("JSON nesting too deep".into());
        }
        self.pos += 1; // {
        let mut fields = Vec::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Value::Object(fields));
        }
        loop {
            if fields.len() >= 4096 {
                return Err("too many fields".into());
            }
            self.ws();
            let key = self.string()?;
            self.ws();
            if self.peek() != Some(b':') {
                return Err("expected ':'".into());
            }
            self.pos += 1;
            let val = self.value()?;
            fields.push((key, val));
            self.ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(Value::Object(fields));
                }
                _ => return Err("expected ',' or '}'".into()),
            }
        }
    }

    fn array(&mut self) -> std::result::Result<Value, String> {
        self.depth += 1;
        if self.depth > 16 {
            return Err("JSON nesting too deep".into());
        }
        self.pos += 1; // [
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Value::Array(items));
        }
        loop {
            if items.len() >= 4096 {
                return Err("too many array items".into());
            }
            let v = self.value()?;
            items.push(v);
            self.ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(Value::Array(items));
                }
                _ => return Err("expected ',' or ']'".into()),
            }
        }
    }
}

fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else if b >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_roundtrip() {
        let s = "he said \"hi\"\n\\ tab\t\x01 é";
        let j = escape(s);
        assert_eq!(parse(&j).unwrap(), Value::Str(s.to_string()));
    }

    #[test]
    fn object_writer() {
        let mut o = Object::new();
        o.str("name", "My \"Host\"").int("fps", 60).bool("ok", true);
        assert_eq!(o.finish(), r#"{"name":"My \"Host\"","fps":60,"ok":true}"#);
    }

    #[test]
    fn parse_objects_arrays() {
        let v = parse(r#" {"a": 1, "b": [true, false, null], "c": {"d": "x\u00e9\ud83d\ude00"}} "#)
            .unwrap();
        assert_eq!(v.get("a"), Some(&Value::Number(1.0)));
        assert_eq!(
            v.get("b"),
            Some(&Value::Array(vec![
                Value::Bool(true),
                Value::Bool(false),
                Value::Null
            ]))
        );
        assert_eq!(
            v.get("c").and_then(|c| c.get("d")),
            Some(&Value::Str("xé😀".into()))
        );
    }

    #[test]
    fn parse_empty_object_and_array() {
        assert_eq!(parse("{}").unwrap(), Value::Object(vec![]));
        assert_eq!(parse("[]").unwrap(), Value::Array(vec![]));
    }

    #[test]
    fn parse_numbers_and_bools() {
        let v = parse(r#"{"a":-1.5,"b":true,"c":false,"d":null,"e":1e3}"#).unwrap();
        assert_eq!(v.get("a"), Some(&Value::Number(-1.5)));
        assert_eq!(v.get("b"), Some(&Value::Bool(true)));
        assert_eq!(v.get("c"), Some(&Value::Bool(false)));
        assert_eq!(v.get("d"), Some(&Value::Null));
        assert_eq!(v.get("e"), Some(&Value::Number(1000.0)));
    }

    #[test]
    fn parse_unicode_escape() {
        let v = parse(r#""\u00e9""#).unwrap();
        assert_eq!(v, Value::Str("é".into()));
    }

    #[test]
    fn parse_rejects_bad_input() {
        for bad in [
            "",
            "{",
            "{\"a\":}",
            "{\"a\":1,}",
            "[1 2]",
            "\"\\ud800\"",
            "\"\\udc00\"",
            "\"\\q\"",
            "123abc 456",
            "{\"a\":\"\x01\"}",
            "[[[[[[[[[[[[[[[[[[[[1]]]]]]]]]]]]]]]]]]]]",
        ] {
            assert!(parse(bad).is_err(), "should fail: {bad:?}");
        }
    }

    #[test]
    fn array_encode() {
        assert_eq!(array(&["a", "b\"c"]), "[\"a\",\"b\\\"c\"]");
        assert_eq!(array(&[]), "[]");
    }

    #[test]
    fn object_raw_and_default() {
        let mut o = Object::default();
        o.raw("n", "123").str("s", "x");
        assert_eq!(o.finish(), "{\"n\":123,\"s\":\"x\"}");
    }
}
