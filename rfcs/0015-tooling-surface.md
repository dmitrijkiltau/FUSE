# RFC 0015: Tooling Surface — Text, List, File and Process Primitives

- Status: Implemented
- Authors: FUSE maintainers (draft)
- Created: 2026-12-15
- Updated: 2026-12-16
- Related PRs: N/A
- Related issues: N/A (groundwork for a bootstrap strategy RFC; not yet written, to be numbered 0016 or later)

## Summary

Add the smallest closed set of runtime primitives that lets a FUSE program read a source file,
walk its characters, and report a result with an exit code:

| Surface | Signature | Capability |
|---|---|---|
| `text.len` | `(s: String) -> Int` | none |
| `text.byte_len` | `(s: String) -> Int` | none |
| `text.chars` | `(s: String) -> List<String>` | none |
| `text.slice` | `(s: String, start: Int, count: Int) -> String` | none |
| `list.len` | `(xs: List<T>) -> Int` | none |
| `fs.read` | `(path: String) -> String!fs.error` | `requires fs` |
| `fs.write` | `(path: String, contents: String) -> Unit!fs.error` | `requires fs` |
| `process.exit` | `(code: Int)` | none (statically restricted) |

It also defines `?[` out-of-bounds behavior for lists, sets a required performance gate for list
operations, allows `List<T> + List<T>` in the type checker, and lists conformance fixes
(AST/native divergences and guide/runtime mismatches).

## Motivation

FUSE is a CLI/HTTP language, but today a CLI tool cannot read a file, cannot look at a single
character of a string, and cannot choose its exit code. This blocks tooling written in FUSE and,
in particular, the long-term self-hosting goal (a lexer is the smallest meaningful first step).

Probes on branch `1.4.0` at `1b94ed5`, with `fuse run --backend ast` and `--backend native`
(same outcome on both).
The divergences F1–F3 found by the same probes were fixed afterwards (section 7).

| Probe | Result |
|---|---|
| `"abc"[0]` | runtime error: index access not supported |
| `s.len()`, `s.slice(0, 1)`, `xs.push(2)`, `m.keys()` | runtime error |
| `len("a")`, `str(1)`, `int("12")`, `exit(3)` | fails: no such builtin |
| `fs.read("x")` | fails: unknown identifier `fs` |
| `"a" < "b"` | fails: strings have no ordering |
| `input()` at end of stdin | fatal `input requires stdin data in non-interactive mode` |
| `xs + [x]`, `s + "x"`, `==` on strings | work under `run`; `check` and `build` rejected `xs + [x]` (section 3) |
| character classification with a `Map<String, Bool>` literal | works |
| recursive `enum Expr` with `Add(Expr, Expr)` and `match` | works |
| `-- --path=x --verbose` bound to `fn main(path: String, verbose: Bool = false)` | works |

A lexer needs to read its input, walk its characters and set an exit code; none of the three is
possible today. At realistic input sizes, list performance is a further blocker (section 3).

## Non-goals

- A general standard library: no `split`, `trim`, case mapping, formatting, regex helpers,
  parsing helpers (`json.decode("12")` already yields an `Int`).
- Directories, globbing, file handles, streaming, `fs.exists`/`fs.list` (deferred to the bootstrap RFC
  if the bootstrap design needs them).
- Methods on builtin values, bare global builtins, or any new syntax besides the `fs`
  capability name.
- Changing semantic authority (parser + frontend canonicalization + sema stay authoritative).
- Character-code or ordering builtins (`ord`): classification via `Map<String, Bool>` lookup
  already works.

## Detailed design

### 1. Naming principle: namespaced builtins only

All additions live in namespaces (`text`, `list`, `fs`, `process`), matching `json.*`, `time.*`,
`crypto.*`. No bare global builtins are added.

Reasons: (a) probing shows builtin/user-declaration shadowing already diverges between backends
(Appendix A, R3), so a new bare name such as `len` would silently change programs that declare
`fn len`; (b) local bindings already shadow namespaces on both backends
(locals named `json`, `time`, `text`, `list`, `fs` and `process` all run), so namespaces are safe to add.

