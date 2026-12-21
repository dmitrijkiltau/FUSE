# RFC 0020: i18n — Locales and Typed Message Catalogs

- Status: Implemented
- Authors: FUSE maintainers
- Created: 2026-12-16
- Updated: 2026-12-20
- Related PRs: N/A
- Related issues: N/A (builds on RFC 0013 `std:` prefix and the asset-import mechanism; independent of RFC 0015)

## Summary

Add a closed, deterministic internationalization surface in two stages:

1. **`std:i18n`** — an opaque `Locale` type that can only be created at a boundary
   (`I18n.parse`, `I18n.negotiate`, `I18n.from_request`), plus a fixed cardinal plural-rule table.
2. **Typed message catalogs** — per-locale JSON catalogs declared in `fuse.toml` and imported as a
   module whose exports are ordinary typed functions, one per message key. Missing keys, missing
   locales, and placeholder mismatches between locales are compile-time errors.

No ICU message syntax, no locale-aware number/date formatting, no runtime catalog loading.

## Motivation

`1.3.0` made server-rendered HTMX apps practical (`form T`, `std:htmx`, escaped HTML output).
The first thing a real server-rendered app needs after that is more than one UI language. Today
FUSE has no locale concept anywhere in the repo (spec, guides, examples, runtime).

What a user can build today with existing primitives:

- load a catalog via `import De from "./de.json"` (load-time, immutable runtime value)
- pick a language from `request.header("accept-language")` or `request.cookie("lang")`
- look strings up in a `Map<String, String>`

What breaks down:

| Gap | Consequence today |
|---|---|
| Catalog is a dynamic JSON value | a missing or misspelled key is `null` at runtime, not a compile error |
| No placeholder substitution at runtime | `"Hello ${name}"` interpolation only works on literals in source; a catalog string cannot be filled |
| No plural rules | every app hand-writes `if n == 1` per language |
| `Accept-Language` parsing | every app re-implements q-values and fallback, differently |
| No guarantee all locales define the same keys with the same placeholders | drift is found by users, not by `fuse check` |

This is a boundary problem in the charter's sense: a locale tag arrives from an untrusted HTTP
header or cookie and must be validated into a typed value before it reaches application code, the
same way `body T` and `form T` validate payloads.

## Non-goals

- ICU MessageFormat or any general message DSL (select, nested plurals, gender, ordinal).
- Locale-aware number, currency, date, or time-zone formatting (see Open questions).
- Runtime catalog loading, hot-reload of catalogs in production, or user-defined catalog loaders.
- Rich text / markup inside messages. Messages are plain `String`; markup belongs in components and
  slots. HTML rendering escapes message output like any other text (`1.3.0`).
- Bidi, collation, normalization, transliteration.
- Translation-management tooling (extraction, XLIFF/PO import/export).

## Detailed design

### 1. Configuration

```toml
[i18n]
default = "en"
locales = ["en", "de"]

[i18n.catalogs]
app = "i18n/app"        # directory containing one <locale>.json per configured locale
```

- Locale tags are restricted to `language` (2–3 ASCII letters) or `language-REGION` (REGION is 2
  ASCII letters), for example `de`, `de-AT`. Case is normalized (`de-at` becomes `de-AT`).
  Anything else, a duplicate, an empty `locales`, or a bad `cookie` fails config validation with
  `FUSE_I18N_CONFIG`.
- Every tag in `locales` must have a plural-rule entry in the runtime table (section 4); otherwise
  `FUSE_I18N_LOCALE_UNSUPPORTED` at check time.
- `default` must be a member of `locales`.
- The section is validated where `std:i18n` is imported, so a project that never imports it is
  unaffected by an `[i18n]` section.

### 2. `std:i18n` (stage 1)

```fuse
import I18n from "std:i18n"
```

`Locale` is a type exported by the module (`I18n.Locale`, or `import { Locale } from "std:i18n"`),
not a global name, so a user type called `Locale` does not collide. It has no literal form and no
constructor other than the functions below, so every `Locale` in a running program is a configured
one: building one by hand (`I18n.Locale(tag=...)`) is `FUSE_I18N_LOCALE_LITERAL`. (As implemented,
`Locale` is a one-field record in a generated module and the compiler forbids constructing it
outside that module; see "Decisions".)

