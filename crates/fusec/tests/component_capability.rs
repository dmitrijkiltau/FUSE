use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use fusec::diag::{Diag, Level};
use fusec::{parse_source, sema};

fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    dir.push(format!("fuse_comp_cap_{tag}_{nanos}"));
    dir
}

/// Analyze two files: ui.fuse (component module) and main.fuse (caller).
fn analyze_two_files(ui_src: &str, main_src: &str, tag: &str) -> Vec<Diag> {
    let dir = temp_dir(tag);
    fs::create_dir_all(&dir).expect("create temp dir");
    let ui_path = dir.join("ui.fuse");
    let main_path = dir.join("main.fuse");
    fs::write(&ui_path, ui_src).expect("write ui.fuse");
    fs::write(&main_path, main_src).expect("write main.fuse");
    let root_src = fs::read_to_string(&main_path).expect("read main.fuse");
    let (registry, load_diags) = fusec::load_program_with_modules(&main_path, &root_src);
    assert!(
        load_diags.is_empty(),
        "unexpected load diags: {load_diags:?}"
    );
    let (_analysis, sema_diags) = fusec::sema::analyze_registry(&registry);
    let _ = fs::remove_dir_all(&dir);
    sema_diags
}

fn analyze_raw(src: &str) -> Vec<Diag> {
    let (program, parse_diags) = parse_source(src);
    if !parse_diags.is_empty() {
        let mut out = String::new();
        for diag in parse_diags {
            out.push_str(&format!(
                "{:?}: {} ({}..{})\n",
                diag.level, diag.message, diag.span.start, diag.span.end
            ));
        }
        panic!("expected parse success, got diagnostics:\n{out}");
    }
    let (_analysis, diags) = sema::analyze_program(&program);
    diags
}

fn assert_no_diags(src: &str) {
    let diags = analyze_raw(src);
    assert!(diags.is_empty(), "expected no diagnostics, got {diags:?}");
}

// ---------------------------------------------------------------------------
// Components that declare capabilities via `requires`
// ---------------------------------------------------------------------------

#[test]
fn component_with_requires_db_declared_no_diagnostic() {
    // A component that uses db and declares `requires db` in its own module
    // should be valid when used inside an app/service that also has db.
    assert_no_diags(
        r#"
requires db

component UserList:
  let count = db.from("users").count()
  return div(): "users loaded"
"#,
    );
}

#[test]
fn component_without_db_calls_needs_no_capability() {
    assert_no_diags(
        r#"
component Greeting:
  return div(): "Hello, World!"
"#,
    );
}

#[test]
fn capability_required_component_used_in_capable_context() {
    // When a component that requires db is called from an app block that also
    // has db available, no capability or context diagnostic should fire.
    assert_no_diags(
        r#"
requires db

component DataTable:
  let count = db.from("items").count()
  return div(): "items loaded"

app "MyApp":
  let page = DataTable()
"#,
    );
}

// ---------------------------------------------------------------------------
// Component missing capability in same module
// ---------------------------------------------------------------------------

#[test]
fn component_using_db_without_requires_emits_capability_error() {
    // A component body that calls db without `requires db` at module level
    // must trigger the normal capability error (same enforcement as fn bodies).
    let diags = analyze_raw(
        r#"
component NoCapList:
  let count = db.from("users").count()
  return div(): "users loaded"
"#,
    );
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| matches!(d.level, Level::Error))
        .collect();
    assert!(
        !errors.is_empty(),
        "expected capability error when component uses db without requires, got none"
    );
}

// ---------------------------------------------------------------------------
// Cross-module component capability propagation
// ---------------------------------------------------------------------------

#[test]
fn cross_module_component_with_db_called_without_capability_emits_error() {
    // ui.fuse declares `requires db` and has a component that uses db.
    // main.fuse imports ui and calls the component WITHOUT declaring `requires db`.
    // Expected: FUSE_COMPONENT_CAPABILITY_MISSING on the call site in main.fuse.
    let ui_src = r#"
requires db

component UserList:
  let count = db.from("users").count()
  return div(): "users loaded"
"#;
    let main_src = r#"
import UI from "./ui.fuse"

app "MyApp":
  let page = UI.UserList()
"#;
    let diags = analyze_two_files(ui_src, main_src, "cross_missing");
    let codes: Vec<_> = diags.iter().filter_map(|d| d.code.as_deref()).collect();
    assert!(
        codes.contains(&"FUSE_COMPONENT_CAPABILITY_MISSING"),
        "expected FUSE_COMPONENT_CAPABILITY_MISSING, got: {diags:?}"
    );
}

#[test]
fn cross_module_component_with_db_called_with_capability_no_error() {
    // ui.fuse declares `requires db` and has a component that uses db.
    // main.fuse imports ui and calls the component WITH `requires db`.
    // Expected: no capability diagnostic.
    let ui_src = r#"
requires db

component UserList:
  let count = db.from("users").count()
  return div(): "users loaded"
"#;
    let main_src = r#"
requires db

import UI from "./ui.fuse"

app "MyApp":
  let page = UI.UserList()
"#;
    let diags = analyze_two_files(ui_src, main_src, "cross_capable");
    let cap_errors: Vec<_> = diags
        .iter()
        .filter(|d| {
            matches!(d.level, Level::Error)
                && d.code.as_deref() == Some("FUSE_COMPONENT_CAPABILITY_MISSING")
        })
        .collect();
    assert!(
        cap_errors.is_empty(),
        "expected no FUSE_COMPONENT_CAPABILITY_MISSING when caller has capability, got: {cap_errors:?}"
    );
}