### 2. `text` and `list`

- `text.len(s)` returns the number of Unicode scalar values in `s`.
- `text.byte_len(s)` returns the length of `s` in UTF-8 bytes. It exists so a FUSE lexer can
  report byte-offset spans like `crates/fusec/src/lexer.rs`; without `ord` or string ordering,
  FUSE code cannot derive a character's encoded width.
- `text.chars(s)` returns a `List<String>` with one element per scalar value; `text.chars("")`
  is `[]`.
- `text.slice(s, start, count)` returns the substring of `count` scalar values starting at
  `start`. `start >= 0`, `count >= 0`, `start + count <= text.len(s)`; otherwise a runtime
  error with the existing code `runtime_range_error`. The signature uses `count` (not an end
  index) because `a..b` ranges elsewhere in FUSE are inclusive.
- `list.len(xs)` returns the element count of any `List<T>` in O(1). It is a compiler-known
  builtin; no interface or generic machinery is involved.
- All five are pure and need no capability.

### 3. List concatenation and performance gate

Type rule: `List<T> + List<T>` is valid and yields `List<T>`, with element types unified as in a
list literal. `fuse run` already executed it, but `check` and `build` (including AOT) rejected it
with `binary operator requires numeric types`, so no checked program could grow a list. It is the
only way to append; no `list.push` is added.

No new API, but the primitives above were not usable for tooling at the list costs measured in
Appendix C (scan time grew quadratically, and native memory reached 8.5 GB at 8,000 elements).
For scale, `lexer.rs` is about 16,700 bytes.

Required on release builds of both AST and native:

- a program that builds a 20,000-element list with `xs = xs + [e]`, passes it to a function and
  reads every element by index completes within 2 s and 256 MB peak memory.

The cause was full-list copies: both backends copied on read and call, and native also kept a full
copy from every append. Lists now share storage between versions, with observable list semantics
unchanged. Measured on the program above: 0.06 s and 12 MB (AST), 0.01 s and 20 MB (native).
`scripts/list_scaling_gate.sh` enforces the budget in `release_smoke.sh`.

### 4. `?[` out-of-bounds semantics

`guides/reference.md` documents `items?[0]` as `null` when out of bounds, but both backends
raise `index out of bounds` (Appendix A, R4). Proposal (option A): define `x?[i]` as `null` when
`x` is `null` or `i` is out of range for a `List`; `Map` missing keys already yield `null`.
Option B: keep the runtime error and correct the guide.

Decided: A. It relaxes a fatal error into `null`, so no program that runs today changes
meaning, and it makes bounds-safe scanning (`cs?[i] ?? ""`) possible without a length call.
A search of the specs found no rule for out-of-range optional reads: `spec/fls.md` calls `x?[idx]`
an optional access form, and `spec/runtime.md` only says optional access in assignment targets
errors on a `null` base. Assignment targets are unchanged by this proposal.
String indexing stays unsupported; use `text.chars`. So that A is usable, `check` also accepts
`?[` on a `List` or `Map` that is not optional; it rejected that before, although `run` executed it.

### 5. `fs` capability

Grammar delta:

```ebnf
Capability := "db" | "crypto" | "network" | "time" | "fs"
```

Builtins:

- `fs.read(path: String) -> String!fs.error`: reads the whole file as UTF-8.
- `fs.write(path: String, contents: String) -> Unit!fs.error`: creates or truncates the file;
  the parent directory must exist; no atomicity guarantee.
- `fs.error` fields: `code: String`, `message: String`, `path: String`.
- Codes: `not_found`, `permission_denied`, `is_directory`, `invalid_utf8`, `invalid_path`,
  `io_error`.
- Paths are passed to the OS unchanged and resolve against the process working directory (not
  the package root). There is no sandbox; the capability gate is compile-time only, like the
  other capabilities.

Capability rules are identical to the existing ones: a module using `fs.*` must declare
`requires fs`; callers of imported functions must declare the callee module's capabilities;
`transaction:` rejects non-`db` capability use (this includes `fs`); `spawn` blocks reject
`fs.*` alongside the other side-effect builtins; `--strict-architecture` capability purity
includes `fs`. AOT sealing is unaffected (no runtime compilation involved).

