# FUSE

FUSE is a small, strict language for building CLI apps and HTTP services with
built-in config loading, validation, JSON binding, and OpenAPI generation.

```fuse
fn main(name: String = "world"):
  print("Hello, ${name}!")

app "hello":
  main()
```

```fuse
requires network

config App:
  port: Int = env_int("PORT") ?? 3000

type UserCreate:
  email: Email
  name: String(1..80)

service Users at "/api":
  post "/users" body UserCreate -> UserCreate:
    return body

app "users":
  serve(App.port)
```

## Guiding idea

FUSE is not trying to invent new syntax. The differentiator is a consistent contract at
boundaries: types, validation, and transport behavior are aligned by default.

### What FUSE optimizes for

**Small and strict.** The language intentionally keeps a narrow core: indentation-based blocks,
explicit declarations (`import`, `fn`, `type`, `enum`, `config`, `component`, `service`, `app`,
`migration`, `test`), and strong types with minimal ceremony.

**Boundaries as first-class language concerns.** Runtime surfaces are built in and consistent
across backends: config loading, JSON encoding/decoding, validation, and HTTP request/response
binding.

**One source of truth per concern.** You describe contracts in FUSE types and route signatures.
The runtime applies those contracts at boundaries instead of requiring repeated glue code.

## Document contract

- `Normative`: No.
- `Front door`: Yes. This is the single onboarding entry point for the repository.
- `Owned concerns`: installation prerequisites, day-1 commands, CLI and manifest overview, quality
  gates, artifact matrix, and documentation routing.
- `Conflict policy`: if this file conflicts with `spec/fls.md`, `spec/runtime.md`, `governance/scope.md`, or
  `governance/VERSIONING_POLICY.md`, defer to the document that owns that concern.

## Status

FUSE `v1.4.x` is the current stable line. `v1.0.0` froze the additive `0.9.x` surface, and later
`1.x` minor releases only add to it. Release notes are in `CHANGELOG.md`.

Compatibility is defined by documented behavior in `spec/fls.md`, `spec/runtime.md`, `governance/scope.md`, and
`governance/VERSIONING_POLICY.md`.
Historical upgrade guidance is in:
`guides/migrations/0.9-to-1.0.md` for the `1.0` upgrade and `guides/migrations/0.8-to-0.9.md`
for older projects.

## Requirements

- Rust toolchain (stable)
- C compiler and linker (SQLite is bundled and built from source)

## Quick start

```bash
# Run a single file
./scripts/fuse run examples/project_demo.fuse

# Run a package
./scripts/fuse run examples/reference-service

# Watch mode with live reload
./scripts/fuse dev examples/reference-service

# Start the language server
./scripts/fuse lsp
```

## Language tour

