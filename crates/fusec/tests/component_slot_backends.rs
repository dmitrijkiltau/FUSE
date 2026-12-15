//! Component slots must render identically on the AST and native backends.

use std::process::Command;

const PROGRAM: &str = r#"
component Card:
  slot title: String = "untitled"
  return div(class="card"):
    html.text(slot.title)
    children

fn view() -> Html:
  return Card(class="outer"):
    title: "hello"
    Card():
      "body"

app "slots":
  print(html.render(view()))
"#;

fn render(backend: &str) -> String {
    let dir = std::env::temp_dir().join(format!("fuse_slots_{}_{backend}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("slots.fuse");
    std::fs::write(&path, PROGRAM).expect("write program");
    let output = Command::new(env!("CARGO_BIN_EXE_fusec"))
        .args(["--run", "--backend", backend])
        .arg(&path)
        .output()
        .expect("run fusec");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "{backend} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn slots_render_on_native_as_on_ast() {
    let ast = render("ast");
    assert!(ast.contains("hello") && ast.contains("untitled"), "{ast}");
    assert_eq!(render("native"), ast);
}
