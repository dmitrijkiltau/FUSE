//! Component calls and slots, local and imported, must behave the same on every backend.

use std::path::{Path, PathBuf};
use std::process::Command;

const COMPONENTS: &str = r#"
fn fallback() -> Html:
  return em():
    "local default"

component Plain:
  return div(attrs):
    children

component Card:
  slot head: Html = fallback()
  slot title: String = "untitled"
  return section(attrs):
    slot.head
    html.text(slot.title)
    children

component Item(label: String):
  return li(attrs):
    html.text(label)
"#;

const MAIN: &str = r#"
import { Plain, Card, Item } from "./components"
import Ui from "./components"

component Local:
  slot head: Html = html.raw("-")
  return div():
    slot.head

fn view() -> Html:
  return Plain():
    Plain(class="attrs-only")
    Plain(class="attrs"):
      "block"
    Card()
    Card(class="filled"):
      head: html.raw("<b>H</b>")
      title: "hello"
      "body"
    Item(label="named" class="item")
    Ui.Plain(class="alias"):
      "a"
    Ui.Card():
      title: "via alias"
    Local():
      head: html.raw("<i>nested</i>")
    Local()

app "slots":
  print(html.render(view()))
"#;

const EXPECTED: &str = concat!(
    r#"<div>"#,
    r#"<div class="attrs-only"></div>"#,
    r#"<div class="attrs">block</div>"#,
    r#"<section><em>local default</em>untitled</section>"#,
    r#"<section class="filled"><b>H</b>hellobody</section>"#,
    r#"<li class="item">named</li>"#,
    r#"<div class="alias">a</div>"#,
    r#"<section><em>local default</em>via alias</section>"#,
    r#"<div><i>nested</i></div>"#,
    r#"<div>-</div>"#,
    r#"</div>"#,
);

fn project(label: &str, main: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("fuse_slots_{}_{label}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    std::fs::write(dir.join("components.fuse"), COMPONENTS).expect("write components");
    let path = dir.join("main.fuse");
    std::fs::write(&path, main).expect("write main");
    (dir, path)
}

fn fusec(args: &[&str], path: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_fusec"))
        .args(args)
        .arg(path)
        .output()
        .expect("run fusec")
}

#[test]
fn imported_components_render_the_same_on_ast_and_native() {
    let (dir, path) = project("render", MAIN);
    let check = fusec(&["--check"], &path);
    assert!(
        check.status.success(),
        "check failed: {}",
        String::from_utf8_lossy(&check.stderr)
    );
    for backend in ["ast", "native"] {
        let output = fusec(&["--run", "--backend", backend], &path);
        assert!(
            output.status.success(),
            "{backend} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim_end(),
            EXPECTED,
            "{backend}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn imported_component_slot_fills_are_checked() {
    let cases = [
        (
            "unknown",
            "  return Card():\n    nope: \"x\"",
            "has no slot named `nope`",
        ),
        (
            "mismatch",
            "  return Card():\n    title: 3",
            "slot `title` expects String",
        ),
        (
            "alias",
            "  return Ui.Card():\n    head: \"x\"",
            "slot `head` expects Html",
        ),
        (
            "non_component",
            "  return helper():\n    title: \"x\"",
            "slot fills are only valid in component calls",
        ),
    ];
    for (label, body, expected) in cases {
        let main = format!(
            "import {{ Card }} from \"./components\"\nimport Ui from \"./components\"\n\n\
             fn helper() -> Html:\n  return html.raw(\"\")\n\n\
             fn view() -> Html:\n{body}\n"
        );
        let (dir, path) = project(label, &main);
        let output = fusec(&["--check"], &path);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{label}: check passed");
        assert!(stderr.contains(expected), "{label}: {stderr}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
