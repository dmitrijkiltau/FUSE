# Formal language specification (parser + semantic analysis)

This document tracks the parser and semantic analysis implemented in `crates/fusec`.
It is the canonical source for lexical rules, grammar, AST structure, and static type semantics.

Runtime behavior (validation timing, HTTP status mapping, config/CLI parsing, DB/concurrency execution)
is intentionally documented in `runtime.md`.

## Document contract

- `Normative`: Yes.
- `Front door`: No. Start onboarding from `../README.md`.
- `Owned concerns`: lexical rules, grammar acceptance, AST shape, static typing, and import/module
  semantic-analysis behavior.
- `Conflict policy`: runtime behavior defers to `runtime.md`; roadmap/planning defers to `../governance/scope.md`.
- `Exclusions`: runtime value encoding/decoding, boundary binding rules, backend execution details
  and builtins behavior are owned by `runtime.md`.

Normative terms in this document:

- `must` / `must not` indicate required behavior for parser + semantic analysis
- `may` indicates optional syntax forms accepted by the current parser

---

## Lexing + indentation rules

### Tokens

- Identifiers: `[A-Za-z_][A-Za-z0-9_]*`
- Keywords:
  `app, service, at, get, post, put, patch, delete, fn, type, enum, interface, impl, let, var, return, if, else,
  match, for, in, while, transaction, break, continue, requires, import, from, as, config, migration, test,
  body, form, and, or, without, spawn, await, box`
- Literals:
  - integers (`123`)
  - floats (`3.14`)
  - strings (`"hello"`, `"""hello\nworld"""`)
  - booleans (`true`, `false`)
  - `null`
- Punctuation/operators:
  `(` `)` `[` `]` `{` `}` `,` `:` `.` `..` `->` `=>` `=` `==` `!=` `<` `<=` `>` `>=`
  `+` `-` `*` `/` `%` `?` `!` `??` `?!`

### Strings + interpolation

- String forms:
  - standard double-quoted strings: `"hello"`
  - triple-quoted strings: `"""hello\nworld"""` (multiline allowed)
- Escapes: `\n`, `\t`, `\r`, `\\`, `\"`. Unknown escapes pass through (`\$` produces `$`).
- Interpolation: `${expr}` inside both string forms.

### Significant indentation

FUSE uses Python-style block structure with strict space rules.

- Indentation is measured in spaces only (tabs are illegal).
- Indent width is not fixed, but must be consistent within a file.
- A block starts after `:` at end of line.
- New indentation level must be strictly greater than previous.
- Dedent closes blocks until indentation matches a previous level.
- Empty lines are ignored.
- Lines inside parentheses/brackets/braces ignore indentation semantics (implicit line joining).

INDENT/DEDENT reference algorithm:

- Maintain a stack `indents` starting with `[0]`.
- For each logical line not inside `()[]{}`:
  - Let `col` be count of leading spaces.
  - If `col > top(indents)`: emit `INDENT`, push `col`.
  - If `col < top(indents)`: while `col < top(indents)` emit `DEDENT`, pop;
    error if `col != top(indents)` after popping.
  - Else: continue.

### Comments

- Line comment: `# ...`
- Doc comment: `## ...` attaches to the next declaration

