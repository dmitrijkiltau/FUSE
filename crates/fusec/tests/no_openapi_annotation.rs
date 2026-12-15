use fusec::{loader, openapi, sema};

// ── helpers ───────────────────────────────────────────────────────────────────

/// Collect all diagnostic codes from loading + sema analysis.
fn all_codes(src: &str) -> Vec<String> {
    let path = std::path::Path::new("test.fuse");
    let (registry, load_diags) = loader::load_program_with_modules(path, src);
    let (_analysis, sema_diags) = sema::analyze_registry(&registry);
    let mut codes: Vec<String> = load_diags
        .iter()
        .chain(sema_diags.iter())
        .filter_map(|d| d.code.clone())
        .collect();
    codes.sort();
    codes
}

/// Assert no error-level diagnostics across load + sema.
fn assert_clean(src: &str) {
    let path = std::path::Path::new("test.fuse");
    let (registry, load_diags) = loader::load_program_with_modules(path, src);
    let (_analysis, sema_diags) = sema::analyze_registry(&registry);
    let errors: Vec<_> = load_diags
        .iter()
        .chain(sema_diags.iter())
        .filter(|d| matches!(d.level, fusec::diag::Level::Error))
        .collect();
    if !errors.is_empty() {
        let msgs: Vec<_> = errors.iter().map(|d| d.message.as_str()).collect();
        panic!("expected no errors, got:\n{}", msgs.join("\n"));
    }
}

fn assert_diag_codes(src: &str, expected: &[&str]) {
    let actual = all_codes(src);
    let mut expected_sorted: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    expected_sorted.sort();
    assert_eq!(actual, expected_sorted);
}

