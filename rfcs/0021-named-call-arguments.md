# RFC 0021: Named Arguments on Function Calls

- Status: Implemented
- Authors: FUSE maintainers
- Created: 2026-12-20
- Updated: 2026-12-20
- Related PRs: N/A
- Related issues: RFC 0020 open question 2

## Summary

Let a call to a user-declared function name its arguments: `add(1, b = 5)`, `rect(h = 5, w = 6)`,
`Lib.rect(w = 4)`, `p.scale(k = 2)`. Positional arguments come first and fill parameters in order;
named arguments fill the remaining parameters by name, in any order. Parameters with defaults may
be left out. The syntax is not new; this RFC defines what it means and makes it work.

## Motivation

`guides/reference.md` already shows `range_check(value = 50, max = 80)`, and `fn` declarations
already carry parameter names and defaults. Calls cannot use them:

| Situation today | Result |
|---|---|
| `f(a = 1, b = 2)` | the parser reads it as a struct literal: `unknown type f` |
| `f(1, b = 2)` | the parser drops the positional `1` and still builds a struct literal |
| `Mod.f(a = 1)` | struct literal of type `Mod.f` |
| `obj.method(a = 1)` | struct literal of type `obj.method` |
| any call that reaches the checker with a name | `named arguments are not supported for function calls` |
| the AST interpreter and the IR lowerer | already bind names through `callbind.rs`, so the intended semantics exist in the backends but the front end never lets a call reach them |

The gap hurts exactly where positional lists are long or all of one type: defaults in the middle
(`f(a, c = 3)` needs `b` spelled out today), several `String` parameters, and generated functions
such as RFC 0020 catalog messages (`App.greeting(locale, name)` is easy to get backwards).

## Non-goals

- Named arguments for builtins (`print`, `text.*`, `db.*`, ...). They have no declared parameter
  names. A named argument to a builtin is an error.
- Named arguments for enum variant constructors, `Ok(...)` / `Err(...)` (RFC 0019), or HTML tags.
  HTML tags and components keep their attribute shorthand (`div(class = "x")`) unchanged.
- Variadic parameters, argument spreading, renaming parameters at the call site.
- Changing struct literals. `Type(field = value)` is still a struct literal.

## Detailed design

### Syntax

No change to the token stream or to `Call` arguments: an argument is `expr` or `Ident "=" expr`.
The parser still has to decide between `name(a = 1)` as a struct literal and as a call, and cannot
know without resolving `name`. The rule is:

1. A call whose arguments are **all** named, whose callee is an identifier or a dotted path, and
   which is not an HTML tag or a component, is parsed as a `StructLit` (as before).
2. Any other call, including every call with at least one positional argument, is a `Call`.
   (Before this RFC, `T(1, x = 2)` silently dropped the `1`; it is now a call to `T`, which is an
   error because `T` is not a function.)
3. Name resolution (the canonicalization step, before type checking) turns a `StructLit` into a
   `Call` when its name is a function declared in the module, a function imported by name, a
   function reached through a module alias (`Alias.f`), or a member of a local value or parameter
   (`p.scale(k = 2)`). Everything else stays a struct literal, so type names and `Alias.Type`
   behave as before.

A local variable shadows a function of the same name for rule 3, so a name that is a local is never
turned into a call.

### Binding

For a callee with parameters `p1 ... pn`:

1. Positional arguments, in source order, fill the first unfilled parameters.
2. A named argument fills the parameter with that name.
3. A positional argument after a named one is an error (`FUSE_CALL_POSITIONAL_AFTER_NAMED`). The
   block form of an HTML-returning call (`f(a = 1):` with children) is unaffected: its children
   are appended by the parser and are not positional arguments in this sense.
4. A name that is not a parameter is `FUSE_CALL_UNKNOWN_ARGUMENT`; a parameter filled twice is
   `FUSE_CALL_DUPLICATE_ARGUMENT`; more arguments than parameters, or a parameter without a default
   that nothing fills, is `FUSE_WRONG_ARITY`.
5. Each argument is type-checked against the parameter it fills, with that parameter's type as the
   expected type (so refinements, `null`, and list/map literal typing work as for positional
   arguments).

Methods (interface or `impl` members) bind the same way. The receiver is not a parameter and is
never named.

### Evaluation order

Arguments are evaluated once each, in **source order**, then bound to parameters. Defaults are
evaluated after all arguments, in parameter order. Both backends already do this.

### Generics

Type-argument inference pairs each argument type with the parameter it fills, so
`first(d = 1, v = 2)` infers `T = Int` exactly as `first(2, 1)` does. Explicit type arguments are
unchanged.

### Diagnostics

