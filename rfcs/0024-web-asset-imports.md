# RFC 0024: Web Asset Imports (CSS and JS)

- Status: Accepted
- Authors: FUSE maintainers (draft)
- Created: 2026-12-20
- Updated: 2026-12-20
- Related PRs: N/A
- Related issues: asset-pipeline review of 1.4.0/1.5.0 (see "Baseline fixes")

## Summary

Let a program import stylesheets and scripts the way it already imports `.md` and `.json` files:

```fuse
import Style from "./style.css"
import App   from "./app.js"
import Logo  from "./logo.svg"

fn page() -> Html:
  return html():
    head():
      link(rel="stylesheet" href=Style.url integrity=Style.integrity)
    body():
      div(): html.raw(Logo.text)        # inline SVG
      script(src=App.url type="module")
```

The import is checked at load time (a missing or misspelled file is a compile error), yields an
`Asset` value with a content-hashed public URL and a Subresource Integrity digest, and embeds the
file's bytes in the program. The runtime serves every imported asset itself, from memory, at its
hashed URL with immutable caching. This works the same on the AST backend, the native backend and
AOT binaries, and needs no `FUSE_STATIC_DIR` and no `FUSE_ASSET_MAP`.

FUSE still does not compile, bundle, minify or parse CSS or JS. It checks that the file exists,
fingerprints it, ships it and serves it.

## Motivation

Today a stylesheet or script reaches a page in one of two unchecked ways: a hand-written string
(`link(rel = "stylesheet", href = "/style.css")`) or `asset("style.css")`, which looks the path up
in `FUSE_ASSET_MAP` and otherwise returns `/style.css` unchanged. `asset("stlye.css")` passes
`fuse check`, and the page ships with a dead link. The hashed name is produced by a separate
`fuse build` step (`[assets] hash = true`) that is configured in `fuse.toml`, not visible in the
program, and not embedded in AOT binaries.

FUSE's selling point is that the compiler knows the whole program. Asset imports are the smallest
step that extends that knowledge to the files a page depends on, and they reuse an existing
mechanism (the `.md`/`.json` imports, `FUSE_ASSET_MISSING` diagnostics, load-time reading,
no runtime file I/O).

### Baseline fixes (shipped alongside, not part of the contract here)

A review of 1.4.0 found problems in the existing static-file path. Checked against the 1.5.0
branch:

| Problem | Status |
|---|---|
| `html()` responses have no `<!DOCTYPE html>` (quirks mode) | Fixed: a route response whose root is `<html>` gets it; fragments and `html.render` are unchanged |
| `.svg`, `.mjs`, `.map`, `.webmanifest`, `.xml` served as `text/plain` | Fixed: one content-type table in `runtime_assets.rs` |
| `hash = true` renames the source CSS, so a second build fails | Fixed: the hashed file is a copy; the source stays |
| Binary static files (PNG, WOFF2, WASM) are not served | **Open.** Static files are read with `read_to_string` and every response is a `String` on both backends, so a binary file falls through to `404`. Serving bytes needs a byte-capable response type in both servers and the request-id/metrics wrappers |
| AOT binaries carry no `FUSE_STATIC_DIR` files | Unchanged; imports (this RFC) are the way to embed files |

The first three are bug fixes (the doctype also changes bytes on the wire, noted in the spec and
changelog). The binary-file gap is why this RFC keeps imports to UTF-8 text formats.

## Non-goals

- Compiling or bundling: no TypeScript, JSX, Sass, minification, tree-shaking, or JS module
  resolution. Generated files (Tailwind, esbuild) are produced by the existing
  `[assets.hooks] before_build` hook and then imported like any other file.
- Rewriting references *inside* assets. `url(...)` in CSS and `import ... from "./x.js"` in JS keep
  their text. Because the URL is hashed, relative references between assets do not work; use
  absolute URLs or a bundler (see Risks).
- A CSS DSL or compile-time CSS checking. Native CSS covers nesting and layers.
- Binary assets (`.png`, `.woff2`, `.wasm`, ...). The mechanism is identical, so they are
  candidates for a follow-up (decision 1); this RFC fixes the extension set at `.css`, `.js`,
  `.mjs`, `.svg` (all UTF-8 text).
