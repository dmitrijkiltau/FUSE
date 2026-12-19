use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

mod support;
use support::http::{
    DelayedHttpExchange, HttpResponse, ScriptedHttpExchange, send_http_request_with_retry,
    spawn_delayed_http_server, spawn_handshake_only_https_server, spawn_scripted_http_server,
    spawn_scripted_https_server,
};
use support::net::{find_free_port, skip_if_loopback_unavailable};

fn write_temp_file(name: &str, ext: &str, contents: &str) -> std::path::PathBuf {
    let mut path = std::env::temp_dir();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let unique = temp_path_counter().fetch_add(1, Ordering::Relaxed);
    path.push(format!("{name}_{stamp}_{unique}.{ext}"));
    fs::write(&path, contents).expect("failed to write temp file");
    path
}

fn write_temp_dir(name: &str) -> std::path::PathBuf {
    let mut path = std::env::temp_dir();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let unique = temp_path_counter().fetch_add(1, Ordering::Relaxed);
    path.push(format!("{name}_{stamp}_{unique}"));
    fs::create_dir_all(&path).expect("failed to create temp dir");
    path
}

fn temp_path_counter() -> &'static AtomicU64 {
    static COUNTER: OnceLock<AtomicU64> = OnceLock::new();
    COUNTER.get_or_init(|| AtomicU64::new(0))
}

fn run_program(backend: &str, source: &str) -> std::process::Output {
    run_program_with_env(backend, source, &[])
}

fn run_program_with_env(
    backend: &str,
    source: &str,
    extra_env: &[(String, String)],
) -> std::process::Output {
    let program_path = write_temp_file("fuse_html_runtime", "fuse", source);
    let exe = env!("CARGO_BIN_EXE_fusec");
    let mut cmd = Command::new(exe);
    cmd.arg("--run")
        .arg("--backend")
        .arg(backend)
        .arg(&program_path);
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    cmd.output().expect("failed to run fusec")
}

fn http_runtime_test_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn spawn_one_shot_http_server(
    expected_request_line: &'static str,
    response: &'static str,
) -> (u16, thread::JoinHandle<()>) {
    let _lock = http_runtime_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind upstream server");
    let port = listener.local_addr().expect("upstream addr").port();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept upstream request");
        let mut buffer = Vec::new();
        let mut temp = [0u8; 1024];
        loop {
            let read = stream.read(&mut temp).expect("read upstream request");
            if read == 0 {
                break;
            }
            buffer.extend_from_slice(&temp[..read]);
            if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        let request = String::from_utf8_lossy(&buffer);
        let first_line = request.lines().next().unwrap_or("");
        assert_eq!(first_line, expected_request_line, "upstream request line");
        stream
            .write_all(response.as_bytes())
            .expect("write upstream response");
    });
    (port, handle)
}

fn run_http_program(backend: &str, source: &str) -> HttpResponse {
    run_http_program_with_env(backend, source, &[])
}

fn run_http_program_with_env(
    backend: &str,
    source: &str,
    extra_env: &[(String, String)],
) -> HttpResponse {
    let mut responses = run_http_program_with_env_requests(
        backend,
        source,
        extra_env,
        &["GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"],
    );
    responses.remove(0)
}

fn run_http_program_with_env_requests(
    backend: &str,
    source: &str,
    extra_env: &[(String, String)],
    requests: &[&str],
) -> Vec<HttpResponse> {
    let (responses, _stderr) =
        run_http_program_with_env_requests_capture(backend, source, extra_env, requests);
    responses
}

