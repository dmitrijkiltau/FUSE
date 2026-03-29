# RFC 0009: Raw Query Annotation and Deprecation Path

- Status: Implemented
- Authors: FUSE maintainers
- Created: 2026-03-29
- Updated: 2026-03-29
- Related PRs: N/A (landed with v1.2.0 milestone)
- Related issues: governance/v1.2.0.md

## Summary

Introduce `@raw_query("justification")` as the explicit annotation for raw DB calls and begin
the deprecation window for unannotated `db.exec()` / `db.query()` in the `1.x` line.

## Motivation

Raw SQL is still necessary in some cases, but the compiler should distinguish unavoidable raw
queries from legacy/unreviewed uses now that the typed builder covers more cases.

## Non-goals

- General user-defined annotations
- Removing raw SQL from `1.2.x`
- Runtime behavior changes for annotated calls

## Detailed design

- Recognize `@raw_query("justification")` on statements containing `db.exec()` or `db.query()`.
- Emit `FUSE_RAW_QUERY_UNANNOTATED` for unannotated raw-query call sites.
- Emit `FUSE_RAW_QUERY_NO_JUSTIFICATION` for missing or empty justification strings.
- Emit `FUSE_RAW_QUERY_AVOIDABLE` when a heuristic determines the query could use the typed builder.
- Suppress `FUSE_RAW_QUERY_UNANNOTATED` inside `migration` blocks.
- Keep `@raw_query` compile-time only; it has no runtime effect.
- Reserve `@` for built-in annotations only.

## Alternatives considered

### 1. Immediate hard error in v1.2

Rejected. `1.2` is additive and must preserve existing programs.

### 2. No annotation, only linting

Rejected. The annotation creates an explicit reviewable contract and a migration path to `2.0`.

## Compatibility and migration

- Backward compatible in `1.2.x`; warnings only.
- Add `@raw_query("justification")` where raw SQL remains necessary.
- Prefer typed query-builder forms when possible.
- Removal of unannotated forms is deferred to `2.0.0`.

## Test plan

- `sema_golden`
- DB runtime tests that continue to use raw SQL for setup/seed paths
- full `cargo test -p fusec`

## Documentation updates

- `spec/fls.md`
- `spec/runtime.md`
- `guides/reference.md`
- `CHANGELOG.md`
- `governance/v1.2.0.md`

## Risks

| Risk | Likelihood | Mitigation |
|------|-----------|------------|
| Warning fatigue on legitimate raw SQL | Medium | Require justification text and keep the warning non-fatal in `1.2.x` |
| Heuristic false positives for avoidable-query detection | Medium | Keep `FUSE_RAW_QUERY_AVOIDABLE` as a warning only |

## Rollout plan

1. Add annotation syntax and diagnostics.
2. Update examples and docs with replacement guidance.
3. Carry deprecation through the `1.x` window and remove unannotated forms in `2.0`.

## Decision log

- 2026-03-29: Proposed
- 2026-03-29: Accepted
- 2026-03-29: Implemented
