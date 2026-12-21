//! `text`, `list`, `fs` and `process` builtins (RFC 0015), plus the internal `i18n` builtins behind `std:i18n` (RFC 0020), shared by the AST and native
//! backends so both have the same results and error messages.

use std::collections::HashMap;
use std::io::{self, Write};

use crate::interp::Value;

/// Builtin namespaces that any user declaration of the same name shadows.
pub const NAMESPACES: [&str; 5] = ["text", "list", "fs", "process", "i18n"];

pub const BUILTINS: [&str; 13] = [
    "text.len",
    "text.byte_len",
    "text.chars",
    "text.slice",
    "text.to_int",
    "text.to_float",
    "list.len",
    "fs.read",
    "fs.write",
    "process.exit",
    "i18n.parse",
    "i18n.negotiate",
    "i18n.plural",
];

/// Internal name native code uses for `x?[i]`.
pub const OPTIONAL_INDEX: &str = "index.optional";

/// Internal name native code uses for `xs + [e]`: `xs + [e]` without building the one-item list.
/// It behaves exactly like `+` on the two operands.
pub const APPEND_ONE: &str = "list.append_one";

/// Internal names native code uses for the `Ok(x)` / `Err(x)` constructor expressions (RFC 0019).
pub const RESULT_OK: &str = "result.ok";
pub const RESULT_ERR: &str = "result.err";

pub fn is_namespace(name: &str) -> bool {
    NAMESPACES.contains(&name)
}

/// Any builtin namespace, including those implemented outside this module. A user
/// declaration, local binding or import with the same name takes precedence.
pub fn is_builtin_namespace(name: &str) -> bool {
    is_namespace(name)
        || matches!(
            name,
            "db" | "json" | "html" | "svg" | "request" | "response" | "http" | "time" | "crypto"
        )
}

/// Runs a builtin. `Err` is a runtime error; `fs` failures are `Result` values instead.
pub fn call(name: &str, args: &[Value]) -> Result<Value, String> {
    let args: Vec<Value> = args.iter().map(Value::unboxed).collect();
    match (name, args.as_slice()) {
        ("text.len", [Value::String(s)]) => Ok(int(s.chars().count())),
        ("text.byte_len", [Value::String(s)]) => Ok(int(s.len())),
        ("text.chars", [Value::String(s)]) => Ok(Value::list(
            s.chars().map(|ch| Value::String(ch.to_string())).collect(),
        )),
        ("text.slice", [Value::String(s), Value::Int(start), Value::Int(count)]) => {
            slice(s, *start, *count).map(Value::String)
        }
        ("text.to_int", [Value::String(s)]) => Ok(parse_int(s).map_or(Value::Null, Value::Int)),
        ("text.to_float", [Value::String(s)]) => {
            Ok(parse_float(s).map_or(Value::Null, Value::Float))
        }
        ("i18n.parse", [Value::String(tag), Value::String(locales)]) => {
            let locales: Vec<&str> = locales.split(',').collect();
            Ok(crate::i18n::parse_tag(tag, &locales).map_or(Value::Null, Value::String))
        }
        (
            "i18n.negotiate",
            [
                header @ (Value::String(_) | Value::Null),
                Value::String(locales),
                Value::String(default),
            ],
        ) => {
            let locales: Vec<&str> = locales.split(',').collect();
            let header = match header {
                Value::String(header) => Some(header.as_str()),
                _ => None,
            };
            Ok(Value::String(crate::i18n::negotiate(
                header, &locales, default,
            )))
        }
        ("i18n.plural", [Value::String(tag), Value::Int(n)]) => Ok(Value::String(
            crate::i18n::plural_category(tag, *n)
                .map_or("other", crate::i18n::PluralCategory::as_str)
                .to_string(),
        )),
        ("list.len", [Value::List(items)]) => Ok(int(items.len())),
        ("fs.read", [Value::String(path)]) => Ok(fs_result(path, read(path).map(Value::String))),
        ("fs.write", [Value::String(path), Value::String(contents)]) => {
            let written = std::fs::write(path, contents)
                .map(|()| Value::Unit)
                .map_err(FsError::from);
            Ok(fs_result(path, written))
        }
        ("process.exit", [Value::Int(code)]) => {
            let code = u8::try_from(*code)
                .map_err(|_| format!("process.exit code out of range 0..255: {code}"))?;
            let _ = io::stdout().flush();
            let _ = io::stderr().flush();
            std::process::exit(i32::from(code));
        }
        _ => Err(format!("invalid arguments to {name}")),
    }
}

fn int(value: usize) -> Value {
    Value::Int(i64::try_from(value).unwrap_or(i64::MAX))
}

