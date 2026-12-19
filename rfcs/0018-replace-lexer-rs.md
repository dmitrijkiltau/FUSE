# RFC 0018: Replace `lexer.rs` with the FUSE Lexer

- Status: Implemented
- Authors: FUSE maintainers (draft)
- Created: 2026-12-17
- Updated: 2026-12-18
- Related PRs: N/A
- Related issues: N/A (follow-up named in RFC 0017, section 9)

## Summary

Make `bootstrap/lexer/lexer.fuse` the lexer that `fusec` and the LSP use, by embedding it in
`fusec` and running it on the native backend in-process. `lexer.rs` stays as the stage-0 seed and
test oracle.

**This RFC is not ready to accept.** RFC 0017 proved that the two lexers are equal, but the FUSE
lexer is about 2,000 times slower. It stays within every LSP budget, yet each edit in a 36 KB file
would go from under 5 ms to 0.6–0.8 s. The largest cause is a fixable runtime defect (section 2).
The proposal is to fix that first, measure again, and decide then.

## Motivation

- One definition of the language's surface syntax, written in FUSE, instead of a Rust one and a
  FUSE one that must be kept equal.
- A real, performance-sensitive FUSE program inside the toolchain. Porting the lexer already found
  several language bugs; running it on every compile keeps finding them.

There is no user-visible benefit: tokens and diagnostics are identical by construction. That is why
the speed gate below is strict.

## Non-goals

- Porting the parser. It needs finding F10 (RFC 0017, section 8) resolved; the lexer does not.
- Any change to tokens, diagnostics or syntax.
- Removing `lexer.rs`.

## Detailed design

### 1. Where things stand

Gates from RFC 0017, section 9:

| Gate | State |
|---|---|
| G1: levels 1–3 and N green on AST, native, AOT | Met |
| G2: budget green, LSP latency measured | Met; numbers in RFC 0017, section 9.1 |
| G3: callable from Rust | API exists (section 3); integration not built |
| G4: comparison gate in `release_smoke.sh` | Met; must stay after the switch |
| G5: F10 fixed or scoped out | Scoped out here (see Non-goals) |

### 2. Prerequisite: speed

**Finding F13: reading one map entry copies the whole map.** `fuse_native_get_index`
(`native/jit.rs`) has a no-copy path for lists but converts a map with `to_value` first; the AST
backend shows the same cost. For 35,740 lookups:

| Map size | AST | Native | Native with a no-copy path (prototype) |
|---|---|---|---|
| 1 entry | 35–40 ms | 12–13 ms | 3 ms |
| 63 entries | 331–407 ms | 355–362 ms | 4 ms |

The lexer does one to three such lookups per character. **Fixed (phase 1, 2026-12-18)** on both
backends: map reads of a local variable are done in place (`eval_local_index` in `interp/mod.rs`,
`native_map_lookup` in `native/jit.rs`). Same 35,000 reads of a 63-entry map after the fix: AST
53 ms, native 5 ms. A lex of the 35.7 KB file on native dropped from 575–623 ms to 221 ms, and the
`edit` input from 3.9 to 2.4 ms. `scripts/list_scaling_gate.sh` has a map case that fails on the
unfixed code (AST 2.9 s, native 15 s, against a 2 s budget).

Two related costs remain and are not part of F13:

- **F14, AST: passing a map to a function (or reading it from a struct field) copies it.** Maps
  are `HashMap`s inside `Value::Map`; lists became `Arc` copy-on-write in `c89134b`, maps did not.
  1,000-entry map, 20,000 calls: AST 4.0 s. Not on the native path (handles), so it does not affect
  the speed gate; it does mean the AST backend stays slow for the lexer. Fix: the same `Arc` change
  for `Value::Map`, about 400 lines across both backends.
- **F15, native: writing `m[k] = v` is O(size).** 35,000 writes: 284 ms (1 entry), 667 ms (63
  entries). `lex` builds six tables per call, which is part of the fixed cost below.

**Fixed cost per call. Fixed (phase 2, 2026-12-18).** `lex` rebuilt six lookup tables on every
call (1.6 ms), and the parser calls the lexer once per `${...}`. The tables are now a
`config FuseLexerTables` in `lexer.fuse`: configs are evaluated once per program, so `lex` has no
setup cost. A `${x}` fragment now takes 0.047 ms.

