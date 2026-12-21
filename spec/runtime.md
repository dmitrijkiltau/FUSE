# Runtime semantics (current implementation)

This document is the canonical source for runtime behavior in this repo.
It describes the AST interpreter and native backend path semantics.

Companion references:

- `fls.md` defines syntax and static-semantics guarantees.
- `../governance/scope.md` captures roadmap direction and non-goals.

## Document contract

- `Normative`: Yes.
- `Front door`: No. Start onboarding from `../README.md`.
- `Owned concerns`: backend runtime behavior, boundary binding (validation/JSON/config/CLI/HTTP),
  runtime error model, builtins, DB/migrations/tests execution, and concurrency semantics.
- `Conflict policy`: syntax/static semantics defer to `fls.md`; roadmap/planning defers to
  `../governance/scope.md`; release-operations policy defers to `../ops/AOT_RELEASE_CONTRACT.md`
  and `../ops/RELEASE.md`.
- `Exclusions`: grammar, AST shape, and parsing rules are owned by `fls.md`; project planning by
  `../governance/scope.md`.

Normative terms in this document:

- `must` / `must not` indicate required runtime behavior
- `may` indicates allowed implementation latitude that preserves observable behavior

---

## Backends

- **AST interpreter**: executes parsed AST directly.
- **Native**: uses a compiled native image (`program.native`) and IR-compatible runtime semantics,
  with a Cranelift JIT fast-path for direct function execution.

Most runtime behavior is shared across backends.

Semantic authority contract:

- parser + frontend canonicalization define language semantics
- canonical AST/lowered forms are the semantic program seen by all backends
- native is an execution strategy over that canonical program
- backend-specific reinterpretation of source syntax is considered a bug
- shared runtime semantics (call binding, decode/validate/JSON conversion) are centralized and consumed by AST/native paths

Canonical relationship:

```text
Source -> Parser -> AST -> Lowering passes -> Canonical program
                                           -> Native execution
```

Native backend note:

- If native compilation/execution fails for a function, the run fails (no automatic backend fallback).
- The native heap is collected when a call returns to Rust and, inside a running call, at loop
  back-edges and user-function calls once enough slots have been allocated since the last
  collection (at least 65,536, and at least the number of live slots). The mid-call collection
  scans the native stack conservatively, so it is unobservable; it is off for calls nested in
  host callbacks and on platforms other than x86-64 and aarch64, where memory is reclaimed only
  at return.
- `fuse build --release` emits a standalone native executable wrapper over compiled native artifacts.
  `fuse build --aot` also emits AOT output (debug profile).
  The wrapper embeds build metadata (`mode`, `profile`, `target`, `rustc`, `cli`, `runtime_cache`, `contract`),
  exposes it via `FUSE_AOT_BUILD_INFO=1`, supports startup tracing via `FUSE_AOT_STARTUP_TRACE=1`,
  and emits fatal envelopes as:
  `fatal: class=<runtime_fatal|panic> pid=<...> message=<...> <build-info>`.
  For `class=panic`, `message` starts with
  `panic_kind=<panic_static_str|panic_string|panic_non_string>`.
- AOT fallback is an operational decision (not automatic); incident fallback guidance is tracked in
  `../ops/AOT_ROLLBACK_PLAYBOOK.md`.

### AOT runtime contract (`v0.7.0` baseline)

This section freezes runtime guarantees for binaries emitted by
`fuse build --release` and `fuse build --aot`.

Startup order guarantees:

1. If `FUSE_AOT_BUILD_INFO=1`, the binary must print exactly one build-info line to stdout and
   exit with code `0`.
2. In build-info mode, startup tracing and program execution must not run.
3. Otherwise, if `FUSE_AOT_STARTUP_TRACE=1`, the binary must emit one startup line on stderr
   before loading configs/types and before executing app logic.
   Startup line format is stable:
   `startup: pid=<pid> mode=<...> profile=<...> target=<...> rustc=<...> cli=<...> runtime_cache=<...> contract=<...>`.
4. Runtime then loads embedded type metadata, resolves config values, and executes the compiled app
   entrypoint.

Signal handling semantics:

- service runtime installs deterministic graceful handlers for `SIGINT` and `SIGTERM` on Unix.
- on signal, service loops stop accepting new requests and exit cleanly with status `0`.
- graceful signal shutdown is logged as:
  `shutdown: runtime=<ast|native> signal=<SIGINT|SIGTERM|unknown> handled_requests=<n>`.
- graceful signal shutdown is not emitted as a fatal envelope.

Shutdown and exit-code contract:

- success exit: `0`
- handled runtime failure (`class=runtime_fatal`): `1`
- process panic (`class=panic`): `101`
- AOT build/link failures are CLI build-time failures, not runtime exits from the produced binary.

Fatal envelope invariants:

- fatal lines must use:
  `fatal: class=<runtime_fatal|panic> pid=<...> message=<...> mode=<...> profile=<...> target=<...> rustc=<...> cli=<...> runtime_cache=<...> contract=<...>`
- `message` is single-line sanitized text (`\n`/`\r` escaped).
- `class=panic` messages must start with
  `panic_kind=<panic_static_str|panic_string|panic_non_string>`.

Observability consistency guarantees:

