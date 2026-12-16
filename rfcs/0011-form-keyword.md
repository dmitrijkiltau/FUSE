# RFC 0011: `form` Keyword for URL-Encoded Request Bodies

- Status: Implemented
- Authors: FUSE maintainers
- Created: 2026-03-30
- Updated: 2026-12-16
- Related PRs: N/A
- Related issues: ops/v1.3.0.md

## Summary

Add a `form` keyword in route declaration position, parallel to `body`, that declares a
`application/x-www-form-urlencoded` request body and binds the parsed, validated result
to the in-scope identifier `form` inside the route handler.

## Motivation

HTMX submits forms with `Content-Type: application/x-www-form-urlencoded` by default, the
same content type used by every HTML `<form>` element. The existing `body` keyword parses
JSON (`Content-Type: application/json`). Using `body` for a form submission produces a
`400 validation_error` with no useful diagnostic because the payload is not valid JSON.

FUSE's boundary-first philosophy requires that content type be explicit at the route
signature level. Making `body` content-type-aware through implicit detection would introduce
hidden behavior at the boundary, which the identity charter prohibits.

`form` closes the only remaining gap in HTML service support without adding hidden behavior.

## Non-goals

- Multipart form data (`multipart/form-data`) — out of scope for v1.3.
- Nested type or `List` field binding in `form T` — deferred; JSON `body` remains the
  correct choice for structured nested payloads.
- Making `form` a general-purpose keyword outside route declaration position.
- Content-type auto-detection or a unified `body`/`form` dispatch.

## Detailed design

### Grammar

```
route_body_decl ::= "body" IDENT   # existing — JSON body
                  | "form" IDENT   # new — URL-encoded form body
```

`form` is a keyword only in the route body declaration position — immediately after a route
method token (`get`, `post`, `put`, `patch`, `delete`) and before the route return type
arrow. It is not a reserved identifier in any other position; existing programs using `form`
as a variable or function name are unaffected.

### Static semantics

1. `T` in `form T` must be a declared `type`. Same rule as `body`.
2. `form` and `body` are mutually exclusive on a single route.
   Declaring both produces `FUSE_FORM_BODY_CONFLICT`.
3. Fields of `T` are bound by name from the parsed form input.
   - Unknown fields produce `std.Error.Validation`.
   - Missing required fields produce `std.Error.Validation`.
4. Refinement constraints on fields of `T` are enforced at the boundary, identical to `body`.
5. Form values arrive as strings. Numeric and boolean field types in `T` are coerced from
   their string representations using the same rules as query param binding. A coercion
   failure produces `std.Error.Validation` for the failing field.
6. Nested types and `List` fields are not supported in `form T`. Using them produces
   `FUSE_FORM_UNSUPPORTED_TYPE`.
7. Inside the route handler body, the bound value is in scope as the identifier `form`
   (parallel to `body`).

### Runtime semantics

- A route with `form T` parses the request body as `application/x-www-form-urlencoded`.
- If the inbound `Content-Type` is not `application/x-www-form-urlencoded` (or a compatible
  variant with a charset suffix), the runtime returns `400` with
  `code = "form_content_type_mismatch"` before the handler is invoked.
- The parsed form is then validated and bound to `T` using the same boundary validation path
  as `body`. The same `std.Error.Validation` envelope and HTTP 400 status apply on failure.
- `form` routes returning `Html` on validation failure must render the form fragment
  themselves. The runtime does not auto-render an error form.

### Diagnostic codes

| Code | Trigger |
|---|---|
| `FUSE_FORM_UNSUPPORTED_TYPE` | `form T` where `T` has nested type or `List` fields |
| `FUSE_FORM_BODY_CONFLICT` | Route declares both `form` and `body` |

## Alternatives considered

### 1. Content-type-aware `body` keyword

Make `body` detect the inbound `Content-Type` and dispatch to the appropriate parser.

Rejected. Hidden dispatch at the boundary is exactly what the identity charter prohibits.
The route signature would no longer be self-describing.

### 2. A single `request` block with a content-type field

```fuse
post "/notes" request(content_type="form") NoteCreate -> Html!std.Error.Validation:
```

Rejected. More verbose, not parallel to the existing `body` pattern, and still requires
a new parsing path with no benefit over a clean keyword.

### 3. Defer until multipart support can be co-designed

Rejected. URL-encoded forms are the dominant HTMX submission mechanism. Waiting on
multipart would block the primary use case with no benefit.

## Compatibility and migration

Fully backward compatible. `form` is parsed as a keyword only in the specific grammar
position after a route method token. Programs using `form` as an identifier in any other
context are unaffected. A program that previously used `form` as an identifier in a route
declaration position would have been a parse error before v1.3; v1.3 gives it new valid
meaning.

## Test plan

- `scripts/cargo_env.sh cargo test -p fusec --test form_sema` — static semantic rules,
  `FUSE_FORM_UNSUPPORTED_TYPE`, `FUSE_FORM_BODY_CONFLICT`
- `scripts/cargo_env.sh cargo test -p fusec --test form_runtime` — content-type check,
  boundary validation, coercion, `form_content_type_mismatch`, `std.Error.Validation` path
- All existing `body` semantic and runtime tests must remain green
- LSP: completion, hover, and inline diagnostics for `form T` (covered by `lsp_htmx_completion`)

## Documentation updates

- `spec/fls.md`: grammar delta; static semantic rules; `form` added to keyword table
- `spec/runtime.md`: body binding rules; coercion table; `form_content_type_mismatch` error
- `rfcs/0012-form-openapi.md`: OpenAPI schema generation (co-filed, separate RFC)
- `guides/htmx.md`: form keyword and validation flow end to end
- `CHANGELOG.md`
- `ops/v1.3.0.md`

## Risks

| Risk | Likelihood | Mitigation |
|------|-----------|------------|
| `form` identifier conflict in non-route context | Very low | Keyword only in the specific grammar position after a route method token |
| Coercion rules diverge from query param rules over time | Low | Reference the same coercion table in `spec/runtime.md`; single implementation path |
| Users expect nested type support and hit `FUSE_FORM_UNSUPPORTED_TYPE` | Medium | Clear diagnostic message directing users to `body` for nested payloads |

## Rollout plan

1. RFC accepted.
2. Parser: add `form` keyword recognition in route declaration position.
3. Sema: static semantic rules, diagnostic codes.
4. Runtime: content-type check, URL-encoded parse, boundary validation, coercion.
5. OpenAPI: see RFC 0012.
6. LSP: completion, hover, quick fixes.
7. Tests, spec updates, guide.

## Decision log

- 2026-03-30: Proposed
- 2026-12-15: Implemented (released in `1.3.0`)
