# RFC 0022: `Locale` as a Boundary Scalar

- Status: Implemented
- Authors: FUSE maintainers (draft)
- Created: 2026-12-20
- Updated: 2026-12-20
- Related PRs: N/A
- Related issues: RFC 0020 open question 3 and decision 18

## Summary

Make `I18n.Locale` a built-in, opaque scalar like `Id` and `Email` instead of the record
`type Locale: tag: String(regex(...))` that `std:i18n` generates today. On the wire it is a plain
string (`"de"`). Anywhere a boundary validates a typed value — `body T`, `form T`,
route parameters, `json.decode` into a type — a `Locale` is checked against the
configured `[i18n] locales` and rejected with the usual validation error when it is not one of
them. A `Locale` still cannot be written as a literal or built from a `String`; the ways to get
one stay `I18n.parse`, `I18n.negotiate`, `I18n.from_request`, `I18n.default` and the boundary.

## Motivation

RFC 0020 made `Locale` a record so that a value could only be one of the configured locales
without adding a type to the language. That cost three things.

| Gap today | Consequence |
|---|---|
| Wire shape is `{"tag": "de"}` | a JSON body field or a stored value of type `Locale` looks nothing like what clients send; `{"locale": "de"}` is rejected |
| Not a usable route or form type: `{lang: I18n.Locale}` is rejected (`unsupported route param type`), and `{lang: Locale}` with a named import passes `fusec --check` although a record cannot be read from a path segment (the runtime behavior was not checked) | `/{lang}/notes` and a language `<select>` need a `String` plus `I18n.parse` plus a branch for `null`, in every handler |
| `l.tag` is public | code reaches into the record; the field name becomes API |
| Forgery is blocked by a regex refinement plus the `FUSE_I18N_LOCALE_LITERAL` diagnostic | two mechanisms standing in for one missing type |

A locale arriving in a path, a form or a JSON body is untrusted input that must be
validated into a typed value before it reaches application code. That is the same boundary job
`body T` and `form T` already do, and it is the shape FUSE is built around.

## Non-goals

- User-defined scalar types or type aliases (`type Slug = String(...)`). `Locale` is one built-in
  type, not the first of a family.
- Locale-aware formatting, fallback chains, or per-user preferences (RFC 0020 open questions 4-7).
- Lenient parsing at the boundary. `Accept-Language`, cookies and free-form input stay with
  `I18n.negotiate` / `I18n.parse`, which are written for messy input.
- A new extension point for custom boundary types.

## Detailed design

### 1. The type

`I18n.Locale` is a nominal scalar type exported by `std:i18n`, in the same family as `Id` and
`Email` (`spec/fls.md`, base types). At run time both backends represent it as a string holding a
canonical configured tag, so no backend needs new value kinds.

- Not assignable from or to `String`; `String` and `Locale` do not unify. This is the rule
  `Email` already follows and is what keeps a `Locale` from being forged.
- No literal form. The `FUSE_I18N_LOCALE_LITERAL` diagnostic is retired because there is nothing
  left to forge.
- No field access. `l.tag` becomes an error; `I18n.tag(l)` is the way to read the tag.
- Equality (`==`, `!=`) is defined for two `Locale` values, so `l == I18n.default()` works. No
  ordering.
- `List<Locale>`, `Locale?` and `Map<String, Locale>` work like any other element type.
- String interpolation of a `Locale` is an error; use `I18n.tag(l)`. This keeps "the text of a
  locale" in one place, and can be relaxed later without breaking anyone.

The generated `std:i18n` module declares the type by name; the loader and the checker map that
name to the built-in scalar. A project that never imports `std:i18n` never sees the type, and a
user type named `Locale` in another module is unaffected, as today.

### 2. The boundary

A `Locale` is valid at a boundary when its text is exactly one of the configured tags, with the
configured casing (`de`, `de-AT`). Anything else is a validation failure for that field, reported
in the existing validation error shape for the entry point (`400` for HTTP, the same path and code
as a failed refinement). Matching is strict: `DE` or `de-at` are rejected. Leniency lives in
`I18n.parse`, which exists for input that is not under the program's control.

