use super::*;

#[test]
fn fmt_manifest_path_formats_project_module_graph() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");

    let manifest = r#"
[package]
entry = "main.fuse"
app = "Demo"
"#;
    fs::write(dir.join("fuse.toml"), manifest).expect("write fuse.toml");

    let main_src = "import { util } from \"./util\"\n\napp \"Demo\":\n  print( util( ) )\n";
    let util_src = "fn util( ) -> Int:\n  return  1\n";
    fs::write(dir.join("main.fuse"), main_src).expect("write main.fuse");
    fs::write(dir.join("util.fuse"), util_src).expect("write util.fuse");

    let exe = env!("CARGO_BIN_EXE_fuse");
    let output = Command::new(exe)
        .arg("fmt")
        .arg("--manifest-path")
        .arg(&dir)
        .output()
        .expect("run fuse fmt");
    if !output.status.success() {
        panic!("stderr: {}", String::from_utf8_lossy(&output.stderr));
    }

    let got_main = fs::read_to_string(dir.join("main.fuse")).expect("read main.fuse");
    let got_util = fs::read_to_string(dir.join("util.fuse")).expect("read util.fuse");
    assert_eq!(got_main, fusec::format::format_source(main_src));
    assert_eq!(got_util, fusec::format::format_source(util_src));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn check_manifest_path_reports_cross_file_location() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");

    let manifest = r#"
[package]
entry = "main.fuse"
app = "Demo"
"#;
    fs::write(dir.join("fuse.toml"), manifest).expect("write fuse.toml");

    let main_src = r#"
import { broken } from "./util"

app "Demo":
  broken()
"#;
    let util_src = r#"
fn broken():
  let id: Missing = 1
"#;
    fs::write(dir.join("main.fuse"), main_src).expect("write main.fuse");
    fs::write(dir.join("util.fuse"), util_src).expect("write util.fuse");

    let exe = env!("CARGO_BIN_EXE_fuse");
    let output = Command::new(exe)
        .arg("check")
        .arg("--manifest-path")
        .arg(&dir)
        .output()
        .expect("run fuse check");

    assert!(!output.status.success(), "check unexpectedly succeeded");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("util.fuse:3"), "stderr: {stderr}");
    assert!(stderr.contains("unknown type"), "stderr: {stderr}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn check_incremental_cache_hit_skips_unchanged_modules() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");

    let manifest = r#"
[package]
entry = "main.fuse"
app = "Demo"
"#;
    fs::write(dir.join("fuse.toml"), manifest).expect("write fuse.toml");

    let main_src = r#"
import { util } from "./util"

app "Demo":
  print(util())
"#;
    let util_src = r#"
fn util() -> String:
  return "ok"
