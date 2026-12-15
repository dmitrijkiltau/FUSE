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
    let mut out: Vec<String> = analyze_raw(src)
        .into_iter()
        .filter_map(|diag| diag.code)
        .collect();
    out.sort();
    out
}

fn assert_clean(src: &str) {
    let diags = analyze_raw(src);
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| matches!(d.level, fusec::diag::Level::Error))
        .collect();
    if !errors.is_empty() {
        let msgs: Vec<_> = errors.iter().map(|d| d.message.as_str()).collect();
        panic!("expected no errors, got:\n{}", msgs.join("\n"));
    }
}

fn assert_diag_codes(src: &str, expected: &[&str]) {
    let actual = analyze_codes(src);
    let mut expected_sorted: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    expected_sorted.sort();
    assert_eq!(actual, expected_sorted);
}

fn assert_has_message(src: &str, fragment: &str) {
    let diags = analyze_raw(src);
    let found = diags.iter().any(|d| d.message.contains(fragment));
    if !found {
        let msgs: Vec<_> = diags.iter().map(|d| d.message.as_str()).collect();
        panic!(
            "expected a diagnostic containing {:?}, got:\n{}",
            fragment,
            msgs.join("\n")
        );
    }
}

// ── happy path ───────────────────────────────────────────────────────────────

#[test]
fn form_basic_flat_type() {
    assert_clean(
        r#"
type NoteCreate:
  title: String
  done: Bool

service Notes at "/notes":
  post "/create" form NoteCreate -> String:
    return form.title
"#,
    );
}

#[test]
fn form_with_optional_field() {
    assert_clean(
        r#"
type ContactForm:
  name: String
  email: String?

service Contacts at "/c":
  post "/" form ContactForm -> String:
    return form.name
"#,
    );
}

#[test]
fn form_with_int_and_bool_fields() {
    assert_clean(
        r#"
type SearchForm:
  query: String
  page: Int
  active: Bool

service Search at "/s":
  post "/" form SearchForm -> String:
    return form.query
"#,
    );
}

#[test]
fn form_identifier_in_scope() {
    // `form` identifier must be accessible in the handler body
    assert_clean(
        r#"
type LoginForm:
  username: String
  password: String

service Auth at "/auth":
  post "/login" form LoginForm -> String:
    let u = form.username
    return u
"#,
    );
}

// ── FUSE_FORM_BODY_CONFLICT ───────────────────────────────────────────────────

#[test]
fn rejects_form_and_body_together() {
    let src = r#"
type Payload:
  name: String

service S at "/s":
  post "/" body Payload form Payload -> String:
    return "x"
"#;
    assert_diag_codes(src, &["FUSE_FORM_BODY_CONFLICT"]);
}

// ── FUSE_FORM_UNSUPPORTED_TYPE ────────────────────────────────────────────────

#[test]
fn rejects_list_field_in_form_type() {
    let src = r#"
type BadForm:
  tags: List<String>

service S at "/s":
  post "/" form BadForm -> String:
    return "x"
"#;
    assert_diag_codes(src, &["FUSE_FORM_UNSUPPORTED_TYPE"]);
}

#[test]
fn rejects_nested_type_field_in_form_type() {
    let src = r#"
type Inner:
  value: String

type Outer:
  inner: Inner

service S at "/s":
  post "/" form Outer -> String:
    return "x"
"#;
    assert_diag_codes(src, &["FUSE_FORM_UNSUPPORTED_TYPE"]);
}

#[test]
fn rejects_result_field_in_form_type() {
    let src = r#"
type ErrType:
  msg: String

type BadForm:
  value: String!ErrType

service S at "/s":
  post "/" form BadForm -> String:
    return "x"
"#;
    assert_diag_codes(src, &["FUSE_FORM_UNSUPPORTED_TYPE"]);
}

// ── type constraint ───────────────────────────────────────────────────────────

#[test]
fn rejects_primitive_as_form_type() {
    assert_has_message(
        r#"
service S at "/s":
  post "/" form String -> String:
    return "x"
"#,
        "declared struct type",
    );
}
