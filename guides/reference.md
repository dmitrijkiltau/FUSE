# FUSE Language Reference

FUSE is a small, strict language for CLI tools and HTTP services. Every runtime
surface, including config loading, JSON binding, validation, and HTTP routing, is built in and
type-checked. This document is the primary reference for developers and AI agents
learning the language. For normative grammar and runtime semantics see `spec/fls.md`
and `spec/runtime.md`.

---

## Declarations

A FUSE file is a flat sequence of top-level declarations. Order within the file does
not matter for resolution.

```fuse
requires db          # capability gate (compile-time)
requires network

import Auth from "./auth"             # module import
import {verify} from "./crypto_util"  # named import
import Docs from "./README.md"        # asset import (String)
import Seeds from "./seed.json"       # asset import (decoded value)
import Style from "./style.css"       # web asset import (Asset: url, integrity, text)

config App:                           # config block
  port: Int = env_int("PORT") ?? 3000
  db_url: String = env("DATABASE_URL") ?? "sqlite://app.db"

type User:                            # struct declaration
  id: Id
  email: Email
  name: String(1..80)

enum Role:                            # enum declaration
  Admin
  Member(permissions: List<String>)

fn greet(name: String) -> String:    # function
  return "Hello, ${name}!"

service Users at "/api":             # HTTP service
  get "/users/{id: Id}" -> User!NotFound:
    ...

app "api":                            # entry point
  serve(App.port)

migration "create_users":            # DB migration
  db.exec("create table if not exists users (id text primary key, name text)")

test "greet returns greeting":        # test block
  assert(greet("world") == "Hello, world!")

component Card:                       # HTML component (named slot + children)
  slot title: String
  return div(class="card"):
    div(class="card-title"): slot.title
    children
```

---

## Interface Contracts

`interface` declares a named set of member signatures. `impl Interface for Type` declares that a
concrete type satisfies that contract. Interfaces are compile-time contracts; they are not runtime
values or ordinary types.

```fuse
interface Encodable:
  fn encode() -> String
  fn decode(s: String) -> Self!ParseError

type User:
  name: String

impl Encodable for User:
  fn encode() -> String:
    return self.name
  fn decode(s: String) -> Self!ParseError:
    return User(name=s)

fn round_trip(user: User) -> User!ParseError:
  let encoded = user.encode()
  return User.decode(encoded)
```

Rules:

- `interface` names are exportable/importable like `type` and `enum` names.
- `impl` blocks are declarations, but they are not importable by name.
- `Self` is only valid inside interface member signatures and impl member signatures/bodies.
- Instance methods use an implicit immutable `self`; associated methods do not.
- Using an interface name as a normal type or value is a compile-time error.
- Duplicate impls for the same `(interface, target)` pair and orphan impls are rejected.
- An impl target must be a nominal data type (`type` or `enum`).

## Generic Callables and `where`

`fn`, interface members, impl methods, and `component` declarations may carry type parameters and
a trailing `where` clause. All generic dispatch is resolved at compile time through
frontend monomorphization; there is no runtime generic dispatch.

### Generic functions

```fuse
fn round_trip<T>(x: T) -> T where T: Encodable:
  let encoded = x.encode()
  return T.decode(encoded)
```

Call-site type arguments may be supplied explicitly or inferred from value arguments:

```fuse
fn parse_user(text: String) -> User:
  return round_trip<User>(User(name=text))
```

### Generic interface members and impl methods

Interface members and their corresponding impl methods may themselves be generic:

```fuse
interface Mappable:
  fn map<U>(f: fn(Self) -> U) -> U where U: Encodable

impl Mappable for User:
  fn map<U>(f: fn(Self) -> U) -> U where U: Encodable:
    return f(self)
```

Impl methods must match the interface member's generic arity, parameter types, return type, and
`where` constraints exactly after substituting `Self` with the concrete type.

### Typed generic components

`component` declarations may carry type parameters and a trailing `where`:

```fuse
interface Renderable:
  fn render_text() -> String

component Button<T>(item: T) where T: Renderable:
  return button(attrs class="btn"):
    item.render_text()
```

Type parameters and explicit params are both optional. A component without them — `component Layout:` — is still a valid declaration.

### `where` and query-builder `.where(...)`

`where` is contextual-only. It is parsed as a declaration keyword only in trailing clause position
after a declaration head. Existing query-builder calls such as `.where("id", "=", id)` remain
ordinary member-call syntax and are unaffected.

### Rules

- A type parameter name must be unique within one declaration.
- A `where` clause may attach at most one interface constraint per type parameter.
- An interface name in a `where` clause must be visible in scope.
- Type inference uses explicit type arguments and value argument types only; return-type context
  does not drive inference.
- Generic calls where type parameters cannot be inferred require explicit type arguments.
- `type`, `enum`, `interface` headers, `impl` blocks, `app`, `test`, and service route declarations
  do not accept type parameters.

## Types

### Primitives

```fuse
let s: String = "hello"
let n: Int    = 42
let f: Float  = 3.14
let b: Bool   = true
let id: Id    = "usr_01"     # non-empty string
let em: Email = "a@b.com"   # simple local@domain check
```

### Strings

```fuse
let greeting = "Hello, ${name}!"          # interpolation in standard strings

let query = """
  select *
  from users
  where id = ?
"""                                        # multiline string; interpolation works here too

# Comments use #. Doc comments (##) attach to the next declaration.
## This doc comment belongs to the function below.
fn example(): ...
```

### Structs