**Other phase 2 changes** (native, 35.7 KB file: 221 ms before, 67.8 ms after):

- Struct literals no longer convert every field to a `Value` to validate it:
  `fuse_native_validate_struct` first checks the native value against the field type in place
  (`native_value_matches`) and only falls back to the converting path when unsure. Building the
  12,657-token `LexResult` alone cost 127 ms. `parity_struct_literal_validates_dynamic_fields`
  pins that bad list items, map values and optionals are still rejected identically.
- The scan works on character indexes and converts to byte offsets once at the end, and only for
  non-ASCII input (`text.byte_len(src)` equals the character count for ASCII).
- Identifiers and punctuation are built in one pass instead of through `join` (about 22 ms).
- **F16, AST:** `fusec --run file -- --flag` called `main` without loading `config` declarations,
  so any config read failed with "unknown config". Fixed in `call_function_with_named_args`
  (`parity_configs_are_loaded_when_main_is_called_with_flags`).

**Phase 2b: runtime hostcalls (2026-12-18).** Timing every native hostcall of one lex showed the
struct hostcalls were only about 14 ms of the 68; the rest was `eq`, `not_eq`, `add` and
`dynamic_op` (about 100k calls per lex, 80–150 ns each), which converted both operands to a `Value`
(cloning strings) and converted the result back. They now read Ints, Bools and plain strings in
place and fall back to the general path for everything else (`native_add_fast`,
`native_compare_fast`, `native_dynamic_fast` in `native/jit.rs`); struct field maps are created
with their final capacity. Division and mixed operands still take the general path, so their
errors are unchanged (`parity_dynamic_operators_on_scalars_and_strings`). Result: the 35.7 KB
file lexes in 38.5 ms (was 67.8), the 15 KB `lexer.fuse` in 14.3 ms.

**What the gate measures.** 38.5 ms is the time `lex` takes inside FUSE (`bench.fuse`, min of five
runs, release build). The in-process `bootstrap_lexer_latency` table reports 74 ms for the same
file because `NativeVm::call_function` also converts the 12,657-token result into Rust `Value`s
(about 2.8 µs per token). The integration in section 3 will read the result from the native heap
instead, which has not been built or measured; its cost is the open number for phase 3.

**Where the remaining time went (before phase 2b).** A scratch lexer with no token creation takes 44.6 ms
(`text.chars` is 7 ms of it); token creation is about 23 ms. Dropping `Token` fields would save at
most about 11 ms (segments 6.4, float 4, bool 0.8) and changes the RFC 0017 API. Source-level
changes alone are therefore expected to reach 55–60 ms, not 50. Getting under 50 ms needs runtime
work: per-struct `HashMap`s with cloned `String` keys, and per-token allocations.

**Speed gate.** On native, in-process, measured by `bootstrap_lexer_latency`:

| Input | Now | Required |
|---|---|---|
| 35.7 KB file | 38.5 ms in FUSE; 74 ms in the latency test, which adds result conversion (was 630–831 ms) | ≤ 50 ms |
| One `${x}` fragment | 0.047 ms (was 1.6 ms) | ≤ 0.1 ms |

50 ms is a quarter of the tightest LSP budget (200 ms, warm completion). The fragment gate is met;
the large-file gate is met for the lex itself and not for the latency test's figure (see above).
If the integration cannot read the result cheaply, this RFC should be rejected and the FUSE lexer
kept as a conformance test.

### 3. Integration: embed the source, run it natively

- `fusec` embeds `lexer.fuse` with `include_str!`. On first use, `lexer.rs` lexes it, the normal
  pipeline compiles it, and a `NativeVm` is kept for later calls.
- `lexer::lex` keeps its signature. It calls `NativeVm::call_function("lex", …)`, a public API
  today, and converts the result to `Vec<Token>` and `Diagnostics`. Callers do not change.
- `lexer.fuse` itself is always lexed by `lexer.rs`. This ends the recursion and means a broken FUSE
  lexer can never prevent building a fixed one.
- A compile or runtime failure in the embedded lexer is an internal compiler error. It does not
  fall back to `lexer.rs` silently, because that would hide a divergence.
- A Cargo feature, `seed-lexer`, builds a `fusec` that uses only `lexer.rs`, for recovery and for
  comparison.

Measured on the current code: load, compile and first call take 28–46 ms, and memory stays at
140 MB over 31 calls on the 35.7 KB file, because the native heap is collected between calls from
Rust. The 28–46 ms is paid once per process, so it matters for short commands such as `fuse check`
and not for the LSP.

