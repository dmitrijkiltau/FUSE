# RFC 0008: Query Builder Depth

- Status: Implemented
- Authors: FUSE maintainers
- Created: 2026-03-29
- Updated: 2026-03-29
- Related PRs: N/A (landed with v1.2.0 milestone)
- Related issues: governance/v1.2.0.md

## Summary

Extend the typed DB query builder to cover inner joins, left joins, grouped counts, grouped
typed count projection, and scalar/grouped numeric aggregations.

## Motivation

Common read patterns still required raw SQL even though their shapes are statically knowable.
That gap weakened the boundary-first story for routine relational queries.

## Non-goals

- Full ORM-style relation loading
- Arbitrary SQL expression support in the builder
- Additional join kinds beyond `join` and `left_join`

## Detailed design

- Add `.join(table, left_col, right_col)` and `.left_join(table, left_col, right_col)`.
- Validate join-condition column references against migration-derived schema when available.
- Keep untyped joined reads valid via `.all()` / `.one()` returning row maps.
- Support typed joined projections through `.all<T>()` / `.one<T>()`; `T` must be a declared
  `type`, and `left_join` right-side fields must be `Option<...>`.
- Add `.group_by([fields]).count()` and `.count_into<T>()`.
- Add `.sum(field)` and `.avg(field)` with numeric-column validation.
- Scalar `sum` / `avg` return numeric values; grouped `sum` / `avg` return grouped row maps.

## Alternatives considered

### 1. Keep joins and aggregations raw-SQL only

Rejected. These are common enough to justify first-class typed/builder support.

### 2. Require typed projection for every joined read

Rejected. Existing untyped query-builder reads are valid and remain additive in `1.2.x`.

## Compatibility and migration

- Backward compatible.
- Existing untyped query-builder reads remain valid.
- New typed grouped-count projection is additive.

## Test plan

- `db_join_sema`
- `db_join_runtime`
- `db_aggregation_sema`
- `db_aggregation_runtime`
- full `cargo test -p fusec`

## Documentation updates

- `spec/fls.md`
- `spec/runtime.md`
- `guides/reference.md`
- `governance/v1.2.0.md`
- `CHANGELOG.md`

## Risks

| Risk | Likelihood | Mitigation |
|------|-----------|------------|
| Schema-derived typing is stricter than legacy raw SQL | Medium | Keep untyped join reads valid; restrict strict checks to typed projections and validated aggregate fields |
| Grouped aggregate return-shape ambiguity | Medium | Document grouped `sum` / `avg` as grouped row maps and regression-test the runtime shape |

## Rollout plan

1. Land builder/runtime/sema support.
2. Add targeted tests and release-gate coverage.
3. Update specs and reference docs.

## Decision log

- 2026-03-29: Proposed
- 2026-03-29: Accepted
- 2026-03-29: Implemented