"#;
    fs::write(dir.join("main.fuse"), main_src).expect("write main.fuse");
    fs::write(dir.join("util.fuse"), util_src).expect("write util.fuse");

    let first = run_check_project(&dir);
    assert!(
        first.status.success(),
        "check stderr: {}",
        String::from_utf8_lossy(&first.stderr)
    );

    let cache_path = dir.join(".fuse").join("build").join("check.meta");
    let first_cache = fs::read(&cache_path).expect("read check meta");

    let second = run_check_project(&dir);
    assert!(
        second.status.success(),
        "check stderr: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    let second_cache = fs::read(&cache_path).expect("read check meta second run");
    assert_eq!(first_cache, second_cache, "incremental cache changed");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn check_incremental_rechecks_importers_when_dependency_changes() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");

    let manifest = r#"
[package]
entry = "main.fuse"
app = "Demo"
"#;
    fs::write(dir.join("fuse.toml"), manifest).expect("write fuse.toml");

    let main_src = r#"
import { value } from "./util"

app "Demo":
  let msg: String = value()
  print(msg)
"#;
    let util_ok = r#"
fn value() -> String:
  return "ok"
"#;
    fs::write(dir.join("main.fuse"), main_src).expect("write main.fuse");
    fs::write(dir.join("util.fuse"), util_ok).expect("write util.fuse");

    let first = run_check_project(&dir);
    assert!(
        first.status.success(),
        "check stderr: {}",
        String::from_utf8_lossy(&first.stderr)
    );

    let util_breaking = r#"
fn other() -> String:
  return "ok"
"#;
    fs::write(dir.join("util.fuse"), util_breaking).expect("rewrite util.fuse");

    let second = run_check_project(&dir);
    assert!(!second.status.success(), "check unexpectedly succeeded");
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(stderr.contains("main.fuse"), "stderr: {stderr}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn check_meta_excludes_virtual_std_error_modules() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");

    let manifest = r#"
[package]
entry = "main.fuse"
app = "Demo"
"#;
    fs::write(dir.join("fuse.toml"), manifest).expect("write fuse.toml");

    let main_src = r#"
import { BadRequest } from "std.Error"

app "Demo":
  print("ok")
"#;
    fs::write(dir.join("main.fuse"), main_src).expect("write main.fuse");

    let first = run_check_project(&dir);
    assert!(
        first.status.success(),
        "check stderr: {}",
        String::from_utf8_lossy(&first.stderr)
    );

    let cache_path = dir.join(".fuse").join("build").join("check.meta");
    let first_cache = fs::read(&cache_path).expect("read check meta");
    let first_meta: TestIrMeta = bincode::deserialize(&first_cache).expect("decode check meta");
    assert!(
        first_meta
            .files
            .iter()
            .all(|file| !file.path.starts_with('<')),
        "virtual module path leaked into check.meta: {first_meta:?}"
    );

    let second = run_check_project(&dir);
    assert!(
        second.status.success(),
        "check stderr: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    let second_cache = fs::read(&cache_path).expect("read check meta second run");
    assert_eq!(first_cache, second_cache, "incremental cache changed");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dev_emits_compile_error_overlay_event_for_syntax_error() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");
    write_basic_manifest_project(
        &dir,
        r#"
app "Demo":
  print("ok")
"#,
    );

    let exe = env!("CARGO_BIN_EXE_fuse");
    let mut child = Command::new(exe)
        .arg("dev")
        .arg("--manifest-path")
        .arg(&dir)
        .env("FUSE_COLOR", "never")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn fuse dev");
    let stderr_pipe = child.stderr.take().expect("take dev stderr");
    let (line_tx, line_rx) = mpsc::channel();
    let reader_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stderr_pipe);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim_end_matches(['\r', '\n']).to_string();
                    if line_tx.send(trimmed).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let mut stderr_log = String::new();
    let ws_url = wait_for_dev_ws_url(&line_rx, Duration::from_secs(10), &mut stderr_log)
        .unwrap_or_else(|| panic!("missing dev websocket url; stderr:\n{stderr_log}"));
    let mut ws = connect_reload_websocket(&ws_url)
        .unwrap_or_else(|err| panic!("connect websocket failed: {err}; stderr:\n{stderr_log}"));
    ws.set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set ws read timeout");

    fs::write(
        dir.join("main.fuse"),
        r#"
app "Demo"
  print("broken")
"#,
    )
    .expect("write invalid main.fuse");

    let payload = read_websocket_text_frame(&mut ws).unwrap_or_else(|err| {
        panic!("read websocket payload failed: {err}; stderr:\n{stderr_log}")
    });
    assert!(
        payload.contains("\"type\":\"compile_error\""),
        "payload: {payload}"
    );
    assert!(payload.contains("main.fuse"), "payload: {payload}");

    let _ = child.kill();
    let _ = wait_for_child_exit_status(&mut child, Duration::from_secs(2));
    let _ = reader_thread.join();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn build_runs_css_asset_pipeline_without_external_tooling() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");

    let manifest = r#"
[package]
entry = "main.fuse"
app = "Demo"

[assets]
css = "public/css/app.css"
watch = true
"#;
    fs::write(dir.join("fuse.toml"), manifest).expect("write fuse.toml");

    let main_src = r#"
app "Demo":
  print("ok")
"#;
    fs::write(dir.join("main.fuse"), main_src).expect("write main.fuse");

    let css_dir = dir.join("public").join("css");
    fs::create_dir_all(&css_dir).expect("create css dir");
    fs::write(
        css_dir.join("app.css"),
        ":root{--fg:#111}body{color:var(--fg)}\n",
    )
    .expect("write css");

    let exe = env!("CARGO_BIN_EXE_fuse");
    let output = Command::new(exe)
        .arg("build")
        .arg("--manifest-path")
        .arg(&dir)
        .output()
        .expect("run fuse build");
    if !output.status.success() {
        panic!("stderr: {}", String::from_utf8_lossy(&output.stderr));
    }

    let built_css = dir.join("public").join("css").join("app.css");
    assert!(built_css.exists(), "expected {}", built_css.display());
    let css = fs::read_to_string(&built_css).expect("read built css");
    assert!(css.contains("color:var(--fg)"), "css: {css}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn build_hashes_css_outputs_and_writes_asset_manifest() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");

    let manifest = r#"
[package]
entry = "main.fuse"
app = "Demo"

[assets]
css = "public/css/app.css"
watch = true
hash = true
"#;
    fs::write(dir.join("fuse.toml"), manifest).expect("write fuse.toml");

    let main_src = r#"
app "Demo":
  print("ok")
"#;
    fs::write(dir.join("main.fuse"), main_src).expect("write main.fuse");

    let css_dir = dir.join("public").join("css");
    fs::create_dir_all(&css_dir).expect("create css dir");
    fs::write(css_dir.join("app.css"), "body{color:#fff}\n").expect("write css");

    let exe = env!("CARGO_BIN_EXE_fuse");
    let output = Command::new(exe)
        .arg("build")
        .arg("--manifest-path")
        .arg(&dir)
        .output()
        .expect("run fuse build");
    if !output.status.success() {
        panic!("stderr: {}", String::from_utf8_lossy(&output.stderr));
    }

    // The source stays; the hashed file is a copy next to it.
    let unhashed = dir.join("public").join("css").join("app.css");
    assert!(unhashed.exists(), "expected {}", unhashed.display());

    let css_dir = dir.join("public").join("css");
    let mut hashed = Vec::new();
    for entry in fs::read_dir(&css_dir).expect("read css dir").flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("app.") && name.ends_with(".css") && name != "app.css" {
            hashed.push(path);
        }
    }
    assert_eq!(hashed.len(), 1, "hashed css files: {hashed:?}");
    let hashed_name = hashed[0]
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    assert!(
        hashed_name.len() > "app..css".len(),
        "unexpected hashed file: {hashed_name}"
    );

    let manifest_path = dir.join(".fuse").join("assets-manifest.json");
    let asset_manifest = fs::read_to_string(&manifest_path).expect("read asset manifest");
    assert!(
        asset_manifest.contains("\"css/app.css\""),
        "manifest: {asset_manifest}"
    );
    let expected_hashed_href = format!("\"/css/{hashed_name}\"");
    assert!(
        asset_manifest.contains(&expected_hashed_href),
        "manifest: {asset_manifest}"
    );

    // A second build with an unchanged source succeeds and leaves one hashed copy.
    let again = Command::new(exe)
        .arg("build")
        .arg("--manifest-path")
        .arg(&dir)
        .output()
        .expect("run fuse build again");
    assert!(
        again.status.success(),
        "second build stderr: {}",
        String::from_utf8_lossy(&again.stderr)
    );
    let hashed_after = fs::read_dir(&css_dir)
        .expect("read css dir")
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            name.starts_with("app.") && name.ends_with(".css") && name != "app.css"
        })
        .count();
    assert_eq!(
        hashed_after, 1,
        "second build must not duplicate the hashed copy"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn build_runs_before_build_hook_when_configured() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");

    let manifest = r#"
[package]
entry = "main.fuse"
app = "Demo"

[assets.hooks]
before_build = "fuse-hook-test"
"#;
    fs::write(dir.join("fuse.toml"), manifest).expect("write fuse.toml");
    fs::write(
        dir.join("main.fuse"),
        r#"
app "Demo":
  print("ok")
"#,
    )
    .expect("write main.fuse");

    let marker = dir.join("hook.marker");
    let bin_dir = dir.join("bin");
    fs::create_dir_all(&bin_dir).expect("create bin dir");
    let hook_path = bin_dir.join("fuse-hook-test");
    fs::write(
        &hook_path,
        r#"#!/usr/bin/env bash
set -euo pipefail
printf 'ran\n' > "$HOOK_MARKER"
"#,
    )
    .expect("write hook");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&hook_path).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&hook_path, perms).expect("chmod hook");
    }

    let exe = env!("CARGO_BIN_EXE_fuse");
    let mut cmd = Command::new(exe);
    cmd.arg("build").arg("--manifest-path").arg(&dir);
    let path = std::env::var("PATH").unwrap_or_default();
    cmd.env("PATH", format!("{}:{}", bin_dir.display(), path));
    cmd.env("HOOK_MARKER", marker.to_string_lossy().to_string());
    let output = cmd.output().expect("run fuse build");
    if !output.status.success() {
        panic!("stderr: {}", String::from_utf8_lossy(&output.stderr));
    }

    assert!(marker.exists(), "expected {}", marker.display());
    let content = fs::read_to_string(&marker).expect("read marker");
    assert_eq!(content.trim(), "ran");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn build_fails_when_before_build_hook_fails() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");

    let manifest = r#"