| Function | Signature | Notes |
|---|---|---|
| `I18n.default()` | `() -> Locale` | the configured default |
| `I18n.parse(tag)` | `(tag: String) -> Locale?` | exact match against configured tags (case-insensitive on input, canonical casing on output); `null` if not configured |
| `I18n.tag(l)` | `(l: Locale) -> String` | canonical tag, for `<html lang=...>` and cookies |
| `I18n.negotiate(header)` | `(header: String?) -> Locale` | pure; parses an `Accept-Language` value, see below |
| `I18n.from_request()` | `() -> Locale` | route handlers only; cookie `lang`, then `Accept-Language`, then default |
| `I18n.locales()` | `() -> List<Locale>` | configured order |

Negotiation (`negotiate`), fully specified so both backends agree:

1. A `null` or empty header yields the default.
2. Split on `,`; each entry is `tag[;q=value]`. `q` defaults to `1`; an unparsable or out-of-range
   `q` drops the entry. `q=0` also drops it ("not acceptable", RFC 9110). `q` is `0` or `1`
   optionally followed by `.` and one to three digits. `*` is ignored. Other `;` parameters are
   ignored.
3. Order by `q` descending, ties by position in the header.
4. For each entry, in order: exact configured-tag match, else the configured tag equal to the
   entry's language subtag (`de-CH` matches configured `de`), else the first configured tag with
   that language (`de` matches the first configured `de-*` in configured order; so does `de-CH`
   when only `de-AT` is configured). Matching ignores case.
5. First match wins; no match yields the default.

`from_request` reads the cookie named by `[i18n] cookie` (default `lang`) through the same path as
`request.cookie`; a cookie value that does not `parse` is ignored (no error). `from_request` and
anything touching `request.*` require route-handler scope and `requires network`, with
`FUSE_I18N_WRONG_CONTEXT` when called elsewhere (same pattern as `FUSE_HTMX_WRONG_CONTEXT`).
`negotiate`, `parse`, `tag`, `default`, `locales` are pure and valid anywhere, so CLI programs and
tests can use them. Route-handler scope is enforced the way `std:htmx` enforces it: the calling
module must declare `requires network`.

Persisting a choice stays with existing primitives, for example
`response.cookie("lang", I18n.tag(locale))`. The module does not set cookies itself.

### 3. Typed catalogs (stage 2)

Catalog files are JSON objects. A value is either a string or a plural object.

```json
{
  "greeting": "Hallo ${name}!",
  "inbox": {
    "one": "${count} Nachricht",
    "other": "${count} Nachrichten"
  },
  "save": "Speichern"
}
```

Import:

```fuse
import App from "i18n:app"

fn header(l: I18n.Locale, user: String) -> String:
  return App.greeting(l, user)

fn inbox_label(l: I18n.Locale, n: Int) -> String:
  return App.inbox(l, n)

fn save_label(l: I18n.Locale) -> String:
  return App.save(l)
```

(As implemented: `Locale` is `I18n.Locale`, and arguments are positional; see "Decisions".)

Semantics:

- `import X from "i18n:<name>"` resolves `<name>` through `[i18n.catalogs]`. `i18n:` is a second
  reserved built-in prefix, in the same closed-set spirit as `std:` (see Open questions for the
  alternative of reusing a directory import).
- The module exports one function per top-level key. The first parameter is always `Locale`.
- Placeholders `${ident}` become additional `String` parameters, named after the placeholder and
  ordered by name. The set of placeholders of a key must be identical in every locale; the
  **default locale defines the signature**.
- A plural object requires `other` and allows any subset of the CLDR categories
  `zero | one | two | few | many | other`. It adds a required `count: Int` parameter, and each form
  may also use `${count}`. One plural dimension per message; nesting is rejected.
- Placeholder substitution is literal. A placeholder value is never re-scanned for `${...}`, and
  the result is a plain `String` (escaped by HTML rendering like any other text).
