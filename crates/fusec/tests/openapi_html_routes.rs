//! `Html` routes are described as `text/html`; other responses stay `application/json`.

use std::process::Command;

use fuse_rt::json::{self, JsonValue};

const PROGRAM: &str = r#"
requires network

type Missing:
  message: String

service Pages at "/":
  get "/page" -> Html:
    return html.raw("<p></p>")

  get "/fallible" -> Html!Missing:
    return html.raw("<p></p>")

  get "/data" -> String:
    return "ok"

app "docs":
  serve(3000)
"#;

fn get<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    match value {
        JsonValue::Object(map) => map.get(key).unwrap_or_else(|| panic!("missing key {key}")),
        _ => panic!("expected object at {key}"),
    }
}

fn media_types(spec: &JsonValue, path: &str, status: &str) -> Vec<String> {
    let response = get(get(get(get(spec, "paths"), path), "get"), "responses");
    match get(get(response, status), "content") {
        JsonValue::Object(map) => map.keys().cloned().collect(),
        _ => panic!("content is not an object"),
    }
}

#[test]
fn html_success_responses_use_text_html() {
    let path = std::env::temp_dir().join(format!("fuse_openapi_html_{}.fuse", std::process::id()));
    std::fs::write(&path, PROGRAM).expect("write program");
    let output = Command::new(env!("CARGO_BIN_EXE_fusec"))
        .arg("--openapi")
        .arg(&path)
        .output()
        .expect("run fusec");
    let _ = std::fs::remove_file(&path);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let spec = json::decode(&String::from_utf8_lossy(&output.stdout)).expect("valid json");

    for route in ["/page", "/fallible"] {
        assert_eq!(media_types(&spec, route, "200"), ["text/html"], "{route}");
        assert_eq!(media_types(&spec, route, "default"), ["application/json"]);
    }
    assert_eq!(media_types(&spec, "/data", "200"), ["application/json"]);
}