```fuse
type Point:
  x: Float
  y: Float
  label: String = "origin"    # default value

# Construct with named fields:
let p = Point(x = 1.0, y = 2.0)
let p2 = Point(x = 0.0, y = 0.0, label = "zero")

# Field access:
print(p.label)

# Derived type that removes fields from a base type:
type PublicUser = User without password, secret
```

### Enums

```fuse
enum Status:
  Active
  Suspended(reason: String)
  Banned(reason: String, since: Int)

# Match on an enum:
match user.status:
  Active -> serve_request()
  Suspended(reason = r):
    return Err(std.Error.Forbidden(message = "suspended: ${r}"))
  Banned(reason = r, since = _):
    return Err(std.Error.Forbidden(message = "banned: ${r}"))
```

Enums encode to JSON as a tagged object:

```json
{ "type": "Suspended", "data": "terms violation" }
```

No payload omits `data`. Multiple payloads use an array for `data`.

### Options

```fuse
fn find(id: Id) -> User?:     # User? is Option<User>
  ...

let u = find("x")
let name = u?.name            # optional field access; yields null if u is null
let display = u?.name ?? "anonymous"   # null-coalescing

match u:
  None -> print("not found")
  Some(user) -> print(user.name)
```

### Results

```fuse
fn create(email: Email) -> User!ValidationError:   # T!E is Result<T, E>
  ...

# T! without an error domain is a compile-time error. Always name the error type.

let result = create("bad")
match result:
  Ok(user) -> print(user.id)
  Err(e)   -> print(e.message)

# Build a Result with Ok(x) / Err(e). An expected type must be known: a return type,
# a let/var annotation, an assignment target, a parameter type, or list elements.
fn parse(s: String) -> Int!ParseError:
  match text.to_int(s):
    None:
      return Err(ParseError(message="not a number"))
    Some(n):
      return Ok(n)

let r: Int!ParseError = Ok(1)
let rs: List<Int!ParseError> = [Ok(1), Err(ParseError(message="bad"))]
# let x = Ok(1)   # error: cannot infer the Result type of Ok(...); add a type annotation
```

### Refinements

Refinements attach constraints to primitive types and are validated at boundaries
(struct construction, JSON decode, config loading, route params).

```fuse
type Slug:
  value: String(1..80, regex("^[a-z0-9-]+$"))

type Measurement:
  weight_kg: Float(0.0..500.0)
  age: Int(0..130)

# Custom predicate:
fn is_even(n: Int) -> Bool: return n % 2 == 0
type EvenInt:
  n: Int(predicate(is_even))
```

Constraints apply left-to-right. `regex` is valid on `String`, `Id`, and `Email`.

### Type inference

```fuse
let x = 42           # inferred Int
let s = "hello"      # inferred String
var items = [1, 2]   # inferred List<Int>

# Parameter types are always required. Return types are optional (inferred when omitted).
fn double(n: Int) -> Int:
  return n * 2
```

---

## Variables and Control Flow

### let and var

```fuse
let x = 10        # immutable binding
var count = 0     # mutable binding
count = count + 1
```

### if / else

```fuse
if count > 10:
  print("high")
else if count > 5:
  print("medium")
else:
  print("low")

# Inline form:
if flag: x = 1
```

### match

```fuse
match value:
  0 -> print("zero")
  1 -> print("one")
  _ -> print("other")

# Block form (multiple statements):
match result:
  Ok(data):
    process(data)
    log("done")
  Err(e):
    log("error", e.message)

# Struct pattern with field-name bindings:
match point:
  Point(x = 0.0, y = 0.0) -> print("origin")
  Point(x = px, y = py)   -> print("at ${px}, ${py}")
```

### for and while

```fuse
for item in items:
  print(item)

for value in map:     # iterates values only; keys are not exposed in for bodies
  print(value)

var i = 0
while i < 10:
  i = i + 1

# break / continue work as expected:
for x in list:
  if x == 0: continue
  if x < 0: break
  process(x)
```

### Ranges

```fuse
for i in 1..5:       # inclusive: [1, 2, 3, 4, 5]
  print(i)

let digits = 0..9    # List<Int>
```

Float ranges step by `1.0`. `a > b` is a runtime error.

### List and Map indexing

```fuse
let first = items[0]         # runtime error if out of bounds
let val   = map["key"]       # null if key is missing
items[0]  = "updated"        # bounds-checked assignment
map["k"]  = "v"              # insert or overwrite

let safe = items?[0]         # null if out of bounds (optional index)
let count = list.len(items)
```

### List concatenation

`a + b` on two lists of the same element type returns a new list. There is no `push`; append with a
one-element list.

```fuse
var names: List<String> = []
names = names + ["ada"]      # amortized O(1) when assigned back to the same `var`
let all = names + ["grace"]  # `names` is unchanged
```

---

## Functions

```fuse
fn add(a: Int, b: Int) -> Int:
  return a + b

# Default parameter values:
fn greet(name: String = "world") -> String:
  return "Hello, ${name}!"

greet()            # "Hello, world!"
greet("FUSE")      # "Hello, FUSE!"

# Named arguments at call sites:
fn range_check(value: Int, min: Int = 0, max: Int = 100) -> Bool:
  return value >= min and value <= max

range_check(value = 50, max = 80)
range_check(50, max = 80)         # positional first, then named
range_check(max = 80, value = 50) # named arguments in any order
```

Positional arguments come first. A name must be a parameter of the function, each parameter can be
given once, and a parameter without a default must be given. Arguments are evaluated in the order
you write them. Named arguments work for functions, imported and module-qualified functions
(`Lib.range_check(value = 1)`), and methods. Builtins with a fixed parameter list take them too
(`text.slice("hello", count = 2, start = 1)`, `time.format(epoch = 0, fmt = "%Y")`,
`http.get(url, timeout_ms = 5000)`); the table is in `spec/runtime.md`. Builtins without one
(`print`, `log`, `db.*`) take positional arguments only. Skipping an optional parameter passes
`null` for it. In the editor, signature help follows the name you are typing, completion offers `name = `
for the parameters not yet given, and renaming a parameter renames the names at call sites.

