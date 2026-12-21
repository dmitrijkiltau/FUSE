# RFC 0023: Named Arguments for Builtins

- Status: Implemented
- Authors: FUSE maintainers (draft)
- Created: 2026-12-20
- Updated: 2026-12-21
- Related PRs: N/A
- Related issues: RFC 0021 open question 2 (and its non-goal on builtins)

## Summary

Let calls to builtins that have a declared signature use named arguments, with the same rules as
user functions (RFC 0021): `http.get(url, timeout_ms = 5000)`, `time.format(epoch = t, fmt = "%Y")`,
`text.slice(s, start = 1, count = 2)`. To do that, put every builtin's signature in one table that
the checker, both backends, the language server and the documentation read, and publish the
parameter names as part of the language contract. Builtins that take a variable number of
arguments (`print`, `log`, `assert`) stay positional.

## Motivation

RFC 0021 made named arguments work for functions written in FUSE and left builtins positional.
Three things make that worth revisiting.

**1. The current state is inconsistent, and in one case wrong.** Checked against the 1.5.0
development branch:

| Call | `fusec --check` | AST backend | Native backend |
|---|---|---|---|
| `print("a", sep = ",")` | error: builtins do not take named arguments | n/a | n/a |
| `time.format(epoch = 0, fmt = "%Y")` | error: `unknown type time.format` (read as a struct literal) | n/a | n/a |
| `text.slice("hello", count = 2, start = 1)` | **accepted** | runtime error: named arguments are only supported for function calls | **`l`** (names ignored; start and count swapped) |

The third row is a bug, not a feature: the checker binds names for builtin members that have a
typed signature, the AST backend refuses at run time, and the native backend silently binds by
position. A program that passes `fusec --check` behaves differently on the two backends.

**2. Some builtins want it.** `http.request(method, url, body?, headers?, timeout_ms?)` is called
as `http.request("GET", url, null, null, 5000)` to reach the timeout. `crypto.hmac`,
`time.format` and `text.slice` take several arguments of similar types that are easy to transpose.

**3. The names already exist, in three places that can drift.** The checker builds a signature
with parameter names for builtin members (`epoch`, `fmt`, `ms`, ...; around fifty `FnSig`
constructions, most of them builtins); the language
server has its own hand-written copy for hover and signature help (with differing details, such as
optional parameters written `body?`); and the backends match on the call name and take values in
order. Nothing keeps them equal.

## Non-goals

- Variadic or untyped builtins: `print`, `log`, `assert`, `serve`, `errors`, and similar. They stay
  positional and keep the specific `builtins do not take named arguments` diagnostic.
- New builtins or renames of existing ones. Names are fixed as they are now, after one review
  pass (see "Names are API").
- Named arguments for HTML tag builtins and component calls, which have their own attribute syntax.
- Overloading or defaults beyond what the signatures already have.

## Detailed design

### 1. One table of builtin signatures

A single module (`builtin_sigs.rs`, shared by `fusec` and the language server) lists, for each
callable builtin member or function: its dotted name, parameter names, types, which parameters are
optional, and the return type. It replaces:

- the `Ty::Fn(FnSig { ... })` constructions in the checker,
- `builtin_signature_info` / `builtin_member_signature_info` in the language server,
- the positional arity knowledge in `interp` and `native/jit`.

This part is a refactor with no behavior change and lands first (stage 1). A test asserts that each
builtin's backend implementation accepts exactly the arities the table declares.

### 2. Binding

A call to a builtin in the table binds arguments exactly like a call to a user function
(RFC 0021, "Binding"): positional arguments first, then named arguments by name, each parameter at
most once, parameters without a default required. The diagnostics are the existing
`FUSE_CALL_UNKNOWN_ARGUMENT`, `FUSE_CALL_DUPLICATE_ARGUMENT`, `FUSE_CALL_POSITIONAL_AFTER_NAMED`
and `FUSE_WRONG_ARITY`. Evaluation order is the order written, as for user functions.

Binding happens in the shared `callbind` step both backends already use, which now also consults the
table for builtin callees. The backend implementations of builtins keep receiving their arguments
in declared order, so none of them changes.

