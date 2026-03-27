use fusec::diag::{Diag, Level};
use fusec::{parse_source, sema};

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
