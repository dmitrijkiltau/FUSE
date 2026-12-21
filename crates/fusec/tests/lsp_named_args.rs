//! Editor support for named call arguments (RFC 0021): signature help follows the name under
//! the cursor, and completion offers `name = ` for the parameters a call has not given.

use std::collections::BTreeMap;
use std::fs;

use fuse_rt::json::JsonValue;

#[path = "support/lsp.rs"]
mod lsp;
use lsp::{LspClient, path_to_uri, temp_project_dir, write_project_file};

const PRELUDE: &str = "type P:\n  x: Int\n\nfn rect(width: Int, height: Int = 1, label: String = \"r\") -> Int:\n  return width * height\n\nfn go() -> Int:\n";

/// Source with the cursor marked by `§` (removed), and the cursor's line and column.
fn with_cursor(body: &str) -> (String, usize, usize) {
    let src = format!("{PRELUDE}{body}\n  return 0\n");
    let idx = src.find('§').expect("cursor marker");
    let line = src[..idx].bytes().filter(|b| *b == b'\n').count();
    let line_start = src[..idx].rfind('\n').map_or(0, |pos| pos + 1);
    let col = src[line_start..idx].chars().count();
    (src.replace('§', ""), line, col)
}

fn params(uri: &str, line: usize, character: usize) -> JsonValue {
    let mut text_doc = BTreeMap::new();
    text_doc.insert("uri".to_string(), JsonValue::String(uri.to_string()));
    let mut pos = BTreeMap::new();
    pos.insert("line".to_string(), JsonValue::Number(line as f64));
    pos.insert("character".to_string(), JsonValue::Number(character as f64));
    let mut out = BTreeMap::new();
    out.insert("textDocument".to_string(), JsonValue::Object(text_doc));
    out.insert("position".to_string(), JsonValue::Object(pos));
    JsonValue::Object(out)
}

struct Session {
    dir: std::path::PathBuf,
    lsp: LspClient,
    uri: String,
}

impl Session {
    fn open(label: &str, src: &str) -> Self {
        let dir = temp_project_dir(label);
        write_project_file(&dir.join("fuse.toml"), "[package]\nentry = \"main.fuse\"\n");
        let path = dir.join("main.fuse");
        write_project_file(&path, src);
        let uri = path_to_uri(&path);
        let mut lsp = LspClient::spawn_with_root(&path_to_uri(&dir));
        lsp.open_document(&uri, src, 1);
        let _ = lsp.wait_diagnostics(&uri);
        Session { dir, lsp, uri }
    }

