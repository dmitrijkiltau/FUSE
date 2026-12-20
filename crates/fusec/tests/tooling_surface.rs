//! `text`, `list`, `fs`, `process` and `x?[i]` (RFC 0015): `check` diagnostics and
//! AST/native runtime behavior.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const BACKENDS: [&str; 2] = ["ast", "native"];

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("fuse_tooling_{tag}_{}_{nanos}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn fusec(args: &[&str], entry: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fusec"))
        .args(args)
        .arg(entry)
        .output()
        .expect("run fusec")
}

fn write_main(tag: &str, source: &str) -> PathBuf {
    let entry = temp_dir(tag).join("main.fuse");
    fs::write(&entry, source).expect("write program");
    entry
}

fn assert_check_ok(tag: &str, source: &str) {
    let output = fusec(&["--check"], &write_main(tag, source));
    assert!(
        output.status.success(),
        "{tag}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_check_error(tag: &str, source: &str, expected: &str) {
    let output = fusec(&["--check"], &write_main(tag, source));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{tag} unexpectedly passed");
    assert!(stderr.contains(expected), "{tag}: {stderr}");
}

/// `check` passes, then both backends print `expected` and exit with `code`.
fn assert_runs(tag: &str, source: &str, code: i32, expected: &str) {
    assert_check_ok(tag, source);
    let entry = write_main(tag, source);
    for backend in BACKENDS {
        let output = fusec(&["--run", "--backend", backend], &entry);
        assert_eq!(
            output.status.code(),
            Some(code),
            "{tag} {backend}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected,
            "{tag} {backend}"
        );
    }
}

fn assert_runtime_error(tag: &str, source: &str, expected: &str) {
    let entry = write_main(tag, source);
    for backend in BACKENDS {
        let output = fusec(&["--run", "--backend", backend], &entry);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{tag} {backend} succeeded");
        assert!(stderr.contains(expected), "{tag} {backend}: {stderr}");
    }
}

#[test]
fn text_sema() {
    assert_check_error(
        "text_arg",
        "app \"p\":\n  print(text.len(1))\n",
        "type mismatch: expected String, found Int",
    );
    assert_check_error(
        "text_arity",
        "app \"p\":\n  print(text.slice(\"a\", 0))\n",
        "expected 3 arguments, got 2",
    );
    assert_check_error(
        "text_unknown",
        "app \"p\":\n  print(text.upper(\"a\"))\n",
        "unknown text method upper",
    );
    assert_check_error(
        "list_arg",
        "app \"p\":\n  print(list.len(\"a\"))\n",
        "type mismatch: expected List<_>, found String",
    );
}

#[test]
fn text_runtime() {
    let program = r#"
app "p":
  for s in ["", "aé€😀"]:
    print("${text.len(s)} ${text.byte_len(s)} ${json.encode(text.chars(s))}")
  print(text.slice("aé€😀", 1, 2))
  print("[${text.slice("abc", 3, 0)}]")
  print("[${text.slice("", 0, 0)}]")
"#;
    assert_runs(
        "text_runtime",
        program,
        0,
        "0 0 []\n4 10 [\"a\",\"é\",\"€\",\"😀\"]\né€\n[]\n[]\n",
    );
    for (start, count) in [("4", "0"), ("2", "2"), ("0 - 1", "1"), ("0", "0 - 1")] {
        assert_runtime_error(
            "text_slice_range",
            &format!("app \"p\":\n  print(text.slice(\"abc\", {start}, {count}))\n"),
            "text.slice out of range",
        );
    }
}

#[test]
fn text_chars_elements_are_independent() {
    // Repeated chars may share storage in the native backend; no operation can observe that.
    let program = r#"
app "p":
  var cs = text.chars("ababééa")
  print(json.encode(cs))
  cs[0] = "z"
  let first = cs[0]
  cs[2] = cs[2] + "!"
  print(json.encode(cs))
  print("${first} ${cs[1]} ${cs[3]} ${cs[4] == cs[5]}")
  var out = ""
  for c in text.chars("banana"):
    out = out + c + c
  print(out)
  let a = text.chars("aaa")
  var b = text.chars("aaa")
  b[1] = "x"
  print("${json.encode(a)} ${json.encode(b)}")
"#;
    assert_runs(
        "text_chars_elements_are_independent",
        program,
        0,
        "[\"a\",\"b\",\"a\",\"b\",\"é\",\"é\",\"a\"]\n[\"z\",\"b\",\"a!\",\"b\",\"é\",\"é\",\"a\"]\nz b b true\nbbaannaannaa\n[\"a\",\"a\",\"a\"] [\"a\",\"x\",\"a\"]\n",
    );
}

#[test]
fn list_plus_single_item_literal() {
    // `xs + [e]` is lowered to a dedicated append on the native backend; it must stay `+`.
    let program = r#"
type P:
  n: Int

fn bump(xs: List<Int>) -> List<Int>:
  return xs + [list.len(xs)]

app "p":
  var xs: List<Int> = []
  xs = xs + [1]
  let ys = xs + [2]
  let zs = xs + [3]
  xs = xs + [4]
  print("${json.encode(xs)} ${json.encode(ys)} ${json.encode(zs)}")
  var ps: List<P> = []
  var i = 0
  while i < 3:
    ps = ps + [P(n=i * 2)]
    i = i + 1
  print(json.encode(ps))
  print(json.encode(bump(bump([]))))
  print(json.encode([[1]] + [[2, 3]] + [[]]))
  print("a" + [1])
  print(json.encode([1] + [2] + [3]))
  var strs = ["x"]
  strs = strs + ["y" + "z"]
  print(json.encode(strs))
"#;
    assert_runs(
        "list_plus_single_item_literal",
        program,
        0,
        "[1,4] [1,2] [1,3]\n[{\"n\":0},{\"n\":2},{\"n\":4}]\n[0,1]\n[[1],[2,3],[]]\na[1]\n[1,2,3]\n[\"x\",\"yz\"]\n",
    );
}

#[test]
fn text_number_parsing() {
    let program = r#"
app "p":
  let ints = ["0", "007", "+5", "-12", "9223372036854775807", "-9223372036854775808", "9223372036854775808", "", "+", "-", "1_000", " 1", "1 ", "1.0", "0x10", "١٢"]
  for s in ints:
    print("${json.encode(s)} ${json.encode(text.to_int(s))}")
  let floats = ["1", "1.", ".5", "-.5", "+1.5e3", "1E-2", "0.1", ".", "e5", "1e", "1e+", "inf", "-Infinity", "nan", "1_0.0", "1.5f", " 1.5", "0x1p3", "1e-999"]
  for s in floats:
    print("${json.encode(s)} ${json.encode(text.to_float(s))}")
  let big = text.to_float("1e999") ?? 0.0
  let small = text.to_float("-1e999") ?? 0.0
  let up = big > 1000000000000.0
  let down = small < 0.0 - 1000000000000.0
  print("${up} ${down}")
  print(text.to_int("12") ?? 0 + 1)
"#;
    assert_runs(
        "text_number_parsing",
        program,
        0,
        concat!(
            "\"0\" 0\n\"007\" 7\n\"+5\" 5\n\"-12\" -12\n",
            "\"9223372036854775807\" 9223372036854775807\n",
            "\"-9223372036854775808\" -9223372036854775808\n",
            "\"9223372036854775808\" null\n\"\" null\n\"+\" null\n\"-\" null\n",
            "\"1_000\" null\n\" 1\" null\n\"1 \" null\n\"1.0\" null\n\"0x10\" null\n\"١٢\" null\n",
            "\"1\" 1\n\"1.\" 1\n\".5\" 0.5\n\"-.5\" -0.5\n\"+1.5e3\" 1500\n\"1E-2\" 0.01\n",
            "\"0.1\" 0.1\n\".\" null\n\"e5\" null\n\"1e\" null\n\"1e+\" null\n",
            "\"inf\" null\n\"-Infinity\" null\n\"nan\" null\n\"1_0.0\" null\n\"1.5f\" null\n",
            "\" 1.5\" null\n\"0x1p3\" null\n\"1e-999\" 0\n",
            "true true\n12\n",
        ),
    );
    assert_check_error(
        "to_int_arg",
        "app \"p\":\n  print(text.to_int(1))\n",
        "type mismatch: expected String, found Int",
    );
    assert_check_error(
        "to_float_unwrapped",
        "app \"p\":\n  let x: Float = text.to_float(\"1\")\n  print(x)\n",
        "type mismatch",
    );
}

#[test]
fn list_len_runtime() {
    let program = r#"
fn total(xs: List<String>) -> Int:
  var i = 0
  while i < list.len(xs):
    i = i + 1
  return i * 2

app "p":
  print(list.len([]))
  print(list.len([[1], [2, 3]]))
  print(total(["a", "b", "c"]))
"#;
    assert_runs("list_len", program, 0, "0\n2\n6\n");
}

#[test]
fn list_optional_index() {
    let program = r#"
app "p":
  let xs = ["a", "b"]
  print(xs?[1] ?? "none")
  print(xs?[2] ?? "none")
  print(xs?[0 - 1] ?? "none")
  let m = {"k": "v"}
  print(m?["k"] ?? "none")
  print(m?["z"] ?? "none")
  let missing: List<String>? = null
  print(missing?[0] ?? "none")
  let present: List<String>? = xs
  print(present?[0] ?? "none")
"#;
    assert_runs(
        "optional_index",
        program,
        0,
        "b\nnone\nnone\nv\nnone\nnone\na\n",
    );
    assert_check_error(
        "optional_index_string",
        "app \"p\":\n  print(\"abc\"?[0])\n",
        "optional access on non-optional String",
    );
    assert_runtime_error(
        "plain_index_still_fails",
        "app \"p\":\n  let xs = [1]\n  print(xs[1])\n",
        "index out of bounds",
    );
}

#[test]
fn fs_capability() {
    let missing = "fs call requires capability fs";
    assert_check_error(
        "fs_missing",
        "app \"p\":\n  let r = fs.read(\"x\")\n",
        missing,
    );
    // Naming the builtin is enough: calling through a variable must not skip the gate.
    assert_check_error("fs_value", "app \"p\":\n  let r = fs.read\n", missing);
    assert_check_error(
        "fs_transaction",
        "requires db\nrequires fs\n\napp \"p\":\n  transaction:\n    let r = fs.read(\"x\")\n",
        "transaction blocks cannot use capability fs",
    );
    assert_check_error(
        "fs_spawn",
        "requires fs\n\napp \"p\":\n  let t = spawn:\n    let r = fs.read(\"x\")\n  await t\n",
        "spawn blocks cannot call side-effect builtin fs.*",
    );

    let dir = temp_dir("fs_leak");
    fs::write(
        dir.join("io.fuse"),
        "requires fs\n\nfn touch():\n  let r = fs.write(\"x\", \"y\")\n",
    )
    .expect("write module");
    let entry = dir.join("main.fuse");
    fs::write(
        &entry,
        "import { touch } from \"./io\"\n\napp \"p\":\n  touch()\n",
    )
    .expect("write program");
    let output = fusec(&["--check"], &entry);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && stderr.contains("leaks capability fs"),
        "{stderr}"
    );

    let unused = write_main("fs_unused", "requires fs\n\napp \"p\":\n  print(1)\n");
    let output = fusec(&["--check", "--strict-architecture"], &unused);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && stderr.contains("capability purity violation"),
        "{stderr}"
    );

    assert_check_ok(
        "fs_route_error_domain",
        "requires fs\nrequires network\n\nfn load() -> String!fs.error:\n  return fs.read(\"x\") ?!\n\nservice S at \"\":\n  get \"/x\" -> String!fs.error:\n    load() ?!\n\napp \"p\":\n  print(1)\n",
    );
}

