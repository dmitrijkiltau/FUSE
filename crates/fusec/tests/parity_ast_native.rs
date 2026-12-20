use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fuse_rt::json;
mod support;
use support::http::{
    DelayedHttpExchange, ScriptedHttpExchange, send_http_request_status_body_with_retry,
    spawn_delayed_http_server, spawn_handshake_only_https_server, spawn_scripted_http_server,
    spawn_scripted_https_server,
};
use support::net::{find_free_port, skip_if_loopback_unavailable};

fn example_path(name: &str) -> String {
    let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.push("examples");
    path.push(name);
    path.to_string_lossy().to_string()
}

fn run_example(backend: &str, example: &str, envs: &[(&str, &str)]) -> std::process::Output {
    let exe = env!("CARGO_BIN_EXE_fusec");
    let mut cmd = Command::new(exe);
    cmd.arg("--run")
        .arg("--backend")
        .arg(backend)
        .arg(example_path(example));
    for (key, value) in envs {
        cmd.env(key, value);
    }
    cmd.output().expect("failed to run fusec")
}

fn run_example_with_args(backend: &str, example: &str, args: &[&str]) -> std::process::Output {
    let exe = env!("CARGO_BIN_EXE_fusec");
    let mut cmd = Command::new(exe);
    cmd.arg("--run")
        .arg("--backend")
        .arg(backend)
        .arg(example_path(example))
        .arg("--");
    for arg in args {
        cmd.arg(arg);
    }
    cmd.output().expect("failed to run fusec")
}

fn run_example_with_stdin(backend: &str, example: &str, stdin_text: &str) -> std::process::Output {
    let exe = env!("CARGO_BIN_EXE_fusec");
    let mut child = Command::new(exe)
        .arg("--run")
        .arg("--backend")
        .arg(backend)
        .arg(example_path(example))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to run fusec");
    {
        let mut stdin = child.stdin.take().expect("missing child stdin");
        stdin
            .write_all(stdin_text.as_bytes())
            .expect("failed to write stdin");
    }
    child.wait_with_output().expect("failed to wait for fusec")
}