| Code | Trigger |
|---|---|
| `FUSE_CALL_UNKNOWN_ARGUMENT` | a name that is not a parameter, or any named argument to a builtin |
| `FUSE_CALL_DUPLICATE_ARGUMENT` | a parameter filled both positionally and by name, or named twice |
| `FUSE_CALL_POSITIONAL_AFTER_NAMED` | a positional argument after a named one |
| `FUSE_WRONG_ARITY` (existing) | too many arguments, or a required parameter left unfilled |

Type mismatches keep their existing, code-less message.

### Backends

The AST interpreter binds by name (`eval_function_named`) exactly as the IR lowerer does, through
the shared `callbind::bind_call_args`. A named argument to a value that is not a user function (a
builtin or an enum constructor) is a runtime error on the AST backend; the checker rejects it
first.

## Alternatives considered

### A. Reorder arguments in the front end

Rewrite `f(b = 1, a = 2)` to `f(2, 1)` before checking. Rejected: it changes evaluation order
unless every argument is hoisted into a temporary, and defaults in the middle cannot be expressed
positionally at all.

### B. A distinct syntax (`f(a: 1)`, `f(.a = 1)`)

Avoids the struct-literal ambiguity at the parser. Rejected: the reference guide already documents
`=`, HTML attributes already use it, and the ambiguity resolves cleanly by name.

### C. Resolve in the checker instead of canonicalization

Keep `StructLit` through sema and let the checker decide. Rejected: both backends and the language
server consume the canonicalized tree, and a call that is secretly a struct literal would need
handling in each.

## Compatibility and migration

- Programs that compile today keep their meaning: every accepted `name(a = 1)` was a struct
  literal of a declared type, and stays one.
- Not compatible: `T(1, x = 2)` used to compile (the `1` was dropped). It is now an error.
- Newly valid: all the calls in the table above, which did not compile.

## Test plan

- `crates/fusec/tests/named_args.rs`: binding on local, imported, module-qualified, method and
  generic callees; defaults skipped; evaluation order; one fixture per diagnostic; AST and native
  produce identical output.
- The existing struct-literal, component and HTML attribute suites stay green.
- RFC 0020 catalog functions accept their placeholders by name.

## Documentation updates

`spec/fls.md` (grammar notes and call binding), `guides/reference.md` (the existing example now
works; add the rules), `guides/i18n.md` and `spec/runtime.md` (catalog calls may use names),
`CHANGELOG.md`, `rfcs/README.md`.

## Risks

| Risk | Likelihood | Mitigation |
|---|---|---|
| A call with only named arguments to a function is still parsed as a struct literal until name resolution | Low | resolution covers declared, imported, aliased and local-rooted names; tests for each |
| A parameter rename becomes a breaking change for callers that use names | Medium | documented; names were already part of the signature for `fuse` entry points and generated OpenAPI |
| Builtins stay positional, which looks inconsistent | Low | explicit non-goal with a specific diagnostic |

## Open questions

1. (Resolved by RFC 0023, implemented.) Whether to allow named arguments for builtins by adding parameter names to their signatures:
   proposed in [RFC 0023](0023-builtin-named-arguments.md), which also covers a bug where the
   checker accepts names on typed builtin members but the backends do not bind them.

## Editor support

Added after the first implementation; no language change.

- **Signature help** follows the name under the cursor: in `rect(label = "q", width = |)` the
  active parameter is `width`, not the second one. A call written with names only is a struct
  literal to the parser, so the language server also treats a struct literal as a call and keeps
  looking outwards when the name is a type and has no signature.
- **Completion** inside a call's argument list offers `name = ` for the parameters not yet given
  (not those taken by earlier positional arguments or already named). It does not offer them for a
  value (`width = |`), inside a nested list or call, or for builtins, which are positional only.
- **Rename** of a parameter also renames the names written at call sites, across files and through
  imports and module aliases (`Lib.rect(width = 1)`). Methods are not definitions in the index
  and member calls are not resolved, so a method's parameter is renamed at `x.method(name = ...)`
  calls by method name, and only when no other method with parameters has that name in the
  workspace. With a duplicate name the calls are left alone: the receiver type decides.
- **Fix:** the name of a named argument used to be indexed as a reference to any variable of the
  same name, so renaming the variable `width` in `rect(width = width)` also rewrote the argument
  name. It is now a name of the callee's parameter only.
- The persisted workspace index (`.fuse-cache/lsp-index-*.json`) is version 3; older files are
  ignored and rebuilt.

## Decision log

- 2026-12-20: Proposed, accepted and implemented together with RFC 0020 follow-up work.
- 2026-12-20: Editor support (signature help, completion, parameter rename) added.
