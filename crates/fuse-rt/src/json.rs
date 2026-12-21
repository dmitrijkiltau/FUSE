use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(f64),
    /// An integer that `f64` cannot represent exactly (|n| > 2^53). The parser and
    /// [`JsonValue::from_i64`] only produce this variant for such values, so every other
    /// integer stays `Number`.
    Int(i64),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    /// Wrap an integer without losing precision: `Number` when `f64` holds it exactly.
    pub fn from_i64(v: i64) -> JsonValue {
        let f = v as f64;
        if f as i64 == v && f != 9_223_372_036_854_775_808.0 {
            JsonValue::Number(f)
        } else {
            JsonValue::Int(v)
        }
    }
}

pub fn encode(value: &JsonValue) -> String {
    let mut out = String::new();
    encode_value(value, &mut out);
    out
}

fn encode_value(value: &JsonValue, out: &mut String) {
    match value {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(v) => out.push_str(if *v { "true" } else { "false" }),
        JsonValue::Int(v) => encode_i64(*v, out),
        JsonValue::Number(v) => {
            if v.is_finite() {
                // Fast path: if the value is a whole number within i64 range,
                // write it as an integer (no decimal point, no scientific
                // notation, no heap allocation beyond what `out` already has).
                let i = *v as i64;
                if i as f64 == *v {
                    encode_i64(i, out);
                } else {
                    out.push_str(&v.to_string());
                }
            } else {
                out.push_str("null");
            }
        }
        JsonValue::String(v) => encode_string(v, out),
        JsonValue::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                encode_value(item, out);
            }
            out.push(']');
        }
        JsonValue::Object(map) => {
            out.push('{');
            for (idx, (key, value)) in map.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                encode_string(key, out);
                out.push(':');
                encode_value(value, out);
            }
            out.push('}');
        }
    }
}

fn encode_string(value: &str, out: &mut String) {
    // Pre-reserve: at minimum we need len + 2 for the surrounding quotes.
    out.reserve(value.len() + 2);
    out.push('"');
    // Byte-level scan: bulk-copy unescaped segments and only emit escape
    // sequences for the 7 characters that JSON requires escaping.  All
    // multi-byte UTF-8 sequences have bytes >= 0x80 and are never among the
    // 7 special ASCII bytes, so scanning byte-by-byte is safe and correct.
    let bytes = value.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let escaped = match bytes[i] {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0x08 => "\\b",
            0x0C => "\\f",
            _ => {
                i += 1;
                continue;
            }
        };
        if start < i {
            out.push_str(&value[start..i]);
        }
        out.push_str(escaped);
        i += 1;
        start = i;
    }
    if start < bytes.len() {
        out.push_str(&value[start..]);
    }
    out.push('"');
}

pub fn decode(input: &str) -> Result<JsonValue, String> {
    let mut parser = Parser::new(input);
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.eof() {
        Ok(value)
    } else {
        Err("trailing characters".to_string())
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while let Some(ch) = self.peek() {
            if ch == b' ' || ch == b'\n' || ch == b'\t' || ch == b'\r' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'n') => self.parse_null(),
            Some(b't') | Some(b'f') => self.parse_bool(),
            Some(b'"') => self.parse_string().map(JsonValue::String),
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_object(),
            Some(b'-') | Some(b'0'..=b'9') => self.parse_number(),
            Some(_) => Err("unexpected character".to_string()),
            None => Err("unexpected end of input".to_string()),
        }
    }

    fn parse_null(&mut self) -> Result<JsonValue, String> {
        if self.consume_bytes(b"null") {
            Ok(JsonValue::Null)
        } else {
            Err("invalid null".to_string())
        }
    }

    fn parse_bool(&mut self) -> Result<JsonValue, String> {
        if self.consume_bytes(b"true") {
            Ok(JsonValue::Bool(true))
        } else if self.consume_bytes(b"false") {
            Ok(JsonValue::Bool(false))
        } else {
            Err("invalid bool".to_string())
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while let Some(ch) = self.peek() {
                if ch.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                self.pos += 1;
            }
            while let Some(ch) = self.peek() {
                if ch.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid number".to_string())?;
        if !slice.contains(['.', 'e', 'E']) {
            if let Ok(int) = slice.parse::<i64>() {
                return Ok(JsonValue::from_i64(int));
            }
        }
        let value = slice
            .parse::<f64>()
            .map_err(|_| "invalid number".to_string())?;
        Ok(JsonValue::Number(value))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.bump() != Some(b'"') {
            return Err("expected string".to_string());
        }
        // Collect bytes: the input is valid UTF-8, so multi-byte characters pass through intact.
        let mut out: Vec<u8> = Vec::new();
        while let Some(ch) = self.bump() {
            match ch {
                b'"' => {
                    return String::from_utf8(out).map_err(|_| "invalid utf-8".to_string());
                }
                b'\\' => {
                    let esc = self.bump().ok_or_else(|| "invalid escape".to_string())?;
                    let decoded = match esc {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{08}',
                        b'f' => '\u{0C}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let code = self.parse_hex4()?;
                            let code = if (0xD800..0xDC00).contains(&code) {
                                // High surrogate: the escape of the low surrogate must follow.
                                if self.bump() != Some(b'\\') || self.bump() != Some(b'u') {
                                    return Err("invalid unicode escape".to_string());
                                }
                                let low = self.parse_hex4()?;
                                if !(0xDC00..0xE000).contains(&low) {
                                    return Err("invalid unicode escape".to_string());
                                }
                                0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00)
                            } else {
                                code
                            };
                            std::char::from_u32(code)
                                .ok_or_else(|| "invalid unicode escape".to_string())?
                        }
                        _ => return Err("invalid escape".to_string()),
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(decoded.encode_utf8(&mut buf).as_bytes());
                }
                _ => out.push(ch),
            }
        }
        Err("unterminated string".to_string())
    }

    fn parse_hex4(&mut self) -> Result<u32, String> {
        let mut value: u32 = 0;
        for _ in 0..4 {
            let ch = self
                .bump()
                .ok_or_else(|| "invalid unicode escape".to_string())?;
            value = value * 16
                + match ch {
                    b'0'..=b'9' => (ch - b'0') as u32,
                    b'a'..=b'f' => (ch - b'a' + 10) as u32,
                    b'A'..=b'F' => (ch - b'A' + 10) as u32,
                    _ => return Err("invalid unicode escape".to_string()),
                };
        }
        Ok(value)
    }

    fn parse_array(&mut self) -> Result<JsonValue, String> {
        if self.bump() != Some(b'[') {
            return Err("expected [".to_string());
        }
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                break;
            }
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err("expected ',' or ']'".to_string()),
            }
        }
        Ok(JsonValue::Array(items))
    }

    fn parse_object(&mut self) -> Result<JsonValue, String> {
        if self.bump() != Some(b'{') {
            return Err("expected {".to_string());
        }
        let mut map = BTreeMap::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                break;
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bump() != Some(b':') {
                return Err("expected ':'".to_string());
            }
            let value = self.parse_value()?;
            map.insert(key, value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err("expected ',' or '}'".to_string()),
            }
        }
        Ok(JsonValue::Object(map))
    }

    fn consume_bytes(&mut self, expected: &[u8]) -> bool {
        if self.bytes.len() < self.pos + expected.len() {
            return false;
        }
        if &self.bytes[self.pos..self.pos + expected.len()] == expected {
            self.pos += expected.len();
            true
        } else {
            false
        }
    }
}

