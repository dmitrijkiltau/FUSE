use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use fusec::{diag::Diag, parse_source, sema};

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

fn analyze(src: &str) -> Vec<String> {
    let diags = analyze_raw(src);
    let mut out = Vec::new();
    for diag in diags {
        out.push(format!("{:?}: {}", diag.level, diag.message));
    }
    out.sort();
    out
}

fn analyze_codes(src: &str) -> Vec<String> {
    let mut out: Vec<String> = analyze_raw(src)
        .into_iter()
        .filter_map(|diag| diag.code)
        .collect();
    out.sort();
    out
}

fn assert_diags(src: &str, expected: &[&str]) {
    let actual = analyze(src);
    let mut expected_sorted: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    expected_sorted.sort();
    assert_eq!(actual, expected_sorted);
}

fn assert_diag_codes(src: &str, expected: &[&str]) {
    let actual = analyze_codes(src);
    let mut expected_sorted: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    expected_sorted.sort();
    assert_eq!(actual, expected_sorted);
}

fn temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{nanos}"));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, text).expect("write file");
}

#[test]
fn detects_duplicate_symbols() {
    let src = r#"
type User:
  name: String

fn User():
  0
"#;
    assert_diags(
        src,
        &[
            "Error: duplicate symbol: User",
            "Error: previous definition of User here",
        ],
    );
}

#[test]
fn builtin_error_exposes_message() {
    let src = r#"
requires time

fn describe() -> String:
  match time.parse("x", "%Y"):
    Ok(_):
      return "ok"
    Err(err):
      return err.message
"#;
    assert_diags(src, &[]);
}

#[test]
fn checks_bang_chain_error_types() {
    let src = r#"
type User:
  name: String

type Err:
  message: String

type Other:
  message: String

fn fetch() -> User?:
  return null

fn load_ok() -> User!Err:
  let user = fetch() ?! Err(message="missing")
  return user

fn load_bad() -> User!Err:
  let user = fetch() ?! Other(message="missing")
  return user
"#;
    assert_diags(
        src,
        &[
            "Error: type mismatch: expected Err, found Other",
            "Warning: type `Err` shadows the `Err(...)` Result constructor in this module",
        ],
    );
}

#[test]
fn rejects_implicit_result_error_domain() {
    let src = r#"
type User:
  name: String

fn load() -> User!:
  return User(name="ada")
"#;
    assert_diags(
        src,
        &["Error: result type requires an explicit error domain; use `T!MyError`"],
    );
}

#[test]
fn rejects_non_domain_error_type_in_function_return() {
    let src = r#"
fn load() -> Int!String:
  return 1
"#;
    assert_diags(
        src,
        &[
            "Error: function return type error domains must be declared type/enum names, found String",
        ],
    );
}

#[test]
fn rejects_option_bang_without_explicit_error_value() {
    let src = r#"
type Missing:
  message: String

fn fetch() -> Int?:
  return null

fn load() -> Int!Missing:
  let value = fetch() ?!
  return value
"#;
    assert_diags(
        src,
        &["Error: ?! on Option requires an explicit error value"],
    );
}

#[test]
fn rejects_non_domain_bang_error_value() {
    let src = r#"
type Missing:
  message: String

fn fetch() -> Int?:
  return null

fn load() -> Int!Missing:
  let value = fetch() ?! "missing"
  return value
"#;
    assert_diags(
        src,
        &["Error: ?! error value must be a declared error domain type or enum, found String"],
    );
}

#[test]
fn rejects_bang_chain_outside_function_scope() {
    let src = r#"
type Missing:
  message: String

type ConfigShape:
  value: Int = null ?! Missing(message="missing")
"#;
    assert_diags(src, &["Error: ?! used outside of a function"]);
}

#[test]
fn rejects_bang_chain_in_non_fallible_function() {
    let src = r#"
type Missing:
  message: String

fn load() -> Int:
  let value = null ?! Missing(message="missing")
  return 1
"#;
    assert_diags(
        src,
        &["Error: ?! used in non-fallible function returning Int"],
    );
}