#[test]
fn fs_runtime() {
    let dir = temp_dir("fs_runtime");
    fs::write(dir.join("latin1"), [0xff, 0xfe]).expect("write invalid UTF-8");
    fs::write(dir.join("nul"), "bad\0path").expect("write a path with a NUL byte");
    let root = dir.to_string_lossy().replace('\\', "/");
    let program = format!(
        r#"
requires fs

fn save(path: String, contents: String):
  match fs.write(path, contents):
    Ok(_):
      print("wrote")
    Err(e):
      print(e.code)

fn show(path: String):
  match fs.read(path):
    Ok(contents):
      print("read ${{contents}}")
    Err(e):
      print("${{e.code}} ${{e.path == path}}")

app "p":
  save("{root}/out", "a longer first version")
  save("{root}/out", "héllo")
  show("{root}/out")
  show("{root}/missing")
  show("{root}")
  show("{root}/latin1")
  match fs.read("{root}/nul"):
    Ok(contents):
      show(contents)
    Err(e):
      print(e.code)
  save("{root}/no/parent", "x")
"#
    );
    assert_runs(
        "fs_runtime",
        &program,
        0,
        "wrote\nwrote\nread héllo\nnot_found true\nis_directory true\ninvalid_utf8 true\ninvalid_path true\nnot_found\n",
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = dir.join("locked");
        fs::write(&locked, "x").expect("write file");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0)).expect("lock file");
        // Root reads the file regardless of its mode.
        if fs::read(&locked).is_err() {
            assert_runs(
                "fs_permission",
                &format!(
                    "requires fs\n\napp \"p\":\n  match fs.read(\"{root}/locked\"):\n    Ok(_):\n      print(\"read\")\n    Err(e):\n      print(e.code)\n"
                ),
                0,
                "permission_denied\n",
            );
        }
    }

    // A relative path resolves against the working directory, not the source file.
    let entry = write_main(
        "fs_relative",
        "requires fs\n\napp \"p\":\n  let r = fs.write(\"relative.txt\", \"x\")\n",
    );
    for backend in BACKENDS {
        let cwd = temp_dir("fs_cwd");
        let status = Command::new(env!("CARGO_BIN_EXE_fusec"))
            .args(["--run", "--backend", backend])
            .arg(&entry)
            .current_dir(&cwd)
            .status()
            .expect("run fusec");
        assert!(
            status.success() && cwd.join("relative.txt").exists(),
            "{backend}"
        );
    }
}

