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
        "type P:\n  x: Int\n\nfn add(a: Int, b: Int = 10) -> Int:\n  return a + b\n\nfn two(a: Int, b: Int) -> Int:\n  return a + b\n\napp \"t\":\n  {body}\n"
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
fn typed_builtin_members_do_not_take_named_arguments_either() {
    // `text.slice` has a declared signature, so the checker once bound the names; the AST
    // backend then refused at run time and native bound by position (`l` instead of `el`).
    let found = problems(
        "builtin_member_reordered",
        "print(text.slice(\"hello\", count = 2, start = 1))",
    );
    // One diagnostic per named argument.
    assert_eq!(found.len(), 2, "{found:?}");
    for (code, message) in &found {
        assert_eq!(
            code.as_deref(),
            Some("FUSE_CALL_UNKNOWN_ARGUMENT"),
            "{found:?}"
        );
        assert!(
            message.contains("builtins do not take named arguments"),
            "{found:?}"
        );
    }
    expect_one(
        "builtin_member_single",
        "print(text.slice(\"hello\", 1, count = 2))",
        Some("FUSE_CALL_UNKNOWN_ARGUMENT"),
        "unknown argument `count`",
    );
    // A call with names only is read as a struct literal, so it is still an error (with a
    // less helpful message until RFC 0023 stage 2).
    assert!(!problems("builtin_member_all_named", "print(text.to_int(s = \"5\"))").is_empty());
    // Positional calls to the same builtins are fine.
    assert!(
        problems(
            "builtin_member_positional",
            "print(text.slice(\"hello\", 1, 2))"
        )
        .is_empty()
    );
    // A user function with the same member name is not a builtin and still takes names.
    assert!(problems("user_fn_named", "print(add(b = 1, a = 2))").is_empty());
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
