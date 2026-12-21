//! Editor support for web asset imports (RFC 0024, stage 2): hover, member and import-path
//! completion, definition and rename.

use std::collections::BTreeMap;
use std::fs;

use fuse_rt::json::{self, JsonValue};

#[path = "support/lsp.rs"]
mod lsp;
use lsp::{LspClient, path_to_uri, temp_project_dir, write_project_file};

fn line_col_of(text: &str, needle: &str) -> (usize, usize) {
    let idx = text.find(needle).expect("needle");
    let line = text[..idx].bytes().filter(|b| *b == b'\n').count();
    let line_start = text[..idx].rfind('\n').map_or(0, |pos| pos + 1);
    (line, text[line_start..idx].chars().count())
}

fn position_params(uri: &str, line: usize, character: usize) -> BTreeMap<String, JsonValue> {
    let mut text_doc = BTreeMap::new();
    text_doc.insert("uri".to_string(), JsonValue::String(uri.to_string()));
    let mut pos = BTreeMap::new();
    pos.insert("line".to_string(), JsonValue::Number(line as f64));
    pos.insert("character".to_string(), JsonValue::Number(character as f64));
    let mut params = BTreeMap::new();
    params.insert("textDocument".to_string(), JsonValue::Object(text_doc));
    params.insert("position".to_string(), JsonValue::Object(pos));
    params
}

