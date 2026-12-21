# Changelog

All notable changes to this project are documented in this file.

## [Unreleased]

### Fixed

- Language server: go-to-definition on `std:i18n` / `std:htmx` members and on their import path now
  opens the generated module source, written to `.fuse-cache/std/`; before, it returned nothing.
- `fusec --check` no longer answers `ok (cached, no changes)` from a cache written by a different
  compiler build; the cache header now records the version and the executable's size and mtime.
- Using a function or builtin as a value (`let g = add`, `let f = text.slice`) passed the checker and
  ran on the AST backend, but failed on the native backend with `unknown identifier`. It is now a
  check error on both, `FUSE_FUNCTION_AS_VALUE`; functions can only be called.
- `html()` responses: a route that returns a document (`<html>` root) now sends
  `<!DOCTYPE html>`, so pages no longer render in quirks mode. Fragments are unchanged.
- `[assets] hash = true` copies the CSS to its hashed name instead of renaming it, so the source
  file stays and a second `fuse build` no longer fails with `assets.css path does not exist`.
- Static files: `.svg`, `.mjs`, `.map`, `.webmanifest` and `.xml` get their own content types
  instead of `text/plain`. (Binary files are still not served: responses are built as strings.)
- `/_assets/...` is reserved only when the program imports a web asset; before, any request under
  it answered `404` even when a route served it.
- `fuse dev` now reloads when an imported asset (`.md`, `.json`, `.css`, `.js`, `.mjs`, `.svg`)
  changes; before, only module files and `[assets] css` were watched.
- Static files: path segments starting with `.` (`/.env`, `.git/...`) are no longer served from
  `FUSE_STATIC_DIR` (`.well-known` stays). `examples/reference-service` now serves only
  `public/` instead of the whole package directory.
- `form T`: percent-encoded UTF-8 (`J%C3%BCrgen`) decodes as UTF-8 instead of one char per byte
  (native). The AST interpreter now binds `form T` routes (it answered `500` before).
- HTTP client: `Transfer-Encoding: chunked` responses are decoded (and no longer wait for the
  connection to close); the `transfer-encoding` header is dropped and `content-length` set.
- JSON: integers above 2^53 (`9007199254740993`) keep their value through `json.decode`,
  `json.encode` and `body T` instead of rounding to a float.

### Changed

- `std:i18n` (RFC 0022): `Locale` is a built-in scalar like `Id` and `Email`, not a record. On the
  wire it is a plain string (`"de"`, not `{"tag": "de"}`), and `body`, `form` and route parameters
  validate it against the configured `[i18n] locales`, strictly and with a `400` otherwise.
  `{lang: Locale}` and `{lang: I18n.Locale}` are valid route parameters, a rejected value reports
  `value must be one of: en, de` (also for any `regex("^(a|b)$")` refinement), and OpenAPI documents the tags as
  an `enum`. **Breaking against 1.5.0 development:** `l.tag` and `Locale(tag = ...)` no longer
  compile (use `I18n.tag(l)`), and `"${l}"` is an error. `FUSE_I18N_LOCALE_LITERAL` is retired:
  building a `Locale` is now an ordinary error.

### Added

- Named arguments for builtins (RFC 0023): `text.slice("hello", count = 2, start = 1)`,
  `time.format(epoch = 0, fmt = "%Y")`, `http.get(url, timeout_ms = 5000)`. Calls bind like calls to
  functions written in FUSE, with the same diagnostics, and a call with names only reaches the
  checker as a call. Skipping an optional parameter before a later one passes `null` for it, and
  the HTTP client treats `null` as absent. The parameter names are listed in `spec/runtime.md`
  (`builtin_sigs.rs` is the one table the checker, both backends and the language server read) and
  are part of the language contract. `svg.inline`'s parameter is `path` (the checker had `name`).
  `print`, `log`, `assert`, `serve`, `env*`, `json.*`, `db.*`, `task.*` stay positional. In the
  editor, signature help follows the name under the cursor and completion offers `timeout_ms = `.

- Web asset imports (RFC 0024): `import Style from "./style.css"` (also `.js`, `.mjs`, `.svg`)
  binds an `Asset` with `url`, `integrity` (`sha384-...`) and `text`. A missing file is a compile
  error. The bytes are compiled into the program, including AOT binaries, and the runtime serves
  them at `/_assets/<stem>.<hash>.<ext>` (`GET` and `HEAD`, `Cache-Control: immutable`) on both
  backends. `html.raw(Logo.text)` inlines an SVG. Editors: hover on a web asset import shows its
  URL, integrity digest and size; `Name.` completes `url`, `integrity` and `text`; the language
  server now completes relative paths in `import X from "./..."` (module files, directories, and
  `.md`/`.json`/`.css`/`.js`/`.mjs`/`.svg` files; `/` is now a completion trigger character).

- `std:i18n` (RFC 0020, stage 1): `import I18n from "std:i18n"` gives `Locale`, `I18n.default`,
  `I18n.locales`, `I18n.parse`, `I18n.tag`, `I18n.negotiate` (`Accept-Language` with q-values and
  language-subtag fallback) and `I18n.from_request` (cookie, then header, then default). The
  languages come from the new `[i18n]` section of `fuse.toml` and are compiled into the program, so
  AOT binaries need no files. A `Locale` cannot be built by hand. Only `from_request` needs
  `requires network`. Diagnostics: `FUSE_I18N_CONFIG`, `FUSE_I18N_LOCALE_UNSUPPORTED`,
  `FUSE_I18N_WRONG_CONTEXT`, `FUSE_I18N_INTERNAL`. The cardinal plural
  table (CLDR 49: `en`, `de`, `nl`, `es`, `it`, `ja`, `ko`, `zh`) is in place for typed catalogs
  (see below). `fusec` now depends on `toml` to read `[i18n]`.
- Typed message catalogs (RFC 0020, stage 2): `[i18n.catalogs]` in `fuse.toml` and
  `import T from "i18n:ui"` give one typed function per message key, from `<locale>.json` files.
  The default locale defines the signature; a missing key, a missing locale file, a placeholder
  mismatch, or a bad plural form is a check error that points at the catalog key
  (`FUSE_I18N_CATALOG_UNKNOWN`, `_CATALOG_MISSING`, `_KEY_MISSING`, `_PLACEHOLDER_MISMATCH`,
  `_PLURAL_FORM`, `_SYNTAX`). Plurals use the CLDR table; substitution is literal; catalogs are
  compiled into the program (AOT reads no files). Parameters are positional (locale, `count`, then
  the other placeholders sorted by name). `fuse` caches treat catalog files as inputs, and the
  language server completes `T.` members, shows a message's signature and every locale's text
  on hover, and jumps from a call to its key in the default-locale JSON file.
  `examples/notes-htmx/` is now English and German with a language switch.

