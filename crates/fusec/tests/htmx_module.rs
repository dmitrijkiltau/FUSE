use std::process::{Command, Stdio};

mod support;
use support::http::send_http_request_with_retry;
use support::net::{find_free_port, skip_if_loopback_unavailable};

use fusec::{diag::Diag, loader, sema};

// ── semantic helpers ──────────────────────────────────────────────────────────

fn analyze_with_htmx(src: &str) -> Vec<Diag> {
    let path = std::path::Path::new("test.fuse");
    let (registry, load_diags) = loader::load_program_with_modules(path, src);
    if !load_diags.is_empty() {
        let msgs: Vec<_> = load_diags.iter().map(|d| d.message.as_str()).collect();
        panic!("expected clean load, got:\n{}", msgs.join("\n"));
    }
    let (_analysis, diags) = sema::analyze_registry(&registry);
    diags
}

fn analyze_codes(src: &str) -> Vec<String> {
    let mut out: Vec<String> = analyze_with_htmx(src)
        .into_iter()
        .filter_map(|d| d.code)
        .collect();
    out.sort();
    out
}

fn assert_clean(src: &str) {
    let diags = analyze_with_htmx(src);
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| matches!(d.level, fusec::diag::Level::Error))
        .collect();
    if !errors.is_empty() {
        let msgs: Vec<_> = errors.iter().map(|d| d.message.as_str()).collect();
        panic!("expected no errors, got:\n{}", msgs.join("\n"));
    }
}

fn assert_diag_codes(src: &str, expected: &[&str]) {
    let actual = analyze_codes(src);
    let mut expected_sorted: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    expected_sorted.sort();
    assert_eq!(actual, expected_sorted);
}

// ── runtime helpers ───────────────────────────────────────────────────────────

fn example_path(name: &str) -> String {
    let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.push("examples");
    path.push(name);
    path.to_string_lossy().to_string()
}

fn run_inspect_example<F>(make_request: F) -> (u16, Vec<(String, String)>, String)
where
    F: FnOnce(u16) -> String,
{
    let port = find_free_port();
    let exe = env!("CARGO_BIN_EXE_fusec");
    let mut child = Command::new(exe)
        .arg("--run")
        .arg("--backend")
        .arg("native")
        .arg(example_path("htmx_inspect.fuse"))
        .env("APP_PORT", port.to_string())
        .env("FUSE_MAX_REQUESTS", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to start server");
    let request = make_request(port);
    let resp = send_http_request_with_retry(port, &request);
    let _ = child.wait();
    let headers: Vec<(String, String)> = resp
        .headers
        .into_iter()
        .map(|(k, v)| (k.to_lowercase(), v))
        .collect();
    (resp.status, headers, resp.body)
}

fn run_directives_example<F>(make_request: F) -> (u16, Vec<(String, String)>, String)
where
    F: FnOnce(u16) -> String,
{
    let port = find_free_port();
    let exe = env!("CARGO_BIN_EXE_fusec");
    let mut child = Command::new(exe)
        .arg("--run")
        .arg("--backend")
        .arg("native")
        .arg(example_path("htmx_directives.fuse"))
        .env("APP_PORT", port.to_string())
        .env("FUSE_MAX_REQUESTS", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to start server");
    let request = make_request(port);
    let resp = send_http_request_with_retry(port, &request);
    let _ = child.wait();
    let headers: Vec<(String, String)> = resp
        .headers
        .into_iter()
        .map(|(k, v)| (k.to_lowercase(), v))
        .collect();
    (resp.status, headers, resp.body)
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.as_str() == name)
        .map(|(_, v)| v.as_str())
}

fn get(port: u16, path: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )
}

fn get_with_header(port: u16, path: &str, header_name: &str, header_value: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{header_name}: {header_value}\r\nConnection: close\r\n\r\n"
    )
}

// ── semantic: happy paths ─────────────────────────────────────────────────────

#[test]
fn htmx_import_in_service_ok() {
    assert_clean(
        r#"
requires network

import Htmx from "std:htmx"

service Notes at "/notes":
  get "/" -> String:
    Htmx.trigger("note:listed")
    return "ok"
"#,
    );
}

#[test]
fn htmx_inspection_in_service_ok() {
    assert_clean(
        r#"
requires network

import Htmx from "std:htmx"

service Notes at "/notes":
  get "/" -> String:
    if Htmx.is_request():
      return "htmx"
    return "full"
"#,
    );
}