Skipping an optional parameter in the middle (`http.get(url, timeout_ms = 5000)` skips `headers`)
passes `null` for it. This requires that each builtin treat a `null` optional argument as absent.
Stage 1 verifies that for every builtin in the table and fixes the ones that do not, with a parity
test each; a builtin where that cannot be made true keeps its trailing optionals positional-only
and is marked so in the table.

### 3. All-named calls

`time.format(epoch = 0, fmt = "%Y")` is read as a struct literal of an unknown type today
(RFC 0021, "canonicalization"). The canonicalizer rule that turns a struct literal into a call for a
name that is a function extends to dotted names whose first segment is a builtin namespace and
whose member is in the table, so these calls reach the checker as calls.

### 4. Names are API

Parameter names become part of the language contract: they are listed in `spec/runtime.md`, and
renaming one is a breaking change under `governance/VERSIONING_POLICY.md`. Before stage 2, one
review pass checks the names for consistency: `timeout_ms` everywhere a duration in milliseconds is
taken, `url` for URLs, `headers` for header maps, `s` / `text` not mixed for the same role, and
so on. FUSE has no external users yet, so this is the cheap moment to settle them.

### 5. Language server

Signature help, hover and `name = ` completion read the same table, so builtins get the editor
support RFC 0021 added for user functions without a second copy of the signatures.

## Alternatives considered

### A. Stay positional (status quo)

Simple, but leaves the inconsistency in the table above. At minimum the bug in row three needs
fixing, whatever else is decided; that is "Stage 0" below.

### B. Options record for the optional tail

`http.get(url, {timeout_ms: 5000})`. Adds a second calling convention per builtin and a map type
to learn; named arguments already exist and work the same everywhere.

### C. Named arguments only for trailing optionals

Allow names only after the required positional prefix. Simpler to implement, but forbids
`time.format(fmt = ..., epoch = ...)` and `text.slice(s, count = 2, start = 1)`, and still needs
the table.

### D. Enable it for every builtin

Would need parameter names for variadics, which have none. Rejected in favor of a tier: builtins in
the table get names, the rest do not.

## Compatibility and migration

- Additive for programs that compile today: positional calls are unchanged.
- Stage 0 (below) makes one case that passes `fusec --check` today an error again: a named argument
  to a builtin member. That case already misbehaves at run time on both backends.
- Parameter names are frozen after this RFC lands.

## Rollout

0. **Stage 0 (bug fix, independent of the rest; done).** The checker rejects named arguments to builtin
   members with `FUSE_CALL_UNKNOWN_ARGUMENT`, the same message as `print`, until stage 2. Parity
   test for `text.slice` and `time.format` with names on both backends.
1. **Stage 1 (refactor; done, see "Deviations").** One table of parameter names; the checker takes
   names and optional flags from it; the language server is tested against it; the `null`-as-absent
   check from "Binding" is done for the HTTP client.
2. **Stage 2 (feature; done).** Name review, binding for builtins in the checker, the AST
   interpreter and the IR lowering (so native and AOT), the canonicalizer rule, language server
   signature help and `name = ` completion, documentation.

## Test plan

- Stage 0 (in `crates/fusec/tests/named_args.rs`): `text.slice("hello", count = 2, start = 1)` and
  `text.slice("hello", 1, count = 2)` are check errors; no run-time difference between backends is
  possible.
- Table consistency: for every entry, checker signature == language-server signature == backend
  arity, from one data source (a test that fails if a builtin exists in a backend but not the table).
- Binding, per builtin in the table, on AST, native and AOT: named equals positional; reordered
  names; skipped optionals; duplicate, unknown, missing, and positional-after-named diagnostics.
- Non-commutative cases, as in RFC 0021's tests: `text.slice` with swapped `start` / `count`, so a
  positional fallback cannot pass by accident.
- All-named calls (`time.format(epoch = 0, fmt = "%Y")`) reach the checker as calls.
- `print`, `log`, `assert` keep their diagnostic.
- Language server: signature help follows the name under the cursor for `http.get`; completion
  offers `timeout_ms =`; hover on builtins is unchanged in content.
