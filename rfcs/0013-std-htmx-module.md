# RFC 0013: `std.Htmx` Stdlib Module

- Status: Implemented
- Authors: FUSE maintainers
- Created: 2026-03-30
- Updated: 2026-12-16
- Related PRs: N/A
- Related issues: ops/v1.3.0.md

## Summary

Add `std:htmx` as a built-in stdlib import that exposes a thin, named wrapper over
`request.header` and `response.header` for common HTMX request inspection and response
directive patterns.

## Motivation

`request.header` and `response.header` are sufficient to implement all HTMX interaction
patterns today. The problem is discoverability and canonicalization: every FUSE+HTMX
application re-implements the same header reads and writes under different local names, with
no shared convention for what to call them or what to check.

`std.Htmx` provides stable, documented names for these patterns. It adds no compiler
knowledge of HTMX, no special parsing of HX-* values, and no runtime mode. Every function
could be written by a user using existing primitives; the module exists to canonicalize and
make the patterns discoverable via LSP completion.

## Non-goals

- Compiler-level knowledge of HTMX semantics or HX-* header constants.
- Validation of HTMX attribute values at compile time.
- A client-side state layer or HTMX-specific runtime mode.
- Parsing structured HX-Trigger payloads from inbound requests.
- Support for HTMX extension headers beyond the core spec.

## Detailed design

### Import

```fuse
requires network
import Htmx from "std:htmx"
```

`std:htmx` is a new entry in the built-in stdlib import set. The `std:` prefix is reserved
for runtime-owned imports and cannot be used by user modules or `dep:` imports. No filesystem
resolution is performed for `std:` imports.

The module requires `requires network` because all functions access `request.*` or
`response.*`, which are valid only in HTTP route handler scope.

### Request inspection functions

All inspection functions read the corresponding inbound `HX-*` header. They return `null`
(`String?`) when the header is absent.

| Function | Header read | Return type |
|---|---|---|
| `Htmx.is_request() -> Bool` | `HX-Request` | `true` iff value is `"true"` |
| `Htmx.is_boosted() -> Bool` | `HX-Boosted` | `true` iff value is `"true"` |
| `Htmx.target() -> String?` | `HX-Target` | CSS selector, or `null` |
| `Htmx.trigger_id() -> String?` | `HX-Trigger` | Element id, or `null` |
| `Htmx.trigger_name() -> String?` | `HX-Trigger-Name` | Event name, or `null` |
| `Htmx.current_url() -> String?` | `HX-Current-URL` | Browser URL, or `null` |

`is_request()` and `is_boosted()` are the only functions that return `Bool` — they
correspond to headers that HTMX sends as the literal string `"true"` when present and
omits entirely when not; treating absence as `false` is the correct semantic.

### Response directive functions

All directive functions call `response.header(...)` internally. They have no return value.

| Function | Header emitted | Notes |
|---|---|---|
| `Htmx.trigger(event: String)` | `HX-Trigger` | Browser fires named event after swap |
| `Htmx.trigger_with(event: String, payload: String)` | `HX-Trigger` | `payload` must be valid JSON; no-op + warning if not |
| `Htmx.redirect(url: String)` | `HX-Redirect` | Full client-side redirect |
| `Htmx.push_url(url: String)` | `HX-Push-Url` | Push new browser history entry |
| `Htmx.replace_url(url: String)` | `HX-Replace-Url` | Replace current history entry |
| `Htmx.refresh()` | `HX-Refresh: true` | Force full page refresh |
| `Htmx.retarget(selector: String)` | `HX-Retarget` | Override swap target CSS selector |
| `Htmx.reswap(mode: String)` | `HX-Reswap` | Override swap strategy |

`trigger_with` accepts a pre-serialized JSON string for the payload. The caller is
responsible for constructing valid JSON. If the string is not valid JSON, the call is a
no-op and the runtime logs a warning; no error is surfaced to the handler.

### Context restriction

