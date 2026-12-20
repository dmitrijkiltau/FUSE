# RFC 0019: `Ok` / `Err` Constructor Expressions

- Status: Implemented
- Authors: FUSE maintainers
- Created: 2026-12-19
- Updated: 2026-12-20
- Related PRs: N/A
- Related issues: RFC 0015 open question 3

## Summary

Allow `Ok(expr)` and `Err(expr)` as expressions that build a `Result<T, E>` value. Today `Ok` and
`Err` exist only as match patterns; a function returns `Ok` through a plain `return x` and `Err`
only through `expr ?! err`.

## Motivation

RFC 0015 left this out (open question 3) because it changes the expression grammar and typing
rules. The gap shows up in two places:

1. `return Err(LexError(...))` is the form most readers expect. It fails on both backends today
   (AST: `unknown identifier Err`; native: compile failure). RFC 0015 Appendix A, R5, records this,
   and Appendix B tells authors to write `return null ?! LexError(...)` instead.
2. `null ?! e` is a workaround, not a constructor. It reads as "propagate a failure", it is only
   valid where `null` is accepted as the left operand, and it cannot build an `Err` as a value
   (for example `let r: Int!E = Err(e)` or `[Ok(1), Err(e)]`).

`Ok(x)` is less urgent, because `return x` works, but it is the same problem: a `Result` cannot be
built as a value outside of a return position.

## Non-goals

- Changing `T!E` types, `?!`, or the match patterns `Ok(p)` / `Err(p)`.
- Adding `Some(x)` as an expression. `Option<T>` stays `T?` with `null` as the empty value.
- Result combinators (`map`, `and_then`, `unwrap`), or implicit conversion between `T` and
  `Result`.
- Changing the error-domain rules at function and service boundaries.

## Detailed design

### Syntax

No new tokens. `Ok(expr)` and `Err(expr)` already parse as calls with one positional argument.
The grammar change is in how the parser and sema treat them:

```
ResultCtor := ("Ok" | "Err") "(" Expr ")"
```

- Exactly one argument; it is positional. `Ok()`, `Ok(a, b)` and `Err(x=1)` are errors.
- `Ok` and `Err` become reserved in expression position the same way they already are in pattern
  position (see Shadowing).

### Static semantics

1. A `ResultCtor` needs an expected type `Result<T, E>`. Sources of an expected type: a function
   or lambda return type (for `return` and the final expression), a `let` / field annotation, a
   call argument whose parameter type is known, and a `match` arm or `if` branch whose enclosing
   expression has one.
2. `Ok(e)`: `e` must be assignable to `T`. `Err(e)`: `e` must be assignable to `E`. For a chained
   domain `T!A!B`, `e` may be a value of any listed domain, as with `?!`.
3. With no expected type the constructor is an error: `cannot infer the Result type of Ok(...);
   add a type annotation`. There is no inference from the argument alone, because the other half
   of the type cannot be known.
4. The type of a `ResultCtor` is the expected `Result<T, E>`. `Err(e)` where `e` is itself a
   `Result` is not flattened.
5. `Ok` / `Err` payloads are not widened: `Ok(null)` is valid only when `T` is optional.

### Shadowing

A user declaration named `Ok` or `Err` (type, function, enum variant, or local) keeps its meaning
in expression position and takes priority over the constructor. This mirrors the `Some` / `None`
rule for patterns in `spec/fls.md` and keeps existing programs compiling. Sema emits a warning
when the shadowing declaration is a top-level `fn` or `type`.

### Runtime semantics

`Ok(e)` evaluates `e` and produces the same value that `return e` produces today for a
`Result`-typed function. `Err(e)` produces the same value that `null ?! e` produces. Both backends
use shared lowering; the AST interpreter and native backend build `ResultOk` / `ResultErr` heap
values, and a boundary that receives one maps it as it does today (JSON `{"type":"Ok",...}`
tagging, HTTP status mapping, `run error:` on an unhandled `Err` in `main`).

### Examples

```fuse
type LexError:
  message: String
  pos: Int

fn f(x: Int) -> Int!LexError:
  if x > 1:
    return Err(LexError(message="big", pos=x))
  return Ok(x)

fn main():
  let r: Int!LexError = Ok(1)
  match f(5):
    Ok(v) -> print(v)
    Err(e) -> print("err ${e.message} @${e.pos}")
app "p":
  main()
```

Output: `err big @5` on AST, native and AOT.

## Alternatives considered

- **Keep `?!` as the only way to build an `Err`.** No change, but `null ?! e` stays a trick and
  there is still no way to build a `Result` as a value.
- **Infer `Result<T, E>` from the argument and unify later.** Needs type variables for the missing
  half; the type system has no such mechanism outside generic callables (RFC 0016).
- **Lowercase or qualified forms (`Result.ok(x)`).** No precedent in the language; patterns
  already use `Ok` / `Err`, and symmetry between pattern and constructor is the point.
- **Make `Ok` / `Err` hard keywords.** Breaks programs that use them as names; shadowing keeps
  them compatible.

## Compatibility and migration

Backward compatible for every program that compiles today. `Ok(...)` / `Err(...)` in expression
position currently fails with `unknown identifier`, so no working program changes meaning.
Programs declaring their own `Ok` / `Err` keep working (see Shadowing). `return null ?! E(...)`
remains valid; migration to `Err(E(...))` is optional.

## Test plan

- `parser_fixtures.rs`: `Ok(x)` / `Err(x)` parse; arity and named-argument errors.
- `sema_golden.rs`: expected-type sources (return, `let`, argument, branch); missing expected
  type; wrong payload type; chained error domains; shadowing by a user `fn`, `type`, enum
  variant, and local.
- `parity_ast_native.rs`: `return Err(...)`, `return Ok(...)`, `let r: T!E = ...` then `match`,
  `Err` reaching `main` (`run error:`), and a service route returning `Err`.
- `aot_parity_lock.rs` (in `crates/fuse/tests/`): the acceptance example above is identical on
  AST, native and AOT.
- `scripts/semantic_suite.sh` and `scripts/authority_parity.sh`.

## Documentation updates

- `spec/fls.md`: expression grammar and the Results section.
- `spec/runtime.md`: Result values and boundary mapping (no new behavior; cross-reference).
- `guides/reference.md`: replace the `return null ?! E(...)` workaround with `Err(E(...))`.
- `rfcs/0015-tooling-surface.md`: point open question 3 and Appendix B at this RFC.
- LSP completion (`fuse_lsp/completion.rs`): offer `Ok` / `Err` in expression position.
- `CHANGELOG.md`: unreleased entry.

## Risks

- Expected-type propagation is the real cost: sites without an expected type (for example an
  untyped `let r = Ok(1)`) become errors, which can surprise users. The diagnostic names the fix.
- Shadowing rules add a lookup order the type checker must keep identical on both backends; the
  parity tests cover it.

## Rollout plan

1. Sema: expected-type check and diagnostics.
2. Both backends: lowering through a shared path, plus parity tests.
3. Spec, guides, LSP and changelog updates.

Complete when all test-plan items are green and the acceptance example is identical on
AST/native/AOT.

## Decision log

- 2026-12-19: Proposed
- 2026-12-20: Implemented (expected types also flow into assignments, `var`, list elements, and
  impl-method and route bodies; `Ok(x=1)` reports the arity error)
