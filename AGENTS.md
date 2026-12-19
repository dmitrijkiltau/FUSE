# AGENTS.md

Instructions for coding agents working in this repo. Explicit user instructions override this file; a nested `AGENTS.md` overrides this one for its subtree. PR process: see CONTRIBUTING.md.

## Operating Rules

### Workflow

1. **Orient:** Read `STATE.md` (if present) and the relevant project sections below. Don't re-explore what they already record. If either conflicts with the code, trust the code and fix the record.
2. **Locate:** Find symbols / line ranges with targeted search before reading anything.
3. **Plan:** For multi-step work, write a checklist (≤ 5 items) before editing. Skip for single-step tasks.
4. **Edit:** Group related edits; keep diffs minimal.
5. **Verify:** Run the narrowest check that proves the change (single test/file), then the gates under *Tests*. Not done until verified, or until the unverified part is stated explicitly.
6. **Record:** Update `STATE.md` when project state changed or work is handed off.

### Context & File Reading

- **Targeted inspection:** Read only the slices needed to confirm types, callers, and invariants. Full-file reads only when editing most of the file.
- **Capped output:** Limit search/grep/log output to the top relevant matches; summarize one line per hit.
- **No redundant work:** Don't re-read a file you just edited, re-run a passing check without a change in between, or re-search for something already located.
- **Quiet modes:** Use the flags under *Quiet output* for builds, tests, and suites.

### Code Edits & Tool Use

- **Surgical diffs:** Change only the lines needed. No restating unchanged code, no reformatting unrelated lines, no whole-file rewrites for local changes.
- **Batch independent calls:** Where the tool supports it, issue independent reads, searches, and checks in parallel. Validate after a group of related edits unless one step gates the next.
- **Scope lock:** Do exactly what was asked. No unrequested refactors, renames, or "while I'm here" fixes; note them under *Open* in `STATE.md` instead.
- **Fail fast:** If a dependency, file, or invariant is missing or ambiguous, stop and report the exact blocker rather than exploring broadly.

### Output & Reasoning

- **Zero fluff:** No greetings, preambles, recaps, or closing offers. Conclusion first; terse bullets or compact tables.
- **Structured deliverables:** Final output is one of: diff, file path + exact change summary, or pass/fail checklist. Always end with an *Unverified* line (or "none").
- **Bounded reasoning:** Focus on decision criteria and edge cases. No speculative alternatives unless asked.

### STATE.md

A snapshot of *now* for the next agent, not a log or diary. Local only: must be listed in `.gitignore`; never commit it. Create it from the template if missing and the work spans more than one session.

- **Overwrite, don't append.** Every section reflects current state; delete resolved items.
- **≤ 30 lines.** If over, compress; never add sections.
- **Facts only.** No VCS/working-tree status ("uncommitted", "staged", "WIP", "pushed", branch names), no timestamps, no raw logs or command output, no reasoning, nothing already in this file.
- **History: max 2 entries**, newest first, one line each (what changed + why if non-obvious). Adding a new entry drops the oldest.

```markdown
# STATE

## Current
- Goal: <one line>
- Status: <done | in progress: step N/M | blocked>

## Next
- <exact next action>

## Open
- <blocker / question / deferred item, or "none">

## History
- <latest change, one line>
- <previous change, one line>
```

---

## Overview

FUSE: a small, strict language for CLI apps and HTTP services (config, validation, JSON binding, OpenAPI built in). Rust workspace; native code via Cranelift (JIT and AOT).

## Layout

- `crates/fusec/` — compiler, runtime, LSP. Pipeline in `src/`:
  - `lexer.rs` (entry) → `parser.rs` → `loader.rs` (modules) → `frontend/canonicalize.rs` → `sema/` (type checks)
  - Both backends then apply `frontend/monomorphize.rs` and `frontend/interface_desugar.rs`: AST in `interp/mod.rs`; native in `ir/lower.rs` → `native/jit.rs` (heap/values: `native/value.rs`)
  - LSP: `src/bin/fuse-lsp.rs` + `src/bin/fuse_lsp/`