- `$$` in a catalog string produces a literal `$`; a `$` followed by anything else is itself. An
  unterminated or malformed `${` is a check error.
- Catalogs are loaded and validated during load/check, like imported assets, and are embedded in
  AOT binaries; no runtime file reads.

Check-time diagnostics (JSON diagnostics output, same style as existing codes):

| Code | Trigger |
|---|---|
| `FUSE_I18N_LOCALE_UNSUPPORTED` | configured locale has no plural-rule entry |
| `FUSE_I18N_CATALOG_MISSING` | no `<locale>.json` for a configured locale |
| `FUSE_I18N_KEY_MISSING` | key present in the default locale but absent in another (or the reverse) |
| `FUSE_I18N_PLACEHOLDER_MISMATCH` | placeholder sets differ between locales for a key |
| `FUSE_I18N_PLURAL_FORM` | missing `other`, unknown category, a category the locale never produces, or nested plural |
| `FUSE_I18N_SYNTAX` | malformed `${`, invalid placeholder identifier, non-string/non-object value |
| `FUSE_I18N_WRONG_CONTEXT` | `I18n.from_request` outside route handler scope |
| `FUSE_I18N_CATALOG_UNKNOWN` | `i18n:<name>` is not declared in `[i18n.catalogs]` |

Implementation note (non-normative): the existing precedent is that generic callables are
monomorphized in the frontend before interpreter and native lowering. Catalog modules can follow
the same route — frontend desugaring into plain function declarations plus embedded tables — so
no backend needs catalog-specific code and parity follows from existing lowering.

### 4. Plural rules

The runtime carries a fixed table `locale -> (Int -> category)` derived from CLDR cardinal rules
for integer operands, with the CLDR version pinned in the RFC's implementation PR.

Initial supported set: `en`, `de`, `nl`, `es`, `it`, `ja`, `ko`, `zh`. Regions inherit the language
rule. Checked against CLDR 49 (`cldr-core/supplemental/plurals.json`, 2026-12-20):

| Language | Categories | Rule for an integer `n` |
|---|---|---|
| `en`, `de`, `nl` | `one`, `other` | `one` if `n = 1` |
| `es`, `it` | `one`, `many`, `other` | `one` if `n = 1`; `many` if `n != 0` and `n % 1000000 = 0` |
| `ja`, `ko`, `zh` | `other` | always `other` |

The draft assumed `es` and `it` need only `one`/`other`. Since CLDR 42 they also have `many`
(whole millions), so catalogs for those languages may, and in CLDR terms should, provide a `many`
form; the stage 2 `FUSE_I18N_PLURAL_FORM` check must accept it.

`count` is an `Int`; negative values use their absolute value. Languages with `few`/`many`
(Slavic, Arabic, …) and French (where CLDR `one` covers 0 and 1 and `many` applies to large
round numbers) are deliberately deferred and are added by amending this table in a later RFC,
each with parity tests.

### 5. Charter compliance

| Charter item | Assessment |
|---|---|
| Boundary-centric development | `Locale` can only enter through validated boundary functions |
| Deterministic cross-backend semantics | all functions are pure except `from_request`; plural table and negotiation are fully specified |
| No hidden behavior in `spec/` | everything above lands in `spec/fls.md` and `spec/runtime.md` |
| Closed-set conveniences only | `.json` catalogs only, fixed prefix, no loader/plugin API, no reflection |
| Will-Not-Do list | no generics, macros, loaders, or runtime reflection introduced |

## Alternatives considered

### A. Typed catalogs (this RFC, stage 2)

Strongest fit with the boundary-first identity: a missing translation is a compile error, and
placeholders are type-checked at call sites. Costs: a new reserved import prefix, config keys,
frontend desugaring, LSP completion/hover for generated functions.

### B. Runtime lookup with a lint

Keep `import De from "./de.json"` and add only functions in `std:i18n`:

```fuse
I18n.t(De, "greeting", {"name": user})
I18n.plural(De, "inbox", n)
```

