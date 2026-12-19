//! RFC 0017 level 1 on AOT: the AOT-built FUSE lexer prints the same canonical token dump as
//! `lexer.rs` for every checked-in `.fuse` file and the level-2 corpus. The AST and native
//! backends are covered by `crates/fusec/tests/bootstrap_lexer_parity.rs`.
//!
//! `bootstrap_lexer_latency` (`#[ignore]`d) prints the gate G2 latency report:
//! `scripts/cargo_env.sh cargo test --release -p fuse --test bootstrap_lexer_aot -- --ignored --nocapture`

#[path = "../../fusec/tests/support/token_dump.rs"]
mod token_dump;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fusec::diag::Diagnostics;
use fusec::interp::{Interpreter, Value};
use fusec::native::{NativeVm, compile_registry};

/// The FUSE lexer, embedded in `fusec` (RFC 0018).
const LEXER_SOURCE: &str = "crates/fusec/src/lexer.fuse";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn repo_fuse_files(root: &Path) -> Vec<String> {
    let output = Command::new("git")
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "*.fuse",
        ])
        .current_dir(root)
        .output()
        .expect("run git ls-files");
    assert!(output.status.success(), "git ls-files failed");
    String::from_utf8(output.stdout)
        .expect("utf-8 paths")
        .lines()
        .map(str::to_string)
        .collect()
}

/// Release AOT build of `bootstrap/lexer/<entry>`; returns the project directory and the binary.
fn build_aot_lexer(root: &Path, entry: &str, app: &str) -> (PathBuf, PathBuf) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "fuse_bootstrap_{app}_{}_{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create project dir");
    // The entry imports the lexer by its repository path; the project directory holds both side
    // by side.
    fs::copy(root.join(LEXER_SOURCE), dir.join("lexer.fuse")).expect("copy lexer");
    let entry_src =
        fs::read_to_string(root.join("bootstrap/lexer").join(entry)).expect("read entry");
    let entry_src = entry_src.replace("\"../../crates/fusec/src/lexer\"", "\"./lexer\"");
    fs::write(dir.join(entry), entry_src).expect("write entry");
    fs::write(
        dir.join("fuse.toml"),
        format!("[package]\nentry = \"{entry}\"\napp = \"{app}\"\n"),
    )
    .expect("write fuse.toml");

    let build = Command::new(env!("CARGO_BIN_EXE_fuse"))
        .args(["build", "--release", "--color", "never", "--manifest-path"])
        .arg(&dir)
        .output()
        .expect("run fuse build");
    assert!(
        build.status.success(),
        "build stderr: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let binary = dir.join(".fuse").join("build").join(if cfg!(windows) {
        "program.aot.exe"
    } else {
        "program.aot"
    });
    assert!(binary.exists(), "expected {}", binary.display());
    (dir, binary)
}