- `crates/fuse/` — package CLI behind `scripts/fuse`: dev/build/deps/cache, AOT (`src/aot.rs`).
- `crates/fuse-rt/` — shared runtime primitives (JSON, codec, config, bytes, errors).
- `crates/fusec/src/lexer.fuse` — the compiler's default lexer, written in FUSE; `lexer_fuse.rs` runs it on the native backend. `bootstrap/lexer/` holds its test driver and corpus.
- `tools/vscode/` — VS Code extension. `examples/` — sample programs, also used by tests.
- Specs: `spec/fls.md` (syntax/types), `spec/runtime.md` (runtime). Guides: `guides/` (hand-maintained). Decisions: `rfcs/`. Release/AOT policy: `ops/`, `governance/`.
- `STATE.md` — local, git-ignored progress snapshot (rules: [STATE.md](#statemd) above).

## Invariants

- AST and native backends stay observably equivalent (values, errors, output): change both and add a parity test. Put shared behavior in one module both call (e.g. `runtime_tooling.rs`).
- `lexer.fuse` and `lexer::lex_seed` in `lexer.rs` produce identical tokens and diagnostics: change both. `lex_seed` compiles `lexer.fuse`, so it must keep lexing it.
- Behavior change ⇒ update `spec/fls.md` or `spec/runtime.md` in the same change. New syntax, type-system, or boundary behavior needs an RFC (criteria: @CONTRIBUTING.md).
- Run cargo only via `scripts/cargo_env.sh` (EXDEV retry, single-job tests). Output goes to `tmp/fuse-target/`; binaries in `target/` are stale.

## Commands

| Task | Command |
|---|---|
| Type-check Rust | `scripts/cargo_env.sh cargo check -p fusec` |
| Build | `scripts/cargo_env.sh cargo build -p fusec` |
| Test (compiler) | `scripts/cargo_env.sh cargo test -p fusec` |
| Test (one file / one test) | `scripts/cargo_env.sh cargo test -p fusec --test <file> [<name>]` |
| Test (CLI, AOT) | `scripts/cargo_env.sh cargo test -p fuse` |
| Run a FUSE program | `scripts/fuse run --backend ast\|native <file.fuse>` |
| Use the Rust lexer instead | `FUSE_LEXER=seed scripts/cargo_env.sh cargo ...` |

## Tests

- Index and feature-to-test matrix: `crates/fusec/tests/README.md`.
- `crates/fusec/tests/`: `parser_fixtures.rs` (parser), `sema_golden.rs` (type checks, diagnostics), `parity_ast_native.rs` (backend parity), `lsp_*.rs` (LSP).
- `crates/fuse/tests/`: `project_cli.rs` (CLI), `aot_parity_lock.rs` (AST/native/AOT parity).

Gates, by what changed:

| Change | Gate |
|---|---|
| Language or runtime semantics | `scripts/semantic_suite.sh`, `scripts/authority_parity.sh` |
| LSP or VS Code extension | `scripts/lsp_suite.sh` |
| Either lexer | `scripts/bootstrap_lexer_check.sh` (slow, release build) |
| List building/indexing performance | `scripts/list_scaling_gate.sh` (release build) |
| Release or packaging | `scripts/release_smoke.sh` (slow, full pre-release gate) |

## Quiet output

- Pass `-q` to the semantic, parity, LSP, bootstrap-lexer, and release-smoke scripts, or set `FUSE_QUIET=1`.
- `FUSE_QUIET=1 scripts/cargo_env.sh cargo test|build|check|clippy ...`: success prints warnings plus `ok: N passed, M ignored`; failure prints the full log. The exit code is kept. `cargo run` is not captured.

## Conventions

- The workspace is rustfmt-clean (default config). Run `scripts/cargo_env.sh cargo fmt --all` before finishing; `-- --check` must pass (CI enforces it).
- A new builtin touches `sema/check.rs`, both backends, LSP completion (`fuse_lsp/completion.rs`), `spec/runtime.md`, and `guides/reference.md`.
- User-visible changes get an entry in the unreleased section of `CHANGELOG.md`. RFC status changes also go in `rfcs/README.md`.
- Bump versions only with `scripts/bump_version.sh <version>`.
