#!/usr/bin/env bash
# Stop reference-service processes left behind by scripts/use_case_bench.sh.
#
# Older versions of the benchmark killed only the `scripts/fuse` wrapper, so the `cargo run` and
# `fuse run` server below it kept running after the script exited. Matches by the benchmark's
# temp directory name (`fuse_use_case_bench.*`), so unrelated `fuse run` processes are untouched.
#
# Usage: scripts/cleanup_bench_processes.sh [--dry-run]
set -euo pipefail

DRY_RUN=0
case "${1:-}" in
  "") ;;
  --dry-run) DRY_RUN=1 ;;
  -h|--help)
    sed -n '2,9p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
    exit 0
    ;;
  *)
    echo "unknown option: $1" >&2
    exit 1
    ;;
esac

mapfile -t pids < <(pgrep -f 'fuse_use_case_bench\.' || true)
if [[ "${#pids[@]}" -eq 0 ]]; then
  echo "no leftover benchmark processes"
  exit 0
fi

for pid in "${pids[@]}"; do
  # A process can exit between pgrep and here.
  cmd="$(ps -o args= -p "$pid" 2>/dev/null | cut -c1-140)" || continue
  [[ -n "$cmd" ]] || continue
  printf '%s %s\n' "$pid" "$cmd"
done

if [[ "$DRY_RUN" -eq 1 ]]; then
  echo "${#pids[@]} process(es) would be stopped (dry run)"
  exit 0
fi

kill "${pids[@]}" >/dev/null 2>&1 || true
sleep 1
# Anything still alive ignored SIGTERM.
mapfile -t left < <(pgrep -f 'fuse_use_case_bench\.' || true)
if [[ "${#left[@]}" -gt 0 ]]; then
  kill -9 "${left[@]}" >/dev/null 2>&1 || true
fi
echo "stopped ${#pids[@]} process(es)"