#[test]
fn exit_runtime() {
    for code in [0, 1, 255] {
        assert_runs(
            "exit_code",
            &format!("app \"p\":\n  print(\"bye\")\n  process.exit({code})\n  print(\"no\")\n"),
            code,
            "bye\n",
        );
    }
    for code in ["256", "0 - 1"] {
        assert_runtime_error(
            "exit_range",
            &format!("app \"p\":\n  process.exit({code})\n"),
            "process.exit code out of range",
        );
    }
    for (tag, context, source) in [
        (
            "exit_route",
            "route bodies",
            "requires network\n\nservice S at \"\":\n  get \"/x\" -> String:\n    process.exit(1)\n    \"ok\"\n\napp \"p\":\n  print(1)\n",
        ),
        (
            "exit_spawn",
            "spawn blocks",
            "app \"p\":\n  let t = spawn:\n    process.exit(1)\n  await t\n",
        ),
        (
            "exit_transaction",
            "transaction blocks",
            "requires db\n\napp \"p\":\n  transaction:\n    process.exit(1)\n",
        ),
        (
            "exit_test",
            "test blocks",
            "test \"t\":\n  process.exit(1)\n\napp \"p\":\n  print(1)\n",
        ),
    ] {
        assert_check_error(
            tag,
            source,
            &format!("process.exit is not allowed in {context}"),
        );
    }
}