See also: [Grammar (EBNF approximation)](#grammar-ebnf-approximation), [AST model (structural spec)](#ast-model-structural-spec).

---

## Grammar (EBNF approximation)

Top level:

```ebnf
Program        := { RequiresDecl } { TopDecl }
RequiresDecl   := "requires" Capability { "," Capability } NEWLINE
Capability     := "db" | "crypto" | "network" | "time" | "fs"

TopDecl        := ImportDecl
                | AppDecl
                | ServiceDecl
                | ConfigDecl
                | TypeDecl
                | EnumDecl
                | InterfaceDecl
                | ImplDecl
                | MigrationDecl
                | TestDecl
                | FnDecl
                | ComponentDecl

ImportDecl     := "import" ImportSpec NEWLINE
ImportSpec     := Ident
                | Ident "from" StringLit
                | "{" Ident { "," Ident } "}" "from" StringLit
                | Ident "as" Ident "from" StringLit

TypeDecl       := "type" Ident ":" NEWLINE INDENT { FieldDecl } DEDENT
                | "type" Ident "=" TypeName "without" Ident { "," Ident } NEWLINE
FieldDecl      := Ident ":" TypeRef [ "=" Expr ] NEWLINE

EnumDecl       := "enum" Ident ":" NEWLINE INDENT { EnumVariant } DEDENT
EnumVariant    := Ident [ "(" TypeRef { "," TypeRef } ")" ] NEWLINE

TypeParams     := "<" Ident { "," Ident } ">"
Constraint     := Ident ":" Ident
WhereClause    := "where" Constraint { "," Constraint }

InterfaceDecl  := "interface" Ident ":" NEWLINE INDENT { InterfaceMember } DEDENT
InterfaceMember := "fn" Ident TypeParams? "(" NEWLINE* [ ParamList [ "," ] ] NEWLINE* ")" [ "->" TypeRef ] WhereClause? NEWLINE
ImplDecl       := "impl" Ident "for" Ident ":" NEWLINE INDENT { ImplMethod } DEDENT
ImplMethod     := "fn" Ident TypeParams? "(" NEWLINE* [ ParamList [ "," ] ] NEWLINE* ")" [ "->" TypeRef ] WhereClause? ":" NEWLINE Block

FnDecl         := "fn" Ident TypeParams? "(" NEWLINE* [ ParamList [ "," ] ] NEWLINE* ")" [ "->" TypeRef ] WhereClause? ":" NEWLINE Block
ParamList      := Param { "," NEWLINE* Param }
Param          := Ident ":" TypeRef [ "=" Expr ]

Block          := INDENT { Stmt } DEDENT

Stmt           := LetStmt
                | VarStmt
                | AssignStmt
                | ReturnStmt
                | IfStmt
                | MatchStmt
                | ForStmt
                | WhileStmt
                | TransactionStmt
                | BreakStmt
                | ContinueStmt
                | ExprStmt

LetStmt        := "let" Ident [ ":" TypeRef ] "=" Expr NEWLINE
VarStmt        := "var" Ident [ ":" TypeRef ] "=" Expr NEWLINE
AssignStmt     := LValue "=" Expr NEWLINE
LValue         := Ident | Member | OptionalMember | Index | OptionalIndex
ReturnStmt     := "return" [ Expr ] NEWLINE
ExprStmt       := Expr NEWLINE | SpawnExpr

IfStmt         := "if" Expr ":" IfBody { "else" "if" Expr ":" IfBody } [ "else" ":" IfBody ]
IfBody         := NEWLINE Block | InlineStmt
InlineStmt     := Stmt
MatchStmt      := "match" Expr ":" NEWLINE INDENT { MatchCase } DEDENT
MatchCase      := Pattern ( "->" Expr NEWLINE | ":" NEWLINE Block )
                # `Pattern -> Expr` is sugar for `Pattern: return Expr`
ForStmt        := "for" Pattern "in" Expr ":" NEWLINE Block
WhileStmt      := "while" Expr ":" NEWLINE Block
TransactionStmt := "transaction" ":" NEWLINE Block

AppDecl        := "app" StringLit ":" NEWLINE Block
ServiceDecl    := "service" Ident "at" StringLit ":" NEWLINE INDENT { RouteDecl } DEDENT

RouteDecl      := [ RouteAnnotation ] HttpVerb StringLit [ RoutePayload ] "->" TypeRef ":" NEWLINE Block
RouteAnnotation := "@no_openapi"
RoutePayload   := "body" TypeRef | "form" TypeRef
HttpVerb       := "get" | "post" | "put" | "patch" | "delete"

ConfigDecl     := "config" Ident ":" NEWLINE INDENT { ConfigField } DEDENT
ConfigField    := Ident ":" TypeRef "=" Expr NEWLINE

MigrationDecl  := "migration" ( Ident | StringLit | Int ) ":" NEWLINE Block
TestDecl       := "test" StringLit ":" NEWLINE Block
ComponentDecl  := "component" Ident TypeParams? [ "(" NEWLINE* [ ParamList [ "," ] ] NEWLINE* ")" ] WhereClause? ":" NEWLINE INDENT SlotDecl* Block DEDENT
SlotDecl       := "slot" Ident [ ":" TypeRef ] [ "=" Expr ] NEWLINE
```

Types:

```ebnf
TypeRef        := TypeAtom { "?" | "!" [ TypeRef ] }
TypeAtom       := TypeName
                | TypeName "<" TypeRef { "," TypeRef } ">"
                | TypeName "(" [ Expr { "," Expr } ] ")"
TypeName       := Ident { "." Ident }
```

Expressions:

```ebnf
Expr           := CoalesceExpr
CoalesceExpr   := OrExpr { "??" OrExpr }
OrExpr         := AndExpr { "or" AndExpr }
AndExpr        := EqExpr  { "and" EqExpr }
EqExpr         := RelExpr { ("==" | "!=") RelExpr }
RelExpr        := RangeExpr { ("<" | "<=" | ">" | ">=") RangeExpr }
RangeExpr      := AddExpr { ".." AddExpr }
AddExpr        := MulExpr { ("+" | "-") MulExpr }
MulExpr        := UnaryExpr { ("*" | "/" | "%") UnaryExpr }
UnaryExpr      := ("-" | "!") UnaryExpr
                | "await" UnaryExpr
                | "box" UnaryExpr
                | PostfixExpr
PostfixExpr    := PrimaryExpr { Call | Member | OptionalMember | Index | OptionalIndex | BangChain }
Call           := "(" [ ArgList ] ")"
ArgList        := Arg { "," Arg }
Arg            := [ Ident "=" ] Expr
Member         := "." Ident
OptionalMember := "?." Ident
Index          := "[" Expr "]"
OptionalIndex  := "?[" Expr "]"
BangChain      := "?!" [ Expr ]
PrimaryExpr    := Literal
                | Ident
                | "(" Expr ")"
                | StructLit
                | ListLit
                | MapLit
                | InterpString
                | SpawnExpr

StructLit      := Ident "(" [ NamedArgs ] ")"
NamedArgs      := Ident "=" Expr { "," Ident "=" Expr }

ListLit        := "[" [ Expr { "," Expr } ] "]"
MapLit         := "{" [ Expr ":" Expr { "," Expr ":" Expr } ] "}"
SpawnExpr      := "spawn" ":" NEWLINE Block

HtmlBlockSuffix := ":" ( NEWLINE INDENT HtmlChildStmt* DEDENT | Expr )
HtmlChildStmt   := Expr NEWLINE
                | IfStmt
                | ForStmt

# Component call with slot fills: the indented body may contain slot fills before children.
ComponentCallBody := ":" NEWLINE INDENT SlotFill* HtmlChildStmt* DEDENT
SlotFill          := Ident ":" Expr NEWLINE

# HTML attribute shorthand in HTML tag/component call positions:
# - no commas between attrs
# - map literal attrs are rejected
# - attr values are full Expr
HtmlAttr        := Ident "=" Expr
```

Patterns:

```ebnf
Pattern        := "_" | Literal | TypeName [ "(" PatternArgs ")" ]
PatternArgs    := Pattern { "," Pattern }
               | PatternField { "," PatternField }
PatternField   := Ident "=" Pattern
```

Notes:

- `StructLit` is chosen when an identifier (or dotted-path) call has only named arguments and the
  name is not a function. Canonicalization turns it into a call when the name is a function
  declared in the module, imported by name, reached through a module alias, or a member of a local
  value (a method call). A call with any positional argument is always a call.
- Named arguments on function calls (RFC 0021): positional arguments fill parameters in order,
  then each named argument fills the parameter of that name. A positional argument after a named
  one is `FUSE_CALL_POSITIONAL_AFTER_NAMED`; an unknown name (or any name on an unlisted builtin) is
  `FUSE_CALL_UNKNOWN_ARGUMENT`; a parameter filled twice is `FUSE_CALL_DUPLICATE_ARGUMENT`; too
  many arguments or an unfilled parameter without a default is `FUSE_WRONG_ARITY`. Each argument is
  checked against the parameter it fills, and generic inference pairs types the same way.
  Arguments are evaluated once, in source order, then bound; omitted defaults are evaluated after,
  in parameter order. Enum constructors and `Ok`/`Err` take no named arguments. Builtins take
  them only when listed with parameter names in `spec/runtime.md` (RFC 0023); the others
  (`print`, `log`, `db.*`, ...) are positional only, and a name there is `FUSE_CALL_UNKNOWN_ARGUMENT`.
  A call to a listed builtin with names only (`time.format(epoch = 0, fmt = "%Y")`) is
  canonicalized to a call like any function call.
- `spawn` is an expression whose block provides its own newline.
- `HtmlBlockSuffix` is enabled only in statement value positions (`let`/`var` RHS, `return` expr,
  assignment RHS, expression statements). It is parsed only for call expressions and lowered to a call
  with block-sugar args (`{}` attrs if omitted, plus `List<Html>` children).
- HTML block children support expressions, `if`, and `for` statements. Bare string literals in HTML
  blocks are lowered to `html.text(...)`, while non-literal expressions are not coerced.
- `if`/`for` HTML child statements are parser sugar lowered to internal list-producing control
  expressions used only within HTML children lowering.
- HTML tag and component calls accept attribute shorthand (`div(class="hero")`) with full expression
  values; it lowers to a standard attrs map argument (`div({"class": expr})`).
- Commas are not allowed between HTML attributes; use layout-separated attributes
  (`div(class="hero" id="main")`).
- Map literal attrs in HTML tag/component call positions are rejected; use named attrs instead.
- Diagnostics for these rejections include codes `FUSE_HTML_ATTR_COMMA` and `FUSE_HTML_ATTR_MAP`
  in JSON diagnostics output.
- Named call args can use keyword names (`type="button"`, `for="x"`), and named args may omit commas
  when separated by layout (`button(class="x" id="y")` split across lines).
- In HTML attribute shorthand, `_` in any attribute name is normalized to `-`
  (`aria_label` -> `aria-label`, `data_view` -> `data-view`, `hx_post` -> `hx-post`).
- Postfix chains can continue across line breaks when the next token is a postfix continuation
  (`(`, `.`, `[`, `?`, `?!`), so long call/member/index chains can be wrapped line-by-line.
- Call-site type arguments are supported only for typed query reads and grouped-count projection:
  `db.from(...).select([...]).one<T>()`, `.all<T>()`, and `.group_by([...]).count_into<T>()`.
- Typed-query compiler diagnostics use codes `FUSE_TYPED_QUERY_CALL`,
  `FUSE_TYPED_QUERY_TYPE_ARG`, `FUSE_TYPED_QUERY_SELECT`, and
  `FUSE_TYPED_QUERY_FIELD_MISMATCH` in JSON diagnostics output.
- Join queries: `db.from(table).join(table2, left_col, right_col)` emits `INNER JOIN`;
  `.left_join(table2, left_col, right_col)` emits `LEFT JOIN`. Both take the joined table
  name and the two column references as positional string arguments. Join methods may be
  chained. Untyped `.all()` / `.one()` remain valid and return row maps; when a typed
  projection is used via `.all<T>()` / `.one<T>()`, `T` must be a declared `type`.
  No other join types are supported in v1.2; attempts to use `outer`, `cross`, or
  `self` joins produce `FUSE_JOIN_UNSUPPORTED_TYPE`.
- Aggregations: `.group_by([fields]).count()` returns `List<Map<String, Int>>` grouped by the
  given fields, and `.count_into<T>()` projects grouped counts into a declared `type` with
  a `count: Int` field plus every group-by field. `.sum(field)` and `.avg(field)` require
  numeric columns; without `.group_by` they return scalar numeric values, and after
  `.group_by` they return grouped row maps that include the group fields plus the aggregate.
- `@raw_query("justification")` annotates a `db.exec()` or `db.query()` call to suppress
  `FUSE_RAW_QUERY_UNANNOTATED`. The justification string is required and non-empty. An empty
  or missing justification produces `FUSE_RAW_QUERY_NO_JUSTIFICATION`. If the heuristic
  determines the raw call could be expressed as a typed query, `FUSE_RAW_QUERY_AVOIDABLE` is
  emitted alongside. The annotation has no runtime effect. Only built-in annotations (`@`) are
  supported; user-defined annotations are not a planned feature.
- Call argument lists allow line breaks and trailing commas before `)`.
- Function parameter lists allow line breaks and a trailing comma before `)`.
- `if` / `else if` / `else` bodies can use either a normal indented block or an inline single statement
  (`if flag: x = 1`).
- `HtmlBlockSuffix` also supports an inline single child expression (`span(): "FUSE"`).
- `component Name:` declares an HTML component with implicit params `attrs: Map<String,String>`,
  `children: List<Html>`, and named slot values accessible via `slot.Name`; its body must return
  `Html`. Components are called like functions and accept the same HTML attribute shorthand as
  built-in tags.
- `slot Name: Type` declares a named slot inside a component body. Slots are bound to the
  implicit `slot` map parameter and accessed as `slot.Name` within the component body.
  Slots without a default value are required at call sites; missing required slots produce
  `FUSE_SLOT_MISSING`. Unknown slot names at call sites produce `FUSE_SLOT_UNKNOWN`.
  Slot value types are checked against declarations; mismatches produce `FUSE_SLOT_TYPE_MISMATCH`.
- At component call sites, `IDENT ":" Expr` lines in the indented body are parsed as slot fills
  (not HTML children). HTML attributes go inside `()`. Slot fill values are evaluated at call time
  (eagerly), not lazily. A slot that is not provided (or is `null`) takes its default, which is
  evaluated in the scope of the component's own module when the component runs.
- Slots may have any type, and each slot is checked against its own declaration.
- Imported components, referenced by name or as `Module.Component`, accept the same attributes,
  children, and slot fills as local ones.
- Calls to imported components require the caller to declare every capability required by the
  callee component's module; missing capabilities produce `FUSE_COMPONENT_CAPABILITY_MISSING`.
- Component calls outside `app`, `service`, `component`, or `fn ... -> Html` HTML-rendering context produce
  `FUSE_COMPONENT_WRONG_CONTEXT`.
- Practical component convention: use `attrs` as pass-through presentation attributes for the
  outer HTML boundary element, and read named keys from `attrs` only when the component
  intentionally documents them.
- Practical component convention: use `children` as the component content slot for already-built
  `Html`; keep request/DB shaping outside the component and pass rendered fragments in.
- Boundary-safe UI composition convention: normalize boundary data into typed values before
  rendering, instead of treating raw request/DB maps as reusable component contracts.
- In HTML attribute shorthand, `aria-*` attribute names and values are validated at compile time:
  unknown `aria-*` attributes are rejected; `aria-role` is not a valid attribute (use `role`);
  `aria-hidden`, `aria-expanded`, `aria-checked`, and `aria-pressed` only accept `"true"` or `"false"`;
  `aria-level` only accepts a numeric string.

See also: [AST model (structural spec)](#ast-model-structural-spec), [Type system (current static model)](#type-system-current-static-model), [Runtime semantics](runtime.md).

---

## AST model (structural spec)

The AST shape matches `crates/fusec/src/ast.rs`.

Program:

- `Program { requires: Vec<RequireDecl>, items: Vec<Item> }`
- `RequireDecl { capability }`

Items:

- `Import(ImportDecl)`
- `Type(TypeDecl)`
- `Enum(EnumDecl)`
- `Fn(FnDecl)`
- `Component(ComponentDecl)`
- `Service(ServiceDecl)`
- `Config(ConfigDecl)`
- `App(AppDecl)`
- `Migration(MigrationDecl)`
- `Test(TestDecl)`

Declarations:

- `TypeDecl { name, fields, derive, doc }`
- `TypeDerive { base, without }`
- `FieldDecl { name, ty, default }`
- `EnumDecl { name, variants, doc }`
- `EnumVariant { name, payload }`
- `FnDecl { name, type_params, params, ret, where_clause, body, doc }`
- `ComponentDecl { name, type_params, params, where_clause, body, doc }`; implicit params `attrs: Map<String, String>` and `children: List<Html>` are injected into the body scope alongside any explicit params; the return type is `Html`
- `ServiceDecl { name, base_path, routes, doc }`
- `RouteDecl { verb, path, body_type, form_type, ret_type, body, no_openapi }`
- `ConfigDecl { name, fields, doc }`
- `ConfigField { name, ty, value }`
- `AppDecl { name, body, doc }`
- `MigrationDecl { header, body, doc }`
- `TestDecl { name, body, doc }`

Statements:

- `Let { name, ty, expr }`
- `Var { name, ty, expr }`
- `Assign { target, expr }`
- `Return { expr }`
- `If { cond, then_block, else_if, else_block }`
- `Match { expr, cases }`
- `For { pat, iter, block }`
- `While { cond, block }`
- `Transaction { block }`
- `Expr(expr)`
- `Break`
- `Continue`

Expressions:

- `Literal`
- `Ident`
- `Binary(op, left, right)`
- `Unary(op, expr)`
- `Call(callee, args, type_args)` where args are `CallArg { name, value, is_block_sugar }`
- `Member(base, name)`
- `OptionalMember(base, name)`
- `Index(base, index)`
- `OptionalIndex(base, index)`
- `StructLit(name, fields)`
- `ListLit(items)`
- `MapLit(pairs)`
- `InterpString(parts)`
- `Coalesce(left, right)`
- `BangChain(expr, error?)`
- `Spawn(block)`
- `HtmlIf(cond, then_children, else_if, else_children)` (internal parser-sugar node)
- `HtmlFor(pat, iter, body_children)` (internal parser-sugar node)
- `Await(expr)`
- `Box(expr)`

Patterns:

- `Wildcard`
- `Literal`
- `Ident`
- `EnumVariant(name, args...)`
- `Struct(name, fields...)`

See also: [Grammar (EBNF approximation)](#grammar-ebnf-approximation), [Type system (current static model)](#type-system-current-static-model).

---

## Type system (current static model)

### Base types

- `Int`, `Float`, `Bool`, `String`, `Bytes`, `Html`
- `Id`, `Email`
- `Locale`: exported by `std:i18n` only (RFC 0022). A nominal scalar whose values are the
  configured `[i18n] locales`; `String` and `Locale` do not unify. It has no literal and no
  constructor (`Locale(...)` is an error), no fields (`l.tag` is an error), and cannot be
  interpolated (`"${l}"` is an error; use `I18n.tag(l)`). `==` and `!=` compare two `Locale`s.
  `Locale?`, `List<Locale>` and `Map<String, Locale>` work like any element type. As a route
  parameter it is written by its imported name: `{lang: Locale}`.
- `Error`
- `List<T>`, `Map<K,V>`, `Option<T>`, `Result<T,E>`
- user-defined `type` and `enum` are nominal

Reserved namespace:

- `std.Error.*` is reserved for standardized runtime error behavior.

### Optionals (`T?`)

- `T?` desugars to `Option<T>`.
- `null` is the optional empty value.
- `x ?? y` is null-coalescing.
- `x?.field` and `x?[idx]` are optional access forms.
- `x?[idx]` accepts a `List` or `Map`, optional or not, and has the optional element type. It is
  `null` when `x` is `null`, when `idx` is out of range for a list, or when a map has no such key.
- `Some` / `None` are valid match patterns.
- If a user enum declares a variant named `Some` or `None`, the value decides: a value of an enum
  that declares the variant is matched as that enum's variant, and any other value (`null` or a
  bare `T` of `T?`) is matched as an optional. Both backends behave this way.

### Results (`T!` / `T!E`)

- `T!E` desugars to `Result<T, E>`.
- `T!` is invalid; result types must declare an explicit error domain.
- for function/service return boundaries, each `E` must be a declared nominal `type` or `enum`, or a builtin `fs.error` / `http.error` (including chained forms like `T!AuthError!DbError`)
- `expr ?! err` applies bang-chain error conversion.
- `expr ?!` is propagation-only for `Result<T,E>`; `Option<T> ?!` requires an explicit `err`.
- `Ok(expr)` and `Err(expr)` are expressions that build a `Result<T, E>` value (RFC 0019). They take
  exactly one positional argument and need an expected type `Result<T, E>`:
  - Sources of an expected type: a function, impl method or route return type (for `return` and the
    final expression, including the branches of a final `if` / `match`), a `let` / `var`
    annotation, the target of an assignment, a call argument whose parameter type is known, and the
    elements of a list whose expected type is `List<Result<..>>`. With no expected type the
    constructor is an error: `cannot infer the Result type of Ok(...); add a type annotation`.
  - `Ok(e)`: `e` must be assignable to `T`. `Err(e)`: `e` must be assignable to `E`; for a chained
    domain `T!A!B`, `e` may be a value of any listed domain, as with `?!`.
  - The type of the constructor is the expected `Result<T, E>`. An `Err` whose argument is itself a
    `Result` is not flattened, and payloads are not widened (`Ok(null)` needs an optional `T`).
  - A user declaration named `Ok` or `Err` (type, function, local, import) takes priority over the
    constructor in expression position; a top-level `fn` or `type` with that name gets a warning.
  - `return Err(e)` behaves like `return null ?! e`; `return Ok(x)` like `return x`.

### Function values

- A function is not a value: naming a function, a method or a builtin without calling it (`let f =
  add`, `let g = text.slice`, `print(add)`) is `FUSE_FUNCTION_AS_VALUE`. Functions can only be
  called, so both backends agree (the native backend has no function values).
- A function returns the value of its last statement when its body does not `return`: the value of
  an expression statement, `()` for `let`, `var`, assignments and loops, and for an `if` without
  `else` whose condition is false. Both backends behave this way.
- A function with a declared return type other than `Unit` must not be able to end without a
  value: when its last statement is a `let`, `var`, assignment, `for` or `while` loop (other than
  `while true`), an `if` without `else`, or an `if` / `match` with a branch that ends that way, sema
  reports `function `f` can end without returning a value of type T; add a `return``.
- An inline `match` arm `pattern -> expr` returns from the function; use the block form to continue
  after the `match`.

### Refined types

Refinements attach predicates to primitive base types in type positions:

- `String(1..80)`
- `Int(0..130)`
- `Float(0.0..1.0)`
- `String(regex("^[a-z0-9_-]+$"))`
- `String(1..80, regex("^[a-z]"), predicate(is_slug))`

Constraint forms:

- range literals (`1..80`, `0..130`, `0.0..1.0`)
- `regex("<pattern>")` on string-like bases
- `predicate(<fn_ident>)` where the function signature is `fn(<base>) -> Bool`

### Type inference

- local inference for `let` / `var`
- function parameter types are required
- function return type is optional

### `+` operator

`+` is defined for these operand pairs; other pairs are invalid:

- numeric pairs (`Int`, `Float`): addition; the result is `Float` if either operand is `Float`.
- pairs where either operand is `String`: concatenation into a `String`.
- `List<T> + List<T>`: a new list holding the left elements followed by the right elements.
  Neither operand changes. Element types are unified as in a list literal, so `[]` takes the other
  operand's element type and incompatible element types are invalid.

### Comparison operators

- Equality operators (`==`, `!=`) are defined for same-typed scalar pairs:
  `Int`, `Float`, `Bool`, `String`, and `Bytes`.
- Relational operators (`<`, `<=`, `>`, `>=`) are defined for numeric pairs (`Int`, `Float`).
- Comparisons outside supported operand pairs are invalid.

Runtime error behavior for unsupported pairs is defined in
[Expression operator behavior](runtime.md#expression-operator-behavior).

### Structural vs nominal

- user-defined `type` and `enum` are nominal
- anonymous record types are not part of the current grammar

### Type derivations (`without`)

`type PublicUser = User without password, secret` creates a new nominal type derived from `User`
with listed fields removed. Field types/defaults are preserved for retained fields.

Base types can be module-qualified (`Foo.User`). Unknown base types or fields are errors.
Loader diagnostics for derived-type failures use stable codes `FUSE_TYPE_DERIVE_BASE`,
`FUSE_TYPE_DERIVE_FIELD`, and `FUSE_TYPE_DERIVE_CYCLE`.

### Spawn static restrictions

Inside a `spawn` block, semantic analysis rejects:

- `box` capture/use (including captured outer boxed bindings)
- runtime side-effect builtins (`db.*`, `serve`, `print`, `input`, `log`, `env`, `env_int`, `env_float`, `env_bool`, `asset`, `svg.inline`, `fs.*`)
- `process.exit`
- mutation of captured outer bindings

Structured task lifetime checks are also enforced at compile time:

- detached task expressions are rejected
- spawned task bindings must be awaited before leaving lexical scope
- reassigning a spawned task binding before `await` is rejected

These restrictions are part of the language contract for deterministic cross-backend concurrency.

See also: [Imports and modules (current)](#imports-and-modules-current), [Runtime semantics](runtime.md), [Scope + constraints](../governance/scope.md).

### Builtin namespaces

`db`, `json`, `html`, `svg`, `request`, `response`, `http`, `time`, `crypto`, `text`, `list`,
`fs`, `process`

A user declaration, local binding, or import with one of these names takes precedence over the
builtin namespace.

`process.exit` is rejected (`FUSE_EXIT_CONTEXT`) inside `service` route bodies, `spawn` blocks,
`transaction` blocks, and `test` blocks. The restriction is lexical: it does not follow calls into
functions.

### Transaction static restrictions

`transaction:` defines a compiler-constrained block for deterministic DB transaction scope.

Inside a `transaction` block, semantic analysis rejects:

- `spawn` expressions
- `await` expressions
- early `return`
- loop control flow (`break` / `continue`)
- capability use outside `db`
- `process.exit`

Module-level guardrails for `transaction` blocks:

- the containing module must declare `requires db`
- the containing module must not declare non-`db` capabilities

See also: [Imports and modules (current)](#imports-and-modules-current), [Runtime semantics](runtime.md#database-sqlite-only), [Scope + constraints](../governance/scope.md).

---

## Imports and modules (current)

`import` declarations are resolved at load time.

Import path classification:

- paths with no explicit extension are module imports and default to `.fuse`
- explicit `.fuse` paths are module imports
- explicit `.md` paths are Markdown asset imports
- explicit `.json` paths are JSON asset imports
- explicit `.css`, `.js`, `.mjs` and `.svg` paths are web asset imports (RFC 0024)
- any other explicit extension in import position is rejected as unsupported

Module imports register an alias for qualified access (`Foo.bar`, `Foo.Config.field`, `Foo.Enum.Variant`).
Named imports bring specific items into local scope.

Module import resolution rules:

- `import Foo` loads `Foo.fuse` from the current file directory.
- `import X from "path"` loads `path` relative to current file; `.fuse` is added if missing.
- `import {A, B} from "path"` loads module and imports listed names into local scope.
- `import X as Y from "path"` loads `path` and registers the module under alias `Y` for qualified access.
- `import X from "std:htmx"` and `import X from "std:i18n"` load built-in stdlib modules (`std.Error` is the
  error-type module). `std:i18n` is generated from the `[i18n]` section of `fuse.toml`; it exports the
  `Locale` type, a built-in scalar like `Id` and `Email` that is not assignable from or to `String`
  and has no literal, field or interpolation form (RFC 0022; see `runtime.md`).
- `import X from "i18n:<name>"` loads the module generated from the message catalog `<name>` declared
  in `[i18n.catalogs]`: one function per message key, typed from the default locale's file (see
  `runtime.md`). `i18n:` and `std:` are the reserved import prefixes.
- `import X from "root:path/to/module"` loads from package root (`fuse.toml` directory); if no manifest is found, root falls back to the entry module directory.

Asset import rules:

- asset imports are supported only as `import Name from "path.ext"` where `ext` is `.md`, `.json`, `.css`, `.js`, `.mjs` or `.svg`
- `root:` and `dep:` path resolution apply to asset imports using the same repository/package rules
  as module imports
- `.md` imports bind a local immutable `String` containing the exact UTF-8 file contents
- `.json` imports bind a local immutable runtime value equivalent to `json.decode(text)`; static
  typing remains intentionally conservative
- `.css`, `.js`, `.mjs` and `.svg` imports (RFC 0024) bind an immutable `Asset` with the `String`
  fields `url`, `integrity` and `text`; any other field is a type error. `Asset` has no literal and
  no constructor and cannot be named in a type annotation. `url` is the content-addressed public
  URL `/_assets/<stem>.<hash>.<ext>` (see `spec/runtime.md`); `integrity` is the `sha384-...`
  Subresource Integrity digest; `text` is the exact UTF-8 contents, so an SVG imports inline with
  `html.raw(Logo.text)`. A missing or unreadable file is a load-time error
- asset imports are values, not modules: they do not create a namespace and do not expose named exports
- `import {A, B} from "./data.json"` and `import X as Y from "./data.json"` are load-time errors
- JSON/LSP diagnostics for asset import form and extension failures use stable codes
  `FUSE_IMPORT_ASSET_FORM` and `FUSE_IMPORT_UNSUPPORTED_EXTENSION`

Notes:

- module imports do not automatically import all members into local scope
- named imports do not create a module alias
- asset imports do not create a module alias or a named-export set
- function symbols are module-scoped (not global across all loaded modules)
- unqualified function calls resolve in this order: current module, then named imports
- module-qualified calls (`Foo.bar`) resolve against the referenced module alias
- duplicate imported binding names in one module are load-time errors and use
  code `FUSE_IMPORT_DUPLICATE`
- duplicate function names across different modules are allowed
- module-qualified type references are valid in type positions (`Foo.User`, `Foo.Config`)
- dependency imports use `dep:` import paths (for example, `dep:Auth/lib` or `dep:Fixtures/data.json`)
- root-qualified imports use `root:` import paths (for example, `root:lib/auth` or `root:content/policy.md`)
- missing asset files, unreadable files, invalid UTF-8, invalid JSON syntax, unsupported asset
  forms, and unsupported explicit extensions are load-time diagnostics attached to the import path
- named-import lookup failures use code `FUSE_IMPORT_UNKNOWN`
- asset load failures use codes `FUSE_ASSET_MISSING`, `FUSE_ASSET_READ`, `FUSE_ASSET_UTF8`, and
  `FUSE_ASSET_JSON_INVALID`

Package dependency resolution (`dep:` imports):

- dependencies are declared in `fuse.toml` under `[dependencies]` using any of three syntaxes:
  `Auth = "./deps/auth"` (bare path), `Auth = { path = "./deps/auth" }` (inline table),
  `[dependencies.Auth] path = "./deps/auth"` (section table).
- `dep:<Name>/<path>` resolves against `<dep-root>` using ordinary import classification:
  module targets default to `.fuse` when no extension is present, while explicit `.md` / `.json` /
  `.css` / `.js` / `.mjs` / `.svg` targets remain asset imports.
- dependency resolution is transitive: each dependency's own `fuse.toml` is read and its
  named sub-dependencies are merged into the consumer's dep map; the direct consumer's deps
  always shadow any same-named sub-dependencies.
- cross-package dependency cycles are a load-time error; the diagnostic identifies the full
  cycle path with `→` separators (for example, `circular import: A → B → A`).
- dependency-cycle diagnostics use stable code `FUSE_DEP_CYCLE`
- attempting to use an undeclared dependency name emits a structured error naming the unknown
  dep and listing all declared deps (for example, reporting `Foo` as unknown and listing `Auth` and `Math` as the available options).
- malformed `dep:` and `root:` imports use stable codes `FUSE_IMPORT_DEP_PATH`,
  `FUSE_IMPORT_ROOT_PATH`, and `FUSE_IMPORT_ROOT_ESCAPE`; undeclared dependencies use
  `FUSE_IMPORT_UNKNOWN_DEPENDENCY`
- duplicate exported nominal/config/service/app symbols across loaded modules use code
  `FUSE_SYMBOL_DUPLICATE`
- `fuse deps lock` rewrites `fuse.lock` for the selected package to match the resolved
  dependency graph.
- `fuse deps lock --check` must fail with code `FUSE_LOCK_OUT_OF_DATE` when the current
  lockfile differs from the resolved dependency graph.
- `fuse check|run|build|test --frozen` must fail with code `FUSE_LOCK_FROZEN` before command
  execution if dependency resolution would change `fuse.lock`.
- `fuse deps publish-check` walks all `fuse.toml` files under the selected root and reports
  per-package manifest-entry or lock-readiness failures.
- `fuse clean --cache` removes `.fuse-cache` directories under the selected root; when no path
  is supplied it uses the current working directory, and `--manifest-path <path>` may point to
  either a package directory or a `fuse.toml` file.
- the `fuse check --workspace` flag walks the directory tree from the current working directory,
  discovers all `fuse.toml` manifests that declare a `[package].entry`, and checks each package
  independently; results are summarised with a per-package pass/fail line followed by a total.
- in `--workspace` mode, a lightweight file-timestamp cache (`.fuse-cache/check-<hash>.tsv`) is
  maintained per entry point; a workspace check that hits a valid cache prints
  `check: ok (cached, no changes)` and exits immediately; the cache is invalidated after any
  diagnostic error and when the compiler build changes (the header line records the version and the
  executable's size and mtime); these caches are not automatically swept outside command-specific invalidation,
  so `fuse clean --cache` is the supported manual prune path.

Module capabilities:

- modules may declare capability requirements with top-level `requires` declarations
- allowed capabilities are `db`, `crypto`, `network`, `time`, and `fs`
- duplicate capability declarations in one module are semantic errors
- capability checks are compile-time only (no runtime capability guard)
- calls requiring capabilities are rejected when the current module does not declare them
- `requires db` gates `db.exec/query/one/from` and query-builder calls reachable from `db.from(...)`
  (`select`, `where`, `order_by`, `limit`, `insert`, `upsert`, `update`, `delete`, `count`, `one`, `all`, `exec`, `sql`, `params`)
- typed query forms (`one<T>()`, `all<T>()`) are compile-time checked:
  the type argument must be a declared `type`, and `select([...])` columns must match its fields
- `requires network` gates `serve(...)` and outbound `http.*` client builtins
  (`http.request`, `http.get`, `http.post`)
- `requires time` gates access to runtime `time.*` builtins (`now`, `format`, `parse`, `sleep`)
- `requires crypto` gates access to runtime `crypto.*` builtins (`hash`, `hmac`, `random_bytes`, `constant_time_eq`)
- `requires fs` gates access to runtime `fs.*` builtins (`read`, `write`)
- call sites to imported module functions must declare every capability required by the callee module
  (capability leakage across module boundaries is rejected)
- `transaction` blocks are valid only in modules with `requires db` and no additional capabilities

Strict architecture mode (`--strict-architecture`) adds compile-time architectural checks:

- capability purity: modules must not declare unused capabilities
- cross-layer cycle detection: import graphs that form cycles between logical layers are rejected
- error-domain isolation: a module's function/service boundary signatures must not mix error
  domains from multiple modules

See also: [Services and declaration syntax](#services-and-declaration-syntax), [README](../README.md).

---

## Services and declaration syntax

Route syntax uses typed path params inside the route string, for example:

```fuse
get "/users/{id: Id}" -> User:
  ...
```

The `body` keyword introduces the request body type:

```fuse
post "/users" body UserCreate -> User:
  ...
```

The `form` keyword introduces an `application/x-www-form-urlencoded` request body type:

```fuse
post "/login" form LoginForm -> Session:
  return Auth.login(form.username, form.password)
```

Static semantics for route payload declarations:

- a route may declare at most one payload binder; using both `body` and `form` on the same route
  produces `FUSE_FORM_BODY_CONFLICT`
- `body T` and `form T` require `T` to resolve to a declared `type`
- `form T` binds the identifier `form` inside the route body, analogous to `body` for JSON payloads
- `form T` is restricted to flat boundary-safe field types: scalar/refined scalar fields and
  optional forms of those fields are allowed
- `form T` must not contain nested nominal types, `List` fields, or `Result`-typed fields;
  violations produce `FUSE_FORM_UNSUPPORTED_TYPE`

`@no_openapi` is a built-in route annotation:

```fuse
service Notes at "/":
  @no_openapi
  get "/notes/row" -> Html:
    ...
```

Static semantics for `@no_openapi`:

- it is valid only on route declarations inside a `service` block; other positions produce
  `FUSE_ANNOTATION_WRONG_CONTEXT`
- it does not accept arguments; `@no_openapi(...)` produces `FUSE_ANNOTATION_NO_ARGS`
- annotated routes are otherwise parsed and type-checked normally; the annotation only affects
  OpenAPI generation/runtime docs UI inclusion, which is defined in `runtime.md`

Binding/encoding/error semantics for routes are runtime behavior and are defined in `runtime.md`.

HTTP-specific route primitives (`request.header/cookie`,
`response.header/cookie/delete_cookie`, and outbound `http.request/get/post`) are runtime
semantics owned by `runtime.md`.

See also: [Runtime semantics](runtime.md), [Error model](runtime.md#error-model), [Boundary model](runtime.md#boundary-model).


## Interface contracts and generic callables (v1.1)

### Interface declarations and impl blocks

Static surface:

- `interface Name:` declares a named set of member signatures.
- `impl Interface for Type:` declares a concrete satisfaction relationship.
- `interface` names are exportable/importable like `type` and `enum` names.
- `impl` blocks are not importable by name.

Static semantics:

- Interface names are not ordinary runtime values and are not valid type expressions in value/type
  positions such as `let x: Interface`, route return types, or struct fields.
- `Self` is only valid inside interface member signatures and impl member signatures/bodies.
- Instance members use an implicit immutable `self: ConcreteTarget`; associated members do not.
- An impl must provide every required interface member for its `(interface, target)` pair.
- An impl member's explicit parameter list, defaults, and return type must match the interface
  member after substituting `Self` with the concrete target type, including generic arity,
  parameter types, return/error types, and `where` constraints.
- Duplicate impls for the same `(interface, target)` pair in the same package are rejected.
- Orphan impls are rejected: a package may only define an impl when it owns the interface or the
  target type.
- An impl target must be a nominal data type (`type` or `enum`, including imported equivalents).

Diagnostic codes for interface contracts:

- `FUSE_IMPL_DUPLICATE`
- `FUSE_IMPL_INCOMPLETE`
- `FUSE_IMPL_SIGNATURE_MISMATCH`
- `FUSE_IMPL_ORPHAN`
- `FUSE_INTERFACE_NOT_A_TYPE`
- `FUSE_INTERFACE_DYNAMIC_USE`

### Generic type parameters and `where` clauses

Type parameters are allowed on `fn` declarations, `interface` member signatures, `impl` methods,
and `component` declarations. They are not allowed on `type`, `enum`, `interface` headers, `impl`
blocks, `app`, `test`, or service route declarations.

`where` is a contextual identifier: it is only parsed as a keyword in trailing clause position
after a declaration. It is not globally reserved, so existing uses such as `.where(...)` in
query-builder expressions remain valid and unchanged.

Semantic rules:

- Each type parameter name must be unique within one declaration (`FUSE_GENERIC_DUPLICATE_TYPE_PARAM`).
- A `where` clause may attach at most one interface constraint per type parameter in v1.1.
  Multiple constraints on one parameter are diagnosed as `FUSE_WHERE_MULTI_CONSTRAINT`.
- An interface name referenced in a `where` clause must be visible in scope
  (`FUSE_WHERE_UNKNOWN_INTERFACE`).
- Type inference at a generic call site uses explicit type arguments, value argument types, and
  receiver type only. Return-type context does not drive inference.
- A generic call where one or more type parameters cannot be inferred is diagnosed as
  `FUSE_GENERIC_INFERENCE` and requires explicit type arguments.
- Explicit call-site type arguments are written `fn<T>(args)`. Wrong arity or type args on a
  non-generic callable are diagnosed as `FUSE_GENERIC_CALL_TYPE_ARG`.
- Constrained member calls on a type-parameter receiver (`x.method()` where `x: T`, `T: I`) are
  resolved through the named interface constraint at compile time.
- All generic callable dispatch is frontend-monomorphized before interpreter and native lowering.
  No runtime generic dispatch or trait-object behavior is introduced.

Diagnostic codes for generic callables and `where`:

- `FUSE_GENERIC_DUPLICATE_TYPE_PARAM`
- `FUSE_GENERIC_CALL_TYPE_ARG`
- `FUSE_GENERIC_INFERENCE`
- `FUSE_WHERE_UNKNOWN_INTERFACE`
- `FUSE_WHERE_MULTI_CONSTRAINT`