fn run_http_program_with_env_requests_capture(
    backend: &str,
    source: &str,
    extra_env: &[(String, String)],
    requests: &[&str],
) -> (Vec<HttpResponse>, String) {
    let _lock = http_runtime_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let port = find_free_port();
    let program_path = write_temp_file("fuse_html_http", "fuse", source);
    let exe = env!("CARGO_BIN_EXE_fusec");
    let mut cmd = Command::new(exe);
    cmd.arg("--run")
        .arg("--backend")
        .arg(backend)
        .arg(&program_path)
        .env("APP_PORT", port.to_string())
        .env("FUSE_MAX_REQUESTS", requests.len().to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    let child = cmd.spawn().expect("failed to start server");
    let mut responses = Vec::new();
    for request in requests {
        let request = if request.contains("Host:") {
            request.replace("localhost", &format!("127.0.0.1:{port}"))
        } else {
            request.to_string()
        };
        responses.push(send_http_request_with_retry(port, &request));
    }
    let output = child.wait_with_output().expect("failed to wait for server");
    assert!(
        output.status.success(),
        "{backend} stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (
        responses,
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

#[test]
fn http_client_roundtrip_across_backends() {
    if skip_if_loopback_unavailable("http_client_roundtrip_across_backends") {
        return;
    }
    let program = r#"
requires network

app "demo":
  let get_result = http.get(env("UPSTREAM_GET") ?? "", {"x-trace": "abc"}, 1000)
  match get_result:
    Ok(resp):
      print("GET:${resp.status}:${resp.body}")
    Err(err):
      print("GETERR:${err.code}:${err.status ?? 0}:${err.body ?? ""}")

  let post_result = http.post(
    env("UPSTREAM_POST") ?? "",
    "{\"name\":\"Ada\"}",
    {"content-type": "application/json", "x-extra": "1"},
    1000
  )
  match post_result:
    Ok(resp):
      print("POST:${resp.status}:${resp.body}")
    Err(err):
      print("POSTERR:${err.code}:${err.status ?? 0}:${err.body ?? ""}")
"#;

    for backend in ["ast", "native"] {
        let (port, server) = spawn_scripted_http_server(vec![
            ScriptedHttpExchange {
                request_line: "GET /ok HTTP/1.1".to_string(),
                request_contains: vec!["x-trace: abc".to_string()],
                response: "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nX-Upstream: yes\r\nContent-Length: 2\r\n\r\nok".to_string(),
            },
            ScriptedHttpExchange {
                request_line: "POST /submit HTTP/1.1".to_string(),
                request_contains: vec![
                    "content-type: application/json".to_string(),
                    "x-extra: 1".to_string(),
                    "{\"name\":\"Ada\"}".to_string(),
                ],
                response: "HTTP/1.1 201 Created\r\nContent-Length: 7\r\n\r\ncreated".to_string(),
            },
        ]);
        let env = vec![
            (
                "UPSTREAM_GET".to_string(),
                format!("http://127.0.0.1:{port}/ok"),
            ),
            (
                "UPSTREAM_POST".to_string(),
                format!("http://127.0.0.1:{port}/submit"),
            ),
        ];
        let output = run_program_with_env(backend, program, &env);
        assert!(
            output.status.success(),
            "{backend} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        server.join().expect("join scripted upstream server");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "GET:200:ok\nPOST:201:created\n",
            "{backend} stdout"
        );
    }
}

#[test]
fn http_client_error_results_across_backends() {
    if skip_if_loopback_unavailable("http_client_error_results_across_backends") {
        return;
    }
    let program = r#"
requires network

fn missing_line() -> String:
    let missing = http.get(env("UPSTREAM_MISSING") ?? "", {}, 1000)
    match missing:
        Ok(resp):
            return "unexpected"
        Err(err):
            let missing_body = err.body ?? ""
            return "STATUS:${err.code}:${err.status ?? 0}:${missing_body}"

fn tls_line() -> String:
    let tls = http.get(env("UPSTREAM_TLS") ?? "")
    match tls:
        Ok(resp):
            return "unexpected"
        Err(err):
            return "TLS:${err.code}"

app "demo":
    print(missing_line())
    print(tls_line())
"#;

    for backend in ["ast", "native"] {
        let (port, server) = spawn_scripted_http_server(vec![ScriptedHttpExchange {
            request_line: "GET /missing HTTP/1.1".to_string(),
            request_contains: Vec::new(),
            response: "HTTP/1.1 404 Not Found\r\nContent-Length: 7\r\n\r\nmissing".to_string(),
        }]);
        let (tls_port, _cert_pem, tls_server) = spawn_handshake_only_https_server();
        let env = vec![
            (
                "UPSTREAM_MISSING".to_string(),
                format!("http://127.0.0.1:{port}/missing"),
            ),
            (
                "UPSTREAM_TLS".to_string(),
                format!("https://127.0.0.1:{tls_port}/tls"),
            ),
        ];
        let output = run_program_with_env(backend, program, &env);
        assert!(
            output.status.success(),
            "{backend} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        server.join().expect("join scripted upstream server");
        tls_server
            .join()
            .expect("join scripted upstream tls server");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "STATUS:http_status:404:missing\nTLS:tls_error\n",
            "{backend} stdout"
        );
    }
}

#[test]
fn http_client_https_success_across_backends() {
    if skip_if_loopback_unavailable("http_client_https_success_across_backends") {
        return;
    }
    let program = r#"
requires network

app "demo":
  let result = http.get(env("UPSTREAM_TLS") ?? "", {"x-test": "yes"}, 1000)
  match result:
    Ok(resp):
      print("HTTPS:${resp.status}:${resp.headers["x-reply"] ?? ""}:${resp.body}")
    Err(err):
      print("ERR:${err.code}")
"#;

    for backend in ["ast", "native"] {
        let (tls_port, cert_pem, tls_server) =
            spawn_scripted_https_server(vec![ScriptedHttpExchange {
                request_line: "GET /secure HTTP/1.1".to_string(),
                request_contains: vec!["x-test: yes".to_string()],
                response: "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nX-Reply: ok\r\n\r\nhi"
                    .to_string(),
            }]);
        let cert_path = write_temp_file("fuse_https_root", "pem", &cert_pem);
        let output = run_program_with_env(
            backend,
            program,
            &[
                (
                    "UPSTREAM_TLS".to_string(),
                    format!("https://127.0.0.1:{tls_port}/secure"),
                ),
                (
                    "FUSE_EXTRA_CA_CERT_FILE".to_string(),
                    cert_path.to_string_lossy().to_string(),
                ),
            ],
        );
        let _ = fs::remove_file(&cert_path);
        assert!(
            output.status.success(),
            "{backend} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        tls_server
            .join()
            .expect("join scripted upstream tls server");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "HTTPS:200:ok:hi\n");
    }
}

#[test]
fn http_client_timeout_and_outbound_observability_across_backends() {
    if skip_if_loopback_unavailable(
        "http_client_timeout_and_outbound_observability_across_backends",
    ) {
        return;
    }
    let program = r#"
requires network

app "demo":
  let ok = http.get(env("UPSTREAM_OK") ?? "", {}, 1000)
  match ok:
    Ok(resp):
      print("OK:${resp.status}:${resp.body}")
    Err(err):
      print("unexpected")

  let slow = http.get(env("UPSTREAM_SLOW") ?? "", {}, 50)
  match slow:
    Ok(resp):
      print("unexpected")
    Err(err):
      print("TIMEOUT:${err.code}:${err.message}")
"#;

    for backend in ["ast", "native"] {
        let (ok_port, ok_server) = spawn_scripted_http_server(vec![ScriptedHttpExchange {
            request_line: "GET /ok HTTP/1.1".to_string(),
            request_contains: Vec::new(),
            response: "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_string(),
        }]);
        let (slow_port, slow_server) = spawn_delayed_http_server(DelayedHttpExchange {
            request_line: "GET /slow HTTP/1.1".to_string(),
            request_contains: Vec::new(),
            response: "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nslow".to_string(),
            delay: std::time::Duration::from_millis(150),
        });
        let output = run_program_with_env(
            backend,
            program,
            &[
                (
                    "UPSTREAM_OK".to_string(),
                    format!("http://127.0.0.1:{ok_port}/ok"),
                ),
                (
                    "UPSTREAM_SLOW".to_string(),
                    format!("http://127.0.0.1:{slow_port}/slow"),
                ),
                ("FUSE_REQUEST_LOG".to_string(), "structured".to_string()),
                ("FUSE_METRICS_HOOK".to_string(), "stderr".to_string()),
            ],
        );
        ok_server.join().expect("join ok upstream server");
        slow_server.join().expect("join slow upstream server");
        assert!(
            output.status.success(),
            "{backend} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("OK:200:ok\n"), "{backend} stdout: {stdout}");
        assert!(
            stdout.contains("TIMEOUT:timeout:get http://127.0.0.1:")
                && stdout.contains("timed out during read after 50ms"),
            "{backend} stdout: {stdout}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("\"event\":\"http.client.request\""),
            "{backend} stderr: {stderr}"
        );
        assert!(
            stderr.contains("\"metric\":\"http.client.request\""),
            "{backend} stderr: {stderr}"
        );
        assert!(
            stderr.contains(&format!("\"runtime\":\"{backend}\"")),
            "{backend} stderr: {stderr}"
        );
        assert!(
            stderr.contains("\"outcome\":\"success\""),
            "{backend} stderr: {stderr}"
        );
        assert!(
            stderr.contains("\"outcome\":\"error\""),
            "{backend} stderr: {stderr}"
        );
        assert!(
            stderr.contains("\"error_code\":\"timeout\""),
            "{backend} stderr: {stderr}"
        );
    }
}

#[test]
fn html_builtins_render_across_backends() {
    let program = r#"
app "html":
  let view = html.node("div", {"id": "x", "class": "card"}, [
    html.node("h1", {}, [html.text("Hello")]),
    html.raw("<p>raw</p>")
  ])
  print(html.render(view))
"#;

    let expected = r#"<div class="card" id="x"><h1>Hello</h1><p>raw</p></div>"#;
    for backend in ["ast", "native"] {
        let output = run_program(backend, program);
        assert!(
            output.status.success(),
            "{backend} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.trim(), expected, "{backend} stdout");
    }
}

#[test]
fn html_block_dsl_renders_across_backends() {
    let program = r#"
app "html":
  let view = div():
    h1():
      html.text("Hello")
  print(html.render(view))
"#;

    let expected = r#"<div><h1>Hello</h1></div>"#;
    for backend in ["ast", "native"] {
        let output = run_program(backend, program);
        assert!(
            output.status.success(),
            "{backend} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.trim(), expected, "{backend} stdout");
    }
}

#[test]
fn html_tag_sugar_renders_across_backends() {
    let program = r#"
app "html":
  let view = div(class="card"):
    "Hello"
  print(html.render(view))
"#;

    let expected = r#"<div class="card">Hello</div>"#;
    for backend in ["ast", "native"] {
        let output = run_program(backend, program);
        assert!(
            output.status.success(),
            "{backend} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.trim(), expected, "{backend} stdout");
    }
}

#[test]
fn html_tag_sugar_expression_attrs_render_across_backends() {
    let program = r#"
app "html":
  let kind = "card"
  let view = div(class=kind):
    "Hello"
  print(html.render(view))
"#;

    let expected = r#"<div class="card">Hello</div>"#;
    for backend in ["ast", "native"] {
        let output = run_program(backend, program);
        assert!(
            output.status.success(),
            "{backend} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.trim(), expected, "{backend} stdout");
    }
}

#[test]
fn html_tag_attr_underscore_maps_to_hyphen() {
    let program = r#"
app "html":
  let view = button(
    type="button"
    aria_label="Close navigation"
    data_view="openapi"
  ):
    "Open"
  print(html.render(view))
"#;

    let expected =
        r#"<button aria-label="Close navigation" data-view="openapi" type="button">Open</button>"#;
    for backend in ["ast", "native"] {
        let output = run_program(backend, program);
        assert!(
            output.status.success(),
            "{backend} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.trim(), expected, "{backend} stdout");
    }
}

#[test]
fn asset_builtin_resolves_hashed_paths_across_backends() {
    let program = r#"
app "asset":
  print(asset("css/app.css"))
  print(asset("/css/app.css?v=1"))
"#;

    let env = vec![(
        "FUSE_ASSET_MAP".to_string(),
        r#"{"css/app.css":"/css/app.3f92ac1f7d.css"}"#.to_string(),
    )];
    for backend in ["ast", "native"] {
        let output = run_program_with_env(backend, program, &env);
        assert!(
            output.status.success(),
            "{backend} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let lines: Vec<&str> = stdout.lines().collect();
        assert!(lines.len() >= 2, "{backend} stdout: {stdout}");
        assert_eq!(lines[0], "/css/app.3f92ac1f7d.css", "{backend} line1");
        assert_eq!(lines[1], "/css/app.3f92ac1f7d.css?v=1", "{backend} line2");
    }
}

#[test]
fn vite_proxy_fallback_routes_unknown_paths_across_backends() {
    let program = r#"
requires network

config App:
  port: Int = 3000

service Api at "/api":
  get "/ping" -> String:
    return "pong"

app "api":
  serve(App.port)
"#;

    for backend in ["ast", "native"] {
        let (upstream_port, upstream_thread) = spawn_one_shot_http_server(
            "GET /vite/app.js?x=1 HTTP/1.1",
            "HTTP/1.1 200 OK\r\nContent-Type: application/javascript; charset=utf-8\r\nContent-Length: 19\r\n\r\nconsole.log('vite')\n",
        );
        let env = vec![(
            "FUSE_VITE_PROXY_URL".to_string(),
            format!("http://127.0.0.1:{upstream_port}/vite"),
        )];
        let requests = vec![
            "GET /api/ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            "GET /app.js?x=1 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        ];
        let responses = run_http_program_with_env_requests(backend, program, &env, &requests);
        assert_eq!(responses[0].status, 200, "{backend} route status");
        assert_eq!(responses[0].body.trim(), "\"pong\"", "{backend} route body");
        assert_eq!(responses[1].status, 200, "{backend} proxy status");
        assert!(
            responses[1].body.contains("console.log('vite')"),
            "{backend} proxy body: {}",
            responses[1].body
        );
        upstream_thread.join().expect("join upstream server");
    }
}

#[test]
fn svg_inline_builtin_loads_raw_svg_across_backends() {
    let svg_root = write_temp_dir("fuse_svg_runtime");
    let icons_dir = svg_root.join("icons");
    fs::create_dir_all(&icons_dir).expect("create icons dir");
    let svg_path = icons_dir.join("check.svg");
    let svg_body = "<svg viewBox=\"0 0 1 1\"><path d=\"M0 0L1 1\"/></svg>";
    fs::write(&svg_path, svg_body).expect("write svg file");

    let program = r#"
app "svg":
  let icon = svg.inline("icons/check")
  print(html.render(icon))
"#;
    let env = vec![(
        "FUSE_SVG_DIR".to_string(),
        svg_root.to_string_lossy().to_string(),
    )];

    for backend in ["ast", "native"] {
        let output = run_program_with_env(backend, program, &env);
        assert!(
            output.status.success(),
            "{backend} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.trim(), svg_body, "{backend} svg output");
    }

    let _ = fs::remove_dir_all(&svg_root);
}

#[test]
fn svg_inline_rejects_path_traversal() {
    let program = r#"
app "svg":
  print(html.render(svg.inline("../secret")))
"#;
    for backend in ["ast", "native"] {
        let output = run_program(backend, program);
        assert!(
            !output.status.success(),
            "{backend} unexpectedly succeeded: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("path traversal is not allowed"),
            "{backend} stderr: {stderr}"
        );
    }
}

#[test]
fn html_http_response_sets_text_html_content_type() {
    let program = r#"
requires network

config App:
  port: Int = 3000

service Docs at "/":
  get "/" -> Html:
    return html.node("h1", {}, [html.text("Hi")])

app "docs":
  serve(App.port)
"#;

    for backend in ["ast", "native"] {
        let response = run_http_program(backend, program);
        assert_eq!(
            response.status, 200,
            "{backend} status, body: {}",
            response.body
        );
        let content_type = response
            .headers
            .get("content-type")
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            content_type, "text/html; charset=utf-8",
            "{backend} content-type"
        );
        assert_eq!(response.body.trim(), "<h1>Hi</h1>", "{backend} body");
    }
}

#[test]
fn html_http_injects_live_reload_script_when_enabled() {
    let program = r#"
requires network

config App:
  port: Int = 3000

service Docs at "/":
  get "/" -> Html:
    return html.node("h1", {}, [html.text("Hi")])

app "docs":
  serve(App.port)
"#;

    let ws_url = "ws://127.0.0.1:35555/__reload".to_string();
    let extra_env = vec![("FUSE_DEV_RELOAD_WS_URL".to_string(), ws_url.clone())];
    for backend in ["ast", "native"] {
        let response = run_http_program_with_env(backend, program, &extra_env);
        assert!(
            response.body.contains("data-fuse-live-reload"),
            "{backend} body: {}",
            response.body
        );
        assert!(
            response.body.contains(&ws_url),
            "{backend} body: {}",
            response.body
        );
        assert!(
            response.body.contains("data-fuse-dev-overlay"),
            "{backend} body: {}",
            response.body
        );
        assert!(
            response.body.contains("compile_error"),
            "{backend} body: {}",
            response.body
        );
    }
}

#[test]
fn openapi_ui_routes_are_served_when_enabled() {
    let program = r#"
requires network

config App:
  port: Int = 3000

service Docs at "/api":
  get "/ping" -> String:
    return "ok"

app "docs":
  serve(App.port)
"#;
    let mut openapi_path = std::env::temp_dir();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    openapi_path.push(format!("fuse_openapi_ui_{stamp}.json"));
    let openapi_json = r#"{"openapi":"3.0.0","info":{"title":"Doc","version":"1"},"paths":{"/api/ping":{"get":{"summary":"ping"}}}}"#;
    fs::write(&openapi_path, openapi_json).expect("write openapi json");

    let env = vec![
        (
            "FUSE_OPENAPI_JSON_PATH".to_string(),
            openapi_path.to_string_lossy().to_string(),
        ),
        ("FUSE_OPENAPI_UI_PATH".to_string(), "/docs".to_string()),
    ];
    let requests = vec![
        "GET /docs HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        "GET /docs/openapi.json HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    ];

    for backend in ["ast", "native"] {
        let responses = run_http_program_with_env_requests(backend, program, &env, &requests);
        assert_eq!(responses[0].status, 200, "{backend} docs status");
        assert!(
            responses[0].body.contains("FUSE OpenAPI"),
            "{backend} docs body: {}",
            responses[0].body
        );
        assert_eq!(responses[1].status, 200, "{backend} json status");
        assert_eq!(
            responses[1].body.trim(),
            openapi_json,
            "{backend} json body"
        );
    }

    let _ = fs::remove_file(openapi_path);
}

#[test]
fn html_fragment_post_route_supports_server_driven_swaps() {
    let program = r#"
requires network

config App:
  port: Int = 3000

type NoteInput:
  title: String(1..80)

service Notes at "/api":
  post "/notes" body NoteInput -> Html:
    return html.node("li", {"class": "note-row"}, [html.text(body.title)])

app "notes":
  serve(App.port)
"#;
    let payload = r#"{"title":"Ship it"}"#;
    let request = format!(
        "POST /api/notes HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        payload.len(),
        payload
    );

    for backend in ["ast", "native"] {
        let responses = run_http_program_with_env_requests(backend, program, &[], &[&request]);
        let response = &responses[0];
        assert_eq!(response.status, 200, "{backend} status");
        let content_type = response
            .headers
            .get("content-type")
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            content_type, "text/html; charset=utf-8",
            "{backend} content-type"
        );
        assert_eq!(
            response.body.trim(),
            r#"<li class="note-row">Ship it</li>"#,
            "{backend} body"
        );
    }
}

#[test]
fn http_request_and_response_header_cookie_primitives_work_across_backends() {
    let program = r#"
requires network

config App:
  port: Int = 3000

service Echo at "/":
  get "/" -> Html:
    let header = request.header("x-auth") ?? "none"
    let cookie = request.cookie("sid") ?? "none"
    response.header("X-Echo-Auth", header)
    response.cookie("sid", "fresh-token")
    return html.text("${header}|${cookie}")

app "echo":
  serve(App.port)
"#;

    let request = "GET / HTTP/1.1\r\nHost: localhost\r\nX-Auth: Bearer demo\r\nCookie: sid=old-token; theme=dark\r\nConnection: close\r\n\r\n";
    for backend in ["ast", "native"] {
        let responses = run_http_program_with_env_requests(backend, program, &[], &[request]);
        let response = &responses[0];
        assert_eq!(response.status, 200, "{backend} status");
        assert_eq!(
            response.body.trim(),
            "Bearer demo|old-token",
            "{backend} body"
        );
        assert_eq!(
            response
                .headers
                .get("x-echo-auth")
                .cloned()
                .unwrap_or_default(),
            "Bearer demo",
            "{backend} echo header"
        );
        let set_cookie = response
            .headers
            .get("set-cookie")
            .cloned()
            .unwrap_or_default();
        assert!(
            set_cookie.contains("sid=fresh-token"),
            "{backend} set-cookie: {set_cookie}"
        );
        assert!(
            set_cookie.contains("HttpOnly"),
            "{backend} set-cookie: {set_cookie}"
        );
    }
}

#[test]
fn http_request_id_propagates_and_emits_across_backends() {
    let program = r#"
requires network

config App:
  port: Int = 3000

service Echo at "/":
  get "/id" -> Map<String, String>:
    let req_id = request.header("x-request-id") ?? "missing"
    return {"id": req_id}

app "echo":
  serve(App.port)
"#;
    let requests = [
        "GET /id HTTP/1.1\r\nHost: localhost\r\nX-Request-Id: client-req-1\r\nConnection: close\r\n\r\n",
        "GET /id HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        "GET /missing HTTP/1.1\r\nHost: localhost\r\nX-Request-Id: client-missing\r\nConnection: close\r\n\r\n",
    ];
    for backend in ["ast", "native"] {
        let responses = run_http_program_with_env_requests(backend, program, &[], &requests);

        let explicit = &responses[0];
        assert_eq!(explicit.status, 200, "{backend} explicit status");
        assert_eq!(
            explicit
                .headers
                .get("x-request-id")
                .cloned()
                .unwrap_or_default(),
            "client-req-1",
            "{backend} explicit request-id header"
        );
        assert_eq!(
            explicit.body.trim(),
            r#"{"id":"client-req-1"}"#,
            "{backend} explicit body"
        );

        let generated = &responses[1];
        assert_eq!(generated.status, 200, "{backend} generated status");
        let generated_id = generated
            .headers
            .get("x-request-id")
            .cloned()
            .unwrap_or_default();
        assert!(
            generated_id.starts_with("req-"),
            "{backend} generated request-id header: {generated_id}"
        );
        assert_eq!(
            generated.body.trim(),
            format!(r#"{{"id":"{generated_id}"}}"#),
            "{backend} generated body"
        );

        let missing = &responses[2];
        assert_eq!(missing.status, 404, "{backend} missing status");
        assert_eq!(
            missing
                .headers
                .get("x-request-id")
                .cloned()
                .unwrap_or_default(),
            "client-missing",
            "{backend} missing request-id header"
        );
    }
}

#[test]
fn structured_request_logging_and_metrics_hook_emit_stable_payloads() {
    let program = r#"
requires network

config App:
  port: Int = 3000

service Echo at "/":
  get "/" -> Map<String, String>:
    return {"status": "ok"}

app "echo":
  serve(App.port)
"#;
    let request =
        "GET / HTTP/1.1\r\nHost: localhost\r\nX-Request-Id: obs-1\r\nConnection: close\r\n\r\n";
    let env = [
        ("FUSE_REQUEST_LOG".to_string(), "structured".to_string()),
        ("FUSE_METRICS_HOOK".to_string(), "stderr".to_string()),
    ];
    for backend in ["ast", "native"] {
        let (responses, stderr) =
            run_http_program_with_env_requests_capture(backend, program, &env, &[request]);
        let response = &responses[0];
        assert_eq!(response.status, 200, "{backend} status");
        assert_eq!(
            response
                .headers
                .get("x-request-id")
                .cloned()
                .unwrap_or_default(),
            "obs-1",
            "{backend} response request-id"
        );
        assert!(
            stderr.contains("\"event\":\"http.request\""),
            "{backend} stderr: {stderr}"
        );
        assert!(
            stderr.contains(&format!("\"runtime\":\"{backend}\"")),
            "{backend} stderr: {stderr}"
        );
        assert!(
            stderr.contains("\"request_id\":\"obs-1\""),
            "{backend} stderr: {stderr}"
        );
        assert!(
            stderr.contains("\"method\":\"GET\""),
            "{backend} stderr: {stderr}"
        );
        assert!(
            stderr.contains("\"path\":\"/\""),
            "{backend} stderr: {stderr}"
        );
        assert!(
            stderr.contains("\"status\":200"),
            "{backend} stderr: {stderr}"
        );
        assert!(stderr.contains("metrics: "), "{backend} stderr: {stderr}");
        assert!(
            stderr.contains("\"metric\":\"http.server.request\""),
            "{backend} stderr: {stderr}"
        );
    }
}

#[test]
fn response_delete_cookie_emits_expired_cookie_header_across_backends() {
    let program = r#"
requires network

config App:
  port: Int = 3000

service Echo at "/":
  get "/" -> Html:
    response.delete_cookie("sid")
    return html.text("ok")

app "echo":
  serve(App.port)
"#;

    for backend in ["ast", "native"] {
        let response = run_http_program(backend, program);
        assert_eq!(response.status, 200, "{backend} status");
        assert_eq!(response.body.trim(), "ok", "{backend} body");
        let set_cookie = response
            .headers
            .get("set-cookie")
            .cloned()
            .unwrap_or_default();
        assert!(
            set_cookie.contains("sid="),
            "{backend} set-cookie: {set_cookie}"
        );
        assert!(
            set_cookie.contains("Max-Age=0"),
            "{backend} set-cookie: {set_cookie}"
        );
    }
}