/// The acceptance example on inputs the AOT lock does not cover.
#[test]
fn lexer_sketch_backends_agree() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/lexer_sketch.fuse");
    let dir = temp_dir("lexer");
    for (name, input, code, last_line) in [
        ("no_newline", "a\n  b # note", 0, "eof \"\" 12..12"),
        ("empty", "", 0, "eof \"\" 0..0"),
        (
            "bad_indent",
            "a\n    b\n  c\n",
            1,
            "error: inconsistent indentation at byte 10",
        ),
    ] {
        let path = dir.join(name);
        fs::write(&path, input).expect("write input");
        let outputs: Vec<_> = BACKENDS
            .iter()
            .map(|backend| {
                Command::new(env!("CARGO_BIN_EXE_fusec"))
                    .args(["--run", "--backend", backend])
                    .arg(&example)
                    .arg("--")
                    .arg(format!("--path={}", path.display()))
                    .output()
                    .expect("run lexer")
            })
            .collect();
        for output in &outputs {
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert_eq!(output.status.code(), Some(code), "{name}: {stdout}");
            assert_eq!(stdout.lines().last(), Some(last_line), "{name}");
        }
        assert_eq!(outputs[0].stdout, outputs[1].stdout, "{name}");
    }
}

#[test]
fn user_time_declarations_take_precedence() {
    assert_runs(
        "time_local",
        r#"
type Clock:
  now: Int

fn read(time: Clock) -> Int:
  return time.now

app "t":
  print(read(Clock(now=9)))
"#,
        0,
        "9\n",
    );
    assert_runs(
        "time_fn",
        r#"
requires network

fn time() -> Int:
  return 4

app "t":
  print(time())
"#,
        0,
        "4\n",
    );
    assert_runs(
        "time_enum",
        r#"
enum time:
  At(Int)

app "t":
  print(time.At(3))
"#,
        0,
        "time.At(3)\n",
    );

    let dir = temp_dir("time_import");
    fs::write(
        dir.join("clock.fuse"),
        "fn now() -> Int:\n  return 11\n\nfn time() -> Int:\n  return 12\n",
    )
    .expect("write module");
    for (file, source, expected) in [
        (
            "alias.fuse",
            "requires network\n\nimport time from \"./clock\"\n\napp \"t\":\n  print(time.now())\n",
            "11\n",
        ),
        (
            "item.fuse",
            "import { time } from \"./clock\"\n\napp \"t\":\n  print(time())\n",
            "12\n",
        ),
    ] {
        let entry = dir.join(file);
        fs::write(&entry, source).expect("write program");
        let check = fusec(&["--check"], &entry);
        assert!(
            check.status.success(),
            "{file}: {}",
            String::from_utf8_lossy(&check.stderr)
        );
        for backend in BACKENDS {
            let output = fusec(&["--run", "--backend", backend], &entry);
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                expected,
                "{file} {backend}"
            );
        }
    }
}