/// Parse OpenAPI JSON and return the set of route paths present.
fn openapi_paths(src: &str) -> Vec<String> {
    let path = std::path::Path::new("test.fuse");
    let (registry, load_diags) = loader::load_program_with_modules(path, src);
    if load_diags
        .iter()
        .any(|d| matches!(d.level, fusec::diag::Level::Error))
    {
        panic!(
            "load errors: {}",
            load_diags
                .iter()
                .map(|d| d.message.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    let json_str = openapi::generate_openapi(&registry).expect("openapi generation failed");
    // Extract path keys from the "paths" object.
    // We do a simple scan: look for keys under "paths" by finding `"paths":` and
    // collecting top-level keys.
    let mut paths = Vec::new();
    // Use the built-in JSON decoder: find all path keys via simple string search.
    // The generated JSON has "paths": { "/foo": {...}, ... }
    // We parse by looking for the paths object manually.
    if let Some(start) = json_str.find("\"paths\":") {
        let after = &json_str[start + 8..];
        // Collect all top-level string keys in this object.
        let mut depth = 0i32;
        let mut in_string = false;
        let mut key_start: Option<usize> = None;
        let chars: Vec<char> = after.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if in_string {
                if c == '\\' {
                    i += 1; // skip escaped char
                } else if c == '"' {
                    in_string = false;
                    if depth == 1 {
                        if let Some(ks) = key_start.take() {
                            let key: String = chars[ks..i].iter().collect();
                            paths.push(key);
                        }
                    }
                }
            } else {
                match c {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    '"' if depth == 1 => {
                        in_string = true;
                        key_start = Some(i + 1);
                    }
                    '"' => {
                        in_string = true;
                    }
                    _ => {}
                }
            }
            i += 1;
        }
    }
    paths.sort();
    paths
}

// ── happy path ────────────────────────────────────────────────────────────────

#[test]
fn no_openapi_route_compiles_cleanly() {
    assert_clean(
        r#"
service Notes at "/":
  @no_openapi
  get "/fragment" -> String:
    return "ok"
"#,
    );
}

#[test]
fn no_openapi_combined_with_regular_routes_clean() {
    assert_clean(
        r#"
service Notes at "/":
  get "/notes" -> String:
    return "list"

  @no_openapi
  get "/notes/row" -> String:
    return "row"
"#,
    );
}

#[test]
fn no_openapi_on_post_with_form_clean() {
    assert_clean(
        r#"
type NoteCreate:
  title: String

service Notes at "/":
  @no_openapi
  post "/notes" form NoteCreate -> String:
    return form.title
"#,
    );
}

#[test]
fn no_openapi_on_all_verbs_clean() {
    assert_clean(
        r#"
service Notes at "/":
  @no_openapi
  get "/a" -> String:
    return "a"

  @no_openapi
  post "/b" -> String:
    return "b"

  @no_openapi
  put "/c" -> String:
    return "c"

  @no_openapi
  patch "/d" -> String:
    return "d"

  @no_openapi
  delete "/e" -> String:
    return "e"
"#,
    );
}

// ── OpenAPI exclusion ─────────────────────────────────────────────────────────

#[test]
fn no_openapi_route_absent_from_openapi_output() {
    let paths = openapi_paths(
        r#"
service Notes at "/":
  get "/notes" -> String:
    return "list"

  @no_openapi
  get "/notes/row" -> String:
    return "row"
"#,
    );
    assert!(
        paths.contains(&"/notes".to_string()),
        "expected /notes in OpenAPI paths, got: {paths:?}"
    );
    assert!(
        !paths.contains(&"/notes/row".to_string()),
        "expected /notes/row to be absent from OpenAPI paths, got: {paths:?}"
    );
}

#[test]
fn all_no_openapi_routes_produce_empty_paths() {
    let paths = openapi_paths(
        r#"
service Notes at "/":
  @no_openapi
  get "/fragment" -> String:
    return "frag"
"#,
    );
    assert!(
        paths.is_empty(),
        "expected no paths in OpenAPI output, got: {paths:?}"
    );
}

#[test]
fn unannotated_routes_unaffected_by_annotation_on_sibling() {
    let paths = openapi_paths(
        r#"
service Api at "/api":
  get "/users" -> String:
    return "users"

  @no_openapi
  get "/users/fragment" -> String:
    return "frag"

  post "/users" -> String:
    return "created"
"#,
    );
    assert!(
        paths.contains(&"/api/users".to_string()),
        "expected /api/users, got: {paths:?}"
    );
    assert!(
        paths.contains(&"/api/users".to_string()),
        "expected /api/users POST, got: {paths:?}"
    );
    assert!(
        !paths.contains(&"/api/users/fragment".to_string()),
        "expected /api/users/fragment absent, got: {paths:?}"
    );
}

// ── FUSE_ANNOTATION_WRONG_CONTEXT ─────────────────────────────────────────────

#[test]
fn no_openapi_on_let_stmt_emits_wrong_context() {
    assert_diag_codes(
        r#"
service Notes at "/":
  get "/notes" -> String:
    @no_openapi
    let x = "hello"
    return x
"#,
        &["FUSE_ANNOTATION_WRONG_CONTEXT"],
    );
}

#[test]
fn no_openapi_on_expr_stmt_emits_wrong_context() {
    assert_diag_codes(
        r#"
service Notes at "/":
  get "/notes" -> String:
    @no_openapi
    return "ok"
"#,
        &["FUSE_ANNOTATION_WRONG_CONTEXT"],
    );
}

// ── FUSE_ANNOTATION_NO_ARGS ───────────────────────────────────────────────────

#[test]
fn no_openapi_with_string_arg_emits_no_args() {
    assert_diag_codes(
        r#"
service Notes at "/":
  @no_openapi("extra")
  get "/fragment" -> String:
    return "ok"
"#,
        &["FUSE_ANNOTATION_NO_ARGS"],
    );
}

#[test]
fn no_openapi_with_empty_parens_emits_no_args() {
    assert_diag_codes(
        r#"
service Notes at "/":
  @no_openapi()
  get "/fragment" -> String:
    return "ok"
"#,
        &["FUSE_ANNOTATION_NO_ARGS"],
    );
}

// ── annotated routes still compile and type-check ────────────────────────────

#[test]
fn no_openapi_route_body_is_type_checked() {
    // Type error inside the annotated route body should still be reported.
    let path = std::path::Path::new("test.fuse");
    let (registry, load_diags) = loader::load_program_with_modules(
        path,
        r#"
service Notes at "/":
  @no_openapi
  get "/fragment" -> Int:
    return "not an int"
"#,
    );
    let (_analysis, sema_diags) = sema::analyze_registry(&registry);
    let errors: Vec<_> = load_diags
        .iter()
        .chain(sema_diags.iter())
        .filter(|d| matches!(d.level, fusec::diag::Level::Error))
        .collect();
    assert!(
        !errors.is_empty(),
        "expected a type error inside @no_openapi route body"
    );
}