Functions are module-scoped. Unqualified calls resolve in the current module first,
then named imports.

---

## Modules and Imports

```fuse
# Module import with qualified access:
import Auth from "./auth"
let token = Auth.create_token(user.id)

# Named import that brings specific names into scope:
import {hash, verify} from "./crypto_util"
let h = hash("sha256", data)

# Alias import:
import Helpers as H from "./helpers"

# Package root import (from fuse.toml directory):
import Config from "root:config/defaults"

# Dependency import (declared in fuse.toml [dependencies]):
import {validate} from "dep:Validator/lib"

# Asset imports:
import Policy from "./POLICY.md"    # Policy is a String
import Seeds  from "./seed.json"    # Seeds is a decoded runtime value

print(Policy)
print(json.encode(Seeds))
```

Asset imports are values, not modules. They do not create a namespace or expose named exports.

### Capabilities

Capabilities gate access to runtime builtins at compile time.

```fuse
requires db
requires network
requires time
requires crypto
requires fs
```

| Capability | Gates access to |
|---|---|
| `db` | `db.*`, `transaction:` |
| `network` | `serve(...)`, `http.*` |
| `time` | `time.*` |
| `crypto` | `crypto.*` |
| `fs` | `fs.*` |

Calling an imported function that requires a capability you haven't declared is a
compile-time error. Capabilities do not leak across module boundaries silently.

---

## Config

```fuse
config App:
  port:    Int    = env_int("PORT") ?? 3000
  host:    String = env("HOST") ?? "0.0.0.0"
  db_url:  String = env("DATABASE_URL") ?? "sqlite://app.db"
  debug:   Bool   = false

app "server":
  serve(App.port)
```

Config values resolve in this order:
1. Environment variable (e.g. `APP_PORT` for `App.port`)
2. Config file (`config.toml` by default, override with `FUSE_CONFIG`)
3. Default expression in the `config` block

The CLI loads `.env` from the package directory and injects missing variables before
resolution. Existing env vars are never overridden by `.env`.

Env var naming: `App.dbUrl` → `APP_DB_URL` (camelCase splits to `SNAKE_CASE`).

Config values support scalars (`Int`, `Float`, `Bool`, `String`, `Id`, `Email`,
`Bytes`) and `Option<T>` directly. `List`, `Map`, structs, and enums are accepted as
JSON text.

---

## Services and HTTP

```fuse
requires network

config App:
  port: Int = env_int("PORT") ?? 3000

type UserCreate:
  email: Email
  name:  String(1..80)

type NotFound:
  message: String

service Users at "/api":
  get "/users" -> List<User>:
    return db.from("users").all<User>()

  get "/users/{id: Id}" -> User!NotFound:
    let row = db.from("users").where("id", "=", id).one<User>()
    return row ?! NotFound(message = "user ${id} not found")

  post "/users" body UserCreate -> User!std.Error.Validation:
    db.from("users").insert(body).exec()
    return db.from("users").where("email", "=", body.email).one<User>() ?! ...

app "api":
  serve(App.port)
```

Route path params use `{name: Type}`. Supported types for params: scalars and
`Option<T>` of scalars. Refinement constraints apply at parse time.

The `body` keyword binds the JSON request body to `body` in the handler. Unknown
fields in the body are a validation error.

`form` binds an `application/x-www-form-urlencoded` payload to `form` in the handler:

```fuse
type LoginForm:
  email: String
  remember: Bool?

service Sessions at "/api":
  post "/login" form LoginForm -> String!std.Error.Validation:
    return form.email
```

Rules:
- `form T` requires `T` to be a declared `type`.
- `form` and `body` are mutually exclusive on one route.
- `form T` supports flat scalar/refined-scalar fields plus optional forms of those fields.
- Missing or wrong `Content-Type` returns `400 form_content_type_mismatch`.
- Coercion and validation failures return the standard `std.Error.Validation` payload.

### Reading request context

```fuse
service Api at "/":
  get "/profile" -> Profile:
    let token  = request.cookie("session") ?! std.Error.Unauthorized(message = "no session")
    let req_id = request.header("x-request-id")
    # ... decode token, load profile
```

### Setting response headers and cookies

```fuse
  post "/login" body Credentials -> Session!AuthError:
    let session = Auth.create(body) ?!
    response.cookie("session", session.token)
    response.header("x-custom", "value")
    return session

  post "/logout" -> Map<String, String>:
    response.delete_cookie("session")
    return {"status": "ok"}
```

### Error → HTTP status mapping

Return a standard error type to get automatic status codes:

| Type | Status |
|---|---|
| `std.Error.Validation` | 400 |
| `std.Error.BadRequest` | 400 |
| `std.Error.Unauthorized` | 401 |
| `std.Error.Forbidden` | 403 |
| `std.Error.NotFound` | 404 |
| `std.Error.Conflict` | 409 |
| `std.Error` with `status: Int` | that status |
| anything else | 500 |

Error JSON shape:

```json
{ "error": { "code": "not_found", "message": "user not found" } }
```

`std.Error.Validation` adds a `fields` array:

```json
{ "error": { "code": "validation_error", "message": "...",
             "fields": [{ "path": "email", "code": "invalid_value", "message": "..." }] } }
```

### OpenAPI

Fuse can generate an OpenAPI 3.0 document for declared `service` routes.