**Phases 3 and 4 as built (2026-12-18).** Phase 3 added the integration behind a non-default
`fuse-lexer` feature; phase 4 made it the default and turned the feature around: `seed-lexer` in
`fusec` (and `fuse`) builds `lexer.rs` instead, and `FUSE_LEXER=seed scripts/cargo_env.sh cargo ...`
does the same for scripts and tests.

- `lexer::lex_seed` is the old Rust lexer; `lexer::lex` calls `lexer_fuse::lex` unless the
  `seed-lexer` feature is on.
- `lexer_fuse` keeps one `NativeVm` per thread, built on that thread's first call. While it is
  being built (and if a call ever re-enters), `lexer_fuse::lex` answers `None` and `lex` uses the
  seed, so `lexer.fuse` is always lexed by `lexer.rs`.
- The result is read off the native heap (`NativeVm::call_function_read`), not converted to
  `Value`s. A failure is `internal compiler error: FUSE lexer: ...`; there is no fallback.
- The language server calls `lexer::warm_up()` while answering `initialize`, so the first
  diagnostics do not pay for the build (about 0.9 s in a debug build, about 46 ms in release).
- `lexer.fuse` moved to `crates/fusec/src/lexer.fuse` and is embedded with `include_str!`, so
  `cargo package` includes it. `bootstrap/lexer/dump.fuse` and `bench.fuse` import it by its
  repository path; the AOT test rewrites that import for its temporary project.
- The lexer's `config FuseLexerTables` would have read the user's `config.toml`, `FUSE_CONFIG` and
  `FUSE_LEXER_TABLES_*` variables like any config, so a broken project config could have stopped
  the compiler. The lexer's VM is therefore isolated (`NativeVm::isolate_configs`): configs take
  their declared defaults only. `the_lexers_configs_ignore_the_users_project` fails without it.
- A thread that lexes builds its own VM (about 30–90 ms and about 100 MB resident). The compiler
  and the language server lex on one thread; `fuse dev` spawns a thread that may lex, and pays it
  once.

Measured in release with the feature on (`bootstrap_lexer_latency`, column `lex()`, the compiler's
own entry point including the heap read): 35.7 KB file 40.9 ms (gate 50 ms); 15 KB `lexer.fuse`
11.4 ms; 161-byte edit 0.23 ms. A one-character `${x}` fragment measures 0.10 ms in that table and
0.040 ms in a 20,000-call loop (`a + b * 2`: 0.049 ms), so the 0.1 ms gate holds. Resident memory
after repeated large lexes: 134 MB.

### 4. The switch

`scripts/bootstrap_lexer_check.sh` stays in `release_smoke.sh` permanently. A change to either
lexer that makes them disagree fails the release.

## Alternatives considered

- **AOT library with a C ABI.** No startup compile, but it needs a new output kind and a stable ABI
  for FUSE values, both contract-facing. AOT lexes at about the same speed as native (735–757 ms
  against 818–831 ms in the same runs), so it would only save the 28–46 ms. Reconsider it if that
  startup cost turns out to matter.
- **A subprocess per call.** Rejected in RFC 0017: the parser and the LSP call the lexer too often.
- **Caching tokens per unchanged line.** Helps edits but not the first lex or the command line, and
  multiline strings make it error-prone. Not needed if the speed gate is met.
- **Keep `lexer.rs` and never switch.** Costs nothing more: the FUSE lexer remains a conformance and
  performance test. This is the outcome if the speed gate fails.

## Compatibility and migration

Compatible. No language, CLI or diagnostic change, and no migration. `fusec` would use more memory
and start 28–46 ms slower.

## Test plan

- F13: an AST/native parity test for map reads (missing key, non-string key, boxed map) and a
  time budget for large-map reads, next to `scripts/list_scaling_gate.sh`.
- `bootstrap_lexer_latency` becomes a check against the speed gate.
- The full `fusec`, `fuse` and LSP suites run with the FUSE lexer active and with `seed-lexer`.
- `scripts/check_lsp_latency_slo.sh` passes with the FUSE lexer active.
- A test that a runtime error in the embedded lexer is reported as an internal error.

## Documentation updates

- `CHANGELOG.md`; `README.md` (build features).
- `spec/` is unchanged, since behavior is unchanged.

