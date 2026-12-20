//! `std:i18n` (RFC 0020): configuration, diagnostics, and AST/native parity.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

mod support;
use support::http::send_http_request_with_retry;
use support::net::{find_free_port, skip_if_loopback_unavailable};

use fusec::{diag::Diag, loader, sema};

// ── helpers ───────────────────────────────────────────────────────────────────

const GOOD_CONFIG: &str = r#"
[package]
entry = "main.fuse"

[i18n]
default = "en"
locales = ["en", "de-AT", "de"]
"#;

/// A throwaway project directory holding `fuse.toml`.
fn project(name: &str, manifest: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("i18n_module_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create project dir");
    std::fs::write(dir.join("fuse.toml"), manifest).expect("write fuse.toml");
    dir
}

fn load_diags(dir: &Path, src: &str) -> (loader::ModuleRegistry, Vec<Diag>) {
    loader::load_program_with_modules(&dir.join("main.fuse"), src)
}

fn codes(diags: &[Diag]) -> Vec<String> {
    let mut out: Vec<String> = diags.iter().filter_map(|d| d.code.clone()).collect();
    out.sort();
    out
}

/// Load and analyze; returns the codes of all diagnostics.
fn analyze_codes(dir: &Path, src: &str) -> Vec<String> {
    let (registry, mut diags) = load_diags(dir, src);
    if diags.is_empty() {
        let (_analysis, sema_diags) = sema::analyze_registry(&registry);
        diags = sema_diags;
    }
    codes(&diags)
}

fn run(backend: &str, path: &Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_fusec"))
        .arg("--run")
        .arg("--backend")
        .arg(backend)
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

fn example(rel: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.push("examples");
    path.push(rel);
    path
}

// ── configuration diagnostics ─────────────────────────────────────────────────

#[test]
fn clean_program_has_no_diagnostics() {
    let dir = project("clean", GOOD_CONFIG);
    let src = r#"
import I18n from "std:i18n"

fn label(l: I18n.Locale) -> String:
  return I18n.tag(l)

app "t":
  print(label(I18n.negotiate("de")))
"#;
    assert_eq!(analyze_codes(&dir, src), Vec::<String>::new());
}

#[test]
fn named_import_of_locale_type_is_clean() {
    let dir = project("named", GOOD_CONFIG);
    let src = r#"
import I18n from "std:i18n"
import { Locale } from "std:i18n"

fn label(l: Locale) -> String:
  return I18n.tag(l)

app "t":
  print(label(I18n.default()))
"#;
    assert_eq!(analyze_codes(&dir, src), Vec::<String>::new());
}

#[test]
fn missing_i18n_section_is_a_config_error() {
    let dir = project("missing", "[package]\nentry = \"main.fuse\"\n");
    let src = "import I18n from \"std:i18n\"\napp \"t\":\n  print(I18n.tag(I18n.default()))\n";
    assert_eq!(analyze_codes(&dir, src), ["FUSE_I18N_CONFIG"]);
}

#[test]
fn config_without_the_import_is_not_validated() {
    let dir = project("unused", "[i18n]\ndefault = \"zz\"\nlocales = [\"zz\"]\n");
    assert_eq!(
        analyze_codes(&dir, "app \"t\":\n  print(\"hi\")\n"),
        Vec::<String>::new()
    );
}

#[test]
fn invalid_config_reports_codes_at_the_import() {
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "unsupported",
            "[i18n]\ndefault = \"en\"\nlocales = [\"en\", \"fr\"]\n",
            &["FUSE_I18N_LOCALE_UNSUPPORTED"],
        ),
        (
            "default_not_member",
            "[i18n]\ndefault = \"de\"\nlocales = [\"en\"]\n",
            &["FUSE_I18N_CONFIG"],
        ),
        (
            "bad_tag",
            "[i18n]\ndefault = \"en\"\nlocales = [\"en\", \"de_AT\"]\n",
            &["FUSE_I18N_CONFIG"],
        ),
        (
            "script_subtag",
            "[i18n]\ndefault = \"en\"\nlocales = [\"en\", \"zh-Hans\"]\n",
            &["FUSE_I18N_CONFIG"],
        ),
        (
            "duplicate",
            "[i18n]\ndefault = \"en\"\nlocales = [\"en\", \"EN\"]\n",
            &["FUSE_I18N_CONFIG"],
        ),
        (
            "empty",
            "[i18n]\ndefault = \"en\"\nlocales = []\n",
            &["FUSE_I18N_CONFIG", "FUSE_I18N_CONFIG"],
        ),
        (
            "bad_cookie",
            "[i18n]\ndefault = \"en\"\nlocales = [\"en\"]\ncookie = \"a b\"\n",
            &["FUSE_I18N_CONFIG"],
        ),
    ];
    let src = "import I18n from \"std:i18n\"\napp \"t\":\n  print(I18n.tag(I18n.default()))\n";
    for (name, manifest, expected) in cases {
        let dir = project(name, manifest);
        assert_eq!(analyze_codes(&dir, src), *expected, "{name}");
    }
}

