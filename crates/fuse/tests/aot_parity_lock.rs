use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug)]
enum RuntimeKind {
    Ast,
    Native,
    Aot,
}

impl RuntimeKind {
    fn label(self) -> &'static str {
        match self {
            RuntimeKind::Ast => "ast",
            RuntimeKind::Native => "native",
            RuntimeKind::Aot => "aot",
        }
    }
}

fn temp_project_dir() -> PathBuf {
    let mut dir = std::env::temp_dir();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    dir.push(format!("fuse_aot_parity_lock_{nanos}_{counter}_{pid}"));
    dir
}

fn write_manifest_project(dir: &Path, source: &str) {
    fs::write(
        dir.join("fuse.toml"),
        r#"
[package]
entry = "main.fuse"
app = "ParityLock"
"#,
    )
    .expect("write fuse.toml");
    fs::write(dir.join("main.fuse"), source).expect("write main.fuse");
}

fn default_aot_binary_path(dir: &Path) -> PathBuf {
    let name = if cfg!(windows) {
        "program.aot.exe"
    } else {
        "program.aot"
    };
    dir.join(".fuse").join("build").join(name)
}

fn build_release_aot(dir: &Path) {
    let exe = env!("CARGO_BIN_EXE_fuse");
    let output = Command::new(exe)
        .arg("build")
        .arg("--manifest-path")
        .arg(dir)
        .arg("--release")
        .arg("--color")
        .arg("never")
        .output()
        .expect("run fuse build --release");
    assert!(
        output.status.success(),
        "build stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let aot = default_aot_binary_path(dir);
    assert!(aot.exists(), "expected {}", aot.display());
}

fn run_mode(dir: &Path, kind: RuntimeKind, mode: &str, db_url: Option<&str>) -> Output {
    match kind {
        RuntimeKind::Ast | RuntimeKind::Native => {
            let exe = env!("CARGO_BIN_EXE_fuse");
            let backend = kind.label();
            let mut cmd = Command::new(exe);
            cmd.arg("run")
                .arg("--manifest-path")
                .arg(dir)
                .arg("--backend")
                .arg(backend)
                .env("APP_MODE", mode)
                .env("FUSE_COLOR", "never")
                .env("NO_COLOR", "1");
            if let Some(db_url) = db_url {
                cmd.env("FUSE_DB_URL", db_url);
            }
            cmd.output().expect("run fuse backend")
        }
        RuntimeKind::Aot => {
            let aot = default_aot_binary_path(dir);
            let mut cmd = Command::new(&aot);
            cmd.current_dir(dir)
                .env("APP_MODE", mode)
                .env("FUSE_COLOR", "never")
                .env("NO_COLOR", "1");
            if let Some(db_url) = db_url {
                cmd.env("FUSE_DB_URL", db_url);
            }
            cmd.output().expect("run aot binary")
        }
    }
}

fn normalize_text(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).replace("\r\n", "\n")
}

fn assert_success(mode: &str, kind: RuntimeKind, output: &Output) -> (String, String) {
    let stdout = normalize_text(&output.stdout);
    let stderr = normalize_text(&output.stderr);
    assert!(
        output.status.success(),
        "mode={mode} backend={} stdout={stdout} stderr={stderr}",
        kind.label()
    );
    (stdout, stderr)
}

fn failure_class(stderr: &str) -> &'static str {
    if stderr.contains("class=panic") {
        "panic"
    } else if stderr.contains("class=runtime_fatal") || stderr.contains("assert failed") {
        "runtime_fatal"
    } else {
        "unknown"
    }
}

fn assert_runtime_fatal(
    mode: &str,
    kind: RuntimeKind,
    output: &Output,
    expected_message: &str,
) -> String {
    let stdout = normalize_text(&output.stdout);
    let stderr = normalize_text(&output.stderr);
    assert!(
        !output.status.success(),
        "mode={mode} backend={} expected failure; stdout={stdout} stderr={stderr}",
        kind.label()
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "mode={mode} backend={} status={:?} stderr={stderr}",
        kind.label(),
        output.status
    );
    assert!(
        stderr.contains(expected_message),
        "mode={mode} backend={} stderr={stderr}",
        kind.label()
    );
    let class = failure_class(&stderr);
    assert_eq!(
        class,
        "runtime_fatal",
        "mode={mode} backend={} stderr={stderr}",
        kind.label()
    );
    class.to_string()
}