Emit the document on stdout:

```bash
fuse openapi src/main.fuse
fuse openapi --manifest-path examples/reference-service
```

Write the document automatically during builds:

```toml
[build]
openapi = "build/openapi.json"
```

`fuse build` resolves `[build].openapi` relative to the package directory unless the path is
absolute, creates parent directories when needed, and writes the generated JSON after a
successful build.

Serve the built-in docs UI from the runtime:

```toml
[serve]
openapi_ui = true
openapi_path = "/docs"
```

Rules:
- `openapi_ui` defaults to `true` under `fuse dev` and `false` under `fuse run`.
- `openapi_path` defaults to `/docs` and names the HTML docs route.
- The raw JSON document is served at `<openapi_path>/openapi.json`.
- The runtime only serves the built-in docs UI for `GET` requests.
- `@no_openapi` on a route removes that route from generated OpenAPI output and the built-in docs UI.

`@no_openapi` is valid only on routes inside a `service` block and does not take arguments:

```fuse
service Notes at "/":
  @no_openapi
  get "/notes/row" -> Html:
    return div(): "fragment"
```

---

## HTTP Client

```fuse
requires network

fn fetch_user(id: String) -> Map<String, String>!http.error:
  let resp = http.get(
    "https://api.example.com/users/${id}",
    headers = {"Authorization": "Bearer ${token}"}
  ) ?!
  return json.decode(resp.body)

fn post_event(url: String, payload: String) -> Bool!http.error:
  let resp = http.post(url, body = payload, timeout_ms = 5000) ?!
  return resp.status == 200
```

API:
- `http.get(url, headers?, timeout_ms?) -> http.response!http.error`
- `http.post(url, body, headers?, timeout_ms?) -> http.response!http.error`
- `http.request(method, url, body?, headers?, timeout_ms?) -> http.response!http.error`

`http.response` fields: `method`, `url`, `status`, `headers`, `body`
`http.error` fields: `code`, `message`, `method`, `url`, `status?`, `headers`, `body?`

Error codes: `http_status` (non-2xx), `tls_error`, `timeout`, `network_error`,
`invalid_url`, `invalid_request`, `invalid_response`, `unsupported_scheme`.

`timeout_ms` defaults to `30000`. `0` disables the timeout. Redirects are manual
(`3xx` surfaces as `http_status`).

---

## Database

```fuse
requires db

config App:
  db_url: String = env("FUSE_DB_URL") ?? "sqlite://app.db"

migration "create_users":
  db.exec("""
    create table if not exists users (
      id   text primary key,
      name text not null,
      role text not null default 'member'
    )
  """)

type User:
  id:   Id
  name: String
  role: String

fn all_users() -> List<User>:
  return db.from("users").select(["id", "name", "role"]).all<User>()

fn find_user(id: Id) -> User?:
  return db.from("users").where("id", "=", id).select(["id", "name", "role"]).one<User>()

fn create_user(id: Id, name: String) -> Bool:
  db.from("users").insert(User(id = id, name = name, role = "member")).exec()
  return true
```

### Raw SQL

```fuse
# Execute (no return):
db.exec("delete from users where role = ?", ["banned"])

# All rows as List<Map<String, Value>>:
let rows = db.query("select id, name from users where active = ?", [true])

# First row or null:
let row = db.one("select * from users where id = ?", [id])
```

Untyped `db.exec()` and `db.query()` calls without `@raw_query` emit
`FUSE_RAW_QUERY_UNANNOTATED` (non-fatal warning) in v1.2+. Annotate calls
that cannot be expressed through the typed query builder:

```fuse
@raw_query("joins user_audit_log — no typed builder path available")
let rows = db.exec("""
  select u.id, a.action, a.ts
  from users u join user_audit_log a on u.id = a.user_id
  where a.ts > ?
""", [since]) ?!
```

The justification string is required and must be non-empty. An empty or missing
string emits `FUSE_RAW_QUERY_NO_JUSTIFICATION`. `@raw_query` has no runtime
effect. `db.exec()` / `db.query()` remain valid; the annotation is a migration
aid only. Unannotated calls become compile errors in v2.0.

### Query builder

```fuse
# Typed reads; columns must match the target type fields:
let users = db.from("users")
  .select(["id", "name", "role"])
  .where("role", "=", "admin")
  .order_by("name", "asc")
  .limit(20)
  .all<User>()

# Write operations:
db.from("users").insert(user).exec()
db.from("users").upsert(user).exec()
db.from("users").where("id", "=", id).update("name", new_name).exec()
db.from("users").where("id", "=", id).delete().exec()

let n = db.from("users").where("role", "=", "admin").count()
```

`where` operators: `=`, `!=`, `<`, `<=`, `>`, `>=`, `like`, `in`.
`in` expects a non-empty list and expands to `IN (?, ?, ...)`.

Typed grouped counts are also available:

```fuse
type StatusCount:
  status: String
  count: Int

let counts = db.from("orders").group_by(["status"]).count_into<StatusCount>()
```

### Join queries

```fuse
# INNER JOIN — both sides required in result type:
let rows = db.from("posts")
  .join("users", "posts.user_id", "users.id")
  .select(["posts.id", "users.email"])
  .all()

# LEFT JOIN — right-side columns may be null:
let rows = db.from("posts")
  .left_join("users", "posts.user_id", "users.id")
  .select(["posts.id", "users.email"])
  .all()
```

`.join(table, left_col, right_col)` emits an `INNER JOIN`.
`.left_join(table, left_col, right_col)` emits a `LEFT JOIN`.
Untyped `.all()` / `.one()` remain valid on joined queries and return row maps.
When you use `.all<T>()` / `.one<T>()`, `T` must be a declared `type`; for `left_join`,
fields coming from the right-hand table must be `Option<...>`.
Outer, cross, and self joins are not supported in v1.2.

