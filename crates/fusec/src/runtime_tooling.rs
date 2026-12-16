//! `text`, `list`, `fs` and `process` builtins (RFC 0015), shared by the AST and native
//! backends so both have the same results and error messages.

use std::collections::HashMap;
use std::io::{self, Write};

use crate::interp::Value;

/// Builtin namespaces that any user declaration of the same name shadows.
pub const NAMESPACES: [&str; 4] = ["text", "list", "fs", "process"];

pub const BUILTINS: [&str; 8] = [
    "text.len",
    "text.byte_len",
    "text.chars",
    "text.slice",
    "list.len",
    "fs.read",
    "fs.write",
    "process.exit",
];

/// Internal name native code uses for `x?[i]`.
pub const OPTIONAL_INDEX: &str = "index.optional";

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