- Named arguments on function calls (RFC 0021): `add(1, b = 5)`, `rect(h = 5, w = 6)`,
  `Lib.rect(w = 4)`, `p.scale(k = 2)`. Positional arguments come first; named ones fill the rest
  in any order and defaults can be skipped. New diagnostics `FUSE_CALL_UNKNOWN_ARGUMENT`,
  `FUSE_CALL_DUPLICATE_ARGUMENT`, `FUSE_CALL_POSITIONAL_AFTER_NAMED`; missing or extra arguments
  are `FUSE_WRONG_ARITY`. Catalog functions take placeholders by name. Builtins stay positional.
  In the editor, signature help follows the argument name, completion offers `name = ` for the
  parameters not yet given, and renaming a parameter renames the names at call sites.
- Hover on `std:i18n` and `std:htmx` members shows their signature and a short description.

### Changed

- `T(1, x = 2)` (a positional argument mixed with names on a type) is now an error instead of
  silently dropping the positional argument.

### Fixed

- A named argument to a builtin with a declared signature (`text.slice("hello", count = 2, start = 1)`)
  passed `fusec --check`, then failed at run time on the AST backend and was bound by position on
  native (`l` instead of `el`). Such builtins now bind names on both backends (see Added, RFC
  0023); builtins without a parameter list still report `FUSE_CALL_UNKNOWN_ARGUMENT`.
- `db.exec`, `db.query` and `db.one` silently dropped a named argument (`db.exec(sql, params = [])`);
  it is now `FUSE_CALL_UNKNOWN_ARGUMENT`.
- Renaming a variable in the editor also renamed a named argument of the same name
  (`rect(width = width)`).
- JSON decoding (`json.decode`, JSON asset imports, request bodies) turned every non-ASCII byte of a
  string into a Latin-1 character (`"さん"` became `"ã\u0081\u0095ã\u0082\u0093"`), and rejected `\u`
  escapes of characters outside the BMP written as surrogate pairs. Strings now decode as UTF-8 and
  surrogate pairs combine.

## [1.4.0] - 2026-12-20

### Added

- Sema rejects a function with a declared non-`Unit` return type that can end without a value
  (last statement a `let`, assignment, loop, `if` without `else`, ...): AST returned `()` and
  native returned `0`.
- `Ok(expr)` / `Err(expr)` build `Result` values (RFC 0019). The expected type comes from a return
  type, a `let` / `var` annotation, an assignment target, a call parameter, or list elements;
  without one the compiler reports `cannot infer the Result type`. A user `Ok` / `Err` declaration
  shadows the constructor. `return null ?! e` still works.
- The compiler lexes with the FUSE lexer, `crates/fusec/src/lexer.fuse` (RFC 0018), compiled on
  first use and run on the native backend; `lexer.rs` stays as the seed that compiles it and as the
  reference it is tested against. The `seed-lexer` feature of `fusec` and `fuse` builds the Rust
  lexer in its place (`FUSE_LEXER=seed scripts/cargo_env.sh cargo ...`). `lexer::lex` is unchanged
  for callers and `lexer::lex_seed` is the Rust lexer. Starting a command that lexes costs about
  30–90 ms once per thread; the language server builds the lexer while answering `initialize`.
  The lexer's tables ignore `config.toml`, `FUSE_CONFIG` and environment overrides.
  The first lex compiles the lexer in about 12 ms (the JIT verifier is off in release builds and
  the compiler's own VM uses Cranelift's single-pass register allocator), and `Token` carries four
  fields instead of eight, so a 35.7 KB file lexes in about 29 ms.
- `text.len`, `text.byte_len`, `text.chars`, `text.slice`, and `list.len`.
- `text.to_int` and `text.to_float`: strict string-to-number conversion returning `Int?` / `Float?`
  (RFC 0017).
- `fs` capability with `fs.read`, `fs.write`, and the builtin `fs.error` type.
- `process.exit(code)`; diagnostic `FUSE_EXIT_CONTEXT`.
- LSP completion, signature help, and highlighting for the new namespaces; quick fix for
  `requires fs`.
- `examples/lexer_sketch.fuse`.
- `bootstrap/lexer/`: test driver and corpus for the FUSE lexer, with
  `scripts/bootstrap_lexer_check.sh`, a gate that proves it produces the same tokens and diagnostics
  as `lexer.rs` on AST, native and AOT (RFC 0017).

### Changed

- `list?[idx]` yields `null` when `idx` is out of range instead of raising a runtime error.

- Lists no longer copy on every read, call or index access, and `xs = xs + [e]` is amortized O(1)
  on the AST and native backends. Native memory use for list building is now linear. List semantics
  are unchanged. `scripts/list_scaling_gate.sh` enforces the budget in the release smoke suite.
- Maps are shared and copy-on-write on the AST backend (passing one or reading it from a field is O(1)), and `m[k] = v` is O(1) on the native backend (persistent map). Semantics are unchanged.
- `xs[i] = v` is O(1) on the native backend (persistent list; older versions keep their items). Semantics are unchanged.

### Fixed

- Debug (`dev` profile) builds optimize `fusec` and `fuse-rt` at `opt-level = 1`: a cold `check` of
  the reference service drops from about 780 ms to about 300 ms, because the FUSE lexer runs
  through those crates' runtime helpers. Release builds are unchanged.
- The native backend compiles a function whose body starts with a `while` loop (it failed with
  `callee compile failed`).
- The native backend returns a function's last statement value when the body has no `return`
  (`fn f(x: Int) -> Int:` with body `x + 1`, an `if`/`else` of values, a `match`), as the AST
  backend does; it used to return `()`.
- The native heap is now collected inside a running call, at loop back-edges and user-function
  calls, and not only when the call returns to Rust: a loop that allocates 3M small lists and
  strings peaked at 3.9 GB and now stays near 40 MB. The collector scans the native stack
  conservatively (x86-64 and aarch64; other platforms keep collecting at return only).
- `fuse fmt` no longer edits the inside of `"""` strings: it used to rewrite SQL `''` to `""`,
  trim trailing spaces, collapse blank lines, and change tabs there. It also leaves `''` next to a
  `"` alone, so a second run changes nothing.
- A list held in a record field no longer makes appends quadratic (F10, RFC 0017 section 8):
  `st = St(toks=st.toks + [e])` and `st.toks = st.toks + [e]` are amortized O(1) on both backends
  (8,000 appends: 7.3 s to 0.04 s on AST, 0.2 s to 0.03 s on native; 200,000 appends take under a
  second). AST lists are now views over a shared append-only buffer, as native lists already were,
  and a struct literal skips list elements it has already validated. Native field assignment no
  longer converts the whole struct. Semantics are unchanged.
- Native struct literals no longer re-check a whole list of `Id`, `Email` or range/regex-refined
  elements each time: those element types are now validated in place and skip the prefix already
  checked, so appending to a `List<Id>` held in a record is linear again (20,000 appends: over 15 s
  to under 1 s). Lists whose elements need the full check (`predicate(...)` refinements, `Bytes`,
  `Html`, `Result`) convert and validate only the elements added since the last check. Accepted
  values and errors are unchanged.
- Native refinement errors name the predicate as written (`predicate is_slug rejected value`), as
  the AST backend does, instead of the internal `m1::is_slug`.
- Native `match` on `None` / `Some` no longer fails with `match on non-enum` in a program that
  declares a user variant of that name; the value decides, as on the AST backend.

