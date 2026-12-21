use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use fuse_rt::json;
use fusec::loader::ImportedAssetValue;

fn temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{nanos}"));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, text).expect("write file");
}

fn run_fusec(entry: &Path, backend: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_fusec"))
        .arg("--run")
        .arg("--backend")
        .arg(backend)
        .arg(entry)
        .output()
        .expect("run fusec")
}

#[test]
fn asset_imports_match_between_ast_and_native_backends() {
    let dir = temp_dir("fuse_asset_import_parity");
    let main_path = dir.join("main.fuse");
    write(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );
    write(&dir.join("README.md"), "# Policy\nline two\n");
    write(
        &dir.join("seed.json"),
        "{\"users\":[{\"id\":1,\"name\":\"Ada\"}],\"enabled\":true}",
    );
    let src = r#"
import Docs from "./README.md"
import Seed from "./seed.json"

config App:
  docs: String = Docs

fn render() -> String:
  return Docs

app "Demo":
  print(App.docs)
  print(render())
  print(json.encode(Seed))
"#;
    write(&main_path, src);

    let ast = run_fusec(&main_path, "ast");
    let native = run_fusec(&main_path, "native");
    assert!(
        ast.status.success(),
        "ast backend failed: {}",
        String::from_utf8_lossy(&ast.stderr)
    );
    assert!(
        native.status.success(),
        "native backend failed: {}",
        String::from_utf8_lossy(&native.stderr)
    );
    assert_eq!(
        ast.stdout, native.stdout,
        "asset imports should produce identical AST/native output"
    );
    let stdout = String::from_utf8_lossy(&ast.stdout);
    assert!(
        stdout.contains("# Policy"),
        "markdown import should be printed verbatim: {stdout}"
    );
    assert!(
        stdout.contains("{\"enabled\":true,\"users\":[{\"id\":1,\"name\":\"Ada\"}]}"),
        "json import should decode once and re-encode deterministically: {stdout}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn loader_supports_root_and_dep_asset_imports() {
    let dir = temp_dir("fuse_asset_import_root_dep");
    let fixtures_root = dir.join("deps").join("fixtures");
    let main_path = dir.join("main.fuse");
    write(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );
    write(&dir.join("content").join("policy.md"), "root policy\n");
    write(
        &fixtures_root.join("auth").join("login.json"),
        "{\"token\":\"abc123\"}",
    );
    let src = r#"
import Policy from "root:content/policy.md"
import AuthFixture from "dep:Fixtures/auth/login.json"

fn main():
  print(Policy)
  print(json.encode(AuthFixture))
"#;
    let mut deps = HashMap::new();
    deps.insert("Fixtures".to_string(), fixtures_root.clone());

    let (registry, diags) = fusec::load_program_with_modules_and_deps(&main_path, src, &deps);
    assert!(
        diags.is_empty(),
        "unexpected loader diagnostics: {:?}",
        diags.iter().map(|diag| &diag.message).collect::<Vec<_>>()
    );
    let root = registry.root().expect("root module");
    let policy = root.import_assets.get("Policy").expect("Policy asset");
    let auth = root
        .import_assets
        .get("AuthFixture")
        .expect("AuthFixture asset");
    match &policy.value {
        ImportedAssetValue::Markdown(text) => assert_eq!(text, "root policy\n"),
        other => panic!("expected markdown asset, got {other:?}"),
    }
    match &auth.value {
        ImportedAssetValue::Json(value) => {
            assert_eq!(json::encode(value), "{\"token\":\"abc123\"}")
        }
        other => panic!("expected json asset, got {other:?}"),
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn loader_reports_missing_asset_files() {
    let dir = temp_dir("fuse_asset_import_missing");
    let main_path = dir.join("main.fuse");
    let src = r#"
import Docs from "./missing.md"

fn main():
  print(Docs)
"#;
    let (_registry, diags) = fusec::load_program_with_modules(&main_path, src);
    assert!(
        diags
            .iter()
            .any(|diag| diag.message.contains("missing asset file")),
        "expected missing asset diagnostic, got {:?}",
        diags.iter().map(|diag| &diag.message).collect::<Vec<_>>()
    );
    assert!(
        diags
            .iter()
            .any(|diag| diag.code.as_deref() == Some("FUSE_ASSET_MISSING")),
        "missing asset diagnostic should carry FUSE_ASSET_MISSING: {:?}",
        diags
            .iter()
            .map(|diag| (&diag.code, &diag.message))
            .collect::<Vec<_>>()
    );
    assert!(
        diags
            .iter()
            .any(|diag| diag.path.as_ref() == Some(&main_path)),
        "missing asset diagnostic should attach to importer path"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn loader_reports_invalid_json_asset_content() {
    let dir = temp_dir("fuse_asset_import_bad_json");
    let main_path = dir.join("main.fuse");
    let seed_path = dir.join("seed.json");
    write(&seed_path, "{\"users\":[}");
    let src = r#"
import Seed from "./seed.json"

fn main():
  print(json.encode(Seed))
"#;
    let (_registry, diags) = fusec::load_program_with_modules(&main_path, src);
    assert!(
        diags
            .iter()
            .any(|diag| diag.message.contains("invalid json")),
        "expected invalid json diagnostic, got {:?}",
        diags.iter().map(|diag| &diag.message).collect::<Vec<_>>()
    );
    assert!(
        diags
            .iter()
            .any(|diag| diag.code.as_deref() == Some("FUSE_ASSET_JSON_INVALID")),
        "invalid json diagnostic should carry FUSE_ASSET_JSON_INVALID: {:?}",
        diags
            .iter()
            .map(|diag| (&diag.code, &diag.message))
            .collect::<Vec<_>>()
    );
    assert!(
        diags.iter().any(|diag| {
            diag.path
                .as_ref()
                .is_some_and(|path| path.ends_with(seed_path.file_name().expect("seed.json")))
        }),
        "invalid json diagnostic should attach to asset path"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn loader_rejects_unsupported_asset_import_forms_and_extensions() {
    let dir = temp_dir("fuse_asset_import_rejections");
    let main_path = dir.join("main.fuse");
    write(&dir.join("data.json"), "{\"ok\":true}");
    write(&dir.join("notes.txt"), "plain text\n");

    let named_src = r#"
import { data } from "./data.json"

fn main():
  print(0)
"#;
    let (_registry, named_diags) = fusec::load_program_with_modules(&main_path, named_src);
    assert!(
        named_diags.iter().any(|diag| {
            diag.code.as_deref() == Some("FUSE_IMPORT_ASSET_FORM")
                && diag
                    .message
                    .contains("asset imports only support `import Name from \"path.ext\"`")
        }),
        "expected named asset import rejection, got {:?}",
        named_diags
            .iter()
            .map(|diag| &diag.message)
            .collect::<Vec<_>>()
    );

    let alias_src = r#"
import Data as Alias from "./data.json"

fn main():
  print(0)
"#;
    let (_registry, alias_diags) = fusec::load_program_with_modules(&main_path, alias_src);
    assert!(
        alias_diags.iter().any(|diag| {
            diag.code.as_deref() == Some("FUSE_IMPORT_ASSET_FORM")
                && diag
                    .message
                    .contains("asset imports only support `import Name from \"path.ext\"`")
        }),
        "expected alias asset import rejection, got {:?}",
        alias_diags
            .iter()
            .map(|diag| &diag.message)
            .collect::<Vec<_>>()
    );

    let ext_src = r#"
import Notes from "./notes.txt"

fn main():
  print(Notes)
"#;
    let (_registry, ext_diags) = fusec::load_program_with_modules(&main_path, ext_src);
    assert!(
        ext_diags.iter().any(|diag| {
            diag.code.as_deref() == Some("FUSE_IMPORT_UNSUPPORTED_EXTENSION")
                && diag.message.contains("unsupported import extension .txt")
        }),
        "expected unsupported extension diagnostic, got {:?}",
        ext_diags
            .iter()
            .map(|diag| &diag.message)
            .collect::<Vec<_>>()
    );

    let _ = fs::remove_dir_all(&dir);
}

// RFC 0024: web asset imports (`.css`, `.js`, `.mjs`, `.svg`).

const WEB_SRC: &str = r#"
import Style from "./style.css"
import App from "./app.mjs"
import Logo from "./logo.svg"

service Site at "/":
  get "/" -> Html:
    return html():
      head():
        link(rel="stylesheet" href=Style.url integrity=Style.integrity)
      body():
        div(): html.raw(Logo.text)
        script(src=App.url type="module")

app "Demo":
  print(Style.url)
  print(Style.integrity)
  print(App.url)
  print(Logo.url)
  print(Style.text)
  serve(PORT)
"#;

fn write_web_project(prefix: &str, port: u16) -> (PathBuf, PathBuf) {
    let dir = temp_dir(prefix);
    write(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );
    write(&dir.join("style.css"), "body { color: red; }\n");
    write(&dir.join("app.mjs"), "console.log(1);\n");
    write(
        &dir.join("logo.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>\n",
    );
    let main_path = dir.join("main.fuse");
    write(&main_path, &WEB_SRC.replace("PORT", &port.to_string()));
    (dir, main_path)
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.local_addr().expect("addr").port()
}

fn http(port: u16, request: &str) -> String {
    use std::io::{Read, Write};
    for _ in 0..100 {
        if let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .expect("timeout");
            stream.write_all(request.as_bytes()).expect("write");
            let mut out = String::new();
            let _ = stream.read_to_string(&mut out);
            return out;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("server did not start on port {port}");
}

fn get(port: u16, method: &str, path: &str) -> String {
    http(
        port,
        &format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"),
    )
}

#[test]
fn web_asset_imports_serve_identically_on_ast_and_native_backends() {
    let mut served = Vec::new();
    let mut printed = Vec::new();
    for backend in ["ast", "native"] {
        let port = free_port();
        let (dir, main_path) = write_web_project("fuse_web_asset_serve", port);
        let child = Command::new(env!("CARGO_BIN_EXE_fusec"))
            .arg("--run")
            .arg("--backend")
            .arg(backend)
            .arg(&main_path)
            .env("FUSE_MAX_REQUESTS", "7")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn fusec");

        let page = get(port, "GET", "/");
        let css_url = page
            .split("href=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("stylesheet url in page")
            .to_string();
        assert!(css_url.starts_with("/_assets/style.") && css_url.ends_with(".css"));
        assert!(
            page.contains("\r\n\r\n<!DOCTYPE html><html>"),
            "page: {page}"
        );
        assert!(page.contains("integrity=\"sha384-"), "page: {page}");
        assert!(page.contains("<svg xmlns"), "inline svg missing: {page}");

        let js_url = page
            .split("src=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("script url in page")
            .to_string();
        let css = get(port, "GET", &css_url);
        let js = get(port, "GET", &js_url);
        let head = get(port, "HEAD", &css_url);
        let stale = get(port, "GET", "/_assets/style.0000000000.css");
        let bare = get(port, "GET", "/_assets/style.css");
        let post = get(port, "POST", &css_url);

        assert!(css.starts_with("HTTP/1.1 200"), "css: {css}");
        assert!(css.contains("Content-Type: text/css; charset=utf-8"));
        assert!(css.contains("Cache-Control: public, max-age=31536000, immutable"));
        assert!(css.ends_with("body { color: red; }\n"));
        assert!(js.contains("Content-Type: text/javascript; charset=utf-8"));
        assert!(head.starts_with("HTTP/1.1 200") && head.ends_with("\r\n\r\n"));
        assert!(head.contains("Content-Length: 21"));
        assert!(stale.starts_with("HTTP/1.1 404"));
        assert!(bare.starts_with("HTTP/1.1 404"));
        assert!(!post.starts_with("HTTP/1.1 200"));

        let output = child.wait_with_output().expect("wait");
        assert!(
            output.status.success(),
            "{backend} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        // Request ids differ per run only by backend-independent counters; strip them.
        let strip = |text: &str| {
            text.lines()
                .filter(|line| !line.starts_with("X-Request-Id"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        served.push([css, js, head, stale, bare].map(|r| strip(&r)));
        printed.push(String::from_utf8_lossy(&output.stdout).to_string());
        let _ = fs::remove_dir_all(&dir);
    }
    assert_eq!(
        served[0], served[1],
        "served responses differ between backends"
    );
    assert_eq!(printed[0], printed[1], "printed asset values differ");
    assert!(printed[0].contains("/_assets/style."));
    assert!(printed[0].contains("sha384-"));
}

#[test]
fn web_asset_loader_values_are_content_addressed() {
    let (dir, main_path) = write_web_project("fuse_web_asset_loader", 0);
    let src = fs::read_to_string(&main_path).expect("read main");
    let (registry, diags) = fusec::load_program_with_modules(&main_path, &src);
    assert!(
        diags.is_empty(),
        "{:?}",
        diags.iter().map(|d| &d.message).collect::<Vec<_>>()
    );
    let root = registry.modules.get(&registry.root).expect("root module");
    let ImportedAssetValue::Web(style) = &root.import_assets["Style"].value else {
        panic!("Style is not a web asset");
    };
    assert_eq!(style.text, "body { color: red; }\n");
    assert!(style.url.starts_with("/_assets/style.") && style.url.ends_with(".css"));
    assert!(style.integrity.starts_with("sha384-"));
    let ImportedAssetValue::Web(logo) = &root.import_assets["Logo"].value else {
        panic!("Logo is not a web asset");
    };
    assert_eq!(logo.content_type, "image/svg+xml");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn web_asset_imports_report_missing_files_and_unknown_fields() {
    let dir = temp_dir("fuse_web_asset_errors");
    let main_path = dir.join("main.fuse");
    write(&dir.join("style.css"), "a{}\n");

    let missing = r#"
import Style from "./stlye.css"

fn main():
  print(Style.url)
"#;
    let (_registry, diags) = fusec::load_program_with_modules(&main_path, missing);
    assert!(
        diags
            .iter()
            .any(|diag| diag.code.as_deref() == Some("FUSE_ASSET_MISSING")),
        "expected missing asset diagnostic, got {:?}",
        diags.iter().map(|d| &d.message).collect::<Vec<_>>()
    );

    let src = r#"
import Style from "./style.css"

app "Demo":
  print(Style.nope)
"#;
    write(&main_path, src);
    let output = Command::new(env!("CARGO_BIN_EXE_fusec"))
        .arg("--check")
        .arg(&main_path)
        .output()
        .expect("run fusec --check");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unknown field nope on Asset"),
        "stderr: {stderr}"
    );
    let _ = fs::remove_dir_all(&dir);
}