### Aggregations

```fuse
# Count rows (scalar):
let total = db.from("orders").count()

# Count per group — returns List<Map<String, Int>>:
let by_status = db.from("orders").group_by(["status"]).count()

# Typed grouped count projection:
let typed = db.from("orders").group_by(["status"]).count_into<StatusCount>()

# Sum a numeric column — returns Int or Float matching column type:
let revenue = db.from("orders").sum("amount")

# Average — always returns Float:
let avg_price = db.from("items").avg("price")

# Group then aggregate:
let avg_by_cat = db.from("items").group_by(["category"]).avg("price")
```

`sum` and `avg` require numeric columns. Without `group_by`, they return scalar numeric
values. After `group_by`, they return grouped row maps containing the group fields plus
the aggregate column.

### Transactions

```fuse
# Modules using transaction: must have requires db and no other capability.
requires db

fn transfer(from_id: Id, to_id: Id, amount: Int):
  transaction:
    db.from("accounts").where("id", "=", from_id).update("balance", balance - amount).exec()
    db.from("accounts").where("id", "=", to_id).update("balance", balance + amount).exec()
  # commits on success, rolls back if the block fails
```

Inside `transaction:`: no `spawn`, no `await`, no early `return`, no `break`/`continue`.

### Migrations

```fuse
migration "001_create_users":
  db.exec("create table if not exists users (id text primary key, name text)")

migration "002_add_role":
  db.exec("alter table users add column role text not null default 'member'")
```

Run pending migrations:

```bash
fuse migrate src/main.fuse
```

Migrations run in ascending name order. Applied migrations are tracked in
`__fuse_migrations(package, name)`.

---

## Error Handling

### Bang-chain propagation with ?!

```fuse
# Propagate Result errors up the call stack:
fn get_user(id: Id) -> User!NotFound:
  let row = db.from("users").where("id", "=", id).one<User>()
  return row ?! NotFound(message = "not found")

# Option ?! requires an explicit error value:
let token = request.cookie("session") ?! std.Error.Unauthorized(message = "no session")

# Result ?! without a value propagates the existing error:
let data = fetch_remote() ?!

# Chain multiple error domains on the return type:
fn create(input: Input) -> Output!ValidationError!DbError: ...
```

### Explicit match

```fuse
match db.from("users").where("id", "=", id).one<User>():
  None:
    return Err(NotFound(message = "not found"))      # returns Err
  Some(u):
    return u                                        # returns Ok

match http.get(url):
  Ok(resp):
    return json.decode(resp.body)
  Err(e):
    log("error", "fetch failed", e.code)
```

### Error types

Declare your own error types as regular structs:

```fuse
type NotFound:
  message: String

type AuthError:
  code:    String
  message: String
```

Use `std.Error.*` for automatic HTTP status mapping (see Services section). `fs.error` is a builtin
error type (see Builtins Reference).

---

## Concurrency

```fuse
fn fetch_all(ids: List<Id>) -> List<User>:
  # Spawn parallel tasks:
  let t1 = spawn:
    load_from_db(ids[0])
  let t2 = spawn:
    load_from_db(ids[1])

  # Await results. Both must be awaited before scope exit:
  let u1 = await t1
  let u2 = await t2
  return [u1, u2]
```

Rules enforced at compile time:
- Detached task expressions are rejected (must assign to a binding).
- A spawned task binding must be `await`ed before leaving its scope.
- Spawned task bindings cannot be reassigned before `await`.

Inside `spawn:` blocks, the following are rejected: `box` access, `db.*`, `serve`,
`print`, `log`, `env*`, `asset`, `svg.inline`, and mutation of captured outer bindings.
Keep side effects on the parent path; use `spawn` for pure compute.

### Shared mutable state

```fuse
let counter = box 0       # shared mutable cell

# Update from multiple call sites:
counter = counter + 1

# spawn blocks cannot capture or use boxed state.
```

---

## HTML DSL

```fuse
requires network

component Layout:
  return html():
    head():
      meta(charset="utf-8")
      title(): "My App"
    body(class="app"):
      children          # slot for child content

component Button:
  let label = attrs["label"] ?? "Click"
  return button(attrs class="btn"):
    label

fn home_page() -> Html:
  return Layout():
    h1(): "Welcome"
    Button(label="Get started")
    div(class="list"):
      for user in users:
        div(class="item"): user.name
```

### Component rules

- `component Name:` body must return `Html`.
- Implicit params: `attrs: Map<String, String>`, `children: List<Html>`.
- Use `attrs` as pass-through presentation attributes on the outer boundary element.
- Use `children` as the content slot for already-rendered `Html`.
- A component that uses capability-gated APIs must declare those capabilities, and callers
  of imported components must declare the same capabilities; missing ones emit
  `FUSE_COMPONENT_CAPABILITY_MISSING`.
- Component calls must appear in an HTML rendering context (`app`, `service`, another
  `component`, or a `fn` whose return type is `Html`). Calling a component from a non-HTML
  function still emits `FUSE_COMPONENT_WRONG_CONTEXT`.

### Typed slot declarations

Components may declare named, typed slots. Slot fills are provided at call sites in
the indented body block (not in the parenthesized attribute list).

```fuse
component Card:
  slot header: String
  slot body: String
  slot footer: String = "—"    # optional — has a default value
  return div(class="card"):
    div(class="card-header"): slot.header
    div(class="card-body"):   slot.body
    div(class="card-footer"): slot.footer
```

