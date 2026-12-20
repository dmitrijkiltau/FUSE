use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use fusec::interp::{Interpreter, Value};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn temp_project_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    dir.push(format!("fuse_db_join_{tag}_{nanos}"));
    dir
}

fn write_file(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent directories");
    }
    fs::write(path, contents).expect("write source file");
}

fn temp_db_url(tag: &str) -> String {
    let mut path = std::env::temp_dir();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    path.push(format!("fuse_db_join_{tag}_{nanos}.sqlite"));
    format!("sqlite://{}", path.display())
}

fn load_registry(main_path: &Path) -> fusec::loader::ModuleRegistry {
    let src = fs::read_to_string(main_path).expect("read root source");
    let (registry, diags) = fusec::load_program_with_modules(main_path, &src);
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    let (_analysis, sema_diags) = fusec::sema::analyze_registry(&registry);
    // Allow FUSE_RAW_QUERY_UNANNOTATED warnings from seed() which uses db.exec().
    let errors: Vec<_> = sema_diags
        .iter()
        .filter(|d| matches!(d.level, fusec::diag::Level::Error))
        .collect();
    assert!(errors.is_empty(), "unexpected sema errors: {errors:?}");
    registry
}

fn program_source() -> &'static str {
    r#"
requires db

fn seed():
  db.exec("create table if not exists posts (id integer primary key, title text not null, user_id integer not null)")
  db.exec("create table if not exists users (id integer primary key, email text not null)")
  db.exec("delete from posts")
  db.exec("delete from users")
  db.exec("insert into users (id, email) values (1, 'ada@example.com')")
  db.exec("insert into users (id, email) values (2, 'bob@example.com')")
  db.exec("insert into posts (id, title, user_id) values (1, 'First Post', 1)")
  db.exec("insert into posts (id, title, user_id) values (2, 'Second Post', 1)")
  db.exec("insert into posts (id, title, user_id) values (3, 'Bob Post', 2)")

fn posts_with_authors() -> List<Map<String, String>>:
  return db.from("posts")
    .join("users", "posts.user_id", "users.id")
    .select(["posts.id", "posts.title", "users.email"])
    .all()

fn posts_with_left_join() -> List<Map<String, String>>:
  return db.from("posts")
    .left_join("users", "posts.user_id", "users.id")
    .select(["posts.id", "posts.title", "users.email"])
    .all()
"#
}

#[test]
fn join_returns_combined_rows() {
    let _env_guard = ENV_LOCK.lock().expect("lock env guard");
    let dir = temp_project_dir("join");
    fs::create_dir_all(&dir).expect("create temp dir");
    let main_path = dir.join("main.fuse");
    write_file(&main_path, program_source());
    let registry = load_registry(&main_path);

    let db_url = temp_db_url("join");
    unsafe {
        std::env::set_var("FUSE_DB_URL", &db_url);
    }
    let mut interp = Interpreter::with_registry(&registry);
    interp
        .call_function_with_named_args("seed", &HashMap::new())
        .expect("seed failed");

    let result = interp
        .call_function_with_named_args("posts_with_authors", &HashMap::new())
        .expect("posts_with_authors failed");

    let Value::List(rows) = result else {
        panic!("expected list of rows, got {result:?}");
    };
    assert_eq!(rows.len(), 3, "expected 3 joined rows");

    // All rows must carry an email field from the joined users table.
    for row in rows.iter() {
        let Value::Map(map) = row else {
            panic!("expected row to be a map, got {row:?}");
        };
        assert!(
            map.contains_key("email") || map.contains_key("users.email"),
            "row missing email column: {map:?}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn left_join_includes_all_left_rows() {
    let _env_guard = ENV_LOCK.lock().expect("lock env guard");
    let dir = temp_project_dir("left_join");
    fs::create_dir_all(&dir).expect("create temp dir");
    let main_path = dir.join("main.fuse");
    write_file(&main_path, program_source());
    let registry = load_registry(&main_path);

    let db_url = temp_db_url("left_join");
    unsafe {
        std::env::set_var("FUSE_DB_URL", &db_url);
    }
    let mut interp = Interpreter::with_registry(&registry);
    interp
        .call_function_with_named_args("seed", &HashMap::new())
        .expect("seed failed");

    let result = interp
        .call_function_with_named_args("posts_with_left_join", &HashMap::new())
        .expect("posts_with_left_join failed");

    let Value::List(rows) = result else {
        panic!("expected list of rows, got {result:?}");
    };
    // LEFT JOIN must return all posts even those without matching users.
    assert_eq!(rows.len(), 3, "left join should return all 3 posts");

    let _ = fs::remove_dir_all(&dir);
}