plus `fuse check --i18n` comparing catalogs and checking string-literal keys at call sites.

- Pro: no new import prefix, no codegen, smallest surface, ships quickly.
- Con: keys stay strings; any non-literal key defeats the lint; placeholders are an untyped
  `Map<String, String>`; the default-vs-other-locale contract is a lint, not part of the language.
- Con: if B ships first, A introduces a second way to do the same thing and B's API must then be
  either kept forever or deprecated.

### C. Do nothing and document the userland pattern

Cheapest, but every app re-implements `Accept-Language` parsing and plurals, and the typing gap
remains. Rejected as the end state; it is the status quo.

### D. Full ICU MessageFormat

Rejected: large surface, runtime parser, hard to keep identical across backends, and it conflicts
with the closed-set principle.

### Recommendation

Do stage 1 (`std:i18n` core: `Locale`, `negotiate`, `from_request`, plural table) first. It is
needed by both A and B, has no design risk, and is independently useful. Decide A versus B for the
catalog layer after stage 1 is in use; this RFC proposes A.

## Compatibility and migration

- Fully additive. `i18n:` and `[i18n]` are new; programs without them are unaffected.
- `i18n:` becomes a reserved import prefix; any existing relative or `dep:` import literally named
  with that prefix would need to be renamed (expected: none).
- Existing hand-rolled catalogs keep working; migration is moving JSON files into the catalog
  directory and replacing map lookups with generated functions.

## Test plan

- `negotiate`: q-value ordering, ties, `*`, malformed `q`, region-to-language matching, no match,
  empty/null header, mixed case.
- `parse`/`tag` round-trips and canonical casing.
- `from_request`: cookie wins over header, invalid cookie ignored, `FUSE_I18N_WRONG_CONTEXT` outside
  route scope.
- Plural table: boundary values (0, 1, 2, 5, 11, 21, 100, 1000001, negative) per supported locale.
- Catalog diagnostics: one failing fixture per `FUSE_I18N_*` code.
- Substitution: `$$`, adjacent placeholders, placeholder value containing `${x}` stays literal,
  Unicode values, empty strings.
- Parity: all of the above on AST, native, and AOT; catalogs embedded in AOT with no runtime file
  access (run the binary from an empty directory).
- HTML: message containing `<` renders escaped through components.
- LSP: completion, hover, and go-to-definition for catalog functions.
- Example: `examples/notes-htmx/` gains a second locale and a language switch.

## Documentation updates

- `spec/fls.md`: `i18n:` import resolution, opaque `Locale` type, generated function signatures.
- `spec/runtime.md`: `std:i18n` API, negotiation algorithm, plural table, catalog format,
  diagnostics.
- `guides/i18n.md` (new); cross-links from `guides/htmx.md`.
- `README.md`, `CHANGELOG.md`, `rfcs/README.md` index.
- `governance/scope.md`: list i18n as in-scope for server-rendered apps with the non-goals above.

## Risks

| Risk | Likelihood | Mitigation |
|---|---|---|
| Plural table contains an error | Medium | pin CLDR version; table-driven tests per locale; restrict initial locale set |
| Scope creep toward number/date formatting | High | explicit non-goal; separate RFC with its own parity story (time zones, rounding) |
| Second reserved prefix is seen as loader surface | Medium | fixed prefix, JSON only, config-declared names; reviewed against the charter filter |
| Positional `Locale` first parameter is noisy at every call site | Medium | components can take `Locale` once and pass it down; revisit an implicit-context design later, not in this RFC |
| Generated functions confuse LSP and diagnostics | Medium | desugar in the frontend with source spans pointing at the catalog key |
| Placeholder-as-`String` pushes number formatting to callers | Low | acceptable until a formatting RFC exists |

## Rollout plan

1. RFC accepted.
2. Stage 1: `std:i18n` core, config parsing, plural table, diagnostics, tests, LSP completion.
3. Stage 2: `i18n:` catalogs, check-time validation, frontend desugaring, AOT embedding.
4. Guide and example update; changelog.
5. Completion criteria: parity gate green on all three backends; `notes-htmx` runs in two locales
   with a failing build when a key is removed from one catalog.

