# fusec test suite structure

This directory contains both semantic-contract tests and implementation smoke tests.

## Semantic-contract tests

Use `scripts/semantic_suite.sh` to run the canonical semantic suite.
These tests define language/runtime behavior expected to remain stable:

- `parser_fixtures.rs` - parser + canonical AST shape fixtures
- `frontend_canonicalize.rs` - frontend canonicalization guarantees
- `sema_golden.rs` - type-checking and semantic diagnostics
- `ast_authority_parity.rs` - AST authority and backend parity rules
- `parity_ast_native.rs` - AST/native behavior parity scenarios
- `module_function_scope.rs` - module-scoped symbol resolution/dispatch semantics
- `config_runtime.rs` - config/env/CLI boundary semantics
- `bytes_runtime.rs` - bytes encode/decode boundary semantics
- `refinement_runtime.rs` - refinement validation semantics
- `result_decode_runtime.rs` - tagged `Result<T,E>` decode semantics
- `db_pool_runtime.rs` - DB pool config/validation semantics
- `openapi_result_schema.rs` - OpenAPI schema semantics for tagged `Result`
- `tooling_surface.rs` - `text`/`list`/`fs`/`process` builtins, including `text.to_int`/`text.to_float`
- `i18n_module.rs` - `std:i18n` (RFC 0020): `[i18n]` config diagnostics, sema rules, AST/native parity, `from_request`, `Locale` boundary validation (AOT: `crates/fuse/tests/aot_parity_lock.rs`)
- `i18n_catalogs.rs` - `i18n:` typed catalogs (RFC 0020, stage 2): one failing fixture per `FUSE_I18N_*` catalog code, call-site typing, literal substitution and CLDR plurals on both backends, HTML escaping, `notes-htmx` (AOT: `aot_parity_lock.rs`; cache: `project_cli/run_dev_build.rs`)
- `locale_scalar.rs` - `Locale` as a boundary scalar (RFC 0022): `String`/`Locale` do not unify, no field/literal/interpolation, `body`/`form`/route-parameter validation on both backends (form on native), plain-string JSON, OpenAPI `enum` (AOT: `aot_parity_lock.rs`)
- `asset_imports.rs` - `.md`/`.json` asset imports and web asset imports (RFC 0024): loader values, diagnostics, and AST/native parity of the served `/_assets/` responses; the AOT case is `aot_parity_lock_web_assets_are_embedded` in `crates/fuse/tests/aot_parity_lock.rs`
- `check_cache.rs` - `fusec --check` cache: ignored when written by another compiler build
- `named_args.rs` - named arguments on function calls (RFC 0021): binding on local, imported, module-qualified, method and generic callees, skipped defaults, evaluation order, one fixture per `FUSE_CALL_*` diagnostic, AST/native parity; catalog placeholders by name are in `i18n_catalogs.rs`; also builtin named arguments (RFC 0023): checker binding and diagnostics, AST/native parity, HTTP optionals skipped as `null`, route builtins, and the docs test that `spec/runtime.md` names the parameters in `builtin_sigs.rs`
- `bootstrap_lexer_parity.rs` - FUSE lexer (`crates/fusec/src/lexer.fuse`, driver in `bootstrap/lexer/`) equals `lexer.rs` token by token
  (RFC 0017): levels 1-2, level 3 mutants (`--ignored`), `q01`..`q15` pins of `lexer.rs` quirks;
  AOT level 1 is `crates/fuse/tests/bootstrap_lexer_aot.rs`; `scripts/bootstrap_lexer_check.sh`
- `list_in_record_scaling.rs` - F10: list appends through a record field stay linear (AST, native), including `Id`/`Email`/refined elements

## Feature-to-test matrix

| Semantic area | Coverage tests | Behavior locked by tests |
| --- | --- | --- |
| Type rules | `parser_fixtures.rs`, `sema_golden.rs`, `frontend_canonicalize.rs`, `refinement_runtime.rs` | Canonical AST shape, type checking diagnostics, refined type constraints, HTML canonicalization requirements |
| Boundary contracts | `config_runtime.rs`, `bytes_runtime.rs`, `result_decode_runtime.rs`, `db_pool_runtime.rs`, `openapi_result_schema.rs` | Config/env/CLI binding, bytes/base64 behavior, tagged `Result<T,E>` JSON decode, DB pool config rules, OpenAPI schema mapping |
| Error mapping | `sema_golden.rs`, `ast_authority_parity.rs`, `parity_ast_native.rs`, `golden_outputs.rs`, `native_error_smoke.rs` | Compile-time semantic diagnostics, runtime error JSON/status mapping, backend parity for failure behavior |
| Dispatch and symbol resolution | `module_function_scope.rs`, `parity_ast_native.rs`, `ast_authority_parity.rs` | Module-scoped symbol resolution, local/import shadowing rules, cross-backend call dispatch equivalence |

Command gates:

- `scripts/semantic_suite.sh` is the semantic contract gate.
- `scripts/authority_parity.sh` is the backend semantic-authority parity gate.
- `scripts/release_smoke.sh` includes authority parity inside release checks.

## Smoke and implementation tests

The remaining files are backend smoke, performance-smoke, UX, ABI, and integration checks.
They are valuable for regressions but are not the primary semantic contract gate.

LSP-specific gates:

- `scripts/lsp_suite.sh` runs:
  - focused LSP contract tests (`lsp_contracts.rs`)
  - navigation/refactor safety coverage (`lsp_navigation_refactor.rs`)
  - signature help coverage (`lsp_signature_help.rs`)
  - completion ranking coverage (`lsp_completion_rank.rs`)
  - member-chain/import-aware completion coverage (`lsp_completion_member.rs`)
  - code-action quickfix/organize coverage (`lsp_code_actions.rs`)
  - shared diagnostics/index workspace snapshot reuse + structural-change fallback coverage (`lsp_workspace_incremental.rs`)
  - VS Code extension LSP binary path-resolution checks (`scripts/verify_vscode_lsp_resolution.sh`)
  - cancellation burst + large-workspace responsiveness budgets (`lsp_perf_reliability.rs`)
  - end-to-end UX smoke (`lsp_ux.rs`)
