//! `fusec --check` caches a successful check by source mtimes and by the compiler build:
//! a cache written by another compiler binary (same version number) must not be trusted.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("fuse_check_cache_{}_{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn check(file: &Path) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_fusec"))
        .arg("--check")
        .arg(file)
        .output()
        .expect("run fusec");
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn cache_file(dir: &Path) -> PathBuf {
    fs::read_dir(dir.join(".fuse-cache"))
        .expect("cache dir")
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "tsv"))
        .expect("check cache file")
}

#[test]
fn cache_from_another_compiler_build_is_ignored() {
    let dir = temp_dir();
    let file = dir.join("main.fuse");
    // Pin the cache to this directory even when the temp dir sits inside a package.
    fs::write(dir.join("fuse.toml"), "[package]\nentry = \"main.fuse\"\n").unwrap();
    fs::write(&file, "fn main():\n  print(\"hi\")\n").unwrap();

    assert!(!check(&file).contains("cached"), "first check must run");
    assert!(check(&file).contains("cached, no changes"));

    // Same sources, same version, different compiler build.
    let cache = cache_file(&dir);
    let text = fs::read_to_string(&cache).unwrap();
    let (header, rest) = text.split_once('\n').unwrap();
    assert!(header.starts_with("fusec "), "header: {header}");
    fs::write(&cache, format!("fusec 0.0.0 other-build\n{rest}")).unwrap();

    assert!(
        !check(&file).contains("cached"),
        "a cache from another build must be re-checked"
    );
    assert!(
        check(&file).contains("cached, no changes"),
        "the re-check rewrites the cache"
    );
    let _ = fs::remove_dir_all(&dir);
}