    fn labels(&mut self, line: usize, col: usize) -> Vec<String> {
        let result = self
            .lsp
            .request("textDocument/completion", params(&self.uri, line, col));
        let JsonValue::Object(root) = result else {
            return Vec::new();
        };
        let Some(JsonValue::Array(items)) = root.get("items") else {
            return Vec::new();
        };
        items
            .iter()
            .filter_map(|item| match item {
                JsonValue::Object(obj) => match obj.get("label") {
                    Some(JsonValue::String(label)) => Some(label.clone()),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    /// Active parameter label, or `None` when there is no signature help.
    fn active_parameter(&mut self, line: usize, col: usize) -> Option<String> {
        let result = self
            .lsp
            .request("textDocument/signatureHelp", params(&self.uri, line, col));
        let JsonValue::Object(root) = result else {
            return None;
        };
        let Some(JsonValue::Number(active)) = root.get("activeParameter") else {
            return None;
        };
        let Some(JsonValue::Array(signatures)) = root.get("signatures") else {
            return None;
        };
        let Some(JsonValue::Object(signature)) = signatures.first() else {
            return None;
        };
        let Some(JsonValue::Array(items)) = signature.get("parameters") else {
            return None;
        };
        match items.get(*active as usize) {
            Some(JsonValue::Object(param)) => match param.get("label") {
                Some(JsonValue::String(label)) => Some(label.clone()),
                _ => None,
            },
            _ => None,
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.lsp.shutdown();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn has(labels: &[String], wanted: &str) -> bool {
    labels.iter().any(|label| label == wanted)
}

#[test]
fn signature_help_follows_the_argument_name() {
    // `label` is the third parameter but written first: the name decides, not the position.
    let (src, line, col) = with_cursor("  let a = rect(label = \"q\", width = §9)");
    let mut session = Session::open("fuse_lsp_named_sig_name", &src);
    assert_eq!(
        session.active_parameter(line, col).as_deref(),
        Some("width: Int")
    );

    // A call written with names only is a struct literal to the parser; it is still a call.
    let (src, line, col) = with_cursor("  let a = rect(width = 2, height = §3)");
    let mut session = Session::open("fuse_lsp_named_sig_all", &src);
    assert_eq!(
        session.active_parameter(line, col).as_deref(),
        Some("height: Int")
    );

    // Positional arguments still go by position.
    let (src, line, col) = with_cursor("  let a = rect(2, §3)");
    let mut session = Session::open("fuse_lsp_named_sig_pos", &src);
    assert_eq!(
        session.active_parameter(line, col).as_deref(),
        Some("height: Int")
    );
}

#[test]
fn signature_help_for_a_type_literal_inside_a_call_uses_the_outer_call() {
    let (src, line, col) = with_cursor("  let a = rect(width = 1, label = str(P(x = §1)))");
    let mut session = Session::open("fuse_lsp_named_sig_nested", &src);
    // `P(x = 1)` is a type literal, so the enclosing `rect(...)` call answers (by name `label`).
    assert_eq!(
        session.active_parameter(line, col).as_deref(),
        Some("label: String")
    );
}

#[test]
fn completion_offers_parameters_not_yet_given() {
    // Nothing given yet: every parameter.
    let (src, line, col) = with_cursor("  let a = rect(§)");
    let mut session = Session::open("fuse_lsp_named_comp_empty", &src);
    let labels = session.labels(line, col);
    for want in ["width =", "height =", "label ="] {
        assert!(has(&labels, want), "missing {want}: {labels:?}");
    }

    // A positional argument fills `width`; a named one fills `height`.
    let (src, line, col) = with_cursor("  let a = rect(2, height = 3, §)");
    let mut session = Session::open("fuse_lsp_named_comp_given", &src);
    let labels = session.labels(line, col);
    assert!(has(&labels, "label ="), "{labels:?}");
    assert!(!has(&labels, "width ="), "{labels:?}");
    assert!(!has(&labels, "height ="), "{labels:?}");

    // While typing a name, and only the matching ones are kept.
    let (src, line, col) = with_cursor("  let a = rect(2, he§)");
    let mut session = Session::open("fuse_lsp_named_comp_prefix", &src);
    let labels = session.labels(line, col);
    assert!(has(&labels, "height ="), "{labels:?}");
    assert!(!has(&labels, "label ="), "{labels:?}");
}

#[test]
fn completion_does_not_offer_names_where_they_do_not_fit() {
    for (label, body) in [
        // The value of an argument.
        ("value", "  let a = rect(width = §)"),
        // A nested list is not an argument slot.
        ("list", "  let a = rect([1, §])"),
        // Builtins take positional arguments only.
        ("builtin", "  print(§)"),
        // A type literal names fields, which other completion handles.
        ("type", "  let a = P(§)"),
        // After the call.
        ("after", "  let a = rect(1)§"),
    ] {
        let (src, line, col) = with_cursor(body);
        let mut session = Session::open(&format!("fuse_lsp_named_comp_no_{label}"), &src);
        let labels = session.labels(line, col);
        let offered: Vec<_> = labels.iter().filter(|l| l.ends_with(" =")).collect();
        assert!(offered.is_empty(), "{label}: {offered:?}");
    }
}

#[test]
fn builtins_in_the_table_get_signature_help_and_name_completion() {
    // RFC 0023: `http.get`'s `timeout_ms` is the third parameter; the name decides.
    let (src, line, col) = with_cursor("  let a = http.get(\"u\", timeout_ms = §5)");
    let mut session = Session::open("fuse_lsp_builtin_sig_name", &src);
    assert_eq!(
        session.active_parameter(line, col).as_deref(),
        Some("timeout_ms: Int")
    );

    let (src, line, col) = with_cursor("  let a = http.get(\"u\", §)");
    let mut session = Session::open("fuse_lsp_builtin_comp", &src);
    let labels = session.labels(line, col);
    for want in ["headers =", "timeout_ms ="] {
        assert!(has(&labels, want), "missing {want}: {labels:?}");
    }
    assert!(!has(&labels, "url ="), "{labels:?}");

    let (src, line, col) = with_cursor("  let a = text.slice(\"hello\", cou§)");
    let mut session = Session::open("fuse_lsp_builtin_comp_prefix", &src);
    let labels = session.labels(line, col);
    assert!(has(&labels, "count ="), "{labels:?}");
    assert!(!has(&labels, "start ="), "{labels:?}");

    // Builtins outside the table stay positional.
    let (src, line, col) = with_cursor("  let a = db.exec(\"x\", §)");
    let mut session = Session::open("fuse_lsp_builtin_comp_db", &src);
    let labels = session.labels(line, col);
    assert!(
        labels.iter().all(|label| !label.ends_with(" =")),
        "{labels:?}"
    );
}

fn rename_result(session: &mut Session, line: usize, col: usize, new_name: &str) -> String {
    let JsonValue::Object(mut request) = params(&session.uri, line, col) else {
        unreachable!()
    };
    request.insert(
        "newName".to_string(),
        JsonValue::String(new_name.to_string()),
    );
    let result = session
        .lsp
        .request("textDocument/rename", JsonValue::Object(request));
    fuse_rt::json::encode(&result)
}

/// Number of `"newText":"<name>"` edits in a rename result.
fn edits_to(result: &str, name: &str) -> usize {
    result.matches(&format!("\"newText\":\"{name}\"")).count()
}

#[test]
fn renaming_a_variable_leaves_argument_names_alone() {
    // `width = width`: the first is the parameter's name, the second the variable.
    let (src, line, col) = with_cursor("  let §width = 5\n  let a = rect(width = width)");
    let mut session = Session::open("fuse_lsp_named_rename_var", &src);
    let result = rename_result(&mut session, line, col, "w");
    // The declaration and the value; not the argument name.
    assert_eq!(edits_to(&result, "w"), 2, "{result}");
}

#[test]
fn renaming_a_parameter_renames_the_names_at_call_sites() {
    let (src, _, _) = with_cursor(
        "  let a = rect(width = 2, height = 3)\n  let b = rect(4)\n  let c = rect(label = \"x\", width = 5)§",
    );
    // The cursor goes on the parameter's declaration.
    let idx = src.find("width: Int").unwrap();
    let line = src[..idx].bytes().filter(|b| *b == b'\n').count();
    let col = idx - src[..idx].rfind('\n').map_or(0, |pos| pos + 1);
    let mut session = Session::open("fuse_lsp_named_rename_param", &src);
    let result = rename_result(&mut session, line, col, "w");
    // The declaration, the use in the body, and the two call sites that name it.
    assert_eq!(edits_to(&result, "w"), 4, "{result}");
    // `height` and `label` are not touched.
    assert!(!result.contains("\"height\""), "{result}");
}

#[test]
fn renaming_a_parameter_reaches_calls_in_other_files() {
    let dir = temp_project_dir("fuse_lsp_named_rename_files");
    write_project_file(&dir.join("fuse.toml"), "[package]\nentry = \"main.fuse\"\n");
    let lib_src = "fn rect(width: Int, height: Int = 1) -> Int:\n  return width * height\n";
    let main_src = "import { rect } from \"./lib\"\nimport Lib from \"./lib\"\n\nfn go() -> Int:\n  let a = rect(width = 2, height = 3)\n  let b = Lib.rect(height = 2, width = 4)\n  return a + b\n";
    let lib_path = dir.join("lib.fuse");
    let main_path = dir.join("main.fuse");
    write_project_file(&lib_path, lib_src);
    write_project_file(&main_path, main_src);
    let (lib_uri, main_uri) = (path_to_uri(&lib_path), path_to_uri(&main_path));
    let mut lsp = LspClient::spawn_with_root(&path_to_uri(&dir));
    lsp.open_document(&lib_uri, lib_src, 1);
    lsp.open_document(&main_uri, main_src, 1);
    let _ = lsp.wait_diagnostics(&lib_uri);
    let _ = lsp.wait_diagnostics(&main_uri);

    let JsonValue::Object(mut request) = params(&lib_uri, 0, "fn rect(".len()) else {
        unreachable!()
    };
    request.insert("newName".to_string(), JsonValue::String("w".to_string()));
    let result =
        fuse_rt::json::encode(&lsp.request("textDocument/rename", JsonValue::Object(request)));
    // lib.fuse: declaration + body use; main.fuse: one name per call.
    assert_eq!(edits_to(&result, "w"), 4, "{result}");
    assert!(result.contains("main.fuse"), "{result}");

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

const METHOD_SRC: &str = "type P:\n  x: Int\n\ninterface Shape:\n  fn scale(k: Int) -> Int\n\nimpl Shape for P:\n  fn scale(k: Int) -> Int:\n    return self.x * k\n\nfn go() -> Int:\n  let p = P(x = 1)\n  return p.scale(k = 2) + p.scale(3)\n";

#[test]
fn renaming_a_method_parameter_renames_the_names_at_calls() {
    let idx = METHOD_SRC.find("scale(k: Int) -> Int:").unwrap() + "scale(".len();
    let line = METHOD_SRC[..idx].bytes().filter(|b| *b == b'\n').count();
    let col = idx - METHOD_SRC[..idx].rfind('\n').map_or(0, |pos| pos + 1);
    let mut session = Session::open("fuse_lsp_named_rename_method", METHOD_SRC);
    let result = rename_result(&mut session, line, col, "factor");
    // The declaration, its use in the body, and `p.scale(k = 2)`.
    assert_eq!(edits_to(&result, "factor"), 3, "{result}");
}

#[test]
fn renaming_a_method_parameter_leaves_calls_alone_when_the_name_is_ambiguous() {
    // A second type has a method of the same name, so a call by name could be either.
    let src = format!(
        "{METHOD_SRC}\ntype Q:\n  y: Int\n\nimpl Shape for Q:\n  fn scale(k: Int) -> Int:\n    return self.y + k\n"
    );
    let idx = src.find("scale(k: Int) -> Int:").unwrap() + "scale(".len();
    let line = src[..idx].bytes().filter(|b| *b == b'\n').count();
    let col = idx - src[..idx].rfind('\n').map_or(0, |pos| pos + 1);
    let mut session = Session::open("fuse_lsp_named_rename_method_dup", &src);
    let result = rename_result(&mut session, line, col, "factor");
    // Only the declaration and the body of this method.
    assert_eq!(edits_to(&result, "factor"), 2, "{result}");
}