#[test]
fn aot_lexer_matches_lexer_rs() {
    let root = repo_root();
    let (dir, binary) = build_aot_lexer(&root, "dump.fuse", "lexer_dump");

    let mut paths = repo_fuse_files(&root);
    let mut corpus: Vec<String> = fs::read_dir(root.join("bootstrap/lexer/corpus"))
        .expect("corpus directory")
        .map(|entry| {
            format!(
                "bootstrap/lexer/corpus/{}",
                entry.expect("entry").file_name().to_string_lossy()
            )
        })
        .collect();
    corpus.sort();
    paths.extend(corpus);
    paths.dedup();
    assert!(
        paths.len() >= 80,
        "expected files and corpus, got {}",
        paths.len()
    );

    // One process covers every input; a built binary reads its inputs from the environment.
    let list = dir.join("files.txt");
    fs::write(
        &list,
        paths.iter().map(|p| format!("{p}\n")).collect::<String>(),
    )
    .expect("write list");
    let output = Command::new(&binary)
        .env("LEXER_DUMP_LIST", &list)
        .current_dir(&root)
        .output()
        .expect("run aot lexer");
    assert!(
        output.status.success(),
        "aot stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let aot = String::from_utf8(output.stdout).expect("utf-8 dump");

    let mut expected = String::new();
    for path in &paths {
        let src = fs::read_to_string(root.join(path)).expect("read source");
        expected.push_str(&format!("=== {path}\n{}", token_dump::dump(&src)));
    }
    if aot != expected {
        let at = aot
            .lines()
            .zip(expected.lines())
            .position(|(a, e)| a != e)
            .unwrap_or_else(|| aot.lines().count().min(expected.lines().count()));
        let case = expected
            .lines()
            .take(at + 1)
            .filter(|l| l.starts_with("=== "))
            .last();
        panic!(
            "aot differs from lexer.rs at line {at} ({case:?}): aot={:?} rust={:?}",
            aot.lines().nth(at),
            expected.lines().nth(at)
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

/// Sources the LSP lexes inside the budgets of `crates/fusec/tests/lsp_perf_reliability.rs`.
fn latency_inputs(root: &Path) -> Vec<(&'static str, String)> {
    let mut large: String = (0..700)
        .map(|i| format!("fn f{i:04}(value: Int) -> Int:\n  return value + {i}\n\n"))
        .collect();
    large.push_str(
        "fn keep(value: Int) -> Int:\n  let a = f0001(value)\n  let b = f0002(a)\n  return b\n\
         \nfn keep2(value: Int) -> Int:\n  let next = keep(value)\n  return next\n",
    );
    let edit = "import m0 from \"./file_00\"\nimport m1 from \"./file_01\"\n\nfn main():\n  \
                let a = m0.f0_a(1)\n  let b = m1.f1_b(a)\n  print(b)\n\
                \nfn extra(x: Int) -> Int:\n  return x + 99\n";
    let own = fs::read_to_string(root.join(LEXER_SOURCE)).expect("read lexer");
    vec![
        ("`${x}` fragment", "x".to_string()),
        ("50-file edit", edit.to_string()),
        ("lexer.fuse", own),
        ("large-file edit", large),
    ]
}

/// Median of repeated calls: at least 3, then until one second has passed or 2,000 calls.
fn median_ms(mut call: impl FnMut()) -> f64 {
    call();
    let begin = Instant::now();
    let mut samples = Vec::new();
    while samples.len() < 3 || (begin.elapsed() < Duration::from_secs(1) && samples.len() < 2000) {
        let start = Instant::now();
        call();
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    samples.sort_by(f64::total_cmp);
    samples[samples.len() / 2]
}

fn token_count(result: &Value) -> usize {
    let Value::Struct { fields, .. } = result else {
        panic!("lex returned {result:?}");
    };
    match fields.get("tokens") {
        Some(Value::List(tokens)) => tokens.len(),
        other => panic!("tokens: {other:?}"),
    }
}

/// Resident memory of this process in MB (Linux only).
fn resident_mb() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
    Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? / 1024)
}

/// RFC 0017 gate G2. AST and native run in this process through the API a compiler would use, so
/// their times include converting the source and the tokens; AOT times `lex` inside `bench.fuse`.
#[test]
#[ignore = "measurement, not a check; run in release with --nocapture"]
fn bootstrap_lexer_latency() {
    let root = repo_root();
    let path = root.join(LEXER_SOURCE);
    let src = fs::read_to_string(&path).expect("read lexer");

    let start = Instant::now();
    let (registry, diags) = fusec::load_program_with_modules(&path, &src);
    assert!(diags.is_empty(), "{diags:?}");
    let program = compile_registry(&registry).expect("compile lexer");
    let mut native = NativeVm::new(&program);
    native
        .call_function("lex", vec![Value::String(String::new())])
        .expect("first native call");
    let native_ready = start.elapsed();
    let mut ast = Interpreter::with_registry(&registry);
    let (dir, binary) = build_aot_lexer(&root, "bench.fuse", "lexer_bench");

    println!(
        "native load + compile + first call: {:.0} ms",
        native_ready.as_secs_f64() * 1000.0
    );
    println!("| Input | Bytes | Tokens | Rust ms | lex() ms | AST ms | Native ms | AOT ms |");
    println!("|---|---|---|---|---|---|---|---|");
    for (name, src) in latency_inputs(&root) {
        let mut tokens = 0;
        let rust = median_ms(|| {
            let mut diags = Diagnostics::default();
            tokens = std::hint::black_box(fusec::lexer::lex_seed(&src, &mut diags)).len();
        });
        // `lexer::lex`: the FUSE lexer (the Rust lexer with `--features seed-lexer`) reading its
        // result off the native heap (RFC 0018 phase 3).
        let lex_ms = median_ms(|| {
            let mut diags = Diagnostics::default();
            let found = std::hint::black_box(fusec::lexer::lex(&src, &mut diags)).len();
            assert_eq!(found, tokens, "lex() {name}");
        });
        let ast_ms = median_ms(|| {
            let args = HashMap::from([("src".to_string(), Value::String(src.clone()))]);
            let result = ast
                .call_function_with_named_args("lex", &args)
                .expect("ast lex");
            assert_eq!(token_count(&result), tokens, "ast {name}");
        });
        let native_ms = median_ms(|| {
            let result = native
                .call_function("lex", vec![Value::String(src.clone())])
                .expect("native lex");
            assert_eq!(token_count(&result), tokens, "native {name}");
        });

        let input = dir.join("input.txt");
        fs::write(&input, &src).expect("write input");
        // `time.now` has millisecond resolution, so small inputs need many iterations.
        let iterations = (20_000 / src.len()).clamp(3, 200);
        // Median of five processes: one stalled run would dominate a single total.
        let mut runs: Vec<usize> = (0..5)
            .map(|_| {
                let output = Command::new(&binary)
                    .env("LEXER_BENCH_PATH", &input)
                    .env("LEXER_BENCH_ITERATIONS", iterations.to_string())
                    .output()
                    .expect("run aot bench");
                let stdout = String::from_utf8_lossy(&output.stdout);
                let fields: Vec<usize> = stdout
                    .split_whitespace()
                    .filter_map(|f| f.parse().ok())
                    .collect();
                assert!(
                    output.status.success() && fields.len() == 3,
                    "aot bench: {stdout}"
                );
                assert_eq!(fields[1], tokens, "aot {name}");
                fields[2]
            })
            .collect();
        runs.sort_unstable();
        println!(
            "| {name} | {} | {tokens} | {rust:.4} | {lex_ms:.4} | {ast_ms:.2} | {native_ms:.2} | {:.2} |",
            src.len(),
            runs[2] as f64 / iterations as f64
        );
    }

    // Memory across repeated embedded calls: the native heap is collected between host calls.
    let (_, large) = latency_inputs(&root).pop().expect("inputs");
    for calls in [1, 10, 20] {
        for _ in 0..calls {
            native
                .call_function("lex", vec![Value::String(large.clone())])
                .expect("native lex");
        }
        if let Some(mb) = resident_mb() {
            println!("resident after {calls} more native calls on the large file: {mb} MB");
        }
    }
    let _ = fs::remove_dir_all(&dir);
}
