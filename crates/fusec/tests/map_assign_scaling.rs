//! F15: `m[k] = v` on the native backend is O(1) on the newest version of a map (persistent
//! map), and older versions keep their value (aliasing semantics match the AST backend).

use std::fs;
use std::process::Command;
use std::time::{Duration, Instant};

const ALIAS: &str = r#"
app "p":
  var a = {"x": 1}
  var b = a
  a["x"] = 2
  a["y"] = 3
  var c = b
  c["z"] = 4
  print(a["x"])
  print(a["y"])
  print(b["x"])
  print(b["y"])
  print(c["x"])
  print(c["z"])
"#;

const SCALE: &str = r#"
app "p":
  var m = {"k": 0}
  var i = 0
  while i < 20000:
    m["k"] = i
    m["a${i}"] = i
    i = i + 1
  print(m["k"])
"#;

fn run(backend: &str, name: &str, src: &str) -> (String, Duration) {
    let dir = std::env::temp_dir().join(format!("fuse_f15_{}_{}", std::process::id(), name));
    fs::create_dir_all(&dir).unwrap();
    let entry = dir.join("main.fuse");
    fs::write(&entry, src).unwrap();
    let start = Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_fusec"))
        .args(["--run", "--backend", backend])
        .arg(&entry)
        .output()
        .unwrap();
    let elapsed = start.elapsed();
    assert!(
        out.status.success(),
        "{backend}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    (String::from_utf8_lossy(&out.stdout).into_owned(), elapsed)
}

#[test]
fn map_assign_aliasing_parity() {
    let (ast, _) = run("ast", "alias", ALIAS);
    let (native, _) = run("native", "alias", ALIAS);
    assert_eq!(ast, native);
    assert_eq!(native, "2\n3\n1\nnull\n1\n4\n");
}

#[test]
fn map_assign_scales_natively() {
    let (out, elapsed) = run("native", "scale", SCALE);
    assert_eq!(out, "19999\n");
    assert!(
        elapsed < Duration::from_secs(5),
        "20000 map assignments took {elapsed:?}"
    );
}