All directive functions (those that write response headers) produce `FUSE_HTMX_WRONG_CONTEXT`
when called outside a route handler scope. This is the same restriction that applies to all
`response.*` calls. Inspection functions may only be called where `request.*` is valid, which
is also route handler scope; the same diagnostic applies.

### Implementation location

`std.Htmx` is implemented in the FUSE runtime library (`crates/fuse-rt`). It has no semantic
footprint in `spec/fls.md` beyond the import resolution rules for the `std:` prefix.
Normative documentation lives in `spec/runtime.md` under a new `std.Htmx` subsection.

### Diagnostic code

| Code | Trigger |
|---|---|
| `FUSE_HTMX_WRONG_CONTEXT` | Any `Htmx.*` function called outside route handler scope |

## Alternatives considered

### 1. Expose HX-* header names as stdlib constants only

Provide `std.Htmx.HEADER_REQUEST`, `std.Htmx.HEADER_TRIGGER`, etc. and let users call
`request.header` / `response.header` directly with those constants.

Rejected. Constants alone do not eliminate the boilerplate of the call pattern or provide
useful hover documentation for what each header does.

### 2. Bake HX-* header names into the compiler as first-class syntax

Add `hx_trigger`, `hx_redirect`, etc. as language keywords or special route annotations.

Rejected. HTMX works because the server speaks plain HTTP. Adding HTMX-specific syntax to
the compiler would add compiler knowledge of a third-party library's conventions — precisely
what the identity charter prohibits.

### 3. Allow user modules to shadow `std:htmx`

Let users override `std:htmx` with a local implementation.

Rejected. The `std:` prefix is reserved. User-defined modules can be imported under any
other name. Allowing `std:` shadowing would break the stability guarantee.

## Compatibility and migration

Fully additive. Existing `import Htmx from "..."` pointing to user-defined modules use
relative or `dep:` import syntax and are not affected — `std:` is required to resolve to
the stdlib module. Existing programs that do not import `std:htmx` are entirely unaffected.

## Test plan

- `scripts/cargo_env.sh cargo test -p fusec --test htmx_module`:
  - Each request inspection function reads the correct header and returns `null` when absent
  - Each directive function emits the correct response header
  - `trigger_with` no-ops and warns on invalid JSON payload
  - `FUSE_HTMX_WRONG_CONTEXT` is emitted when directives are called outside route scope
- LSP: completion and hover for all `Htmx.*` functions after import (covered by
  `lsp_htmx_completion`)
- `examples/notes-htmx/` exercises `Htmx.is_request()`, `Htmx.trigger()`,
  `Htmx.redirect()`, and `Htmx.reswap()` in a working application

## Documentation updates

- `spec/runtime.md`: new `std.Htmx` subsection with full API table, header mapping,
  context restriction, and `trigger_with` JSON warning behavior
- `guides/htmx.md`: `std.Htmx` full API reference with use cases and worked patterns
- `CHANGELOG.md`
- `ops/v1.3.0.md`

## Risks

| Risk | Likelihood | Mitigation |
|------|-----------|------------|
| `trigger_with` silent no-op on bad JSON is surprising | Medium | Runtime warning in logs; doc-comment on the function states the behavior explicitly |
| HTMX adds new response headers in a future version | Low | Additional headers can be added as new functions; existing functions are stable |
| Users call inspection functions outside route scope (test code, etc.) | Low | `FUSE_HTMX_WRONG_CONTEXT` surfaces inline via LSP |

## Rollout plan

1. RFC accepted.
2. Implement `crates/fuse-rt/src/htmx.rs` with all 14 functions.
3. Register `std:htmx` in the import resolver.
4. Add `FUSE_HTMX_WRONG_CONTEXT` diagnostic in the context checker.
5. LSP: completion and hover support for all `Htmx.*` functions.
6. Tests, spec updates, guide.

## Decision log

- 2026-03-30: Proposed
- 2026-12-15: Implemented (released in `1.3.0`)