fn extract_log_line(stderr: &str, marker: &str, kind: RuntimeKind) -> String {
    stderr
        .lines()
        .find(|line| line.contains(marker))
        .unwrap_or_else(|| {
            panic!(
                "backend={} missing marker {marker}; stderr={stderr}",
                kind.label()
            )
        })
        .to_string()
}

fn assert_all_equal(label: &str, values: &[(RuntimeKind, String)]) {
    let baseline = &values[0].1;
    for (kind, value) in values.iter().skip(1) {
        assert_eq!(
            value,
            baseline,
            "{label} diverged for backend={} baseline_backend={} baseline={baseline} actual={value}",
            kind.label(),
            values[0].0.label()
        );
    }
}

#[test]
fn aot_parity_lock_matrix_is_observable_equivalent() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");

    write_manifest_project(
        &dir,
        r#"
requires db

config App:
  mode: String = env("APP_MODE") ?? "spawn"

fn run_spawn():
  let left = spawn:
    40 + 2
  let right = spawn:
    8
  let a = await left
  let b = await right
  print(a + b)

fn run_json():
  print(json.encode(json.decode("{\"b\":2,\"a\":1}")))
  print(json.encode({"arr": [1, 2, 3], "ok": true}))

fn run_log():
  log("info", "text parity")
  log("info", "json parity", 7)
  print("logged")

fn run_error():
  assert(false, "parity-boom")

fn tx_setup():
  db.exec("create table if not exists items (id integer)")

fn tx_prime():
  tx_setup()
  db.exec("delete from items")
  transaction:
    db.exec("insert into items (id) values (1)")
  print("primed")

fn tx_rollback():
  tx_setup()
  transaction:
    db.exec("insert into items (id) values (2)")
    assert(false, "rollback-boom")

type LexError:
  message: String
  pos: Int

fn lex_check(x: Int) -> Int!LexError:
  if x > 1:
    return Err(LexError(message="big", pos=x))
  return Ok(x)

fn show_result(r: Int!LexError):
  match r:
    Ok(v) -> print("ok ${v}")
    Err(e) -> print("err ${e.message} @${e.pos}")

fn run_result():
  let r: Int!LexError = Ok(1)
  show_result(r)
  show_result(lex_check(5))

fn tx_status():
  tx_setup()
  print(json.encode(db.query("select id from items order by id")))

app "ParityLock":
  if App.mode == "spawn":
    run_spawn()
  if App.mode == "json":
    run_json()
  if App.mode == "log":
    run_log()
  if App.mode == "result":
    run_result()
  if App.mode == "error":
    run_error()
  if App.mode == "tx-prime":
    tx_prime()
  if App.mode == "tx-rollback":
    tx_rollback()
  if App.mode == "tx-status":
    tx_status()
"#,
    );

    build_release_aot(&dir);

    let runtimes = [RuntimeKind::Ast, RuntimeKind::Native, RuntimeKind::Aot];

    let mut spawn_outputs = Vec::new();
    for kind in runtimes {
        let output = run_mode(&dir, kind, "spawn", None);
        let (stdout, _stderr) = assert_success("spawn", kind, &output);
        spawn_outputs.push((kind, stdout));
    }
    assert_all_equal("spawn stdout", &spawn_outputs);

    let mut json_outputs = Vec::new();
    for kind in runtimes {
        let output = run_mode(&dir, kind, "json", None);
        let (stdout, _stderr) = assert_success("json", kind, &output);
        json_outputs.push((kind, stdout));
    }
    assert_all_equal("json stdout", &json_outputs);

    let mut result_outputs = Vec::new();
    for kind in runtimes {
        let output = run_mode(&dir, kind, "result", None);
        let (stdout, _stderr) = assert_success("result", kind, &output);
        assert_eq!(
            stdout.trim(),
            "ok 1\nerr big @5",
            "backend={}",
            kind.label()
        );
        result_outputs.push((kind, stdout));
    }
    assert_all_equal("result stdout", &result_outputs);

    let mut log_text_lines = Vec::new();
    let mut log_json_lines = Vec::new();
    for kind in runtimes {
        let output = run_mode(&dir, kind, "log", None);
        let (stdout, stderr) = assert_success("log", kind, &output);
        assert_eq!(
            stdout.trim(),
            "logged",
            "backend={} stdout={stdout}",
            kind.label()
        );
        log_text_lines.push((kind, extract_log_line(&stderr, "text parity", kind)));
        log_json_lines.push((
            kind,
            extract_log_line(&stderr, "\"message\":\"json parity\"", kind),
        ));
    }
    assert_all_equal("log text line", &log_text_lines);
    assert_all_equal("log json line", &log_json_lines);

    let mut error_classes = Vec::new();
    for kind in runtimes {
        let output = run_mode(&dir, kind, "error", None);
        let class = assert_runtime_fatal("error", kind, &output, "parity-boom");
        error_classes.push((kind, class));
    }
    assert_all_equal("error class", &error_classes);

    let mut tx_status_outputs = Vec::new();
    let mut tx_rollback_classes = Vec::new();
    for kind in runtimes {
        let db_path = dir.join(format!("tx_{}.sqlite", kind.label()));
        let db_url = format!("sqlite://{}", db_path.display());

        let prime = run_mode(&dir, kind, "tx-prime", Some(&db_url));
        let (prime_stdout, _prime_stderr) = assert_success("tx-prime", kind, &prime);
        assert_eq!(
            prime_stdout.trim(),
            "primed",
            "backend={} stdout={prime_stdout}",
            kind.label()
        );

        let rollback = run_mode(&dir, kind, "tx-rollback", Some(&db_url));
        let rollback_class = assert_runtime_fatal("tx-rollback", kind, &rollback, "rollback-boom");
        tx_rollback_classes.push((kind, rollback_class));

        let status = run_mode(&dir, kind, "tx-status", Some(&db_url));
        let (status_stdout, _status_stderr) = assert_success("tx-status", kind, &status);
        tx_status_outputs.push((kind, status_stdout));
    }
    assert_all_equal("transaction rollback class", &tx_rollback_classes);
    assert_all_equal("transaction status output", &tx_status_outputs);

    let _ = fs::remove_dir_all(&dir);
}

