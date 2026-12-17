See @CLAUDE.md for operating rules and context on token-efficient execution.

See @CONTRIBUTING.md for the full development setup, required checks, and spec sync rules.

## Layout

- `crates/fusec` — compiler + runtime: `lexer`/`parser` → `frontend/` (canonicalize, desugar, monomorphize) → `sema/` (check, types) → backends `interp/` (AST) and `ir/lower.rs` → `native/jit.rs`. LSP: `src/bin/fuse-lsp.rs` + `src/bin/fuse_lsp/`.
- `crates/fuse` — CLI/package workflows (`scripts/fuse`), AOT build. `crates/fuse-rt` — shared runtime primitives.
- Specs: `spec/fls.md` (syntax/types), `spec/runtime.md` (runtime). Guides (hand-maintained): `guides/reference.md`. RFCs: `rfcs/`.
- `STATE.md` — local (git-ignored) progress notes; update it when handing off.

## Invariants

- AST and native backends must stay observably equivalent: a semantic change goes in both (`interp/mod.rs` and `ir/lower.rs` + `native/jit.rs`) plus a parity test.
- Behavior change ⇒ update the spec in the same change (see CONTRIBUTING.md table); contract-facing changes may need an RFC.
- Always run cargo via `scripts/cargo_env.sh` (EXDEV retry, single-job tests).

## Tests

- Fixtures: `crates/fusec/tests/parser_fixtures.rs` (parser), `sema_golden.rs` (sema), `parity_ast_native.rs` (backend parity), `module_function_scope.rs`. Test index: `crates/fusec/tests/README.md`.
- Default: `scripts/cargo_env.sh cargo test -p fusec` (or one file: `--test <name>`).
- Gates: `scripts/semantic_suite.sh`, `scripts/authority_parity.sh`, `scripts/lsp_suite.sh` (LSP changes), `scripts/release_smoke.sh` (release/packaging; slow).

## Quiet output (token-saving)

- Prefer `-q`/`--quiet` (or `FUSE_QUIET=1`) on the suite scripts, e.g. `scripts/semantic_suite.sh -q`.
- `FUSE_QUIET=1 scripts/cargo_env.sh cargo test|build|check|clippy ...`: success prints warnings + `ok: N passed, M ignored`; failure dumps the full log; exit code preserved. `cargo run` and non-cargo commands are not captured.
