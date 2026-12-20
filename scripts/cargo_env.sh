#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/tmp/fuse-target}"
case "$TARGET_DIR" in
  /*) ;;
  *) TARGET_DIR="$ROOT/$TARGET_DIR" ;;
esac
export CARGO_TARGET_DIR="$TARGET_DIR"

# Keep rustc temp files in the active profile deps dir. Some filesystems used
# in local dev reject hard links across directories even on the same mount;
# rustc metadata writes can hit EXDEV unless temp and output stay co-located.
DEFAULT_PROFILE="debug"
if [[ "${1:-}" == "cargo" ]]; then
  for ((i = 1; i <= $#; i++)); do
    arg="${!i}"
    case "$arg" in
      --release)
        DEFAULT_PROFILE="release"
        ;;
      --profile=*)
        profile_value="${arg#--profile=}"
        if [[ -n "$profile_value" ]]; then
          DEFAULT_PROFILE="$profile_value"
        fi
        ;;
      --profile)
        next_index=$((i + 1))
        if (( next_index <= $# )); then
          profile_value="${!next_index}"
          if [[ -n "$profile_value" ]]; then
            DEFAULT_PROFILE="$profile_value"
          fi
        fi
        ;;
    esac
  done
fi

TMP_DIR="${RUSTC_TMPDIR:-$CARGO_TARGET_DIR/$DEFAULT_PROFILE/deps}"
case "$TMP_DIR" in
  /*) ;;
  *) TMP_DIR="$ROOT/$TMP_DIR" ;;
esac
export RUSTC_TMPDIR="$TMP_DIR"

export TMPDIR="$RUSTC_TMPDIR"
export TMP="$RUSTC_TMPDIR"
export TEMP="$RUSTC_TMPDIR"
export CARGO_INCREMENTAL="${CARGO_INCREMENTAL:-0}"
export CARGO_BUILD_PIPELINING="${CARGO_BUILD_PIPELINING:-false}"

# In this workspace, parallel test builds can intermittently hit EXDEV when
# rustc writes metadata artifacts. Default to a single build job for tests,
# while still allowing an explicit override via CARGO_BUILD_JOBS.
if [[ "${1:-}" == "cargo" && "${2:-}" == "test" ]]; then
  export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}"
fi

mkdir -p "$CARGO_TARGET_DIR" "$RUSTC_TMPDIR"

if [[ $# -eq 0 ]]; then
  echo "usage: $(basename "$0") <command...>"
  echo "example: $(basename "$0") cargo check -p fusec"
  echo "repo: $ROOT"
  exit 1
fi

# Quiet mode (FUSE_QUIET=1): capture cargo test/build/check/clippy output; on
# success print only warnings plus a one-line summary, on failure dump the log.
quiet=0
if [[ "${FUSE_QUIET:-0}" == "1" && "${1:-}" == "cargo" ]]; then
  case "${2:-}" in
    test|build|check|clippy) quiet=1 ;;
  esac
fi

# FUSE_LEXER=seed builds and tests with the Rust lexer `lexer.rs` instead of the FUSE lexer
# (RFC 0018, `seed-lexer` feature).
if [[ "${1:-}" == "cargo" && "${FUSE_LEXER:-}" == "seed" ]]; then
  case "${2:-}" in
    test|build|check|clippy|run) set -- cargo "$2" --features fusec/seed-lexer "${@:3}" ;;
  esac
fi

if [[ "${1:-}" == "cargo" ]]; then
  log_file="$(mktemp "$RUSTC_TMPDIR/cargo-env.XXXXXX.log")"
  max_attempts="${CARGO_ENV_EXDEV_RETRIES:-6}"
  attempt=1
  status=0
  while :; do
    : >"$log_file"
    set +e
    if [[ $quiet -eq 1 ]]; then
      "$@" >"$log_file" 2>&1
    else
      "$@" 2> >(tee "$log_file" >&2)
    fi
    status=$?
    set -e
    if [[ $status -eq 0 ]]; then
      break
    fi
    if ! grep -q "Invalid cross-device link" "$log_file"; then
      break
    fi
    if (( attempt >= max_attempts )); then
      break
    fi
    echo "[cargo_env] EXDEV detected; retrying ($attempt/$max_attempts)" >&2
    find "$CARGO_TARGET_DIR" -type f \( -name '*.rmeta' -o -name '*.rmeta.*' \) -delete 2>/dev/null || true
    attempt=$((attempt + 1))
  done

  if [[ $quiet -eq 1 ]]; then
    if [[ $status -ne 0 ]]; then
      cat "$log_file" >&2
    else
      awk '/^warning:/{p=1} p{print} /^$/{p=0}' "$log_file" >&2
      awk '/^test result:/{for(i=2;i<=NF;i++){if($i=="passed;")p+=$(i-1); if($i=="ignored;")g+=$(i-1)}; n++}
           END{if(n) printf "  ok: %d passed, %d ignored\n", p, g; else print "  ok"}' "$log_file"
    fi
  fi

  rm -f "$log_file"
  exit $status
fi

exec "$@"