- Native backend: `+`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `-`, `*`, `and`, `or`, `!` and conditions
  on Ints, Bools and plain strings of statically unknown type are evaluated without converting the
  operands to `Value`s, and struct literals allocate their field map once. A FUSE lexer run over a
  35.7 KB file dropped from 68 ms to 38 ms. Results, overflow wrapping and error messages are
  unchanged.
- `fusec --run file -- --flag` now loads `config` declarations before calling `main` on the AST
  backend (it failed with "unknown config" while native worked).
- Native backend: building a struct literal validates list, map and optional fields in place
  instead of converting them to `Value` first (a 12,657-element list field cost 127 ms).
- Reading one entry of a map (`m[k]`, `m?[k]`) no longer copies the whole map, on the AST and
  native backends: 35,000 reads of a 63-entry map take 53 ms (was 800 ms) on AST and 5 ms (was
  384 ms) on native. `scripts/list_scaling_gate.sh` now covers it.
- `fuse check` and `fuse build` accept `List<T> + List<T>`, which `fuse run` already executed.
- Native backend: `break` and `continue` inside a `match` arm or `if` branch in a loop no longer
  fail to compile.
- Native backend: functions returning a result type now yield `Ok`/`Err` values to the calling
  function, so a `?!` failure can be matched by the caller instead of ending the program.
- Native backend: a user-declared or imported function now wins over a builtin of the same name,
  as in the AST backend.
- Native backend: arithmetic, ordering comparisons, `!`, `and`/`or`, and conditions no longer fail
  to compile when an operand is a list element or a struct field.
- `fuse check` and `fuse build` accept `?[` on a list or map that is not optional.
- `and` and `or` short-circuit on both backends; the right operand is no longer evaluated when the
  left operand decides the result (`i < n and xs[i] > 0` no longer indexes out of range).
- AST backend: `match` arms for a user enum variant named `None` or `Some` match that variant
  instead of the builtin option patterns.
- `fuse check` resolves enum variants reached through a module alias (`clock.Zone.Local`).
- Native backend: a bare variant pattern of an imported enum matches that variant instead of
  binding a new variable.
- AST backend: type field defaults evaluate in the module that declares the type, so a default may
  call functions of that module.
- `Int` arithmetic is defined and identical on both backends: `+`, `-`, `*` and unary `-` wrap on
  overflow (the AST backend panicked in debug builds), `i64::MIN / -1` wraps, and `/` or `%` by
  zero is the runtime error `integer division by zero` instead of a process crash (AST panic,
  native CPU trap).

## [1.3.0] - 2026-12-15

### Added

- `form T` route clause: binds `application/x-www-form-urlencoded` request bodies to a declared
  type, with the same boundary validation as `body` and the corresponding OpenAPI `requestBody`.
  Other content types return `400 form_content_type_mismatch`.
  - diagnostics: `FUSE_FORM_UNSUPPORTED_TYPE`, `FUSE_FORM_BODY_CONFLICT`
- `std:htmx` stdlib module: `HX-*` request inspection and response directive functions.
  - diagnostic: `FUSE_HTMX_WRONG_CONTEXT`
- `@no_openapi` route annotation: excludes a route from OpenAPI output and the built-in UI.
  - diagnostics: `FUSE_ANNOTATION_WRONG_CONTEXT`, `FUSE_ANNOTATION_NO_ARGS`
- LSP support for the v1.3 surfaces, including `form` type completion and hover, `Htmx.*` and
  `hx_*` attribute completion, and a quick fix for `form`/`body` conflicts.
- `guides/htmx.md` and the `examples/notes-htmx/` reference application.
- `fuse version`, `fuse --version`, and `fuse -V` print the CLI version.

### Security

- HTML rendering now escapes text nodes and attribute values. Earlier releases wrote them verbatim,
  so user input rendered through `html.text(...)` or an attribute could inject markup and scripts.

### Fixed

- Imported components now run. Calls by name or as `Module.Component` accept attributes, children,
  and slot fills; previously most such calls passed `check` and failed at runtime.
- Component slots now work on the native backend (previously `unknown identifier slot`).
- Non-`String` slot types, such as `Html`, now type-check.
- Type mismatches are now reported for slots that have a default (`FUSE_SLOT_TYPE_MISMATCH`).
- `fuse openapi` describes `Html` route responses as `text/html` instead of `application/json`.
- `fuse run` on the native backend no longer runs a cached build of a different entry file. Passing
  a file inside a package, or running after `fuse build <file>`, could execute the wrong program.
- Generic components (`component Name<T>`) now run.
- Generic functions and components now run when type arguments are inferred, and when the type
  arguments are declared in a different module than the generic.
- Interface method calls on a component's parameters and slots now run.
- Generic `impl` methods (`fn name<T>` inside an `impl` block) now run.
- `check` now reports errors inside the arguments of builtin calls such as `print(...)`.
- Member access on a map now works on the native backend, matching the AST backend.
- `fuse build --aot` / `--release` link again with Cargo releases that place libraries under
  `target/<profile>/build/` instead of `target/<profile>/deps/`.

### Migration

- If a program passed markup or HTML entities to `html.text(...)`, a bare HTML-block string, or an
  attribute value, it now renders literally. Use `html.raw(...)` for trusted markup.
- A wrong-typed value passed to a slot that has a default now fails `check`.
- Type errors inside builtin call arguments, previously ignored, now fail `check`.

## [1.2.0] - 2026-03-29

### Added

- Query-builder joins:
  - `.join(table, left_col, right_col)` for `INNER JOIN`
  - `.left_join(table, left_col, right_col)` for `LEFT JOIN`
  - diagnostics: `FUSE_JOIN_TYPE_MISMATCH`, `FUSE_JOIN_UNKNOWN_COLUMN`,
    `FUSE_JOIN_UNSUPPORTED_TYPE`
- Typed aggregation depth:
  - `.group_by([fields]).count()`
  - `.group_by([fields]).count_into<T>()` for typed grouped-count projection
  - `.sum(field)` and `.avg(field)` with numeric-column validation
  - diagnostic: `FUSE_AGG_TYPE_MISMATCH`
- `@raw_query("justification")` annotation for `db.exec()` / `db.query()` call sites, with
  warnings `FUSE_RAW_QUERY_UNANNOTATED`, `FUSE_RAW_QUERY_NO_JUSTIFICATION`, and
  `FUSE_RAW_QUERY_AVOIDABLE`
- Component boundary contracts:
  - typed slot declarations and slot fills
  - component capability propagation across module boundaries
  - context validation for component calls
  - diagnostics: `FUSE_COMPONENT_CAPABILITY_MISSING`, `FUSE_SLOT_MISSING`,
    `FUSE_SLOT_UNKNOWN`, `FUSE_SLOT_TYPE_MISMATCH`, `FUSE_COMPONENT_WRONG_CONTEXT`
- LSP support for the v1.2 surfaces, including join-condition completion, slot completion and
  navigation, and quick fixes for missing `@raw_query` annotations and missing slot fills.

### Migration

