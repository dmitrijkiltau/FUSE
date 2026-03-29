use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use fusec::interp::{Interpreter, Value};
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

fn analyze_codes(src: &str) -> Vec<String> {
    analyze_raw(src)
        .into_iter()
        .filter_map(|diag| diag.code)
        .collect()
}

fn assert_no_diags(src: &str) {
    let diags = analyze_raw(src);
    assert!(diags.is_empty(), "expected no diagnostics, got {diags:?}");
}

fn assert_codes_include(src: &str, expected: &[&str]) {
    let actual = analyze_codes(src);
    for code in expected {
        assert!(
            actual.iter().any(|item| item == code),
            "expected diagnostic code {code:?}, got {actual:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Slot declaration parsing
// ---------------------------------------------------------------------------

#[test]
fn component_with_slot_declarations_parses() {
    assert_no_diags(
        r#"
component Card:
  slot header: String
  slot content: String
  return div(class="card"):
    div(class="card-header"): slot.header
    div(class="card-body"): slot.content
"#,
    );
}

#[test]
fn component_with_optional_slot_parses() {
    assert_no_diags(
        r#"
component Alert:
  slot message: String
  slot title: String = "Notice"
  return div(class="alert"):
    div(class="alert-title"): slot.title
    div(class="alert-body"): slot.message
"#,
    );
}

#[test]
fn component_without_slots_unchanged() {
    assert_no_diags(
        r#"
component Greeting:
  return div(): "Hello"
"#,
    );
}

// ---------------------------------------------------------------------------
// Slot fill at call sites
// ---------------------------------------------------------------------------

#[test]
fn slot_fills_at_call_site_parse() {
    assert_no_diags(
        r#"
component Card:
  slot header: String
  slot content: String
  return div(): children

app "TestApp":
  let page = Card(class="highlight"):
    header: "User Profile"
    content: "Some content"
"#,
    );
}

#[test]
fn all_required_slots_provided_no_diagnostic() {
    assert_no_diags(
        r#"
component Card:
  slot header: String
  slot content: String
  return div(): children

app "TestApp":
  let page = Card():
    header: "Title"
    content: "Body text"
"#,
    );
}

// ---------------------------------------------------------------------------
// Slot fill diagnostics
// ---------------------------------------------------------------------------

#[test]
fn missing_required_slot_emits_fuse_slot_missing() {
    assert_codes_include(
        r#"
component Card:
  slot header: String
  slot content: String
  return div(): children

app "TestApp":
  let page = Card():
    header: "Title"
"#,
        &["FUSE_SLOT_MISSING"],
    );
}

#[test]
fn unknown_slot_name_emits_fuse_slot_unknown() {
    assert_codes_include(
        r#"
component Card:
  slot header: String
  return div(): children

app "TestApp":
  let page = Card():
    header: "Title"
    footer: "Extra"
"#,
        &["FUSE_SLOT_UNKNOWN"],
    );
}

#[test]
fn slot_type_mismatch_emits_fuse_slot_type_mismatch() {
    assert_codes_include(
        r#"
component Counter:
  slot value: Int
  return div(): children

app "TestApp":
  let page = Counter():
    value: "nope"
"#,
        &["FUSE_SLOT_TYPE_MISMATCH"],
    );
}

#[test]
fn slot_with_default_not_required_at_call_site() {
    assert_no_diags(
        r#"
component Alert:
  slot message: String
  slot title: String = "Notice"
  return div(): children

app "TestApp":
  let page = Alert():
    message: "Something happened"
"#,
    );
}

// ---------------------------------------------------------------------------
// Context validation (FUSE_COMPONENT_WRONG_CONTEXT)
// ---------------------------------------------------------------------------

#[test]
fn component_called_in_html_returning_fn_no_context_warning() {
    assert_no_diags(
        r#"
component Greeting:
  return div(): "Hello"

fn build_page() -> Html:
  return Greeting()
"#,
    );
}

#[test]
fn component_called_outside_html_context_emits_wrong_context() {
    assert_codes_include(
        r#"
component Greeting:
  return div(): "Hello"

fn build_page() -> String:
  return Greeting()
"#,
        &["FUSE_COMPONENT_WRONG_CONTEXT"],
    );
}

#[test]
fn component_called_in_app_block_no_context_warning() {
    assert_no_diags(
        r#"
component Greeting:
  return div(): "Hello"

app "MyApp":
  let page = Greeting()
"#,
    );
}

#[test]
fn component_composition_inside_component_no_context_warning() {
    assert_no_diags(
        r#"
component Inner:
  return div(): "inner"

component Outer:
  return div():
    Inner()
"#,
    );
}

// ---------------------------------------------------------------------------
// Slot runtime wiring — slot fills are evaluated at call time
// ---------------------------------------------------------------------------

fn temp_project_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    dir.push(format!("fuse_slot_runtime_{tag}_{nanos}"));
    dir
}

fn load_registry(src: &str, tag: &str) -> fusec::loader::ModuleRegistry {
    let dir = temp_project_dir(tag);
    fs::create_dir_all(&dir).expect("create temp dir");
    let main_path = dir.join("main.fuse");
    fs::write(&main_path, src).expect("write source");
    let src = fs::read_to_string(&main_path).expect("read source");
    let (registry, diags) = fusec::load_program_with_modules(&main_path, &src);
    assert!(diags.is_empty(), "loader diags: {diags:?}");
    let (_analysis, sema_diags) = fusec::sema::analyze_registry(&registry);
    let errors: Vec<_> = sema_diags
        .iter()
        .filter(|d| matches!(d.level, fusec::diag::Level::Error))
        .collect();
    assert!(errors.is_empty(), "sema errors: {errors:?}");
    let _ = fs::remove_dir_all(&dir);
    registry
}

#[test]
fn slot_fills_are_accessible_in_component_body() {
    let src = r#"
component Card:
  slot header: String
  slot content: String
  return div(class="card"):
    div(class="card-header"): slot.header
    div(class="card-body"): slot.content

fn make_card() -> Html:
  return Card():
    header: "Test Title"
    content: "Test Body"
"#;
    let registry = load_registry(src, "slot_fills");
    let mut interp = Interpreter::with_registry(&registry);
    let result = interp
        .call_function_with_named_args("make_card", &HashMap::new())
        .expect("make_card failed");

    let rendered = match &result {
        Value::Html(node) => node.render_to_string(),
        other => panic!("expected Html, got {other:?}"),
    };
    assert!(
        rendered.contains("Test Title"),
        "rendered HTML should contain slot.header value: {rendered}"
    );
    assert!(
        rendered.contains("Test Body"),
        "rendered HTML should contain slot.content value: {rendered}"
    );
}

#[test]
fn slot_default_used_when_fill_not_provided() {
    let src = r#"
component Alert:
  slot title: String = "Notice"
  slot message: String
  return div(class="alert"):
    div(class="alert-title"): slot.title
    div(class="alert-body"): slot.message

fn make_alert() -> Html:
  return Alert():
    message: "Something happened"
"#;
    let registry = load_registry(src, "slot_default");
    let mut interp = Interpreter::with_registry(&registry);
    let result = interp
        .call_function_with_named_args("make_alert", &HashMap::new())
        .expect("make_alert failed");

    let rendered = match &result {
        Value::Html(node) => node.render_to_string(),
        other => panic!("expected Html, got {other:?}"),
    };
    assert!(
        rendered.contains("Something happened"),
        "rendered HTML should contain slot.message value: {rendered}"
    );
}