## Open questions

1. ~~`i18n:` prefix versus a directory import.~~ Decided: the `i18n:` prefix, as proposed. The
   catalog directories are named in `fuse.toml`, so the import cannot name an arbitrary path.
2. ~~Whether member calls on an imported module accept named arguments.~~ Checked on 2026-12-20:
   they do not. `Lib.greet("en", name = "x")` fails (`unknown type Lib.greet` on the AST backend,
   `unknown struct type` on native) because the call is parsed as a struct literal. This blocks
   stage 2 as written (`App.greeting(l, name = user)`). Plain function calls have no named
   arguments either (`greet("en", name = "x")` fails the same way), so this is a language gap, not
   a module rule. Decided: stage 2 uses positional parameters (see "Decisions"). Update: RFC 0021
   added named arguments, and catalog functions accept their placeholders by name
   (`App.greeting(l, name = user)`).
3. ~~Whether `Locale` should be usable as a route parameter, `query`, or `form` field type.~~
   Decided: no (decision 18). Use a `String` and `I18n.parse`.
4. Cookie attributes for the language cookie (path, SameSite, expiry) belong to a general
   `response.cookie` question and are not decided here.
5. Number and date formatting: a separate RFC, probably starting with decimal/thousands separators
   and per-locale date patterns on top of the existing UTC-only `time.format`.
6. Fallback chain beyond `locale -> default` (for example `de-AT -> de -> default`) as an explicit
   per-locale config instead of the fixed language-subtag rule.
7. Whether catalogs may carry a `@description` style metadata key for translators; deliberately out
   of scope here.

## Decisions

Made when stage 1 was accepted and implemented (2026-12-20):

1. **Stage 1 first.** The recommendation above stood: ship `std:i18n` core first and decide A
   versus B for catalogs once it is in use. Stage 2 followed the same day (decision 9).
2. **Implementation.** `std:i18n` is a virtual module like `std:htmx`, generated at load time from
   the validated `[i18n]` section, so the configured locales are source literals and AST, native
   and AOT share it with no backend-specific code. The two string-heavy operations (`parse`,
   `negotiate`) are the internal builtins `i18n.parse` / `i18n.negotiate` in `runtime_tooling.rs`;
   using them outside the module is `FUSE_I18N_INTERNAL`.
3. **`Locale`** is a type exported by the module rather than a global opaque built-in. (Superseded by [RFC 0022](0022-locale-boundary-scalar.md): it is now a built-in scalar with a plain-string wire shape and `FUSE_I18N_LOCALE_LITERAL` is retired.) Closedness
   is enforced twice: `FUSE_I18N_LOCALE_LITERAL` at compile time, and a regex refinement on its
   one field listing the configured tags, so boundary decoding (`body`, `form`, config) rejects an
   unconfigured value with `validation_error`. Open question 3 stays open: a `Locale` in a boundary
   type is accepted but has the wire shape `{"tag": "de"}`, not a plain string. Untyped
   `json.decode(text)` does not validate refinements for any type (checked 2026-12-20), `Locale`
   included. Decided (item 20): that is by design, not a gap.
4. **Added diagnostics:** `FUSE_I18N_CONFIG`, `FUSE_I18N_LOCALE_LITERAL`, `FUSE_I18N_INTERNAL`.
5. **Negotiation details** the draft left open: `q=0` drops the entry; `q` follows the RFC 9110
   qvalue grammar; a configured tag equal to the entry's language is preferred over a regional one.
6. **Plural table** pinned to CLDR 49 and corrected for `es`/`it` (see section 4).
7. **Open question 1** (`i18n:` prefix versus directory import) is deferred to stage 2.
8. **Open question 4** (cookie attributes): unchanged; `response.cookie` currently emits
   `Path=/; HttpOnly; SameSite=Lax`.

Made when stage 2 was implemented (2026-12-20):

9. **Stage 2 follows the recommendation: alternative A** (typed catalogs). Alternative B (a runtime
   lookup with a lint) was not built, so there is no second way to do it to deprecate later.
