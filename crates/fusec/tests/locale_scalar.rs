//! `Locale` as a boundary scalar (RFC 0022): type rules, boundary validation on both backends,
//! JSON shape, and OpenAPI.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

mod support;
use support::http::send_http_request_with_retry;
use support::net::{find_free_port, skip_if_loopback_unavailable};

use fusec::{loader, sema};

const CONFIG: &str = r#"
[package]
entry = "main.fuse"

[i18n]
default = "en"
locales = ["en", "de-AT", "de"]
"#;

fn project(name: &str, source: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("locale_scalar_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create project dir");
    std::fs::write(dir.join("fuse.toml"), CONFIG).expect("write fuse.toml");
    std::fs::write(dir.join("main.fuse"), source).expect("write main.fuse");
    dir
}

/// Messages of every diagnostic the program produces.
fn messages(name: &str, source: &str) -> Vec<String> {
    let dir = project(name, source);
    let (registry, mut diags) = loader::load_program_with_modules(&dir.join("main.fuse"), source);
    if diags.is_empty() {
        let (_analysis, sema_diags) = sema::analyze_registry(&registry);
        diags = sema_diags;
    }
    diags.into_iter().map(|d| d.message).collect()
}

fn assert_error(name: &str, source: &str, needle: &str) {
    let found = messages(name, source);
    assert!(
        found.iter().any(|m| m.contains(needle)),
        "expected `{needle}` in {found:?}"
    );
}

// ── type rules ────────────────────────────────────────────────────────────────

const HEADER: &str = "import I18n from \"std:i18n\"\nimport { Locale } from \"std:i18n\"\n\n";

#[test]
fn string_and_locale_do_not_unify() {
    let to_locale = format!("{HEADER}fn f(s: String) -> Locale:\n  return s\n");
    assert_error("to_locale", &to_locale, "expected Locale, found String");
    let to_string = format!("{HEADER}fn f(l: Locale) -> String:\n  return l\n");
    assert_error("to_string", &to_string, "expected String, found Locale");
    let literal = format!("{HEADER}fn f() -> Locale:\n  return \"en\"\n");
    assert_error("literal", &literal, "expected Locale, found String");
}

#[test]
fn locale_has_no_fields_literal_or_interpolation() {
    let field = format!("{HEADER}fn f(l: Locale) -> String:\n  return l.tag\n");
    assert_error("field", &field, "has no field tag");
    let built = format!("{HEADER}fn f(s: String) -> Locale:\n  return Locale(tag = s)\n");
    assert_error("built", &built, "built-in scalar");
    let qualified =
        format!("{HEADER}fn f(s: String) -> I18n.Locale:\n  return I18n.Locale(tag = s)\n");
    assert_error("qualified", &qualified, "built-in scalar");
    let interp = format!("{HEADER}fn f(l: Locale) -> String:\n  return \"lang ${{l}}\"\n");
    assert_error("interp", &interp, "cannot be interpolated");
}

#[test]
fn equality_optionals_and_lists_work() {
    let src = format!(
        "{HEADER}type Prefs:\n  lang: Locale\n  alt: Locale?\n  all: List<Locale>\n  by_name: Map<String, Locale>\n\n\
         fn same(a: Locale, b: Locale) -> Bool:\n  return a == b\n\n\
         fn differs(a: Locale?, b: Locale) -> Bool:\n  return a != b\n\n\
         fn known() -> List<Locale>:\n  return I18n.locales()\n\n\
         app \"t\":\n  print(same(I18n.default(), I18n.default()))\n"
    );
    assert_eq!(messages("ok", &src), Vec::<String>::new());
}

