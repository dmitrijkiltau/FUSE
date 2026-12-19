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
    dir.push(format!("fuse_db_agg_{tag}_{nanos}"));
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
    path.push(format!("fuse_db_agg_{tag}_{nanos}.sqlite"));
    format!("sqlite://{}", path.display())
}

fn load_registry(main_path: &Path) -> fusec::loader::ModuleRegistry {
    let src = fs::read_to_string(main_path).expect("read root source");
    let (registry, diags) = fusec::load_program_with_modules(main_path, &src);
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    let (_analysis, sema_diags) = fusec::sema::analyze_registry(&registry);
    // Allow FUSE_RAW_QUERY_UNANNOTATED warnings from the seed() helper which uses db.exec().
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
  db.exec("create table if not exists orders (id integer primary key, status text not null, amount integer not null)")
  db.exec("delete from orders")
  db.exec("insert into orders (id, status, amount) values (1, 'open', 100)")
  db.exec("insert into orders (id, status, amount) values (2, 'open', 200)")
  db.exec("insert into orders (id, status, amount) values (3, 'closed', 50)")

fn count_all() -> Int:
  return db.from("orders").count()

fn sum_all() -> Int:
  return db.from("orders").sum("amount")

fn avg_all() -> Float:
  return db.from("orders").avg("amount")

fn count_by_status() -> List<Map<String, Int>>:
  return db.from("orders").group_by(["status"]).count()

fn sum_by_status() -> List<Map<String, String>>:
  return db.from("orders").group_by(["status"]).sum("amount")

fn avg_by_status() -> List<Map<String, String>>:
  return db.from("orders").group_by(["status"]).avg("amount")
"#
}

fn make_interp(tag: &str) -> (Interpreter, PathBuf) {
    let dir = temp_project_dir(tag);
    fs::create_dir_all(&dir).expect("create temp dir");
    let main_path = dir.join("main.fuse");
    write_file(&main_path, program_source());
    let registry = load_registry(&main_path);

    let db_url = temp_db_url(tag);
    unsafe {
        std::env::set_var("FUSE_DB_URL", &db_url);
    }
    let mut interp = Interpreter::with_registry(&registry);
    interp
        .call_function_with_named_args("seed", &HashMap::new())
        .expect("seed failed");
    (interp, dir)
}