Call site — HTML attributes in `(...)`, slot fills in the indented body:

```fuse
Card(class="highlight"):
  header: "User Profile"
  body: "Email: ${user.email}"
  # footer not provided — uses default "—"
```

Rules:
- Slots can have any type (`String`, `Html`, ...); each fill is a single-line expression.
- Imported components work the same way, by name or as `Module.Component`.
- Slots without defaults are required at call sites; missing slots emit `FUSE_SLOT_MISSING`.
- Slot names not declared by the component emit `FUSE_SLOT_UNKNOWN`.
- Slot value types are checked against the declaration; mismatches emit `FUSE_SLOT_TYPE_MISMATCH`.
- `slot` is a contextual keyword inside `component` bodies only; it does not conflict with
  other uses of `slot` as an identifier elsewhere.
- Slot fill values are evaluated at call time (eagerly), not lazily.

### Attribute shorthand

```fuse
div(class="hero" id="main")         # space-separated, no commas
button(aria_label="Close" hx_post="/notes" data_view="openapi")
```

`_` in HTML attribute names is normalized to `-` universally, so `aria_label`,
`hx_post`, and `data_view` render as `aria-label`, `hx-post`, and `data-view`.

`aria-*` attribute names and values are validated at compile time. Unknown `aria-*`
names, wrong bool values (`aria-hidden` only accepts `"true"` / `"false"`), and
`aria-role` (use `role` instead) are compile-time errors.

### HTMX helpers

`std:htmx` provides request inspection and response header helpers for HTMX-oriented flows:

```fuse
requires network
import Htmx from "std:htmx"

service Notes at "/notes":
  get "/" -> Html:
    if Htmx.is_request():
      return div(id="notes-list"): "fragment"
    return html():
      body():
        div(id="notes-list" hx_get="/notes" hx_trigger="load")
```

Available functions:
- `Htmx.is_request()`, `Htmx.is_boosted()`
- `Htmx.target()`, `Htmx.trigger_id()`, `Htmx.trigger_name()`, `Htmx.current_url()`
- `Htmx.trigger(...)`, `Htmx.trigger_with(...)`
- `Htmx.redirect(...)`, `Htmx.push_url(...)`, `Htmx.replace_url(...)`
- `Htmx.refresh()`, `Htmx.retarget(...)`, `Htmx.reswap(...)`

These helpers require `requires network` and are valid only inside route handlers.
HTMX requests are still ordinary routes; returning `Html` sets
`Content-Type: text/html; charset=utf-8`.

### Locales (`std:i18n`)

`std:i18n` gives server-rendered apps a closed set of configured languages (RFC 0020). Declare them
in `fuse.toml`:

```toml
[i18n]
default = "en"
locales = ["en", "de"]
```

```fuse
requires network
import I18n from "std:i18n"

service Site at "/":
  get "/" -> Html:
    let locale = I18n.from_request()   # `lang` cookie, then Accept-Language, then default
    return html(lang=I18n.tag(locale)):
      body(): "..."
```

- `I18n.default()`, `I18n.locales()`, `I18n.tag(l)`
- `I18n.parse(tag)` returns `Locale?`; `I18n.negotiate(header)` and `I18n.from_request()` return `Locale`
- only `from_request` needs `requires network`; the rest are pure
- `Locale` is a built-in scalar: no literal, no constructor, no `.tag` field, not interpolatable, so
  every value is a configured one; `"de"` on the wire; valid as a `body`/`form` field and as a
  route parameter `{lang: Locale}` (imported by name), where any other tag is a `400`

Typed message catalogs: declare `[i18n.catalogs]` and `import T from "i18n:ui"`; each message key
becomes a function `T.key(locale, ...)` checked against the default locale's file.

Full rules: [guides/i18n.md](i18n.md) and `spec/runtime.md`.

### HTML builtins

`html.text(value)`, `html.raw(value)`, `html.node(name, attrs, children)`, `html.render(value) -> String`
`svg.inline(path: String) -> Html` (requires `FUSE_SVG_DIR` or package-relative path)

Bare string literals in HTML blocks lower to `html.text(...)` automatically.

---

## Testing

```fuse
test "add works":
  assert(1 + 1 == 2)

test "user validation rejects short names":
  let result = validate_name("")
  match result:
    Err(_) -> assert(true)
    Ok(_)  -> assert(false, "expected error")

test "db round-trip":
  db.exec("delete from users")
  create_user("u1", "Alice")
  let u = find_user("u1")
  assert(u?.name == "Alice")
```

```bash
fuse test src/main.fuse
fuse test --filter "validation" src/main.fuse   # substring match, case-sensitive
```

Tests run in ascending name order via the AST interpreter.

---

## Logging

```fuse
log("server started")                        # INFO
log("warn", "high memory usage")             # WARN
log("error", "db connection failed")         # ERROR
log("debug", "request received", request)    # structured JSON (2+ args after level)
```

Output format: `[LEVEL] message` on stderr. ANSI color respects `FUSE_COLOR` / `NO_COLOR`.

`FUSE_LOG` sets the minimum level (default `info`). Levels: `trace`, `debug`, `info`,
`warn`, `error`.

Structured log output (when a data argument is present):

```json
{"level":"debug","message":"request received","data":{...}}
```

---

## CLI Apps

```fuse
fn main(name: String = "world", count: Int = 1):
  for _ in 1..count:
    print("Hello, ${name}!")

app "hello":
  main()
```

```bash
fuse run main.fuse -- --name=FUSE --count=3
```

