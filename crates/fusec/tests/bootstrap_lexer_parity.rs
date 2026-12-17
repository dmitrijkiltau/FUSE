//! RFC 0017: the FUSE lexer (`bootstrap/lexer/`) must print the same canonical token dump as
//! `lexer.rs`, on the AST and native backends.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use support::token_dump::dump;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

/// Every `.fuse` file in the repository, tracked or not yet added.
fn repo_fuse_files(root: &Path) -> Vec<PathBuf> {
    let output = Command::new("git")
        .args(["ls-files", "--cached", "--others", "--exclude-standard", "*.fuse"])
        .current_dir(root)
        .output()
        .expect("run git ls-files");
    assert!(output.status.success(), "git ls-files failed");
    String::from_utf8(output.stdout)
        .expect("utf-8 paths")
        .lines()
        .map(PathBuf::from)
        .collect()
}

fn fuse_dump(root: &Path, backend: &str, file: &Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_fusec"))
        .args(["--run", "--backend", backend, "bootstrap/lexer/dump.fuse", "--"])
        .arg(format!("--path={}", file.display()))
        .current_dir(root)
        .output()
        .expect("run fusec");
    assert!(
        output.status.success(),
        "{backend} {}: {}",
        file.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf-8 dump")
}

/// `None` when equal, else the first divergence with 3 preceding lines of each side.
fn first_divergence(rust: &str, fuse: &str) -> Option<String> {
    if rust == fuse {
        return None;
    }
    let rust_lines: Vec<&str> = rust.lines().collect();
    let fuse_lines: Vec<&str> = fuse.lines().collect();
    let at = (0..rust_lines.len().max(fuse_lines.len()))
        .find(|&i| rust_lines.get(i) != fuse_lines.get(i))
        .unwrap_or(0);
    let context = |lines: &[&str]| {
        let from = at.saturating_sub(3);
        let to = (at + 1).min(lines.len());
        lines[from.min(to)..to].join("\n    ")
    };
    Some(format!(
        "line {at}: rust={:?} fuse={:?}\n  rust context:\n    {}\n  fuse context:\n    {}",
        rust_lines.get(at),
        fuse_lines.get(at),
        context(&rust_lines),
        context(&fuse_lines)
    ))
}

fn assert_file_agrees(root: &Path, backend: &str, file: &Path) {
    let src = std::fs::read_to_string(root.join(file)).expect("read source");
    let rust = dump(&src);
    let fuse = fuse_dump(root, backend, file);
    if let Some(divergence) = first_divergence(&rust, &fuse) {
        panic!("{backend} {}: {divergence}", file.display());
    }
}

/// Level 1: the checked-in programs, including the lexer's own source.
#[test]
fn level1_repository_files_ast() {
    let root = repo_root();
    for file in repo_fuse_files(&root) {
        assert_file_agrees(&root, "ast", &file);
    }
}

#[test]
fn level1_repository_files_native() {
    let root = repo_root();
    for file in repo_fuse_files(&root) {
        assert_file_agrees(&root, "native", &file);
    }
}

/// Level 2: one input per `lexer.rs` behavior pinned by RFC 0017 section 5.
#[test]
fn level2_corpus() {
    let root = repo_root();
    let mut files: Vec<PathBuf> = std::fs::read_dir(root.join("bootstrap/lexer/corpus"))
        .expect("corpus directory")
        .map(|entry| Path::new("bootstrap/lexer/corpus").join(entry.expect("entry").file_name()))
        .collect();
    files.sort();
    assert!(files.len() >= 15, "corpus is missing files");
    let mut failures = Vec::new();
    for file in &files {
        for backend in ["ast", "native"] {
            let src = std::fs::read_to_string(root.join(file)).expect("read source");
            let divergence = first_divergence(&dump(&src), &fuse_dump(&root, backend, file));
            if let Some(divergence) = divergence {
                failures.push(format!("{backend} {}: {divergence}", file.display()));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