// ── runtime parity ────────────────────────────────────────────────────────────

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
        "{backend}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn values_encode_as_plain_strings_on_both_backends() {
    let src = format!(
        "{HEADER}type Prefs:\n  lang: Locale\n  alt: Locale?\n  all: List<Locale>\n\n\
         fn pick(tag: String) -> Locale:\n  return I18n.parse(tag) ?? I18n.default()\n\n\
         app \"t\":\n  \
         let p = Prefs(lang = pick(\"DE-at\"), alt = null, all = I18n.locales())\n  \
         print(json.encode(p))\n  \
         print(p.lang == I18n.parse(\"de-AT\"))\n  \
         print(I18n.tag(p.lang))\n"
    );
    let dir = project("encode", &src);
    let expected =
        "{\"all\":[\"en\",\"de-AT\",\"de\"],\"alt\":null,\"lang\":\"de-AT\"}\ntrue\nde-AT\n";
    for backend in ["ast", "native"] {
        assert_eq!(run(backend, &dir.join("main.fuse")), expected, "{backend}");
    }
}

#[test]
fn route_param_types_accept_only_locale_when_qualified() {
    let qualified = format!(
        "{HEADER}service S at \"/\":\n  get \"/{{l: I18n.Locale}}\" -> String:\n    return I18n.tag(l)\n"
    );
    let found = messages("qualified_ok", &qualified);
    assert!(found.is_empty(), "{found:?}");
    let other = format!(
        "{HEADER}type T:\n  a: Int\n\nservice S at \"/\":\n  get \"/{{l: I18n.T}}\" -> String:\n    return \"x\"\n"
    );
    let found = messages("qualified_other", &other);
    assert!(found.iter().any(|m| m.contains("I18n.T")), "{found:?}");
}

// ── boundaries ────────────────────────────────────────────────────────────────

const SERVICE: &str = r#"requires network

import I18n from "std:i18n"
import { Locale } from "std:i18n"

type Prefs:
  lang: Locale
  alt: Locale?

type Reply:
  lang: Locale

config App:
  port: Int = 3000

service S at "/":
  post "/body" body Prefs -> Reply:
    return Reply(lang = body.lang)

  post "/form" form Prefs -> String:
    return I18n.tag(form.lang) + "|" + I18n.tag(form.alt ?? I18n.default())

  get "/r/{lang: Locale}/inbox" -> String:
    return "inbox " + I18n.tag(lang)

  get "/q/{lang: I18n.Locale}/inbox" -> String:
    return "qualified " + I18n.tag(lang)

app "s":
  serve(App.port)
"#;

struct Reply {
    status: u16,
    body: String,
}

fn request(port: u16, method: &str, path: &str, content_type: &str, body: &str) -> Reply {
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let resp = send_http_request_with_retry(port, &request);
    Reply {
        status: resp.status,
        body: resp.body,
    }
}

/// `(method, path, content type, body, expected status, expected body fragment)`
type Case = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    u16,
    &'static str,
);