`fs.read` is runtime I/O. It is not an import loader and does not touch import resolution;
`governance/EXTENSIBILITY_BOUNDARIES.md` §2 gets one sentence stating this.

### 6. `process.exit`

`process.exit(code: Int)` flushes stdout/stderr and terminates the process with `code`.
`code` must be in `0..255`, otherwise `runtime_range_error` is raised instead of exiting.
It does not use the AOT fatal envelope. `fuse run` forwards the code.

Static restriction: rejected inside `service` route bodies, `spawn` blocks, `transaction:`
blocks and `test` blocks with `FUSE_EXIT_CONTEXT`. No capability is required (see Open
questions). The call is a statement of type `Unit`; unreachable-code diagnostics are out of
scope.

### 7. Conformance fixes (fixed for `1.4.0`)

Fixed in `9290c16`; see the regression tests. These restore documented or AST behavior and need no
RFC (`CONTRIBUTING.md`: "bug fixes that restore already documented behavior"). The original
reproducers are in Appendix A.

| # | Defect (before the fix) | Behavior now | Regression test |
|---|---|---|---|
| F1 | `break`/`continue` inside a `match` block arm inside a loop fails native compile | same as AST | `parity_loop_control_inside_match_and_if` |
| F2 | `opt ?! Err(...)` propagation: native ends the program with `run error: ...`, AST returns an `Err` to the caller's `match` | AST behavior | `parity_bang_propagates_err_to_caller`, `parity_bang_inside_transaction_rolls_back_before_caller_resumes` |
| F3 | user `fn print` shadows the builtin in AST, but the builtin wins in native | user declaration wins on both | `user_function_shadows_bare_builtin_across_backends` |

Found while writing the acceptance example and fixed with step 3 or in the follow-ups:

| # | Defect (before the fix) | Behavior now | Regression test |
|---|---|---|---|
| F4 | native fails to compile arithmetic other than `+`, ordering, `!`, `and`/`or`, and conditions when an operand is a list element or struct field (`t.v < 5`) | same as AST | `parity_operators_on_field_and_element_operands` |
| F5 | AST evaluates type field defaults in the caller's module (`unknown identifier` when the default calls a function of the type's module) | defaults evaluate in the declaring module | `field_defaults_evaluate_in_declaring_module_across_backends` |
| F6 | `fuse check` rejects `alias.Enum.Variant` (`enum Zone has no member Local`) | resolves like `alias.Type` | `enum_variants_resolve_through_module_alias_across_backends` |
| F7 | native treats a bare variant pattern of an imported enum as a new binding, so it matches every value | matches that variant, as in AST | `enum_variants_resolve_through_module_alias_across_backends` |
| F8 | AST `match` cannot match a user enum variant named `None`/`Some` (the builtin option pattern wins) | the user variant wins when the value is an enum that declares it | `parity_user_enum_variants_named_none_and_some` |
| F9 | `and`/`or` evaluate both operands on both backends | short-circuit (`spec/runtime.md`, expression operator behavior) | `parity_and_or_short_circuit` |

F9 is a semantic change: the specification did not state evaluation order, and no released program can
rely on the right operand running (FUSE has no users yet). A lexer needs it for guards such as
`i < n and xs[i] > 0`.

Known limit: native resolves `None`/`Some` patterns by name for the whole program, so a program
that declares a user variant named `None` or `Some` cannot also match `None`/`Some` on an optional
value natively (compile error `match on non-enum`); the AST backend decides by the value.
Not fixed here.

### 8. Charter compliance

| Question (`IDENTITY_CHARTER.md` filter) | Answer |
|---|---|
| Strengthens CLI/HTTP boundary-centric development? | Yes: file access is a typed, capability-gated boundary with a declared error domain; exit codes make CLI contracts explicit. |
| Preserves deterministic cross-backend semantics? | Yes, by design; every surface gets AST/native/AOT parity tests. File results depend only on the OS. |
| Specifiable without hidden behavior? | Yes: no implicit conversions, no syntax beyond one capability name; the `+` rule reuses list-literal unification. |
| Keeps the language equally small? | Eight functions, four namespaces, one capability value, one operand pair for `+`. |
| Compatible with the "Will Not Do" list? | Yes: checked against the full list (as amended by RFC 0016); no conflict. |