#[test]
fn htmx_all_directives_ok() {
    assert_clean(
        r##"
requires network

import Htmx from "std:htmx"

service Notes at "/notes":
  get "/" -> String:
    Htmx.trigger("ev")
    Htmx.trigger_with("ev", "{}")
    Htmx.redirect("/home")
    Htmx.push_url("/notes/1")
    Htmx.replace_url("/notes/1")
    Htmx.refresh()
    Htmx.retarget("#main")
    Htmx.reswap("outerHTML")
    return "ok"
"##,
    );
}

// ── semantic: FUSE_HTMX_WRONG_CONTEXT ─────────────────────────────────────────

#[test]
fn htmx_directive_without_requires_network_emits_wrong_context() {
    assert_diag_codes(
        r#"
import Htmx from "std:htmx"

service Notes at "/notes":
  get "/" -> String:
    Htmx.trigger("note:listed")
    return "ok"
"#,
        &["FUSE_HTMX_WRONG_CONTEXT"],
    );
}

#[test]
fn htmx_inspection_without_requires_network_emits_wrong_context() {
    assert_diag_codes(
        r#"
import Htmx from "std:htmx"

service Notes at "/notes":
  get "/" -> String:
    if Htmx.is_request():
      return "htmx"
    return "full"
"#,
        &["FUSE_HTMX_WRONG_CONTEXT"],
    );
}

// ── runtime: inspection functions ─────────────────────────────────────────────

