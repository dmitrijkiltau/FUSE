#!/usr/bin/env bash
# bootstrap_lexer_check.sh [-q] — RFC 0017 gate: the FUSE lexer equals `lexer.rs`.
#
#   1. levels 1-2 (checked-in files, corpus, fixture snippets) and the q01..q15 pins, AST + native
#   2. level 3 (deterministic mutants), AST + native
#   3. level 1 + corpus on the AOT-built lexer
#   4. budget (RFC 0017 section 8), release builds: every checked-in .fuse file lexes in
#      <= 5 s and <= 512 MB peak, and a 20,000-char string literal in <= 512 MB, on AST and native
set -euo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib/common.sh"
ROOT="$(fuse_repo_root "${BASH_SOURCE[0]}")"
fuse_parse_quiet "$@"

step "1/4" "Parity: levels 1-2 and section 5 pins (AST, native)"
"$ROOT/scripts/cargo_env.sh" cargo test --release -p fusec --test bootstrap_lexer_parity

step "2/4" "Parity: level 3 mutants (AST, native)"
"$ROOT/scripts/cargo_env.sh" cargo test --release -p fusec --test bootstrap_lexer_parity -- --ignored level3

step "3/4" "Parity: AOT-built lexer, level 1 and corpus"
"$ROOT/scripts/cargo_env.sh" cargo test --release -p fuse --test bootstrap_lexer_aot

step "4/4" "Budget: time and peak memory (release)"
"$ROOT/scripts/cargo_env.sh" cargo build --release -p fusec --bin fusec

TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/tmp/fuse-target}"
case "$TARGET_DIR" in
  /*) ;;
  *) TARGET_DIR="$ROOT/$TARGET_DIR" ;;
esac

python3 - "$TARGET_DIR/release/fusec" "$ROOT" <<'PY'
import os
import subprocess
import sys
import tempfile
import threading
import time

MAX_SECONDS = 5.0
MAX_PEAK_MB = 512
STRING_CHARS = 20000

fusec, root = sys.argv[1], sys.argv[2]
files = subprocess.run(
    ["git", "ls-files", "--cached", "--others", "--exclude-standard", "*.fuse"],
    cwd=root, check=True, capture_output=True, text=True,
).stdout.split()
chars = sum(len(open(os.path.join(root, f), encoding="utf-8").read()) for f in files)
failed = False


def measure(backend, arg):
    with tempfile.TemporaryFile() as output:
        start = time.monotonic()
        proc = subprocess.Popen(
            [fusec, "--run", "--backend", backend, "bootstrap/lexer/dump.fuse", "--", arg],
            cwd=root, stdout=output, stderr=output,
        )
        # Far beyond the budget: only stops a hung or quadratic run.
        watchdog = threading.Timer(MAX_SECONDS * 12, proc.kill)
        watchdog.start()
        _, status, usage = os.wait4(proc.pid, 0)
        seconds = time.monotonic() - start
        watchdog.cancel()
        code = os.waitstatus_to_exitcode(status)
        output.seek(0)
        text = output.read().decode(errors="replace")
    # ru_maxrss is KiB on Linux and bytes on macOS.
    peak = usage.ru_maxrss / (1024 * 1024 if sys.platform == "darwin" else 1024)
    return code, seconds, peak, text


with tempfile.TemporaryDirectory() as tmp:
    listing = os.path.join(tmp, "files.txt")
    with open(listing, "w") as handle:
        handle.write("".join(f + "\n" for f in files))
    big = os.path.join(tmp, "big_string.fuse")
    with open(big, "w") as handle:
        handle.write('let s = "' + "a" * STRING_CHARS + '"\n')
    for backend in ("ast", "native"):
        code, seconds, peak, text = measure(backend, f"--files={listing}")
        ok = code == 0 and sum(1 for line in text.splitlines() if line.startswith("=== ")) == len(files) and seconds <= MAX_SECONDS and peak <= MAX_PEAK_MB
        print(
            f"{backend:6} {len(files)} files, {chars} chars: {seconds:5.2f}s (<= {MAX_SECONDS}s) "
            f"{peak:5.0f} MB (<= {MAX_PEAK_MB} MB) {'ok' if ok else 'FAILED'}"
        )
        if not ok:
            print(text[-1500:])
            failed = True
        code, seconds, peak, text = measure(backend, f"--path={big}")
        ok = code == 0 and "String" in text and peak <= MAX_PEAK_MB
        print(
            f"{backend:6} {STRING_CHARS}-char string literal: {seconds:5.2f}s "
            f"{peak:5.0f} MB (<= {MAX_PEAK_MB} MB) {'ok' if ok else 'FAILED'}"
        )
        if not ok:
            print(text[-1500:])
            failed = True
sys.exit(1 if failed else 0)
PY

printf "\nbootstrap lexer check passed\n"