/// Write an i64 into `out` using a fixed 20-byte stack buffer.
/// Avoids a heap allocation for the common case of integer-valued JSON numbers
/// (IDs, counts, status codes, etc.).
fn encode_i64(mut value: i64, out: &mut String) {
    // i64::MIN needs special handling because negating it overflows.
    if value == i64::MIN {
        out.push_str("-9223372036854775808");
        return;
    }
    let negative = value < 0;
    if negative {
        value = -value;
    }
    // Max i64 is 19 digits; 20 bytes is enough for sign + digits.
    let mut buf = [0u8; 20];
    let mut end = buf.len();
    loop {
        end -= 1;
        buf[end] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    if negative {
        end -= 1;
        buf[end] = b'-';
    }
    // SAFETY: buf contains only ASCII digits and an optional '-'.
    out.push_str(unsafe { std::str::from_utf8_unchecked(&buf[end..]) });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(input: &str) -> String {
        match decode(input) {
            Ok(JsonValue::String(s)) => s,
            other => panic!("{input}: {other:?}"),
        }
    }

    #[test]
    fn integers_beyond_2_pow_53_keep_precision() {
        assert_eq!(
            decode("9007199254740993"),
            Ok(JsonValue::Int(9_007_199_254_740_993))
        );
        assert_eq!(
            decode("9007199254740992"),
            Ok(JsonValue::Number(9007199254740992.0))
        );
        assert_eq!(
            encode(&decode("-9223372036854775808").unwrap()),
            "-9223372036854775808"
        );
        assert_eq!(decode("1e3"), Ok(JsonValue::Number(1000.0)));
        assert_eq!(
            encode(&JsonValue::from_i64(i64::MAX)),
            "9223372036854775807"
        );
        assert_eq!(
            encode(&JsonValue::from_i64(9_007_199_254_740_993)),
            "9007199254740993"
        );
        assert_eq!(encode(&JsonValue::from_i64(42)), "42");
    }

    #[test]
    fn strings_keep_multibyte_characters() {
        assert_eq!(string("\"é€😀さん\""), "é€😀さん");
        assert_eq!(string("\"a\\u00e9b\""), "aéb");
        assert_eq!(string("\"\\u3055\\u3093\""), "さん");
        assert_eq!(string("\"x\\n\\\"é\\\\\""), "x\n\"é\\");
        let round_trip = encode(&JsonValue::String("Größe 😀".to_string()));
        assert_eq!(string(&round_trip), "Größe 😀");
    }

    #[test]
    fn surrogate_pairs_decode_and_lone_surrogates_fail() {
        assert_eq!(string("\"\\ud83d\\ude00\""), "😀");
        assert!(decode("\"\\ud83d\"").is_err());
        assert!(decode("\"\\ud83dx\"").is_err());
        assert!(decode("\"\\ud83d\\u0041\"").is_err());
        assert!(decode("\"\\ude00\"").is_err());
    }

    #[test]
    fn object_keys_keep_multibyte_characters() {
        let JsonValue::Object(map) = decode("{\"größe\": \"ü\"}").unwrap() else {
            panic!("object");
        };
        assert_eq!(map["größe"], JsonValue::String("ü".to_string()));
    }
}