### 9. CI gate duration

Implementation-only (no language contract change); tracked here because `1.4.0` adds tests and a
performance gate to the same pipelines. Measured on 2026-12-15, `ubuntu-24.04`:

| Workflow | Warm cache | No cache |
|---|---|---|
| Pre-release Gate (`release_smoke.sh`) | 4m14s | 7m15s and 8m47s |
| Reliability Repeat (`--iterations 2`) | 2m37s | 7m48s |

Findings:

- The slow runs logged `No cache found` and compiled 124 crates; warm runs compiled 11–17.
- `scripts/cargo_env.sh` defaults `CARGO_BUILD_JOBS=1` for every `cargo test` (a workaround for
  `Invalid cross-device link` errors on some local filesystems), so CI compiles test dependencies
  one crate at a time.
- `Swatinem/rust-cache` does not save a cache from a failed job by default, so the run after a
  failure starts cold.
- A cache saved by a pull request is not visible to `main`, and GitHub evicts caches unused for
  7 days. The first runs on `main` after the merge were cold (previous runs there: March).
- In the warm Pre-release Gate, `cargo test -p fuse` takes 112 s of 232 s; its largest test is
  `aot_parity_lock` (84 s).

Changes, in both `pre-release-gate.yml` and `reliability-repeat.yml`:

1. Set `CARGO_BUILD_JOBS: 4` in the job `env` (standard runners for public repositories have
   4 vCPUs). The script keeps its local default and its retry on the cross-device error.
2. Set `cache-on-failure: true` on the `Swatinem/rust-cache` step.
3. Add a `schedule` trigger (twice a week) so `main` keeps a cache that pull requests can restore.

Measured after the change (`ubuntu-24.04`):

| Workflow | Warm cache | No cache |
|---|---|---|
| Pre-release Gate | 3m24s (was 4m14s) | 4m19s (was 7m15s and 8m47s) |
| Reliability Repeat | 1m48s (was 2m37s) | 3m26s (was 7m48s) |

Accepted: one cold and one warm run of each workflow were compared, and all four are faster. No
gate was removed or weakened. If warm runs are still too slow, look at `aot_parity_lock` next.

## Alternatives considered

1. Methods on builtin values (`s.len()`). Rejected: builtin values have no method dispatch
   (`value is not a struct`), and adding it needs either magic or interface impls on builtins.
2. Bare globals (`len`, `exit`). Rejected: see section 1 (shadowing divergence, name collisions).
3. `text.slice(s, from, to)`. Rejected: ranges are inclusive elsewhere; `count` avoids off-by-one.
4. Fix only `input()` EOF. Rejected: no output path, no random access, still no characters.
5. Extend compile-time asset imports. Rejected: paths are known only at runtime.
6. Host intrinsics declared from FUSE source (FFI). Rejected: conflicts with the closed,
   boundary-first identity and the no-plugin stance.

## Compatibility and migration

Additive, targeting `1.4.0` together with the conformance fixes (`1.3.0` is the HTMX release).

| Surface | Change | Migration |
|---|---|---|
| `text`, `list`, `fs`, `process` namespaces | new | none; locals shadow namespaces (verified for all four) |
| `requires fs` | new capability value | none |
| `x?[i]` on lists | out-of-bounds yields `null` (option A) | none for programs that run today |
| F1–F3 | native behavior corrected | none |
| List performance | faster, less memory; semantics unchanged | none |
| `List<T> + List<T>` | accepted by `check` and `build` | none; only relaxes a diagnostic |

Not yet verified: user-declared functions or types named `text`, `list`, `fs` or `process`.
Required before acceptance (see Test plan, `namespace_collision`).

New migration note: `guides/migrations/1.3-to-1.4.md` ("no source migration required").

## Test plan

- `text_sema`, `text_runtime`: arity/type errors, empty string, multi-byte scalars, `slice`
  bounds, `byte_len` on multi-byte scalars, `runtime_range_error`.
