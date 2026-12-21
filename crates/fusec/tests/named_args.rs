//! Named arguments on function calls (RFC 0021): binding, diagnostics, and backend parity.

use std::path::{Path, PathBuf};
use std::process::Command;

use fusec::{diag::Diag, loader, sema};

const LIB: &str = r#"
fn rect(w: Int, h: Int = 2) -> Int:
  return w * 10 + h
"#;

const MAIN: &str = r#"
import Lib from "./lib"
import { rect } from "./lib"

type P:
  x: Int
  y: Int = 2

interface Shape:
  fn scale(k: Int, off: Int = 0) -> Int

impl Shape for P:
  fn scale(k: Int, off: Int = 0) -> Int:
    return self.x * 100 + k * 10 + off

fn add(a: Int, b: Int = 10) -> Int:
  return a * 100 + b

fn first<T>(v: T, d: T) -> T:
  return v

fn show(label: String, n: Int) -> String:
  return "${label}=${n}"

fn bump(n: Int) -> Int:
  print("bump ${n}")
  return n

app "t":
  print(add(1, b = 5))
  print(add(a = 1, b = 5))
  print(add(b = 1, a = 5))
  print(add(a = 7))
  print(add(1))
  let p = P(x = 3)
  print(p.x)
  print(Lib.rect(w = 4))
  print(Lib.rect(3, h = 5))
  print(rect(h = 5, w = 6))
  print(first(d = 1, v = 2))
  print(show(n = 4, label = "k"))
  print(p.scale(k = 2))
  print(p.scale(2, off = 5))
  print(add(b = bump(1), a = bump(2)))
"#;

const EXPECTED: &str =
    "105\n105\n501\n710\n110\n3\n42\n35\n65\n2\nk=4\n320\n325\nbump 1\nbump 2\n201\n";

fn project(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("named_args_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create project dir");
    std::fs::write(dir.join("lib.fuse"), LIB).expect("write lib");
    dir
}

fn analyze(dir: &Path, src: &str) -> Vec<Diag> {
    let (registry, mut diags) = loader::load_program_with_modules(&dir.join("main.fuse"), src);
    if diags.is_empty() {
        let (_analysis, sema_diags) = sema::analyze_registry(&registry);
        diags = sema_diags;
    }
    diags
}

