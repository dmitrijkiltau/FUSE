use std::process::{Command, Stdio};

mod support;
use support::http::send_http_request_status_body_with_retry;
use support::net::{find_free_port, skip_if_loopback_unavailable};

fn example_path(name: &str) -> String {
    let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.push("examples");
    path.push(name);
    path.to_string_lossy().to_string()
}

/// Spawn the form_submit example, send one request, return (status, body).
fn run_form_example<F>(make_request: F) -> (u16, String)
where
    F: FnOnce(u16) -> String,
{
    run_form_example_on("native", make_request)
}

fn run_form_example_on<F>(backend: &str, make_request: F) -> (u16, String)
where
    F: FnOnce(u16) -> String,
{
    let port = find_free_port();
    let exe = env!("CARGO_BIN_EXE_fusec");
    let mut child = Command::new(exe)
        .arg("--run")
        .arg("--backend")
        .arg(backend)
        .arg(example_path("form_submit.fuse"))
        .env("APP_PORT", port.to_string())
        .env("FUSE_MAX_REQUESTS", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to start server");
    let request = make_request(port);
    let (status, body) = send_http_request_status_body_with_retry(port, &request);
    let _ = child.wait();
    (status, body)
}

// ── happy-path: valid form submission ─────────────────────────────────────────

#[test]
fn form_submit_string_field_ok() {
    if skip_if_loopback_unavailable("form_submit_string_field_ok") {
        return;
    }
    let payload = "title=Hello+World&done=true";
    let (status, body) = run_form_example(|port| {
        format!(
            "POST /api/notes HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{}",
            payload.len(),
            payload
        )
    });
    assert_eq!(status, 200);
    assert_eq!(body, r#""Hello World""#);
}

#[test]
fn form_submit_int_coercion_ok() {
    if skip_if_loopback_unavailable("form_submit_int_coercion_ok") {
        return;
    }
    let payload = "title=note&count=42";
    let (status, body) = run_form_example(|port| {
        format!(
            "POST /api/notes/update HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{}",
            payload.len(),
            payload
        )
    });
    assert_eq!(status, 200);
    assert_eq!(body, r#""note""#);
}

#[test]
fn form_submit_percent_encoded_value() {
    if skip_if_loopback_unavailable("form_submit_percent_encoded_value") {
        return;
    }
    let payload = "title=Hello%20World&done=false";
    let (status, body) = run_form_example(|port| {
        format!(
            "POST /api/notes HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{}",
            payload.len(),
            payload
        )
    });
    assert_eq!(status, 200);
    assert_eq!(body, r#""Hello World""#);
}

// ── content-type mismatch → 400 form_content_type_mismatch ────────────────────

/// Percent-encoded UTF-8 bytes must decode as UTF-8 (not one char per byte) on both backends.
#[test]
fn form_submit_utf8_percent_encoded_both_backends() {
    if skip_if_loopback_unavailable("form_submit_utf8_percent_encoded_both_backends") {
        return;
    }
    let payload = "title=J%C3%BCrgen+%E2%82%AC&done=true";
    for backend in ["native", "ast"] {
        let (status, body) = run_form_example_on(backend, |port| {
            format!(
                "POST /api/notes HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{}",
                payload.len(),
                payload
            )
        });
        assert_eq!(status, 200, "{backend}");
        assert_eq!(body, "\"Jürgen €\"", "{backend}");
    }
}

#[test]
fn form_wrong_content_type_json_rejected() {
    if skip_if_loopback_unavailable("form_wrong_content_type_json_rejected") {
        return;
    }
    let payload = r#"{"title":"test","done":true}"#;
    let (status, body) = run_form_example(|port| {
        format!(
            "POST /api/notes HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            payload.len(),
            payload
        )
    });
    assert_eq!(status, 400);
    assert!(body.contains("form_content_type_mismatch"), "body: {body}");
}

#[test]
fn form_missing_content_type_rejected() {
    if skip_if_loopback_unavailable("form_missing_content_type_rejected") {
        return;
    }
    let payload = "title=test&done=true";
    let (status, body) = run_form_example(|port| {
        format!(
            "POST /api/notes HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\n\r\n{}",
            payload.len(),
            payload
        )
    });
    assert_eq!(status, 400);
    assert!(body.contains("form_content_type_mismatch"), "body: {body}");
}

// ── validation errors → 400 ───────────────────────────────────────────────────

#[test]
fn form_missing_required_field_rejected() {
    if skip_if_loopback_unavailable("form_missing_required_field_rejected") {
        return;
    }
    // `done` field is required (Bool, not Bool?)
    let payload = "title=only_title";
    let (status, _body) = run_form_example(|port| {
        format!(
            "POST /api/notes HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{}",
            payload.len(),
            payload
        )
    });
    assert_eq!(status, 400);
}

#[test]
fn form_invalid_bool_coercion_rejected() {
    if skip_if_loopback_unavailable("form_invalid_bool_coercion_rejected") {
        return;
    }
    let payload = "title=test&done=notabool";
    let (status, _body) = run_form_example(|port| {
        format!(
            "POST /api/notes HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{}",
            payload.len(),
            payload
        )
    });
    assert_eq!(status, 400);
}

#[test]
fn form_invalid_int_coercion_rejected() {
    if skip_if_loopback_unavailable("form_invalid_int_coercion_rejected") {
        return;
    }
    let payload = "title=test&count=notanint";
    let (status, _body) = run_form_example(|port| {
        format!(
            "POST /api/notes/update HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{}",
            payload.len(),
            payload
        )
    });
    assert_eq!(status, 400);
}