/// RFC 0015: the tooling builtins and the acceptance example behave the same under AOT.
#[test]
fn aot_parity_lock_tooling_surface() {
    let dir = temp_project_dir();
    fs::create_dir_all(dir.join("examples")).expect("create temp dir");
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    fs::write(
        dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"lexer_sketch\"\n",
    )
    .expect("write fuse.toml");
    fs::copy(
        examples.join("lexer_sketch.txt"),
        dir.join("examples/lexer_sketch.txt"),
    )
    .expect("copy lexer input");
    let lexer = fs::read_to_string(examples.join("lexer_sketch.fuse")).expect("read lexer");
    // Extra checks run after the lexer, then the program picks its exit code.
    let program = lexer.replace(
        "app \"lexer_sketch\":\n  main()\n",
        r#"fn extras():
  let s = "aé€😀"
  print("${text.len(s)} ${text.byte_len(s)} ${text.slice(s, 1, 2)}")
  let xs = text.chars(s)
  print("${list.len(xs)} ${xs?[9] ?? "none"}")
  print("${text.to_int("-42") ?? 0} ${text.to_int("9223372036854775808") ?? 0} ${json.encode(text.to_float("2.5e1"))} ${json.encode(text.to_float("inf"))}")
  match fs.write("out.txt", s):
    Ok(_):
      print("wrote")
    Err(e):
      print(e.code)
  match fs.read("out.txt"):
    Ok(contents):
      print(contents)
    Err(e):
      print(e.code)
  match fs.read("missing"):
    Ok(contents):
      print(contents)
    Err(e):
      print("${e.code} ${e.path}")
  process.exit(3)

app "lexer_sketch":
  main()
  extras()
"#,
    );
    fs::write(dir.join("main.fuse"), program).expect("write main.fuse");
    build_release_aot(&dir);

    let outputs: Vec<(RuntimeKind, String)> = [RuntimeKind::Ast, RuntimeKind::Native]
        .into_iter()
        .map(|kind| {
            let output = Command::new(env!("CARGO_BIN_EXE_fuse"))
                .args(["run", "--backend", kind.label(), "--manifest-path"])
                .arg(&dir)
                .current_dir(&dir)
                .output()
                .expect("run fuse backend");
            (kind, output)
        })
        .chain(std::iter::once((
            RuntimeKind::Aot,
            run_mode(&dir, RuntimeKind::Aot, "tooling", None),
        )))
        .map(|(kind, output)| {
            let stdout = normalize_text(&output.stdout);
            assert_eq!(
                output.status.code(),
                Some(3),
                "{}: {stdout} {}",
                kind.label(),
                normalize_text(&output.stderr)
            );
            (kind, stdout)
        })
        .collect();
    assert_all_equal("tooling", &outputs);
    let stdout = &outputs[0].1;
    assert!(
        stdout.ends_with("4 10 é€\n4 none\n-42 0 25 null\nwrote\naé€😀\nnot_found missing\n"),
        "{stdout}"
    );
    let _ = fs::remove_dir_all(dir);
}

