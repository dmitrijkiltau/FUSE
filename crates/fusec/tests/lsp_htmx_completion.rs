use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use fuse_rt::json::{self, JsonValue};

#[path = "support/lsp.rs"]
mod lsp;
use lsp::{LspClient, path_to_uri, temp_project_dir, write_project_file};

fn completion_params(uri: &str, line: usize, character: usize) -> JsonValue {
    let mut text_doc = BTreeMap::new();
    text_doc.insert("uri".to_string(), JsonValue::String(uri.to_string()));
    let mut pos = BTreeMap::new();
    pos.insert("line".to_string(), JsonValue::Number(line as f64));
    pos.insert("character".to_string(), JsonValue::Number(character as f64));
    let mut params = BTreeMap::new();
    params.insert("textDocument".to_string(), JsonValue::Object(text_doc));
    params.insert("position".to_string(), JsonValue::Object(pos));
    JsonValue::Object(params)
}

fn hover_params(uri: &str, line: usize, character: usize) -> JsonValue {
    let mut text_doc = BTreeMap::new();
    text_doc.insert("uri".to_string(), JsonValue::String(uri.to_string()));
    let mut pos = BTreeMap::new();
    pos.insert("line".to_string(), JsonValue::Number(line as f64));
    pos.insert("character".to_string(), JsonValue::Number(character as f64));
    let mut params = BTreeMap::new();
    params.insert("textDocument".to_string(), JsonValue::Object(text_doc));
    params.insert("position".to_string(), JsonValue::Object(pos));
    JsonValue::Object(params)
}

fn code_action_params(uri: &str, diagnostics: Vec<JsonValue>) -> JsonValue {
    let mut text_doc = BTreeMap::new();
    text_doc.insert("uri".to_string(), JsonValue::String(uri.to_string()));

    let mut range_start = BTreeMap::new();
    range_start.insert("line".to_string(), JsonValue::Number(0.0));
    range_start.insert("character".to_string(), JsonValue::Number(0.0));
    let mut range_end = BTreeMap::new();
    range_end.insert("line".to_string(), JsonValue::Number(120.0));
    range_end.insert("character".to_string(), JsonValue::Number(0.0));
    let mut range = BTreeMap::new();
    range.insert("start".to_string(), JsonValue::Object(range_start));
    range.insert("end".to_string(), JsonValue::Object(range_end));

    let mut context = BTreeMap::new();
    context.insert("diagnostics".to_string(), JsonValue::Array(diagnostics));

    let mut params = BTreeMap::new();
    params.insert("textDocument".to_string(), JsonValue::Object(text_doc));
    params.insert("range".to_string(), JsonValue::Object(range));
    params.insert("context".to_string(), JsonValue::Object(context));
    JsonValue::Object(params)
}

fn line_col_of(text: &str, needle: &str) -> (usize, usize) {
    let idx = text.find(needle).expect("needle not found in source");
    let line = text[..idx].bytes().filter(|b| *b == b'\n').count();
    let line_start = text[..idx].rfind('\n').map_or(0, |pos| pos + 1);
    let col = text[line_start..idx].chars().count();
    (line, col)
}

fn completion_labels(result: &JsonValue) -> Vec<String> {
    let JsonValue::Object(root) = result else {
        return Vec::new();
    };
    let JsonValue::Array(items) = root.get("items").unwrap_or(&JsonValue::Null) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            if let JsonValue::Object(obj) = item {
                if let Some(JsonValue::String(label)) = obj.get("label") {
                    return Some(label.clone());
                }
            }
            None
        })
        .collect()
}

fn has_completion(result: &JsonValue, label: &str) -> bool {
    completion_labels(result).iter().any(|l| l == label)
}

fn diag_code(diag: &JsonValue) -> Option<&str> {
    if let JsonValue::Object(obj) = diag {
        if let Some(JsonValue::String(code)) = obj.get("code") {
            return Some(code.as_str());
        }
    }
    None
}

