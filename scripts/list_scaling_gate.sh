#!/usr/bin/env bash
# list_scaling_gate.sh — list performance gate (RFC 0015, section 3)
#
# Builds a 20,000-element list with `xs = xs + [e]`, passes it to a function and
# reads every element by index, on release builds of the AST and native backends.
#
# Budgets per backend: ≤ 2 s wall time, ≤ 256 MB peak resident memory.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
source "$ROOT/scripts/lib/common.sh"

step "1/2" "Build fuse (release)"
"$ROOT/scripts/cargo_env.sh" cargo build -p fuse --release

TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/tmp/fuse-target}"
case "$TARGET_DIR" in
  /*) ;;
  *) TARGET_DIR="$ROOT/$TARGET_DIR" ;;
esac

step "2/2" "Run list scaling program on AST and native"
python3 - "$TARGET_DIR/release/fuse" <<'PY'
import os
import subprocess
import sys
import tempfile
import threading
import time

ELEMENTS = 20000
MAX_SECONDS = 2.0
MAX_PEAK_MB = 256

PROGRAM = f"""fn peek(cs: List<String>, i: Int) -> String:
  return cs[i]

fn main():
  var cs = ["a"]
  var k = 1
  while k < {ELEMENTS}:
    cs = cs + ["a"]
    k = k + 1
  var i = 0
  var hits = 0
  while i < {ELEMENTS}:
    if peek(cs, i) == "a":
      hits = hits + 1
    i = i + 1
  print(hits)

app "p":
  main()
"""

fuse = sys.argv[1]
failed = False
with tempfile.TemporaryDirectory() as tmp:
    path = os.path.join(tmp, "list_scaling.fuse")
    with open(path, "w") as handle:
        handle.write(PROGRAM)
    for backend in ("ast", "native"):
        with tempfile.TemporaryFile() as output:
            start = time.monotonic()
            proc = subprocess.Popen(
                [fuse, "run", "--backend", backend, path], stdout=output, stderr=output
            )
            # Far beyond the budget: only stops a hung or quadratic run.
            watchdog = threading.Timer(MAX_SECONDS * 15, proc.kill)
            watchdog.start()
            _, status, usage = os.wait4(proc.pid, 0)
            seconds = time.monotonic() - start
            watchdog.cancel()
            proc.returncode = os.waitstatus_to_exitcode(status)
            output.seek(0)
            text = output.read().decode(errors="replace")
        # ru_maxrss is KiB on Linux and bytes on macOS.
        peak_mb = usage.ru_maxrss / (1024 * 1024 if sys.platform == "darwin" else 1024)
        ok = (
            proc.returncode == 0
            and str(ELEMENTS) in text.split()
            and seconds <= MAX_SECONDS
            and peak_mb <= MAX_PEAK_MB
        )
        print(
            f"{backend:6} {seconds:6.2f}s (≤ {MAX_SECONDS}s) "
            f"{peak_mb:6.0f} MB (≤ {MAX_PEAK_MB} MB) {'ok' if ok else 'FAILED'}"
        )
        if not ok:
            print(text[-2000:])
            failed = True
sys.exit(1 if failed else 0)
PY

printf "\nlist scaling gate passed\n"