[package]
entry = "main.fuse"
app = "Demo"

[assets.hooks]
before_build = "fuse-hook-fail"
"#;
    fs::write(dir.join("fuse.toml"), manifest).expect("write fuse.toml");
    fs::write(
        dir.join("main.fuse"),
        r#"
app "Demo":
  print("ok")
"#,
    )
    .expect("write main.fuse");

    let bin_dir = dir.join("bin");
    fs::create_dir_all(&bin_dir).expect("create bin dir");
    let hook_path = bin_dir.join("fuse-hook-fail");
    fs::write(
        &hook_path,
        r#"#!/usr/bin/env bash
set -euo pipefail
echo "hook exploded" >&2
exit 42
"#,
    )
    .expect("write hook");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&hook_path).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&hook_path, perms).expect("chmod hook");
    }

    let exe = env!("CARGO_BIN_EXE_fuse");
    let mut cmd = Command::new(exe);
    cmd.arg("build").arg("--manifest-path").arg(&dir);
    let path = std::env::var("PATH").unwrap_or_default();
    cmd.env("PATH", format!("{}:{}", bin_dir.display(), path));
    let output = cmd.output().expect("run fuse build");
    assert!(!output.status.success(), "build unexpectedly succeeded");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("asset hook error: before_build failed"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("hook exploded"), "stderr: {stderr}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn build_writes_hash_based_meta_v4() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::write(
        dir.join("fuse.toml"),
        r#"
[package]
entry = "main.fuse"
app = "Demo"
"#,
    )
    .expect("write fuse.toml");
    fs::write(
        dir.join("fuse.lock"),
        r#"
version = 1
"#,
    )
    .expect("write fuse.lock");
    fs::write(
        dir.join("main.fuse"),
        r#"
app "Demo":
  print("ok")
"#,
    )
    .expect("write main.fuse");

    let exe = env!("CARGO_BIN_EXE_fuse");
    let output = Command::new(exe)
        .arg("build")
        .arg("--manifest-path")
        .arg(&dir)
        .output()
        .expect("run fuse build");
    if !output.status.success() {
        panic!("stderr: {}", String::from_utf8_lossy(&output.stderr));
    }

    let meta = read_program_meta(&dir);

    assert_eq!(meta.version, 4, "meta: {meta:?}");
    assert!(meta.entry.ends_with("main.fuse"), "meta: {meta:?}");
    assert!(meta.native_cache_version > 0, "meta: {meta:?}");
    assert!(
        meta.manifest_hash.as_deref().is_some_and(is_hex_sha1),
        "meta: {meta:?}"
    );
    assert!(
        meta.lock_hash.as_deref().is_some_and(is_hex_sha1),
        "meta: {meta:?}"
    );
    assert!(
        !meta.build_target.trim().is_empty(),
        "meta target fingerprint missing: {meta:?}"
    );
    assert!(
        !meta.rustc_version.trim().is_empty(),
        "meta rustc fingerprint missing: {meta:?}"
    );
    assert!(
        !meta.cli_version.trim().is_empty(),
        "meta cli fingerprint missing: {meta:?}"
    );
    assert!(!meta.files.is_empty(), "meta: {meta:?}");
    for file in &meta.files {
        assert!(!file.path.is_empty(), "meta file entry: {file:?}");
        assert!(is_hex_sha1(&file.hash), "meta file entry: {file:?}");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_invalidates_cached_ir_when_meta_target_fingerprint_changes() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");

    let source_program = r#"
fn main(name: String = "world"):
  print("source-" + name)

app "Demo":
  main()
"#;
    write_basic_manifest_project(&dir, source_program);
    run_build_project(&dir);

    let cached_program = r#"
fn main(name: String = "world"):
  print("cache-" + name)

app "Demo":
  main()
"#;
    overwrite_cached_ir_from_source(&dir, cached_program);

    let mut meta = read_program_meta(&dir);
    meta.build_target.push_str("-tampered");
    write_program_meta(&dir, &meta);

    let run = run_with_named_arg(&dir, "--name=fingerprint");
    assert!(
        run.status.success(),
        "run stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).trim(),
        "source-fingerprint"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn run_rebuilds_when_content_changes_even_if_mtime_is_preserved() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::write(
        dir.join("fuse.toml"),
        r#"
[package]
entry = "main.fuse"
app = "Demo"
"#,
    )
    .expect("write fuse.toml");

    let before = r#"
fn main():
  print("old")

app "Demo":
  main()
"#;
    let after = r#"
fn main():
  print("new")

app "Demo":
  main()
"#;
    assert_eq!(before.len(), after.len(), "fixture length mismatch");
    fs::write(dir.join("main.fuse"), before).expect("write main.fuse");

    let exe = env!("CARGO_BIN_EXE_fuse");
    let build = Command::new(exe)
        .arg("build")
        .arg("--manifest-path")
        .arg(&dir)
        .output()
        .expect("run fuse build");
    if !build.status.success() {
        panic!("stderr: {}", String::from_utf8_lossy(&build.stderr));
    }

    let stamp = dir.join("mtime.stamp");
    fs::write(&stamp, "stamp").expect("write mtime stamp");
    let touch_stamp = Command::new("touch")
        .arg("-r")
        .arg(dir.join("main.fuse"))
        .arg(&stamp)
        .output()
        .expect("touch stamp");
    assert!(
        touch_stamp.status.success(),
        "touch stamp stderr: {}",
        String::from_utf8_lossy(&touch_stamp.stderr)
    );

    fs::write(dir.join("main.fuse"), after).expect("rewrite main.fuse");
    let touch_main = Command::new("touch")
        .arg("-r")
        .arg(&stamp)
        .arg(dir.join("main.fuse"))
        .output()
        .expect("touch main");
    assert!(
        touch_main.status.success(),
        "touch main stderr: {}",
        String::from_utf8_lossy(&touch_main.stderr)
    );

    let run = Command::new(exe)
        .arg("run")
        .arg("--manifest-path")
        .arg(&dir)
        .output()
        .expect("run fuse run");
    assert!(
        run.status.success(),
        "run stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "new");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_accepts_program_args_after_build() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::write(
        dir.join("fuse.toml"),
        r#"
[package]
entry = "main.fuse"
app = "Demo"
"#,
    )
    .expect("write fuse.toml");
    fs::write(
        dir.join("main.fuse"),
        r#"
fn main(name: String = "world"):
  print(name)

app "Demo":
  main()
"#,
    )
    .expect("write main.fuse");

    let exe = env!("CARGO_BIN_EXE_fuse");
    let build = Command::new(exe)
        .arg("build")
        .arg("--manifest-path")
        .arg(&dir)
        .output()
        .expect("run fuse build");
    if !build.status.success() {
        panic!("stderr: {}", String::from_utf8_lossy(&build.stderr));
    }

    let run = Command::new(exe)
        .arg("run")
        .arg("--manifest-path")
        .arg(&dir)
        .arg("--")
        .arg("--name=cache")
        .output()
        .expect("run fuse run with args");
    assert!(
        run.status.success(),
        "run stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "cache");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_supports_input_builtin_with_piped_stdin() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::write(
        dir.join("fuse.toml"),
        r#"
[package]
entry = "main.fuse"
app = "Demo"
"#,
    )
    .expect("write fuse.toml");
    fs::write(
        dir.join("main.fuse"),
        r#"
app "Demo":
  let name = input("Name: ")
  print("Hello, " + name)
"#,
    )
    .expect("write main.fuse");

    let run = run_with_stdin(&dir, "Codex\n");
    assert!(
        run.status.success(),
        "run stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), "Name: Hello, Codex\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_reports_clear_error_when_input_has_no_stdin_data() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::write(
        dir.join("fuse.toml"),
        r#"
[package]
entry = "main.fuse"
app = "Demo"
"#,
    )
    .expect("write fuse.toml");
    fs::write(
        dir.join("main.fuse"),
        r#"
app "Demo":
  let _ = input()
"#,
    )
    .expect("write main.fuse");

    let exe = env!("CARGO_BIN_EXE_fuse");
    let run = Command::new(exe)
        .arg("run")
        .arg("--manifest-path")
        .arg(&dir)
        .output()
        .expect("run fuse run");
    assert!(!run.status.success(), "run unexpectedly succeeded");
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        stderr.contains("input requires stdin data in non-interactive mode"),
        "run stderr: {stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_with_program_args_uses_cached_ir_when_valid() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");

    let source_program = r#"
fn main(name: String = "world"):
  print("source-" + name)

app "Demo":
  main()
"#;
    write_basic_manifest_project(&dir, source_program);
    run_build_project(&dir);

    let cached_program = r#"
fn main(name: String = "world"):
  print("cache-" + name)

app "Demo":
  main()
"#;
    overwrite_cached_ir_from_source(&dir, cached_program);

    let run = run_with_named_arg(&dir, "--name=hit");
    assert!(
        run.status.success(),
        "run stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "cache-hit");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_invalidates_cached_ir_when_manifest_changes() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");

    let source_program = r#"
fn main(name: String = "world"):
  print("source-" + name)

app "Demo":
  main()
"#;
    write_basic_manifest_project(&dir, source_program);
    run_build_project(&dir);

    let cached_program = r#"
fn main(name: String = "world"):
  print("cache-" + name)

app "Demo":
  main()
"#;
    overwrite_cached_ir_from_source(&dir, cached_program);

    fs::write(
        dir.join("fuse.toml"),
        r#"
[package]
entry = "main.fuse"
app = "Demo"
# manifest hash bump
"#,
    )
    .expect("rewrite fuse.toml");

    let run = run_with_named_arg(&dir, "--name=manifest");
    assert!(
        run.status.success(),
        "run stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).trim(),
        "source-manifest"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_invalidates_cached_ir_when_lockfile_changes() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");

    let source_program = r#"
fn main(name: String = "world"):
  print("source-" + name)

app "Demo":
  main()
"#;
    write_basic_manifest_project(&dir, source_program);
    fs::write(
        dir.join("fuse.lock"),
        r#"
version = 1
"#,
    )
    .expect("write fuse.lock");
    run_build_project(&dir);

    let cached_program = r#"
fn main(name: String = "world"):
  print("cache-" + name)

app "Demo":
  main()
"#;
    overwrite_cached_ir_from_source(&dir, cached_program);

    fs::write(
        dir.join("fuse.lock"),
        r#"
version = 2
"#,
    )
    .expect("rewrite fuse.lock");

    let run = run_with_named_arg(&dir, "--name=lock");
    assert!(
        run.status.success(),
        "run stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "source-lock");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_uses_the_cached_build_only_for_the_entry_it_was_built_from() {
    let dir = temp_project_dir();
    fs::create_dir_all(&dir).expect("create temp dir");
    write_basic_manifest_project(&dir, "app \"Demo\":\n  print(\"manifest entry\")\n");
    fs::write(
        dir.join("other.fuse"),
        "app \"Demo\":\n  print(\"other entry\")\n",
    )
    .expect("write other.fuse");

    let fuse = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_fuse"))
            .arg(args[0])
            .arg("--manifest-path")
            .arg(&dir)
            .args(&args[1..])
            .output()
            .expect("run fuse");
        assert!(
            output.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string()
    };

    fuse(&["build"]);
    assert_eq!(fuse(&["run"]), "manifest entry");
    assert_eq!(fuse(&["run", "other.fuse"]), "other entry");

    // Building another file replaces the cache, which a plain run must not pick up.
    fuse(&["build", "other.fuse"]);
    assert_eq!(fuse(&["run", "other.fuse"]), "other entry");
    assert_eq!(fuse(&["run"]), "manifest entry");

    let _ = fs::remove_dir_all(&dir);
}

/// RFC 0020: a catalog file is an input of the module generated for `i18n:`; changing it must
/// invalidate the cached check and the cached IR.
fn write_catalog_project(dir: &Path) {
    fs::create_dir_all(dir.join("i18n/app")).expect("create catalog dir");
    fs::write(
        dir.join("fuse.toml"),
        r#"
[package]
entry = "main.fuse"
app = "Demo"

[i18n]
default = "en"
locales = ["en", "de"]

[i18n.catalogs]
app = "i18n/app"
"#,
    )
    .expect("write fuse.toml");
    fs::write(
        dir.join("i18n/app/en.json"),
        r#"{"save": "Save", "hi": "Hi ${name}"}"#,
    )
    .expect("write en.json");
    fs::write(
        dir.join("i18n/app/de.json"),
        r#"{"save": "Speichern", "hi": "Hallo ${name}"}"#,
    )
    .expect("write de.json");
    fs::write(
        dir.join("main.fuse"),
        r#"
import I18n from "std:i18n"
import App from "i18n:app"

app "Demo":
  print(App.hi(I18n.default(), "x") + App.save(I18n.default()))
"#,
    )
    .expect("write main.fuse");
}

#[test]
fn check_sees_catalog_changes_without_source_changes() {
    let dir = temp_project_dir();
    write_catalog_project(&dir);

    let first = run_check_project(&dir);
    assert!(
        first.status.success(),
        "check stderr: {}",
        String::from_utf8_lossy(&first.stderr)
    );

    // Drop a key from one locale: nothing but a catalog changed.
    fs::write(dir.join("i18n/app/de.json"), r#"{"hi": "Hallo ${name}"}"#).expect("rewrite de.json");
    let second = run_check_project(&dir);
    assert!(!second.status.success(), "check unexpectedly succeeded");
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        stderr.contains("FUSE_I18N_KEY_MISSING") || stderr.contains("missing in `de`"),
        "stderr: {stderr}"
    );

    // The default locale defines the signature: renaming a key there breaks the importer.
    fs::write(
        dir.join("i18n/app/de.json"),
        r#"{"store": "S", "hi": "Hallo ${name}"}"#,
    )
    .expect("rewrite de.json");
    fs::write(
        dir.join("i18n/app/en.json"),
        r#"{"store": "S", "hi": "Hi ${name}"}"#,
    )
    .expect("rewrite en.json");
    let third = run_check_project(&dir);
    assert!(!third.status.success(), "check unexpectedly succeeded");
    let stderr = String::from_utf8_lossy(&third.stderr);
    assert!(stderr.contains("main.fuse"), "stderr: {stderr}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_sees_catalog_changes_after_a_cached_run() {
    let dir = temp_project_dir();
    write_catalog_project(&dir);
    let exe = env!("CARGO_BIN_EXE_fuse");
    let run = |dir: &Path| {
        Command::new(exe)
            .arg("run")
            .arg("--manifest-path")
            .arg(dir)
            .env("FUSE_COLOR", "never")
            .output()
            .expect("run fuse run")
    };
    let first = run(&dir);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&first.stdout).trim(), "Hi xSave");

    fs::write(
        dir.join("i18n/app/en.json"),
        r#"{"save": "Keep", "hi": "Hi ${name}"}"#,
    )
    .expect("rewrite en.json");
    let second = run(&dir);
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&second.stdout).trim(), "Hi xKeep");

    let _ = fs::remove_dir_all(&dir);
}