CLI binding rules:
- Flags only, no positional args.
- `--flag value` and `--flag=value` both work.
- `--flag` sets `Bool` to `true`; `--no-flag` sets it to `false`.
- Unknown flags are validation errors (exit code 2).
- When CLI args are present, `app` is bypassed and `fn main` is called directly.

---

## Assets

```fuse
import Policy from "./POLICY.md"     # immutable String containing the exact UTF-8 contents
import Seeds  from "./seed.json"     # decoded runtime value (like json.decode result)

fn show_policy() -> Html:
  return pre(): Policy

fn seed_db():
  for row in Seeds:
    db.from("users").insert(row).exec()
```

Asset imports are values, not modules. Only `import Name from "path.ext"` is
supported for asset files (no named or aliased asset imports).

### Web assets (CSS, JS, SVG)

`.css`, `.js`, `.mjs` and `.svg` imports give an `Asset` with `url`, `integrity` and `text`. A
misspelled or missing file is a compile error, and the file travels with the program, so AOT
binaries need no files at run time.

```fuse
import Style from "./style.css"
import App   from "./app.js"
import Logo  from "./logo.svg"

service Site at "/":
  get "/" -> Html:
    return html():
      head():
        link(rel="stylesheet" href=Style.url integrity=Style.integrity)
      body():
        div(): html.raw(Logo.text)       # inline SVG
        script(src=App.url type="module")
```

- `url` is `/_assets/<stem>.<hash>.<ext>`, named by content, and the runtime serves it itself
  (`GET`/`HEAD`) with `Cache-Control: public, max-age=31536000, immutable`. No `FUSE_STATIC_DIR`
  or `FUSE_ASSET_MAP` is needed.
- `integrity` is a `sha384-...` Subresource Integrity digest; `text` is the file's contents.
- FUSE does not bundle or rewrite these files. `url(...)` inside a stylesheet and `import` between
  scripts are not rewritten, so use absolute URLs there or a bundler step (`[assets.hooks]`).
- `asset("path")` and `svg.inline("path")` still work for files FUSE does not import.

---

## Builtins Reference

### I/O

| Builtin | Signature | Description |
|---|---|---|
| `print` | `(value) -> ()` | Print stringified value to stdout |
| `input` | `(prompt: String = "") -> String` | Read one line from stdin (trims trailing newline) |
| `log` | `(level?, message, data?) -> ()` | Write to stderr (see Logging) |

### Environment

| Builtin | Returns | Description |
|---|---|---|
| `env(name)` | `String?` | Env var value or `null` |
| `env_int(name)` | `Int?` | Parsed env var or `null`; fatal if set but not parseable |
| `env_float(name)` | `Float?` | Parsed env var or `null`; fatal if set but not parseable |
| `env_bool(name)` | `Bool?` | Parsed env var or `null`; fatal if set but not parseable |

### JSON

| Builtin | Signature | Description |
|---|---|---|
| `json.encode` | `(value) -> String` | Serialize any value to JSON |
| `json.decode` | `(text: String) -> Value` | Parse JSON string to runtime value |

### Time (`requires time`)

| Builtin | Signature | Description |
|---|---|---|
| `time.now` | `() -> Int` | Unix epoch milliseconds |
| `time.sleep` | `(ms: Int)` | Block for ms milliseconds |
| `time.format` | `(epoch: Int, fmt: String) -> String` | Format epoch ms (UTC) |
| `time.parse` | `(text: String, fmt: String) -> Int!Error` | Parse to epoch ms |

### Crypto (`requires crypto`)

| Builtin | Signature | Description |
|---|---|---|
| `crypto.hash` | `(algo: String, data: Bytes) -> Bytes` | `sha256` / `sha512` |
| `crypto.hmac` | `(algo: String, key: Bytes, data: Bytes) -> Bytes` | HMAC |
| `crypto.random_bytes` | `(n: Int) -> Bytes` | Cryptographically secure random |
| `crypto.constant_time_eq` | `(a: Bytes, b: Bytes) -> Bool` | Timing-safe compare |

### Text and lists

| Builtin | Signature | Description |
|---|---|---|
| `text.len` | `(s: String) -> Int` | Count of Unicode scalar values |
| `text.byte_len` | `(s: String) -> Int` | Length in UTF-8 bytes |
| `text.chars` | `(s: String) -> List<String>` | One string per scalar value |
| `text.slice` | `(s: String, start: Int, count: Int) -> String` | Runtime error if out of range |
| `text.to_int` | `(s: String) -> Int?` | `[+-]?[0-9]+` that fits `Int`, else `null` |
| `text.to_float` | `(s: String) -> Float?` | Decimal float (no `inf`/`nan`), else `null` |
| `list.len` | `(xs: List<T>) -> Int` | Element count |

`text.to_int` and `text.to_float` turn input into numbers; they do not trim, so `" 1"` is `null`.
Use `??` for a default, or compare with `null` to report bad input:

```fuse
let port = text.to_int(input("port: ")) ?? 3000
```

Strings cannot be indexed; use `text.chars`. A declaration of your own named `text`, `list`, `fs`,
or `process` takes precedence over the builtin namespace.

### File system (`requires fs`)

| Builtin | Signature | Description |
|---|---|---|
| `fs.read` | `(path: String) -> String!fs.error` | Read a whole file as UTF-8 |
| `fs.write` | `(path: String, contents: String) -> Unit!fs.error` | Create or truncate a file |

`fs.error` has `code`, `message`, and `path`. Codes: `not_found`, `permission_denied`,
`is_directory`, `invalid_utf8`, `invalid_path`, `io_error`. Relative paths resolve against the
process working directory. There is no sandbox.