- `sema_golden`: `list_concatenation_*` for accepted pairs, incompatible element types and other
  arithmetic on lists.
- `list_scaling_gate`: the section 3 program, checked for time and peak memory on AST and native
  release builds (a script like `scripts/check_lsp_latency_slo.sh`).
- `list_len_runtime`: empty list, nested lists, parity.
- `list_optional_index`: `?[` on null base, in range, out of range, `Map` missing key.
- `fs_capability`: missing `requires fs`, cross-module leakage, `transaction:`/`spawn`/strict
  architecture rejections.
- `fs_runtime`: read/write round-trip, each `fs.error` code except `io_error` (no portable
  trigger), invalid UTF-8, relative path.
- `exit_runtime`: exit codes 0/1/255, range error at 256, `FUSE_EXIT_CONTEXT` in route,
  `spawn`, `transaction:`, `test`; AOT exit code.
- `namespace_collision`: local, function, type and parameter named `text`, `list`, `fs`,
  `process`.
- `parity_ast_native`, `ast_authority_parity`: F1, F2, F3 reproducers and every new surface.
- Acceptance example: a new `examples/lexer_sketch.fuse`, written as part of this work. It reads
  a file with `fs.read`, walks it with `text.chars` and `list.len`, and prints a token stream
  covering indentation, identifiers and integers. Its output must be identical on AST, native
  and AOT.

## Documentation updates

`spec/fls.md` (capability grammar, `+` operator), `spec/runtime.md` (builtins, `fs`, `exit`, `?[`),
`guides/reference.md` (builtin tables, correct or implement R4/R5), `README.md` (capability
list), `governance/scope.md` (add this work to the post-`1.3.0` priorities),
`governance/EXTENSIBILITY_BOUNDARIES.md` (§2 note), `CHANGELOG.md`,
`guides/migrations/1.3-to-1.4.md`, LSP completion for the new namespaces, quick fix for
`requires fs`, VS Code grammar.

## Risks

| Risk | Likelihood | Mitigation |
|---|---|---|
| Namespace names collide with user types/functions | Medium | `namespace_collision` tests before acceptance; fall back to `std.text` if needed |
| `fs` gives programs arbitrary file access with a compile-time-only gate | Medium | Document plainly; sandboxing is a separate RFC |
| List performance gate needs deeper runtime changes than expected | Medium | Land it first; the primitives wait on it |
| Scalar-value semantics make `text.len` O(n) | Low | Documented; callers cache the result |
| Scope creep toward a stdlib | Medium | Non-goals list; every addition needs its own RFC |

## Rollout plan

All in `1.4.0`, in this order:

0. Done (`9290c16`): CI gate changes (section 9); warm and cold runs measured.
1. Done (`9290c16`): F1–F3 with regression tests.
2. Done: list performance gate (`c89134b`) and the `List<T> + List<T>` type rule (section 3).
3. Done: sections 2 and 4–6, `?[` option A, F4, docs, migration note, acceptance example.

Then the bootstrap RFC builds on the released surface, starting with a FUSE lexer compared token by
token (including byte spans) against `crates/fusec/src/lexer.rs`.

Completion: all test-plan items green, release gates pass, acceptance example identical on
AST/native/AOT.

## Open questions

Resolved on 2026-12-17:

1. `process.exit` requires no capability, as implemented. Revisit if a sandboxing story is added.
2. `fs.exists` and `fs.read_bytes` stay out; the lexer does not need them. A later RFC may add them.
3. `Ok(...)` / `Err(...)` constructor expressions are not part of this RFC. They are proposed in
   RFC 0019 (grammar change). The guide shows the working forms: `return null ?! LexError(...)` returns
   an `Err` on both backends, and a plain `return x` returns `Ok`.
4. Map and Bytes length (`map.len`, `bytes.len`) are left out because the lexer does not need them.

## Decision log

- 2026-12-15: Proposed
- 2026-12-15: Revised: added `text.byte_len` and the list performance gate; retargeted to `1.4.0`;
  corrected the bootstrap RFC number; limited evidence to probes run on `1.4.0`
