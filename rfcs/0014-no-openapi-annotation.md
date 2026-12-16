# RFC 0014: `@no_openapi` Route Annotation

- Status: Implemented
- Authors: FUSE maintainers
- Created: 2026-03-30
- Updated: 2026-12-16
- Related PRs: N/A
- Related issues: ops/v1.3.0.md

## Summary

Add a `@no_openapi` route-level annotation that excludes the annotated route from OpenAPI
output produced by `fuse openapi` and from the built-in OpenAPI UI, while leaving the route
fully compiled, type-checked, and served at runtime.

## Motivation

FUSE generates OpenAPI for all routes declared in a `service` block. HTMX applications
naturally produce fragment-only routes — `/notes/row`, `/dialog/edit/5`, `/search/results`
— that are not part of the public API contract and carry no value in API documentation.
Without an opt-out mechanism, the generated OpenAPI spec becomes cluttered with UI fragment
endpoints, making the spec harder to consume for actual API clients.

`@no_openapi` provides a minimal, explicit opt-out. It does not change the route's compiled
behavior; it only suppresses its appearance in OpenAPI output.

## Non-goals

- Suppressing routes from compilation, type-checking, or runtime serving.
- A group-level annotation that suppresses all routes in a `service` block.
- Conditional OpenAPI inclusion based on environment or build flags.
- Changing the default behavior (all routes are included in OpenAPI unless annotated).

## Detailed design

### Syntax

```fuse
service Notes at "/":
  get "/notes" -> Html:                          # included in OpenAPI
    ...

  @no_openapi
  get "/notes/list" -> Html:                     # excluded
    ...

  @no_openapi
  post "/notes" form NoteCreate -> Html!std.Error.Validation:
    ...                                          # excluded
```

`@no_openapi` appears on the line immediately preceding the route declaration, following
the same annotation placement rules as other route-level annotations.

### Static semantics

1. `@no_openapi` is valid only on route declarations inside a `service` block. Use on any
   other declaration produces `FUSE_ANNOTATION_WRONG_CONTEXT`.
2. `@no_openapi` takes no arguments. `@no_openapi(...)` produces `FUSE_ANNOTATION_NO_ARGS`.
3. The annotation may be combined with any route method (`get`, `post`, `put`, `patch`,
   `delete`) and any return type. It may be combined with `form` routes.
4. An annotated route is otherwise identical to an unannotated route: compiled, type-checked,
   diagnostics applied, and served at runtime.

### `fuse openapi` behavior

Routes annotated with `@no_openapi` are silently excluded from the OpenAPI JSON produced by
`fuse openapi`. No warning is emitted for their exclusion. They do not appear in the
built-in OpenAPI UI.

### Diagnostic codes

| Code | Trigger |
|---|---|
| `FUSE_ANNOTATION_WRONG_CONTEXT` | `@no_openapi` used outside a `service` route declaration |
| `FUSE_ANNOTATION_NO_ARGS` | `@no_openapi(...)` called with arguments |

## Alternatives considered

### 1. `@internal` or `@private` annotation

Use a name that signals the route is internal rather than specifically suppressing OpenAPI.

Rejected. `@no_openapi` is explicit about what it does. `@internal` implies runtime access
control semantics that FUSE does not enforce here — the route is fully accessible at runtime.
An explicit name prevents misinterpretation.

### 2. A `fuse openapi --exclude-pattern` flag

Filter fragment routes from OpenAPI by path pattern at generation time.

Rejected. Pattern-matching is fragile and non-local — the exclusion logic is separated from
the route declaration. Annotation is self-documenting at the declaration site.

### 3. Require fragment routes to be in a separate `service` block with a flag

```fuse
@no_openapi
service Fragments at "/":
  ...
```

A block-level annotation could work alongside route-level, but block-level is not proposed
in v1.3. Fragment routes and public routes frequently share the same path prefix and
handler logic; forcing them into separate blocks adds structural overhead for no correctness
benefit. This can be added in a later release if demand exists.

### 4. Include all routes by default and add `@openapi` opt-in

Invert the default: no routes in OpenAPI unless explicitly annotated.

Rejected. Existing programs would lose all OpenAPI output, requiring annotation on every
existing route. That is a breaking change for all v1.0.x–v1.2.x programs.

## Compatibility and migration

Fully backward compatible. Programs that do not use `@no_openapi` have no change in OpenAPI
output. `@no_openapi` is new syntax; any program that used `@no_openapi` before v1.3 would
have been a parse error.

## Test plan

- `scripts/cargo_env.sh cargo test -p fusec --test no_openapi_annotation`:
  - `@no_openapi` routes are absent from `fuse openapi` JSON output
  - Unannotated routes on the same service are present and correct
  - `FUSE_ANNOTATION_WRONG_CONTEXT` on non-route usage
  - `FUSE_ANNOTATION_NO_ARGS` on `@no_openapi(...)`
  - Annotated routes compile, type-check, and are served correctly at runtime
- `examples/notes-htmx/` OpenAPI output contains no `@no_openapi`-annotated routes
- LSP: `@no_openapi` appears in annotation completion at route sites; muted indicator in
  symbol list (covered by `lsp_htmx_completion`)

## Documentation updates

- `spec/fls.md`: `@no_openapi` annotation syntax and context rules
- `spec/runtime.md`: `@no_openapi` effect on `fuse openapi` output
- `guides/htmx.md`: how to structure a service into fragment routes and public API routes
- `CHANGELOG.md`
- `ops/v1.3.0.md`

## Risks

| Risk | Likelihood | Mitigation |
|------|-----------|------------|
| Developers forget `@no_openapi` and fragment routes pollute the spec | Medium | LSP symbol list muted indicator makes annotated routes visually distinct; guide shows the pattern explicitly |
| `@no_openapi` is used on non-fragment routes by mistake, silently hiding them | Low | No warning on exclusion is intentional and standard for opt-out annotations; if demand exists, a `--warn-no-openapi` flag can be added later |

## Rollout plan

1. RFC accepted.
2. Parser: recognize `@no_openapi` annotation in route position.
3. Sema: context and argument checks, diagnostic codes.
4. OpenAPI emitter: filter annotated routes before output.
5. LSP: completion, muted symbol indicator.
6. Tests, spec updates, guide.

## Decision log

- 2026-03-30: Proposed
- 2026-12-15: Implemented (released in `1.3.0`)
