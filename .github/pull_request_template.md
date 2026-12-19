## Summary

Describe what changed and why.

## Change type

- [ ] Language/static semantics
- [ ] Runtime semantics/boundary behavior
- [ ] Tooling/CLI/LSP
- [ ] Docs only
- [ ] Test only

## Required checks run

- [ ] `scripts/semantic_suite.sh` (when semantics changed)
- [ ] `scripts/authority_parity.sh` (when semantics/runtime/backends changed)
- [ ] `scripts/lsp_suite.sh` (when the LSP or VS Code extension changed)
- [ ] `scripts/bootstrap_lexer_check.sh` (when `lexer.fuse` or `lexer.rs` changed)
- [ ] `scripts/list_scaling_gate.sh` (when list/map performance could change)
- [ ] `scripts/release_smoke.sh` (for contract-facing, release, or packaging changes)

Paste key command results:

```text
<results>
```

## Specs/docs updated

- [ ] `spec/fls.md` (if syntax/static semantics changed)
- [ ] `spec/runtime.md` (if runtime behavior changed)
- [ ] `README.md` (if user workflow changed)
- [ ] Other docs/spec files updated as needed

## Compatibility

- [ ] Backward compatible
- [ ] Deprecation introduced
- [ ] Breaking change

If deprecation or breaking change, include migration notes.

## RFC

- [ ] RFC required
- [ ] RFC not required

RFC link (if required): `<link>`