fn action_titles(result: &JsonValue) -> Vec<String> {
    let JsonValue::Array(actions) = result else {
        return Vec::new();
    };
    actions
        .iter()
        .filter_map(|action| {
            if let JsonValue::Object(obj) = action {
                if let Some(JsonValue::String(title)) = obj.get("title") {
                    return Some(title.clone());
                }
            }
            None
        })
        .collect()
}

/// `Htmx.*` members appear in completion after `Htmx.`
#[test]
fn lsp_htmx_member_completion() {
    let dir = temp_project_dir("fuse_lsp_htmx_member");
    fs::create_dir_all(&dir).expect("create temp dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );

    let src = r#"import Htmx from "std:htmx"

service Api at "/api":
  requires network

  get "/ping" -> String:
    Htmx.
    return "ok"
"#;
    let path = dir.join("main.fuse");
    write_project_file(&path, src);
    let root_uri = path_to_uri(&dir);
    let uri = path_to_uri(&path);

    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&uri, src, 1);
    let _ = lsp.wait_diagnostics(&uri);

    // Cursor at the end of "    Htmx."
    let (line, col) = line_col_of(src, "Htmx.");
    let completion = lsp.request(
        "textDocument/completion",
        completion_params(&uri, line, col + 5), // past "Htmx."
    );

    assert!(
        has_completion(&completion, "trigger"),
        "expected Htmx.trigger in completions; got: {:?}",
        completion_labels(&completion)
    );
    assert!(
        has_completion(&completion, "redirect"),
        "expected Htmx.redirect in completions; got: {:?}",
        completion_labels(&completion)
    );
    assert!(
        has_completion(&completion, "is_request"),
        "expected Htmx.is_request in completions; got: {:?}",
        completion_labels(&completion)
    );
    assert!(
        has_completion(&completion, "refresh"),
        "expected Htmx.refresh in completions; got: {:?}",
        completion_labels(&completion)
    );

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

/// `form` keyword appears as a keyword completion at route declaration level.
#[test]
fn lsp_form_keyword_completion() {
    let dir = temp_project_dir("fuse_lsp_form_keyword");
    fs::create_dir_all(&dir).expect("create temp dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );

    let src = r#"type LoginForm:
  username: String
  password: String

service Auth at "/auth":
  post "/login" fo -> String:
    return "ok"
"#;
    let path = dir.join("main.fuse");
    write_project_file(&path, src);
    let root_uri = path_to_uri(&dir);
    let uri = path_to_uri(&path);

    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&uri, src, 1);
    let _ = lsp.wait_diagnostics(&uri);

    let (line, col) = line_col_of(src, "fo");
    let completion = lsp.request(
        "textDocument/completion",
        completion_params(&uri, line, col + 2),
    );

    assert!(
        has_completion(&completion, "form"),
        "expected `form` keyword in completions; got: {:?}",
        completion_labels(&completion)
    );

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

/// Type names appear in completion after `form ` in a route declaration.
#[test]
fn lsp_form_type_completion() {
    let dir = temp_project_dir("fuse_lsp_form_type");
    fs::create_dir_all(&dir).expect("create temp dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );

    let src = r#"type LoginForm:
  username: String
  password: String

service Auth at "/auth":
  post "/login" form Lo -> String:
    return "ok"
"#;
    let path = dir.join("main.fuse");
    write_project_file(&path, src);
    let root_uri = path_to_uri(&dir);
    let uri = path_to_uri(&path);

    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&uri, src, 1);
    let _ = lsp.wait_diagnostics(&uri);

    let (line, col) = line_col_of(src, "form Lo");
    let completion = lsp.request(
        "textDocument/completion",
        completion_params(&uri, line, col + 7), // end of "form Lo"
    );

    assert!(
        has_completion(&completion, "LoginForm"),
        "expected LoginForm in form-type completions; got: {:?}",
        completion_labels(&completion)
    );

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

/// FUSE_FORM_BODY_CONFLICT diagnostic is published and quick fixes are offered.
#[test]
fn lsp_form_body_conflict_quick_fix() {
    let dir = temp_project_dir("fuse_lsp_form_body_conflict");
    fs::create_dir_all(&dir).expect("create temp dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );

    let src = r#"type Payload:
  value: String

service Api at "/api":
  post "/data" body Payload form Payload -> String:
    return "ok"
"#;
    let path = dir.join("main.fuse");
    write_project_file(&path, src);
    let root_uri = path_to_uri(&dir);
    let uri = path_to_uri(&path);

    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&uri, src, 1);
    let diags = lsp.wait_diagnostics(&uri);

    let conflict_diag = diags
        .iter()
        .find(|d| diag_code(d) == Some("FUSE_FORM_BODY_CONFLICT"))
        .cloned();
    assert!(
        conflict_diag.is_some(),
        "expected FUSE_FORM_BODY_CONFLICT diagnostic; got: {:?}",
        diags
    );
    let conflict_diag = conflict_diag.unwrap();

    let actions = lsp.request(
        "textDocument/codeAction",
        code_action_params(&uri, vec![conflict_diag]),
    );
    let titles = action_titles(&actions);

    assert!(
        titles.iter().any(|t| t.contains("form")),
        "expected a quick fix to remove `form`; got: {:?}",
        titles
    );
    assert!(
        titles.iter().any(|t| t.contains("body")),
        "expected a quick fix to remove `body`; got: {:?}",
        titles
    );

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

/// `@no_openapi` appears in annotation completions after `@`.
#[test]
fn lsp_no_openapi_annotation_completion() {
    let dir = temp_project_dir("fuse_lsp_no_openapi_ann");
    fs::create_dir_all(&dir).expect("create temp dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );

    let src = r#"service Api at "/api":
  @no_op
  get "/ping" -> String:
    return "ok"
"#;
    let path = dir.join("main.fuse");
    write_project_file(&path, src);
    let root_uri = path_to_uri(&dir);
    let uri = path_to_uri(&path);

    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&uri, src, 1);
    let _ = lsp.wait_diagnostics(&uri);

    // Cursor at end of "@no_op" — prefix "no_op", preceded by "@"
    let (line, col) = line_col_of(src, "@no_op");
    let completion = lsp.request(
        "textDocument/completion",
        completion_params(&uri, line, col + 6),
    );

    assert!(
        has_completion(&completion, "no_openapi"),
        "expected `no_openapi` annotation in completions; got: {:?}",
        completion_labels(&completion)
    );

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

/// `hx_*` attribute completions appear when cursor is in an HTML context.
#[test]
fn lsp_hx_attr_completion_in_html_context() {
    let dir = temp_project_dir("fuse_lsp_hx_attr");
    fs::create_dir_all(&dir).expect("create temp dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );

    let src = r#"app Demo at "/":
  get "/" -> Html:
    return div(hx_g
    )
"#;
    let path = dir.join("main.fuse");
    write_project_file(&path, src);
    let root_uri = path_to_uri(&dir);
    let uri = path_to_uri(&path);

    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&uri, src, 1);
    let _ = lsp.wait_diagnostics(&uri);

    let (line, col) = line_col_of(src, "hx_g");
    let completion = lsp.request(
        "textDocument/completion",
        completion_params(&uri, line, col + 4),
    );

    assert!(
        has_completion(&completion, "hx_get"),
        "expected hx_get in HTML attr completions; got: {:?}",
        completion_labels(&completion)
    );

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

/// FUSE_HTMX_WRONG_CONTEXT is published when Htmx directives are used outside
/// a `requires network` route.
#[test]
fn lsp_htmx_wrong_context_diagnostic() {
    let dir = temp_project_dir("fuse_lsp_htmx_ctx");
    fs::create_dir_all(&dir).expect("create temp dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );

    let src = r#"import Htmx from "std:htmx"

fn standalone():
  Htmx.refresh()
"#;
    let path = dir.join("main.fuse");
    write_project_file(&path, src);
    let root_uri = path_to_uri(&dir);
    let uri = path_to_uri(&path);

    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&uri, src, 1);
    let diags = lsp.wait_diagnostics(&uri);

    assert!(
        diags
            .iter()
            .any(|d| diag_code(d) == Some("FUSE_HTMX_WRONG_CONTEXT")),
        "expected FUSE_HTMX_WRONG_CONTEXT diagnostic; got: {:?}",
        diags
    );

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

/// FUSE_ANNOTATION_WRONG_CONTEXT is published when `@no_openapi` is used on a
/// non-route statement.
#[test]
fn lsp_annotation_wrong_context_diagnostic() {
    let dir = temp_project_dir("fuse_lsp_ann_ctx");
    fs::create_dir_all(&dir).expect("create temp dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );

    let src = r#"fn helper():
  @no_openapi
  let x = 1
"#;
    let path = dir.join("main.fuse");
    write_project_file(&path, src);
    let root_uri = path_to_uri(&dir);
    let uri = path_to_uri(&path);

    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&uri, src, 1);
    let diags = lsp.wait_diagnostics(&uri);

    assert!(
        diags
            .iter()
            .any(|d| diag_code(d) == Some("FUSE_ANNOTATION_WRONG_CONTEXT")),
        "expected FUSE_ANNOTATION_WRONG_CONTEXT diagnostic; got: {:?}",
        diags
    );

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

/// Hover on `form` inside a route body shows the bound type name.
#[test]
fn lsp_form_param_hover() {
    let dir = temp_project_dir("fuse_lsp_form_hover");
    fs::create_dir_all(&dir).expect("create temp dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );

    let src = r#"type ContactForm:
  name: String
  email: String

service Api at "/api":
  post "/contact" form ContactForm -> String:
    let _ = form
    return "ok"
"#;
    let path = dir.join("main.fuse");
    write_project_file(&path, src);
    let root_uri = path_to_uri(&dir);
    let uri = path_to_uri(&path);

    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&uri, src, 1);
    let diags = lsp.wait_diagnostics(&uri);
    assert!(diags.is_empty(), "unexpected diagnostics: {:?}", diags);

    // Hover on the `form` keyword in the route declaration
    let (line, col) = line_col_of(src, "form ContactForm");
    let hover = lsp.request("textDocument/hover", hover_params(&uri, line, col + 2));

    let hover_text = json::encode(&hover);
    assert!(
        hover_text.contains("ContactForm") || hover_text.contains("form"),
        "expected hover to mention ContactForm or form; got: {hover_text}"
    );

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

/// `I18n.*` members appear in completion after `I18n.` (RFC 0020).
#[test]
fn lsp_i18n_member_completion() {
    let dir = temp_project_dir("fuse_lsp_i18n_member");
    fs::create_dir_all(&dir).expect("create temp dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\n\n[i18n]\ndefault = \"en\"\nlocales = [\"en\", \"de\"]\n",
    );

    let src = r#"import I18n from "std:i18n"

app "demo":
  I18n.
  print("ok")
"#;
    let path = dir.join("main.fuse");
    write_project_file(&path, src);
    let root_uri = path_to_uri(&dir);
    let uri = path_to_uri(&path);

    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&uri, src, 1);
    let _ = lsp.wait_diagnostics(&uri);

    let (line, col) = line_col_of(src, "I18n.\n");
    let completion = lsp.request(
        "textDocument/completion",
        completion_params(&uri, line, col + 5),
    );
    for member in [
        "default",
        "parse",
        "tag",
        "negotiate",
        "from_request",
        "locales",
    ] {
        assert!(
            has_completion(&completion, member),
            "expected I18n.{member} in completions; got: {:?}",
            completion_labels(&completion)
        );
    }

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

/// Catalog functions appear after `App.` for `import App from "i18n:app"` (RFC 0020, stage 2).
#[test]
fn lsp_i18n_catalog_member_completion() {
    let dir = temp_project_dir("fuse_lsp_i18n_catalog");
    fs::create_dir_all(dir.join("i18n/app")).expect("create catalog dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\n\n[i18n]\ndefault = \"en\"\nlocales = [\"en\", \"de\"]\n\n[i18n.catalogs]\napp = \"i18n/app\"\n",
    );
    write_project_file(
        &dir.join("i18n/app/en.json"),
        r#"{"greeting": "Hello ${name}", "save": "Save"}"#,
    );
    write_project_file(
        &dir.join("i18n/app/de.json"),
        r#"{"greeting": "Hallo ${name}", "save": "Speichern"}"#,
    );

    let src = r#"import App from "i18n:app"

app "demo":
  App.
  print("ok")
"#;
    let path = dir.join("main.fuse");
    write_project_file(&path, src);
    let root_uri = path_to_uri(&dir);
    let uri = path_to_uri(&path);

    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&uri, src, 1);
    let _ = lsp.wait_diagnostics(&uri);

    let (line, col) = line_col_of(src, "App.\n");
    let completion = lsp.request(
        "textDocument/completion",
        completion_params(&uri, line, col + 4),
    );
    for member in ["greeting", "save"] {
        assert!(
            has_completion(&completion, member),
            "expected App.{member} in completions; got: {:?}",
            completion_labels(&completion)
        );
    }

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

/// A project with an `app` catalog in two locales, and a `main.fuse` using it.
fn catalog_project(label: &str, src: &str) -> (PathBuf, PathBuf) {
    let dir = temp_project_dir(label);
    fs::create_dir_all(dir.join("i18n/app")).expect("create catalog dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\n\n[i18n]\ndefault = \"en\"\nlocales = [\"en\", \"de\"]\n\n[i18n.catalogs]\napp = \"i18n/app\"\n",
    );
    write_project_file(
        &dir.join("i18n/app/en.json"),
        "{\n  \"save\": \"Say \\\"save\\\"\",\n  \"greeting\": \"Hello ${name}\",\n  \"inbox\": {\"one\": \"${count} message\", \"other\": \"${count} messages\"}\n}\n",
    );
    write_project_file(
        &dir.join("i18n/app/de.json"),
        "{\n  \"save\": \"Speichern\",\n  \"greeting\": \"Hallo ${name}\",\n  \"inbox\": {\"one\": \"${count} Nachricht\", \"other\": \"${count} Nachrichten\"}\n}\n",
    );
    let path = dir.join("main.fuse");
    write_project_file(&path, src);
    (dir, path)
}

const CATALOG_SRC: &str = "import I18n from \"std:i18n\"\nimport App from \"i18n:app\"\nimport { inbox } from \"i18n:app\"\n\napp \"demo\":\n  let l = I18n.default()\n  print(App.greeting(l, \"x\"))\n  print(inbox(l, 2))\n";

fn result_text(value: &JsonValue) -> String {
    format!("{value:?}")
}

#[test]
fn lsp_catalog_function_hover_shows_signature_and_every_locale() {
    let (dir, path) = catalog_project("fuse_lsp_i18n_hover", CATALOG_SRC);
    let uri = path_to_uri(&path);
    let mut lsp = LspClient::spawn_with_root(&path_to_uri(&dir));
    lsp.open_document(&uri, CATALOG_SRC, 1);
    let _ = lsp.wait_diagnostics(&uri);

    let (line, col) = line_col_of(CATALOG_SRC, "App.greeting(l");
    let hover = result_text(&lsp.request("textDocument/hover", hover_params(&uri, line, col + 6)));
    for expected in [
        "fn greeting(locale: I18n.Locale, name: String) -> String",
        "`en`: Hello ${name}",
        "`de`: Hallo ${name}",
    ] {
        assert!(hover.contains(expected), "missing {expected:?} in {hover}");
    }

    // A named import and a plural message hover the same way.
    let (line, col) = line_col_of(CATALOG_SRC, "inbox(l, 2)");
    let hover = result_text(&lsp.request("textDocument/hover", hover_params(&uri, line, col + 1)));
    for expected in [
        "fn inbox(locale: I18n.Locale, count: Int) -> String",
        "one: ${count} message | other: ${count} messages",
        "one: ${count} Nachricht",
    ] {
        assert!(hover.contains(expected), "missing {expected:?} in {hover}");
    }

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn lsp_catalog_function_definition_is_the_key_in_the_default_locale_file() {
    let (dir, path) = catalog_project("fuse_lsp_i18n_definition", CATALOG_SRC);
    let uri = path_to_uri(&path);
    let mut lsp = LspClient::spawn_with_root(&path_to_uri(&dir));
    lsp.open_document(&uri, CATALOG_SRC, 1);
    let _ = lsp.wait_diagnostics(&uri);

    let (line, col) = line_col_of(CATALOG_SRC, "App.greeting(l");
    let found = result_text(&lsp.request(
        "textDocument/definition",
        completion_params(&uri, line, col + 6),
    ));
    assert!(found.contains("i18n/app/en.json"), "{found}");
    // `"greeting"` is on line 2 of en.json (line index 2), columns 2..12, quotes included.
    assert!(found.contains("Number(2.0)"), "{found}");
    assert!(found.contains("Number(12.0)"), "{found}");

    // Renaming a key would change one locale's file only, so it is refused.
    let mut params = match completion_params(&uri, line, col + 6) {
        JsonValue::Object(map) => map,
        _ => unreachable!(),
    };
    params.insert(
        "newName".to_string(),
        JsonValue::String("hello".to_string()),
    );
    let renamed = lsp.request("textDocument/rename", JsonValue::Object(params));
    assert!(matches!(renamed, JsonValue::Null), "{renamed:?}");

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

const STD_SRC: &str = "import I18n from \"std:i18n\"\nimport Htmx from \"std:htmx\"\n\nservice Web at \"/\":\n  get \"/\" -> String:\n    let l = I18n.parse(\"de\") ?? I18n.default()\n    Htmx.trigger(\"saved\")\n    return I18n.tag(l)\n";

#[test]
fn lsp_std_module_members_hover_and_jump_to_a_generated_file() {
    let (dir, path) = catalog_project("fuse_lsp_std_members", STD_SRC);
    let uri = path_to_uri(&path);
    let mut lsp = LspClient::spawn_with_root(&path_to_uri(&dir));
    lsp.open_document(&uri, STD_SRC, 1);
    let _ = lsp.wait_diagnostics(&uri);

    for (needle, offset, expected) in [
        (
            "I18n.parse(",
            6,
            vec![
                "fn parse(tag: String) -> Locale?",
                "Match `tag` against the configured locales",
            ],
        ),
        (
            "I18n.tag(l)",
            6,
            vec!["fn tag(l: Locale) -> String", "Canonical tag"],
        ),
        (
            "Htmx.trigger(",
            6,
            vec!["fn trigger(event: String)", "`HX-Trigger`"],
        ),
    ] {
        let (line, col) = line_col_of(STD_SRC, needle);
        let hover =
            result_text(&lsp.request("textDocument/hover", hover_params(&uri, line, col + offset)));
        for want in expected {
            assert!(
                hover.contains(want),
                "{needle}: missing {want:?} in {hover}"
            );
        }
        // The generated source is written under `.fuse-cache/std/`, so definition has a file.
        let found = result_text(&lsp.request(
            "textDocument/definition",
            completion_params(&uri, line, col + offset),
        ));
        assert!(found.contains(".fuse-cache/std/std-"), "{needle}: {found}");
        assert!(!found.contains("fuse-std"), "{needle}: {found}");
        let refs = result_text(&lsp.request(
            "textDocument/references",
            completion_params(&uri, line, col + offset),
        ));
        assert!(!refs.contains("fuse-std"), "{needle}: {refs}");
    }

    let generated = fs::read_to_string(dir.join(".fuse-cache/std/std-i18n.fuse")).unwrap();
    assert!(
        generated.contains("fn parse(tag: String) -> Locale?"),
        "{generated}"
    );
    // The import path itself opens the module file.
    let (line, col) = line_col_of(STD_SRC, "\"std:i18n\"");
    let found = result_text(&lsp.request(
        "textDocument/definition",
        completion_params(&uri, line, col + 3),
    ));
    assert!(found.contains(".fuse-cache/std/std-i18n.fuse"), "{found}");

    // Members of the generated modules do not show up as workspace symbols.
    let symbols = result_text(&lsp.request(
        "workspace/symbol",
        JsonValue::Object(BTreeMap::from([(
            "query".to_string(),
            JsonValue::String("negotiate".to_string()),
        )])),
    ));
    assert!(!symbols.contains("fuse-std"), "{symbols}");

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}