- Docs test: every builtin listed in `spec/runtime.md` is in the table, with the same parameter names.

## Documentation updates

`spec/fls.md` (call binding applies to builtins in the table), `spec/runtime.md` (a parameter
table per builtin), `guides/reference.md`, `CHANGELOG.md` (Fixed for stage 0, Added for stage 2),
`rfcs/README.md`, and RFC 0021 open question 2 points here.

## Risks

| Risk | Likelihood | Mitigation |
|---|---|---|
| Publishing parameter names freezes names nobody chose carefully | Medium | name review before stage 2; no users yet |
| A builtin does not treat `null` as an absent optional | Medium | checked per builtin in stage 1; such a builtin stays positional-only for that parameter |
| The table becomes a place where every new builtin has to be registered twice (table and backend) | Low | the consistency test fails when they differ |
| Stage 1 touches the checker, both backends and the language server at once | Medium | no behavior change; arity and signature equality are tested before any name is accepted |

## Decisions (2026-12-21)

1. **Which builtins:** every namespace function with a fixed parameter list in the checker, 31
   entries: `html.*` (`text`, `raw`, `node`, `render`), `svg.inline`, `request.header/cookie`,
   `response.header/cookie/delete_cookie`, `time.*`, `http.request/get/post`, `crypto.*`, `text.*`,
   `list.len`, `fs.*`, `process.exit`. The list is `BUILTIN_SIGS` in `builtin_sigs.rs` and the table
   in `spec/runtime.md`. Left positional: `print`, `log`, `assert`, `serve`, `env*`, `asset`, `json.*`,
   `db.*` and the query builder, `task.*`, `http.response`/`http.error` members, `Htmx.*`, `i18n.*`
   (internal).
2. **`request.*` / `response.*`:** included. The cost is one line each and the names are the ones
   the checker already had.
3. **Method-style calls:** none exist for these builtins (`xs.len()` is `list.len(xs)`), so one
   entry per namespace function.
4. **Language server:** reads `fusec::builtin_sigs` directly (it links `fusec`).
5. **Names:** reviewed against the draft rules. One change: `svg.inline(name)` in the checker is
   `svg.inline(path)`, which is what the language server and the spec already said and what
   `fs.read(path)` uses. `time.sleep(ms)` keeps `ms` (a duration, not a timeout), `text.*` use `s`,
   `html.*` use `value`. Every optional timeout is `timeout_ms`.

## Deviations from the draft

- **The table holds names and optionality, not types.** Types stay in the checker, which builds
  them from `Ty` (`Result<http.response, http.error>`, `Map<String, String>`, ...). The checker takes
  each builtin's parameter names and `has_default` from the table and asserts, in debug builds,
  that its arity matches. Rewriting the ~60 signature constructions to read types from a string
  table would add a parser for no behavior change. The language server keeps its hand-written
  signatures (with types, for hover and signature help); a test fails when their parameter names
  differ from the table.
- **No exhaustive per-builtin backend arity test.** Backends receive arguments in declared order
  as before. Coverage is by behavior: AST/native/AOT parity for representative builtins of each
  namespace, a skipped-optional test against a local HTTP server, and a checker test that names
  every parameter of every entry.
- **`null` as absent** was needed only for `http.request/get/post`, the only builtins with optional
  parameters. `parse_http_builtin_args` now treats `null` as absent.
- **A builtin used as a value** (`let f = text.slice`, then `f(count = 2, ...)`) works on the AST
  backend; the native backend does not support builtins as values at all (positional calls fail
  with `unknown identifier text`), so this is not a new gap and is not in scope here.
- **`db.exec/query/one`** were found to drop a name silently (their call check is special-cased);
  they now report `FUSE_CALL_UNKNOWN_ARGUMENT` like other positional builtins.

## Decision log

- 2026-12-20: Proposed (draft).
- 2026-12-20: Stage 0 implemented (named arguments to typed builtin members are a check error).
- 2026-12-21: Stages 1 and 2 implemented; open questions decided; status Implemented.
