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

// ---------------------------------------------------------------------------
// Schema-based join column validation (FUSE_JOIN_UNKNOWN_COLUMN)
// ---------------------------------------------------------------------------

fn with_join_migration(body: &str) -> String {
    format!(
        r#"requires db

migration "setup":
  db.exec("create table if not exists posts (id integer primary key, title text not null)")
  db.exec("create table if not exists users (id integer primary key, email text not null)")

{body}"#
    )
}

#[test]
fn join_with_unknown_left_column_emits_error() {
    // `posts.nonexistent` — `posts` is in schema but `nonexistent` column is not.
    let src = with_join_migration(
        r#"fn get_posts() -> List<Map<String, String>>:
  return db.from("posts")
    .join("users", "posts.nonexistent", "users.id")
    .all()
"#,
    );
    let diags = analyze(&src, "join_unknown_left_col");
    let codes: Vec<_> = diags.iter().filter_map(|d| d.code.as_deref()).collect();
    assert!(
        codes.contains(&"FUSE_JOIN_UNKNOWN_COLUMN"),
        "expected FUSE_JOIN_UNKNOWN_COLUMN for unknown left column, got: {diags:?}"
    );
}

#[test]
fn join_with_unknown_right_column_emits_error() {
    // `users.nonexistent` — `users` is in schema but `nonexistent` column is not.
    let src = with_join_migration(
        r#"fn get_posts() -> List<Map<String, String>>:
  return db.from("posts")
    .join("users", "posts.id", "users.nonexistent")
    .all()
"#,
    );
    let diags = analyze(&src, "join_unknown_right_col");
    let codes: Vec<_> = diags.iter().filter_map(|d| d.code.as_deref()).collect();
    assert!(
        codes.contains(&"FUSE_JOIN_UNKNOWN_COLUMN"),
        "expected FUSE_JOIN_UNKNOWN_COLUMN for unknown right column, got: {diags:?}"
    );
}

#[test]
fn join_with_unknown_table_in_col_ref_no_schema_error() {
    // Conservative: if the table in the column ref is not in the schema, no error.
    let src = with_join_migration(
        r#"fn get_posts() -> List<Map<String, String>>:
  return db.from("posts")
    .join("comments", "posts.id", "comments.nonexistent")
    .all()
"#,
    );
    let diags = analyze(&src, "join_unknown_table_col");
    let schema_errors: Vec<_> = diags
        .iter()
        .filter(|d| d.code.as_deref() == Some("FUSE_JOIN_UNKNOWN_COLUMN"))
        .collect();
    assert!(
        schema_errors.is_empty(),
        "expected no FUSE_JOIN_UNKNOWN_COLUMN for unknown table, got: {diags:?}"
    );
}

#[test]
fn join_with_valid_columns_no_schema_error() {
    // Both `posts.id` and `users.id` exist in the schema — no error.
    let src = with_join_migration(
        r#"fn get_posts() -> List<Map<String, String>>:
  return db.from("posts")
    .join("users", "posts.id", "users.id")
    .all()
"#,
    );
    let diags = analyze(&src, "join_valid_cols");
    let schema_errors: Vec<_> = diags
        .iter()
        .filter(|d| d.code.as_deref() == Some("FUSE_JOIN_UNKNOWN_COLUMN"))
        .collect();
    assert!(
        schema_errors.is_empty(),
        "expected no FUSE_JOIN_UNKNOWN_COLUMN for valid columns, got: {diags:?}"
    );
}

// ---------------------------------------------------------------------------
// left_join Option<F> enforcement (FUSE_JOIN_TYPE_MISMATCH)
// ---------------------------------------------------------------------------

#[test]
fn left_join_non_option_field_emits_type_mismatch() {
    // `email: String` should be `email: String?` — it comes from the right-side
    // LEFT JOIN table (users) and can be null when there is no matching row.
    // Use `title` (from posts, not in users) to avoid field-name ambiguity.
    let src = with_join_migration(
        r#"type PostWithUser:
  title: String
  email: String

fn get_posts() -> List<PostWithUser>:
  return db.from("posts")
    .left_join("users", "posts.id", "users.id")
    .select(["title", "email"])
    .all<PostWithUser>()
"#,
    );
    let diags = analyze(&src, "left_join_non_option");
    let codes: Vec<_> = diags.iter().filter_map(|d| d.code.as_deref()).collect();
    assert!(
        codes.contains(&"FUSE_JOIN_TYPE_MISMATCH"),
        "expected FUSE_JOIN_TYPE_MISMATCH for non-Option field from left_join, got: {diags:?}"
    );
}