const CASES: &[Case] = &[
    // JSON body: configured tags, strict casing, wrong JSON types
    (
        "POST",
        "/body",
        "application/json",
        r#"{"lang":"de"}"#,
        200,
        r#"{"lang":"de"}"#,
    ),
    (
        "POST",
        "/body",
        "application/json",
        r#"{"lang":"de-AT"}"#,
        200,
        r#"{"lang":"de-AT"}"#,
    ),
    (
        "POST",
        "/body",
        "application/json",
        r#"{"lang":"en","alt":"de"}"#,
        200,
        r#"{"lang":"en"}"#,
    ),
    (
        "POST",
        "/body",
        "application/json",
        r#"{"lang":"DE"}"#,
        400,
        "body.lang",
    ),
    (
        "POST",
        "/body",
        "application/json",
        r#"{"lang":"de-at"}"#,
        400,
        "body.lang",
    ),
    (
        "POST",
        "/body",
        "application/json",
        r#"{"lang":"xx"}"#,
        400,
        "body.lang",
    ),
    (
        "POST",
        "/body",
        "application/json",
        r#"{"lang":""}"#,
        400,
        "body.lang",
    ),
    (
        "POST",
        "/body",
        "application/json",
        r#"{"lang":3}"#,
        400,
        "body.lang",
    ),
    (
        "POST",
        "/body",
        "application/json",
        r#"{"lang":{"tag":"de"}}"#,
        400,
        "body.lang",
    ),
    (
        "POST",
        "/body",
        "application/json",
        r#"{}"#,
        400,
        "body.lang",
    ),
    (
        "POST",
        "/body",
        "application/json",
        r#"{"lang":"en","alt":"xx"}"#,
        400,
        "body.alt",
    ),
    // form
    (
        "POST",
        "/form",
        "application/x-www-form-urlencoded",
        "lang=de-AT",
        200,
        "de-AT|en",
    ),
    (
        "POST",
        "/form",
        "application/x-www-form-urlencoded",
        "lang=de&alt=de-AT",
        200,
        "de|de-AT",
    ),
    (
        "POST",
        "/form",
        "application/x-www-form-urlencoded",
        "lang=fr",
        400,
        "form.lang",
    ),
    (
        "POST",
        "/form",
        "application/x-www-form-urlencoded",
        "lang=DE",
        400,
        "form.lang",
    ),
    (
        "POST",
        "/form",
        "application/x-www-form-urlencoded",
        "lang=de&alt=fr",
        400,
        "form.alt",
    ),
    // route parameter
    ("GET", "/r/de/inbox", "text/plain", "", 200, "inbox de"),
    (
        "GET",
        "/r/de-AT/inbox",
        "text/plain",
        "",
        200,
        "inbox de-AT",
    ),
    ("GET", "/r/fr/inbox", "text/plain", "", 400, "lang"),
    ("GET", "/r/DE/inbox", "text/plain", "", 400, "lang"),
    // qualified route parameter type; the message names the configured tags
    (
        "GET",
        "/q/de-AT/inbox",
        "text/plain",
        "",
        200,
        "qualified de-AT",
    ),
    (
        "GET",
        "/q/fr/inbox",
        "text/plain",
        "",
        400,
        "value must be one of: en, de-AT, de",
    ),
    (
        "POST",
        "/body",
        "application/json",
        "{\"lang\":\"fr\"}",
        400,
        "value must be one of: en, de-AT, de",
    ),
];

#[test]
fn boundaries_accept_configured_tags_and_reject_the_rest() {
    if skip_if_loopback_unavailable("boundaries_accept_configured_tags_and_reject_the_rest") {
        return;
    }
    let dir = project("boundaries", SERVICE);
    for backend in ["ast", "native"] {
        let cases: Vec<&Case> = CASES.iter().collect();
        let port = find_free_port();
        let mut child = Command::new(env!("CARGO_BIN_EXE_fusec"))
            .arg("--run")
            .arg("--backend")
            .arg(backend)
            .arg(dir.join("main.fuse"))
            .env("APP_PORT", port.to_string())
            .env("FUSE_MAX_REQUESTS", cases.len().to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start server");
        let mut failures = Vec::new();
        for (method, path, content_type, body, status, fragment) in &cases {
            let reply = request(port, method, path, content_type, body);
            if reply.status != *status || !reply.body.contains(fragment) {
                failures.push(format!(
                    "{backend}: {method} {path} {body:?} -> {} {} (wanted {status} containing {fragment:?})",
                    reply.status, reply.body
                ));
            }
        }
        let _ = child.wait();
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}

// ── OpenAPI ───────────────────────────────────────────────────────────────────

#[test]
fn openapi_documents_the_configured_tags_as_an_enum() {
    let dir = project("openapi", SERVICE);
    let source = std::fs::read_to_string(dir.join("main.fuse")).expect("read program");
    let (registry, diags) = loader::load_program_with_modules(&dir.join("main.fuse"), &source);
    assert!(diags.is_empty(), "{diags:?}");
    let json = fusec::openapi::generate_openapi(&registry).expect("openapi");
    let enum_schema = r#""enum":["en","de-AT","de"]"#;
    // the route parameter and the `lang` fields each carry the enum; `Locale` is no component
    assert!(
        json.matches(enum_schema).count() >= 3,
        "expected the enum on the parameter and both fields: {json}"
    );
    assert!(!json.contains("Locale"), "no Locale component: {json}");
}