/// `std:i18n` (RFC 0020): the `[i18n]` configuration is compiled in, so the AOT binary agrees with
/// both backends and needs neither `fuse.toml` nor any file at run time.
#[test]
fn aot_parity_lock_i18n_is_embedded() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/i18n_demo");
    fs::copy(examples.join("cli.fuse"), dir.join("main.fuse")).expect("copy program");
    fs::write(
        dir.join("fuse.toml"),
        r#"
[package]
entry = "main.fuse"
app = "i18n_demo"

[i18n]
default = "en"
locales = ["en", "de-AT", "de", "es"]
"#,
    )
    .expect("write fuse.toml");
    build_release_aot(&dir);

    let mut outputs: Vec<(RuntimeKind, String)> = Vec::new();
    for kind in [RuntimeKind::Ast, RuntimeKind::Native] {
        let output = run_mode(&dir, kind, "i18n", None);
        outputs.push((kind, assert_success("i18n", kind, &output).0));
    }
    // An empty working directory: the binary cannot read fuse.toml or the program.
    let empty = temp_project_dir();
    fs::create_dir_all(&empty).expect("create empty dir");
    let output = Command::new(default_aot_binary_path(&dir))
        .current_dir(&empty)
        .env("FUSE_COLOR", "never")
        .env("NO_COLOR", "1")
        .output()
        .expect("run aot binary");
    outputs.push((
        RuntimeKind::Aot,
        assert_success("i18n", RuntimeKind::Aot, &output).0,
    ));

    assert_all_equal("i18n", &outputs);
    assert!(
        outputs[0]
            .1
            .starts_with("default en\nnegotiate de\nnegotiate es\n"),
        "{}",
        outputs[0].1
    );
    let _ = fs::remove_dir_all(dir);
    let _ = fs::remove_dir_all(empty);
}

