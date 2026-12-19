# Contributing to FUSE

This document defines the pull request process. Project layout, invariants, commands, and tests
are in [AGENTS.md](AGENTS.md).

## 1. Before you start

- Check whether the change needs an RFC (see [RFC process](#rfc-process)). If it does, the RFC must
  be accepted before the implementation PR lands.
- Keep each PR focused and small enough to review. Do not mix unrelated refactors with semantic
  changes.

## 2. Update specs, docs, and tests

| Change type | Required in the same PR |
| --- | --- |
| Syntax, type rules, canonicalization, parser/sema behavior | `spec/fls.md`; semantic tests |
| Runtime behavior, boundary mapping, builtins, status/error semantics | `spec/runtime.md`; runtime/parity tests |
| Scope or non-goal boundaries | `governance/scope.md` and/or `governance/IDENTITY_CHARTER.md` |
| Versioning/deprecation behavior | `governance/VERSIONING_POLICY.md` and `CHANGELOG.md` |
| Behavior described in a guide | the relevant file in `guides/` (all hand-maintained) |
| User-visible change | entry in the unreleased section of `CHANGELOG.md` |

A PR that changes semantics without the matching spec update is incomplete.

Include generated artifacts when they are part of the checked-in workflow.

## 3. Run the checks

- Run the gates that match your change: see [Tests](AGENTS.md#tests) in `AGENTS.md`. The full list
  is in [Quality gates](README.md#quality-gates).
- Contract-facing changes (language semantics, runtime boundary behavior, compatibility policy)
  must pass at least:
  1. `scripts/semantic_suite.sh`
  2. `scripts/authority_parity.sh`
  3. `scripts/release_smoke.sh`
- Also recommended:
  - `scripts/reliability_repeat.sh --iterations 1` for CI-sensitive changes
  - `scripts/packaging_verifier_regression.sh` for release/package script changes

## 4. Open the pull request

Open the PR against `main` and fill in the
[pull request template](.github/pull_request_template.md). A PR must include:

1. A clear problem statement and the proposed behavior.
2. Test evidence: commands run and their outcomes.
3. Spec/doc updates when behavior changed.
4. A compatibility note: compatible, deprecated, or breaking. Add migration notes for the last two.
5. The RFC link when one is required.

CI runs `scripts/release_smoke.sh` on every PR to `main`
(`.github/workflows/pre-release-gate.yml`). For suspected flaky failures, follow
`ops/FLAKE_TRIAGE.md`.

## 5. Review and merge

Reviewers should reject PRs that:

- introduce backend-specific semantics
- bypass semantic authority/parity gates
- change contract-facing behavior without spec changes
- mix unrelated refactors with semantic changes

During review:

- Do not force-push over reviewed history unless requested.
- Do not merge with failing required checks.
- Contract-facing changes require explicit maintainer approval on the PR.

Merge authority and escalation are defined in [GOVERNANCE.md](GOVERNANCE.md).

## RFC process

An RFC is required for:

- new syntax or grammar changes
- type-system behavior changes
- runtime boundary behavior changes (decode/validation/error mapping/status rules)
- compatibility/deprecation policy changes
- new extension surface proposals

An RFC is not required for:

- implementation-only refactors with no contract change
- test-only and docs-only clarifications
- bug fixes that restore already documented behavior

Workflow:

1. Copy `rfcs/0000-template.md` to `rfcs/NNNN-short-title.md` and add it to `rfcs/README.md`.
2. Open an RFC PR with status `Proposed`.
3. Gather review and update the decision log.
4. Mark the status `Accepted` or `Rejected`.
5. Land implementation PRs that reference the accepted RFC.
6. Set the status to `Implemented` when complete, in the RFC and in `rfcs/README.md`.
