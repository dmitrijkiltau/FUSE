//! `xs[i] = v` on the native backend is O(1) on the newest version of a list (persistent
//! list), and older versions keep their items (aliasing semantics match the AST backend).

use std::fs;
use std::process::Command;
use std::time::{Duration, Instant};

const ALIAS: &str = r#"
app "p":
  var a = [1, 2, 3]
  var b = a
  a[0] = 10
  a[2] = 30
  var c = b
  c[1] = 20
  var d = a + [4]
  a[1] = 99
  print(a)
  print(b)
  print(c)
  print(d)
  print(list.len(a))
"#;

const NESTED: &str = r#"
type St:
  xs: List<Int>

app "p":
  var grid = [[1, 2], [3, 4]]
  var snap = grid
  grid[1] = [7, 8, 9]
  var st = St(xs=[1, 2, 3])
  var old = st.xs
  st.xs[0] = 5
  print(grid)
  print(snap)
  print(st.xs)
  print(old)
"#;

const SCALE: &str = r#"
app "p":
  var xs = [0]
  var i = 0
  while i < 20000:
    xs = xs + [i]
    i = i + 1
  i = 0
  while i < 20000:
    xs[i] = i * 2
    i = i + 1
  print(xs[19999])
"#;

fn run(backend: &str, name: &str, src: &str) -> (String, Duration) {
    let dir = std::env::temp_dir().join(format!("fuse_lset_{}_{}", std::process::id(), name));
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
fn list_assign_aliasing_parity() {
    for (name, src) in [("alias", ALIAS), ("nested", NESTED)] {
        let (ast, _) = run("ast", name, src);
        let (native, _) = run("native", name, src);
        assert_eq!(ast, native, "{name}");
    }
    let (native, _) = run("native", "alias", ALIAS);
    assert_eq!(
        native,
        "[10, 99, 30]\n[1, 2, 3]\n[1, 20, 3]\n[10, 2, 30, 4]\n3\n"
    );
}

#[test]
fn list_assign_scales_natively() {
    let (out, elapsed) = run("native", "scale", SCALE);
    assert_eq!(out, "39998\n");
    assert!(
        elapsed < Duration::from_secs(5),
        "20000 list assignments took {elapsed:?}"
    );
}