/// `Locale` is a scalar (RFC 0022): records that hold one encode it as a plain string on every
/// runtime, and the AOT binary carries the configured set with no file at run time.
#[test]
fn aot_parity_lock_locale_scalar_is_embedded() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::write(
        dir.join("main.fuse"),
        r#"import I18n from "std:i18n"
import { Locale } from "std:i18n"

type Prefs:
  lang: Locale
  alt: Locale?
  all: List<Locale>

fn pick(tag: String) -> Locale:
  return I18n.parse(tag) ?? I18n.default()

app "locale_scalar":
  let p = Prefs(lang = pick("DE-at"), alt = null, all = I18n.locales())
  print(json.encode(p))
  print(p.lang == I18n.parse("de-AT"))
  print(I18n.tag(pick("fr")))
"#,
    )
    .expect("write program");
    fs::write(
        dir.join("fuse.toml"),
        r#"
[package]
entry = "main.fuse"
app = "locale_scalar"

[i18n]
default = "en"
locales = ["en", "de-AT", "de"]
"#,
    )
    .expect("write fuse.toml");
    build_release_aot(&dir);

    let mut outputs: Vec<(RuntimeKind, String)> = Vec::new();
    for kind in [RuntimeKind::Ast, RuntimeKind::Native] {
        let output = run_mode(&dir, kind, "locale", None);
        outputs.push((kind, assert_success("locale", kind, &output).0));
    }
    let empty = temp_project_dir();
    fs::create_dir_all(&empty).expect("create empty dir");
    let output = Command::new(default_aot_binary_path(&dir))
        .current_dir(&empty)
        .env("FUSE_COLOR", "never")
        .env("NO_COLOR", "1")
        .output()
        .expect("run aot binary");
    outputs.push((
        RuntimeKind::Aot,
        assert_success("locale", RuntimeKind::Aot, &output).0,
    ));

    assert_all_equal("locale", &outputs);
    assert_eq!(
        outputs[0].1,
        "{\"all\":[\"en\",\"de-AT\",\"de\"],\"alt\":null,\"lang\":\"de-AT\"}\ntrue\nen\n"
    );
    let _ = fs::remove_dir_all(dir);
    let _ = fs::remove_dir_all(empty);
}

/// `i18n:` catalogs (RFC 0020, stage 2) are compiled into the program: the AOT binary agrees with
/// both backends and reads no catalog file at run time.
#[test]
fn aot_parity_lock_i18n_catalogs_are_embedded() {
    let dir = temp_project_dir();
    fs::create_dir_all(dir.join("i18n/app")).expect("create catalog dir");
    fs::write(
        dir.join("fuse.toml"),
        r#"
[package]
entry = "main.fuse"
app = "catalogs"

[i18n]
default = "en"
locales = ["en", "de", "ja"]

[i18n.catalogs]
app = "i18n/app"
"#,
    )
    .expect("write fuse.toml");
    let catalogs = [
        (
            "en",
            r#"{"hi": "Hi ${name}! $$5", "n": {"one": "${count} item", "other": "${count} items"}}"#,
        ),
        (
            "de",
            r#"{"hi": "Grüße ${name}! $$5", "n": {"one": "${count} Ding", "other": "${count} Dinge"}}"#,
        ),
        (
            "ja",
            r#"{"hi": "${name}さん $$5", "n": {"other": "${count}個"}}"#,
        ),
    ];
    for (locale, text) in catalogs {
        fs::write(dir.join(format!("i18n/app/{locale}.json")), text).expect("write catalog");
    }
    fs::write(
        dir.join("main.fuse"),
        r#"
import I18n from "std:i18n"
import App from "i18n:app"

app "catalogs":
  for l in I18n.locales():
    print("${I18n.tag(l)} ${App.hi(l, "Ann")} ${App.n(l, 1)} ${App.n(l, 7)}")
"#,
    )
    .expect("write main.fuse");
    build_release_aot(&dir);

    let mut outputs: Vec<(RuntimeKind, String)> = Vec::new();
    for kind in [RuntimeKind::Ast, RuntimeKind::Native] {
        let output = run_mode(&dir, kind, "catalogs", None);
        outputs.push((kind, assert_success("catalogs", kind, &output).0));
    }
    let aot = default_aot_binary_path(&dir);
    // Move the project away and run from an empty directory: nothing may be read from disk.
    let empty = temp_project_dir();
    fs::create_dir_all(&empty).expect("create empty dir");
    let moved = empty.join("program.aot");
    fs::copy(&aot, &moved).expect("copy binary");
    fs::remove_dir_all(dir.join("i18n")).expect("remove catalogs");
    let output = Command::new(&moved)
        .current_dir(&empty)
        .env("FUSE_COLOR", "never")
        .env("NO_COLOR", "1")
        .output()
        .expect("run aot binary");
    outputs.push((
        RuntimeKind::Aot,
        assert_success("catalogs", RuntimeKind::Aot, &output).0,
    ));

    assert_all_equal("catalogs", &outputs);
    assert_eq!(
        outputs[0].1,
        "en Hi Ann! $5 1 item 7 items\nde Grüße Ann! $5 1 Ding 7 Dinge\nja Annさん $5 1個 7個\n"
    );
    let _ = fs::remove_dir_all(dir);
    let _ = fs::remove_dir_all(empty);
}