fn completion_labels(result: &JsonValue) -> Vec<String> {
    let JsonValue::Object(root) = result else {
        return Vec::new();
    };
    let Some(JsonValue::Array(items)) = root.get("items") else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match item {
            JsonValue::Object(map) => match map.get("label") {
                Some(JsonValue::String(label)) => Some(label.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

const MAIN_SRC: &str = r#"import Style from "./style.css"
import Logo from "./logo.svg"

fn page() -> Html:
  return html():
    head():
      link(rel="stylesheet" href=Style.url)
    body():
      div(): html.raw(Logo.text)
"#;

fn web_project(prefix: &str) -> (std::path::PathBuf, String, String) {
    let dir = temp_project_dir(prefix);
    fs::create_dir_all(&dir).expect("create temp dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );
    write_project_file(&dir.join("style.css"), "body { color: red; }\n");
    write_project_file(
        &dir.join("logo.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"/>\n",
    );
    write_project_file(&dir.join("helper.fuse"), "fn help() -> Int:\n  return 1\n");
    write_project_file(&dir.join("notes.txt"), "not importable\n");
    write_project_file(&dir.join("sub").join("deep.js"), "export {}\n");
    let main_path = dir.join("main.fuse");
    write_project_file(&main_path, MAIN_SRC);
    let main_uri = path_to_uri(&main_path);
    let root_uri = path_to_uri(&dir);
    (dir, root_uri, main_uri)
}

#[test]
fn lsp_hover_shows_web_asset_url_and_integrity() {
    let (dir, root_uri, main_uri) = web_project("fuse_lsp_web_asset_hover");
    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&main_uri, MAIN_SRC, 1);
    assert!(lsp.wait_diagnostics(&main_uri).is_empty());

    // On the import binding and on a use site.
    for (needle, offset) in [("Style from", 1), ("Style.url", 1), ("Logo.text", 1)] {
        let (line, col) = line_col_of(MAIN_SRC, needle);
        let hover = lsp.request(
            "textDocument/hover",
            JsonValue::Object(position_params(&main_uri, line, col + offset)),
        );
        let text = json::encode(&hover);
        assert!(
            text.contains("Asset") && text.contains("/_assets/") && text.contains("sha384-"),
            "hover on `{needle}` should describe the asset: {text}"
        );
    }
    let (line, col) = line_col_of(MAIN_SRC, "Logo.text");
    let hover = lsp.request(
        "textDocument/hover",
        JsonValue::Object(position_params(&main_uri, line, col + 1)),
    );
    assert!(
        json::encode(&hover).contains("image/svg+xml"),
        "svg hover names its content type"
    );

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn lsp_completes_web_asset_fields() {
    let (dir, root_uri, main_uri) = web_project("fuse_lsp_web_asset_fields");
    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&main_uri, MAIN_SRC, 1);
    assert!(lsp.wait_diagnostics(&main_uri).is_empty());

    let (line, col) = line_col_of(MAIN_SRC, "Style.url");
    let result = lsp.request(
        "textDocument/completion",
        JsonValue::Object(position_params(&main_uri, line, col + "Style.".len())),
    );
    let labels = completion_labels(&result);
    for field in ["url", "integrity", "text"] {
        assert!(
            labels.iter().any(|label| label == field),
            "`Style.` should offer `{field}`: {labels:?}"
        );
    }

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn lsp_completes_import_paths() {
    let (dir, root_uri, main_uri) = web_project("fuse_lsp_import_path_completion");
    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&main_uri, MAIN_SRC, 1);
    assert!(lsp.wait_diagnostics(&main_uri).is_empty());

    let complete = |lsp: &mut LspClient, version: u64, src: &str| {
        lsp.change_document(&main_uri, src, version);
        let (line, col) = line_col_of(src, "<cursor>");
        let src_without = src.replace("<cursor>", "");
        lsp.change_document(&main_uri, &src_without, version + 1);
        lsp.request(
            "textDocument/completion",
            JsonValue::Object(position_params(&main_uri, line, col)),
        )
    };

    let result = complete(&mut lsp, 2, "import X from \"./<cursor>\"\n");
    let labels = completion_labels(&result);
    for expected in ["style.css", "logo.svg", "helper", "sub/"] {
        assert!(
            labels.iter().any(|label| label == expected),
            "`./` should offer `{expected}`: {labels:?}"
        );
    }
    for unexpected in ["notes.txt", "main", "main.fuse", "fuse.toml"] {
        assert!(
            !labels.iter().any(|label| label == unexpected),
            "`./` should not offer `{unexpected}`: {labels:?}"
        );
    }
    let text = json::encode(&result);
    assert!(
        text.contains("\"textEdit\""),
        "path items replace the typed segment: {text}"
    );

    let filtered = completion_labels(&complete(&mut lsp, 4, "import X from \"./st<cursor>\"\n"));
    assert_eq!(filtered, vec!["style.css".to_string()]);

    let nested = completion_labels(&complete(&mut lsp, 6, "import X from \"./sub/<cursor>\"\n"));
    assert_eq!(nested, vec!["deep.js".to_string()]);

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn lsp_navigates_and_renames_web_asset_imports() {
    let (dir, root_uri, main_uri) = web_project("fuse_lsp_web_asset_rename");
    let css_uri = path_to_uri(&dir.join("style.css"));
    let svg_uri = path_to_uri(&dir.join("logo.svg"));
    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&main_uri, MAIN_SRC, 1);
    assert!(lsp.wait_diagnostics(&main_uri).is_empty());

    for (needle, uri) in [("\"./style.css\"", &css_uri), ("\"./logo.svg\"", &svg_uri)] {
        let (line, col) = line_col_of(MAIN_SRC, needle);
        let def = lsp.request(
            "textDocument/definition",
            JsonValue::Object(position_params(&main_uri, line, col + 2)),
        );
        assert!(
            json::encode(&def).contains(uri.as_str()),
            "{needle} should navigate to its file: {}",
            json::encode(&def)
        );
    }

    let (line, col) = line_col_of(MAIN_SRC, "Style.url");
    let mut params = position_params(&main_uri, line, col + 1);
    params.insert(
        "newName".to_string(),
        JsonValue::String("Sheet".to_string()),
    );
    let rename = lsp.request("textDocument/rename", JsonValue::Object(params));
    let text = json::encode(&rename);
    let JsonValue::Object(root) = &rename else {
        panic!("rename should return edits: {text}");
    };
    let Some(JsonValue::Object(changes)) = root.get("changes") else {
        panic!("rename should return a change map: {text}");
    };
    let Some(JsonValue::Array(edits)) = changes.get(&main_uri) else {
        panic!("rename should edit main.fuse: {text}");
    };
    assert_eq!(edits.len(), 2, "import binding and one use: {text}");

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}