- No language/runtime migration is required from `1.1.0` to `1.2.0`.
- Unannotated `db.exec()` / `db.query()` remain valid in `1.2.0`, but they now emit
  `FUSE_RAW_QUERY_UNANNOTATED`. Add `@raw_query("justification")` where raw SQL remains
  necessary, or migrate to the typed query builder.

## [1.1.0] - 2026-03-25

### Added

- Interface contracts: top-level `interface` declarations and `impl Interface for Type` blocks.
  - `interface` names are exportable/importable like `type` and `enum`.
  - `Self` is valid inside interface member signatures and impl member signatures/bodies.
  - Instance members receive an implicit immutable `self`; associated members do not.
  - Compile-time diagnostics: `FUSE_IMPL_DUPLICATE`, `FUSE_IMPL_INCOMPLETE`,
    `FUSE_IMPL_SIGNATURE_MISMATCH`, `FUSE_IMPL_ORPHAN`, `FUSE_INTERFACE_NOT_A_TYPE`,
    `FUSE_INTERFACE_DYNAMIC_USE`.
- Generic callables: type parameters on `fn`, interface members, impl methods, and `component`.
  - Trailing `where` clauses constraining type parameters to a single interface (`where T: I`).
  - Explicit call-site type arguments: `decode<User>(text)`.
  - Type inference from value argument types and receiver type; return-type context is not used.
  - Frontend monomorphization pass emits one concrete copy per unique `(callable, type-args)` call site before interpreter/native lowering.
  - Constrained member resolution for instance and associated calls through type-parameter receivers.
  - Generic interface members and generic impl methods with full signature-match enforcement.
  - Typed `component` declarations: `component Button<T>(item: T) where T: Renderable:`.
  - `where` is contextual-only; existing `.where(...)` query-builder calls are unaffected.
  - Compile-time diagnostics: `FUSE_GENERIC_DUPLICATE_TYPE_PARAM`, `FUSE_GENERIC_CALL_TYPE_ARG`,
    `FUSE_GENERIC_INFERENCE`, `FUSE_WHERE_UNKNOWN_INTERFACE`, `FUSE_WHERE_MULTI_CONSTRAINT`.
- LSP support for interface contracts and generics:
  - Go-to-definition from `impl Interface for Type` to the `interface` declaration.
  - Workspace symbols listing interfaces alongside types and enums.
  - Completion inside impl bodies for missing interface member stubs.
  - Code action to generate an impl skeleton for a selected interface/type pair.
  - Signature help showing type params and trailing `where`.
  - Hover on constrained type params and constrained member calls.
  - Completion for in-scope type params inside generic bodies.
  - Impl stub and skeleton code actions that render generic interface members correctly.

### Migration

- No language/runtime migration is required from `1.0.0` to `1.1.0`.
- `interface` and `impl` were already reserved keywords as of `1.0.0`; identifier-position misuse
  was already diagnosed as `FUSE_RESERVED_KEYWORD`.
- `where` is contextual-only and is not a globally reserved keyword; existing `.where(...)` call
  sites are unaffected.

## [1.0.0] - 2026-03-22

### Changed

- FUSE `1.0.0` freezes the additive `0.9.x` language, runtime, and tooling contract as the
  stable `1.x` line.
- OpenAPI generation and the built-in docs UI contract are now documented consistently across the
  README, reference guide, runtime spec, and reference service example.
- Release docs and versioning policy now use `1.0.0` as the release target and document the
  `1.x` non-breaking compatibility guarantee.

### Migration

- No language or runtime migration is required from `0.9.x` to `1.0.0`.
- See `guides/migrations/0.9-to-1.0.md` for the major-version rollout notes.

## [0.9.10] - 2026-03-21

### Added

- Username field support in the reference service registration and login flow; `RegisterInput`
  now requires `username` alongside `email` and `password`, and session tokens include it.
- Semantic token highlighting test for string interpolation spans (`lsp_contracts`).

### Fixed

- `aot.rs`: `find_repo_root` now falls back to the process working directory when the AOT
  runner source is emitted to a temp directory outside the repo tree, resolving `aot_parity_lock`
  failures in local and CI environments.
- `scripts/use_case_bench.sh`: benchmark registration payload updated to include the `username`
  field required by the current reference service schema.

### Changed

- Guide docs under `guides/` are now hand-maintained. `scripts/generate_guide_docs.sh` has been
  removed; all guide content is updated directly in the same PR as the language or runtime change.
- README updated to reference detailed spec/runtime sections for HTTP observability, client API,
  CLI diagnostics, and environment variables rather than duplicating that content inline.

### Migration

- No language or runtime migration is required from `0.9.9` to `0.9.10`.
- See `guides/migrations/0.9-to-1.0.md` for guidance when upgrading from the `0.9.x` line
  to `1.0.0`.

## [0.9.9] - 2026-03-08

### Changed

- Dependency graph cycle diagnostics are now part of the machine-readable contract via `FUSE_DEP_CYCLE`.
- Derived-type loader failures now use stable `FUSE_TYPE_DERIVE_*` codes.
- Duplicate exported-symbol loader failures now use `FUSE_SYMBOL_DUPLICATE`.
- Runtime execution envelopes classify common failures under stable `runtime_*` codes instead of
  collapsing everything to generic `runtime_error`.
- Config/env decode failures classify under `runtime_config_decode`; direct AOT fatal envelopes
  cover matching config/operator runtime message taxonomy.
- Wrapper-side JSON `cli_message` failures now carry stable codes for common command/backend/
  manifest/subcommand/file/dev failure classes.
- Module-alias receiver hover now shows the imported module target and its exported symbols
  instead of only the local binding stub.
- Module-alias receiver `references` and `rename`/`prepareRename` now track the local module
  binding and its use sites.
- Cross-module `rename` now rewrites named-import bindings in dependent modules in addition to
  the definition and call sites.
- `workspace/symbol` exact-match queries on imported module aliases now rank ahead of substring
  competitors.
- Raw `lsp_ux` JSON-RPC smoke now covers alias-heavy `definition`, `hover`, `references`,
  `prepareRename`, `rename`, `completion`, `workspace/symbol`, `signatureHelp`, code actions,
  and formatting.
- The `examples/reference-service/` README now uses explicit `--manifest-path` for all command
  examples, lists both like and unlike API/UI routes, and documents the checked-in OpenAPI
  artifact location.
- Checked-in `examples/reference-service/build/openapi.json` refreshed to include unlike/delete
  operations that were missing from the previous generation.
- `examples/README.md` corrected to describe the reference-service as a server-rendered HTMX UI
  flow instead of stale client-side JS wording.
- `ops/BENCHMARKS.md` and `scripts/use_case_bench.sh` print labels updated to the actual
  session-scoped note routes exercised by the benchmark harness.
- `README.md` transaction section extended to include the module-level capability guardrail:
  the containing module must not declare non-`db` capabilities.

### Fixed

- Module-alias receiver `definition` now navigates to the imported module file instead of
  bouncing back to the local import binding.
- Alias-routed `textDocument/signatureHelp` now returns correct parameter/active-parameter
  metadata for both direct calls and module-alias member calls.

### Migration

- No language/runtime migration is required from `0.9.8` to `0.9.9`.

## [0.9.8] - 2026-03-07

