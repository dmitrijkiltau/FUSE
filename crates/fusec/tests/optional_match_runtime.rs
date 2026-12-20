//! `match` with `None` / `Some` on a `T?` value, which holds `null` or a bare `T`.

use std::fs;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn run_program(backend: &str, source: &str) -> String {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!("fuse_optional_match_{backend}_{stamp}.fuse"));
    fs::write(&path, source).expect("failed to write temp file");
    let output = Command::new(env!("CARGO_BIN_EXE_fusec"))
        .args(["--run", "--backend", backend])
        .arg(&path)
        .output()
        .expect("failed to run fusec");
    let _ = fs::remove_file(&path);
    assert!(
        output.status.success(),
        "{backend} stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn none_and_some_match_optionals_across_backends() {
    let program = r#"
type User:
  name: String

fn find(found: Bool) -> User?:
  if found:
    return User(name="ann")
  return null

fn num(found: Bool) -> Int?:
  if found:
    return 3
  return null

fn text(found: Bool) -> String?:
  if found:
    return "x"
  return null

fn bound(n: Int?) -> String:
  match n:
    Some(v):
      return "some ${v + 1}"
    None:
      return "none"

fn none_first(u: User?) -> String:
  match u:
    None -> "none"
    Some(x) -> x.name

fn unbound(s: String?) -> String:
  match s:
    Some(_) -> "some"
    None() -> "none"

app "OptionalMatch":
  print(bound(num(true)))
  print(bound(num(false)))
  print(none_first(find(true)))
  print(none_first(find(false)))
  print(unbound(text(true)))
  print(unbound(text(false)))
  let n: Int? = 5
  match n:
    None:
      print("none")
    Some(v):
      print(v)
  let z: Int? = null
  match z:
    Some(v):
      print(v)
    None:
      print("none")
"#;

    let expected = "some 4\nnone\nann\nnone\nsome\nnone\n5\nnone";
    for backend in ["ast", "native"] {
        assert_eq!(run_program(backend, program), expected, "{backend} stdout");
    }
}

#[test]
fn native_keeps_user_enum_variants_named_some_and_none() {
    let program = r#"
enum Maybe:
  Some(Int)
  None

fn show(m: Maybe) -> String:
  match m:
    Some(v) -> "some ${v}"
    None -> "none"

app "EnumSomeNone":
  print(show(Maybe.Some(1)))
  print(show(Maybe.None))
"#;

    assert_eq!(run_program("native", program), "some 1\nnone");
}

#[test]
fn optional_params_accept_values_and_null_across_backends() {
    let program = r#"
fn show(n: Int?) -> Int:
  return n ?? 0

fn flag(b: Bool?) -> Bool:
  return b ?? false

fn ratio(x: Float?) -> Float:
  return x ?? 1.5

fn label(n: Int?) -> String:
  match n:
    Some(v) -> "some ${v}"
    None -> "none"

fn pair(a: Int?, b: Int?) -> Int:
  return (a ?? 1) + (b ?? 2)

fn rec(n: Int?, d: Int) -> Int:
  if d == 0:
    return n ?? 9
  return rec(null, d - 1) + rec(d, 0)

app "OptionalParams":
  print(show(3))
  print(show(null))
  print(flag(true))
  print(flag(null))
  print(ratio(2.5))
  print(ratio(null))
  print(label(3))
  print(label(null))
  print(pair(3, null))
  print(pair(null, 4))
  print(rec(5, 2))
"#;

    let expected = "3\n0\ntrue\nfalse\n2.5\n1.5\nsome 3\nnone\n5\n5\n12";
    for backend in ["ast", "native"] {
        assert_eq!(run_program(backend, program), expected, "{backend} stdout");
    }
}