- Route checking for `hx_*` attributes, safe data embedding in `script()`, Server-Sent Events, and
  WASM. Recorded under "Follow-ups"; each needs its own RFC.
- Replacing `asset(path)` / `FUSE_ASSET_MAP`, which stay for files FUSE does not import.

## Detailed design

### 1. Syntax and resolution

No new syntax. `import Name from "path.ext"` is already the asset-import form (`Name` binds a
value, no named or aliased imports). Resolution (`./`, `root:`, `dep:`) matches ordinary imports.
The extensions `.css`, `.js`, `.mjs` and `.svg` select the web-asset kind; `.md` and
`.json` keep their current meaning. Any other extension keeps today's behavior (resolved as a module path).

### 2. The `Asset` value

The import evaluates to an immutable struct of nominal type `Asset`:

| Field | Type | Meaning |
|---|---|---|
| `url` | `String` | Root-absolute public URL, `<prefix>/<stem>.<hash>.<ext>` |
| `integrity` | `String` | `sha384-<base64>` Subresource Integrity digest of the bytes |
| `text` | `String` | Exact UTF-8 contents (for inline `<style>`/`<script>`) |

- `<hash>` is the first 5 bytes (10 hex digits) of the SHA-256 of the contents, the same length the
  build pipeline uses for hashed CSS today. Equal contents give equal URLs across machines and
  backends.
- `<stem>` is the file name without extension, restricted to `[A-Za-z0-9._-]`; other characters
  become `-`.
- `Asset` has no literal and no constructor. Stage 1 does not let a program name the type (no
  annotation, so an `Asset` cannot be a parameter or a field); the value is used where it is
  imported or its fields are passed on. Naming it through a `std:assets` module, like `Locale` in
  `std:i18n`, is open question 7. Unknown fields (`Style.nope`) are an error.
- **SVG:** a `.svg` import is the same `Asset`. `html.raw(Logo.text)` inlines it, which is what
  `svg.inline("logo")` does at run time from `FUSE_SVG_DIR`; the import checks the file at load
  time and embeds it. `Logo.url` serves it as an `<img src>` (`image/svg+xml`). The file is
  trusted like program source: `html.raw` does not sanitize, so an SVG with `<script>` runs. Only
  import SVGs you control. `svg.inline(path)` is unchanged.
- Invalid UTF-8 fails with `FUSE_ASSET_UTF8` as today; `.css`/`.js` are not parsed.

### 3. Serving

For every web asset imported anywhere in the loaded program, the HTTP runtime serves
`GET` and `HEAD` at `url` with:

- `Content-Type`: `text/css; charset=utf-8`, `text/javascript; charset=utf-8` (`.js` and `.mjs`);
- `Cache-Control: public, max-age=31536000, immutable`;
- the embedded bytes, with no file read at run time.

Any other path under the prefix is `404`; other methods are not served. The prefix is the fixed
`/_assets` (decision 5). It is matched at the server root, before routes and before
`FUSE_STATIC_DIR`, and only when the program imports a web asset; then a `service` route under
`/_assets/` is shadowed. Asset URLs are not routes, so they do not appear in OpenAPI output.

One shared module owns the table of assets, URL construction, content types and header values, and
both backends and the AOT runtime call it (AGENTS.md invariant: no backend-specific semantics). The
existing static-dir content-type table moves into the same module.

### 4. Checks

| Condition | Diagnostic |
|---|---|
| File missing / unreadable | existing `FUSE_ASSET_MISSING` / `FUSE_ASSET_READ` |
| Invalid UTF-8 | existing `FUSE_ASSET_UTF8` |
| Two imports bind different files to the same URL | impossible by construction (hash); same file imported twice shares one entry |
| Route overlaps the assets prefix | not checked (decision 5) |
| Asset import in a function body, `Style` shadowed, wrong form | existing `asset imports only support ...` message |

`asset("stlye.css")` stays unchecked in this RFC (decision 3).

### 5. Backends, AOT and tooling

- Loader: new `ImportedAssetKind::{Css, Js}` and a bytes-plus-digest value; the LSP workspace
  loader (`fuse_lsp/workspace.rs`) has its own copy of `load_asset` and is updated in the same
  change, with a shared helper where the code allows.
