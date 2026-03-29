# RFC 0010: Component Boundary Contracts

- Status: Implemented
- Authors: FUSE maintainers
- Created: 2026-03-29
- Updated: 2026-03-29
- Related PRs: N/A (landed with v1.2.0 milestone)
- Related issues: governance/v1.2.0.md

## Summary

Strengthen HTML component boundaries by adding typed slot declarations, propagating component
module capabilities to callers, and diagnosing component calls outside valid HTML-rendering
context.

## Motivation

Components are a boundary surface. Hidden capability requirements and untyped slot contracts
weaken compile-time composition guarantees.

## Non-goals

- A general template-inheritance system
- Arbitrary contextual component execution outside HTML-rendering flows
- Lazy slot evaluation

## Detailed design

- Add `slot Name: Type` declarations inside component bodies, with optional defaults.
- Parse slot fills as `IDENT: expr` lines in component call bodies.
- Emit:
  - `FUSE_SLOT_MISSING`
  - `FUSE_SLOT_UNKNOWN`
  - `FUSE_SLOT_TYPE_MISMATCH`
- Evaluate slot fill expressions eagerly at call time and inject defaults at the call site.
- Require callers of imported components to declare the component module's capabilities;
  emit `FUSE_COMPONENT_CAPABILITY_MISSING` otherwise.
- Emit `FUSE_COMPONENT_WRONG_CONTEXT` when a component is called outside `app`, `service`,
  or `component` HTML-rendering context.

## Alternatives considered

### 1. Keep `children` as the only composition channel

Rejected. Named typed slots provide clearer component contracts.

### 2. Treat component capability use as internal-only

Rejected. That would allow capability leakage across UI boundaries.

## Compatibility and migration

- Backward compatible.
- `slot` is contextual-only and does not reserve the identifier globally.
- Existing components without slots continue to work.
- Component callers may need to add `requires ...` if they begin using capability-declaring
  imported components.

## Test plan

- `component_slots`
- `component_capability`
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
| Slot syntax collides with existing identifiers | Low | Keep `slot` contextual-only inside component bodies |
| Capability propagation surprises callers | Medium | Emit explicit `FUSE_COMPONENT_CAPABILITY_MISSING` with required capability name |

## Rollout plan

1. Land parser/sema/runtime support.
2. Add targeted tests plus LSP support.
3. Update specs and reference documentation.

## Decision log

- 2026-03-29: Proposed
- 2026-03-29: Accepted
- 2026-03-29: Implemented