```fuse
requires fs

fn load(path: String) -> String:
  match fs.read(path):
    Ok(contents):
      return contents
    Err(e):
      return "cannot read ${e.path}: ${e.code}"
```

### Process

| Builtin | Signature | Description |
|---|---|---|
| `process.exit` | `(code: Int)` | Flush output and exit; `code` is `0..255` |

Not allowed in route bodies, `spawn` blocks, `transaction:` blocks, or `test` blocks.

### Database (`requires db`)

| Builtin | Signature | Description |
|---|---|---|
| `db.exec` | `(sql, params?)` | Execute SQL, no return value |
| `db.query` | `(sql, params?)` | `List<Map<String, Value>>` |
| `db.one` | `(sql, params?)` | `Map<String, Value>?` |
| `db.from` | `(table: String) -> Query` | Start a query builder chain |
| `.join` | `(table, left_col, right_col) -> Query` | INNER JOIN |
| `.left_join` | `(table, left_col, right_col) -> Query` | LEFT JOIN |
| `.group_by` | `([fields]) -> Query` | GROUP BY clause |
| `.count` | `() -> Int` | Row count (scalar or per-group list) |
| `.sum` | `(field: String) -> Int\|Float` | Column sum |
| `.avg` | `(field: String) -> Float` | Column average (always Float) |
| `transaction:` | block | BEGIN/COMMIT/ROLLBACK scope |
| `assert` | `(cond: Bool, message?: String)` | Runtime error when `cond` is false |

### HTTP server (`requires network`)

| Builtin | Description |
|---|---|
| `serve(port: Int)` | Start HTTP server on `FUSE_HOST:port` |
| `request.header(name)` | Inbound header value (case-insensitive), `String?` |
| `request.cookie(name)` | Inbound cookie value, `String?` |
| `response.header(name, value)` | Append response header |
| `response.cookie(name, value)` | Append `Set-Cookie` |
| `response.delete_cookie(name)` | Emit cookie expiration header |

### HTTP client (`requires network`)

| Builtin | Signature |
|---|---|
| `http.get` | `(url, headers?, timeout_ms?) -> http.response!http.error` |
| `http.post` | `(url, body, headers?, timeout_ms?) -> http.response!http.error` |
| `http.request` | `(method, url, body?, headers?, timeout_ms?) -> http.response!http.error` |

### Assets and HTML

| Builtin | Description |
|---|---|
| `asset(path: String) -> String` | Resolve hashed public URL (requires `FUSE_ASSET_MAP`) |
| `svg.inline(path: String) -> Html` | Inline SVG as `Html` |
| `html.text(value: String) -> Html` | Text node (escaped on render) |
| `html.raw(value: String) -> Html` | Unescaped HTML node |
| `html.render(value: Html) -> String` | Render `Html` to string |

---

## Environment Variables

| Variable | Default | Description |
|---|---|---|
| `FUSE_DB_URL` | `unset` | Database URL (`sqlite://path`) |
| `DATABASE_URL` | `unset` | Fallback when `FUSE_DB_URL` is unset |
| `FUSE_DB_POOL_SIZE` | `1` | SQLite connection pool size |
| `FUSE_CONFIG` | `config.toml` | Config file path |
| `FUSE_HOST` | `127.0.0.1` | HTTP server bind host |
| `FUSE_SERVICE` | `unset` | Select service when multiple are declared |
| `FUSE_MAX_REQUESTS` | `unset` | Stop server after N requests (useful in tests) |
| `FUSE_LOG` | `info` | Minimum log level (`trace`/`debug`/`info`/`warn`/`error`) |
| `FUSE_COLOR` | `auto` | ANSI color (`auto`/`always`/`never`) |
| `NO_COLOR` | `unset` | Disable ANSI color when set |
| `FUSE_REQUEST_LOG` | `unset` | `structured` for JSON request logs on stderr |
| `FUSE_METRICS_HOOK` | `unset` | `stderr` for per-request metrics lines |
| `FUSE_OPENAPI_JSON_PATH` | `unset` | Filesystem path to the OpenAPI JSON served by the built-in UI |
| `FUSE_OPENAPI_UI_PATH` | `unset` | HTTP route prefix for the built-in OpenAPI UI (`/docs` by default) |
| `FUSE_ASSET_MAP` | `unset` | Logical→public URL mappings for `asset()` |
| `FUSE_VITE_PROXY_URL` | `unset` | Forward unknown routes to Vite dev server |
| `FUSE_SVG_DIR` | `unset` | Override SVG base directory for `svg.inline` |
| `FUSE_STATIC_DIR` | `unset` | Serve static files from this directory |
| `FUSE_STATIC_INDEX` | `index.html` | Directory fallback when `FUSE_STATIC_DIR` is set |
| `FUSE_DEV_MODE` | `unset` | Enable development-mode runtime behavior |
| `FUSE_AOT_BUILD_INFO` | `unset` | Print AOT build metadata and exit (AOT binaries only) |
| `FUSE_AOT_STARTUP_TRACE` | `unset` | Emit startup diagnostic line (AOT binaries only) |
| `FUSE_AOT_REQUEST_LOG_DEFAULT` | `unset` | Default to structured request logging in AOT release |

---

## Practical Constraints

- Database: SQLite only (no ORM layer).
- No reflection, macros, or custom operators.
- Generics are supported on `fn`, `interface` members, `impl` methods, and `component`
  declarations via type parameters and `where` clauses. `type`, `enum`, `app`, `test`,
  and service route declarations do not accept type parameters.
- No inheritance. Use composition and `type X = Y without ...` derivation.
- Task model is structured only; there are no detached tasks or callbacks.
- Redirects are manual; `3xx` responses surface as `http.error` with `code = "http_status"`.
