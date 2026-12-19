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
    let col = text[line_start..idx].chars().count();
    (line, col)
}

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

#[test]
fn lsp_member_completion_supports_builtin_chains_and_alias_exports() {
    let dir = temp_project_dir("fuse_lsp_completion_member");
    fs::create_dir_all(&dir).expect("create temp dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );

    let util_src = r#"type Person:
  name: String

fn greet(user: Person) -> String:
  return user.name
"#;
    let main_src = r#"requires db

import util from "./util"

fn main():
  let _query = db.from("notes").se
  let _alias = util.gr
  print("ok")
"#;
    let util_path = dir.join("util.fuse");
    let main_path = dir.join("main.fuse");
    write_project_file(&util_path, util_src);
    write_project_file(&main_path, main_src);

    let root_uri = path_to_uri(&dir);
    let util_uri = path_to_uri(&util_path);
    let main_uri = path_to_uri(&main_path);

    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&util_uri, util_src, 1);
    lsp.open_document(&main_uri, main_src, 1);
    assert!(lsp.wait_diagnostics(&util_uri).is_empty());
    let _ = lsp.wait_diagnostics(&main_uri);

    let (db_line, db_col) = line_col_of(main_src, "db.from(\"notes\").se");
    let db_completion = lsp.request(
        "textDocument/completion",
        completion_params(&main_uri, db_line, db_col + "db.from(\"notes\").se".len()),
    );
    let db_text = json::encode(&db_completion);
    assert!(
        db_text.contains("\"label\":\"select\"") && db_text.contains("db builtin"),
        "expected db chain completion suggestions, got: {db_text}"
    );

    let (alias_line, alias_col) = line_col_of(main_src, "util.gr");
    let alias_completion = lsp.request(
        "textDocument/completion",
        completion_params(&main_uri, alias_line, alias_col + "util.gr".len()),
    );
    let alias_text = json::encode(&alias_completion);
    assert!(
        alias_text.contains("\"label\":\"greet\""),
        "expected alias export completion for greet, got: {alias_text}"
    );

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn lsp_member_completion_includes_http_builtin_methods() {
    let dir = temp_project_dir("fuse_lsp_completion_http");
    fs::create_dir_all(&dir).expect("create temp dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );

    let main_src = r#"requires network

fn main():
  let _ = http.
"#;
    let main_path = dir.join("main.fuse");
    write_project_file(&main_path, main_src);

    let root_uri = path_to_uri(&dir);
    let main_uri = path_to_uri(&main_path);

    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&main_uri, main_src, 1);
    let _ = lsp.wait_diagnostics(&main_uri);

    let (line, col) = line_col_of(main_src, "http.");
    let completion = lsp.request(
        "textDocument/completion",
        completion_params(&main_uri, line, col + "http.".len()),
    );
    let text = json::encode(&completion);
    assert!(
        text.contains("\"label\":\"get\""),
        "expected http.get completion, got: {text}"
    );
    assert!(
        text.contains("\"label\":\"post\""),
        "expected http.post completion, got: {text}"
    );
    assert!(
        text.contains("\"label\":\"request\""),
        "expected http.request completion, got: {text}"
    );

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn lsp_join_condition_string_offers_column_ref_completions() {
    // When the cursor is inside the 2nd or 3rd string arg of .join() / .left_join(),
    // completions should offer "table.column" references derived from migration schema,
    // not bare table names.
    let dir = temp_project_dir("fuse_lsp_completion_join_col");
    fs::create_dir_all(&dir).expect("create temp dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );

    // Test join condition column name completion.
    // Source has a migration that creates both tables, then a join query.
    // Cursor placed inside the second arg of .join() (the join condition string).
    let main_src = r#"requires db

migration "setup":
  db.exec("create table if not exists posts (id integer primary key, title text not null)")
  db.exec("create table if not exists users (id integer primary key, email text not null)")

fn get_posts() -> List<Map<String, String>>:
  return db.from("posts")
    .join("users", "
"#;
    let main_path = dir.join("main.fuse");
    write_project_file(&main_path, main_src);

    let root_uri = path_to_uri(&dir);
    let main_uri = path_to_uri(&main_path);

    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&main_uri, main_src, 1);
    let _ = lsp.wait_diagnostics(&main_uri);

    // Position cursor right after the opening `"` of the second join arg.
    let needle = r#".join("users", ""#;
    let (line, col) = line_col_of(main_src, needle);
    let completion = lsp.request(
        "textDocument/completion",
        completion_params(&main_uri, line, col + needle.len()),
    );
    let text = json::encode(&completion);

    // Should offer "table.column" references for join condition args.
    assert!(
        text.contains("posts.id") && text.contains("users.email"),
        "expected table.column column ref completions in join condition, got: {text}"
    );

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn lsp_member_completion_includes_tooling_builtins() {
    let dir = temp_project_dir("fuse_lsp_completion_tooling");
    fs::create_dir_all(&dir).expect("create temp dir");
    write_project_file(
        &dir.join("fuse.toml"),
        "[package]\nentry = \"main.fuse\"\napp = \"Demo\"\n",
    );

    let main_src = r#"requires fs

fn main():
  let _ = text.
  let _ = list.
  let _ = fs.
  let _ = process.
"#;
    let main_path = dir.join("main.fuse");
    write_project_file(&main_path, main_src);

    let root_uri = path_to_uri(&dir);
    let main_uri = path_to_uri(&main_path);

    let mut lsp = LspClient::spawn_with_root(&root_uri);
    lsp.open_document(&main_uri, main_src, 1);
    let _ = lsp.wait_diagnostics(&main_uri);

    for (receiver, members) in [
        (
            "text.",
            &["len", "byte_len", "chars", "slice", "to_int", "to_float"][..],
        ),
        ("list.", &["len"][..]),
        ("fs.", &["read", "write"][..]),
        ("process.", &["exit"][..]),
    ] {
        let (line, col) = line_col_of(main_src, receiver);
        let completion = lsp.request(
            "textDocument/completion",
            completion_params(&main_uri, line, col + receiver.len()),
        );
        let text = json::encode(&completion);
        for member in members {
            assert!(
                text.contains(&format!("\"label\":\"{member}\"")),
                "expected {receiver}{member} completion, got: {text}"
            );
        }
    }

    lsp.shutdown();
    let _ = fs::remove_dir_all(dir);
}
