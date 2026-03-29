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

fn counts_by_status() -> List<Map<String, Int>>:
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

#[test]
fn count_without_group_by_returns_int_not_list() {
    // count() without group_by must return Int (scalar), not List.
    // Annotating -> List should produce a type mismatch.
    let src = r#"
requires db

fn total() -> List<Map<String, Int>>:
  return db.from("orders").count()
"#;
    let diags = analyze(src, "count_scalar_mismatch");
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| matches!(d.level, fusec::diag::Level::Error))
        .collect();
    assert!(
        !errors.is_empty(),
        "expected type mismatch for count() without group_by annotated as List, got none"
    );
}

#[test]
fn count_without_group_by_returns_scalar_int() {
    // count() without group_by annotated correctly as Int has no diagnostics.
    let src = r#"
requires db

fn total() -> Int:
  return db.from("orders").count()
"#;
    let diags = analyze(src, "count_scalar_int");
    assert!(diags.is_empty(), "expected no diagnostics, got: {diags:?}");
}

// ---------------------------------------------------------------------------
// Schema-based sum() validation
// ---------------------------------------------------------------------------

fn with_migration(body: &str) -> String {
    format!(
        r#"requires db

migration "setup":
  db.exec("create table if not exists orders (id integer primary key, status text not null, amount integer not null, price real not null)")

{body}"#
    )
}

#[test]
fn sum_on_integer_column_returns_int() {
    let src = with_migration(
        "fn total() -> Int:\n  return db.from(\"orders\").sum(\"amount\")\n",
    );
    let diags = analyze(&src, "sum_int_col");
    assert!(diags.is_empty(), "expected no diagnostics, got: {diags:?}");
}

#[test]
fn sum_on_real_column_returns_float() {
    let src = with_migration(
        "fn total() -> Float:\n  return db.from(\"orders\").sum(\"price\")\n",
    );
    let diags = analyze(&src, "sum_real_col");
    assert!(diags.is_empty(), "expected no diagnostics, got: {diags:?}");
}

#[test]
fn sum_on_text_column_emits_agg_type_mismatch() {
    let src = with_migration(
        "fn total() -> Int:\n  return db.from(\"orders\").sum(\"status\")\n",
    );
    let diags = analyze(&src, "sum_text_col");
    let codes: Vec<_> = diags.iter().filter_map(|d| d.code.as_deref()).collect();
    assert!(
        codes.contains(&"FUSE_AGG_TYPE_MISMATCH"),
        "expected FUSE_AGG_TYPE_MISMATCH for sum on text column, got: {diags:?}"
    );
}

#[test]
fn avg_on_text_column_emits_agg_type_mismatch() {
    let src = with_migration(
        "fn total() -> Float:\n  return db.from(\"orders\").avg(\"status\")\n",
    );
    let diags = analyze(&src, "avg_text_col");
    let codes: Vec<_> = diags.iter().filter_map(|d| d.code.as_deref()).collect();
    assert!(
        codes.contains(&"FUSE_AGG_TYPE_MISMATCH"),
        "expected FUSE_AGG_TYPE_MISMATCH for avg on text column, got: {diags:?}"
    );
}

#[test]
fn sum_on_unknown_column_no_schema_error() {
    // Column not in schema → conservative: no error (schema may be incomplete).
    let src = with_migration(
        "fn total() -> Int:\n  return db.from(\"orders\").sum(\"nonexistent\")\n",
    );
    let diags = analyze(&src, "sum_unknown_col");
    let schema_errors: Vec<_> = diags
        .iter()
        .filter(|d| d.code.as_deref() == Some("FUSE_AGG_TYPE_MISMATCH"))
        .collect();
    assert!(
        schema_errors.is_empty(),
        "expected no FUSE_AGG_TYPE_MISMATCH for unknown column, got: {diags:?}"
    );
}

// ---------------------------------------------------------------------------
// count_into<T>() typed grouped count projection
// ---------------------------------------------------------------------------

#[test]
fn count_into_with_valid_struct_has_no_diagnostics() {
    let src = r#"
requires db

type StatusCount:
  status: String
  count: Int

fn counts() -> List<StatusCount>:
  return db.from("orders").group_by(["status"]).count_into<StatusCount>()
"#;
    let diags = analyze(src, "count_into_valid");
    assert!(diags.is_empty(), "expected no diagnostics, got: {diags:?}");
}

#[test]
fn count_into_missing_count_field_emits_error() {
    let src = r#"
requires db

type StatusOnly:
  status: String

fn counts() -> List<StatusOnly>:
  return db.from("orders").group_by(["status"]).count_into<StatusOnly>()
"#;
    let diags = analyze(src, "count_into_missing_count");
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| matches!(d.level, fusec::diag::Level::Error))
        .collect();
    assert!(
        !errors.is_empty(),
        "expected error for count_into without count field, got: {diags:?}"
    );
}

#[test]
fn count_into_missing_group_by_field_emits_error() {
    // group_by has "status" but struct omits it — should error.
    let src = r#"
requires db

type CountOnly:
  count: Int

fn counts() -> List<CountOnly>:
  return db.from("orders").group_by(["status"]).count_into<CountOnly>()
"#;
    let diags = analyze(src, "count_into_missing_group_field");
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| matches!(d.level, fusec::diag::Level::Error))
        .collect();
    assert!(
        !errors.is_empty(),
        "expected error for count_into missing group_by field in struct, got: {diags:?}"
    );
}

#[test]
fn count_into_without_group_by_emits_error() {
    let src = r#"
requires db

type StatusCount:
  status: String
  count: Int

fn counts() -> List<StatusCount>:
  return db.from("orders").count_into<StatusCount>()
"#;
    let diags = analyze(src, "count_into_no_group_by");
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| matches!(d.level, fusec::diag::Level::Error))
        .collect();
    assert!(
        !errors.is_empty(),
        "expected error for count_into without group_by, got: {diags:?}"
    );
}