| Entry point | Behavior |
|---|---|
| `body T` / `form T` field of type `Locale` or `Locale?` | JSON string / form value, validated; `null` / missing follows the field's optional and default rules |
| route parameter `{lang: Locale}` | path segment validated; a segment that is not a configured tag is reported the way an invalid `Int` parameter is today |
| `json.decode` into a type with `Locale` fields | validated; the untyped decode (`JsonValue`) is unaffected |
| `json.encode` | a JSON string holding the tag |
| config and environment values (`env`) | out of scope; they stay `String` |

Because the validator needs the configured set, the generated module embeds it with the program,
exactly as it embeds the locale list today. AST, native and AOT builds therefore validate against
the same set with no file access at run time.

### 3. OpenAPI

A `Locale` field is documented as `type: string` with `enum: [<configured tags>]`. The enum is the
configured list in configured order.

### 4. Catalog functions

The first parameter of every catalog function stays `I18n.Locale`. Nothing changes for callers
except that the argument can now come straight from a route parameter:

```fuse
import { Locale } from "std:i18n"
import App from "i18n:app"

service Web at "/":
  get "/{lang: Locale}/inbox" -> String:
    return App.inbox_title(lang, count = 3)
```

Route parameter types are written as a single identifier (`{id: Int}`), so the type is imported by
name. `{lang: I18n.Locale}` is accepted too (decision log, open question 5).

### 5. Why not the alternatives

See "Alternatives considered". The short version: a named refined `String` needs a type-alias
feature the language does not have, and would let any string literal stand in for a `Locale`.

## Alternatives considered

### A. Built-in nominal scalar (this RFC)

Matches the `Id` / `Email` precedent, keeps the plain-string wire shape, reuses the existing rule
that a `String` is not an `Email`. Cost: one more built-in type, plus its boundary hook.

### B. Refined `String` alias

`type Locale = String(regex("^(en|de)$"))` would be the smallest change in the type system, but
the language has no type aliases (a `type X = Y` declaration is only the `without` derivation), so
this needs a new language feature first. It would also be forgeable: refinements are checked at
boundaries and struct construction, and a plain `String` is assignable to a refined `String`
(`is_assignable_with_refined`), so `let l: Locale = "xx"` would reach application code unless a
second mechanism is added. This is the situation RFC 0020 was written to avoid.

### C. Keep the record, add a wire codec

Declare that the record `{tag}` encodes as a bare string. This needs a per-type codec hook, which
is the extension surface the charter rules out, and leaves `l.tag` public.

### D. Status quo

Works today with a `String` plus `I18n.parse`. Acceptable for one `?lang=` parameter, wearing for
an app with locales in routes, forms and stored records, and it keeps the awkward wire shape.

## Compatibility and migration

- `std:i18n` is unreleased (1.5.0), so this lands before anyone depends on the record shape.
  Still, it is breaking relative to the 1.5.0 development branch: `l.tag` and `Locale(tag = ...)`
  stop compiling.
- Migration: replace `l.tag` with `I18n.tag(l)`. Hand-written `Locale(tag = "...")` was already an
  error (`FUSE_I18N_LOCALE_LITERAL`).
- Stored or transmitted `{"tag": "de"}` values, if any exist, decode to a validation error; the
  new shape is `"de"`.
- Programs that do not use `Locale` as a boundary type are unaffected.

## Test plan

- Sema: `String` is not assignable to `Locale` and the reverse; `l.tag`, `Locale(...)`, and
  interpolation are errors; equality works; `Locale?`, `List<Locale>`.
- Boundary, on AST, native and AOT: `body`, `form`, route parameter and `json.decode`
  accept every configured tag and reject `DE`, `de-at`, `xx`, empty, and a JSON number; `null` and
  missing fields for `Locale?`.