#[test]
fn multi_line_locales_array_is_read() {
    let dir = project(
        "multiline",
        "[i18n]\ndefault = \"de\"\nlocales = [\n  \"en\", # first\n  \"de\",\n]\n",
    );
    let src = r#"
import I18n from "std:i18n"
app "t":
  print(I18n.tag(I18n.default()))
"#;
    assert_eq!(analyze_codes(&dir, src), Vec::<String>::new());
}

// ── sema rules ────────────────────────────────────────────────────────────────

#[test]
fn locale_cannot_be_built_by_hand() {
    let dir = project("literal", GOOD_CONFIG);
    let src = r#"
import I18n from "std:i18n"

app "t":
  let l = I18n.Locale(tag="xx")
  print(I18n.tag(l))
"#;
    let (registry, diags) = load_diags(&dir, src);
    assert!(diags.is_empty(), "{diags:?}");
    let (_analysis, sema_diags) = sema::analyze_registry(&registry);
    assert!(
        sema_diags
            .iter()
            .any(|d| d.message.contains("built-in scalar")),
        "{sema_diags:?}"
    );
}

#[test]
fn internal_builtins_are_not_public() {
    let dir = project("internal", GOOD_CONFIG);
    let src = r#"
app "t":
  print(i18n.negotiate("de", "en,de", "en"))
"#;
    assert_eq!(analyze_codes(&dir, src), ["FUSE_I18N_INTERNAL"]);
}

#[test]
fn from_request_needs_network() {
    let dir = project("wrong_context", GOOD_CONFIG);
    let src = r#"
import I18n from "std:i18n"

app "t":
  print(I18n.tag(I18n.from_request()))
"#;
    assert_eq!(analyze_codes(&dir, src), ["FUSE_I18N_WRONG_CONTEXT"]);
}

#[test]
fn from_request_with_network_is_clean() {
    let dir = project("network", GOOD_CONFIG);
    let src = r#"
requires network

import I18n from "std:i18n"

config App:
  port: Int = 3000

service S at "/":
  get "/l" -> String:
    return I18n.tag(I18n.from_request())
"#;
    assert_eq!(analyze_codes(&dir, src), Vec::<String>::new());
}

#[test]
fn pure_functions_need_no_capability() {
    let dir = project("pure", GOOD_CONFIG);
    let src = r#"
import I18n from "std:i18n"

app "t":
  print(I18n.tag(I18n.negotiate(null)))
  print(I18n.tag(I18n.parse("de") ?? I18n.default()))
  print(list.len(I18n.locales()))
"#;
    assert_eq!(analyze_codes(&dir, src), Vec::<String>::new());
}

#[test]
fn a_user_locale_type_does_not_collide() {
    let dir = project("collide", GOOD_CONFIG);
    let src = r#"
import I18n from "std:i18n"

type Locale:
  name: String

app "t":
  let l = Locale(name="mine")
  print(l.name + I18n.tag(I18n.default()))
"#;
    assert_eq!(analyze_codes(&dir, src), Vec::<String>::new());
}

// ── runtime parity ────────────────────────────────────────────────────────────

const EXPECTED_CLI: &str = "default en\n\
negotiate de\n\
negotiate es\n\
negotiate en\n\
negotiate en\n\
negotiate en\n\
parse de-AT\n\
parse en\n\
locales 4\n";

#[test]
fn cli_example_matches_on_both_backends() {
    let path = example("i18n_demo/cli.fuse");
    let ast = run("ast", &path);
    let native = run("native", &path);
    assert_eq!(ast, EXPECTED_CLI);
    assert_eq!(native, ast);
}