10. **Parameters are positional**: `locale`, then `count` for a plural, then the other placeholders
    sorted by name. Reordering the words of a message does not change its signature. Named
    arguments are not added by this RFC (RFC 0021 later added them; catalog calls may use names).
11. **A catalog module imports `std:i18n`** and uses its `Locale`; the generated function takes
    `I18n.Locale`. Keys are function names: identifiers that are not keywords (`delete` and `post`
    are taken) and not `i18n`, `I18n`, `locale`, `locale_tag`, `category`. Placeholder names follow
    the same rule.
12. **Plural forms** a locale can produce but a file omits fall back to `other`. A placeholder set
    for a plural is the union over its forms, so a `one` form may omit `${count}` or a name the
    `other` form uses.
13. **Diagnostics** point at the catalog file and key. When any problem exists the importer sees
    the default locale's signatures only, so a catalog error does not become errors at every call.
    Added `FUSE_I18N_CATALOG_UNKNOWN`.
14. **A lone `$`** is a literal `$` (`"costs $5"`); only `$$` and `${` are special.
15. **Caches.** `fuse` hashes catalog files as inputs of its check and IR caches. Without that, a
    catalog edit with no source edit was served from the cached check.
16. **JSON strings.** `fuse-rt`'s JSON decoder turned each non-ASCII byte into a Latin-1 character
    and rejected surrogate-pair escapes, which broke every catalog with an umlaut. Fixed in the
    same change; it also corrects `json.decode`, JSON asset imports and request bodies.
17. **Editor support.** The language server completes catalog members, shows a catalog function's
    signature and every locale's message on hover, and jumps from a call to its key in the
    default-locale file (`i18n/app/en.json`). The default-locale file stands in for the virtual
    module in the workspace index. Rename of a catalog function is refused: a key is in one file
    per locale. Hover on `std:i18n` (and `std:htmx`) members shows the signature and a short
    description, taken from `##` doc comments in the generated module source; the module has no
    file, so references, rename and workspace symbols skip it; go-to-definition is item 20.
18. **Open question 3 is decided: no `Locale` route parameter, query or form field.** (Superseded by [RFC 0022](0022-locale-boundary-scalar.md), which makes `{lang: Locale}` valid.) Route
    parameters are scalar, and `Locale` is a record so that it cannot be forged; a
    `{loc: I18n.Locale}` route is the existing error `unsupported route param type I18n.Locale`.
    Read the tag as a `String` and validate it with `I18n.parse(tag)`, which returns `Locale?`
    (`guides/i18n.md`). A `Locale` inside a `body` type keeps the wire shape `{"tag": "de"}`. Making
    `Locale` a refined `String` would let a literal stand in for one and change how it is built;
    that is a type-system change for its own RFC: [RFC 0022](0022-locale-boundary-scalar.md)
    proposes a built-in scalar instead.
19. **Remaining open questions** (4 cookie attributes, 5 number/date formatting, 6 fallback
    chains, 7 translator metadata) stay out of scope, as the non-goals say.

20. **Two recorded gaps closed.** (a) Untyped `json.decode(text) -> Value` stays unvalidated: it
    has no target type, so there is no refinement to check; a typed boundary (`body T`, `form T`,
    config) is where refinements run. `spec/runtime.md` already says so; no code change. (b)
    Go-to-definition on a `std:` member, or on the `"std:..."` import path, writes the generated
    module source to `.fuse-cache/std/std-<name>.fuse` and returns that file (members at their
    declaration, the import path at line 1). References, rename and workspace symbols still skip the
    module. The file is regenerated when its text differs; editing it changes nothing.

## Decision log

- 2026-12-16: Proposed (draft)
- 2026-12-20: Accepted; stage 1 (`std:i18n` core) implemented.
- 2026-12-20: Stage 2 (typed catalogs) implemented with positional parameters; Implemented.
- 2026-12-20: Language-server hover and go-to-definition for catalog functions; open question 3 decided.
- 2026-12-21: `json.decode` stays unvalidated by design; go-to-definition opens generated `std:` module source.
