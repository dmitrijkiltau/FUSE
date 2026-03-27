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
fn component_called_outside_html_context_emits_wrong_context() {
    assert_codes_include(
        r#"
component Greeting:
  return div(): "Hello"

fn build_page() -> Html:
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