/// Web asset imports (RFC 0024) are compiled into the program: the AOT binary serves them from
/// an empty directory, at the same URL the AST backend prints.
#[test]
fn aot_parity_lock_web_assets_are_embedded() {
    use std::io::{Read, Write};

    fn fetch(port: u16, path: &str) -> String {
        for _ in 0..100 {
            if let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) {
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                    .expect("timeout");
                let request =
                    format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
                stream.write_all(request.as_bytes()).expect("write");
                let mut out = String::new();
                let _ = stream.read_to_string(&mut out);
                return out;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("server did not start on port {port}");
    }

    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::write(dir.join("style.css"), "body { color: red; }\n").expect("write css");
    fs::write(
        dir.join("main.fuse"),
        format!(
            r#"requires network

import Style from "./style.css"

service Site at "/":
  get "/" -> Html:
    return html():
      head():
        link(rel="stylesheet" href=Style.url integrity=Style.integrity)

app "web_assets":
  print(Style.url)
  serve({port})
"#
        ),
    )
    .expect("write program");
    fs::write(
        dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"web_assets\"\n",
    )
    .expect("write fuse.toml");
    build_release_aot(&dir);
    let aot = default_aot_binary_path(&dir);
    let empty = temp_project_dir();
    fs::create_dir_all(&empty).expect("create empty dir");
    let child = Command::new(&aot)
        .current_dir(&empty)
        .env("FUSE_MAX_REQUESTS", "2")
        .env("FUSE_COLOR", "never")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn aot binary");
    let page = fetch(port, "/");
    let url = page
        .split("href=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("stylesheet url")
        .to_string();
    let css = fetch(port, &url);
    let output = child.wait_with_output().expect("wait");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(css.starts_with("HTTP/1.1 200"), "css: {css}");
    assert!(css.contains("Cache-Control: public, max-age=31536000, immutable"));
    assert!(css.ends_with("body { color: red; }\n"));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        url,
        "AOT printed URL differs from the served one"
    );
    let _ = fs::remove_dir_all(dir);
    let _ = fs::remove_dir_all(empty);
}

/// Named arguments to builtins (RFC 0023) are bound at compile time, so the AOT binary agrees with
/// both backends. `text.slice(count = 2, start = 1)` is `el`; binding by position would give `l`.
#[test]
fn aot_parity_lock_builtin_named_arguments() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::write(
        dir.join("main.fuse"),
        r#"requires time

fn tick(n: Int) -> Int:
  print("tick ${n}")
  return n

app "builtin_names":
  print(text.slice("hello", count = 2, start = 1))
  print(text.slice(count = tick(1), s = "hello", start = tick(2)))
  print(time.format(fmt = "%Y", epoch = 0))
  print(text.len(s = "abc"))
"#,
    )
    .expect("write program");
    fs::write(
        dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"builtin_names\"\n",
    )
    .expect("write fuse.toml");
    build_release_aot(&dir);
    let mut outputs: Vec<(RuntimeKind, String)> = Vec::new();
    for kind in [RuntimeKind::Ast, RuntimeKind::Native, RuntimeKind::Aot] {
        let output = run_mode(&dir, kind, "unused", None);
        outputs.push((kind, assert_success("builtin_names", kind, &output).0));
    }
    assert_all_equal("builtin_names", &outputs);
    assert_eq!(outputs[0].1, "el\ntick 1\ntick 2\nl\n1970\n3\n");
    let _ = fs::remove_dir_all(dir);
}
