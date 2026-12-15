## Summary

This pull request releases FUSE v1.3.0, centered on HTMX integration for server-rendered HTML.

**Added**

- `form T` route clause for `application/x-www-form-urlencoded` request bodies, with OpenAPI `requestBody` output.
- `std:htmx` module for `HX-*` request inspection and response directives.
- `@no_openapi` route annotation.
- LSP completion, hover, diagnostics and a quick fix for the new surfaces.
- `guides/htmx.md` and the `examples/notes-htmx/` reference application.

**Security**

- HTML rendering now escapes text nodes and attribute values. Earlier releases wrote them verbatim, which allowed markup and script injection.

**Fixed**

- Imported components, component slots and generic functions/components now run in cases that previously passed `check` but failed.
- `fuse openapi` describes `Html` responses as `text/html`.
- `check` reports errors inside builtin call arguments.
- Map member access works on the native backend.
- `fuse build --aot` / `--release` link again with Cargo releases that use the `target/<profile>/build/` layout.

**Known issue:** generic `impl` methods pass `check` but fail at runtime.

## Change type

- [x] Language/static semantics
- [x] Runtime semantics/boundary behavior
- [x] Tooling/CLI/LSP
- [ ] Docs/site only
- [ ] Test only

## Required checks run

- [x] `scripts/semantic_suite.sh` (when semantics changed)
- [x] `scripts/authority_parity.sh` (when semantics/runtime/backends changed)
- [x] `scripts/release_smoke.sh` (for release-critical changes)
- [ ] `scripts/fuse check --manifest-path docs` (when docs site changed) — not applicable, there is no `docs` site

Paste key command results:

```text
semantic_suite     exit 0   200 passed, 0 failed   "semantic suite checks passed"
authority_parity   exit 0    63 passed, 0 failed   "authority parity checks passed"
release_smoke      exit 0   689 passed, 0 failed   "release smoke checks passed"
```

## Specs/docs updated

- [x] `spec/fls.md` (if syntax/static semantics changed)
- [x] `spec/runtime.md` (if runtime behavior changed)
- [ ] `README.md` (if user workflow changed)
- [x] Other docs/spec files updated as needed — `CHANGELOG.md`, `guides/htmx.md`, `guides/reference.md`, `guides/README.md`, `governance/scope.md`, `ops/v1.3.0.md`, RFCs 0011–0014

## Compatibility

- [ ] Backward compatible
- [ ] Deprecation introduced
- [x] Breaking change

The new features are additive, but the fixes change behavior for some existing programs.

Migration notes:

- Markup or HTML entities passed to `html.text(...)`, a bare HTML-block string or an attribute value now render literally. Use `html.raw(...)` for trusted markup.
- A wrong-typed value passed to a slot that has a default now fails `check`.
- Type errors inside builtin call arguments now fail `check`.

## RFC

- [x] RFC required
- [ ] RFC not required

RFC links:

- [0011: `form` keyword](rfcs/0011-form-keyword.md)
- [0012: OpenAPI schema for `form` routes](rfcs/0012-form-openapi.md)
- [0013: `std.Htmx` module](rfcs/0013-std-htmx-module.md)
- [0014: `@no_openapi` annotation](rfcs/0014-no-openapi-annotation.md)
