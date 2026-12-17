//! RFC 0017 level 1 on AOT: the AOT-built FUSE lexer prints the same canonical token dump as
//! `lexer.rs` for every checked-in `.fuse` file and the level-2 corpus. The AST and native
//! backends are covered by `crates/fusec/tests/bootstrap_lexer_parity.rs`.

#[path = "../../fusec/tests/support/token_dump.rs"]
mod token_dump;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn repo_fuse_files(root: &Path) -> Vec<String> {
    let output = Command::new("git")
        .args(["ls-files", "--cached", "--others", "--exclude-standard", "*.fuse"])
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

#[test]
fn aot_lexer_matches_lexer_rs() {
    let root = repo_root();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "fuse_bootstrap_lexer_aot_{}_{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create project dir");
    for name in ["lexer.fuse", "dump.fuse"] {
        fs::copy(root.join("bootstrap/lexer").join(name), dir.join(name)).expect("copy source");
    }
    fs::write(
        dir.join("fuse.toml"),
        "[package]\nentry = \"dump.fuse\"\napp = \"lexer_dump\"\n",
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
    let binary = dir
        .join(".fuse")
        .join("build")
        .join(if cfg!(windows) { "program.aot.exe" } else { "program.aot" });
    assert!(binary.exists(), "expected {}", binary.display());

    let mut paths = repo_fuse_files(&root);
    let mut corpus: Vec<String> = fs::read_dir(root.join("bootstrap/lexer/corpus"))
        .expect("corpus directory")
        .map(|entry| format!("bootstrap/lexer/corpus/{}", entry.expect("entry").file_name().to_string_lossy()))
        .collect();
    corpus.sort();
    paths.extend(corpus);
    paths.dedup();
    assert!(paths.len() >= 80, "expected files and corpus, got {}", paths.len());

    // One process covers every input; a built binary reads its inputs from the environment.
    let list = dir.join("files.txt");
    fs::write(&list, paths.iter().map(|p| format!("{p}\n")).collect::<String>()).expect("write list");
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
        let case = expected.lines().take(at + 1).filter(|l| l.starts_with("=== ")).last();
        panic!(
            "aot differs from lexer.rs at line {at} ({case:?}): aot={:?} rust={:?}",
            aot.lines().nth(at),
            expected.lines().nth(at)
        );
    }
    let _ = fs::remove_dir_all(&dir);
}