### Added

- Validated outbound HTTPS support for `http.request`, `http.get`, and `http.post` across AST and
  native execution.
- Explicit outbound transport diagnostics for TLS validation failures (`tls_error`) and
  phase-specific timeout failures (`timeout`).
- Structured outbound observability emission through `http.client.request` request logs and
  stderr metrics hooks.
- New HTTPS client example: `examples/http_client_https.fuse`.

### Changed

- The outbound HTTP client now accepts both `http://` and `https://` URLs while keeping the
  existing request/response shapes and manual redirect posture.
- Runtime-owned request headers remain reserved (`host`, `connection`, `content-length`) and are
  now explicitly regression-covered across AST/native backends.
- README/spec/reference/LSP help text now describe the production outbound HTTP contract,
  including HTTPS support and outbound observability.

### Migration

- No language/runtime migration is required from `0.9.7` to `0.9.8`.
- Existing `http.*` call sites continue to use the same signatures; HTTPS support is additive.

## [0.9.7] - 2026-03-07

### Added

- Checked static asset imports for Markdown and JSON files:
  - `import Docs from "./README.md"` binds raw UTF-8 contents as `String`
  - `import SeedData from "./seed.json"` binds a decoded runtime value
- Asset import resolution now supports relative, `root:`, and `dep:` paths using the same package
  resolution rules as module imports.
- Loader diagnostics for asset-specific failures:
  - missing asset file
  - unreadable asset file
  - invalid UTF-8 asset contents
  - invalid JSON syntax
  - unsupported explicit import extensions
  - unsupported asset import forms (`named` / `alias` imports)
- LSP support for asset imports:
  - definition/navigation on imported asset paths
  - incremental relinking when imported asset files change
  - asset-file diagnostics surfaced through the workspace graph
- New examples for static asset imports:
  - `examples/markdown_import.fuse`
  - `examples/json_import.fuse`

### Changed

- Import path classification now treats explicit `.md` and `.json` targets as value imports rather
  than FUSE modules.
- Asset imports are intentionally restricted to single-binding form only:
  `import Name from "path.ext"`.
- Guide/spec/reference docs now describe asset import semantics and distinguish them from
  `asset(path)` URL lookup and `svg.inline(path)` HTML loading.

### Migration

- No language/runtime migration is required from `0.9.6` to `0.9.7`.
- To import checked repository assets, use only `import Name from "path.ext"` with `.md` or `.json`.

## [0.9.6] - 2026-03-07

### Added

- Outbound HTTP client builtins across AST/native parity:
  - `http.request(method, url, body?, headers?, timeout_ms?)`
  - `http.get(url, headers?, timeout_ms?)`
  - `http.post(url, body, headers?, timeout_ms?)`
- New typed HTTP client result surfaces:
  - `http.response` with `method`, `url`, `status`, `headers`, and `body`
  - `http.error` with `code`, `message`, `method`, `url`, optional `status`, `headers`, and optional `body`
- Parser/LSP support for `http.get(...)` / `http.post(...)` member calls and signature/completion help.

### Changed

- `requires network` now also gates outbound `http.*` client calls in semantic analysis.
- `0.9.6` intentionally limits the first HTTP client surface to `http://` URLs; `https://...`
  fails fast with `unsupported_scheme`.
- Non-`2xx` HTTP client responses now resolve to `Err(http.error)` with `code = "http_status"`
  instead of returning successful response values.
- Guide/spec/runtime docs now describe the HTTP client API and its capability/runtime contract.

### Migration

- Add `requires network` to any module that now uses `http.request`, `http.get`, or `http.post`.
- Handle outbound results explicitly as `http.response!http.error`; non-`2xx` statuses no longer
  count as successful responses.

## [0.9.5] - 2026-03-07

### Added

- Machine-readable typed query compiler diagnostics:
  - `FUSE_TYPED_QUERY_CALL`
  - `FUSE_TYPED_QUERY_TYPE_ARG`
  - `FUSE_TYPED_QUERY_SELECT`
  - `FUSE_TYPED_QUERY_FIELD_MISMATCH`

### Changed

- Typed query mismatch diagnostics now distinguish missing/malformed `select([...])` usage,
  invalid result type arguments, and field mismatches with explicit missing/unexpected field detail.
- `examples/db_query_builder.fuse` and `examples/reference-service/` now favor typed query
  projection structs on query-builder reads while preserving existing runtime behavior.
- Guide/spec docs now include practical component `attrs`/`children` usage guidance and
  boundary-safe UI composition conventions.
- Reference-service Docker defaults now target `v0.9.5` tags.

### Migration

- No language/runtime migration is required from `0.9.4` to `0.9.5`.
- JSON diagnostic consumers can now match typed-query compiler failures via the
  `FUSE_TYPED_QUERY_*` codes.

## [0.9.4] - 2026-03-07

### Added

- Release integrity automation for publishable bundles:
  - deterministic SPDX JSON SBOM generation for CLI, AOT, and VSIX artifacts
  - tagged-release provenance manifests with commit/ref/tag/workflow/run identity fields
  - keyless `cosign` signatures for `SHA256SUMS` and tagged release provenance
  - `scripts/verify_release_integrity.sh` for end-to-end release bundle validation
  - `scripts/release_integrity_regression.sh` for fixture-based integrity regression coverage

### Changed

- `.github/workflows/release-artifacts.yml` now aggregates integrity sidecars, verifies signed
  checksum/SBOM bundles in dry-run mode, and re-validates published release downloads after upload.
- `release-artifacts.json` now records integrity sidecars when they are present in `dist/`.
- Release docs and generated release notes now include downloader verification commands for signed
  checksum manifests and release provenance assets.
- Reference-service Docker defaults now target `v0.9.4` tags.

### Migration

- No language/runtime migration is required from `0.9.3` to `0.9.4`.
- Release operators should publish and retain `*.spdx.json`, `SHA256SUMS.sig`,
  `SHA256SUMS.pem`, and tagged `release-provenance.{json,sig,pem}` assets alongside the existing
  platform archives.

## [0.9.3] - 2026-03-07

### Added

- Dependency workflow hardening for publishable multi-package repositories:
  - `fuse deps lock` to refresh `fuse.lock`
  - `fuse deps lock --check` for deterministic CI drift detection
  - `fuse deps publish-check` for workspace publish-readiness validation
- Frozen lockfile enforcement for `fuse check|run|build|test` with structured
  `FUSE_LOCK_FROZEN` / `FUSE_LOCK_OUT_OF_DATE` diagnostics and remediation hints.
- `fuse clean --cache` to prune accumulated `.fuse-cache` directories without touching
  `.fuse/build`.

### Changed

- Release preflight can now opt into workspace publish-readiness checks with
  `--workspace-publish-checks`.
- `scripts/release_preflight.sh` and `scripts/release_smoke.sh` can now optionally clear
  `.fuse-cache` before running via `--clear-fuse-cache`.
- Tooling/docs now distinguish build artifact cleanup (`fuse build --clean`) from reusable
  workspace/LSP cache cleanup (`fuse clean --cache`).

### Migration

- No language/runtime migration is required from `0.9.2` to `0.9.3`.

