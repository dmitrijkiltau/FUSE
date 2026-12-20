# RFC 0016: Charter Alignment for Generic Callables and Interfaces

- Status: Implemented
- Authors: FUSE maintainers (draft)
- Created: 2026-12-16
- Updated: 2026-12-19
- Related PRs: N/A
- Related issues: N/A (retrospective; see `governance/RFC_GENERIC_CALLABLES_WHERE.md`)

## Summary

`1.1.0` shipped interfaces and generic callables with `where` clauses, but the identity charter was
never changed. This RFC proposes the missing charter change. It changes no language behavior.

## Motivation

- `IDENTITY_CHARTER.md` "Will Not Do" lists "user-defined generics / parametric polymorphism".
- It also says a feature that fails the filter needs an explicit charter change first.
- `RFC_GENERIC_CALLABLES_WHERE.md` resolves any conflict with the charter in favor of the charter,
  so by the written rules a shipped, documented feature is not permitted.
- "ad-hoc polymorphism (trait-style overload systems)" can also be read to cover `interface` /
  `impl`.

## Non-goals

- Any new generic or interface surface (generic types, multiple constraints, dynamic dispatch).
- Changes to `spec/fls.md` or `spec/runtime.md`.

## Detailed design

The permitted surface is what shipped: type parameters on `fn`, interface members, impl methods and
`component`; one interface constraint per type parameter; static resolution by frontend
monomorphization. Backends see only concrete call graphs.

`governance/IDENTITY_CHARTER.md`, "Will Not Do":

```diff
-- user-defined generics / parametric polymorphism
-- ad-hoc polymorphism (trait-style overload systems)
+- generic type declarations (`type`, `enum`, `interface` headers, `impl` blocks)
+- runtime polymorphism (dynamic dispatch, trait objects) or overload resolution
```

```diff
 Existing built-in generic containers (`Option<T>`, `Result<T,E>`, `List<T>`, `Map<K,V>`) are part
-of the fixed core type system and do not imply user-defined generic abstractions.
+of the fixed core type system and do not imply user-defined generic types.
+
+Interfaces and generic callables are permitted only as compile-time, statically dispatched,
+monomorphized contracts.
```

`governance/EXTENSIBILITY_BOUNDARIES.md` section 4, "Users cannot":

```diff
-- add user-defined generic systems/traits/polymorphism frameworks
+- add generic type constructors or runtime polymorphism frameworks
```

`governance/scope.md`, "Non-goals": "no generics" becomes "no generic types".

## Alternatives considered

1. Remove generic callables and interfaces. Rejected: breaking for every program written against
   `1.1.0` or later.
2. Leave the charter as is. Rejected: the charter stops being usable as a filter if shipped
   features contradict it.

## Compatibility and migration

Compatible. Governance text only; no migration.

## Test plan

No code changes. Review the four edits against `RFC_GENERIC_CALLABLES_WHERE.md` and
`RFC_INTERFACE_CONTRACTS.md`.

## Documentation updates

`governance/IDENTITY_CHARTER.md`, `governance/EXTENSIBILITY_BOUNDARIES.md`, `governance/scope.md`.

## Risks

| Risk | Mitigation |
|---|---|
| Read as permission to extend generics further | Generic types and runtime polymorphism stay on the list; any extension needs its own RFC |

## Rollout plan

One PR with the governance edits, after maintainer approval. Complete when they are merged.

## Decision log

- 2026-12-16: Proposed
- 2026-12-16: Accepted; governance edits applied
- 2026-12-19: Implemented; edits verified against the charter, extensibility boundaries, scope, and `spec/fls.md` (generic type declarations are rejected by the parser)
