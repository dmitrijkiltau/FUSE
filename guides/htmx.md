# HTMX in FUSE

FUSE treats HTMX as an HTTP-and-HTML pattern, not as a separate runtime mode. You build ordinary
`service` routes, return ordinary `Html`, and use `std:htmx` plus HTML attribute passthrough where
it helps.

See also:

- `../spec/fls.md` for grammar/static semantics
- `../spec/runtime.md` for runtime binding and header behavior
- `reference.md` for the broader language surface

## Core pattern: page or fragment from one route family

The most common pattern is to return a full page for normal navigation and a fragment for HTMX
requests.

```fuse
requires network

import Htmx from "std:htmx"

component NotesList(notes: List<String>):
  return div(id="notes-list"):
    for note in notes:
      div(class="note-row"): note

fn load_notes() -> List<String>:
  return ["First", "Second"]

service Notes at "/notes":
  get "/" -> Html:
    let notes = load_notes()
    if Htmx.is_request():
      return NotesList(notes)

    return html():
      body():
        h1(): "Notes"
        div(
          id="notes-list"
          hx_get="/notes"
          hx_trigger="load"
        )
```

Guideline:

- Keep the fragment boundary explicit. Full-page wrappers stay in the non-HTMX branch; reusable
  fragments become components.

## `std:htmx` API reference

Import:

```fuse
requires network
import Htmx from "std:htmx"
```

Request inspection:

- `Htmx.is_request() -> Bool`
  Reads `HX-Request`.
- `Htmx.is_boosted() -> Bool`
  Reads `HX-Boosted`.
- `Htmx.target() -> String?`
  Reads `HX-Target`.
- `Htmx.trigger_id() -> String?`
  Reads `HX-Trigger`.
- `Htmx.trigger_name() -> String?`
  Reads `HX-Trigger-Name`.
- `Htmx.current_url() -> String?`
  Reads `HX-Current-URL`.

Response directives:

- `Htmx.trigger(event: String)`
  Emits `HX-Trigger`.
- `Htmx.trigger_with(event: String, payload: String)`
  Emits `HX-Trigger` with a JSON payload object when `payload` is valid JSON.
  Invalid JSON is a no-op and produces a warning.
- `Htmx.redirect(url: String)`
  Emits `HX-Redirect`.
- `Htmx.push_url(url: String)`
  Emits `HX-Push-Url`.
- `Htmx.replace_url(url: String)`
  Emits `HX-Replace-Url`.
- `Htmx.refresh()`
  Emits `HX-Refresh: true`.
- `Htmx.retarget(selector: String)`
  Emits `HX-Retarget`.
- `Htmx.reswap(mode: String)`
  Emits `HX-Reswap`.

Constraints:

- `requires network` is mandatory.
- These helpers are valid only in route handlers.

## Typed form submission end to end

Use `form T` when the browser sends `application/x-www-form-urlencoded`.

```fuse
requires network

type NoteForm:
  title: String(1..80)
  done: Bool?

component NoteErrors(message: String?):
  if message == null:
    return div()
  return div(class="errors"):
    message ?? ""

service Notes at "/notes":
  post "/" form NoteForm -> Html!std.Error.Validation:
    let title = form.title
    return div(class="note-row"): title
```

Runtime behavior:

- The request must use `Content-Type: application/x-www-form-urlencoded`.
- Missing or mismatched content type returns `400` with code `form_content_type_mismatch`.
- Missing required fields and scalar coercion failures return `std.Error.Validation`.
- `form` fields use the same refinement validation path as JSON `body` fields.

Struct-shape guidance:

- Good fit: flat `String`, `Int`, `Float`, `Bool`, refined scalar, and optional variants.
- Not supported: nested nominal types, `List` fields, and `Result` fields.

## Public routes and fragment routes

HTMX fragments often should not appear in public API documentation. Mark them with
`@no_openapi`.

```fuse
service Notes at "/notes":
  get "/" -> Html:
    ...

  @no_openapi
  get "/row" -> Html:
    return div(class="note-row"): "fragment"
```

Effects:

- The route still compiles, runs, and type-checks normally.
- `fuse openapi` omits it from generated JSON.
- The built-in docs UI omits it as well.

## HTMX attributes and component passthrough

HTML attribute names normalize `_` to `-`, so HTMX attributes can be written in ordinary FUSE
identifier form.

```fuse
component Button:
  return button(attrs class="btn"):
    children

fn page() -> Html:
  return Button(
    hx_post="/notes"
    hx_target="#notes-list"
    hx_swap="outerHTML"
  ):
    "Create"
```

Notes:

- `hx_post` renders as `hx-post`.
- `attrs` passthrough is the preferred way to let components accept HTMX attributes without baking
  HTMX into the component API.
- Current LSP completion offers common `hx_*` names, but the language/runtime do not validate the
  attribute values.

## Anti-patterns

- Do not add HTMX-specific syntax to the language surface when ordinary attributes and headers are
  enough. The intended extension point is HTML attrs plus `std:htmx`.
- Do not couple reusable components to specific `HX-*` behavior unless that contract is the
  component's purpose. Prefer `attrs` passthrough.
- Do not use `hx_boost` as a substitute for server-owned navigation and route structure. Keep
  pages addressable and renderable without client-side state tricks.