## [0.9.2] - 2026-03-05

### Added

- LSP quick fixes for missing capability declarations (`requires db|network|time|crypto`) with
  deterministic top-level rewrite ordering.
- LSP quick fixes for HTML attribute migration diagnostics:
  - `FUSE_HTML_ATTR_MAP`: rewrites supported map-literal attrs to named attrs.
  - `FUSE_HTML_ATTR_COMMA`: removes commas between HTML attrs.

### Changed

- `textDocument/signatureHelp` relevance in noisy/nested call chains:
  - stronger target selection tie-breaks
  - signature candidate ranking (`resolved` > nearby workspace defs > builtins).
- `workspace/symbol` query quality:
  - deterministic fuzzy ranking (exact/prefix/initials/substring/subsequence)
  - stable tie-ordering for equivalent match quality.
- LSP reliability coverage extended with symbol/code-action burst responsiveness checks.

### Migration

- No language/runtime migration is required from `0.9.1` to `0.9.2`.
- HTML attr migration diagnostics can now be auto-remediated via LSP quick fixes.

## [0.9.1] - 2026-03-05

### Added

- LSP completion ranking locality weighting for large dependency graphs:
  - directly imported workspace symbols now rank ahead of transitive external symbols
  - additional ranking fixtures for multi-module noise and imported-name collision cases
- Reference-service container workflow support:
  - Dockerfile and compose-based run/migrate flow
  - explicit environment variable parsing path for containerized usage
- Patch release planning docs for the active line (`0.9.2`-`0.9.5`).

### Changed

- Benchmark regression gate profile floors were refined for local WSL2 and GitHub-hosted CI to
  reduce host-noise false positives on compile-time metrics.
- Benchmark baseline metadata and README status wording were updated for the stabilized `0.9.x` line.
- Reference-service Docker defaults now target `v0.9.1` tags.

### Fixed

- `html_runtime` test temp-path generation now uses an atomic uniqueness suffix, preventing
  occasional filename collisions under parallel test execution.

### Migration

- No language/runtime migration is required from `0.9.0` to `0.9.1`.

## [0.9.0] - 2026-03-03

### Breaking

- HTML tag/component attribute shorthand is now canonicalized:
  - commas between HTML attrs are rejected
  - map-literal attrs in HTML call position are rejected
  - named attrs stay expression-valued (`div(class=name)`)

### Added

- Native backend performance and throughput upgrades:
  - route segment cache for HTTP matching (fewer per-request path splits)
  - GC allocation-count guard to skip full mark/sweep on non-allocating paths
  - JSON encoding fast paths (`encode_string` ASCII fast path, integer number formatting fast path)
  - tighter perf SLO/regression gates in release scripts and benchmark baselines
- Concurrency runtime throughput and observability upgrades:
  - lower-contention round-robin task scheduling
  - JIT/native `spawn` dispatch now executes asynchronously through task pool
  - runtime concurrency snapshot metrics surfaced in `--diagnostics json` and `FUSE_METRICS_HOOK=stderr`
  - `examples/spawn_bench.fuse` benchmark workload
- Multi-package workflow hardening:
  - shared manifest parser + transitive `dep:`/`root:` dependency expansion
  - cross-package cycle/unknown-dependency diagnostics with actionable hints
  - `fuse check --workspace` with per-package incremental cache correctness
  - LSP manifest-change invalidation + expanded dependency syntax coverage
- LSP scalability improvements for larger workspaces:
  - progressive focus-file indexing for diagnostics
  - persisted workspace index cache across restarts
  - latency SLO coverage for diagnostics/completion/workspace symbols (50-file fixture)
  - dedicated regression gate (`scripts/check_lsp_latency_slo.sh`) integrated into `scripts/lsp_suite.sh`
- Release automation simplification:
  - `scripts/bump_version.sh` for Cargo + VS Code version updates
  - `scripts/release_preflight.sh` for one-command pre-tag checks
  - `scripts/package_release.sh` as unified artifact packaging entry point
  - release workflow dry-run mode for packaging validation without publishing
- HTML DSL enhancements:
  - `component` declaration form with typed implicit `attrs`/`children` contract
  - compile-time `aria-*` attribute validation
  - machine-readable diagnostics for HTML attr migration errors:
  - `FUSE_HTML_ATTR_MAP`
  - `FUSE_HTML_ATTR_COMMA`
- DB layer boundary-model completion:
  - typed query result decoding (`query.all<T>()`, `query.one<T>()`)
  - `query.upsert(struct)` support
  - migration namespace key upgrade from `name` to `(package, name)` with backward-compatible bootstrap

### Changed

- Reference-service UI examples now use no-comma named HTML attrs and expression-valued attrs.
- Diagnostics JSON schema includes optional `code` for compiler diagnostics.
- `scripts/lsp_suite.sh` now runs the LSP latency SLO gate as part of the default suite.

### Migration

- Replace map-literal HTML attrs with named attrs and remove commas between HTML attrs.
- See `guides/migrations/0.8-to-0.9.md`.
- No additional language/runtime migration is required from `0.8.x` to `0.9.0`.

## [0.8.0] - 2026-03-02

### Added

- Runtime capability APIs are now implemented across AST/native:
  - `time.now`, `time.format`, `time.parse`, `time.sleep`
  - `crypto.hash`, `crypto.hmac`, `crypto.random_bytes`, `crypto.constant_time_eq`
- Native lowering support for previously unsupported call-target patterns:
  - index call targets
  - optional-index call targets
  - optional-member call targets
- Example coverage expanded for key language/runtime features:
  - `transaction_demo.fuse`
  - `capability_demo.fuse`
  - `test_demo.fuse`
  - `strict_arch_demo/`
  - `refinement_demo.fuse`
  - `json_codec.fuse`
  - `time_crypto.fuse`
  - `dep_import/`
- DB and config ergonomics improvements:
  - `db.from(...).insert(struct)`
  - `db.from(...).update(column, value).where(...)`
  - `db.from(...).delete().where(...)`
  - query-builder `.count()`
  - config env override support for user-defined struct/enum values
  - config env-name mismatch hints (`APP_DBURL` -> `APP_DB_URL`)
- Developer workflow improvements:
  - incremental `fuse check` cache mode
  - `fuse dev` compile-error overlay via reload websocket
  - `fuse test --filter <pattern>`
  - deterministic AOT build progress stages in `fuse build`
  - `--diagnostics json` structured diagnostic output mode

### Changed

- LSP server implementation was modularized from a monolith into focused handler/state modules;
  dispatch entrypoint surface remains behaviorally equivalent.
- `fuse` CLI internals were split into focused modules (`args`, `manifest`, `run/dev/build`, `deps`, `aot`, `cache`, `output`) with no contract changes.
- Test harnesses now share centralized HTTP/runtime helper logic to reduce duplication and increase parity-test stability.
- `project_cli` integration tests were split into feature-domain files while preserving test names and assertions.
- Documentation delivery moved to a GitHub-first guide surface:
  - `guides/` now contains generated `reference.md`, `onboarding.md`, and `boundary-contracts.md`
  - `docs/` site package was removed