- Encoding: `json.encode` produces a string; OpenAPI shows the enum.
- Catalogs: a route parameter feeds a catalog function directly.
- `I18n.parse`, `negotiate`, `from_request` still return values the boundary accepts.
- LSP: hover shows `Locale`, completion on `I18n.` is unchanged, `.tag` is flagged.
- AOT: run from an empty directory; the configured set is embedded.
- Example: `examples/notes-htmx/` takes the locale from the route instead of a string plus `parse`.

## Documentation updates

`spec/fls.md` (base types, nominal scalars), `spec/runtime.md` (`std:i18n`, boundary validation,
OpenAPI), `guides/i18n.md`, `guides/reference.md`, `CHANGELOG.md`, `rfcs/README.md`, and RFC 0020
decisions 3 and 18 get a pointer to this RFC.

## Risks

| Risk | Likelihood | Mitigation |
|---|---|---|
| A third scalar-like type whose valid set depends on project config makes the checker config-aware | Medium | the set is embedded in the generated module, not read by the checker; the checker only knows the type name |
| Strict matching surprises clients that send `de-at` | Medium | documented; lenient input goes through `I18n.parse`; relaxing later is compatible, tightening is not |
| People ask for the same for other config-driven enums | Medium | explicit non-goal; a general mechanism would be its own RFC |
| Interpolation ban is irritating | Low | one function call; can be relaxed later |

## Open questions

1. Whether to allow `"${l}"` to yield the tag. Banned here to keep one way to read it.
2. How the embedded set reaches the boundary validator: as a refinement-like descriptor on the
   type, or through the module's generated code. An implementation choice, not visible to users,
   but it decides how much of `validate`/`decode` changes in each backend.
3. Whether `Locale` may be a `Map` key. Today only `String` keys are documented; this follows
   whatever `Id` does.
4. Whether a path segment that is not a configured locale should be a `400` or a `404`. This
   follows how an invalid `Int` parameter is reported unless a localized-routes use case argues
   for `404`. There is also no typed query-parameter boundary in the language today; if one is
   added, `Locale` follows the same rules.
5. Whether route parameter types should accept module-qualified names (`I18n.Locale`). Decided: yes, for `Locale` only (see the decision log).

## Decision log

- 2026-12-20: Proposed (draft).
- 2026-12-20: Accepted and implemented.
  - Open question 1: interpolation stays an error; `I18n.tag(l)` is the one way to read the text.
  - Open question 2: the generated module still declares `type Locale` with one field refined to
    the configured tags. It carries the set and gives the name something to export and resolve.
    The checker maps it to the scalar `Ty::Locale`; the backends never see it. `frontend/
    locale_desugar.rs` (run at the end of `desugar_registry`, so both backends and AOT get it)
    rewrites every `Locale` type reference to `String(regex("^(en|de)$"))`, drops the declaration,
    and rewrites `{lang: Locale}` in route paths to `{lang: Locale(en|de)}`, which
    `runtime_types::route_param_type_ref` turns into the same refined type. Boundary validation is
    therefore the existing refinement path, identical on AST, native and AOT, with no new value
    kind. Inside `std:i18n` alone, `String` converts to and from `Locale`; that is how its
    functions build values.
  - Open question 3: not specified; `Map` keys keep following `String`-only keys.
  - Open question 4: an unconfigured path segment is a `400` with the parameter name as path, like
    a failed refinement. A `404` can be chosen later without changing callers.
  - Open question 5: decided afterwards, yes for `I18n.Locale` only. Sema accepts a module-qualified
    route parameter type when it resolves to `Locale` (any other qualified type is still
    `unsupported route param type`); `locale_desugar` rewrites `{lang: I18n.Locale}` like
    `{lang: Locale}`.
  - A failed boundary check reports `value must be one of: en, de` instead of the refinement
    message. `runtime_types::regex_mismatch_message`, used by all backends, produces it for any
    regex of the form `^(a|b)$` (letters, digits, `-`, `_`), which is what `Locale` becomes; every
    other regex keeps `value does not match regex ...`.
  - `form T` routes are not bound by the AST interpreter at all (independent of this RFC), so the
    form cases are tested on native.