/// `[+-]?[0-9]+` that fits `i64`. Rust's `i64::from_str` accepts exactly this grammar.
fn parse_int(s: &str) -> Option<i64> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// `[+-]? ( [0-9]+ ('.' [0-9]*)? | '.' [0-9]+ ) ( [eE] [+-]? [0-9]+ )?`, correctly rounded.
/// The grammar is checked first so `inf`, `nan` and `infinity` never reach `str::parse`.
fn parse_float(s: &str) -> Option<f64> {
    let rest = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (mantissa, exponent) = match rest.find(['e', 'E']) {
        Some(at) => (&rest[..at], Some(&rest[at + 1..])),
        None => (rest, None),
    };
    let (whole, frac) = match mantissa.split_once('.') {
        Some((whole, frac)) => (whole, Some(frac)),
        None => (mantissa, None),
    };
    let all_digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    let mantissa_ok = match frac {
        None => !whole.is_empty() && all_digits(whole),
        Some(frac) => {
            all_digits(whole) && all_digits(frac) && !(whole.is_empty() && frac.is_empty())
        }
    };
    let exponent_ok = exponent.is_none_or(|exp| {
        let digits = exp.strip_prefix(['+', '-']).unwrap_or(exp);
        !digits.is_empty() && all_digits(digits)
    });
    if !(mantissa_ok && exponent_ok) {
        return None;
    }
    s.parse().ok()
}

/// `count` Unicode scalar values starting at `start`.
fn slice(s: &str, start: i64, count: i64) -> Result<String, String> {
    let out_of_range = || {
        format!(
            "text.slice out of range: start {start}, count {count}, length {}",
            s.chars().count()
        )
    };
    let (Ok(start), Ok(count)) = (usize::try_from(start), usize::try_from(count)) else {
        return Err(out_of_range());
    };
    // Byte offset of the `n`th scalar, counting the end of the string as a position.
    let offset = |text: &str, n: usize| {
        text.char_indices()
            .map(|(idx, _)| idx)
            .chain(std::iter::once(text.len()))
            .nth(n)
    };
    let from = offset(s, start).ok_or_else(out_of_range)?;
    let len = offset(&s[from..], count).ok_or_else(out_of_range)?;
    Ok(s[from..from + len].to_string())
}

struct FsError {
    code: &'static str,
    message: String,
}

impl From<io::Error> for FsError {
    fn from(err: io::Error) -> Self {
        use io::ErrorKind;
        let code = match err.kind() {
            ErrorKind::NotFound => "not_found",
            ErrorKind::PermissionDenied => "permission_denied",
            ErrorKind::IsADirectory => "is_directory",
            ErrorKind::InvalidInput | ErrorKind::InvalidFilename => "invalid_path",
            _ => "io_error",
        };
        Self {
            code,
            message: err.to_string(),
        }
    }
}

fn read(path: &str) -> Result<String, FsError> {
    let bytes = std::fs::read(path)?;
    String::from_utf8(bytes).map_err(|_| FsError {
        code: "invalid_utf8",
        message: "file is not valid UTF-8".to_string(),
    })
}

fn fs_result(path: &str, result: Result<Value, FsError>) -> Value {
    match result {
        Ok(value) => Value::ResultOk(Box::new(value)),
        Err(err) => {
            let fields = HashMap::from([
                ("code".to_string(), Value::String(err.code.to_string())),
                ("message".to_string(), Value::String(err.message)),
                ("path".to_string(), Value::String(path.to_string())),
            ]);
            Value::ResultErr(Box::new(Value::Struct {
                name: "fs.error".to_string(),
                fields,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_float, parse_int};

    /// Deterministic xorshift so failures reproduce.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn digits(&mut self, max: u64) -> String {
            let n = 1 + self.next() % max;
            (0..n)
                .map(|_| char::from(b'0' + (self.next() % 10) as u8))
                .collect()
        }
    }

    /// RFC 0017 level N: generated lexemes must agree with `str::parse` wherever the
    /// grammar accepts them, and the grammar must reject what `str::parse` over-accepts.
    #[test]
    fn numeric_lexemes_match_std_parse() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        for i in 0..100_000 {
            let int = rng.digits(40);
            let frac = rng.digits(40);
            let sign = ["", "+", "-"][(rng.next() % 3) as usize];
            let exp = if rng.next() % 4 == 0 {
                format!(
                    "e{}{}",
                    ["", "+", "-"][(rng.next() % 3) as usize],
                    rng.digits(3)
                )
            } else {
                String::new()
            };
            let float = match i % 4 {
                0 => format!("{sign}{int}.{frac}{exp}"),
                1 => format!("{sign}.{frac}{exp}"),
                2 => format!("{sign}{int}.{exp}"),
                _ => format!("{sign}{int}{exp}"),
            };
            assert_eq!(parse_float(&float), float.parse::<f64>().ok(), "{float}");
            let int = format!("{sign}{int}");
            assert_eq!(parse_int(&int), int.parse::<i64>().ok(), "{int}");
        }
    }

    #[test]
    fn i64_boundaries() {
        for text in [
            "9223372036854775807",
            "9223372036854775808",
            "-9223372036854775808",
            "-9223372036854775809",
            "+9223372036854775807",
            "00000000000000000000009223372036854775807",
        ] {
            assert_eq!(parse_int(text), text.parse::<i64>().ok(), "{text}");
        }
    }

    #[test]
    fn rejects_what_std_over_accepts() {
        for text in [
            "inf", "-inf", "infinity", "NaN", "nan", "+nan", "1_0", "", ".", "+.", "e1", "1e",
            " 1", "1 ",
        ] {
            assert_eq!(parse_float(text), None, "{text:?}");
        }
        for text in ["", "+", "-", "+-1", "1.0", " 1", "١٢"] {
            assert_eq!(parse_int(text), None, "{text:?}");
        }
    }
}