### Migration

- No language source migration is required from `0.7.x` to `0.8.0`.
- Repository consumers linking to docs-site paths should switch to `guides/` paths.

## [0.7.0] - 2026-02-28

### Added

- AOT runtime contract guarantees were formalized and test-backed:
  - explicit startup order guarantees
  - deterministic config precedence and startup determinism checks
  - stable AOT exit-code and fatal-envelope invariants
  - explicit runtime sealing guarantees (no dynamic backend fallback / runtime compilation)
- Production ergonomics were expanded:
  - canonical `/health` production pattern
  - stable startup log line format contract
  - deterministic graceful shutdown semantics for `SIGTERM`/`SIGINT`
  - explicit runtime plugin system non-goal
- Deployment surface was formalized:
  - single-page deployment guide (`ops/DEPLOY.md`) for VM/Docker/systemd/Kubernetes
  - canonical minimal production Dockerfile (`ops/docker/AOT_MINIMAL.Dockerfile`)
  - release-artifact container image packaging script and workflow wiring
- AST/native/AOT parity gates were tightened:
  - explicit observable-equivalence matrix gate
  - dedicated panic taxonomy parity gate (`exit=101`, `class=panic`)

### Changed

- `scripts/authority_parity.sh` now includes AST/native/AOT parity-lock and AOT panic-taxonomy checks.
- Benchmark regression gate now applies a local WSL2 profile floor for known loopback-latency metrics
  while preserving default/CI thresholds.
- Governance/release tracking docs were refreshed for the finalized AOT hardening scope.

### Migration

- No language source migration is required from `0.6.x` to `0.7.0`.

## [0.6.0] - 2026-02-28

### Breaking

- **Module capability enforcement is now compile-time strict.**
  Calls that require capabilities (`db`, `network`, `time`, `crypto`) now fail to compile unless
  the module declares matching top-level `requires ...` entries; cross-module capability leakage is rejected.
- **Typed error domains are now required on fallible boundaries.**
  Bare `T!` signatures are rejected; `Option ?!` without an explicit error value is rejected.
- **Structured concurrency is compiler-enforced.**
  Detached `spawn` expressions are rejected; spawned task bindings must be awaited before scope exit
  and cannot be reassigned prior to `await`.
- **`transaction:` introduces constrained execution semantics.**
  Transaction blocks reject `spawn`, `await`, early `return`, and loop control jumps;
  non-`db` capability usage inside transaction scope is rejected.

### Added

- Strict architecture compile mode:
  - `--strict-architecture` enforces capability purity
  - cross-layer import-cycle rejection
  - error-domain isolation
- HTTP request/response primitives:
  - `request.header(name)` / `request.cookie(name)`
  - `response.header(name, value)` / `response.cookie(name, value)` / `response.delete_cookie(name)`
- Deterministic transaction runtime behavior:
  - `BEGIN` on transaction entry
  - `COMMIT` on success
  - `ROLLBACK` on failure

### Changed

- Reference service migrated to deterministic architecture patterns:
  - explicit capability declarations and strict-architecture compliance
  - explicit request context flow across API/UI boundaries
  - DB flows wrapped in `transaction:` blocks
  - HTMX UI session persistence moved to HTTP-only `sid` cookie handling
- LSP builtin metadata/completion/signature coverage updated for new request/response primitives.
- Runtime/sema test suites expanded for capability/error/transaction/HTTP primitive contracts.

### Migration

- Add required module-level `requires ...` declarations for capability-gated operations and imports.
- Update fallible return signatures to explicit domains (`T!Domain`, chained where needed).
- Ensure every spawned task is bound and awaited in lexical scope.
- Wrap DB transactional write/read-modify-write flows in `transaction:` and remove disallowed control flow from those blocks.

## [0.5.0] - 2026-02-26

### Breaking

- **VM backend removed** (RFC 0007). The `--backend vm` CLI flag is no longer accepted.
  Users should remove `--backend vm` from scripts/CI; the default backend is already Native.
  Migration: drop `--backend vm` or replace with `--backend native`.
- `program.ir` cache artifact is no longer written by `fuse build`. Only `program.native`
  and `program.meta` are produced.

### Added

- Reference service with CRUD operations, user authentication, note visibility/public
  access, and like functionality.
- Native spawn task implementation (`run_native_spawn_task`). Spawned async tasks now
  execute entirely on the native backend instead of falling back to the VM.
- Note card UI enhancements with checkbox-based edit and visibility actions.

### Changed

- Default backend is Native for all execution paths (was already changed in 0.4.x, now
  the VM fallback is fully removed).
- JIT error handling improvements for native backend.
- Backend rendering improvements for empty strings.
- IR lowering error messages updated from "not supported in VM yet" to
  "not supported in IR yet".
- Documentation, governance, specs, scripts, and issue templates updated to reflect
  two-backend model (AST/native). CHANGELOG historical entries preserved.
- `release_smoke.sh` reduced from 24 to 23 steps (VM smoke step removed).
- `use_case_bench.sh` CLI workload metrics now use `--backend native`.
- Documentation package manifest backend changed from `vm` to `native`.
- Parity tests compare AST vs Native only (VM removed from matrix).
- RFC 0007 status updated to Implemented.

### Removed

- `crates/fusec/src/vm/` module (~3,000 LoC).
- `Backend::Vm` / `RunBackend::Vm` enum variants.
- `run_vm_ir`, `try_load_ir` functions from CLI runner.
- `program.ir` serialization from `write_compiled_artifacts`.
- VM benchmark comparisons from `native_bench_smoke` tests.

### Migration

- Remove `--backend vm` from any CLI invocations or scripts.
- Rebuild cached artifacts (`fuse build --clean`). `program.ir` is no longer produced.
- No language source migration is required from `0.4.x` to `0.5.0`.

## [0.4.0] - 2026-02-22

### Added

- AOT production backend release surface and contract hardening:
  - `fuse build --aot` and `fuse build --aot --release` promoted as production build path
  - embedded AOT build metadata surfaced via `FUSE_AOT_BUILD_INFO=1`
  - startup operability trace via `FUSE_AOT_STARTUP_TRACE=1`
  - stable fatal envelope fields including `class`, `pid`, and build metadata
- AOT artifact packaging and verification coverage:
  - AOT archive packaging script: `scripts/package_aot_artifact.sh`
  - AOT archive verifier: `scripts/verify_aot_artifact.sh`
  - release packaging regression coverage for CLI/VSIX/AOT payload contracts
- AOT performance and reliability gates:
  - benchmark harness: `scripts/aot_perf_bench.sh`
  - SLO gate: `scripts/check_aot_perf_slo.sh`
  - reliability/release pipelines now include AOT perf gate coverage and artifact uploads
- Rollback/operability release guidance:
  - production rollback playbook: `ops/AOT_ROLLBACK_PLAYBOOK.md`
  - updated release/runtime docs for AOT production posture

### Changed

- Release artifact matrix policy now targets:
  - `linux-x64`
  - `macos-arm64`
  - `windows-x64`