- Sema: `ImportKind::AssetCss` / `AssetJs` in `sema/symbols.rs`, type `Ty::Asset` in `sema/check.rs`.
- AST and native lowering build the same struct from the loaded asset; `Style.url` etc. are plain
  field reads. AOT embeds the bytes in the binary (the same way catalogs from RFC 0020 are
  embedded).
- LSP: hover shows the URL and size, completion offers `.css`/`.js` paths in import strings,
  go-to-definition opens the file, rename of the binding works as for other imports. The VS Code
  extension needs no change beyond the LSP.
- `fuse dev`: imported asset paths join the file watcher so edits recompile and reload, producing a
  new hash.

## Alternatives considered

1. **The import is the URL (`String`).** Simplest, and `href = Style` works, but there is nowhere
   to put `integrity` or `text`, and a bare `String` cannot be told apart from any other string by
   later tooling. Rejected; the struct costs three fields.
2. **Keep the `fuse.toml` pipeline (`[assets] css`, `hash`) and only fix bugs.** Keeps assets
   invisible to the compiler: typos stay unchecked, AOT stays without assets, and the hashed name
   still lives outside the program. Rejected as the long-term path, kept as the 1.4.x patch.
3. **Serve from disk at run time, hash at build time.** Two sources of truth (file on disk vs.
   manifest) and the AOT problem remain. Rejected.
4. **A bundler inside FUSE.** Large, language-specific, and outside the scope charter
   (`governance/scope.md`). Rejected; hooks plus imports cover generated files.
5. **Unhashed stable URLs.** No cache busting; makes `immutable` unsafe. Rejected.

## Compatibility and migration

- Source-compatible: a `.css`/`.js`/`.mjs`/`.svg` import is rejected today with
  `FUSE_IMPORT_UNSUPPORTED_EXTENSION`, so no working program changes meaning. The message now lists
  the new extensions. The built-in type is not nameable, so it cannot clash with a user type.
- New reserved server prefix `/_assets`. A service that already serves that path must rename it;
  with no asset imports the prefix is not reserved.
- `[assets] css` / `hash` keep working in this RFC. Deprecating `hash` is stage 3.
- Classification: compatible (additive).

## Test plan

- `asset_imports.rs` (implemented): loader values and content addressing, missing file
  (`FUSE_ASSET_MISSING`), unknown field, AST and native serving parity (`GET`, `HEAD`, stale hash,
  bare name, `POST`, headers, inline SVG, printed values).
- `aot_parity_lock_web_assets_are_embedded` (implemented): the AOT binary serves the asset from an
  empty directory.
- `runtime_assets.rs` unit tests (implemented): base64 vectors, content-addressed URLs, `HEAD`.
- `lsp_web_assets.rs` (implemented): hover, field completion, import-path completion, definition,
  rename.
- `dev_watch_files_include_imported_assets` in `crates/fuse/src/dev.rs` (implemented).
- Still to add: `project_cli` (a `before_build` hook output imported).
- Docs checks: examples in `guides/` compile (`scripts/semantic_suite.sh`).

## Documentation updates

- `spec/fls.md`: asset-import kinds, `Asset` type and fields.
- `spec/runtime.md`: "Imported asset runtime values", asset serving (headers, prefix, precedence),
  the `/_assets` prefix.
- `guides/reference.md` (imports, `[serve]`, std modules); a short "Assets" guide section.
- `CHANGELOG.md` unreleased entry; `rfcs/README.md` index.

## Risks

- **Relative references inside assets break.** `url(font.woff2)` in `style.css` resolves under
  `/_assets/`, and `import "./b.js"` between two hashed files cannot work. Mitigation: documented;
  absolute URLs or a bundler step; an opt-in linter is out of scope.
- **Generated files and `fuse check`.** If the CSS is a build-hook output, a clean checkout fails
  `fuse check` with `FUSE_ASSET_MISSING` until the hook runs. Mitigation: `fuse check` runs the
  hook (to be confirmed; see decision 2).
- **Binary size and memory.** Bytes live in the binary and in memory. Mitigation: assets are
  meant for stylesheets and scripts; a size warning above a threshold (decision 4).