## Risks

| Risk | Likelihood | Mitigation |
|---|---|---|
| The speed gate is not reachable | Medium | Phase 1 stands on its own; reject this RFC if phase 2 misses the gate |
| A miscompile in the native backend breaks every compile | Low | levels 1–3 run on native in the release gate; `seed-lexer` build for recovery |
| `NativeVm` state interferes with a running user program or with LSP threads | Unknown, not tested | settle in phase 3 before any switch; one VM per thread if needed |
| Slower startup for short commands | Certain (28–46 ms) | accept, or use the AOT library alternative |

## Rollout plan

1. Fix F13 on both backends. Independent of this RFC's outcome. **Done 2026-12-18.**
2. Build the tables once, profile, and measure against the speed gate. **Decision point: accept or
   reject this RFC.**
3. Integrate behind a non-default Cargo feature and run all suites with it on. **Done 2026-12-18.**
4. Make it the default and add `seed-lexer`. **Done 2026-12-18.**

Completion: the FUSE lexer is the default, the speed gate and LSP budgets hold, and all suites pass
in both configurations.

## Open questions

Resolved by the maintainer on 2026-12-18: 50 ms is the right gate for the 35.7 KB file, and
28–46 ms of extra startup is acceptable for `fuse check`.

**Resolved (2026-12-19): the use-case benchmark.** `scripts/use_case_bench.sh` runs the CLI
through `scripts/fuse`, which is a debug build. With the first FUSE-lexer build
`reference_service.migrate_ms` was 450 ms against a limit of 432 ms (baseline 288 ms), because
`fuse migrate` lexes about 40 KB of source and a debug build lexes at 3–4 ms per KB. The maintainer
chose to make the lexer faster instead of raising the baseline. Four changes, none of which touch
the language:

- The compiler's own VM compiles for start-up speed (`NativeVm::for_compiler`): Cranelift's
  single-pass register allocator, and no IR verifier in release builds for any JIT. The first lex
  went from 26 ms to 12 ms; the generated code is about 3% slower.
- `Token` has four fields instead of eight: Bool, Int and Float travel in `text` and are parsed by
  the reader, and `segments` is null except for InterpString. This took the 35.7 KB file from 35 to
  29 ms.
- List `+` no longer copies its right operand.
- The dev profile optimizes Cranelift (root `Cargo.toml`), which also made every JIT compile in
  debug builds faster.

Release builds, 3–4 runs each:

| Command | `seed-lexer` | FUSE lexer, first build | FUSE lexer, final |
|---|---|---|---|
| `fuse migrate` (reference service) | 77–86 ms | 173–216 ms | 134–139 ms |
| `fuse check examples/project_demo.fuse` | 2–3 ms | 36–40 ms | 18 ms |

`use_case_bench` now passes with `migrate_ms` at 391–401 ms (limit 432 ms); every other metric is
below its baseline. What remains is the one-time startup (about 12 ms to compile the lexer plus
about 3 ms to load it) and about 0.8 ms per KB of source. The next gains would need runtime work:
`make_struct` (a `HashMap` with cloned `String` keys per token), the string `+` in identifier
scans (one allocation per character) and the `write_through` call on every variable store.

## Decision log

- 2026-12-17: Proposed
- 2026-12-18: Phase 1 done: F13 fixed on both backends; F14 and F15 recorded
- 2026-12-18: Open questions resolved (speed gate and startup cost accepted as written)
- 2026-12-18: Phase 2 done: fragment gate met (0.047 ms); large file 67.8 ms vs 50 ms
- 2026-12-18: Phase 2b (time-boxed runtime work): large file 38.5 ms in FUSE (74 ms with result conversion in the latency test)
- 2026-12-18: Accepted. The 50 ms gate applies to lex time inside FUSE; phase 3 must show lex plus reading the result from the native heap stays under 50 ms
- 2026-12-18: Phase 3 integration built behind `fuse-lexer` (section 3); `lex()` on the 35.7 KB file 40.9 ms
- 2026-12-18: Phase 4: the FUSE lexer is the default, `seed-lexer` builds `lexer.rs`; `lexer.fuse` moved into `crates/fusec/src`; the lexer VM ignores user config. Implemented
- 2026-12-19: Benchmark regression resolved by speeding the lexer up (see Open questions); all suites and `release_smoke` pass in both configurations. Implemented