- `scripts/release_smoke.sh` now enforces AOT startup/throughput perf collection and SLO checks.
- `scripts/reliability_repeat.sh` now includes repeated AOT perf SLO validation.
- Packaging/verification now validates AOT `mode` and `profile` metadata fields.
- `README.md`, `spec/runtime.md`, `governance/scope.md`, and `ops/RELEASE.md` now reflect AOT-as-production and rollback expectations.

### Migration

- No language source migration is required from `0.3.x` to `0.4.0`.
- Deployment posture changes:
  - use AOT artifacts as primary production binaries
  - keep CLI artifacts available as rollback fallback per `ops/AOT_ROLLBACK_PLAYBOOK.md`

## [0.3.2] - 2026-02-22

### Added

- Native parity/reliability coverage additions:
  - spawn error propagation parity checks
  - DB query-builder parity checks across AST/VM/native
  - runtime `log(...)` parity checks (text and JSON forms)
  - hardened first-run HTTP parity retry behavior for `parity_http_users_post_ok`
- Multi-file LSP quality coverage additions:
  - mixed `root:`/`dep:` rename/prepare-rename/definition/references coverage
  - incremental dependency rewire/import-shape coverage
  - larger-workspace diagnostics/navigation/references performance budget checks
- Dependency workflow contract hardening:
  - transitive conflict diagnostics include both conflicting specs and origin manifests
  - explicit invalid source/spec diagnostics for dependency entries
  - machine-readable dependency/lockfile diagnostics (`[FUSE_DEP_*]`, `[FUSE_LOCK_*]`)
  - lockfile remediation diagnostics (`unsupported version`, stale lock path guidance)
  - CLI regression coverage for lockfile stability, manifest syntax variants, and cache invalidation
  - CLI regression coverage for Windows-style dependency path separators and diagnostic code assertions
- Release artifact/distribution tooling:
  - CLI bundle packaging script: `scripts/package_cli_artifacts.sh`
  - CLI bundle integrity checker: `scripts/verify_cli_artifact.sh`
  - packaging verifier regression harness: `scripts/packaging_verifier_regression.sh`
  - release checksum/metadata generator: `scripts/generate_release_checksums.sh`
  - cross-platform release artifact workflow: `.github/workflows/release-artifacts.yml`

### Changed

- `scripts/build_dist.sh` now handles Windows `.exe` output names.
- `scripts/verify_vscode_vsix.sh` now ensures `tmp/` exists before temp-file creation.
- `scripts/release_smoke.sh` now includes:
  - host CLI artifact packaging + verification
  - packaging verifier regression checks
  - release checksum metadata generation
  - one retry for benchmark regression check to filter transient host jitter.
- Dependency path resolution now normalizes Windows-style `\` separators for path dependencies on non-Windows hosts.
- Lockfile mismatch diagnostics now include explicit remediation hints (`delete fuse.lock` or `fuse build --clean`).
- Distribution docs now define canonical artifact names:
  - `dist/fuse-cli-<platform>.tar.gz|.zip`
  - `dist/fuse-vscode-<platform>.vsix`
  - `dist/SHA256SUMS`
  - `dist/release-artifacts.json`
- VS Code packaging/release docs now include `.exe` handling and checksum publication guidance.

### Migration

- No source-breaking migration is required from `0.2.x` to `0.3.2`.

## [0.2.0] - 2026-02-22

### Breaking

- Task helper builtins removed: `task.id`, `task.done`, `task.cancel`.
- Concurrency semantics changed: `spawn` now executes on a worker pool (no eager completion model).
- `spawn` blocks now reject:
  - `box` capture/use
  - runtime side-effect builtins (`db.*`, `serve`, `print`, `log`, `env`, `asset`, `svg.inline`)
  - mutation of captured outer state
- Build cache metadata format bumped to `program.meta` v3 (content-hash validation).
- VS Code package artifact switched from `.tgz` payload to installable `.vsix`.

### Added

- Shared task scheduler module used by AST/VM/native spawn execution paths.
- Hash-based cache validation for module graph sources, `fuse.toml`, and `fuse.lock`.
- Cached `fuse run` fast-path now supports CLI program args after `--`.
- VSIX integrity verification script: `scripts/verify_vscode_vsix.sh`.
- Benchmark regression gate script: `scripts/check_use_case_bench_regression.sh`.
- Migration guide: `guides/migrations/0.1-to-0.2.md`.
- CLI `input(prompt: String = "") -> String` builtin across AST/VM/native backends.
- CLI output color policy: `--color auto|always|never` (respects `NO_COLOR`).

### Changed

- Release smoke gate now includes:
  - use-case benchmark collection
  - benchmark regression enforcement vs checked-in baseline
  - VSIX package build and validation
- Benchmark metrics now record millisecond values with sub-ms precision.
- Runtime `log(...)` text level tags now follow CLI color policy while JSON log lines remain plain.
- `fuse check|run|build|test` now emit consistent stderr step markers:
  - `[command] start`
  - `[command] ok|failed|validation failed`
- CLI diagnostics now use normalized `error:` / `warning:` prefixes.

### Migration

- See `guides/migrations/0.1-to-0.2.md` for required source/tooling updates.

## [0.1.0] - 2026-02-21

### Added

- Core language MVP: structs/enums/functions/config/service/app/import/test/migration.
- AST interpreter and VM backend with parity tests.
- Built-in runtime boundaries: config/env binding, JSON encode/decode, validation, HTTP routing.
- DB support with SQLite (`db.exec`, `db.query`, `db.one`) and migrations.
- Package tooling: `fuse.toml`, `fuse run/test/build`, dependency lockfile (`fuse.lock`).
- OpenAPI generation (`fusec --openapi`).
- LSP single-file support: diagnostics, formatting, go-to-definition, hover, rename, workspace symbols.
- Task runtime API: `task.id`, `task.done`, `task.cancel` (AST + VM).
- Semantic typing for task API and DB builtin methods (`db.exec/query/one`).
- Release smoke script and release checklist docs.
- Refinement constraints beyond ranges:
  - `regex("<pattern>")` support on string-like refined bases
  - `predicate(<fn_ident>)` support with signature checks (`fn(<base>) -> Bool`)
  - runtime parity tests across AST/VM/native plus parser/sema coverage
- Tagged JSON decode for `Result<T,E>` request bodies:
  - `{"type":"Ok","data":...}` and `{"type":"Err","data":...}`
  - OpenAPI request-body schema generation as tagged `oneOf`
- SQLite connection pooling and migration transaction pinning:
  - configurable pool size via `FUSE_DB_POOL_SIZE` with `App.dbPoolSize` fallback
  - pool-backed DB execution across AST/VM/native
  - explicit transaction-scoped migration execution (`BEGIN`/`COMMIT`/`ROLLBACK`) on one connection
  - dedicated pool config, concurrency, and migration integrity tests

### Changed

- Error namespace handling is standardized around `std.Error.*`.
- Syntax highlighting updated for qualified names/imports and task/runtime-era syntax.
- Runtime docs/specs now reflect implemented refinement constraints, tagged `Result` body decode,
  and pooled SQLite behavior.

### Notes

- Planned and partial items remain tracked in `governance/scope.md` and `spec/runtime.md`.
