//! An allocating loop inside FUSE code must not grow the native heap without limit: the heap is
//! collected at loop back-edges and user calls, not only when execution returns to Rust.

#[cfg(target_os = "linux")]
#[test]
fn allocating_loop_runs_within_a_memory_limit() {
    let dir = std::env::temp_dir().join(format!("fuse_native_gc_loop_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let source = dir.join("gc_loop.fuse");
    std::fs::write(
        &source,
        r#"fn pair_sum(i: Int) -> Int:
  let xs = [i, i + 1, i + 2]
  return xs[0] + xs[2]

fn churn(n: Int) -> Int:
  var i = 0
  var total = 0
  let keep = ["keep", "me"]
  while i < n:
    let xs = [i, i + 1]
    let s = "x${i}"
    total = total + xs[1] + pair_sum(i)
    i = i + 1
  return total + list.len(keep)

app "gc":
  print(churn(2000000))
"#,
    )
    .expect("write source");
    // 2M iterations allocate ~6M slots (about 2.5 GB uncollected); the limit is on address space.
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!(
            "ulimit -v 2000000; exec \"$0\" --run --backend native \"$1\""
        ))
        .arg(env!("CARGO_BIN_EXE_fusec"))
        .arg(&source)
        .output()
        .expect("run fusec");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "fusec failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // sum over i of (i+1) + (2i+2) = 3 * n(n-1)/2 + 3n, plus list.len(keep) = 2
    let expected = 3 * (2_000_000i64 * 1_999_999 / 2) + 3 * 2_000_000 + 2;
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        expected.to_string()
    );
}
