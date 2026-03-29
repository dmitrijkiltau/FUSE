#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SCRIPT_DIR="$ROOT/scripts"
EXAMPLES_DIR="$ROOT/examples"

if [[ ! -d "$EXAMPLES_DIR" ]]; then
  echo "examples directory not found: $EXAMPLES_DIR" >&2
  exit 1
fi

status=0
FAILURES=()
while IFS= read -r -d '' file; do
  echo "checking $file"
  if ! "$SCRIPT_DIR/cargo_env.sh" cargo run -p fusec -- --check "$file"; then
    status=1
    FAILURES+=("$file")
    echo "example check failed: $file" >&2
  fi
done < <(
  find "$EXAMPLES_DIR" -type f -name '*.fuse' \
    ! -path "$EXAMPLES_DIR/reference-service/*" \
    ! -path "$EXAMPLES_DIR/strict_arch_demo/*" \
    ! -path "$EXAMPLES_DIR/dep_import/*" \
    -print0
)

check_package_example() {
  local label="$1"
  shift
  echo "checking package $label"
  if ! "$SCRIPT_DIR/fuse" check "$@"; then
    status=1
    FAILURES+=("package $label")
    echo "package example check failed: $label" >&2
  fi
}

check_package_example "examples/reference-service" --manifest-path "$EXAMPLES_DIR/reference-service"
check_package_example "examples/strict_arch_demo (--strict-architecture)" --manifest-path "$EXAMPLES_DIR/strict_arch_demo" --strict-architecture
check_package_example "examples/dep_import" --manifest-path "$EXAMPLES_DIR/dep_import"

if [[ "$status" -ne 0 ]]; then
  echo >&2
  echo "check_examples.sh failures:" >&2
  for failure in "${FAILURES[@]}"; do
    echo "  - $failure" >&2
  done
fi

exit "$status"