- HTTP request ID propagation and structured request logging semantics are identical to
  [Observability baseline](#observability-baseline).
- release AOT binaries may default request logging to structured mode when
  `FUSE_AOT_REQUEST_LOG_DEFAULT` is truthy and `FUSE_REQUEST_LOG` is unset.
- Startup trace and fatal envelopes must include the same build-info key set
  (`mode`, `profile`, `target`, `rustc`, `cli`, `runtime_cache`, `contract`).

Deterministic config resolution order in AOT binaries:

1. process environment variable override
2. config file (`FUSE_CONFIG`; default `config.toml` in process working directory)
3. config field default expression

AOT runtime does not implicitly load `.env`; only the invoking environment is observed.

Backend/runtime sealing guarantees:

- no dynamic backend fallback in AOT runtime
- no JIT compilation for app execution in AOT runtime
- no source-level runtime compilation in AOT binaries
- no runtime reinterpretation of source syntax by backend-specific fallback logic

### Function symbol resolution

Function symbols are module-scoped. Resolution rules (unqualified, qualified, duplicate names)
are defined in [Imports and modules](fls.md#imports-and-modules-current).

### Interface contracts

- `interface` declarations have no runtime representation.
- `impl` declarations do not create runtime objects or dynamic interface tables.
- Interface satisfaction, duplicate/orphan impl checks, `Self` substitution, and concrete method
  resolution are compile-time responsibilities defined in `fls.md`.
- Backends must treat interface-driven dispatch as a frontend-resolved operation over ordinary
  concrete function/member semantics; runtime `is Interface`, downcasting, and dynamic dispatch are
  outside the model.

### Generic callables and monomorphization

- Generic `fn`, interface member, impl method, and `component` declarations have no direct runtime
  representation. The frontend emits one concrete monomorphic copy for each unique
  `(callable, concrete-type-args)` call site observed in the program.
- Monomorphization runs before interface desugaring and before interpreter or native lowering.
  Backends receive only concrete, non-generic call graphs.
- Cross-module generic calls are rewritten to canonical internal names of the form
  `m{module_id}::fn_TypeArg` by the monomorphization pass; backends must not assume any naming
  scheme beyond what the frontend emits.
- `where` constraints on type parameters are statically checked at declaration and call site.
  They impose no runtime overhead and generate no runtime type-check instructions.
- There is no runtime generic dispatch, no trait-object value, and no way to obtain an interface
  value at runtime. Any attempt to use an interface name as a runtime value is a compile-time
  error (`FUSE_INTERFACE_DYNAMIC_USE`).

---

## Expression operator behavior

Comparison behavior is shared across AST/native backends:

- `==` / `!=` support same-typed pairs for `Int`, `Float`, `Bool`, `String`, and `Bytes`.
- `<`, `<=`, `>`, `>=` support numeric pairs (`Int`, `Float`) only.
- unsupported comparison operand pairs produce runtime errors.

Boolean operators short-circuit on both backends:

- `a and b` evaluates `b` only when `a` is `true`; otherwise the result is `false` and `b` is not
  evaluated.
- `a or b` evaluates `b` only when `a` is `false`; otherwise the result is `true` and `b` is not
  evaluated.
- side effects and runtime errors in a skipped operand do not occur.

Integer arithmetic (`Int` is a signed 64-bit integer) is identical on AST and native backends, in
debug and release builds:

- `+`, `-`, `*` and unary `-` wrap on overflow (two's complement): `9223372036854775807 + 1` is
  `-9223372036854775808`.
- `/` truncates toward zero and `%` takes the sign of the left operand.
- `i64::MIN / -1` wraps to `i64::MIN`; `i64::MIN % -1` is `0`.
- `/` or `%` with a zero divisor raises the runtime error `integer division by zero`; it is not a
  crash. `Float` division by zero follows IEEE 754 (`inf`/`nan`) and is unchanged.

## String runtime behavior

- both `"..."` and `"""..."""` literals evaluate to `String` values.
- triple-quoted strings preserve embedded newlines as authored.
- interpolation `${expr}` is evaluated left-to-right and concatenated into the final string.

---

## Error model

### Recognized error names

The runtime recognizes a small set of error struct names for standardized HTTP status mapping
and error JSON formatting.

Canonical names (from `std.Error`):

- `std.Error.Validation`
- `std.Error`
- `std.Error.BadRequest`
- `std.Error.Unauthorized`
- `std.Error.Forbidden`
- `std.Error.NotFound`
- `std.Error.Conflict`

Other names do not participate in standardized mapping/formatting behavior.

### Error JSON shape

Errors are rendered as JSON with a single `error` object:

```json
{
  "error": {
    "code": "validation_error",
    "message": "validation failed",
    "fields": [
      { "path": "email", "code": "invalid_value", "message": "invalid email address" }
    ]
  }
}
```

Rules:

- `std.Error.Validation` uses `message` and `fields`
  (list of structs with `path`, `code`, `message`).
- `std.Error` uses `code` and `message`. Other fields are ignored for JSON output.
- `std.Error.BadRequest`, `std.Error.Unauthorized`,
  `std.Error.Forbidden`, `std.Error.NotFound`,
  `std.Error.Conflict` use their `message` field if present, otherwise a default message.
- Any other error value renders as `internal_error`.

### HTTP status mapping

Status mapping uses the error name first, then `std.Error.status` if present:

- `std.Error.Validation` -> 400
- `std.Error.BadRequest` -> 400
- `std.Error.Unauthorized` -> 401
- `std.Error.Forbidden` -> 403
- `std.Error.NotFound` -> 404
- `std.Error.Conflict` -> 409
- `std.Error` with `status: Int` -> that status
- anything else -> 500

### Result types + `?!`

- `T!E` is `Result<T, E>`.
- `T!` is a compile-time error (explicit error domains are required).
- for function/service return boundaries, each error domain must be a declared nominal `type` or `enum`

`expr ?! err` rules:

- If `expr` is `Option<T>` and is `None`, return `Err(err)`.
- If `expr` is `Result<T, E>` and is `Err`, replace the error with `err`.
- If `expr ?!` omits `err`, `Result` propagates the existing error.
- `Option<T> ?!` without an explicit `err` is a compile-time error.
- `Ok(x)` / `Err(x)` expressions (RFC 0019) build the same `Result` values a `Result`-typed function
  returns, on both backends; boundaries map them as described in this document (no new boundary behavior).

See also: [Boundary model](#boundary-model), [Type system (current static model)](fls.md#type-system-current-static-model).

---

## Boundary model

### Validation

Validation is applied at runtime in these places:

- struct literal construction (`Type(...)`)
- JSON decode for HTTP body
- config loading
- CLI flag binding
- route parameter parsing

There is no global "validate on assignment" mode.

#### Default values

Defaults are applied before validation:

- missing field with default -> default is used
- missing optional field -> `null`
- explicit `null` stays `null` (even if a default exists)

#### Built-in refinements

Refinements support range, regex, and predicate constraints:

- `String(1..80)` length constraint
- `String(regex("^[a-z0-9_-]+$"))` pattern constraint
- `String(1..80, regex("^[a-z]"), predicate(is_slug))` mixed constraints, left-to-right
- `Int(0..130)` numeric range
- `Float(0.0..1.0)` numeric range

Rules:

- `regex("...")` is valid on string-like refined bases (`String`, `Id`, `Email`).
- `predicate(fn_name)` requires a function signature `fn(<base>) -> Bool`.

#### `Id` and `Email`

- `Id` is a non-empty string.
- `Email` uses a simple `local@domain` check with a `.` in the domain.

### JSON encoding/decoding

#### Structs

- encode to JSON objects with declared field names
- all fields are included (including defaults)
- `null` represents optional empty value

#### Struct decoding

- missing field with default -> default value
- missing field with no default -> error
- optional fields accept missing or `null`
- unknown fields -> error

#### Enums

Enums use a tagged object format:

```json
{ "type": "Variant", "data": ... }
```

Rules:

- no payload: omit `data`
- single payload: `data` is the value
- multiple payloads: `data` is an array

#### Built-in types and generics

- `String`, `Id`, `Email` -> JSON string
- `Bytes` -> JSON base64 string (standard alphabet with `=` padding)
- `Html` -> JSON string via `html.render(...)` output
- `Bool`, `Int`, `Float` -> JSON number/bool
- `List<T>` -> JSON array
- `Map<K,V>` -> JSON object (runtime requires `K = String`)
- user-defined `struct` and `enum` decode with same validation model as struct literals
- `Result<T,E>` -> tagged object:
  - `{"type":"Ok","data":...}` decodes as `Ok(T)`
  - `{"type":"Err","data":...}` decodes as `Err(E)`

`Bytes` use base64 text at JSON/config/CLI boundaries. Runtime values are raw bytes.
`Html` values are runtime trees and are not parsed from config/env/CLI.

### Config loading

Config values resolve in this order:

1. environment variables (override config file)
2. config file (default `config.toml`, overridable via `FUSE_CONFIG`)
3. default expressions

The `fuse` CLI also loads `.env` from the package directory (if present) and injects any missing
variables before this resolution. Existing environment variables are never overridden by `.env`.

Config file format is a minimal TOML-like subset:

```toml
[App]
port = 3000
dbUrl = "sqlite://app.db"
```

Notes:

- only section headers and `key = value` pairs are supported
- values are parsed as strings (with basic `"` escapes), then converted using env-var conversion rules

Env override naming derives from config and field names:

- `App.port` -> `APP_PORT`
- `dbUrl` -> `DB_URL`
- hyphens become underscores; camelCase splits to `SNAKE_CASE`
- runtime prints a hint when it detects a likely env-name typo
  (for example `APP_DBURL` vs expected `APP_DB_URL`)

Type support levels for config values (env and file values):

- **Full**: scalars (`Int`, `Float`, `Bool`, `String`, `Id`, `Email`, `Bytes`) and `Option<T>`.
- **Structured via JSON text**: `List<T>`, `Map<String,V>`, user-defined `struct`, user-defined `enum`.
- **Rejected**: `Html`, `Map<K,V>` where `K != String`, `Result<T,E>`.

Compatibility notes:

- `Bytes` must be valid base64 text; invalid base64 is a validation error.
- for structured values, parse failures (invalid JSON/type mismatch/unknown field) surface as
  validation errors on the target field path.

### CLI binding

CLI binding is enabled when program args are passed after the file (or after `--`):

```bash
fuse run file.fuse -- --name=Codex
```

Rules:

- flags only (no positional arguments)
- `--flag value` and `--flag=value` are supported
- `--flag` sets `Bool` to `true`; `--no-flag` sets it to `false`
- unknown flags are validation errors
- multiple values for the same flag are rejected
- binding calls `fn main` from the root module directly; `app` block is ignored when program args are present

Type support levels mirror config/env parsing:

- **Full**: scalar types and `Option<T>`.
- **Structured via JSON text**: `List<T>`, `Map<String,V>`, user-defined `struct`, user-defined `enum`.
- **Rejected**: `Html`, `Map<K,V>` with non-`String` keys, `Result<T,E>`.

For `Bytes`, CLI values must be base64 text.

Validation errors are printed as JSON on stderr and usually exit with code 2.

`fuse` CLI wrapper output contract (`check|run|build|test`):

- emits stderr step markers: `[command] start` and `[command] ok|failed|validation failed`
- when AOT output is requested, `fuse build` emits deterministic progress stages:
  `[build] aot [n/6] ...`
- `--diagnostics json` switches diagnostics on stderr to JSON Lines:
  - diagnostic entries:
    `{"kind":"diagnostic","level":"error|warning","message":"...","path":"...","line":N,"column":N,"span_start":N,"span_end":N}`
  - command-step entries:
    `{"kind":"command_step","command":"check|run|build|test","message":"start|ok|failed|validation failed|..."}`
  - wrapper/CLI entries outside compiler diagnostics:
    `{"kind":"cli_message","level":"error|warning","code?":"...","message":"..."}`
- runtime execution failures reported through the validation envelope use stable field codes where
  possible, including `runtime_config_decode`, `runtime_type_spec_error`,
  `runtime_null_access`, `runtime_index_bounds`, `runtime_invalid_index`, `runtime_field_access`,
  `runtime_invalid_assignment_target`, `runtime_task_expected`, `runtime_range_error`,
  `runtime_type_error`, and `runtime_invalid_arguments`; unmatched failures fall back to
  `runtime_error`
- config/env decode failures that arise during structured config binding remain field-addressed
  validation payloads (`error.code="validation_error"`) and usually use path-local field code
  `invalid_value` with the failing config path and decode message
- direct AOT binaries do not emit JSON diagnostics, but their fatal envelopes preserve the same
  stable runtime message taxonomy for config/env decode failures and operator-path failures
- wrapper-side JSON `cli_message` failures use stable codes for common command/manifest/dev/file
  failure classes, including `wrapper_unknown_command`, `wrapper_unknown_backend`,
  `wrapper_missing_subcommand`, `wrapper_unknown_subcommand`, `wrapper_manifest_missing`,
  `wrapper_manifest_required`, `wrapper_cwd`, `wrapper_file_read`, `wrapper_file_write`,
  `wrapper_dev_error`, `wrapper_run_error`, `wrapper_runtime_setup`, and
  `wrapper_format_aborted`
- keeps JSON validation payloads uncolored/machine-readable
- `run` CLI argument validation failures exit with code `2`

### HTTP runtime

#### Routing

- paths are split on `/` and matched segment-by-segment
- route params use `{name: Type}` and must occupy the whole segment
- params parse with env-like scalar/optional/refined rules
- `body` introduces a JSON request body bound to `body` in the handler
- JSON numbers without fraction or exponent decode as exact `Int` (64-bit), also beyond 2^53;
  `Int` encodes back without rounding.
- `form` introduces an `application/x-www-form-urlencoded` request body bound to `form` in the handler
- `form` uses the same declared-`type` boundary validation path as `body`, but the inbound source is a
  URL-decoded form field map instead of JSON

#### Response

- successful values encode as JSON with `Content-Type: application/json` by default
- if route return type is `Html` (or `Result<Html, E>` on success), response is rendered once with
  `Content-Type: text/html; charset=utf-8`
- route handlers may append response headers via `response.header(name, value)`
- route handlers may manage cookies via `response.cookie(name, value)` and
  `response.delete_cookie(name)` (emitted as `Set-Cookie` headers)
- `Result` errors are mapped using the status rules above
- unsupported HTTP methods return `405` with `internal_error` JSON
- no HTMX-specific runtime mode: HTMX-style flows are ordinary `Html` route returns

#### Request primitives

- route handlers may read inbound headers with `request.header(name)` (case-insensitive)
- route handlers may read cookie values with `request.cookie(name)`
- `request.*` and `response.*` primitives are only valid while evaluating an HTTP route handler

#### `form` binding

- `form T` accepts requests only when the inbound `Content-Type` is
  `application/x-www-form-urlencoded`
- missing or mismatched content type returns `400` with error code `form_content_type_mismatch`
- request bodies are URL-decoded using ordinary HTML form rules (`+` for spaces,
  percent-decoding for escaped bytes)
- decoded form values enter the same struct-field validation path used by JSON `body` binding
- required fields that are absent produce the standard `std.Error.Validation` 400 response
- scalar coercion follows query-parameter rules:
  - `String`/refined `String` fields consume the decoded string directly
  - `Int`/refined `Int` fields parse from base-10 strings
  - `Float`/refined `Float` fields parse from decimal strings
  - `Bool` fields accept `true` or `false`
  - `T?` fields decode as `null` when absent, otherwise decode as `T`
- coercion/validation failures return `400` using the standard `std.Error.Validation` payload

#### Environment knobs

- `FUSE_HOST` (default `127.0.0.1`) controls bind host
- `FUSE_SERVICE` selects service when multiple are declared
- `FUSE_MAX_REQUESTS` stops server after N requests (useful for tests)
- `FUSE_DEV_RELOAD_WS_URL` enables dev HTML script injection (`/__reload` client) and websocket-driven
  page reload/compile-error overlay events in `fuse dev`
- `FUSE_OPENAPI_JSON_PATH` + `FUSE_OPENAPI_UI_PATH` enable built-in OpenAPI UI serving
- `FUSE_ASSET_MAP` provides logical-path -> public-URL mappings for `asset(path)`
- `FUSE_VITE_PROXY_URL` enables fallback proxying of unknown routes to Vite dev server
- `FUSE_SVG_DIR` overrides SVG base directory for `svg.inline`
- `FUSE_STATIC_DIR` serves static files from the given directory at the service base path.
  Any path segment starting with `.` (`/.env`, `/.git/config`) is never served and falls through
  to routing (`404`), except `.well-known`
- `FUSE_STATIC_INDEX` (default `index.html`) sets the fallback file served for directory requests
  when `FUSE_STATIC_DIR` is configured
- static files are read as UTF-8 text: text formats are served (`html`, `css`, `js`, `mjs`,
  `json`, `map`, `webmanifest`, `svg`, `xml` with their own `Content-Type`, anything else as
  `text/plain`), binary files (images, fonts, `.wasm`) are not served
- `FUSE_AOT_REQUEST_LOG_DEFAULT` (AOT release only) enables structured request logging default
  when `FUSE_REQUEST_LOG` is unset

#### Built-in OpenAPI UI

- the runtime serves the built-in OpenAPI UI only when `FUSE_OPENAPI_JSON_PATH` is configured
- `FUSE_OPENAPI_UI_PATH` names the docs route and defaults to `/docs`
- path matching normalizes one trailing `/`, so `/docs` and `/docs/` serve the same HTML page
- `GET <FUSE_OPENAPI_UI_PATH>` returns an HTML docs shell with `Content-Type: text/html; charset=utf-8`
- `GET <FUSE_OPENAPI_UI_PATH>/openapi.json` returns the raw contents of
  `FUSE_OPENAPI_JSON_PATH` with `Content-Type: application/json; charset=utf-8`
- non-`GET` requests are not handled by the built-in docs UI
- if the runtime cannot read `FUSE_OPENAPI_JSON_PATH`, the docs JSON route returns `500` using
  the standard `internal_error` JSON envelope
- `fuse dev` configures the built-in OpenAPI UI by default; `fuse run` configures it only when
  `[serve].openapi_ui = true`
- success responses of routes returning `Html` (or `Html!E`) are described as `text/html` with a
  string schema; other success responses and all error responses are `application/json`
- routes annotated with `@no_openapi` are omitted from both generated OpenAPI JSON and the built-in
  docs UI route listing

#### Observability baseline

Request ID propagation:

- each HTTP request resolves one request ID with precedence:
  1. inbound `x-request-id` (if valid)
  2. inbound `x-correlation-id` (if valid)
  3. runtime-generated ID (`req-<hex>`)
- runtime normalizes the resolved value into request headers, so
  `request.header("x-request-id")` returns the lifecycle request ID inside route handlers
- runtime emits `X-Request-Id` on HTTP responses for runtime-owned handlers and runtime-generated
  status/error responses
- Vite proxy fallback forwards `X-Request-Id` upstream and injects it into the proxied response

Structured request logging mode:

- opt-in via `FUSE_REQUEST_LOG=structured` (`1`/`true` are also accepted)
- emits one JSON line to stderr per handled request with stable fields:
  `event`, `runtime`, `request_id`, `method`, `path`, `status`, `duration_ms`, `response_bytes`
- disabled by default; does not change runtime semantics
- release AOT binaries support optional default posture:
  if `FUSE_AOT_REQUEST_LOG_DEFAULT` is truthy and `FUSE_REQUEST_LOG` is unset,
  runtime sets `FUSE_REQUEST_LOG=structured` before startup

Metrics hook extension point (non-semantic):

- opt-in via `FUSE_METRICS_HOOK=stderr`
- emits one line per handled request on stderr as:
  `metrics: <json>`
- stable JSON fields:
  `metric` (`http.server.request`), `runtime`, `request_id`, `method`, `path`, `status`,
  `duration_ms`
- unsupported/empty hook values are treated as no-op
- hook emission is best-effort and must not change request/response behavior

#### AOT and deployment notes

Deterministic panic taxonomy:

- fatal envelope class remains `runtime_fatal` for handled runtime errors and `panic` for
  process-level panics
- `panic` envelope messages include `panic_kind=<panic_static_str|panic_string|panic_non_string>`
  for deterministic panic payload classification

Production health route convention (non-built-in):

- runtime does not auto-register `/health`.
- canonical minimal route pattern is:
  `get "/health" -> Map<String, String>: return {"status": "ok"}`
- production guidance should treat this pattern as the default liveness/readiness contract unless a
  service-specific contract is documented.

Explicit non-goal:

- no runtime plugin extension system (no runtime-loaded plugin/module capability).

See also: [Builtins and runtime subsystems](#builtins-and-runtime-subsystems), [Services and declaration syntax](fls.md#services-and-declaration-syntax).

---

## Builtins and runtime subsystems

### Builtins (current)

- `print(value)` prints stringified value to stdout
- `input(prompt: String = "") -> String` prints optional prompt and reads one line from stdin
- `log(...)` writes log lines to stderr (see Logging)
- `db.exec/query/one` execute SQL against configured DB
- `db.from(table)` builds parameterized queries
- `transaction:` opens a constrained DB transaction scope (`BEGIN`/`COMMIT`/`ROLLBACK`)
- `assert(cond, message?)` throws runtime error when `cond` is false
- `env(name: String) -> String?` returns env var or `null`
- `env_int(name: String) -> Int?` returns parsed env var as `Int` or `null`
- `env_float(name: String) -> Float?` returns parsed env var as `Float` or `null`
- `env_bool(name: String) -> Bool?` returns parsed env var as `Bool` or `null`
- `asset(path: String) -> String` resolves to hashed/static public URL when asset map is configured
- `serve(port)` starts HTTP server on `FUSE_HOST:port`
- `request.header(name: String) -> String?` reads inbound HTTP headers
- `request.cookie(name: String) -> String?` reads inbound HTTP cookie values
- `response.header(name: String, value: String)` appends response headers
- `response.cookie(name: String, value: String)` appends HTTP-only session cookies
- `response.delete_cookie(name: String)` emits cookie expiration headers
- `import Htmx from "std:htmx"` exposes HTMX request/response helpers in route handlers
- `http.request(method: String, url: String, body?: String, headers?: Map<String, String>, timeout_ms?: Int) -> http.response!http.error`
- `http.get(url: String, headers?: Map<String, String>, timeout_ms?: Int) -> http.response!http.error`
- `http.post(url: String, body: String, headers?: Map<String, String>, timeout_ms?: Int) -> http.response!http.error`
- HTML tag builtins (`html`, `head`, `body`, `div`, `meta`, `button`, ...)
- an `Html` route response whose root element is `<html>` is sent with `<!DOCTYPE html>` in front
  (so browsers do not use quirks mode); other `Html` values (fragments) and `html.render(...)` are
  unchanged
- `html.text`, `html.raw`, `html.node`, `html.render`
- `svg.inline(path: String) -> Html`
- `json.encode(value) -> String` serializes a value to a JSON string
- `json.decode(text: String) -> Value` parses a JSON string into a runtime value; the result is untyped, so no type refinement is checked (use `body T` or another typed boundary to validate)
- `time.now() -> Int` returns Unix epoch milliseconds
- `time.sleep(ms: Int)` blocks the current execution for `ms` milliseconds
- `time.format(epoch: Int, fmt: String) -> String` formats epoch milliseconds (UTC)
- `time.parse(text: String, fmt: String) -> Int!Error` parses text to epoch milliseconds; the `Error` value exposes `message: String`
- `crypto.hash(algo: String, data: Bytes) -> Bytes` supports `sha256` / `sha512`
- `crypto.hmac(algo: String, key: Bytes, data: Bytes) -> Bytes` supports `sha256` / `sha512`
- `crypto.random_bytes(n: Int) -> Bytes` returns cryptographically secure random bytes
- `crypto.constant_time_eq(a: Bytes, b: Bytes) -> Bool` compares bytes in constant-time form
- `text.len(s: String) -> Int` returns the number of Unicode scalar values
- `text.byte_len(s: String) -> Int` returns the length in UTF-8 bytes
- `text.chars(s: String) -> List<String>` returns one string per scalar value
- `text.slice(s: String, start: Int, count: Int) -> String` returns `count` scalar values from `start`
- `text.to_int(s: String) -> Int?` parses `[+-]?[0-9]+` into an `Int`; `null` if `s` does not match
  or the value does not fit `i64`
- `text.to_float(s: String) -> Float?` parses
  `[+-]? ( [0-9]+ ('.' [0-9]*)? | '.' [0-9]+ ) ( [eE] [+-]? [0-9]+ )?` into the correctly rounded
  `Float`; `null` if `s` does not match
- `list.len(xs: List<T>) -> Int` returns the element count in O(1)

List cost notes (semantics are value semantics on both backends):

- `xs + tail` and `xs = xs + tail` cost O(len(tail)) amortized, wherever `xs` is held: a local, a
  record field (`st = St(toks=st.toks + [e])`, `st.toks = st.toks + [e]`), or a caller's argument.
  Other holders of the old `xs` keep their elements.
- A struct literal that holds a long `List<T>` does not re-validate the elements it has already
  validated against `T`, so building such a record in a loop is linear.
- `xs[i] = v` is O(1) on both backends when `xs` is the newest version; other holders of the old
  `xs` keep their elements (reading an old version costs one step per later assignment).
- `fs.read(path: String) -> String!fs.error` reads a whole file as UTF-8
- `fs.write(path: String, contents: String) -> Unit!fs.error` creates or truncates a file
- `process.exit(code: Int)` ends the process with `code`

Named arguments to builtins (RFC 0023):

- a call to a builtin in the table below binds arguments like a call to a function written in FUSE:
  positional arguments first, then `name = value` arguments by name, each parameter at most once,
  every parameter without `?` given. The diagnostics are `FUSE_CALL_UNKNOWN_ARGUMENT`,
  `FUSE_CALL_DUPLICATE_ARGUMENT`, `FUSE_CALL_POSITIONAL_AFTER_NAMED` and `FUSE_WRONG_ARITY`;
  arguments are evaluated in the order written
- skipping an optional parameter before a later one passes `null` for it, and every optional
  parameter treats `null` as absent (`http.get(url, timeout_ms = 5000)` uses no headers)
- the parameter names below are part of the language contract; renaming one is a breaking change
  (`governance/VERSIONING_POLICY.md`)
- builtins that are not in the table (`print`, `log`, `assert`, `serve`, `env*`, `asset`, `json.*`,
  `db.*` and the query builder, `task.*`, `http.response`/`http.error` members, `Htmx.*`) take
  positional arguments only; naming an argument is `FUSE_CALL_UNKNOWN_ARGUMENT`

| Builtin | Parameters (`?` = optional) |
|---|---|
| `html.text` | `value` |
| `html.raw` | `value` |
| `html.node` | `name`, `attrs`, `children` |
| `html.render` | `value` |
| `svg.inline` | `path` |
| `request.header` | `name` |
| `request.cookie` | `name` |
| `response.header` | `name`, `value` |
| `response.cookie` | `name`, `value` |
| `response.delete_cookie` | `name` |
| `time.now` | (none) |
| `time.sleep` | `ms` |
| `time.format` | `epoch`, `fmt` |
| `time.parse` | `text`, `fmt` |
| `http.request` | `method`, `url`, `body?`, `headers?`, `timeout_ms?` |
| `http.get` | `url`, `headers?`, `timeout_ms?` |
| `http.post` | `url`, `body`, `headers?`, `timeout_ms?` |
| `crypto.hash` | `algo`, `data` |
| `crypto.hmac` | `algo`, `key`, `data` |
| `crypto.random_bytes` | `n` |
| `crypto.constant_time_eq` | `a`, `b` |
| `text.len` | `s` |
| `text.byte_len` | `s` |
| `text.chars` | `s` |
| `text.slice` | `s`, `start`, `count` |
| `text.to_int` | `s` |
| `text.to_float` | `s` |
| `list.len` | `xs` |
| `fs.read` | `path` |
| `fs.write` | `path`, `contents` |
| `process.exit` | `code` |

Text notes:

- positions and counts are Unicode scalar values, not bytes or grapheme clusters
- `text.to_int` / `text.to_float` are pure (no capability) and strict: no whitespace, no
  underscores, no empty string, no `inf`/`infinity`/`nan` (any case). Leading zeros are allowed.
  A magnitude beyond `f64` gives `±inf` as IEEE rounding does. Failure is `null`, so
  `text.to_int(s) ?? 0` is the usual form
- `text.slice` requires `start >= 0`, `count >= 0`, and `start + count <= text.len(s)`; otherwise it
  raises a runtime error (`runtime_range_error`)

File system notes:

- paths go to the operating system unchanged and resolve against the process working directory,
  not the package root; there is no sandbox
- `fs.write` requires the parent directory to exist and is not atomic
- `fs.error` fields: `code: String`, `message: String`, `path: String`
- codes: `not_found`, `permission_denied`, `is_directory`, `invalid_utf8`, `invalid_path`,
  `io_error`

Process exit notes:

- stdout and stderr are flushed, then the process terminates; no further code runs
- `code` must be in `0..255`; otherwise a runtime error (`runtime_range_error`) is raised instead
- the CLI and AOT binaries pass `code` through as the process exit status

`input` behavior notes:

- prompt text is written without a trailing newline
- trailing `\n`/`\r\n` is trimmed from the returned line
- in non-interactive mode with no stdin data, runtime fails with:
  `input requires stdin data in non-interactive mode`
- `input()` / `input("...")` resolve to the CLI input builtin; HTML input tags remain available
  through tag-form calls such as `input(type="text")`

Typed env parsing notes:

- `env_int` / `env_float` / `env_bool` return `null` when the variable is unset.
- when the variable is set but parsing fails, runtime raises a fatal error.

HTTP client notes:

- outbound client calls are blocking runtime operations
- supported outbound schemes are `http://` and validated `https://`; any other well-formed scheme
  returns `Err(http.error)` with `code = "unsupported_scheme"`
- `2xx` responses return `Ok(http.response)`; non-`2xx` responses return `Err(http.error)` with
  `code = "http_status"`
- HTTPS handshake and certificate-validation failures return `Err(http.error)` with
  `code = "tls_error"`
- `timeout_ms` defaults to `30000`; `0` disables the timeout; negative values are invalid requests
- timeout failures use `code = "timeout"` and include the failing phase in the message when the
  runtime can distinguish it (`connect`, `tls handshake`, `write`, or `read`)
- request/response bodies are `String`
- request headers are sent after lowercase normalization; `host`, `connection`, and
  `content-length` are reserved and rejected if supplied by user code
- malformed URLs use `code = "invalid_url"`; other request-shaping failures such as invalid
  timeout/header/method data use `code = "invalid_request"`
- DNS/connect failures use `code = "network_error"`; malformed HTTP response bytes use
  `code = "invalid_response"`
- redirects remain manual in `0.9.x`; `3xx` responses surface through the same `http_status`
  error contract as other non-`2xx` responses
- `http.response` fields: `method: String`, `url: String`, `status: Int`,
  `headers: Map<String, String>`, `body: String`
- `http.error` fields: `code: String`, `message: String`, `method: String`, `url: String`,
  `status: Int?`, `headers: Map<String, String>`, `body: String?`
- response/error header maps expose lowercase header names
- when structured request logs or stderr metrics hooks are enabled, outbound requests emit
  `http.client.request` events carrying runtime, method, URL, outcome, status, response bytes,
  and error-code fields where available

Imported asset runtime values:

- `import Docs from "./README.md"` evaluates to an immutable `String` containing the exact UTF-8
  file contents
- `import SeedData from "./seed.json"` evaluates to an immutable runtime value equivalent to
  `json.decode(text)`
- asset loading and JSON parsing happen during load/check; successful execution does not perform an
  additional runtime file read for imported assets
- missing files, unreadable files, invalid UTF-8, and invalid JSON fail during load/check
- relative, `root:`, and `dep:` resolution semantics match ordinary import resolution
- `import Style from "./style.css"` (also `.js`, `.mjs`, `.svg`; RFC 0024) evaluates to an
  immutable `Asset` struct with `String` fields `url`, `integrity` and `text`. `url` is
  `/_assets/<stem>.<hash>.<ext>`, where `<hash>` is the first 10 hex digits of the SHA-256 of the
  contents and `<stem>` is the file name with characters outside `[A-Za-z0-9._-]` replaced by `-`;
  `integrity` is `sha384-` plus the base64 SHA-384 of the contents. The bytes are part of the
  program (including AOT binaries); serving reads no file
- every web asset imported anywhere in the loaded program is served by the HTTP runtime at its
  `url` for `GET` and `HEAD`, before routes and before `FUSE_STATIC_DIR`, with
  `Content-Type` `text/css; charset=utf-8`, `text/javascript; charset=utf-8` (`.js`, `.mjs`) or
  `image/svg+xml`, and `Cache-Control: public, max-age=31536000, immutable`. Any other path under
  `/_assets/` (including a stale hash) is `404`, and other methods under it are not served
- FUSE does not parse, bundle or rewrite web assets: relative references inside a stylesheet or
  script resolve against `/_assets/` and are not rewritten
- asset imports are distinct from `asset(path)` public-URL lookup and `svg.inline(path)` HTML loading

Compile-time sugar affecting HTML builtins:

- HTML block syntax (`div(): ...`) lowers to normal calls with explicit attrs + `List<Html>` children
- bare string literals in HTML blocks lower to `html.text(...)`
- rendering escapes `&`, `<`, `>`, and `"` in text nodes and attribute values; `html.raw(...)`
  output is emitted unescaped
- text inside `script` and `style` elements is not entity-escaped; only `</` is rewritten to `<\/`,
  so untrusted data must not be interpolated into those elements
- `if`/`for` child statements in HTML blocks lower to internal list-producing control expressions
- attribute shorthand (`div(class=expr)`) lowers to attrs maps
- HTML attribute names normalize `_` to `-` universally before render
- comma-separated HTML attrs and map-literal HTML attrs are compile-time parser errors
  (`FUSE_HTML_ATTR_COMMA`, `FUSE_HTML_ATTR_MAP`); runtime semantics are unchanged
- component slot fills (`header: "value"` in the indented call body) lower to a map keyed by slot
  name and passed as the third implicit parameter `slot` of the component function; slot fills are
  evaluated eagerly at call time, not lazily
- slot default values declared as `slot Name: Type = expr` in the component body are injected into the
  `slot` map at call time for any slot not provided by the caller, before the component body executes
- `slot.Name` inside a component body is equivalent to `slot["Name"]`; if the slot map has no entry for
  `Name` and no default was declared, the result is `null`
- `hx_*` attributes are ordinary HTML attributes after normalization (`hx_post` -> `hx-post`);
  the runtime does not apply HTMX-specific validation or transformation to them

### Compile-time capability requirements

Static capability checks are enforced by semantic analysis (see `fls.md`) and have no runtime
fallback behavior.

- modules declare capabilities with top-level `requires` declarations
- `db.exec/query/one/from` calls require `requires db`
- `serve(...)` calls require `requires network`
- `http.request/get/post` calls require `requires network`
- `time.*` calls require `requires time`
- `crypto.*` calls require `requires crypto`
- `fs.*` calls require `requires fs`
- `std:htmx` helpers require `requires network`
- calls to imported module functions require the caller to declare the callee module's capabilities
- calls to imported components require the caller to declare the callee component module's capabilities
- `transaction:` blocks require `requires db`, forbid non-`db` module capabilities, and reject
  non-`db` capability usage inside the block
- component calls outside `app`, `service`, `component`, or `fn ... -> Html` HTML-rendering context emit
  `FUSE_COMPONENT_WRONG_CONTEXT` during semantic analysis
- `--strict-architecture` enables additional compile-time checks:
  - capability purity (no unused declared capabilities)
  - cross-layer import-cycle rejection
  - error-domain isolation across module boundaries

### `std:htmx`

`std:htmx` is a built-in stdlib import for HTMX-oriented request inspection and response header
emission. It does not introduce a special runtime mode: HTMX flows are ordinary HTTP routes,
typically returning `Html`.

Import:

```fuse
requires network
import Htmx from "std:htmx"
```

Request inspection functions:

- `Htmx.is_request() -> Bool`
  - returns `true` when inbound header `HX-Request: true` is present, else `false`
- `Htmx.is_boosted() -> Bool`
  - returns `true` when inbound header `HX-Boosted: true` is present, else `false`
- `Htmx.target() -> String?`
  - returns the inbound `HX-Target` header value when present
- `Htmx.trigger_id() -> String?`
  - returns the inbound `HX-Trigger` header value when present
- `Htmx.trigger_name() -> String?`
  - returns the inbound `HX-Trigger-Name` header value when present
- `Htmx.current_url() -> String?`
  - returns the inbound `HX-Current-URL` header value when present

Response directive functions:

- `Htmx.trigger(event: String)`
  - appends `HX-Trigger: <event>`
- `Htmx.trigger_with(event: String, payload: String)`
  - if `payload` is valid JSON, appends `HX-Trigger` with that event/payload object form
  - if `payload` is not valid JSON, the call is a no-op and emits a runtime warning
- `Htmx.redirect(url: String)`
  - appends `HX-Redirect: <url>`
- `Htmx.push_url(url: String)`
  - appends `HX-Push-Url: <url>`
- `Htmx.replace_url(url: String)`
  - appends `HX-Replace-Url: <url>`
- `Htmx.refresh()`
  - appends `HX-Refresh: true`
- `Htmx.retarget(selector: String)`
  - appends `HX-Retarget: <selector>`
- `Htmx.reswap(mode: String)`
  - appends `HX-Reswap: <mode>`

Operational constraints:

- these helpers are only valid in HTTP route-handler execution context
- semantic analysis enforces this together with `requires network` via `FUSE_HTMX_WRONG_CONTEXT`

### `std:i18n`

`std:i18n` (RFC 0020) is a built-in stdlib import for locales: a closed set of configured
languages, `Accept-Language` negotiation, and the cardinal plural rules that typed message catalogs
will build on. It has no runtime mode and reads no files at run time.

Configuration is the `[i18n]` section of `fuse.toml` (the nearest one above the entry file):

```toml
[i18n]
default = "en"                      # must be one of `locales`
locales = ["en", "de-AT", "de"]     # configured order matters for matching
cookie = "lang"                     # optional; letters, digits, `_`, `-`
```

- Tags are `language` (2–3 ASCII letters) or `language-REGION` (REGION is 2 ASCII letters), in any
  case; they are stored canonically (`de`, `de-AT`). Duplicates after canonicalization are errors.
- Every language needs a plural rule (table below); otherwise `FUSE_I18N_LOCALE_UNSUPPORTED`.
- The section is validated where `std:i18n` is imported. A missing section, a bad tag, an empty
  list, a `default` outside `locales`, or a bad `cookie` is `FUSE_I18N_CONFIG` at that import.
- The configuration is compiled into the program, so AOT binaries do not read `fuse.toml`.

Import and API:

```fuse
import I18n from "std:i18n"
```

| Function | Signature | Notes |
|---|---|---|
| `I18n.default()` | `() -> Locale` | the configured default |
| `I18n.parse(tag)` | `(tag: String) -> Locale?` | exact match against configured tags, case-insensitive; `null` if not configured |
| `I18n.tag(l)` | `(l: Locale) -> String` | canonical tag, for `<html lang=...>` and cookies |
| `I18n.negotiate(header)` | `(header: String?) -> Locale` | pure; see below |
| `I18n.from_request()` | `() -> Locale` | route handlers only: cookie, then `Accept-Language`, then default |
| `I18n.locales()` | `() -> List<Locale>` | configured order |

`Locale` is exported by the module (`I18n.Locale`, or `import { Locale } from "std:i18n"`). It is
a built-in opaque scalar (RFC 0022): a program cannot build one (`I18n.Locale(tag=...)` is an
error), so every `Locale` is a configured one, and it is read only through `I18n.tag`. At run time
it is a string holding a canonical configured tag, on every backend. On the wire it is a plain
string: `"de"`, `"de-AT"`.

Boundaries validate a `Locale` against the configured set, strictly (`DE` and `de-at` are
rejected; leniency lives in `I18n.parse`). A value that is not configured, or not a string, is a
validation failure for that field, in the usual shape and with the usual status. The message
lists the configured tags (`value must be one of: en, de-AT, de`); the same message is used for any
`regex(...)` refinement that is only a list of literal alternatives (`^(a|b)$`):

| Entry point | Behavior |
|---|---|
| `body T` / `form T` field of type `Locale` or `Locale?` | validated; `null` / missing follows the field's optional and default rules; path `body.<field>` / `form.<field>` |
| route parameter `{lang: Locale}` or `{lang: I18n.Locale}` | path segment validated like any other typed parameter (`400`, path `lang`); `I18n.Locale` is the only module-qualified route parameter type |
| `json.encode` | a JSON string holding the tag |
| config and environment values | not supported; they stay `String` |

Untyped `json.decode(text)` does not validate typed values and is unchanged. OpenAPI documents a
`Locale` as `type: string` with `enum` set to the configured tags in configured order. The
configured set travels with the generated module, so AST, native and AOT validate against the same
tags with no file access at run time.

`I18n.negotiate(header)` (identical on every backend):

1. `null`, empty, or whitespace-only gives the default.
2. Split on `,`. An entry is `tag` followed by `;` parameters; `q=value` sets the weight (name
   case-insensitive), other parameters are ignored. An empty tag or `*` is skipped.
3. `q` defaults to `1`. It must be `0` or `1` optionally followed by `.` and one to three digits,
   with a value in `0..=1`; anything else drops the entry. `q=0` also drops it ("not
   acceptable", RFC 9110).
4. Entries are ordered by `q` descending; equal `q` keeps header order.
5. For each entry: a case-insensitive exact match of a configured tag; else the configured tag
   equal to the entry's language subtag (`de-CH` gives `de`); else the first configured tag with
   that language (`de` gives the first configured `de-*`). The first entry that matches wins.
6. No match gives the default.

`I18n.from_request()` reads the cookie named by `[i18n] cookie` (default `lang`) like
`request.cookie`; a value that `I18n.parse` rejects is ignored. It then negotiates the
`Accept-Language` header, then falls back to the default. It is only valid in route handlers;
semantic analysis enforces this the way it does for `std:htmx`: the calling module must declare
`requires network`, otherwise `FUSE_I18N_WRONG_CONTEXT`. All other functions are pure, need no
capability, and are valid anywhere.

`std:i18n` never sets cookies; persist a choice with `response.cookie("lang", I18n.tag(locale))`.

Plural rules (CLDR 49, cardinal, integer operands; negative `n` uses `|n|`; regions inherit the
language rule). Typed catalogs choose a form with this table:

| Language | Categories | Rule |
|---|---|---|
| `en`, `de`, `nl` | `one`, `other` | `one` if `n = 1` |
| `es`, `it` | `one`, `many`, `other` | `one` if `n = 1`; `many` if `n != 0` and `n % 1000000 = 0` |
| `ja`, `ko`, `zh` | `other` | always `other` |

Other languages (Slavic, Arabic, French, ...) are not supported yet; configuring one is
`FUSE_I18N_LOCALE_UNSUPPORTED`.

#### Typed message catalogs (`i18n:`)

Catalogs (RFC 0020, stage 2) turn translations into ordinary typed functions. Declare them next to
`[i18n]` in `fuse.toml`:

```toml
[i18n.catalogs]
app = "i18n/app"      # a directory with one <locale>.json per configured locale
```

`i18n/app/en.json` (the default locale defines every signature) and `i18n/app/de.json`:

```json
{
  "greeting": "Hello ${name}!",
  "inbox": { "one": "${count} message", "other": "${count} messages" },
  "save": "Save"
}
```

```fuse
import I18n from "std:i18n"
import App from "i18n:app"

fn header(l: I18n.Locale, user: String) -> String:
  return App.greeting(l, user)

fn inbox_label(l: I18n.Locale, n: Int) -> String:
  return App.inbox(l, n)
```

- `import X from "i18n:<name>"` resolves `<name>` through `[i18n.catalogs]`; `i18n:` is a second
  reserved import prefix next to `std:`. An unknown name is `FUSE_I18N_CATALOG_UNKNOWN`. The
  directory is relative to `fuse.toml`; files are `<canonical tag>.json` (`de-AT.json`).
- The module exports one function per top-level key of the default locale's file. Keys must be
  identifiers and not keywords or the reserved names `i18n`, `I18n`, `locale`, `locale_tag`,
  `category` (`FUSE_I18N_SYNTAX`); for example `delete` and `post` are keywords.
- Parameters: first `locale: Locale`; then `count: Int` for a plural message; then the other
  placeholders as `String`, sorted by name (bytewise). Parameter names are the placeholder names (and
  `count`, `locale`), so calls may use named arguments (RFC 0021): `App.greeting(l, name = user)`.
- A message is a string or a plural object. In a string `${ident}` is a placeholder, `$$` is a
  literal `$`, and any other `$` is itself. An unterminated `${`, an invalid or reserved
  placeholder name, or a value that is neither string nor object is `FUSE_I18N_SYNTAX`.
- A plural object requires `other` and allows `zero | one | two | few | many | other`, each form a
  string that may use `${count}`. The category comes from the plural table above applied to `count`
  for the locale; a form the locale cannot produce is `FUSE_I18N_PLURAL_FORM`, as are a missing
  `other`, an unknown category, a nested plural, and a message that is plural in one locale and
  plain in another. A category the locale can produce but the file omits falls back to `other`.
- The placeholders of a key (excluding the plural `count`) must be the same set in every locale; for
  a plural the set is the union over its forms. Otherwise `FUSE_I18N_PLACEHOLDER_MISMATCH`.
  A key in one locale only is `FUSE_I18N_KEY_MISSING`; a configured locale with no file is
  `FUSE_I18N_CATALOG_MISSING`.
- Substitution is literal: a placeholder value is never scanned again for `${...}` or `$$`. The
  result is a plain `String`, escaped by HTML rendering like any other text.
- Catalogs are read while loading and compiled into the program, so AOT binaries read no files. A
  catalog problem is reported on the catalog file at the key; the importer then sees the default
  locale's signatures, so it does not get follow-up errors. The CLI treats catalog files as inputs
  of its check and IR caches.

Diagnostics:

| Code | Trigger |
|---|---|
| `FUSE_I18N_CONFIG` | missing or invalid `[i18n]` or `[i18n.catalogs]` entry (see above) |
| `FUSE_I18N_LOCALE_UNSUPPORTED` | configured language has no plural rule |
| `FUSE_I18N_WRONG_CONTEXT` | `I18n.from_request` in a module without `requires network` |
| `FUSE_I18N_INTERNAL` | use of the internal `i18n.*` builtins outside `std:i18n` and catalog modules |
| `FUSE_I18N_CATALOG_UNKNOWN` | `i18n:<name>` is not in `[i18n.catalogs]` |
| `FUSE_I18N_CATALOG_MISSING` | no readable `<locale>.json` for a configured locale |
| `FUSE_I18N_KEY_MISSING` | a key is in the default locale but not another, or the reverse |
| `FUSE_I18N_PLACEHOLDER_MISMATCH` | placeholder sets differ between locales for a key |
| `FUSE_I18N_PLURAL_FORM` | missing `other`, unknown or unproducible category, nested plural, plural/plain mismatch |
| `FUSE_I18N_SYNTAX` | invalid JSON, bad key, malformed `${`, invalid placeholder, wrong value type |

The `i18n.parse` / `i18n.negotiate` / `i18n.plural` builtins that implement the modules are
internal, not part of the language surface.

### Database (SQLite only)

Database access is intentionally minimal and currently uses SQLite via a pooled set of
connections.

Configuration sources:

- `FUSE_DB_URL`
- `App.dbUrl` if config has been loaded
- `FUSE_DB_POOL_SIZE` (default `1`) for pool sizing
- `App.dbPoolSize` as optional fallback when `FUSE_DB_POOL_SIZE` is unset

URL format:

- `sqlite://path` or `sqlite:path`

Builtins:

- `db.exec(sql, params?)` executes SQL batch (no return value)
- `db.query(sql, params?)` returns `List<Map<String, Value>>`
- `db.one(sql, params?)` returns first row map or `null`
- `db.from(table)` returns `Query` builder
- `transaction:` opens a transaction, executes its block, commits on success, and rolls back on
  block failure

Query builder methods (immutable style; each returns a new `Query`):

- `Query.select(columns)`
- `Query.where(column, op, value)`
- `Query.order_by(column, dir)` where `dir` is `asc`/`desc`
- `Query.limit(n)` where `n >= 0`
- `Query.insert(structValue)` builds `insert into ...` from struct fields
- `Query.upsert(structValue)` builds `insert or replace into ...` from struct fields
- `Query.update(column, value)` builds/extends `set` clauses
- `Query.delete()` builds `delete from ...`
- `Query.count()` executes a `count(*)` query and returns `Int`
- `Query.one()` returns first row `Map<String, Value>?`
- `Query.all()` returns `List<Map<String, Value>>`
- `Query.one<T>()` returns `T?` using boundary-style struct decode/validation for each row
- `Query.all<T>()` returns `List<T>` using boundary-style struct decode/validation for each row
- `Query.exec()`
- `Query.sql()` and `Query.params()` for inspection/debugging

Typed query constraints:

- typed query forms are valid only on `one<T>()`, `all<T>()`, and grouped `count_into<T>()`
- the type argument must be a declared `type`
- typed query reads require `select([...])` with string-literal columns before `one<T>()`/`all<T>()`
- `count_into<T>()` requires a preceding `group_by([...])` call and a target type containing
  `count: Int` plus every group-by field
- selected column names must match the target type field names at compile time
- qualified column names are matched by their final segment (`users.id` -> `id`) during typed
  field validation
- typed-query compiler diagnostics use codes `FUSE_TYPED_QUERY_CALL`,
  `FUSE_TYPED_QUERY_TYPE_ARG`, `FUSE_TYPED_QUERY_SELECT`, and
  `FUSE_TYPED_QUERY_FIELD_MISMATCH` in JSON diagnostics output

Join query methods:

- `Query.join(table, left_col, right_col)` emits `INNER JOIN table ON left_col = right_col`
- `Query.left_join(table, left_col, right_col)` emits `LEFT JOIN table ON left_col = right_col`
- Join methods may be chained before untyped `.all()` / `.one()` or typed `.all<T>()` / `.one<T>()`
- Column references use the form `table.column` (string literals)

Aggregation methods:

- `Query.group_by([fields])` adds a `GROUP BY` clause; returns modified `Query`
- `Query.count()` executes `COUNT(*)` and returns `Int`; after `group_by`, returns `List<Map<String, Int>>`
- `Query.count_into<T>()` executes grouped `COUNT(*)` and projects rows into `T`
- `Query.sum(field)` executes `SUM(field)`; without `group_by`, returns the column's numeric value
  (`Int` or `Float`), and after `group_by`, returns grouped row maps
- `Query.avg(field)` executes `AVG(field)`; without `group_by`, returns `Float`, and after
  `group_by`, returns grouped row maps
- Aggregation functions without a preceding `group_by` return a scalar value

`@raw_query` annotation:

- `@raw_query("justification")` applied to a statement containing `db.exec()` or `db.query()` suppresses `FUSE_RAW_QUERY_UNANNOTATED`
- The annotation is purely a compiler directive and has **no runtime effect**; the annotated call executes identically to an unannotated one

Parameter binding:

- SQL uses positional `?` placeholders with `List` params
- supported param types: `null`, `Int`, `Float`, `Bool`, `String`, `Bytes`
  (boxed/results are unwrapped)
- `in` expects non-empty list and expands to `IN (?, ?, ...)`
- runtime DB failures include SQL text and a parameter summary

Identifier constraints:

- table/column names must be identifiers (`col` or `table.col`)
- `where` operators: `=`, `!=`, `<`, `<=`, `>`, `>=`, `like`, `in` (case-insensitive)
- `order_by` direction: `asc` or `desc`

Value mapping:

- `NULL` -> `null`
- integers -> `Int`
- reals -> `Float`
- text -> `String`
- blobs -> `Bytes`

Connection pool behavior:

- DB calls use pooled SQLite connections.
- the active connection is pinned for migration and `transaction:` scopes (`BEGIN`/`COMMIT`/`ROLLBACK`).
- pool-size values must be integer `>= 1`; invalid values report runtime/config errors.

### Migrations

`migration <name>:` declares a migration block.

Run migrations with:

```bash
fuse migrate path/to/file.fuse
```

Rules:

- migrations are collected from all loaded modules
- run order is ascending by migration name
- applied migrations are tracked in `__fuse_migrations(package, name)` with a composite primary key
- migration package namespace is sourced from `[package].name` in the nearest `fuse.toml`
  (defaults to empty string when absent)
- legacy single-column history tables (`id` primary key) are upgraded in-place to `(package, name)`
  without re-running already-applied single-package migrations
- only up migrations exist today (no down/rollback)
- migrations execute via AST interpreter

### Tests

`test "name":` declares a test block.

Run tests with:

```bash
fuse test path/to/file.fuse
fuse test --filter smoke path/to/file.fuse
```

Rules:

- tests are collected from all loaded modules
- run order is ascending by test name
- `--filter <pattern>` runs only tests whose names contain the pattern (case-sensitive substring match)
- tests execute via AST interpreter
- failures report non-zero exit

Project check incremental mode:

- `fuse check` writes `.fuse/build/check.meta` (or `.fuse/build/check.strict.meta` with `--strict-architecture`)
- warm checks reuse module content hashes from this metadata and skip unchanged-module rechecks

### Concurrency

`spawn:` creates a task and returns `Task<T>` where `T` is block result.
Spawned tasks run on a shared worker pool. Execution is asynchronous relative to the caller
and may overlap with other spawned tasks.

`await expr` waits on a task and yields its result.

Structured concurrency is enforced at compile time:

- detached task expressions are invalid
- spawned task bindings must be awaited before scope exit
- spawned task bindings cannot be reassigned before `await`
- `transaction:` blocks reject `spawn` and `await`

`Task<T>` is an opaque runtime type; task values are consumed via `await` only.

Spawn determinism restrictions are enforced at compile time by semantic analysis.
See [Spawn static restrictions](fls.md#spawn-static-restrictions) for the full list.

`box expr` creates a shared mutable cell. Boxed values are transparently dereferenced in most
expressions; assigning boxed bindings updates shared cell state. `spawn` blocks cannot capture or
use boxed state.

### Loops

- `for` iterates over `List<T>` (yields each element) and `Map<K, V>` (yields values only; keys are not available in `for` loop bodies)
- `break` exits nearest loop
- `continue` skips to next iteration

### Indexing

- `list[idx]` reads list element; `idx` must be in-bounds `Int`
- out-of-bounds list access raises runtime error
- `map[key]` reads map element; missing key yields `null`
- `list?[idx]` yields `null` when `idx` is out of range (negative included), and `x?[idx]` yields
  `null` when `x` is `null`

Assignment targets allow:

- `list[idx] = value` (bounds-checked)
- `map[key] = value` (insert/overwrite)

Optional access in assignment targets (for example `foo?.bar = x`, `items?[0] = x`) errors when base is `null`.

### Ranges

`a..b` evaluates to inclusive numeric `List`.

- only numeric bounds are allowed
- if `a > b`, runtime error
- float ranges step by `1.0` (for example `1.5..3.5` -> `[1.5, 2.5, 3.5]`)

### Logging

`log` is a minimal runtime logging builtin shared by all backends.

Usage:

- `log("message")` logs at `INFO`
- `log("warn", "message")` logs at `WARN`
- if there are 2+ args and first arg is known level (`trace`, `debug`, `info`, `warn`, `error`),
  it is treated as level; the rest are stringified and joined with spaces
- if there is at least one extra argument after the message, `log` emits JSON

Output:

- `[LEVEL] message` to stderr
  (`LEVEL` token may be ANSI-colored; honors `FUSE_COLOR=auto|always|never` and `NO_COLOR`)
- JSON logs are emitted as a single stderr line

Filtering:

- `FUSE_LOG` sets minimum level (default `info`)

Structured logging:

- `log("info", "message", data)` emits JSON:
  `{"level":"info","message":"message","data":<json>}`
- if multiple data values are provided, `data` is a JSON array

See also: [Boundary model](#boundary-model), [Scope + constraints](../governance/scope.md), [README](../README.md).