fn run(backend: &str, path: &Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_fusec"))
        .args(["--run", "--backend", backend])
        .arg(path)
        .output()
        .expect("run fusec");
    assert!(
        output.status.success(),
        "{backend} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn named_arguments_bind_the_same_on_ast_and_native() {
    let dir = project("run");
    let path = dir.join("main.fuse");
    std::fs::write(&path, MAIN).expect("write main");
    assert!(analyze(&dir, MAIN).is_empty());
    for backend in ["ast", "native"] {
        assert_eq!(run(backend, &path), EXPECTED, "{backend}");
    }
}

/// Messages and codes of the diagnostics for a program with one body statement.
fn problems(name: &str, body: &str) -> Vec<(Option<String>, String)> {
    let dir = project(name);
    let src = format!(
        "requires db\nrequires time\n\ntype P:\n  x: Int\n\nfn add(a: Int, b: Int = 10) -> Int:\n  return a + b\n\nfn two(a: Int, b: Int) -> Int:\n  return a + b\n\napp \"t\":\n  {body}\n"
    );
    analyze(&dir, &src)
        .into_iter()
        .map(|diag| (diag.code, diag.message))
        .collect()
}

fn expect_one(name: &str, body: &str, code: Option<&str>, needle: &str) {
    let found = problems(name, body);
    assert_eq!(found.len(), 1, "{body}: {found:?}");
    assert_eq!(found[0].0.as_deref(), code, "{body}: {found:?}");
    assert!(found[0].1.contains(needle), "{body}: {found:?}");
}

#[test]
fn unknown_duplicate_and_missing_arguments_are_diagnosed() {
    expect_one(
        "unknown",
        "print(add(c = 1))",
        Some("FUSE_CALL_UNKNOWN_ARGUMENT"),
        "unknown argument `c`",
    );
    expect_one(
        "dup_named",
        "print(add(a = 1, a = 2))",
        Some("FUSE_CALL_DUPLICATE_ARGUMENT"),
        "`a`",
    );
    expect_one(
        "dup_positional",
        "print(add(1, a = 2))",
        Some("FUSE_CALL_DUPLICATE_ARGUMENT"),
        "`a`",
    );
    expect_one(
        "missing",
        "print(two(a = 1))",
        Some("FUSE_WRONG_ARITY"),
        "missing argument `b`",
    );
    expect_one(
        "missing_first",
        "print(add(b = 2))",
        Some("FUSE_WRONG_ARITY"),
        "missing argument `a`",
    );
}

#[test]
fn positional_arguments_cannot_follow_named_ones() {
    expect_one(
        "positional_after",
        "print(add(a = 1, 2))",
        Some("FUSE_CALL_POSITIONAL_AFTER_NAMED"),
        "positional",
    );
}

#[test]
fn named_arguments_are_type_checked_against_their_parameter() {
    expect_one(
        "type",
        "print(add(a = \"s\"))",
        None,
        "expected Int, found String",
    );
    expect_one(
        "type_second",
        "print(two(b = \"s\", a = 1))",
        None,
        "expected Int, found String",
    );
}

#[test]
fn builtins_do_not_take_named_arguments() {
    expect_one(
        "builtin",
        "print(\"a\", sep = \",\")",
        Some("FUSE_CALL_UNKNOWN_ARGUMENT"),
        "builtins do not take named arguments",
    );
}

#[test]
fn builtins_outside_the_table_stay_positional() {
    // `db.exec` is not in `builtin_sigs.rs`: names are rejected, one diagnostic per name.
    let found = problems("db_exec_named", "print(db.exec(\"select 1\", params = []))");
    assert!(
        found.iter().any(|(code, message)| {
            code.as_deref() == Some("FUSE_CALL_UNKNOWN_ARGUMENT")
                && message.contains("builtins do not take named arguments")
        }),
        "{found:?}"
    );
}

#[test]
fn builtin_members_in_the_table_take_named_arguments() {
    for (name, body) in [
        (
            "slice_swapped",
            "print(text.slice(\"hello\", count = 2, start = 1))",
        ),
        (
            "slice_first_named",
            "print(text.slice(count = 2, s = \"hello\", start = 1))",
        ),
        ("slice_mixed", "print(text.slice(\"hello\", 1, count = 2))"),
        ("all_named", "print(text.to_int(s = \"5\"))"),
        (
            "time_all_named",
            "print(time.format(epoch = 0, fmt = \"%Y\"))",
        ),
        (
            "time_reordered",
            "print(time.format(fmt = \"%Y\", epoch = 0))",
        ),
        ("no_args", "print(time.now())"),
    ] {
        let found = problems(name, body);
        assert!(found.is_empty(), "{body}: {found:?}");
    }
    // A user function named like a builtin member's owner keeps taking names.
    assert!(problems("user_fn_named", "print(add(b = 1, a = 2))").is_empty());
}

#[test]
fn builtin_call_diagnostics_match_user_functions() {
    expect_one(
        "builtin_unknown",
        "print(text.slice(\"hello\", 1, 2, extra = 3))",
        Some("FUSE_CALL_UNKNOWN_ARGUMENT"),
        "unknown argument `extra`",
    );
    expect_one(
        "builtin_duplicate",
        "print(text.slice(\"hello\", 1, count = 2, start = 3))",
        Some("FUSE_CALL_DUPLICATE_ARGUMENT"),
        "`start`",
    );
    expect_one(
        "builtin_missing",
        "print(text.slice(\"hello\", start = 1))",
        Some("FUSE_WRONG_ARITY"),
        "missing argument `count`",
    );
    expect_one(
        "builtin_positional_after_named",
        "print(text.slice(\"hello\", count = 2, 1))",
        Some("FUSE_CALL_POSITIONAL_AFTER_NAMED"),
        "positional",
    );
    expect_one(
        "builtin_type",
        "print(text.slice(\"hello\", start = \"x\", count = 1))",
        None,
        "expected Int, found String",
    );
    expect_one(
        "builtin_unknown_all_named",
        "print(text.len(x = \"a\"))",
        Some("FUSE_CALL_UNKNOWN_ARGUMENT"),
        "unknown argument `x`",
    );
}

const BUILTIN_RUN: &str = r#"
requires time

fn tick(n: Int) -> Int:
  print("tick ${n}")
  return n

app "t":
  print(text.slice("hello", count = 2, start = 1))
  print(text.slice(count = 3, s = "abcdef", start = 2))
  print(text.slice(s = "hello", start = 0, count = 1))
  print(text.len(s = "abc"))
  print(time.format(epoch = 0, fmt = "%Y"))
  print(time.format(fmt = "%Y-%m", epoch = 86400000 * 40))
  print(text.slice("hello", count = tick(1), start = tick(2)))
"#;

#[test]
fn builtin_named_arguments_bind_the_same_on_ast_and_native() {
    let dir = project("builtin_run");
    let path = dir.join("main.fuse");
    std::fs::write(&path, BUILTIN_RUN).expect("write main");
    assert!(analyze(&dir, BUILTIN_RUN).is_empty());
    // `text.slice("hello", count = 2, start = 1)` is `el`: a positional fallback would print `l`.
    let expected = "el\ncde\nh\n3\n1970\n1970-02\ntick 1\ntick 2\nl\n";
    for backend in ["ast", "native"] {
        assert_eq!(run(backend, &path), expected, "{backend}");
    }
}

/// A one-shot HTTP server that answers `count` requests and returns what it received.
fn serve_and_record(count: usize) -> (u16, std::thread::JoinHandle<Vec<String>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let handle = std::thread::spawn(move || {
        let mut seen = Vec::new();
        for _ in 0..count {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = vec![0u8; 8192];
            let mut total = 0;
            loop {
                let n = stream.read(&mut buf[total..]).unwrap_or(0);
                total += n;
                let text = String::from_utf8_lossy(&buf[..total]).to_string();
                let header_end = text.find("\r\n\r\n");
                let length = text
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if n == 0 || header_end.is_some_and(|end| total >= end + 4 + length) {
                    break;
                }
            }
            seen.push(String::from_utf8_lossy(&buf[..total]).to_string());
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
        seen
    });
    (port, handle)
}

#[test]
fn skipped_optional_http_arguments_behave_as_absent() {
    let src = r#"
requires network

app "t":
  let url = env("UPSTREAM") ?? ""
  let a = http.get(url, headers = {"x-a": "1"})
  let b = http.post(url, body = "payload", timeout_ms = 5000)
  let c = http.request(method = "GET", url = url, timeout_ms = 5000)
  let d = http.post(body = "p2", url = url, headers = {"x-d": "4"}, timeout_ms = 5000)
  match a:
    Ok(r):
      print("a ${r.status}")
    Err(e):
      print("a ${e.code}")
  match b:
    Ok(r):
      print("b ${r.status}")
    Err(e):
      print("b ${e.code}")
  match c:
    Ok(r):
      print("c ${r.status}")
    Err(e):
      print("c ${e.code}")
  match d:
    Ok(r):
      print("d ${r.status}")
    Err(e):
      print("d ${e.code}")
"#;
    let mut recorded = Vec::new();
    for backend in ["ast", "native"] {
        let dir = project(&format!("http_{backend}"));
        let path = dir.join("main.fuse");
        std::fs::write(&path, src).expect("write main");
        let (port, server) = serve_and_record(4);
        let output = Command::new(env!("CARGO_BIN_EXE_fusec"))
            .args(["--run", "--backend", backend])
            .arg(&path)
            .env("UPSTREAM", format!("http://127.0.0.1:{port}/x"))
            .output()
            .expect("run fusec");
        assert!(
            output.status.success(),
            "{backend}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "a 200\nb 200\nc 200\nd 200\n",
            "{backend}"
        );
        let seen = server.join().expect("server thread");
        assert!(
            seen[0].starts_with("GET /x") && seen[0].to_ascii_lowercase().contains("x-a: 1"),
            "{}",
            seen[0]
        );
        assert!(
            seen[1].starts_with("POST /x") && seen[1].ends_with("payload"),
            "{}",
            seen[1]
        );
        assert!(seen[2].starts_with("GET /x"), "{}", seen[2]);
        assert!(
            seen[3].starts_with("POST /x")
                && seen[3].ends_with("p2")
                && seen[3].to_ascii_lowercase().contains("x-d: 4"),
            "{}",
            seen[3]
        );
        recorded.push(
            seen.iter()
                .map(|text| {
                    text.lines()
                        .filter(|line| {
                            let lower = line.to_ascii_lowercase();
                            !lower.starts_with("host:") && !lower.starts_with("user-agent:")
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(recorded[0], recorded[1], "requests differ between backends");
}

#[test]
fn struct_literals_keep_working() {
    let dir = project("struct");
    let src = "type P:\n  x: Int\n  y: Int = 2\n\napp \"t\":\n  let p = P(x = 1)\n  print(p.y)\n";
    assert!(analyze(&dir, src).is_empty());
}

#[test]
fn positional_arguments_to_a_struct_literal_are_rejected() {
    let found = problems("struct_positional", "print(P(1, x = 1))");
    assert!(!found.is_empty(), "{found:?}");
}

/// The checker takes names and optional flags from `builtin_sigs.rs` and asserts (in debug
/// builds) that the arity it knows matches. Naming every parameter of every entry reaches each
/// checker signature; no binding diagnostic may come back.
#[test]
fn every_builtin_in_the_table_binds_by_name() {
    for (qualified, params) in fusec::builtin_sigs::BUILTIN_SIGS {
        let args = params
            .iter()
            .map(|param| format!("{} = 0", param.name))
            .collect::<Vec<_>>()
            .join(", ");
        let body = format!("print({qualified}({args}))");
        let found = problems(&format!("table_{}", qualified.replace('.', "_")), &body);
        for (code, message) in &found {
            assert!(
                !matches!(
                    code.as_deref(),
                    Some(
                        "FUSE_CALL_UNKNOWN_ARGUMENT"
                            | "FUSE_CALL_DUPLICATE_ARGUMENT"
                            | "FUSE_CALL_POSITIONAL_AFTER_NAMED"
                            | "FUSE_WRONG_ARITY"
                    )
                ) && !message.contains("unknown type")
                    && !message.contains("has no field")
                    && !message.contains("unknown "),
                "{body}: {found:?}"
            );
        }
        // Dropping the optional tail is still a valid call.
        let required = params.iter().filter(|param| !param.optional).count();
        if required < params.len() {
            let args = params[..required]
                .iter()
                .map(|param| format!("{} = 0", param.name))
                .collect::<Vec<_>>()
                .join(", ");
            let body = format!("print({qualified}({args}))");
            let found = problems(&format!("table_req_{}", qualified.replace('.', "_")), &body);
            assert!(
                found
                    .iter()
                    .all(|(code, _)| code.as_deref() != Some("FUSE_WRONG_ARITY")),
                "{body}: {found:?}"
            );
        }
    }
}

/// Splits a parameter list on top-level commas (`Map<String, String>` has one inside `<>`).
fn split_params(list: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut current = String::new();
    for c in list.chars() {
        match c {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                out.push(current.trim().to_string());
                current.clear();
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    if !current.trim().is_empty() {
        out.push(current.trim().to_string());
    }
    out
}

/// The documentation names the same parameters as `builtin_sigs.rs`: the table in
/// `spec/runtime.md`, and every `` `ns.member(...)` `` signature written there or in the guide.
#[test]
fn documented_builtin_parameters_match_the_table() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let spec = std::fs::read_to_string(root.join("spec/runtime.md")).expect("read spec");
    let guide = std::fs::read_to_string(root.join("guides/reference.md")).expect("read guide");
    for (qualified, params) in fusec::builtin_sigs::BUILTIN_SIGS {
        let expected: Vec<String> = params
            .iter()
            .map(|p| format!("{}{}", p.name, if p.optional { "?" } else { "" }))
            .collect();
        // The table row.
        let row = spec
            .lines()
            .find_map(|line| line.strip_prefix(&format!("| `{qualified}` | ")))
            .unwrap_or_else(|| panic!("spec/runtime.md has no table row for {qualified}"));
        let cell = row.trim_end_matches('|').trim();
        let documented: Vec<String> = if cell == "(none)" {
            Vec::new()
        } else {
            cell.split(", ")
                .map(|p| p.trim_matches('`').to_string())
                .collect()
        };
        assert_eq!(documented, expected, "table row of {qualified}");
        // Signatures written as `ns.member(name: Type, ...)`.
        for (label, text) in [("spec", &spec), ("guide", &guide)] {
            for line in text
                .lines()
                .filter(|line| !line.starts_with("| `") || label == "guide")
            {
                let Some(start) = line.find(&format!("`{qualified}(")) else {
                    continue;
                };
                let rest = &line[start + qualified.len() + 2..];
                let Some(end) = rest.find(")`").or_else(|| rest.find(") ")) else {
                    continue;
                };
                let names: Vec<String> = split_params(&rest[..end])
                    .iter()
                    .map(|param| {
                        let name = param.split(':').next().unwrap_or("").trim();
                        name.to_string()
                    })
                    .collect();
                // Calls with values (`svg.inline("logo")`) and `...` are not signatures.
                let is_name = |name: &String| {
                    !name.is_empty()
                        && name
                            .trim_end_matches('?')
                            .chars()
                            .all(|c| c.is_ascii_lowercase() || c == '_')
                };
                if !names.iter().all(is_name) {
                    continue;
                }
                let bare: Vec<String> = names
                    .iter()
                    .map(|name| name.trim_end_matches('?').to_string())
                    .collect();
                let table: Vec<String> = params.iter().map(|p| p.name.to_string()).collect();
                assert_eq!(bare, table, "{label}: {line}");
            }
        }
    }
}

#[test]
fn request_and_response_builtins_take_names_in_a_route() {
    use std::io::{Read, Write};
    let src = r#"
requires network

service Site at "/":
  get "/" -> String:
    response.header(value = "yes", name = "x-named")
    response.cookie(value = "abc", name = "sid")
    return request.header(name = "x-in") ?? "none"

app "t":
  serve(PORT)
"#;
    let mut seen = Vec::new();
    for backend in ["ast", "native"] {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("bind")
            .local_addr()
            .expect("addr")
            .port();
        let dir = project(&format!("route_{backend}"));
        let path = dir.join("main.fuse");
        std::fs::write(&path, src.replace("PORT", &port.to_string())).expect("write main");
        let child = Command::new(env!("CARGO_BIN_EXE_fusec"))
            .args(["--run", "--backend", backend])
            .arg(&path)
            .env("FUSE_MAX_REQUESTS", "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn fusec");
        let mut response = String::new();
        for _ in 0..100 {
            if let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) {
                stream
                    .write_all(
                        b"GET / HTTP/1.1\r\nHost: x\r\nx-in: hello\r\nConnection: close\r\n\r\n",
                    )
                    .expect("write");
                let _ = stream.read_to_string(&mut response);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let output = child.wait_with_output().expect("wait");
        assert!(
            output.status.success(),
            "{backend}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let lower = response.to_ascii_lowercase();
        assert!(lower.contains("x-named: yes"), "{backend}: {response}");
        assert!(
            lower.contains("set-cookie: sid=abc"),
            "{backend}: {response}"
        );
        assert!(response.ends_with("\"hello\""), "{backend}: {response}");
        seen.push(
            response
                .lines()
                .filter(|l| !l.starts_with("X-Request-Id"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    assert_eq!(seen[0], seen[1], "responses differ between backends");
}

/// A function or builtin named without being called is an error: the native backend has no function
/// values, so the checker rejects them for both backends.
#[test]
fn functions_are_not_values() {
    for (name, body, what) in [
        ("fn_let", "let g = add", "add"),
        ("builtin_let", "let f = text.slice", "text.slice"),
        ("fn_arg", "print(add)", "add"),
    ] {
        let found = problems(name, body);
        assert!(
            found.iter().any(|(code, message)| {
                code.as_deref() == Some("FUSE_FUNCTION_AS_VALUE") && message.contains("not a value")
            }),
            "{what}: {found:?}"
        );
    }
    // Calls, including calls through a module member and with names, are unaffected.
    for (name, body) in [
        ("call", "print(add(1))"),
        ("call_named", "print(add(b = 1, a = 2))"),
        ("call_builtin", "print(text.len(\"x\"))"),
        ("nested", "print(add(add(1), 2))"),
        // A callee that itself contains calls (`db.from(..).count()`) is still a callee.
        ("chained", "print(db.from(\"t\").count())"),
    ] {
        let found = problems(name, body);
        assert!(found.is_empty(), "{body}: {found:?}");
    }
}
