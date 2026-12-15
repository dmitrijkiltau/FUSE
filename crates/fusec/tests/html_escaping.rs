//! Text nodes and attribute values are escaped on render; `html.raw` is not.

use std::process::Command;

const PROGRAM: &str = r#"
fn view(input: String) -> Html:
  return div(title=input):
    html.text(input)
    html.raw("<hr>")
    script():
      "a && b </script><i>"

app "escape":
  print(html.render(view("<b a=\"1\">&")))
"#;

const EXPECTED: &str = r#"<div title="&lt;b a=&quot;1&quot;&gt;&amp;">&lt;b a=&quot;1&quot;&gt;&amp;<hr><script>a && b <\/script><i></script></div>"#;

#[test]
fn render_escapes_text_and_attributes_on_both_backends() {
    let dir = std::env::temp_dir().join(format!("fuse_escape_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("escape.fuse");
    std::fs::write(&path, PROGRAM).expect("write program");
    for backend in ["ast", "native"] {
        let output = Command::new(env!("CARGO_BIN_EXE_fusec"))
            .args(["--run", "--backend", backend])
            .arg(&path)
            .output()
            .expect("run fusec");
        assert!(
            output.status.success(),
            "{backend} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.trim_end(), EXPECTED, "{backend}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