- **Prefix collisions** with user routes: a route under `/_assets/` is silently shadowed until the
  compile-time check (decision 5).
- **Load-time cost** of reading and hashing on every `fuse check`: files are read once per
  process and already cached by the loader's asset map; measure with the lexer start-up numbers
  in mind.

## Rollout plan

1. **Core (implemented):** loader, sema, `Asset` value, shared serving module
   (`runtime_assets.rs`), both backends, AOT embedding (`web_assets` in the IR program), spec and
   tests. Not done: `std:assets` (open question 7). Done: the parity and AOT tests pass and
   `semantic_suite.sh` and `authority_parity.sh` are green.
2. **Tooling (implemented):** hover on the import binding and its uses (type, URL, integrity,
   size, content type), `url`/`integrity`/`text` completion after `Name.`, relative import-path
   completion (module files without extension, directories, and the asset kinds an import accepts),
   definition and rename (already worked), and the `fuse dev` watcher, which now watches every
   imported asset (`.md` and `.json` too). The language server's index fingerprint includes imported
   assets, so a changed file refreshes hover. Done: `lsp_suite.sh` is green.
3. **Cleanup (decided: nothing to do now):** `[assets] hash` and `FUSE_ASSET_MAP` stay. They serve
   files that are linked by `asset("...")` rather than imported, and the copy fix removed their
   worst problem. Binary kinds wait for a byte-capable response type (decision 1). The RFC becomes
   `Implemented` when open question 7 is settled either way.

## Decisions and open questions

Decided on 2026-12-21:

1. **More extensions:** no. Binary kinds (`.png`, `.woff2`, `.wasm`, ...) wait for a byte-capable
   response type (see "Baseline fixes"); then they are a small follow-up, and `.wasm` and fonts
   get their own review of CORS and content types.
2. **`fuse check` and generated assets:** `fuse check` stays side-effect free and does not run
   `before_build`. Importing a generated file in a clean checkout reports `FUSE_ASSET_MISSING`;
   run `fuse build` (or the hook) first. A hint in that message is a possible later polish.
3. **`asset("literal")`:** unchanged. No new warning; `asset()` is for files FUSE does not import.
4. **Size warning:** none for now; add one when someone imports something large.
5. **Prefix and routes:** `/_assets` is reserved only when the program imports a web asset. A
   `service` route under it is then shadowed at run time; no compile-time conflict error and no
   `[serve] assets_path` (`FUSE_ASSET_ROUTE_CONFLICT` and `assets_path` are dropped from this RFC).
6. **`text` is eager:** the contents sit in memory twice (as `text` and as the served body) only
   if the program reads `text`; no lazy variant.

Still open:

7. **Naming the type.** `import Assets from "std:assets"` with `Assets.Asset`, so an `Asset` can be
   a parameter or field. Needs a generated module whose type the checker maps to the built-in
   struct. Not needed until someone writes a function that takes an `Asset`.
8. **Services at a non-root base path** (`service X at "/app"`): the URL is root-absolute and
   served at the server root. Not yet checked against how the runtime matches service paths.

## Follow-ups (separate RFCs, not decided here)

Recorded from the review so they are not lost; none is authorized by this RFC.

- **Route-checked HTMX attributes** (`hx_post="/liek"` fails to compile). Needs an RFC because
  RFC 0013 lists "validation of HTMX attribute values at compile time" as a non-goal.
- **Safe data embedding for scripts** (`html.data(id, value)` emitting escaped JSON), since
  `script()` content is intentionally unescaped.
- **Server-Sent Events**, which first needs response streaming in the server.
- **WASM:** serving third-party `.wasm` is covered by decision 1. Compiling FUSE to WASM is
  not planned (Cranelift is not a WASM backend). A browser playground would run the AST
  interpreter as WASM; the review said RFC 0020 retires that interpreter, but nothing in RFC 0020
  or the other RFCs supports that. Check before relying on it.

## Decision log

- 2026-12-20: Proposed
- 2026-12-20: Accepted (maintainer asked for implementation); stage 1 implemented
- 2026-12-21: Stage 2 (tooling) implemented; baseline static-file fixes shipped; open questions 1-6 decided