#[test]
fn inspect_is_request_with_hx_header_returns_yes() {
    if skip_if_loopback_unavailable("inspect_is_request_with_hx_header_returns_yes") {
        return;
    }
    let (status, _, body) = run_inspect_example(|port| {
        get_with_header(port, "/inspect/is_request", "HX-Request", "true")
    });
    assert_eq!(status, 200);
    assert_eq!(body, r#""yes""#);
}

#[test]
fn inspect_is_request_without_hx_header_returns_no() {
    if skip_if_loopback_unavailable("inspect_is_request_without_hx_header_returns_no") {
        return;
    }
    let (status, _, body) = run_inspect_example(|port| get(port, "/inspect/is_request"));
    assert_eq!(status, 200);
    assert_eq!(body, r#""no""#);
}

#[test]
fn inspect_is_boosted_with_header_returns_yes() {
    if skip_if_loopback_unavailable("inspect_is_boosted_with_header_returns_yes") {
        return;
    }
    let (status, _, body) = run_inspect_example(|port| {
        get_with_header(port, "/inspect/is_boosted", "HX-Boosted", "true")
    });
    assert_eq!(status, 200);
    assert_eq!(body, r#""yes""#);
}

#[test]
fn inspect_is_boosted_without_header_returns_no() {
    if skip_if_loopback_unavailable("inspect_is_boosted_without_header_returns_no") {
        return;
    }
    let (status, _, body) = run_inspect_example(|port| get(port, "/inspect/is_boosted"));
    assert_eq!(status, 200);
    assert_eq!(body, r#""no""#);
}

#[test]
fn inspect_target_present() {
    if skip_if_loopback_unavailable("inspect_target_present") {
        return;
    }
    let (status, _, body) = run_inspect_example(|port| {
        get_with_header(port, "/inspect/target", "HX-Target", "#main")
    });
    assert_eq!(status, 200);
    assert_eq!(body, "\"#main\"");
}

#[test]
fn inspect_target_absent_returns_null_string() {
    if skip_if_loopback_unavailable("inspect_target_absent_returns_null_string") {
        return;
    }
    let (status, _, body) = run_inspect_example(|port| get(port, "/inspect/target"));
    assert_eq!(status, 200);
    assert_eq!(body, r#""null""#);
}

#[test]
fn inspect_trigger_id_present() {
    if skip_if_loopback_unavailable("inspect_trigger_id_present") {
        return;
    }
    let (status, _, body) = run_inspect_example(|port| {
        get_with_header(port, "/inspect/trigger_id", "HX-Trigger", "btn-save")
    });
    assert_eq!(status, 200);
    assert_eq!(body, r#""btn-save""#);
}

#[test]
fn inspect_trigger_id_absent_returns_null_string() {
    if skip_if_loopback_unavailable("inspect_trigger_id_absent_returns_null_string") {
        return;
    }
    let (status, _, body) = run_inspect_example(|port| get(port, "/inspect/trigger_id"));
    assert_eq!(status, 200);
    assert_eq!(body, r#""null""#);
}

#[test]
fn inspect_trigger_name_present() {
    if skip_if_loopback_unavailable("inspect_trigger_name_present") {
        return;
    }
    let (status, _, body) = run_inspect_example(|port| {
        get_with_header(port, "/inspect/trigger_name", "HX-Trigger-Name", "submit-btn")
    });
    assert_eq!(status, 200);
    assert_eq!(body, r#""submit-btn""#);
}

#[test]
fn inspect_current_url_present() {
    if skip_if_loopback_unavailable("inspect_current_url_present") {
        return;
    }
    let (status, _, body) = run_inspect_example(|port| {
        get_with_header(
            port,
            "/inspect/current_url",
            "HX-Current-URL",
            "https://example.com/notes",
        )
    });
    assert_eq!(status, 200);
    assert_eq!(body, r#""https://example.com/notes""#);
}

// ── runtime: directive functions ──────────────────────────────────────────────

#[test]
fn directive_trigger_emits_hx_trigger_header() {
    if skip_if_loopback_unavailable("directive_trigger_emits_hx_trigger_header") {
        return;
    }
    let (status, headers, _) =
        run_directives_example(|port| get(port, "/directives/trigger"));
    assert_eq!(status, 200);
    assert_eq!(header_value(&headers, "hx-trigger"), Some("note:created"));
}

#[test]
fn directive_trigger_with_valid_json_emits_hx_trigger_header() {
    if skip_if_loopback_unavailable("directive_trigger_with_valid_json_emits_hx_trigger_header") {
        return;
    }
    let (status, headers, _) =
        run_directives_example(|port| get(port, "/directives/trigger_with_valid"));
    assert_eq!(status, 200);
    let hx = header_value(&headers, "hx-trigger");
    assert!(
        hx.is_some(),
        "expected HX-Trigger header to be present for valid JSON payload"
    );
    let val = hx.unwrap();
    assert!(
        val.contains("note:created"),
        "expected HX-Trigger to contain event name, got: {val}"
    );
}

#[test]
fn directive_trigger_with_invalid_json_is_noop() {
    if skip_if_loopback_unavailable("directive_trigger_with_invalid_json_is_noop") {
        return;
    }
    let (status, headers, body) =
        run_directives_example(|port| get(port, "/directives/trigger_with_invalid"));
    assert_eq!(status, 200);
    assert_eq!(body, r#""ok""#);
    assert!(
        header_value(&headers, "hx-trigger").is_none(),
        "HX-Trigger must not be emitted for invalid JSON payload"
    );
}

#[test]
fn directive_redirect_emits_hx_redirect_header() {
    if skip_if_loopback_unavailable("directive_redirect_emits_hx_redirect_header") {
        return;
    }
    let (status, headers, _) =
        run_directives_example(|port| get(port, "/directives/redirect"));
    assert_eq!(status, 200);
    assert_eq!(header_value(&headers, "hx-redirect"), Some("/home"));
}

#[test]
fn directive_push_url_emits_hx_push_url_header() {
    if skip_if_loopback_unavailable("directive_push_url_emits_hx_push_url_header") {
        return;
    }
    let (status, headers, _) =
        run_directives_example(|port| get(port, "/directives/push_url"));
    assert_eq!(status, 200);
    assert_eq!(header_value(&headers, "hx-push-url"), Some("/notes/1"));
}

#[test]
fn directive_replace_url_emits_hx_replace_url_header() {
    if skip_if_loopback_unavailable("directive_replace_url_emits_hx_replace_url_header") {
        return;
    }
    let (status, headers, _) =
        run_directives_example(|port| get(port, "/directives/replace_url"));
    assert_eq!(status, 200);
    assert_eq!(header_value(&headers, "hx-replace-url"), Some("/notes/1"));
}

#[test]
fn directive_refresh_emits_hx_refresh_header() {
    if skip_if_loopback_unavailable("directive_refresh_emits_hx_refresh_header") {
        return;
    }
    let (status, headers, _) =
        run_directives_example(|port| get(port, "/directives/refresh"));
    assert_eq!(status, 200);
    assert_eq!(header_value(&headers, "hx-refresh"), Some("true"));
}

#[test]
fn directive_retarget_emits_hx_retarget_header() {
    if skip_if_loopback_unavailable("directive_retarget_emits_hx_retarget_header") {
        return;
    }
    let (status, headers, _) =
        run_directives_example(|port| get(port, "/directives/retarget"));
    assert_eq!(status, 200);
    assert_eq!(
        header_value(&headers, "hx-retarget"),
        Some("#main-content")
    );
}

#[test]
fn directive_reswap_emits_hx_reswap_header() {
    if skip_if_loopback_unavailable("directive_reswap_emits_hx_reswap_header") {
        return;
    }
    let (status, headers, _) =
        run_directives_example(|port| get(port, "/directives/reswap"));
    assert_eq!(status, 200);
    assert_eq!(header_value(&headers, "hx-reswap"), Some("outerHTML"));
}