#[test]
fn builtin_time_still_needs_its_capability() {
    assert_check_error(
        "time_capability",
        "requires network\n\napp \"t\":\n  print(time.now())\n",
        "requires capability time",
    );
}

#[test]
fn http_error_is_a_result_error_domain() {
    assert_runs(
        "http_error_domain",
        r#"
requires network

fn fetch(url: String) -> String!http.error:
  let response = http.get(url) ?!
  return response.body

app "t":
  match fetch("ftp://x"):
    Ok(text):
      print(text)
    Err(e):
      print(e.code)
"#,
        0,
        "unsupported_scheme\n",
    );
}

#[test]
fn user_declarations_take_precedence_over_builtin_namespaces() {
    let dir = temp_dir("namespaces");
    fs::write(dir.join("mod.fuse"), "fn now() -> Int:\n  return 11\n").expect("write module");
    for name in [
        "db", "json", "html", "svg", "request", "response", "http", "time", "crypto",
    ] {
        fs::write(
            dir.join(format!("item_{name}.fuse")),
            format!("fn {name}() -> Int:\n  return 12\n"),
        )
        .expect("write module");
        let cases = [
            (
                "alias",
                format!("import {name} from \"./mod\"\n\napp \"t\":\n  print({name}.now())\n"),
                "11\n".to_string(),
            ),
            (
                "import",
                format!(
                    "import {{ {name} }} from \"./item_{name}\"\n\napp \"t\":\n  print({name}())\n"
                ),
                "12\n".to_string(),
            ),
            (
                "fn",
                format!("fn {name}() -> Int:\n  return 4\n\napp \"t\":\n  print({name}())\n"),
                "4\n".to_string(),
            ),
            (
                "enum",
                format!("enum {name}:\n  At(Int)\n\napp \"t\":\n  print({name}.At(3))\n"),
                format!("{name}.At(3)\n"),
            ),
            (
                "config",
                format!(
                    "config {name}:\n  zone: String = \"utc\"\n\napp \"t\":\n  print({name}.zone)\n"
                ),
                "utc\n".to_string(),
            ),
        ];
        for (kind, source, expected) in cases {
            let entry = dir.join(format!("{kind}_{name}.fuse"));
            fs::write(&entry, source).expect("write program");
            let check = fusec(&["--check"], &entry);
            assert!(
                check.status.success(),
                "{kind} {name}: {}",
                String::from_utf8_lossy(&check.stderr)
            );
            for backend in BACKENDS {
                let output = fusec(&["--run", "--backend", backend], &entry);
                assert_eq!(
                    String::from_utf8_lossy(&output.stdout),
                    expected,
                    "{kind} {name} {backend}"
                );
            }
        }
    }
}

#[test]
fn builtin_namespaces_still_need_their_capabilities() {
    for (tag, call, capability) in [
        ("cap_db", "db.exec(\"select 1\")", "db"),
        ("cap_http", "http.get(\"http://x\")", "network"),
        ("cap_crypto", "crypto.random_bytes(1)", "crypto"),
    ] {
        let other = if capability == "network" {
            "time"
        } else {
            "network"
        };
        assert_check_error(
            tag,
            &format!("requires {other}\n\napp \"t\":\n  print({call})\n"),
            &format!("requires capability {capability}"),
        );
    }
}

#[test]
fn svg_is_usable_as_an_html_tag() {
    assert_runs(
        "svg_tag",
        "app \"t\":\n  print(html.render(svg()))\n",
        0,
        "<svg></svg>\n",
    );
}

#[test]
fn http_response_is_a_type_name() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/", listener.local_addr().expect("address"));
    // One request per backend.
    let server = std::thread::spawn(move || {
        use std::io::{Read, Write};
        for stream in listener.incoming().take(BACKENDS.len()) {
            let mut stream = stream.expect("accept");
            let _ = stream.read(&mut [0; 1024]).expect("read request");
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi")
                .expect("write response");
        }
    });
    let source = r#"
requires network

fn fetch(url: String) -> http.response!http.error:
  return http.get(url)

fn status(response: http.response) -> Int:
  return response.status

app "t":
  match fetch("URL"):
    Ok(response):
      print(status(response))
      print(response.body)
    Err(e):
      print(e.code)
"#
    .replace("URL", &url);
    assert_runs("http_response_type", &source, 0, "200\nhi\n");
    server.join().expect("server");
}
