use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_project_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    dir.push(format!("fuse_db_join_sema_{tag}_{nanos}"));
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
fn join_on_valid_query_has_no_diagnostics() {
    let src = r#"
requires db

fn get_posts() -> List<Map<String, String>>:
  return db.from("posts")
    .join("users", "posts.user_id", "users.id")
    .select(["posts.id", "users.email"])
    .all()
"#;
    let diags = analyze(src, "join_valid");
    assert!(diags.is_empty(), "expected no diagnostics, got: {diags:?}");
}

#[test]
fn left_join_on_valid_query_has_no_diagnostics() {
    let src = r#"
requires db

fn get_posts() -> List<Map<String, String>>:
  return db.from("posts")
    .left_join("users", "posts.user_id", "users.id")
    .select(["posts.id", "users.email"])
    .all()
"#;
    let diags = analyze(src, "left_join_valid");
    assert!(diags.is_empty(), "expected no diagnostics, got: {diags:?}");
}

#[test]
fn join_without_requires_db_emits_capability_error() {
    // A join call without `requires db` must trigger the same capability error
    // as any other db.* call — the chain starts at db.from() which is already
    // capability-gated.
    let src = r#"
fn get_posts() -> List<Map<String, String>>:
  return db.from("posts")
    .join("users", "posts.user_id", "users.id")
    .all()
"#;
    let diags = analyze(src, "join_no_capability");
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| matches!(d.level, fusec::diag::Level::Error))
        .collect();
    assert!(
        !errors.is_empty(),
        "expected capability error for join without requires db, got none"
    );
}

#[test]
fn join_is_recognized_as_query_method() {
    // Ensures `join` and `left_join` are accepted in a query chain without
    // the type checker emitting "unknown method" or arity errors.
    let src = r#"
requires db

fn chained() -> List<Map<String, String>>:
  return db.from("a")
    .join("b", "a.id", "b.a_id")
    .left_join("c", "a.id", "c.a_id")
    .select(["a.id"])
    .all()
"#;
    let diags = analyze(src, "join_chained");
    assert!(diags.is_empty(), "expected no diagnostics, got: {diags:?}");
}

#[test]
fn right_join_emits_unsupported_type_error() {
    let src = r#"
requires db

fn get_posts() -> List<Map<String, String>>:
  return db.from("posts")
    .right_join("users", "posts.user_id", "users.id")
    .all()
"#;
    let diags = analyze(src, "right_join_unsupported");
    let codes: Vec<_> = diags
        .iter()
        .filter_map(|d| d.code.as_deref())
        .collect();
    assert!(
        codes.contains(&"FUSE_JOIN_UNSUPPORTED_TYPE"),
        "expected FUSE_JOIN_UNSUPPORTED_TYPE, got: {diags:?}"
    );
}

#[test]
fn cross_join_emits_unsupported_type_error() {
    let src = r#"
requires db

fn get_posts() -> List<Map<String, String>>:
  return db.from("posts")
    .cross_join("users", "posts.user_id", "users.id")
    .all()
"#;
    let diags = analyze(src, "cross_join_unsupported");
    let codes: Vec<_> = diags
        .iter()
        .filter_map(|d| d.code.as_deref())
        .collect();
    assert!(
        codes.contains(&"FUSE_JOIN_UNSUPPORTED_TYPE"),
        "expected FUSE_JOIN_UNSUPPORTED_TYPE, got: {diags:?}"
    );
}
