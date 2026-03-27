use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_project_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    dir.push(format!("fuse_db_agg_sema_{tag}_{nanos}"));
    dir
}

fn analyze(src: &str, tag: &str) -> Vec<fusec::diag::Diag> {
    let dir = temp_project_dir(tag);
    fs::create_dir_all(&dir).expect("create temp dir");
    let main_path = dir.join("main.fuse");
    fs::write(&main_path, src).expect("write source");
    let root_src = fs::read_to_string(&main_path).expect("read source");
    let (registry, load_diags) = fusec::load_program_with_modules(&main_path, &root_src);
    assert!(load_diags.is_empty(), "unexpected loader diags: {load_diags:?}");
    let (_analysis, sema_diags) = fusec::sema::analyze_registry(&registry);
    let _ = fs::remove_dir_all(&dir);
    sema_diags
}

#[test]
fn group_by_count_has_no_diagnostics() {
    let src = r#"
requires db

fn counts_by_status() -> List<Map<String, String>>:
  return db.from("orders").group_by(["status"]).count()
"#;
    let diags = analyze(src, "group_by_count");
    assert!(diags.is_empty(), "expected no diagnostics, got: {diags:?}");
}

#[test]
fn sum_has_no_diagnostics() {
    let src = r#"
requires db

fn total_amount() -> Int:
  return db.from("orders").sum("amount")
"#;
    let diags = analyze(src, "sum");
    assert!(diags.is_empty(), "expected no diagnostics, got: {diags:?}");
}

#[test]
fn avg_has_no_diagnostics() {
    let src = r#"
requires db

fn avg_amount() -> Float:
  return db.from("orders").avg("amount")
"#;
    let diags = analyze(src, "avg");
    assert!(diags.is_empty(), "expected no diagnostics, got: {diags:?}");
}

#[test]
fn chained_group_by_sum_has_no_diagnostics() {
    let src = r#"
requires db

fn sum_by_category() -> List<Map<String, String>>:
  return db.from("items").group_by(["category"]).sum("price")
"#;
    let diags = analyze(src, "group_by_sum");
    assert!(diags.is_empty(), "expected no diagnostics, got: {diags:?}");
}

#[test]
fn chained_group_by_avg_has_no_diagnostics() {
    let src = r#"
requires db

fn avg_by_category() -> List<Map<String, String>>:
  return db.from("items").group_by(["category"]).avg("price")
"#;
    let diags = analyze(src, "group_by_avg");
    assert!(diags.is_empty(), "expected no diagnostics, got: {diags:?}");
}