#[test]
fn left_join_option_field_no_type_mismatch() {
    // `email: String?` is correct for a LEFT JOIN right-side column.
    // `title` comes from the primary (posts) table so it need not be Option.
    let src = with_join_migration(
        r#"type PostWithUser:
  title: String
  email: String?

fn get_posts() -> List<PostWithUser>:
  return db.from("posts")
    .left_join("users", "posts.id", "users.id")
    .select(["title", "email"])
    .all<PostWithUser>()
"#,
    );
    let diags = analyze(&src, "left_join_option");
    let type_errors: Vec<_> = diags
        .iter()
        .filter(|d| d.code.as_deref() == Some("FUSE_JOIN_TYPE_MISMATCH"))
        .collect();
    assert!(
        type_errors.is_empty(),
        "expected no FUSE_JOIN_TYPE_MISMATCH for Option field, got: {diags:?}"
    );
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

// ---------------------------------------------------------------------------
// Projected type T field-subset validation: SELECT columns vs schema
// (FUSE_JOIN_UNKNOWN_COLUMN on select list)
// ---------------------------------------------------------------------------

#[test]
fn join_select_with_unknown_column_emits_error() {
    // "posts.nonexistent" in the SELECT list — posts is in schema but the column is not.
    let src = with_join_migration(
        r#"type PostUser:
  nonexistent: String
  email: String?

fn get_joined() -> List<PostUser>:
  return db.from("posts")
    .left_join("users", "posts.id", "users.id")
    .select(["posts.nonexistent", "users.email"])
    .all<PostUser>()
"#,
    );
    let diags = analyze(&src, "join_select_unknown_col");
    let codes: Vec<_> = diags.iter().filter_map(|d| d.code.as_deref()).collect();
    assert!(
        codes.contains(&"FUSE_JOIN_UNKNOWN_COLUMN"),
        "expected FUSE_JOIN_UNKNOWN_COLUMN for unknown select column, got: {diags:?}"
    );
}

#[test]
fn join_select_with_valid_columns_no_schema_error() {
    // All qualified SELECT columns exist in schema.
    let src = with_join_migration(
        r#"type PostUser:
  title: String
  email: String?

fn get_joined() -> List<PostUser>:
  return db.from("posts")
    .left_join("users", "posts.id", "users.id")
    .select(["posts.title", "users.email"])
    .all<PostUser>()
"#,
    );
    let diags = analyze(&src, "join_select_valid_cols");
    let schema_errors: Vec<_> = diags
        .iter()
        .filter(|d| d.code.as_deref() == Some("FUSE_JOIN_UNKNOWN_COLUMN"))
        .collect();
    assert!(
        schema_errors.is_empty(),
        "expected no FUSE_JOIN_UNKNOWN_COLUMN for valid select columns, got: {diags:?}"
    );
}

#[test]
fn join_select_with_unknown_table_no_schema_error() {
    // "comments.content" — `comments` is not in the schema → conservative, no error.
    let src = with_join_migration(
        r#"type PostComment:
  title: String
  content: String

fn get_joined() -> List<PostComment>:
  return db.from("posts")
    .join("comments", "posts.id", "comments.post_id")
    .select(["posts.title", "comments.content"])
    .all<PostComment>()
"#,
    );
    let diags = analyze(&src, "join_select_unknown_table");
    let schema_errors: Vec<_> = diags
        .iter()
        .filter(|d| d.code.as_deref() == Some("FUSE_JOIN_UNKNOWN_COLUMN"))
        .collect();
    assert!(
        schema_errors.is_empty(),
        "expected no FUSE_JOIN_UNKNOWN_COLUMN for unknown table in select, got: {diags:?}"
    );
}