#[test]
fn count_all_rows() {
    let _env_guard = ENV_LOCK.lock().expect("lock env guard");
    let (mut interp, dir) = make_interp("count_all");
    let result = interp
        .call_function_with_named_args("count_all", &HashMap::new())
        .expect("count_all failed");
    match &result {
        Value::Int(n) => assert_eq!(*n, 3, "expected count 3"),
        other => panic!("expected Int(3), got {other:?}"),
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sum_all_amounts() {
    let _env_guard = ENV_LOCK.lock().expect("lock env guard");
    let (mut interp, dir) = make_interp("sum_all");
    let result = interp
        .call_function_with_named_args("sum_all", &HashMap::new())
        .expect("sum_all failed");
    // 100 + 200 + 50 = 350
    match &result {
        Value::Int(n) => assert_eq!(*n, 350, "expected sum 350"),
        other => panic!("expected Int(350), got {other:?}"),
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn avg_all_amounts() {
    let _env_guard = ENV_LOCK.lock().expect("lock env guard");
    let (mut interp, dir) = make_interp("avg_all");
    let result = interp
        .call_function_with_named_args("avg_all", &HashMap::new())
        .expect("avg_all failed");
    // (100 + 200 + 50) / 3 ≈ 116.67
    let avg = match result {
        Value::Float(f) => f,
        Value::Int(i) => i as f64,
        other => panic!("expected float avg, got {other:?}"),
    };
    assert!(
        (avg - 116.666_666).abs() < 0.01,
        "expected avg ~116.67, got {avg}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn count_grouped_by_status() {
    let _env_guard = ENV_LOCK.lock().expect("lock env guard");
    let (mut interp, dir) = make_interp("count_by_status");
    let result = interp
        .call_function_with_named_args("count_by_status", &HashMap::new())
        .expect("count_by_status failed");
    let Value::List(rows) = result else {
        panic!("expected list of group rows, got {result:?}");
    };
    assert_eq!(rows.len(), 2, "expected 2 groups (open, closed)");

    // Build a map of status -> count from the result rows.
    let mut counts: HashMap<String, i64> = HashMap::new();
    for row in rows.iter() {
        let Value::Map(map) = row else {
            panic!("expected row to be a map, got {row:?}");
        };
        let status = map
            .iter()
            .find(|(k, _)| k.ends_with("status"))
            .map(|(_, v)| match v {
                Value::String(s) => s.clone(),
                other => panic!("expected string status, got {other:?}"),
            })
            .expect("row missing status field");
        let count = map
            .iter()
            .find(|(k, _)| k == &"count" || k.ends_with("count"))
            .map(|(_, v)| match v {
                Value::Int(n) => *n,
                other => panic!("expected int count, got {other:?}"),
            })
            .expect("row missing count field");
        counts.insert(status, count);
    }
    assert_eq!(counts.get("open"), Some(&2), "expected 2 open orders");
    assert_eq!(counts.get("closed"), Some(&1), "expected 1 closed order");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sum_grouped_by_status() {
    let _env_guard = ENV_LOCK.lock().expect("lock env guard");
    let (mut interp, dir) = make_interp("sum_by_status");
    let result = interp
        .call_function_with_named_args("sum_by_status", &HashMap::new())
        .expect("sum_by_status failed");
    let Value::List(rows) = result else {
        panic!("expected list of group rows, got {result:?}");
    };
    assert_eq!(rows.len(), 2, "expected 2 groups (open, closed)");

    let mut sums: HashMap<String, i64> = HashMap::new();
    for row in rows.iter() {
        let Value::Map(map) = row else {
            panic!("expected row to be a map, got {row:?}");
        };
        let status = map
            .iter()
            .find(|(k, _)| k.ends_with("status"))
            .map(|(_, v)| match v {
                Value::String(s) => s.clone(),
                other => panic!("expected string status, got {other:?}"),
            })
            .expect("row missing status field");
        let sum = map
            .iter()
            .find(|(k, _)| k == &"sum" || k.ends_with("sum"))
            .map(|(_, v)| match v {
                Value::Int(n) => *n,
                other => panic!("expected int sum, got {other:?}"),
            })
            .expect("row missing sum field");
        sums.insert(status, sum);
    }
    assert_eq!(sums.get("open"), Some(&300), "expected open sum = 300");
    assert_eq!(sums.get("closed"), Some(&50), "expected closed sum = 50");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn avg_grouped_by_status() {
    let _env_guard = ENV_LOCK.lock().expect("lock env guard");
    let (mut interp, dir) = make_interp("avg_by_status");
    let result = interp
        .call_function_with_named_args("avg_by_status", &HashMap::new())
        .expect("avg_by_status failed");
    let Value::List(rows) = result else {
        panic!("expected list of group rows, got {result:?}");
    };
    assert_eq!(rows.len(), 2, "expected 2 groups (open, closed)");

    let mut avgs: HashMap<String, f64> = HashMap::new();
    for row in rows.iter() {
        let Value::Map(map) = row else {
            panic!("expected row to be a map, got {row:?}");
        };
        let status = map
            .iter()
            .find(|(k, _)| k.ends_with("status"))
            .map(|(_, v)| match v {
                Value::String(s) => s.clone(),
                other => panic!("expected string status, got {other:?}"),
            })
            .expect("row missing status field");
        let avg = map
            .iter()
            .find(|(k, _)| k == &"avg" || k.ends_with("avg"))
            .map(|(_, v)| match v {
                Value::Float(n) => *n,
                Value::Int(n) => *n as f64,
                other => panic!("expected numeric avg, got {other:?}"),
            })
            .expect("row missing avg field");
        avgs.insert(status, avg);
    }
    assert!(
        (avgs.get("open").copied().unwrap_or_default() - 150.0).abs() < 0.01,
        "expected open avg = 150, got {avgs:?}"
    );
    assert!(
        (avgs.get("closed").copied().unwrap_or_default() - 50.0).abs() < 0.01,
        "expected closed avg = 50, got {avgs:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn count_into_typed_by_status() {
    let _env_guard = ENV_LOCK.lock().expect("lock env guard");

    let src = r#"
requires db

type StatusCount:
  status: String
  count: Int

fn seed():
  db.exec("create table if not exists orders (id integer primary key, status text not null, amount integer not null)")
  db.exec("delete from orders")
  db.exec("insert into orders (id, status, amount) values (1, 'open', 100)")
  db.exec("insert into orders (id, status, amount) values (2, 'open', 200)")
  db.exec("insert into orders (id, status, amount) values (3, 'closed', 50)")

fn count_by_status() -> List<StatusCount>:
  return db.from("orders").group_by(["status"]).count_into<StatusCount>()
"#;

    let dir = temp_project_dir("count_into_typed");
    fs::create_dir_all(&dir).expect("create temp dir");
    let main_path = dir.join("main.fuse");
    write_file(&main_path, src);
    let registry = load_registry(&main_path);

    let db_url = temp_db_url("count_into_typed");
    unsafe {
        std::env::set_var("FUSE_DB_URL", &db_url);
    }
    let mut interp = Interpreter::with_registry(&registry);
    interp
        .call_function_with_named_args("seed", &HashMap::new())
        .expect("seed failed");

    let result = interp
        .call_function_with_named_args("count_by_status", &HashMap::new())
        .expect("count_by_status failed");
    let Value::List(rows) = result else {
        panic!("expected List, got {result:?}");
    };
    assert_eq!(rows.len(), 2, "expected 2 groups");

    let mut counts: HashMap<String, i64> = HashMap::new();
    for row in rows.iter() {
        let Value::Struct { fields, .. } = row else {
            panic!("expected Struct row, got {row:?}");
        };
        let status = match fields.get("status") {
            Some(Value::String(s)) => s.clone(),
            other => panic!("expected string status, got {other:?}"),
        };
        let count = match fields.get("count") {
            Some(Value::Int(n)) => *n,
            other => panic!("expected int count, got {other:?}"),
        };
        counts.insert(status, count);
    }
    assert_eq!(counts.get("open"), Some(&2), "expected 2 open orders");
    assert_eq!(counts.get("closed"), Some(&1), "expected 1 closed order");
    let _ = fs::remove_dir_all(&dir);
}