#[test]
fn rejects_catch_all_error_domain_in_boundary_signature() {
    let src = r#"
fn load() -> Int!Error:
  return 1
"#;
    assert_diags(
        src,
        &[
            "Error: function return type cannot use catch-all Error; declare a module error domain type or enum",
        ],
    );
}

#[test]
fn rejects_bang_chain_with_non_domain_err_rebinding_in_nested_scope() {
    let src = r#"
type Missing:
  message: String

fn fetch() -> Int?:
  return null

fn load() -> Int!Missing:
  if true:
    let err = "missing"
    let _ = fetch() ?! err
  return 1
"#;
    assert_diags(
        src,
        &["Error: ?! error value must be a declared error domain type or enum, found String"],
    );
}

#[test]
fn checks_pattern_matching() {
    let src = r#"
enum Color:
  Red
  Rgb(Int, Int, Int)

type User:
  name: String
  age: Int

fn describe(color: Color) -> String:
  match color:
    Red -> "red"
    Rgb(r, g, b) -> "rgb"

fn describe_user(user: User) -> String:
  match user:
    User(name=n) -> n
"#;
    assert_diags(src, &[]);
}

#[test]
fn accepts_markdown_asset_import_as_string_value() {
    let dir = temp_dir("fuse_sema_asset_markdown");
    let main_path = dir.join("main.fuse");
    write(&dir.join("README.md"), "# Policy\n");
    let src = r#"
import Docs from "./README.md"

fn main() -> String:
  return Docs
"#;
    let (registry, load_diags) = fusec::load_program_with_modules(&main_path, src);
    assert!(
        load_diags.is_empty(),
        "unexpected loader diagnostics: {:?}",
        load_diags
            .iter()
            .map(|diag| &diag.message)
            .collect::<Vec<_>>()
    );
    let (_analysis, diags) = sema::analyze_registry(&registry);
    assert!(
        diags.is_empty(),
        "unexpected semantic diagnostics: {:?}",
        diags.iter().map(|diag| &diag.message).collect::<Vec<_>>()
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reports_duplicate_asset_import_bindings() {
    let dir = temp_dir("fuse_sema_asset_duplicates");
    let main_path = dir.join("main.fuse");
    write(&dir.join("a.md"), "A\n");
    write(&dir.join("b.md"), "B\n");
    let src = r#"
import Docs from "./a.md"
import Docs from "./b.md"

fn main() -> String:
  return Docs
"#;
    let (registry, load_diags) = fusec::load_program_with_modules(&main_path, src);
    assert!(
        load_diags.is_empty(),
        "unexpected loader diagnostics: {:?}",
        load_diags
            .iter()
            .map(|diag| &diag.message)
            .collect::<Vec<_>>()
    );
    let (_analysis, diags) = sema::analyze_registry(&registry);
    let messages: Vec<String> = diags.into_iter().map(|diag| diag.message).collect();
    assert!(
        messages
            .iter()
            .any(|message| message == "duplicate symbol: Docs"),
        "expected duplicate asset import diagnostic, got {messages:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reports_removed_task_api() {
    let src = r#"
fn main():
  let t = spawn:
    1
  let a = task.id(t)
  let b = task.done(t)
  let c = task.cancel(t)
"#;
    assert_diags(
        src,
        &[
            "Error: spawned task `t` is not awaited before scope exit",
            "Error: task.cancel was removed in v0.2.0; use spawn + await instead",
            "Error: task.done was removed in v0.2.0; use spawn + await instead",
            "Error: task.id was removed in v0.2.0; use spawn + await instead",
        ],
    );
}

#[test]
fn spawn_rejects_side_effect_builtins() {
    let src = r#"
fn main():
  let t = spawn:
    print("hi")
  await t
"#;
    assert_diags(
        src,
        &["Error: spawn blocks cannot call side-effect builtin print"],
    );
}

#[test]
fn spawn_rejects_response_builtins() {
    let src = r#"
fn main():
  let t = spawn:
    response.header("x-test", "1")
  await t
"#;
    assert_diags(
        src,
        &["Error: spawn blocks cannot call side-effect builtin response.*"],
    );
}

#[test]
fn spawn_rejects_input_builtin() {
    let src = r#"
fn main():
  let t = spawn:
    input("name: ")
  await t
"#;
    assert_diags(
        src,
        &["Error: spawn blocks cannot call side-effect builtin input"],
    );
}

#[test]
fn spawn_rejects_typed_env_builtins() {
    let src = r#"
fn main():
  let t = spawn:
    env_int("PORT")
  await t
"#;
    assert_diags(
        src,
        &["Error: spawn blocks cannot call side-effect builtin env_int"],
    );
}

#[test]
fn spawn_rejects_time_sleep_builtin() {
    let src = r#"
requires time

fn main():
  let t = spawn:
    time.sleep(1)
  await t
"#;
    assert_diags(
        src,
        &["Error: spawn blocks cannot call side-effect builtin time.sleep"],
    );
}

#[test]
fn typed_env_builtins_typecheck() {
    let src = r#"
fn main():
  let i = env_int("PORT") ?? 3000
  let f = env_float("RATIO") ?? 1.5
  let b = env_bool("ENABLED") ?? false
  print(i)
  print(f)
  print(b)
"#;
    assert_diags(src, &[]);
}

#[test]
fn input_builtin_supports_optional_prompt() {
    let src = r#"
fn main():
  let a = input()
  let b = input("name: ")
  print(a + b)
"#;
    assert_diags(src, &[]);
}

#[test]
fn time_builtins_typecheck_with_result_parse() {
    let src = r#"
requires time

fn main():
  let text = time.format(1704067200123, "%Y-%m-%d %H:%M:%S")
  let parsed = time.parse(text, "%Y-%m-%d %H:%M:%S")
  match parsed:
    Ok(v) -> print(v)
    Err(e) -> print(e)
"#;
    assert_diags(src, &[]);
}

#[test]
fn html_input_tag_remains_available_with_named_attrs() {
    let src = r#"
fn field() -> Html:
  return input(type="text")
"#;
    assert_diags(src, &[]);
}

#[test]
fn request_response_http_primitives_typecheck() {
    let src = r#"
requires network

config App:
  port: Int = 3000

service Api at "/":
  get "/" -> Html:
    let auth = request.header("authorization") ?? ""
    let sid = request.cookie("sid") ?? ""
    response.header("x-auth", auth)
    response.cookie("sid", sid)
    response.delete_cookie("old_sid")
    return html.text("ok")

app "api":
  serve(App.port)
"#;
    assert_diags(src, &[]);
}

#[test]
fn http_client_primitives_typecheck() {
    let src = r#"
requires network

app "client":
  let result = http.get("http://127.0.0.1:8080/health")
  match result:
    Ok(resp):
      print(resp.status)
      print(resp.body)
      print(resp.headers["content-type"])
    Err(err):
      print(err.code)
      print(err.message)
      print(err.status ?? 0)
      print(err.body ?? "")
      print(err.headers["content-type"])
"#;
    assert_diags(src, &[]);
}

#[test]
fn spawn_rejects_box_capture() {
    let src = r#"
fn main():
  let shared = box 1
  let t = spawn:
    shared
  await t
"#;
    assert_diags(
        src,
        &["Error: spawn blocks cannot capture or use box values"],
    );
}

#[test]
fn spawn_rejects_mutating_captured_outer_state() {
    let src = r#"
fn main():
  var total = 0
  let t = spawn:
    total = 1
  await t
"#;
    assert_diags(
        src,
        &["Error: spawn blocks cannot mutate captured outer state (total)"],
    );
}

#[test]
fn spawn_rejects_detached_expression() {
    let src = r#"
fn main():
  spawn:
    1
"#;
    assert_diags(
        src,
        &["Error: detached task is forbidden; await it or bind it and await before scope exit"],
    );
}

#[test]
fn spawn_rejects_unawaited_binding() {
    let src = r#"
fn main():
  let t = spawn:
    1
"#;
    assert_diags(
        src,
        &["Error: spawned task `t` is not awaited before scope exit"],
    );
}

#[test]
fn spawn_rejects_reassignment_before_await() {
    let src = r#"
fn main():
  var t = spawn:
    1
  t = 2
"#;
    assert_diags(
        src,
        &[
            "Error: spawned task `t` must be awaited before reassignment",
            "Error: spawned task `t` starts here",
            "Error: type mismatch: expected Task<Int>, found Int",
        ],
    );
}

#[test]
fn spawn_binding_can_be_awaited_in_nested_scope() {
    let src = r#"
fn main():
  let t = spawn:
    1
  if true:
    let _ = await t
"#;
    assert_diags(src, &[]);
}

#[test]
fn checks_db_api_types() {
    let src = r#"
requires db

fn main():
  let rows = db.query("select 1")
  let first = db.one("select 1")
  db.exec(1)
"#;
    assert_diags(
        src,
        &[
            "Error: type mismatch: expected String, found Int",
            "Warning: db.exec/db.query call is missing @raw_query annotation; add @raw_query(\"justification\") or migrate to the typed query builder",
            "Warning: db.exec/db.query call is missing @raw_query annotation; add @raw_query(\"justification\") or migrate to the typed query builder",
        ],
    );
}

#[test]
fn checks_typed_query_result_forms() {
    let src = r#"
requires db

type User:
  id: Int
  name: String

fn main():
  let users = db.from("users").select(["id", "name"]).all<User>()
  let first = db.from("users").select(["id", "name"]).one<User>()
  let _users_typed: List<User> = users
  let _first_typed: User? = first
"#;
    assert_diags(src, &[]);
}

#[test]
fn rejects_typed_query_column_field_mismatch() {
    let src = r#"
requires db

type User:
  id: Int
  name: String

fn main():
  let _bad = db.from("users").select(["id"]).all<User>()
"#;
    assert_diags(
        src,
        &[
            "Error: typed query projection for User does not match selected columns: missing [name]; expected fields [id, name]",
        ],
    );
}

#[test]
fn rejects_typed_query_without_select_and_reports_expected_fields() {
    let src = r#"
requires db

type User:
  id: Int
  name: String

fn main():
  let _bad = db.from("users").all<User>()
"#;
    assert_diags(
        src,
        &[
            "Error: typed query requires select([...]) before one<T>()/all<T>(); expected User fields [id, name]",
        ],
    );
}

#[test]
fn rejects_typed_query_non_literal_select_columns() {
    let src = r#"
requires db

type User:
  id: Int
  name: String

fn main(column: String):
  let _bad = db.from("users").select([column]).all<User>()
"#;
    assert_diags(
        src,
        &[
            "Error: typed query select([...]) must use string literal columns for User; expected fields [id, name]",
        ],
    );
}

#[test]
fn rejects_typed_query_non_type_result_targets() {
    let src = r#"
requires db

fn main():
  let _bad = db.from("users").select(["id"]).all<String>()
"#;
    assert_diags(
        src,
        &["Error: typed query result type must be a declared `type`, found String"],
    );
}

#[test]
fn typed_query_diagnostics_emit_stable_codes() {
    let field_mismatch = r#"
requires db

type User:
  id: Int
  name: String

fn main():
  let _bad = db.from("users").select(["id"]).all<User>()
"#;
    assert_diag_codes(field_mismatch, &["FUSE_TYPED_QUERY_FIELD_MISMATCH"]);

    let missing_select = r#"
requires db

type User:
  id: Int
  name: String

fn main():
  let _bad = db.from("users").all<User>()
"#;
    assert_diag_codes(missing_select, &["FUSE_TYPED_QUERY_SELECT"]);

    let bad_type_arg = r#"
requires db

fn main():
  let _bad = db.from("users").select(["id"]).all<String>()
"#;
    assert_diag_codes(bad_type_arg, &["FUSE_TYPED_QUERY_TYPE_ARG"]);
}

#[test]
fn requires_db_capability_for_db_calls() {
    let src = r#"
fn main():
  db.exec("select 1")
"#;
    assert_diags(
        src,
        &[
            "Error: db call requires capability db; add `requires db` at module top-level",
            "Warning: db.exec/db.query call is missing @raw_query annotation; add @raw_query(\"justification\") or migrate to the typed query builder",
        ],
    );
}

#[test]
fn requires_network_capability_for_serve_calls() {
    let src = r#"
fn main():
  serve(3000)
"#;
    assert_diags(
        src,
        &[
            "Error: call serve requires capability network; add `requires network` at module top-level",
        ],
    );
}

#[test]
fn requires_network_capability_for_http_calls() {
    let src = r#"
fn main():
  let _ = http.get("http://127.0.0.1:8080/health")
"#;
    assert_diags(
        src,
        &[
            "Error: call http.get requires capability network; add `requires network` at module top-level",
        ],
    );
}

#[test]
fn transaction_requires_db_capability() {
    let src = r#"
fn main():
  transaction:
    let _ = 1
"#;
    assert_diags(
        src,
        &["Error: transaction blocks require capability db; add `requires db` at module top-level"],
    );
}

#[test]
fn transaction_rejects_non_db_module_capabilities() {
    let src = r#"
requires db
requires network

fn main():
  transaction:
    db.exec("select 1")
"#;
    assert_diags(
        src,
        &[
            "Error: transaction blocks require db-only modules; remove non-db capabilities: network",
            "Warning: db.exec/db.query call is missing @raw_query annotation; add @raw_query(\"justification\") or migrate to the typed query builder",
        ],
    );
}

#[test]
fn transaction_rejects_spawn_and_await() {
    let src = r#"
requires db

fn main():
  transaction:
    let t = spawn:
      1
    let _ = await t
"#;
    assert_diags(
        src,
        &[
            "Error: transaction blocks cannot await tasks",
            "Error: transaction blocks cannot spawn tasks",
        ],
    );
}

#[test]
fn transaction_rejects_non_db_capability_calls_and_early_return() {
    let src = r#"
requires db
requires network

fn main() -> Int:
  transaction:
    serve(3000)
    return 1
  return 0
"#;
    assert_diags(
        src,
        &[
            "Error: transaction blocks cannot return early; use the final expression result",
            "Error: transaction blocks cannot use capability network (call serve)",
            "Error: transaction blocks require db-only modules; remove non-db capabilities: network",
        ],
    );
}

#[test]
fn rejects_duplicate_requires_declarations() {
    let src = r#"
requires db
requires db

fn main():
  db.exec("select 1")
"#;
    assert_diags(
        src,
        &[
            "Error: duplicate requires declaration for db",
            "Error: previous requires db here",
            "Warning: db.exec/db.query call is missing @raw_query annotation; add @raw_query(\"justification\") or migrate to the typed query builder",
        ],
    );
}

#[test]
fn allows_defaulted_trailing_args() {
    let src = r#"
fn greet(name: String, excited: Bool = false):
  if excited:
    print("Hello, ${name}!")
  else:
    print("Hello, ${name}")

fn main():
  greet("world")
"#;
    assert_diags(src, &[]);
}

#[test]
fn allows_box_assignment_through_immutable_binding() {
    let src = r#"
fn main():
  let counter = box 0
  counter = counter + 1
"#;
    assert_diags(src, &[]);
}

#[test]
fn allows_string_concat_with_non_string_operands() {
    let src = r#"
fn main():
  let _ = "rgb " + 1 + "," + 2 + "," + 3
"#;
    assert_diags(src, &[]);
}

#[test]
fn html_block_requires_html_return_type() {
    let src = r#"
fn text(value: String) -> Html:
  return html.text(value)

fn bad(attrs: Map<String, String>, children: List<Html>) -> String:
  return "nope"

fn main():
  bad():
    text("x")
"#;
    assert_diags(
        src,
        &["Error: html block form requires a function that returns Html"],
    );
}

#[test]
fn html_block_children_allow_strings() {
    let src = r#"
fn div(attrs: Map<String, String>, children: List<Html>) -> Html:
  return html.node("div", attrs, children)

fn page(name: String) -> Html:
  return div():
    name
"#;
    assert_diags(src, &[]);
}

#[test]
fn html_block_children_allow_if_and_for_control_flow() {
    let src = r#"
fn page(show: Bool, items: List<String>) -> Html:
  return ul():
    if show:
      li(): "Visible"
    else:
      li(): "Hidden"
    for item in items:
      li(): item
"#;
    assert_diags(src, &[]);
}

#[test]
fn html_tag_string_literal_children_are_lowered() {
    let src = r#"
fn page() -> Html:
  return div(class="hero"):
    "hello"
"#;
    assert_diags(src, &[]);
}

#[test]
fn html_tag_attr_shorthand_accepts_expression_values() {
    let src = r#"
fn page(name: String) -> Html:
  return div(class=name):
    "hello"
"#;
    assert_diags(src, &[]);
}

#[test]
fn html_tag_attrs_map_expression_remains_supported() {
    let src = r#"
fn attrs() -> Map<String, String>:
  return {"class": "hero"}

fn page() -> Html:
  return div(attrs()):
    "hello"
"#;
    assert_diags(src, &[]);
}

#[test]
fn void_html_tags_reject_children() {
    let src = r#"
fn page() -> Html:
  return meta():
    html.text("x")
"#;
    assert_diags(
        src,
        &[
            "Error: expected at most 1 arguments, got 2",
            "Error: void html tag meta does not accept children",
        ],
    );
}

#[test]
fn refined_predicate_requires_existing_function() {
    let src = r#"
type Input:
  slug: String(predicate(is_slug))
"#;
    assert_diags(
        src,
        &["Error: unknown predicate function is_slug in current module/import scope"],
    );
}

#[test]
fn refined_predicate_checks_signature() {
    let src = r#"
fn is_slug(value: Int) -> Int:
  return value

type Input:
  slug: String(predicate(is_slug))
"#;
    assert_diags(
        src,
        &[
            "Error: predicate is_slug must return Bool, found Int",
            "Error: predicate is_slug parameter type mismatch: expected String, found Int",
        ],
    );
}

// --- @raw_query diagnostic code tests ---

#[test]
fn raw_query_unannotated_emits_fuse_raw_query_unannotated() {
    let src = r#"
requires db

fn main():
  db.exec("delete from users")
"#;
    assert_diag_codes(src, &["FUSE_RAW_QUERY_UNANNOTATED"]);
}

#[test]
fn raw_query_annotated_suppresses_fuse_raw_query_unannotated() {
    let src = r#"
requires db

fn main():
  @raw_query("legacy schema cleanup") db.exec("delete from users")
"#;
    // FUSE_RAW_QUERY_UNANNOTATED must not appear; FUSE_RAW_QUERY_AVOIDABLE may appear.
    let codes = analyze_codes(src);
    assert!(
        !codes.contains(&"FUSE_RAW_QUERY_UNANNOTATED".to_string()),
        "expected no FUSE_RAW_QUERY_UNANNOTATED, got: {codes:?}"
    );
}

#[test]
fn raw_query_missing_justification_emits_fuse_raw_query_no_justification() {
    let src = r#"
requires db

fn main():
  @raw_query db.exec("delete from users")
"#;
    assert_diag_codes(src, &["FUSE_RAW_QUERY_NO_JUSTIFICATION"]);
}

#[test]
fn raw_query_empty_justification_emits_fuse_raw_query_no_justification() {
    let src = r#"
requires db

fn main():
  @raw_query("") db.exec("delete from users")
"#;
    assert_diag_codes(src, &["FUSE_RAW_QUERY_NO_JUSTIFICATION"]);
}

#[test]
fn raw_query_avoidable_simple_select_emits_fuse_raw_query_avoidable() {
    let src = r#"
requires db

fn main():
  @raw_query("fetching users") let _ = db.query("select id, name from users")
"#;
    assert_diag_codes(src, &["FUSE_RAW_QUERY_AVOIDABLE"]);
}

#[test]
fn raw_query_annotated_suppresses_unannotated_warning() {
    let src = r#"
requires db

fn main():
  @raw_query("complex join") let _ = db.query("select u.id, p.title from users u join posts p on u.id = p.user_id")
"#;
    // Join query is not avoidable; no diagnostic expected.
    let codes = analyze_codes(src);
    assert!(codes.is_empty(), "expected no diagnostics, got: {codes:?}");
}

#[test]
fn raw_query_in_migration_block_no_diagnostic() {
    let src = r#"
requires db

migration "create_users":
  db.exec("create table if not exists users (id integer primary key, name text not null)")
"#;
    // Migration blocks legitimately use db.exec(); no warning expected.
    let codes = analyze_codes(src);
    assert!(
        !codes.contains(&"FUSE_RAW_QUERY_UNANNOTATED".to_string()),
        "migration block must not emit FUSE_RAW_QUERY_UNANNOTATED, got: {codes:?}"
    );
}

#[test]
fn refined_regex_requires_string_like_base() {
    let src = r#"
type Input:
  age: Int(regex("^[0-9]+$"))
"#;
    assert_diags(
        src,
        &["Error: regex() constraint is only supported for string-like refined bases, found Int"],
    );
}

#[test]
fn raw_query_inside_transaction_block_is_valid() {
    let src = r#"
requires db

fn foo():
  transaction:
    @raw_query("reason") let rows = db.query("select 1 as c")
    for row in rows:
      print(row["c"])
"#;
    let codes = analyze_codes(src);
    assert!(
        !codes.contains(&"FUSE_RAW_QUERY_UNANNOTATED".to_string()),
        "expected annotation inside transaction to suppress warning, got: {codes:?}"
    );
}

#[test]
fn list_concatenation_type_checks() {
    let src = r#"
type Token:
  text: String

fn push(tokens: List<Token>, token: Token) -> List<Token>:
  return tokens + [token]

fn optional(xs: List<Int>) -> List<Int?>:
  return xs + [null]

fn build() -> List<String>:
  var cs: List<String> = []
  cs = cs + ["a"]
  cs = [] + cs + []
  return cs
"#;
    assert_diags(src, &[]);
}

#[test]
fn list_concatenation_rejects_incompatible_element_types() {
    let src = r#"
fn main():
  let xs = [1] + ["a"]
"#;
    assert_diags(src, &["Error: incompatible types"]);
}

#[test]
fn list_concatenation_result_keeps_its_element_type() {
    let src = r#"
fn bad(xs: List<Int>) -> List<String>:
  return xs + [1]
"#;
    assert_diags(
        src,
        &["Error: type mismatch: expected List<String>, found List<Int>"],
    );
}

#[test]
fn list_arithmetic_other_than_concatenation_is_rejected() {
    let src = r#"
fn main():
  let xs = [1] - [1]
  let ys = [1] + 1
"#;
    assert_diags(
        src,
        &[
            "Error: binary operator requires numeric types",
            "Error: binary operator requires numeric types",
        ],
    );
}

const RESULT_CTOR_PRELUDE: &str = "type E:\n  message: String\n\ntype F:\n  message: String\n\n";

fn with_prelude(body: &str) -> String {
    format!("{RESULT_CTOR_PRELUDE}{body}")
}

#[test]
fn result_constructor_expected_type_sources() {
    let src = with_prelude(
        r#"
fn ret() -> Int!E:
  return Err(E(message="x"))

fn tail() -> Int!E:
  Ok(1)

fn branch(flag: Bool) -> Int!E:
  if flag:
    return Ok(1)
  else:
    return Err(E(message="x"))

fn take(r: Int!E) -> Int:
  return 0

fn main():
  let a: Int!E = Ok(1)
  var b: Int!E = Err(E(message="x"))
  b = Ok(2)
  let c: List<Int!E> = [Ok(1), Err(E(message="x"))]
  let n = take(Ok(3))
  let m = take(Err(E(message="y")))
"#,
    );
    assert_diags(&src, &[]);
}

#[test]
fn result_constructor_without_expected_type_is_rejected() {
    let src = with_prelude(
        r#"
fn main():
  let r = Ok(1)
  let s = [Err(E(message="x"))]
"#,
    );
    assert_diags(
        &src,
        &[
            "Error: cannot infer the Result type of Err(...); add a type annotation",
            "Error: cannot infer the Result type of Ok(...); add a type annotation",
        ],
    );
}

#[test]
fn result_constructor_payload_must_match() {
    let src = with_prelude(
        r#"
fn a() -> Int!E:
  return Ok("no")

fn b() -> Int!E:
  return Err(F(message="no"))

fn c() -> Int!E:
  return Ok(null)
"#,
    );
    assert_diags(
        &src,
        &[
            "Error: type mismatch: expected Int, found String",
            "Error: type mismatch: expected Int, found _?",
            "Error: type mismatch: expected E, found F",
        ],
    );
}

#[test]
fn result_constructor_optional_payload_accepts_null() {
    let src = with_prelude(
        r#"
fn a() -> Option<Int>!E:
  return Ok(null)
"#,
    );
    assert_diags(&src, &[]);
}

#[test]
fn result_constructor_chained_error_domains() {
    let src = with_prelude(
        r#"
fn a() -> Int!E!F:
  return Err(F(message="f"))

fn b() -> Int!E!F:
  return Err(E(message="e"))
"#,
    );
    assert_diags(&src, &[]);
}

#[test]
fn result_constructor_arity_and_named_arguments() {
    let src = with_prelude(
        r#"
fn a() -> Int!E:
  return Ok()

fn b() -> Int!E:
  return Ok(1, 2)

fn c() -> Int!E:
  return Err(x=1)
"#,
    );
    let diags = analyze(&src);
    assert!(
        diags
            .iter()
            .filter(|d| d.as_str() == "Error: Ok takes exactly one positional argument")
            .count()
            == 2
            && diags
                .iter()
                .any(|d| d.as_str() == "Error: Err takes exactly one positional argument"),
        "{diags:?}"
    );
}

#[test]
fn result_constructor_expected_type_must_be_result() {
    let src = with_prelude(
        r#"
fn a() -> Int:
  return Ok(1)
"#,
    );
    assert_diags(
        &src,
        &["Error: Ok(...) builds a Result, but the expected type is Int"],
    );
}

#[test]
fn result_constructor_is_shadowed_by_user_declarations() {
    let src = r#"
fn Ok(x: Int) -> Int:
  return x

type Err:
  message: String

fn main():
  let a = Ok(1)
  let local = 1
"#;
    let diags = analyze(src);
    assert!(
        diags.iter().any(|d| d
            == "Warning: function `Ok` shadows the `Ok(...)` Result constructor in this module"),
        "{diags:?}"
    );
    assert!(
        diags
            .iter()
            .any(|d| d
                == "Warning: type `Err` shadows the `Err(...)` Result constructor in this module"),
        "{diags:?}"
    );
    assert!(diags.iter().all(|d| !d.starts_with("Error")), "{diags:?}");
}

#[test]
fn function_with_declared_return_type_must_not_end_without_a_value() {
    let src = r#"
fn a(x: Int) -> Int:
  let y = x

fn b(x: Int) -> Int:
  if x > 1:
    return 9

fn c(xs: List<Int>) -> Int:
  for v in xs:
    print(v)

fn d(x: Int) -> Int:
  while x > 0:
    return 1

fn e(x: Int) -> Int:
  if x > 1:
    return 1
  else:
    let z = 2

fn f(x: Int) -> Int:
  match x:
    1:
      return 1
    _:
      let z = 2
"#;
    let diags = analyze(src);
    for name in ["a", "b", "c", "d", "e", "f"] {
        let expected = format!(
            "Error: function `{name}` can end without returning a value of type Int; add a `return`"
        );
        assert!(diags.contains(&expected), "{name}: {diags:?}");
    }
    assert_eq!(diags.len(), 6, "{diags:?}");
}

#[test]
fn function_bodies_that_yield_a_value_are_accepted() {
    let src = r#"
fn a(x: Int) -> Int:
  x + 1

fn b(x: Int) -> Int:
  if x > 1:
    return 9
  return 0

fn c(x: Int) -> Int:
  if x > 1:
    1
  else:
    2

fn d(x: Int) -> Int:
  while true:
    if x > 0:
      return x

fn e(x: Int) -> Int:
  match x:
    1 -> 10
    _ -> 20

fn g():
  let z = 1

fn h() -> Unit:
  let z = 1
"#;
    assert_diags(src, &[]);
}