- 2026-12-15: Added section 9 (CI gate duration)
- 2026-12-16: F1–F3 marked fixed; noted the `null ?!` form (open question 3); charter aligned by RFC 0016
- 2026-12-16: Added the `List<T> + List<T>` type rule; recorded list gate and CI results
- 2026-12-16: Implemented step 3 with `?[` option A; added F4
- 2026-12-17: Added F5–F9; resolved open questions 1–3 (no capability, no extra `fs` functions,
  constructors deferred to a separate RFC); status Accepted, then Implemented

## Appendix A: Reproducers (`1.4.0` at `1b94ed5`; both backends unless noted)

R1–R3 are fixed (`9290c16`; regression tests in section 7). R4 is fixed by section 4. R5 still
reproduces.

R1 / F1 (fixed): `break` inside a `match` block arm. AST printed `3`; native failed to compile.
Both now print `3`.

```fuse
fn main():
  var n = 0
  while n < 5:
    match n:
      3:
        break
      _:
        n = n + 1
  print(n)
app "p":
  main()
```

R2 / F2 (fixed): `?!` propagation. AST printed `err big @5`; native printed
`run error: LexError(big)`. Both now print `err big @5`.

```fuse
type LexError:
  message: String
  pos: Int

fn g(x: Int) -> Int!LexError:
  let o: Int? = null
  if x > 1:
    return o ?! LexError(message="big", pos=x)
  return x

fn main():
  match g(5):
    Ok(v) -> print(v)
    Err(e) -> print("err ${e.message} @${e.pos}")
app "p":
  main()
```

R3 / F3 (fixed): shadowing. AST printed nothing (user function wins); native printed `1` (builtin
wins). Both now print nothing.

```fuse
fn print(x: Int) -> Int:
  return x
fn main():
  print(1)
app "p":
  main()
```

R4 (fixed): `?[` out of bounds. Both backends, before: `run error: index out of bounds`; the guide says `null`.

```fuse
fn main():
  let xs = ["a", "b"]
  print(xs?[9] ?? "none")
app "p":
  main()
```

R5: `return Err(...)`. AST: `unknown identifier Err`; native: compile failure in `f`. The guide
showed this form.

```fuse
type LexError:
  message: String
  pos: Int

fn f(x: Int) -> Int!LexError:
  if x > 1:
    return Err(LexError(message="big", pos=x))
  return x

fn main():
  match f(5):
    Ok(v) -> print(v)
    Err(e) -> print("err ${e.message}")
app "p":
  main()
```

## Appendix B: Notes for a FUSE lexer

- `at` is a keyword (`service X at "/path"`), so it cannot name a helper function.
- `Err(...)` is not a constructor yet (open question 3; RFC 0019). A lexer returns an error with
  `return null ?! LexError(...)`.
- An inline match arm `pattern -> expr` returns from the function (`spec/fls.md`); use the block
  form `pattern:` to continue after the `match`.
- A port of `crates/fusec/src/lexer.rs` also needs doc comments, string interpolation, multi-line
  strings, delimiter nesting and postfix continuation lines.

## Appendix C: List scaling measurements

Branch `1.4.0` at `1b94ed5`, release build, one run each, 10 GB virtual memory cap, 100 s timeout.
Timings are indicative.

| Elements | AST build | AST build + scan | Native build | Native build + scan | Native peak memory |
|---|---|---|---|---|---|
| 4,000 | 2.4 s | 17 s | 9 s | 12 s | 2.1 GB |
| 8,000 | 9 s | 26 s | 18 s | 37 s | 8.5 GB |
| 16,000 | 45 s | over 100 s | out of memory | out of memory | over the cap |

Program ("build" runs the second loop zero times):

```fuse
fn peek(cs: List<String>, i: Int) -> String:
  return cs[i]

fn main():
  var cs = ["a"]
  var k = 1
  while k < 8000:
    cs = cs + ["a"]
    k = k + 1
  var i = 0
  var hits = 0
  while i < 8000:
    if peek(cs, i) == "a":
      hits = hits + 1
    i = i + 1
  print(hits)

app "p":
  main()
```