fn serve_locale(backend: &str, headers: &str) -> String {
    let port = find_free_port();
    let mut child = Command::new(env!("CARGO_BIN_EXE_fusec"))
        .arg("--run")
        .arg("--backend")
        .arg(backend)
        .arg(example("i18n_demo/service.fuse"))
        .env("APP_PORT", port.to_string())
        .env("FUSE_MAX_REQUESTS", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start server");
    let request = format!(
        "GET /locale HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{headers}Connection: close\r\n\r\n"
    );
    let resp = send_http_request_with_retry(port, &request);
    let _ = child.wait();
    assert_eq!(resp.status, 200);
    resp.body
}

#[test]
fn from_request_prefers_cookie_then_header_then_default() {
    if skip_if_loopback_unavailable("from_request_prefers_cookie_then_header_then_default") {
        return;
    }
    let cases: &[(&str, &str)] = &[
        // cookie wins over the header
        ("Cookie: lang=de\r\nAccept-Language: es\r\n", r#""de""#),
        // an unknown cookie value is ignored, then the header decides
        ("Cookie: lang=xx\r\nAccept-Language: es\r\n", r#""es""#),
        // an unrelated cookie is ignored
        (
            "Cookie: theme=dark\r\nAccept-Language: de-CH\r\n",
            r#""de""#,
        ),
        // header only, with q-values
        ("Accept-Language: en;q=0.3, de-AT;q=0.9\r\n", r#""de-AT""#),
        // neither: the default
        ("", r#""en""#),
    ];
    for backend in ["ast", "native"] {
        for (headers, expected) in cases {
            assert_eq!(
                &serve_locale(backend, headers),
                expected,
                "{backend}: {headers:?}"
            );
        }
    }
}

#[test]
fn locale_in_a_body_type_is_validated_against_configured_tags() {
    if skip_if_loopback_unavailable("locale_in_a_body_type_is_validated_against_configured_tags") {
        return;
    }
    let dir = project("body", GOOD_CONFIG);
    let program = dir.join("main.fuse");
    std::fs::write(
        &program,
        r#"requires network

import I18n from "std:i18n"

type Prefs:
  lang: I18n.Locale

config App:
  port: Int = 3000

service S at "/":
  post "/p" body Prefs -> String:
    return I18n.tag(body.lang)

app "s":
  serve(App.port)
"#,
    )
    .expect("write program");
    for backend in ["ast", "native"] {
        let port = find_free_port();
        let mut child = Command::new(env!("CARGO_BIN_EXE_fusec"))
            .arg("--run")
            .arg("--backend")
            .arg(backend)
            .arg(&program)
            .env("APP_PORT", port.to_string())
            .env("FUSE_MAX_REQUESTS", "2")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start server");
        let post = |tag: &str| {
            let body = format!(r#"{{"lang":"{tag}"}}"#);
            format!(
                "POST /p HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        };
        let bad = send_http_request_with_retry(port, &post("zz"));
        let good = send_http_request_with_retry(port, &post("de-AT"));
        let _ = child.wait();
        assert_eq!(bad.status, 400, "{backend}: {}", bad.body);
        assert!(bad.body.contains("body.lang"), "{backend}: {}", bad.body);
        assert_eq!(good.status, 200, "{backend}: {}", good.body);
        assert_eq!(good.body, r#""de-AT""#, "{backend}");
    }
}

#[test]
fn locale_is_a_route_parameter_type_by_its_imported_name() {
    let dir = project("route_param", GOOD_CONFIG);
    let src = r#"
requires network

import I18n from "std:i18n"
import { Locale } from "std:i18n"

service Demo at "/":
  get "/l/{loc: Locale}" -> String:
    return I18n.tag(loc)

app "t":
  serve(3000)
"#;
    assert_eq!(analyze_codes(&dir, src), Vec::<String>::new());
    let (registry, _) = load_diags(&dir, src);
    let (_analysis, sema_diags) = sema::analyze_registry(&registry);
    assert!(sema_diags.is_empty(), "{sema_diags:?}");
}

#[test]
fn qualified_route_parameter_types_stay_unsupported() {
    let dir = project("route_param_qualified", GOOD_CONFIG);
    let src = r#"
requires network

import I18n from "std:i18n"

service Demo at "/":
  get "/l/{loc: I18n.Locale}" -> String:
    return I18n.tag(loc)

app "t":
  serve(3000)
"#;
    let (registry, diags) = load_diags(&dir, src);
    assert!(diags.is_empty(), "{diags:?}");
    let (_analysis, sema_diags) = sema::analyze_registry(&registry);
    assert!(
        sema_diags.iter().any(|d| d
            .message
            .contains("unsupported route param type I18n.Locale")),
        "{sema_diags:?}"
    );
}
