//! F10 (RFC 0017 section 8): appending to a list that is stored in a record is quadratic, because
//! the record keeps a second reference and the next `+` copies the whole list. This is an
//! expected failure kept visible: it blocks a FUSE parser (state in records), not the lexer
//! (which keeps its lists in locals). Run with `--ignored`; remove the `#[ignore]` when fixed.

use std::fs;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const ELEMENTS: u32 = 8000;
const BUDGET: Duration = Duration::from_secs(5);

const PROGRAM: &str = r#"
type St:
  toks: List<Int>
  n: Int

app "p":
  var st = St(toks=[], n=0)
  var i = 0
  while i < 8000:
    st = St(toks=st.toks + [i], n=st.n + 1)
    i = i + 1
  print(list.len(st.toks))
"#;

#[test]
#[ignore = "F10: quadratic list append through a record field (RFC 0017 section 8)"]
fn list_in_record_append_scales() {
    let dir = std::env::temp_dir().join(format!("fuse_f10_{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create dir");
    let entry = dir.join("main.fuse");
    fs::write(&entry, PROGRAM).expect("write program");
    for backend in ["ast", "native"] {
        let start = Instant::now();
        let mut child = Command::new(env!("CARGO_BIN_EXE_fusec"))
            .args(["--run", "--backend", backend])
            .arg(&entry)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn fusec");
        // A quadratic run takes far longer than the budget; stop it instead of waiting.
        let finished = loop {
            if child.try_wait().expect("poll").is_some() {
                break true;
            }
            if start.elapsed() > BUDGET * 3 {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let elapsed = start.elapsed();
        assert!(
            finished && elapsed <= BUDGET,
            "{backend}: {ELEMENTS} appends through a record field took {elapsed:?} (budget {BUDGET:?})"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}
