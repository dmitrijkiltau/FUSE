//! A user declaration named `text`, `list`, `fs` or `process` must win over the builtin
//! namespace of the same name in `check` and on every backend (RFC 0015).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const NAMESPACES: [&str; 4] = ["text", "list", "fs", "process"];

/// A user type whose methods are named like the builtins of the namespaces.
const TOOL: &str = r#"
interface Tool:
  fn len() -> String
  fn read() -> String
  fn exit() -> String

type Own:
  v: Int

impl Tool for Own:
  fn len() -> String:
    return "len ${self.v}"
  fn read() -> String:
    return "read ${self.v}"
  fn exit() -> String:
    return "exit ${self.v}"
"#;

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("fuse_ns_{tag}_{}_{nanos}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Runs `check`, then both backends, over `main` plus any sibling modules.
fn assert_user_declaration_wins(tag: &str, main: &str, modules: &[(&str, &str)], expected: &str) {
    let dir = temp_dir(tag);
    let entry = dir.join("main.fuse");
    fs::write(&entry, main).expect("write main module");
    for (name, source) in modules {
        fs::write(dir.join(format!("{name}.fuse")), source).expect("write module");
    }
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_fusec"))
            .args(args)
            .arg(&entry)
            .output()
            .expect("run fusec")
    };
    let check = run(&["--check"]);
    assert!(
        check.status.success(),
        "{tag} check failed: {}",
        String::from_utf8_lossy(&check.stderr)
    );
    for backend in ["ast", "native"] {
        let output = run(&["--run", "--backend", backend]);
        assert!(
            output.status.success(),
            "{tag} {backend} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected,
            "{tag} {backend}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn local_named_like_a_namespace() {
    for ns in NAMESPACES {
        let main = format!(
            "{TOOL}\napp \"p\":\n  let {ns} = Own(v=1)\n  print({ns}.v)\n  print({ns}.len())\n  print({ns}.read())\n  print({ns}.exit())\n"
        );
        assert_user_declaration_wins(
            &format!("local_{ns}"),
            &main,
            &[],
            "1\nlen 1\nread 1\nexit 1\n",
        );
    }
}

#[test]
fn parameter_named_like_a_namespace() {
    for ns in NAMESPACES {
        let main = format!(
            "{TOOL}\nfn f({ns}: Own) -> String:\n  return {ns}.read()\n\napp \"p\":\n  print(f(Own(v=2)))\n"
        );
        assert_user_declaration_wins(&format!("param_{ns}"), &main, &[], "read 2\n");
    }
}

#[test]
fn function_named_like_a_namespace() {
    for ns in NAMESPACES {
        let main =
            format!("fn {ns}() -> String:\n  return \"fn\"\n\napp \"p\":\n  print({ns}())\n");
        assert_user_declaration_wins(&format!("fn_{ns}"), &main, &[], "fn\n");
    }
}

#[test]
fn type_named_like_a_namespace() {
    for ns in NAMESPACES {
        let main =
            format!("type {ns}:\n  v: Int\n\napp \"p\":\n  let x = {ns}(v=3)\n  print(x.v)\n");
        assert_user_declaration_wins(&format!("type_{ns}"), &main, &[], "3\n");
    }
}

#[test]
fn config_and_enum_named_like_a_namespace() {
    for ns in NAMESPACES {
        let config = format!("config {ns}:\n  len: Int = 4\n\napp \"p\":\n  print({ns}.len)\n");
        assert_user_declaration_wins(&format!("config_{ns}"), &config, &[], "4\n");
        let variant = format!(
            "enum {ns}:\n  Read\n  Other\n\napp \"p\":\n  match {ns}.Read:\n    Read -> print(\"read\")\n    Other -> print(\"other\")\n"
        );
        assert_user_declaration_wins(&format!("enum_{ns}"), &variant, &[], "read\n");
    }
}

#[test]
fn imported_module_named_like_a_namespace() {
    for ns in NAMESPACES {
        let main = format!(
            "import {ns} from \"./{ns}\"\n\napp \"p\":\n  print({ns}.len(\"a\"))\n  print({ns}.read(\"b\"))\n  print({ns}.exit(7))\n"
        );
        let module = "fn len(s: String) -> String:\n  return \"len ${s}\"\n\nfn read(s: String) -> String:\n  return \"read ${s}\"\n\nfn exit(code: Int) -> String:\n  return \"exit ${code}\"\n";
        assert_user_declaration_wins(
            &format!("import_{ns}"),
            &main,
            &[(ns, module)],
            "len a\nread b\nexit 7\n",
        );
    }
}

/// A caller's parameter or local named like a namespace must not leak into a callee
/// that reads the builtin namespace (F12).
#[test]
fn callee_reads_namespace_while_caller_shadows_it() {
    let main = "fn count() -> Int:\n  return list.len([1, 2])\n\nfn viaparam(list: String = \"\"):\n  print(count())\n\nfn vialocal():\n  let list = \"x\"\n  print(count())\n  print(list)\n\napp \"p\":\n  viaparam()\n  vialocal()\n";
    assert_user_declaration_wins("callee_ns", main, &[], "2\n2\nx\n");
}

/// RFC 0017: the same rule for the members `to_int` and `to_float`.
#[test]
fn number_parsing_members_do_not_capture_user_declarations() {
    assert_user_declaration_wins(
        "to_int",
        r#"
interface Numeric:
  fn to_int() -> String
  fn to_float() -> String

type Own:
  v: Int

impl Numeric for Own:
  fn to_int() -> String:
    return "int ${self.v}"
  fn to_float() -> String:
    return "float ${self.v}"

fn to_int(s: String) -> String:
  return "fn ${s}"

fn param(text: Own) -> String:
  return text.to_float()

fn builtin() -> Int:
  return text.to_int("7") ?? 0

app "p":
  print(to_int("x"))
  print(param(Own(v=1)))
  print(builtin())
  let text = Own(v=2)
  print(text.to_int())
"#,
        &[],
        "fn x\nfloat 1\n7\nint 2\n",
    );
    assert_user_declaration_wins(
        "to_int_type",
        r#"
interface Make:
  fn to_int(s: String) -> Self

type text:
  v: String

impl Make for text:
  fn to_int(s: String) -> Self:
    return text(v=s)

app "p":
  let made = text.to_int("9")
  print(made.v)
"#,
        &[],
        "9\n",
    );
}