fn parity_http_test_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn run_http_example<F>(backend: &str, make_request: F) -> (u16, String)
where
    F: Fn(u16) -> String,
{
    let _lock = parity_http_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let exe = env!("CARGO_BIN_EXE_fusec");
    for attempt in 0..8 {
        let port = find_free_port();
        let mut child = Command::new(exe)
            .arg("--run")
            .arg("--backend")
            .arg(backend)
            .arg(example_path("http_users.fuse"))
            .env("APP_PORT", port.to_string())
            .env("FUSE_MAX_REQUESTS", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to start server");
        thread::sleep(Duration::from_millis(20));
        if child
            .try_wait()
            .expect("failed to poll child status")
            .is_some()
        {
            let output = child
                .wait_with_output()
                .expect("failed to collect child output");
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            if stderr.contains("Address already in use") && attempt < 7 {
                continue;
            }
            panic!("server exited before readiness (backend={backend}): {stderr}");
        }
        let request = make_request(port);
        let (status, body) = send_http_request_status_body_with_retry(port, &request);
        let output = child.wait_with_output().expect("failed to wait for server");
        assert!(
            output.status.success(),
            "server exited with failure (backend={backend}): {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return (status, body);
    }
    panic!("failed to start server after retries (backend={backend})");
}

fn write_temp_program(name: &str, contents: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    path.push(format!("{name}_{stamp}.fuse"));
    fs::write(&path, contents).expect("failed to write temp program");
    path
}

fn run_temp_program(backend: &str, source: &str, envs: &[(&str, &str)]) -> std::process::Output {
    let program_path = write_temp_program("fuse_parity_temp", source);
    let exe = env!("CARGO_BIN_EXE_fusec");
    let mut cmd = Command::new(exe);
    cmd.arg("--run")
        .arg("--backend")
        .arg(backend)
        .arg(&program_path);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let output = cmd.output().expect("failed to run fusec");
    let _ = fs::remove_file(&program_path);
    output
}

fn write_temp_pem(name: &str, contents: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    path.push(format!("{name}_{stamp}.pem"));
    fs::write(&path, contents).expect("failed to write temp pem");
    path
}

fn run_http_program_request(
    backend: &str,
    program: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> (u16, String) {
    let _lock = parity_http_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let program_path = write_temp_program("fuse_parity_http_status", program);
    let exe = env!("CARGO_BIN_EXE_fusec");
    let mut last_error = String::from("unknown");
    'attempts: for attempt in 0..8 {
        let port = find_free_port();
        let mut child = Command::new(exe)
            .arg("--run")
            .arg("--backend")
            .arg(backend)
            .arg(&program_path)
            .env("APP_PORT", port.to_string())
            .env("FUSE_MAX_REQUESTS", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to start server");
        let request = if let Some(body) = body {
            format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            )
        } else {
            format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")
        };
        let start = Instant::now();
        loop {
            if child
                .try_wait()
                .expect("failed to poll child status")
                .is_some()
            {
                let output = child
                    .wait_with_output()
                    .expect("failed to collect child output");
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                if stderr.contains("Address already in use") && attempt < 7 {
                    last_error = stderr;
                    continue 'attempts;
                }
                let _ = fs::remove_file(&program_path);
                panic!("server exited before readiness (backend={backend}): {stderr}");
            }
            match TcpStream::connect(format!("127.0.0.1:{port}")) {
                Ok(mut stream) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    if let Err(err) = stream.write_all(request.as_bytes()) {
                        last_error = format!("write failed: {err}");
                        if start.elapsed() > Duration::from_secs(4) {
                            let _ = fs::remove_file(&program_path);
                            panic!(
                                "server did not produce a stable response on 127.0.0.1:{port} (backend={backend}, last error: {last_error})"
                            );
                        }
                        thread::sleep(Duration::from_millis(25));
                        continue;
                    }
                    stream.shutdown(std::net::Shutdown::Write).ok();
                    let mut response = String::new();
                    if let Err(err) = stream.read_to_string(&mut response) {
                        last_error = format!("read failed: {err}");
                        if start.elapsed() > Duration::from_secs(4) {
                            let _ = fs::remove_file(&program_path);
                            panic!(
                                "server did not produce a stable response on 127.0.0.1:{port} (backend={backend}, last error: {last_error})"
                            );
                        }
                        thread::sleep(Duration::from_millis(25));
                        continue;
                    }
                    if response.trim().is_empty() {
                        last_error = "empty response".to_string();
                        if start.elapsed() > Duration::from_secs(4) {
                            let _ = fs::remove_file(&program_path);
                            panic!(
                                "server did not produce a stable response on 127.0.0.1:{port} (backend={backend}, last error: {last_error})"
                            );
                        }
                        thread::sleep(Duration::from_millis(25));
                        continue;
                    }
                    let mut lines = response.split("\r\n");
                    let status_line = lines.next().unwrap_or("");
                    let status = status_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("500")
                        .parse::<u16>()
                        .unwrap_or(500);
                    let body = response
                        .split("\r\n\r\n")
                        .nth(1)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let output = child.wait_with_output().expect("failed to wait for server");
                    assert!(
                        output.status.success(),
                        "server exited with failure (backend={backend}): {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                    let _ = fs::remove_file(&program_path);
                    return (status, body);
                }
                Err(err) => {
                    last_error = format!("connect failed: {err}");
                    if start.elapsed() > Duration::from_secs(4) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    let _ = fs::remove_file(&program_path);
    panic!(
        "server did not start within timeout after retries (backend={backend}, last error: {last_error})"
    );
}

fn assert_http_error_status_case(
    case_name: &str,
    return_ty: &str,
    err_expr: &str,
    expected_status: u16,
    expected_code: &str,
    expected_message: Option<&str>,
) {
    let program = format!(
        r#"
requires network

import {{ BadRequest, Unauthorized, Forbidden, Conflict }} from "std.Error"

config App:
  port: Int = 0

type CustomErr:
  message: String

service Api at "":
  get "/case" -> {return_ty}:
    return null ?! {err_expr}

app "demo":
  serve(App.port)
"#
    );
    let ast = run_http_program_request("ast", &program, "GET", "/case", None);
    let native = run_http_program_request("native", &program, "GET", "/case", None);
    assert_eq!(ast, native, "case={case_name}");
    let (status, body) = ast;
    assert_eq!(status, expected_status, "case={case_name} body={body}");
    assert!(
        body.contains(&format!("\"code\":\"{expected_code}\"")),
        "case={case_name} body={body}"
    );
    if let Some(expected_message) = expected_message {
        assert!(
            body.contains(expected_message),
            "case={case_name} body={body}"
        );
    }
}

fn normalize_error(stderr: &str) -> String {
    let text = stderr.trim();
    let json_text = text.strip_prefix("run error: ").unwrap_or(text);
    if json_text.trim_start().starts_with('{') {
        let parsed = json::decode(json_text).expect("expected JSON error");
        return json::encode(&parsed);
    }
    json_text.trim().to_string()
}

fn normalize_tls_output_port(text: &str) -> String {
    let prefix = "TLS:tls_error:get https://127.0.0.1:";
    let Some(rest) = text.strip_prefix(prefix) else {
        return text.to_string();
    };
    let Some((_, suffix)) = rest.split_once('/') else {
        return text.to_string();
    };
    format!("{prefix}<port>/{suffix}")
}

fn normalize_http_client_loopback_port(text: &str) -> String {
    let normalized_http = normalize_loopback_port_for_scheme(text, "http");
    normalize_loopback_port_for_scheme(&normalized_http, "https")
}

fn normalize_loopback_port_for_scheme(text: &str, scheme: &str) -> String {
    let needle = format!("{scheme}://127.0.0.1:");
    let Some(start) = text.find(&needle) else {
        return text.to_string();
    };
    let port_start = start + needle.len();
    let port_end = text[port_start..]
        .find('/')
        .map(|offset| port_start + offset)
        .unwrap_or(text.len());
    let mut normalized = String::with_capacity(text.len());
    normalized.push_str(&text[..port_start]);
    normalized.push_str("<port>");
    normalized.push_str(&text[port_end..]);
    normalized
}

#[test]
fn parity_cli_hello() {
    let envs = [("GREETING", "Hi"), ("NAME", "Codex")];
    let ast = run_example("ast", "cli_hello.fuse", &envs);
    let native = run_example("native", "cli_hello.fuse", &envs);

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
}

#[test]
fn parity_interp_demo() {
    let ast = run_example("ast", "interp_demo.fuse", &[]);
    let native = run_example("native", "interp_demo.fuse", &[]);

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
}

#[test]
fn parity_task_api() {
    let ast = run_example("ast", "task_api.fuse", &[]);
    let native = run_example("native", "task_api.fuse", &[]);

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
}

#[test]
fn parity_box_shared() {
    let ast = run_example("ast", "box_shared.fuse", &[]);
    let native = run_example("native", "box_shared.fuse", &[]);

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
}

#[test]
fn parity_assign_field() {
    let ast = run_example("ast", "assign_field.fuse", &[]);
    let native = run_example("native", "assign_field.fuse", &[]);

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
}

#[test]
fn parity_assign_index() {
    let ast = run_example("ast", "assign_index.fuse", &[]);
    let native = run_example("native", "assign_index.fuse", &[]);

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
}

#[test]
fn parity_range_demo() {
    let ast = run_example("ast", "range_demo.fuse", &[]);
    let native = run_example("native", "range_demo.fuse", &[]);

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
}

#[test]
fn parity_float_compare() {
    let ast = run_example("ast", "float_compare.fuse", &[]);
    let native = run_example("native", "float_compare.fuse", &[]);

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
}

#[test]
fn parity_cli_binding() {
    let args = ["--name=Codex", "--excited"];
    let ast = run_example_with_args("ast", "cli_args.fuse", &args);
    let native = run_example_with_args("native", "cli_args.fuse", &args);

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
}

#[test]
fn parity_log_output_format() {
    let envs = [("FUSE_COLOR", "never")];
    let ast = run_example("ast", "log_parity.fuse", &envs);
    let native = run_example("native", "log_parity.fuse", &envs);

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stderr),
        String::from_utf8_lossy(&native.stderr)
    );
    let log_text = String::from_utf8_lossy(&ast.stderr);
    assert!(
        log_text.contains("[INFO] text parity"),
        "stderr: {log_text}"
    );
    assert!(
        log_text.contains("\"level\":\"info\""),
        "stderr: {log_text}"
    );
    assert!(
        log_text.contains("\"message\":\"json parity\""),
        "stderr: {log_text}"
    );
}

#[test]
fn parity_spawn_error_propagation() {
    let ast = run_example("ast", "spawn_error.fuse", &[]);
    let native = run_example("native", "spawn_error.fuse", &[]);

    assert!(!ast.status.success(), "expected ast failure");
    assert!(!native.status.success(), "expected native failure");

    let ast_err = normalize_error(&String::from_utf8_lossy(&ast.stderr));
    let native_err = normalize_error(&String::from_utf8_lossy(&native.stderr));
    assert_eq!(ast_err, native_err);
}

#[test]
fn parity_cli_input_with_piped_stdin() {
    let ast = run_example_with_stdin("ast", "cli_input.fuse", "Codex\n");
    let native = run_example_with_stdin("native", "cli_input.fuse", "Codex\n");

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
}

#[test]
fn parity_cli_input_without_stdin_reports_stable_error() {
    let ast = run_example("ast", "cli_input.fuse", &[]);
    let native = run_example("native", "cli_input.fuse", &[]);

    assert!(!ast.status.success(), "expected ast failure");
    assert!(!native.status.success(), "expected native failure");

    let expected = "input requires stdin data in non-interactive mode";
    let ast_err = String::from_utf8_lossy(&ast.stderr);
    let native_err = String::from_utf8_lossy(&native.stderr);
    assert!(ast_err.contains(expected), "ast stderr: {ast_err}");
    assert!(native_err.contains(expected), "native stderr: {native_err}");
}

#[test]
fn parity_enum_match() {
    let ast = run_example("ast", "enum_match.fuse", &[]);
    let native = run_example("native", "enum_match.fuse", &[]);

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
}

#[test]
fn parity_project_demo_error() {
    let envs = [("DEMO_FAIL", "1")];
    let ast = run_example("ast", "project_demo.fuse", &envs);
    let native = run_example("native", "project_demo.fuse", &envs);

    assert!(!ast.status.success(), "expected ast failure");
    assert!(!native.status.success(), "expected native failure");

    let ast_err = normalize_error(&String::from_utf8_lossy(&ast.stderr));
    let native_err = normalize_error(&String::from_utf8_lossy(&native.stderr));
    assert_eq!(ast_err, native_err);
}

#[test]
fn parity_db_query_builder() {
    let envs = [("FUSE_DB_URL", "sqlite::memory:")];
    let ast = run_example("ast", "db_query_builder.fuse", &envs);
    let native = run_example("native", "db_query_builder.fuse", &envs);

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
}

#[test]
fn parity_time_and_crypto_runtime_slice() {
    let program = r#"
requires time
requires crypto

app "demo":
  let now = time.now()
  assert(now > 0, "time.now should return positive unix ms")
  time.sleep(1)

  let payload = crypto.random_bytes(8)
  let key = crypto.random_bytes(4)
  let sha256 = crypto.hash("sha256", payload)
  let sha512 = crypto.hash("sha512", payload)
  let hmac512 = crypto.hmac("sha512", key, payload)
  let random = crypto.random_bytes(16)

  assert(crypto.constant_time_eq(sha256, sha256), "hash self-equality failed")
  assert(!crypto.constant_time_eq(sha256, sha512), "different digest lengths should differ")
  assert(!crypto.constant_time_eq(sha256, hmac512), "different digest lengths should differ")
  assert(crypto.constant_time_eq(random, random), "random self-equality failed")
  assert(!crypto.constant_time_eq(random, payload), "different lengths should differ")

  print("ok")
"#;
    let ast = run_temp_program("ast", program, &[]);
    let native = run_temp_program("native", program, &[]);

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
    assert_eq!(String::from_utf8_lossy(&ast.stdout), "ok\n");
}

#[test]
fn parity_crypto_hash_invalid_algorithm_error() {
    let program = r#"
requires crypto

app "demo":
  let payload = crypto.random_bytes(8)
  crypto.hash("md5", payload)
"#;
    let ast = run_temp_program("ast", program, &[]);
    let native = run_temp_program("native", program, &[]);

    assert!(!ast.status.success(), "expected ast failure");
    assert!(!native.status.success(), "expected native failure");

    let ast_err = normalize_error(&String::from_utf8_lossy(&ast.stderr));
    let native_err = normalize_error(&String::from_utf8_lossy(&native.stderr));
    assert_eq!(ast_err, native_err);
    assert!(
        ast_err.contains("crypto.hash unsupported algorithm md5"),
        "stderr: {ast_err}"
    );
}

#[test]
fn parity_time_format_parse_roundtrip() {
    let program = r#"
requires time

app "demo":
  let epoch = 1704067200123
  let formatted = time.format(epoch, "%Y-%m-%d %H:%M:%S")
  print(formatted)
  let parsed = time.parse(formatted, "%Y-%m-%d %H:%M:%S")
  match parsed:
    Ok(v) -> print(v)
    Err(e) -> print(e.message)
"#;
    let ast = run_temp_program("ast", program, &[]);
    let native = run_temp_program("native", program, &[]);

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        "2024-01-01 00:00:00\n1704067200000\n"
    );
}

#[test]
fn parity_time_parse_invalid_returns_error_result() {
    let program = r#"
requires time

app "demo":
  let parsed = time.parse("not-a-date", "%Y-%m-%d")
  match parsed:
    Ok(v) -> print("unexpected")
    Err(e) -> print(e.message)
"#;
    let ast = run_temp_program("ast", program, &[]);
    let native = run_temp_program("native", program, &[]);

    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
    assert!(
        String::from_utf8_lossy(&ast.stdout).contains("time.parse failed for format"),
        "stdout: {}",
        String::from_utf8_lossy(&ast.stdout)
    );
}

#[test]
fn parity_http_client_roundtrip_across_backends() {
    if skip_if_loopback_unavailable("parity_http_client_roundtrip_across_backends") {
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
    let mut outputs = Vec::new();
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
        let upstream_get = format!("http://127.0.0.1:{port}/ok");
        let upstream_post = format!("http://127.0.0.1:{port}/submit");
        let output = run_temp_program(
            backend,
            program,
            &[
                ("UPSTREAM_GET", upstream_get.as_str()),
                ("UPSTREAM_POST", upstream_post.as_str()),
            ],
        );
        assert!(
            output.status.success(),
            "{backend} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        server.join().expect("join scripted upstream server");
        outputs.push(String::from_utf8_lossy(&output.stdout).to_string());
    }

    assert_eq!(outputs[0], outputs[1]);
    assert_eq!(outputs[0], "GET:200:ok\nPOST:201:created\n");
}

#[test]
fn parity_http_client_error_results_across_backends() {
    if skip_if_loopback_unavailable("parity_http_client_error_results_across_backends") {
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
    let mut outputs = Vec::new();
    for backend in ["ast", "native"] {
        let (port, server) = spawn_scripted_http_server(vec![ScriptedHttpExchange {
            request_line: "GET /missing HTTP/1.1".to_string(),
            request_contains: Vec::new(),
            response: "HTTP/1.1 404 Not Found\r\nContent-Length: 7\r\n\r\nmissing".to_string(),
        }]);
        let (tls_port, _cert_pem, tls_server) = spawn_handshake_only_https_server();
        let upstream_missing = format!("http://127.0.0.1:{port}/missing");
        let upstream_tls = format!("https://127.0.0.1:{tls_port}/tls");
        let output = run_temp_program(
            backend,
            program,
            &[
                ("UPSTREAM_MISSING", upstream_missing.as_str()),
                ("UPSTREAM_TLS", upstream_tls.as_str()),
            ],
        );
        assert!(
            output.status.success(),
            "{backend} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        server.join().expect("join scripted upstream server");
        tls_server
            .join()
            .expect("join scripted upstream tls server");
        outputs.push(String::from_utf8_lossy(&output.stdout).to_string());
    }

    assert_eq!(outputs[0], outputs[1]);
    assert_eq!(
        outputs[0],
        "STATUS:http_status:404:missing\nTLS:tls_error\n"
    );
}

#[test]
fn parity_http_client_https_success_across_backends() {
    if skip_if_loopback_unavailable("parity_http_client_https_success_across_backends") {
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

    let mut outputs = Vec::new();
    for backend in ["ast", "native"] {
        let (tls_port, cert_pem, tls_server) =
            spawn_scripted_https_server(vec![ScriptedHttpExchange {
                request_line: "GET /secure HTTP/1.1".to_string(),
                request_contains: vec!["x-test: yes".to_string()],
                response: "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nX-Reply: ok\r\n\r\nhi"
                    .to_string(),
            }]);
        let cert_path = write_temp_pem("fuse_parity_https_root", &cert_pem);
        let upstream_tls = format!("https://127.0.0.1:{tls_port}/secure");
        let cert_path_text = cert_path.to_string_lossy().to_string();
        let output = run_temp_program(
            backend,
            program,
            &[
                ("UPSTREAM_TLS", upstream_tls.as_str()),
                ("FUSE_EXTRA_CA_CERT_FILE", cert_path_text.as_str()),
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
        outputs.push(String::from_utf8_lossy(&output.stdout).to_string());
    }

    assert_eq!(outputs[0], outputs[1]);
    assert_eq!(outputs[0], "HTTPS:200:ok:hi\n");
}

#[test]
fn parity_http_client_tls_diagnostics_match_across_backends() {
    if skip_if_loopback_unavailable("parity_http_client_tls_diagnostics_match_across_backends") {
        return;
    }
    let program = r#"
requires network

app "demo":
  let result = http.get(env("UPSTREAM_TLS") ?? "")
  match result:
    Ok(resp):
      print("unexpected")
    Err(err):
      print("TLS:${err.code}:${err.message}")
"#;

    let mut outputs = Vec::new();
    for backend in ["ast", "native"] {
        let (tls_port, _cert_pem, tls_server) = spawn_handshake_only_https_server();
        let upstream_tls = format!("https://127.0.0.1:{tls_port}/tls");
        let output = run_temp_program(backend, program, &[("UPSTREAM_TLS", upstream_tls.as_str())]);
        assert!(
            output.status.success(),
            "{backend} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        tls_server
            .join()
            .expect("join scripted upstream tls server");
        outputs.push(String::from_utf8_lossy(&output.stdout).to_string());
    }

    assert_eq!(
        normalize_tls_output_port(&outputs[0]),
        normalize_tls_output_port(&outputs[1])
    );
    assert!(
        outputs[0].starts_with("TLS:tls_error:get https://127.0.0.1:"),
        "stdout: {}",
        outputs[0]
    );
    assert!(
        outputs[0].contains("TLS handshake failed:"),
        "stdout: {}",
        outputs[0]
    );
}

#[test]
fn parity_http_client_reserved_header_rejection() {
    let program = r#"
requires network

app "demo":
  let result = http.get("http://127.0.0.1:1/blocked", {"Host": "evil"}, 1000)
  match result:
    Ok(resp):
      print("unexpected")
    Err(err):
      print("${err.code}:${err.message}")
"#;

    let ast = run_temp_program("ast", program, &[]);
    let native = run_temp_program("native", program, &[]);
    assert!(
        ast.status.success(),
        "ast stderr: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native stderr: {}",
        String::from_utf8_lossy(&native.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        String::from_utf8_lossy(&native.stdout)
    );
    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        "invalid_request:http.* manages header host automatically\n"
    );
}

#[test]
fn parity_http_client_timeout_diagnostics_match_across_backends() {
    if skip_if_loopback_unavailable("parity_http_client_timeout_diagnostics_match_across_backends")
    {
        return;
    }
    let program = r#"
requires network

app "demo":
  let result = http.get(env("UPSTREAM_SLOW") ?? "", {}, 50)
  match result:
    Ok(resp):
      print("unexpected")
    Err(err):
      print("TIMEOUT:${err.code}:${err.message}")
"#;

    let mut outputs = Vec::new();
    for backend in ["ast", "native"] {
        let (slow_port, slow_server) = spawn_delayed_http_server(DelayedHttpExchange {
            request_line: "GET /slow HTTP/1.1".to_string(),
            request_contains: Vec::new(),
            response: "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nslow".to_string(),
            delay: Duration::from_millis(150),
        });
        let upstream_slow = format!("http://127.0.0.1:{slow_port}/slow");
        let output = run_temp_program(
            backend,
            program,
            &[("UPSTREAM_SLOW", upstream_slow.as_str())],
        );
        assert!(
            output.status.success(),
            "{backend} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        slow_server.join().expect("join slow upstream server");
        outputs.push(String::from_utf8_lossy(&output.stdout).to_string());
    }

    assert_eq!(
        normalize_http_client_loopback_port(&outputs[0]),
        normalize_http_client_loopback_port(&outputs[1])
    );
    assert!(
        outputs[0].contains("TIMEOUT:timeout:"),
        "stdout: {}",
        outputs[0]
    );
    assert!(
        outputs[0].contains("timed out during read after 50ms"),
        "stdout: {}",
        outputs[0]
    );
}

#[test]
fn parity_http_users_get_not_found() {
    if skip_if_loopback_unavailable("parity_http_users_get_not_found") {
        return;
    }
    let ast = run_http_example("ast", |port| {
        format!("GET /api/users/42 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")
    });
    let native = run_http_example("native", |port| {
        format!("GET /api/users/42 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")
    });
    assert_eq!(ast, native);
}

#[test]
fn parity_http_users_post_ok() {
    if skip_if_loopback_unavailable("parity_http_users_post_ok") {
        return;
    }
    let body = r#"{"id":"u1","email":"ada@example.com","name":"Ada"}"#;
    let ast = run_http_example("ast", |port| {
        format!(
            "POST /api/users HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        )
    });
    let native = run_http_example("native", |port| {
        format!(
            "POST /api/users HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        )
    });
    assert_eq!(ast, native);
}

#[test]
fn parity_http_error_status_matrix() {
    if skip_if_loopback_unavailable("parity_http_error_status_matrix") {
        return;
    }
    for (case_name, return_ty, err_expr, expected_status, expected_code, expected_message) in [
        (
            "bad_request",
            "String!BadRequest",
            "BadRequest(message=\"bad request\")",
            400,
            "bad_request",
            Some("bad request"),
        ),
        (
            "unauthorized",
            "String!Unauthorized",
            "Unauthorized(message=\"unauthorized\")",
            401,
            "unauthorized",
            Some("unauthorized"),
        ),
        (
            "forbidden",
            "String!Forbidden",
            "Forbidden(message=\"forbidden\")",
            403,
            "forbidden",
            Some("forbidden"),
        ),
        (
            "conflict",
            "String!Conflict",
            "Conflict(message=\"conflict\")",
            409,
            "conflict",
            Some("conflict"),
        ),
        (
            "std_error_override",
            "String!Error",
            "Error(code=\"teapot\", message=\"brew\", status=418)",
            418,
            "teapot",
            Some("brew"),
        ),
        (
            "unknown_error",
            "String!CustomErr",
            "CustomErr(message=\"boom\")",
            500,
            "internal_error",
            Some("internal error"),
        ),
    ] {
        assert_http_error_status_case(
            case_name,
            return_ty,
            err_expr,
            expected_status,
            expected_code,
            expected_message,
        );
    }
}

fn assert_parity_stdout(name: &str, source: &str, envs: &[(&str, &str)], expected: &str) {
    for backend in ["ast", "native"] {
        let output = run_temp_program(backend, source, envs);
        assert!(
            output.status.success(),
            "{name} {backend} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected,
            "{name} {backend}"
        );
    }
}

#[test]
fn parity_loop_control_inside_match_and_if() {
    let program = r#"
fn pick(x: Int) -> Int:
  match x:
    3:
      return 30
    _:
      return x

app "p":
  var n = 0
  while n < 5:
    match n:
      3:
        break
      _:
        n = n + 1
  print(n)
  var m = 0
  while m < 5:
    if m == 2:
      break
    else:
      m = m + 1
  print(m)
  var i = 0
  var seen = 0
  while i < 5:
    i = i + 1
    match i:
      2:
        continue
      _:
        seen = seen + i
  print(seen)
  for v in [1, 2, 3]:
    match v:
      2:
        break
      _:
        print(v)
  print(pick(3))
  print(pick(1))
"#;
    assert_parity_stdout("loop_control", program, &[], "3\n2\n13\n1\n30\n1\n");
}

#[test]
fn parity_bang_propagates_err_to_caller() {
    let program = r#"
type LexError:
  message: String
  pos: Int

fn g(x: Int) -> Int!LexError:
  let o: Int? = null
  if x > 1:
    return o ?! LexError(message="big", pos=x)
  return x

fn mid(x: Int) -> Int!LexError:
  let v = g(x) ?!
  return v + 1

fn show(r: Int!LexError):
  match r:
    Ok(v) -> print("ok ${v}")
    Err(e) -> print("err ${e.message} @${e.pos}")

app "p":
  show(g(5))
  show(mid(5))
  show(mid(0))
  print(g(0))
  print(g(5))
"#;
    assert_parity_stdout(
        "bang_propagation",
        program,
        &[],
        "err big @5\nerr big @5\nok 1\nOk(0)\nErr(LexError(big))\n",
    );
}

#[test]
fn parity_bang_inside_transaction_rolls_back_before_caller_resumes() {
    let program = r#"
requires db

type E:
  message: String

fn fails_in_tx() -> Int!E:
  transaction:
    db.exec("insert into t (v) values (1)")
    let o: Int? = null
    o ?! E(message="boom")
  return 1

fn fails_without_tx() -> Int!E:
  let o: Int? = null
  return o ?! E(message="outer")

fn show(r: Int!E):
  match r:
    Ok(v) -> print("ok ${v}")
    Err(e) -> print("err ${e.message}")

app "p":
  db.exec("create table t (v int)")
  show(fails_in_tx())
  transaction:
    db.exec("insert into t (v) values (2)")
    show(fails_without_tx())
  let rows = db.query("select v from t order by v")
  for row in rows:
    print(row["v"])
"#;
    assert_parity_stdout(
        "bang_transaction",
        program,
        &[("FUSE_DB_URL", "sqlite::memory:")],
        "err boom\nerr outer\n2\n",
    );
}

/// Lists share storage between versions; no version may observe another's changes.
#[test]
fn parity_list_value_semantics() {
    let program = r#"
fn grow(xs: List<Int>) -> List<Int>:
  var ys = xs
  ys = ys + [0]
  return ys

app "p":
  var a = [1]
  a = a + [2]
  let b = a
  a = a + [3]
  var c = b
  c = c + [4]
  print(json.encode(a))
  print(json.encode(b))
  print(json.encode(c))
  print(json.encode(grow(a)))
  print(json.encode(grow(a)))
  print(json.encode(a))
  a = a + a
  print(json.encode(a))
  var d = [[1], [2]]
  let e = d
  d[0] = [9]
  d[1] = d[1] + [3]
  print(json.encode(d))
  print(json.encode(e))
  var f = [1, 2]
  for x in f:
    f = f + [x]
  print(json.encode(f))
"#;
    assert_parity_stdout(
        "list_value_semantics",
        program,
        &[],
        "[1,2,3]\n[1,2]\n[1,2,4]\n[1,2,3,0]\n[1,2,3,0]\n[1,2,3]\n[1,2,3,1,2,3]\n\
         [[9],[2,3]]\n[[1],[2]]\n[1,2,1,2]\n",
    );
}

#[test]
fn parity_list_index_past_older_version_is_out_of_bounds() {
    let program = r#"
app "p":
  var a = [1]
  let b = a
  a = a + [2]
  print(b[1])
"#;
    for backend in ["ast", "native"] {
        let output = run_temp_program(backend, program, &[]);
        assert!(!output.status.success(), "{backend} unexpectedly succeeded");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("index out of bounds"),
            "{backend}: {stderr}"
        );
    }
}

#[test]
fn parity_boxed_local_reassignment_writes_through() {
    let program = r#"
fn reassign_typed(s: String, items: List<Int>):
  var t = s
  t = t + "!"
  var xs = items
  xs = xs + [9]
  print(t)
  print(json.encode(xs))

app "p":
  var g = box [1]
  let h = g
  g = g + [2]
  print(json.encode(g))
  print(json.encode(h))

  var n = box 1
  let m = n
  n = n + 1
  print(m)
  n = 5
  print(m)
  n = box 7
  print(m)

  var x = 1
  x = box 2
  let y = x
  x = 3
  print(y)

  var last = box 0
  for i in [1, 2]:
    var fresh = box i
    if i == 1:
      last = fresh
    fresh = fresh + 10
  print(last)

  let s = box "a"
  let items = box [1]
  reassign_typed(s, items)
  print(s)
  print(json.encode(items))
"#;
    let ast = run_temp_program("ast", program, &[]);
    let native = run_temp_program("native", program, &[]);
    assert!(
        ast.status.success(),
        "ast: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native: {}",
        String::from_utf8_lossy(&native.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&native.stdout),
        String::from_utf8_lossy(&ast.stdout)
    );
    assert_eq!(
        String::from_utf8_lossy(&ast.stdout),
        "[1,2]\n[1,2]\n2\n5\n7\n3\n1\na!\n[1,9]\na!\n[1,9]\n"
    );
}

/// Operands whose type native code only knows at run time: struct fields and elements.
#[test]
fn parity_operators_on_field_and_element_operands() {
    let program = r#"
type T:
  n: Int
  f: Float
  b: Bool

fn show(t: T, xs: List<Int>, flags: List<Bool>):
  print("${t.n - 1} ${t.n * 2} ${t.n / 2} ${t.n % 2} ${-t.n}")
  print("${t.n < 3} ${t.n <= 3} ${t.n > xs[0]} ${xs[0] >= t.n}")
  print("${t.f * 2.0} ${t.f < 2.0}")
  print("${t.b and flags[0]} ${flags[1] or t.b} ${!t.b}")
  if flags[0]:
    print("flag")
  var i = 0
  while i < xs[1]:
    i = i + 1
  print(i)

app "p":
  show(T(n=3, f=1.5, b=true), [1, 2], [true, false])
"#;
    assert_parity_stdout(
        "dynamic_operators",
        program,
        &[],
        "2 6 1 1 -3\nfalse true true false\n3 true\ntrue true false\nflag\n2\n",
    );
}

#[test]
fn parity_and_or_short_circuit() {
    let program = r#"
fn noisy(label: String, v: Bool) -> Bool:
  print(label)
  return v

fn safe(n: Int) -> Bool:
  return n != 0 and 10 / n > 1

app "p":
  print(noisy("a", false) and noisy("b", true))
  print(noisy("c", true) and noisy("d", true))
  print(noisy("e", true) or noisy("f", true))
  print(noisy("g", false) or noisy("h", false))
  print(safe(0))
  print(safe(5))
  let xs = [1, 2]
  var i = 0
  var hits = 0
  while i < 4:
    if i < 2 and xs[i] > 0:
      hits = hits + 1
    i = i + 1
  print(hits)
"#;
    assert_parity_stdout(
        "and_or_short_circuit",
        program,
        &[],
        "a\nfalse\nc\nd\ntrue\ne\ntrue\ng\nh\nfalse\nfalse\ntrue\n2\n",
    );
}

#[test]
fn parity_int_arithmetic_wraps_and_division_edges() {
    let program = r#"
fn hi() -> Int:
  return 9223372036854775807

fn lo() -> Int:
  return 0 - 9223372036854775807 - 1

app "p":
  let xs = [9223372036854775807, 0 - 1, 0 - 7, 2]
  print(hi() + 1)
  print(hi() * 2)
  print(lo() - 1)
  print(-lo())
  print(lo() / (0 - 1))
  print(lo() % (0 - 1))
  print(xs[0] + 1)
  print(lo() / xs[1])
  print(lo() % xs[1])
  print((0 - 7) / 2)
  print((0 - 7) % 2)
  print(xs[2] / xs[3])
  print(xs[2] % xs[3])
"#;
    assert_parity_stdout(
        "int_arithmetic_wraps_and_division_edges",
        program,
        &[],
        "-9223372036854775808\n-2\n9223372036854775807\n-9223372036854775808\n\
         -9223372036854775808\n0\n-9223372036854775808\n-9223372036854775808\n0\n\
         -3\n-1\n-3\n-1\n",
    );
}

#[test]
fn parity_int_division_by_zero_is_a_runtime_error() {
    let cases = [
        ("static_div", "let z = 0\n  print(10 / z)"),
        ("static_mod", "let z = 0\n  print(10 % z)"),
        ("element_div", "let xs = [0]\n  print(10 / xs[0])"),
        ("element_mod", "let xs = [0]\n  print(10 % xs[0])"),
    ];
    for (name, body) in cases {
        let program = format!("app \"p\":\n  print(\"before\")\n  {body}\n  print(\"after\")\n");
        for backend in ["ast", "native"] {
            let output = run_temp_program(backend, &program, &[]);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(
                output.status.code(),
                Some(1),
                "{name} {backend}: expected a handled runtime error, got {:?}\n{stderr}",
                output.status
            );
            assert_eq!(stdout, "before\n", "{name} {backend}");
            assert!(
                stderr.contains("integer division by zero"),
                "{name} {backend}: {stderr}"
            );
        }
    }
}

#[test]
fn parity_user_enum_variants_named_none_and_some() {
    let program = r#"
enum Tok:
  None
  Some(Int)

fn show(t: Tok) -> String:
  match t:
    None -> "none"
    Some(n) -> "some ${n}"

app "p":
  print(show(Tok.None))
  print(show(Tok.Some(3)))
"#;
    assert_parity_stdout("user_none_some", program, &[], "none\nsome 3\n");
}

/// A program that declares `None`/`Some` variants can still match them on an optional value: the
/// value decides, on both backends (the native backend used to decide by name program-wide).
#[test]
fn parity_user_none_some_variants_alongside_optionals() {
    let program = r#"
enum Tok:
  None
  Some(Int)

enum Plain:
  A
  B

fn opt(x: Int?) -> String:
  match x:
    Some(v) -> "some ${v}"
    None -> "none"

fn opt_plain(x: Plain?) -> String:
  match x:
    Some(_) -> "has"
    None -> "empty"

fn tok(t: Tok) -> String:
  match t:
    Some(n) -> "tok some ${n}"
    None -> "tok none"

fn tok_opt(t: Tok?) -> String:
  match t:
    Some(_) -> "has"
    None -> "empty"

app "p":
  print(opt(5))
  print(opt(null))
  print(opt_plain(Plain.A))
  print(opt_plain(null))
  print(tok(Tok.Some(3)))
  print(tok(Tok.None))
  print(tok_opt(Tok.None))
  print(tok_opt(Tok.Some(1)))
  print(tok_opt(null))
"#;
    assert_parity_stdout(
        "user_none_some_optionals",
        program,
        &[],
        "some 5\nnone\nhas\nempty\ntok some 3\ntok none\nempty\nhas\nempty\n",
    );
}

/// Lists are values: extending one never changes another list that shares its storage, whether
/// it is held by a variable, a record field or a caller (F10).
#[test]
fn parity_list_appends_keep_value_semantics() {
    let program = r#"
type St:
  toks: List<Int>
  n: Int

fn extend(xs: List<Int>) -> List<Int>:
  return xs + [99]

app "p":
  let a = [1, 2]
  let b = a + [3]
  let c = a + [4]
  let d = b + [5]
  print("${a} ${b} ${c} ${d}")
  print("${extend(a)} ${extend(a)} ${a}")
  var st = St(toks=[1], n=0)
  let old = st
  st = St(toks=st.toks + [2], n=1)
  st.toks = st.toks + [3]
  let again = old.toks + [7]
  print("${old.toks} ${st.toks} ${again} ${list.len(st.toks)}")
  var xs = [1, 2, 3]
  let ys = xs
  xs[0] = 9
  xs = xs + [4]
  print("${xs} ${ys} ${ys + xs}")
  var big = []
  var i = 0
  while i < 100:
    big = big + [i]
    st = St(toks=st.toks + [i], n=i)
    i = i + 1
  print("${list.len(big)} ${list.len(st.toks)} ${st.toks[102]}")
"#;
    assert_parity_stdout(
        "list_append_value_semantics",
        program,
        &[],
        "[1, 2] [1, 2, 3] [1, 2, 4] [1, 2, 3, 5]\n[1, 2, 99] [1, 2, 99] [1, 2]\n[1] [1, 2, 3] [1, 7] 3\n[9, 2, 3, 4] [1, 2, 3] [1, 2, 3, 9, 2, 3, 4]\n100 103 99\n",
    );
}

/// Reading one entry of a map or list must not copy it (finding F13); the semantics are unchanged:
/// a missing key is `null`, `?[` tolerates `null`, and copies keep value semantics.
#[test]
fn parity_map_and_list_element_reads() {
    let program = r#"
type Holder:
  m: Map<String, Int>

fn lookup(m: Map<String, Int>, k: String) -> Int:
  return (m[k] ?? 0) - 1

fn count_missing(m: Map<String, Int>) -> Int:
  var n = 0
  for k in ["a", "zz", "b", "yy"]:
    if (m?[k] ?? 0) == 0:
      n = n + 1
  return n

app "p":
  var m: Map<String, Int> = {"a": 1, "b": 2}
  print("${m["a"]} ${m["b"]}")
  print("${json.encode(m["missing"])} ${json.encode(m?["missing"])}")
  let alias = m
  m["a"] = 10
  print("${alias["a"]} ${m["a"]}")
  print("${lookup(m, "b")} ${lookup(m, "none")} ${count_missing(m)}")
  let h = Holder(m=m)
  print("${h.m["a"]} ${json.encode(h.m?["q"])}")
  let nested = {"outer": {"inner": 5}}
  print("${nested["outer"]["inner"]} ${json.encode(nested["x"]?["y"])}")
  var xs = [1, 2, 3]
  let ys = xs
  xs[0] = 9
  print("${xs[0]} ${ys[0]} ${json.encode(xs?[7])} ${json.encode(xs?[0 - 1])}")
  let key = "b"
  print("${m[key]}")
  var boxed = box({"k": 3})
  print(boxed["k"])
  var none: Map<String, Int>? = null
  print(json.encode(none?["a"]))
"#;
    let expected = "1 2\nnull null\n1 10\n1 -1 2\n10 null\n5 null\n9 1 null null\n2\n3\nnull\n";
    for backend in ["ast", "native"] {
        let output = run_temp_program(backend, program, &[]);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected,
            "{backend}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    for (name, body, message) in [
        (
            "null_base",
            "var n: Map<String, Int>? = null\n  print(n[\"a\"])",
            "null access",
        ),
        (
            "list_oob",
            "let xs = [1]\n  print(xs[3])",
            "index out of bounds",
        ),
    ] {
        let program = format!("app \"p\":\n  {body}\n");
        for backend in ["ast", "native"] {
            let output = run_temp_program(backend, &program, &[]);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{name} {backend}: {stderr}");
            assert!(stderr.contains(message), "{name} {backend}: {stderr}");
        }
    }
}

/// A program run with CLI flags enters through `main`, not the app; configs must still be loaded
/// (the AST backend used to fail with `unknown config`).
#[test]
fn parity_configs_are_loaded_when_main_is_called_with_flags() {
    let program = r#"
config Limits:
  names: Map<String, Int> = {"a": 1, "b": 2}
  label: String = "cfg"

fn main(name: String = "a"):
  print("${Limits.label} ${Limits.names[name] ?? 0}")

app "p":
  main()
"#;
    let path = write_temp_program("config_with_flags", program);
    for backend in ["ast", "native"] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_fusec"))
            .args(["--run", "--backend", backend])
            .arg(&path)
            .args(["--", "--name=b"])
            .output()
            .expect("run fusec");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "cfg 2\n",
            "{backend}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// Building a record validates every field against its declared type. The native backend decides
/// the common cases without converting the field to a `Value`; whatever it cannot decide that
/// way, and every rejection, must behave as before (same error, same path).
#[test]
fn parity_struct_literal_validates_dynamic_fields() {
    let head = r#"
type H:
  xs: List<Int>
  m: Map<String, String>
  o: Int?
  name: String

fn show(label: String, h: H):
  print("${label} ${list.len(h.xs)}")

app "p":
  show("ok", H(xs=[1, 2], m={"a": "b"}, o=null, name="n"))
  show("dynamic ok", H(xs=json.decode("[1,2,3]"), m={}, o=5, name="n"))
"#;
    let cases = [
        ("none", "", None),
        (
            "list_item",
            "  show(\"bad\", H(xs=json.decode(\"[1,\\\"a\\\"]\"), m={}, o=null, name=\"n\"))\n",
            Some(("type_mismatch", "H.xs[1]", "expected Int, got String")),
        ),
        (
            "map_value",
            "  show(\"bad\", H(xs=[1], m=json.decode(\"{\\\"a\\\": 1}\"), o=null, name=\"n\"))\n",
            Some(("type_mismatch", "H.m.a", "expected String, got Int")),
        ),
        (
            "optional",
            "  show(\"bad\", H(xs=[1], m={}, o=json.decode(\"\\\"x\\\"\"), name=\"n\"))\n",
            Some(("type_mismatch", "H.o", "expected Int, got String")),
        ),
    ];
    for (name, tail, expected) in cases {
        let program = format!("{head}{tail}");
        for backend in ["ast", "native"] {
            let output = run_temp_program(backend, &program, &[]);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stdout.starts_with("ok 2\ndynamic ok 3\n"),
                "{name} {backend}: {stdout}"
            );
            match expected {
                None => assert!(output.status.success(), "{name} {backend}: {stderr}"),
                Some((code, path, message)) => {
                    assert!(
                        !output.status.success(),
                        "{name} {backend} accepted a bad field"
                    );
                    for part in [code, path, message] {
                        assert!(
                            stderr.contains(part),
                            "{name} {backend}: {part} in {stderr}"
                        );
                    }
                }
            }
        }
    }
}

/// Operators on values whose type the native backend only learns at run time (decoded JSON)
/// are evaluated in place for Ints, Bools and plain strings; overflow wraps, string `+` joins,
/// and division by zero still fails. Both backends must agree with each other and with this
/// table.
#[test]
fn parity_dynamic_operators_on_scalars_and_strings() {
    let program = r####"fn dyn(text: String) -> Int:
  return json.decode(text)

fn dynb(text: String) -> Bool:
  return json.decode(text)

fn dyns(text: String) -> String:
  return json.decode(text)

app "ops":
  let big = dyn("9223372036854775807")
  let small = dyn("-9223372036854775808")
  let a = dyn("7")
  let b = dyn("3")
  print("${big + 1} ${small - 1} ${big * 2} ${a - b} ${a * b} ${a + b}")
  let seven = dyn("7")
  print("${a < b} ${a <= b} ${a > b} ${a >= b} ${a == b} ${a != b} ${a == seven}")
  let t = dynb("true")
  let f = dynb("false")
  let t2 = dynb("true")
  print("${t and f} ${t or f} ${!t} ${!f} ${t == f} ${t != f} ${t == t2}")
  let s = dyns("\"ab\"")
  let u = dyns("\"cd\"")
  let s2 = dyns("\"ab\"")
  let e = dyns("\"\"")
  print("${s + u} ${s == u} ${s != u} ${s == s2} ${s + e == s} ${s + 1} ${1 + s}")
  if a > b and !f:
    print("cond ok")
  let q = dyn("0")
  print("${a % b} ${a / b}")
  print("${a / q}")
"####;
    let expected = "-9223372036854775808 9223372036854775807 -2 4 21 10\nfalse false true true false true true\nfalse true false true false true true\nabcd false true true true ab1 1ab\ncond ok\n1 2\n";
    for backend in ["ast", "native"] {
        let output = run_temp_program(backend, program, &[]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stdout, expected, "{backend} stdout");
        assert!(
            stderr.contains("integer division by zero"),
            "{backend} stderr: {stderr}"
        );
        assert!(
            !output.status.success(),
            "{backend} should fail on division by zero"
        );
    }
}

#[test]
fn native_list_element_checks_match_ast_for_id_email_and_refined() {
    // 40 valid appends (past the validation memo threshold), then one element that must be
    // rejected at index 40 with the same error on both backends.
    let cases = [
        ("Id", "\"a${i}\"", "\"\""),
        ("Email", "\"u${i}@example.com\"", "\"nope\""),
        ("Int(0..100)", "i", "500"),
        (
            "String(1..8, regex(\"^[a-z0-9]+$\"))",
            "\"a${i}\"",
            "\"A!\"",
        ),
        ("String(predicate(not_blocked))", "\"a${i}\"", "\"blocked\""),
    ];
    for (ty, good, bad) in cases {
        let program = format!(
            "fn not_blocked(value: String) -> Bool:\n  return value != \"blocked\"\n\ntype St:\n  toks: List<{ty}>\n\napp \"p\":\n  var st = St(toks=[])\n  var i = 0\n  while i < 40:\n    st = St(toks=st.toks + [{good}])\n    i = i + 1\n  print(list.len(st.toks))\n  st = St(toks=st.toks + [{bad}])\n  print(\"unreachable\")\n"
        );
        let mut results = Vec::new();
        for backend in ["ast", "native"] {
            let output = run_temp_program(backend, &program, &[]);
            let stdout = String::from_utf8_lossy(&output.stdout).to_string();
            let stderr = normalize_error(&String::from_utf8_lossy(&output.stderr));
            assert_eq!(stdout, "40\n", "{ty} {backend} stdout");
            assert!(
                !output.status.success(),
                "{ty} {backend} should reject the element"
            );
            assert!(
                stderr.contains("toks[40]"),
                "{ty} {backend} stderr: {stderr}"
            );
            results.push(stderr);
        }
        assert_eq!(
            results[0], results[1],
            "{ty}: backends report different errors"
        );
    }
}

/// `Ok(e)` / `Err(e)` build `Result` values (RFC 0019); both backends agree on every position
/// where an expected type reaches the constructor.
#[test]
fn parity_result_constructors_build_values() {
    let program = r####"type LexError:
  message: String
  pos: Int

fn f(x: Int) -> Int!LexError:
  if x > 1:
    return Err(LexError(message="big", pos=x))
  return Ok(x)

fn plus_one(x: Int) -> Int!LexError:
  return Ok(x + 1)

fn show(r: Int!LexError):
  match r:
    Ok(v) -> print("ok ${v}")
    Err(e) -> print("err ${e.message} @${e.pos}")

fn count(rs: List<Int!LexError>) -> Int:
  var n = 0
  for r in rs:
    match r:
      Ok(v):
        n = n + v
      Err(e):
        n = n + 100
  return n

fn unwrap(x: Int) -> Int!LexError:
  let v = f(x)?!
  return Ok(v * 10)

app "p":
  let r: Int!LexError = Ok(1)
  show(r)
  show(f(5))
  show(f(0))
  show(plus_one(4))
  show(Err(LexError(message="arg", pos=9)))
  show(unwrap(1))
  show(unwrap(3))
  print(count([Ok(1), Err(LexError(message="l", pos=0)), Ok(2)]))
  let nested: Int!LexError!LexError = Ok(7)
  var slot: Int!LexError = Err(LexError(message="first", pos=1))
  show(slot)
  slot = Ok(2)
  show(slot)
"####;
    let expected =
        "ok 1\nerr big @5\nok 0\nok 5\nerr arg @9\nok 10\nerr big @3\n103\nerr first @1\nok 2\n";
    for backend in ["ast", "native"] {
        let output = run_temp_program(backend, program, &[]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{backend} failed: {stderr}");
        assert_eq!(stdout, expected, "{backend} stdout");
    }
}

#[test]
fn parity_result_constructor_err_reaches_app_entry() {
    let program = r####"type Boom:
  message: String

fn fail() -> Int!Boom:
  return Err(Boom(message="bad"))

app "p":
  print("start")
  let v = fail()?!
  print("unreachable ${v}")
"####;
    for backend in ["ast", "native"] {
        let output = run_temp_program(backend, program, &[]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stdout, "start\n", "{backend} stdout");
        assert!(
            stderr.contains("run error: Boom(bad)"),
            "{backend} stderr: {stderr}"
        );
        assert!(!output.status.success(), "{backend} should fail");
    }
}

#[test]
fn parity_result_constructor_user_declaration_shadows() {
    let program = r####"fn Ok(x: Int) -> Int:
  return x * 2

fn Err(x: Int) -> Int:
  return x * 3

app "p":
  print(Ok(4))
  print(Err(4))
"####;
    for backend in ["ast", "native"] {
        let output = run_temp_program(backend, program, &[]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{backend} failed: {stderr}");
        assert_eq!(stdout, "8\n12\n", "{backend} stdout");
    }
}

#[test]
fn parity_route_returning_err_constructor_matches_bang_form() {
    let service = |body: &str| {
        format!(
            r#"
requires network

import {{ Conflict }} from "std.Error"

config App:
  port: Int = 0

service Api at "":
  get "/case" -> String!Conflict:
    return {body}

app "demo":
  serve(App.port)
"#
        )
    };
    let ctor = service("Err(Conflict(message=\"taken\"))");
    let bang = service("null ?! Conflict(message=\"taken\")");
    let ctor_ast = run_http_program_request("ast", &ctor, "GET", "/case", None);
    let ctor_native = run_http_program_request("native", &ctor, "GET", "/case", None);
    let bang_ast = run_http_program_request("ast", &bang, "GET", "/case", None);
    assert_eq!(ctor_ast, ctor_native);
    assert_eq!(ctor_ast, bang_ast);
    assert_eq!(ctor_ast.0, 409, "body={}", ctor_ast.1);
}

/// A function's value is its last statement's value; native must return it like AST does.
#[test]
fn parity_function_tail_expression_values() {
    let program = r####"type R:
  n: Int

fn plus(x: Int) -> Int:
  x + 1

fn pick(x: Int) -> Int:
  if x > 1:
    5
  else:
    6

fn doubled(x: Int) -> Int:
  let y = x
  y * 2

fn label(x: Int) -> String:
  "s${x}"

fn nothing():
  let z = 1

fn make(x: Int) -> R:
  R(n=x)

fn total(xs: List<Int>) -> Int:
  var t = 0
  for v in xs:
    t = t + v
  t

fn kind(n: Int) -> Int:
  match n:
    1 -> 10
    _ -> 20

fn wrapped(x: Int) -> Int!R:
  Ok(x + 1)

app "p":
  print(plus(4))
  print(pick(7))
  print(pick(0))
  print(doubled(4))
  print(label(3))
  print(nothing())
  print(make(2).n)
  print(total([1, 2, 3]))
  print(kind(1))
  print(kind(2))
  match wrapped(1):
    Ok(v) -> print("ok ${v}")
    Err(e) -> print("err")
"####;
    let expected = "5\n5\n6\n8\ns3\n()\n2\n6\n10\n20\nok 2\n";
    for backend in ["ast", "native"] {
        let output = run_temp_program(backend, program, &[]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{backend} failed: {stderr}");
        assert_eq!(stdout, expected, "{backend} stdout");
    }
}

/// A `while` loop may start a function body (its head is then the first instruction).
#[test]
fn parity_while_loop_at_function_start() {
    let program = r####"fn never(x: Int) -> Int:
  while false:
    print("never")
  x

fn countdown(n: Int) -> Int:
  while n > 0:
    print(n)
    n = n - 1
  return n

app "p":
  print(never(8))
  print(countdown(3))
"####;
    for backend in ["ast", "native"] {
        let output = run_temp_program(backend, program, &[]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{backend} failed: {stderr}");
        assert_eq!(stdout, "8\n3\n2\n1\n0\n", "{backend} stdout");
    }
}