| Topic | Guide |
|---|---|
| Types, strings, refinements, results | [Types](guides/reference.md#types) |
| Modules, asset imports, capabilities (`requires`) | [Modules and Imports](guides/reference.md#modules-and-imports) |
| Config loading and `.env` | [Config](guides/reference.md#config) |
| Services, request/response primitives, OpenAPI | [Services and HTTP](guides/reference.md#services-and-http) |
| Outbound HTTP | [HTTP Client](guides/reference.md#http-client) |
| Queries, transactions, migrations | [Database](guides/reference.md#database) |
| Typed error domains and `?!` | [Error Handling](guides/reference.md#error-handling) |
| `spawn` / `await` | [Concurrency](guides/reference.md#concurrency) |
| Components and HTML | [HTML DSL](guides/reference.md#html-dsl) |
| Forms, `std:htmx`, page/fragment patterns | [HTMX guide](guides/htmx.md), `examples/notes-htmx/` |
| Locales, `Accept-Language` negotiation | [i18n guide](guides/i18n.md), `examples/i18n_demo/` |
| Runtime environment variables | [Environment Variables](guides/reference.md#environment-variables) |

The exact rules are in `spec/fls.md` (syntax, types, static checks) and `spec/runtime.md`
(runtime behavior).

## Package commands

| Command | Description |
|---|---|
| `fuse check` | Type-check and validate a project |
| `fuse run` | Run a file or package |
| `fuse dev` | Run with file watching and live reload |
| `fuse test` | Run in-language test blocks |
| `fuse build` | Produce build artifacts and optional AOT output |
| `fuse openapi` | Emit OpenAPI JSON for a file or package entry |
| `fuse clean --cache` | Remove `.fuse-cache` directories under a selected root |
| `fuse deps lock` | Refresh `fuse.lock` or check it for drift |
| `fuse deps publish-check` | Check workspace manifest/lock readiness for publish |
| `fuse migrate` | Run database migrations |
| `fuse lsp` | Start the language server |
| `fuse version` / `fuse --version` / `fuse -V` | Print the CLI version |

CLI options:

- `--color auto|always|never` controls ANSI colors for diagnostics/status output and runtime
  `log(...)` level tags.
  `auto` is default and respects `NO_COLOR`.
- `--diagnostics json` switches CLI diagnostics on stderr to JSON Lines for editor/CI consumers.
  → `spec/runtime.md` § CLI binding for the full field schema, error code taxonomy, and step marker format.
- `--frozen` is supported by `fuse check|run|build|test` and fails with
  `[FUSE_LOCK_FROZEN]` if dependency resolution would rewrite `fuse.lock`.
- `fuse test --filter <pattern>` runs only test blocks whose names contain `<pattern>`
  (case-sensitive substring match).
- `--strict-architecture` adds checks for unused capabilities, cross-layer import cycles, and mixed
  error domains (primarily used with `fuse check` and `fuse build`).
  → `spec/fls.md` § Imports and modules.

Build-specific options:

- `fuse build --release` emits a deployable AOT binary using the default output path
  `.fuse/build/program.aot` (`.fuse/build/program.aot.exe` on Windows) unless
  `[build].native_bin` is configured.
- `fuse build --aot` forces AOT output in debug profile.
- AOT-emitting builds (`--aot`, `--release`, or `[build].native_bin`) print
  `[build] aot [n/6] ...` progress stages for compile/link steps.
- Plain `fuse build` writes cache artifacts only, unless `[build].native_bin` is set.

→ [OpenAPI](guides/reference.md#openapi) for `fuse openapi`, `[build].openapi`, and the built-in UI.

Packages use a `fuse.toml` manifest. Minimal example:

```toml
[package]
entry = "src/main.fuse"
app = "Api"
backend = "native"
```

### Manifest sections

- `[package]`: entry point, app name, backend selection
- `[build]`: `native_bin` for AOT output path, `openapi` for checked OpenAPI JSON output
- `[serve]`: `static_dir`, `static_index`, `openapi_ui`, `openapi_path`
- `[assets]`: CSS asset paths, file watching, content hashing
- `[assets.hooks]`: `before_build` for external pre-build hooks
- `[vite]`: `dev_url` for dev proxy fallback, `dist_dir` for production statics
- `[dependencies]`: package dependencies

### Dependency contract

Accepted `[dependencies]` forms:

```toml
[dependencies]
# local path (inline table)
LocalA = { path = "./deps/local-a" }

# local path (string shorthand)
LocalB = "./deps/local-b"

# git source pinned by revision/tag/branch/version
AuthRev = { git = "https://example.com/auth.git", rev = "a1b2c3d4" }
AuthTag = { git = "https://example.com/auth.git", tag = "v1.2.0" }
AuthBranch = { git = "https://example.com/auth.git", branch = "main" }
AuthVersion = { git = "https://example.com/auth.git", version = "1.2.0" }

# optional subdir inside git checkout
AuthSubdir = { git = "https://example.com/mono.git", tag = "v1.2.0", subdir = "packages/auth" }
```

Rules:

- Exactly one source must be set: `path` or `git`.
- For git dependencies, at most one selector may be set: `rev`, `tag`, `branch`, or `version`.
- `subdir` is valid only for git dependencies.
- Path dependencies accept `/` and `\` separators in manifest values for cross-platform repos.
- Bare version strings are not a supported source form (`Dep = "1.2.3"` is invalid).
- Transitive conflicts are rejected by dependency name when specs differ.
- Dependency and lockfile diagnostics include machine-readable codes
  (`[FUSE_DEP_*]`, `[FUSE_LOCK_*]`) for CI/tooling parsing.

→ `spec/fls.md` § Imports and modules for dependency/lockfile rules and `--check` behavior.

### Build artifacts

- `.fuse/build/` holds build output and caches. Cache validity uses content hashes (module graph,
  `fuse.toml`, `fuse.lock`) and build fingerprints (target triple, Rust toolchain, CLI version).
  Clear it with `fuse build --clean`.
- `.fuse-cache/` holds reusable data from workspace checks and the language server. Prune it with
  `fuse clean --cache [<path>|--manifest-path <path>]`.

→ `ops/AOT_RELEASE_CONTRACT.md` for the AOT binary contract: build metadata, fatal envelope format,
exit codes, signal handling, and config resolution order.

## Development

Layout, build and test commands, and invariants are in [AGENTS.md](AGENTS.md). The pull request
process is in [CONTRIBUTING.md](CONTRIBUTING.md).

Build feature: `seed-lexer` (on `fusec` and `fuse`) builds the Rust lexer `lexer.rs` in place of the
default FUSE lexer, for recovery and comparison (RFC 0018). Set `FUSE_LEXER=seed` on
`scripts/cargo_env.sh` to use it.

### Quality gates

| Gate | Command | Purpose |
|---|---|---|
| Semantic suite | `./scripts/semantic_suite.sh` | Parser, type system, and boundary contract tests |
| Authority parity | `./scripts/authority_parity.sh` | AST/native semantic authority plus AST/native/AOT observable parity lock (errors/JSON/logging/panic taxonomy/transaction/spawn) |
| LSP suite | `./scripts/lsp_suite.sh` | LSP contracts, navigation/refactor, signature help, completion, code actions, incremental workspace behavior, perf/reliability, VS Code path resolution, and latency SLOs |
| Bootstrap lexer | `./scripts/bootstrap_lexer_check.sh` | The FUSE lexer (`crates/fusec/src/lexer.fuse`) equals `lexer.rs` token by token (AST, native, AOT), plus its time and memory budget |
| List scaling | `./scripts/list_scaling_gate.sh` | Time and peak-memory budget for list building and index reads on AST and native release builds |
| Benchmarks | `./scripts/use_case_bench.sh` | Real-world workload metrics (`--median-of-3` available for reliability runs) |
| Reliability repeat | `./scripts/reliability_repeat.sh --iterations 2` | Repeat-run stability checks for parity/LSP/benchmark-sensitive paths |
| AOT startup/throughput benchmark | `./scripts/aot_perf_bench.sh` | Cold-start distribution + steady-state throughput comparison (JIT-native vs AOT) |
| AOT startup SLO gate | `./scripts/check_aot_perf_slo.sh` | Enforces `ops/AOT_RELEASE_CONTRACT.md` cold-start improvement thresholds (`p50`/`p95`) |
| Packaging verifier regression | `./scripts/packaging_verifier_regression.sh` | Cross-platform CLI+AOT archive and VSIX verifier coverage (including Windows `.exe` naming) |
| Release integrity regression | `./scripts/release_integrity_regression.sh` | Checks checksum metadata, SPDX SBOM generation, and provenance validation against fixture release bundles |
| Release smoke | `./scripts/release_smoke.sh` | Full pre-release gate (covers everything above except reliability repeat) |

CI enforces the release smoke gate via `.github/workflows/pre-release-gate.yml`.

### Distribution

Canonical artifact names:

| Artifact | Output name |
|---|---|
| CLI bundle (Linux/macOS) | `dist/fuse-cli-<platform>.tar.gz` |
| CLI bundle (Windows) | `dist/fuse-cli-<platform>.zip` |
| AOT reference bundle (Linux/macOS) | `dist/fuse-aot-<platform>.tar.gz` |
| AOT reference bundle (Windows) | `dist/fuse-aot-<platform>.zip` |
| Official reference image (release tags) | `ghcr.io/dmitrijkiltau/fuse-aot-demo:<tag>` |
| VS Code extension | `dist/fuse-vscode-<platform>.vsix` |
| Release checksums | `dist/SHA256SUMS` |
| Release checksum signature | `dist/SHA256SUMS.sig` |
| Release checksum certificate | `dist/SHA256SUMS.pem` |
| Release metadata | `dist/release-artifacts.json` |
| Release SBOMs | `dist/<artifact>.spdx.json` |
| Release provenance attestation | `dist/release-provenance.json` |
| Release provenance signature | `dist/release-provenance.sig` |
| Release provenance certificate | `dist/release-provenance.pem` |

Supported release matrix platforms:
`linux-x64`, `macos-arm64`, `windows-x64`.

```bash
# Build release binaries
./scripts/build_dist.sh --release

# Build and package all host-platform release artifacts
./scripts/package_release.sh --release

# Generate SPDX JSON SBOMs with a reproducible timestamp
SOURCE_DATE_EPOCH="$(git show -s --format=%ct HEAD)" ./scripts/generate_release_sboms.sh

# Install a packaged VSIX
code --install-extension dist/fuse-vscode-linux-x64.vsix
```

→ `ops/RELEASE.md` for the release steps, per-artifact scripts, and verifying downloaded assets.

→ `ops/AOT_RELEASE_CONTRACT.md` for the reproducibility and static profile policy.

## Documentation map

README is the single onboarding front door. Start here, then follow concern ownership below.
If two documents disagree, defer to the owning document listed for that tier.

### Spec contracts (normative)

| Document | Scope |
|---|---|
| `spec/fls.md` | Formal language specification (syntax, grammar, AST, type system) |
| `spec/runtime.md` | Runtime semantics (validation, JSON, config, HTTP, builtins, DB) |

### Product and guides (non-normative)

| Document | Scope |
|---|---|
| `guides/onboarding.md` | Onboarding walkthrough |
| `guides/boundary-contracts.md` | Boundary contracts guide |
| `guides/reference.md` | Developer reference |
| `guides/htmx.md` | HTMX patterns and `std:htmx` usage |
| `guides/i18n.md` | `std:i18n` locales and `Accept-Language` negotiation |
| `guides/migrations/0.8-to-0.9.md` | Migration guide for `0.8.x -> 0.9.0` |
| `guides/migrations/0.9-to-1.0.md` | Migration guide for `0.9.x -> 1.0.0` |
| `guides/migrations/1.3-to-1.4.md` | Migration guide for `1.3.x -> 1.4.0` |

### Operations contracts

| Document | Scope |
|---|---|
| `ops/AOT_RELEASE_CONTRACT.md` | AOT production release contract, SLO thresholds, and reproducibility policy |
| `ops/AOT_ROLLBACK_PLAYBOOK.md` | Incident rollback plan (AOT primary, JIT-native fallback) |
| `ops/DEPLOY.md` | Canonical deployment guide (VM, Docker, systemd, Kubernetes) |
| `ops/RELEASE.md` | Release checklist and publication workflow |
| `ops/FLAKE_TRIAGE.md` | Checklist for diagnosing and closing intermittent CI/test failures |
| `ops/BENCHMARKS.md` | Workload matrix and benchmark definitions |

### Governance and policy

| Document | Scope |
|---|---|
| `governance/scope.md` | Project constraints, roadmap priorities, and explicit non-goals |
| `governance/IDENTITY_CHARTER.md` | Language identity boundaries and "will not do" list |
| `governance/EXTENSIBILITY_BOUNDARIES.md` | Allowed extension surfaces and stability tiers |
| `governance/VERSIONING_POLICY.md` | Compatibility guarantees and deprecation rules |
| `governance/LSP_ROADMAP.md` | Editor capability baseline and planned improvements |

### Contribution process

| Document | Scope |
|---|---|
| `AGENTS.md` | Project layout, invariants, commands, tests, and agent operating rules |
| `CONTRIBUTING.md` | Pull request process and RFC criteria |
| `GOVERNANCE.md` | Maintainer roles, decision model, and escalation |
| `CODE_OF_CONDUCT.md` | Contributor behavior expectations |
| `SECURITY.md` | Vulnerability disclosure and response policy |
| `rfcs/` | RFC process, template, and index |

## License

Apache-2.0. See `LICENSE`.
