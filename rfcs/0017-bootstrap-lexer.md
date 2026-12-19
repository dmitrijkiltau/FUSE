# RFC 0017: Bootstrap Lexer, Compared Token by Token with `lexer.rs`

- Status: Implemented
- Authors: FUSE maintainers (draft)
- Created: 2026-12-17
- Updated: 2026-12-17
- Related PRs: N/A
- Related issues: N/A (follow-up named in RFC 0015, Rollout plan)

## Summary

Write the FUSE lexer in FUSE (`bootstrap/lexer/`) and prove it equal to
`crates/fusec/src/lexer.rs`: for every input in a fixed corpus, the same tokens (kind, payload,
byte span) and the same diagnostics (message, span), on the AST, native and AOT backends.

The long-term intent is that the FUSE lexer replaces the Rust one. This RFC does not switch the
compiler. It builds the FUSE lexer, the equivalence proof, and the list of gates that must pass
before a switch is proposed (section 9). The Rust lexer stays as the stage-0 seed and as a
permanent test oracle.

To make the port exact, it also adds two builtins, `text.to_int` and `text.to_float` (section 6),
because the language today has no way to turn a numeric lexeme into a number.

## Motivation

RFC 0015 added `text`, `list`, `fs`, `process.exit`, `?[` and list scaling so that "a lexer is the
smallest meaningful first step" toward tooling written in FUSE. `examples/lexer_sketch.fuse`
shows the surface handles identifiers, integers and indentation, but it is a sketch: no strings,
floats, keywords, punctuation, doc comments or diagnostics, and nothing checks it against the real
lexer.

A lexer has a precise oracle (`lexer.rs`, 506 lines), exercises text scanning, state machines,
records, maps and lists, and every disagreement is either a bug in the port, a documented quirk of
the Rust lexer, or a gap in the language. Probing for this RFC already found two gaps (sections 6
and 8). A lexer written in the language it lexes is also the first step to a compiler that no
longer depends on a second implementation language.

## Non-goals

- Making `fusec` call the FUSE lexer. That is a separate RFC, written after the gates in section 9
  pass.
- Deleting or changing `lexer.rs`. It stays as the oracle even after a switch (section 9).
- Changing what `lexer.rs` accepts. Quirks found by the comparison are recorded (section 5); a fix
  is a separate change with its own spec update.
- A FUSE parser, sema or code generator.
- Unicode identifiers, new token kinds, or any change to `token.rs`.
- Fixing the list-in-record cost found in section 8. It is recorded as finding F10 with a measured
  reproducer; the lexer is written within its limits.

## Detailed design

### 1. Authority and fidelity rule

`lexer.rs` defines the behavior, including behavior that looks accidental. The FUSE lexer
reproduces it. Each quirk is listed in section 5 with its `lexer.rs` line and a corpus file that
pins it, so a later fix to the Rust lexer breaks a named test instead of silently diverging.

### 2. Layout

```
bootstrap/lexer/lexer.fuse      # module: lex(src: String) -> LexResult
bootstrap/lexer/dump.fuse       # driver: reads --path, prints the canonical dump
bootstrap/lexer/bench.fuse      # times `lex` alone, for the G2 report (section 9.1)
bootstrap/lexer/corpus/*.fuse   # one input per section 5 row
scripts/bootstrap_lexer_check.sh
crates/fusec/tests/bootstrap_lexer_parity.rs
crates/fusec/tests/support/token_dump.rs   # Rust-side canonical dump (tests only)
```

The directory name does not constrain a later switch; moving it is a rename. It sits outside
`examples/` so `check_examples.sh` does not treat it as an example.

`lexer.fuse` exports:

```fuse
type Token:
  kind: String               # Indent, Dedent, Newline, Eof, Ident, Int, Float, String,
                             # InterpString, Bool, Null, DocComment, Keyword, Punct
  text: String               # Ident/String/DocComment content, keyword or punct source text
  int_value: Int             # kind == Int
  float_value: Float         # kind == Float
  bool_value: Bool           # kind == Bool
  segments: List<Segment>    # kind == InterpString
  start: Int                 # byte offsets into the UTF-8 source, like `Span`
  end: Int

type Segment:
  is_expr: Bool
  text: String               # text content, or the unescaped expression source
  offset: Int                # expression only: byte offset in the whole source

type LexDiag:
  start: Int
  end: Int
  message: String

type LexResult:
  tokens: List<Token>
  diags: List<LexDiag>
```

The token carries real values (`int_value`, `float_value`), not lexemes. A parser consuming it
later needs them, and a lexer that defers conversion would not be a replacement. `lex` returns
both lists rather than a `Result`: `lexer::lex` keeps scanning after an error, and the diagnostics
are part of the contract. `lexer.fuse` is pure (no capability); `dump.fuse` requires `fs`.

### 3. Canonical dump (the comparison contract)

Both sides print the same text. One line per token, then one per diagnostic:

```
T <start>..<end> <Kind>[ <payload>]
D <start>..<end> <json-string-message>
```

| Kind | Payload |
|---|---|
| `Indent`, `Dedent`, `Newline`, `Eof`, `Null` | none |
| `Ident`, `String`, `DocComment` | the string, JSON-encoded |
| `Keyword` | keyword text (`Keyword::as_str`), e.g. `fn` |
| `Punct` | source text of the punctuation, e.g. `?!`, `=>` |
| `Bool` | `true` / `false` |
| `Int` | decimal `i64` |
| `Float` | `Display` of the `f64` (`1`, `0.1`, `inf`); FUSE `"${x}"` uses the same formatter (`interp/mod.rs:318`) |
| `InterpString` | segments in order, space-separated: `T<json>` for text, `E<json>@<offset>` for an expression |

JSON encoding is `fuse_rt::json`'s string encoder on the Rust side and `json.encode` on the FUSE
side, the same function. The Rust dumper lives in `tests/support/token_dump.rs`, deliberately not
a `fusec` flag: a `--dump-tokens` option would be a new tooling-surface commitment.

The comparator reports the first divergence as `token <index>: rust=<line> fuse=<line>` (or
`diag <index>`) with 3 preceding lines of each side, then exits non-zero. Tokens and diagnostics
are two ordered sequences; their interleaving is not part of the contract.

### 4. Structure of the FUSE lexer

`lexer.rs` indexes a `&str` by byte; FUSE strings are not indexable and `text.chars` yields
scalar values. The port keeps two parallel lists and converts at the edges:

- `cs: List<String>`: `text.chars(src)`.
- `offs: List<Int>`: `offs[i]` is the byte offset of `cs[i]`, plus a final entry equal to
  `text.byte_len(src)`.

Every span is `offs[char_index]`; no other byte arithmetic exists. `text.slice` is not used for
lexemes: it takes a scalar index and so costs O(start) per call.

**Ownership discipline (forced by section 8).** `tokens`, `diags` and `offs` are local variables
of the single `lex` function and grow only with `xs = xs + [e]`. They are never stored in a record
or struct field while still being appended to. Helpers return records of scalars and strings; a
list inside a returned record (a string literal's segments) is built once inside the helper, never
appended through the record. This is also how `lexer.rs` is shaped: `lex_string_literal` returns
`(kind, end)` and the caller pushes.

Mapping to `lexer.rs`:

| `lexer.rs` | FUSE | Notes |
|---|---|---|
| `lex` line loop (`split_inclusive('\n')`) | `lex` | precomputed line start/end char indexes; `indent_stack`, `nesting`, `string_resume_at` as locals |
| `lex_string_literal` | `lex_string` | returns `StringScan { kind, text, segments, end, diag1, diag2 }`; scans the whole source from the quote, not the line |
| `unescape_fragment` | `unescape` | |
| `match_punct`, `Keyword::from_str` | `punct_at`, `keyword_text` | two-char forms first, same order |
| `is_ident_start/continue`, `char::is_whitespace` | `Map<String, Bool>` sets | ASCII sets; Unicode whitespace set (Q1) |
| `is_postfix_continuation_line` | `is_postfix_continuation` | prefixes `.`, `?.`, `?[`, `?!` |
| `parse::<i64>().unwrap_or(0)`, `parse::<f64>().unwrap_or(0.0)` | `text.to_int(s) ?? 0`, `text.to_float(s) ?? 0.0` | section 6 |

### 5. Behaviors the port must reproduce

Each row is pinned by a `corpus/` file named after its stem and must appear in the dump
unchanged. "Rust line" is `crates/fusec/src/lexer.rs` at `4ab6705`.

| # | Behavior | Rust line | Corpus stem |
|---|---|---|---|
| Q1 | Whitespace between tokens is `char::is_whitespace` (Unicode White_Space: U+0009–000D, 0020, 0085, 00A0, 1680, 2000–200A, 2028, 2029, 202F, 205F, 3000), not just space/tab; indentation counting treats only space and tab as columns | 143, 41-52 | `unicode_whitespace` |
| Q2 | Identifiers are ASCII `[A-Za-z_][A-Za-z0-9_]*`; any other character is an `unexpected character` diagnostic spanning that one scalar, scanning continues | 153, 272-276 | `non_ascii_ident` |
| Q3 | Keyword check precedes `true`/`false`/`null`; `get`, `post`, `at`, `body`, `form`, `test`, `table`... are keywords everywhere, never identifiers | 164-172 | `contextual_words` |
| Q4 | Integer literal that overflows `i64` becomes `Int(0)` with no diagnostic | 195, 227 | `int_overflow` |
| Q5 | `1..2` is `Int`, `DotDot`, `Int`; `1.` is `Int`, `Dot`; `1.5` is one `Float`; `1.e3` is `Int`, `Dot`, `Ident`; there is no exponent form; a float literal beyond f64 range is `Float(inf)` | 193-227 | `number_edges` |
| Q6 | Tab in indentation emits `tabs are not allowed for indentation` over the whole line, before comment handling; the tab counts as one column | 73-78 | `tab_indent` |
| Q7 | Lines with only whitespace or a `#` comment (not `##`) produce no tokens and do not change indentation; `##` produces `DocComment` (text after `##`, left-trimmed) then `Newline` | 62-69, 80-91, 123-135 | `comments` |
| Q8 | Indent/dedent is computed only when `nesting == 0`, and not on lines starting with `.`, `?.`, `?[`, `?!` | 71, 93 | `postfix_continuation` |
| Q9 | `Newline` is emitted per line only at `nesting == 0` and not inside a multiline string; its span is the line end (a `\r` before `\n` is inside the line, so `\r\n` files put the span after the `\r`) | 279-284 | `crlf` |
| Q10 | Unmatched closer: `unmatched closing delimiter`, nesting stays 0; at EOF `unclosed delimiter` at `offset..offset` | 259-265, 287-289 | `delimiters` |
| Q11 | String escapes: `\n \t \r \\ \"` map; any other escaped character stands for itself (`\$`, `\q`); a trailing lone `\` ends the scan | 331-346 | `string_escapes` |
| Q12 | `"""` strings run across lines; the next line resumes after the closing quotes (`string_resume_at`); a resumed line that is otherwise empty still emits `Newline` when `nesting == 0` | 28-37, 62-69, 243-246 | `multiline_string` |
| Q13 | `${...}` scanning runs on the whole source with brace depth and a nested-string state; the expression source goes through `unescape_fragment`; `offset` is the byte offset after `${`; `unterminated interpolation` spans `start..k` | 348-396 | `interpolation` |
| Q14 | An unterminated single-line string stops at `\n` (not consumed) and reports `unterminated string literal` over `start..j` | 323-325, 405 | `unterminated_string` |
| Q15 | Dedent tokens at EOF have span `offset..offset`; `Eof` is last, same span | 291-304 | `eof_dedents` |

### 6. `text.to_int` and `text.to_float`

**Is it needed?** Yes, and not only by the lexer. Evidence, all measured on `1.4.0`:

- A FUSE program has no way to turn a `String` into a number. `input()`, `fs.read` and string
  interpolation produce strings; nothing consumes them. The runtime already has strict parsers
  (`env_int`, `env_float`, `parse_simple_env` in `runtime_types.rs:93`), but only for environment
  variables, config and CLI arguments.
- `json.decode` is not a substitute. `fuse_rt::json` parses every number as `f64`
  (`json.rs:220`), so integers above 2^53 are silently wrong on both backends:

  | `json.decode("…")` | Result |
  |---|---|
  | `9007199254740993` | `9007199254740992` |
  | `4611686018427387905` | `4611686018427387904` |
  | `9223372036854775808` | `9223372036854775807` (saturates) |

  Using it for `Int` literals would pass small corpus files and fail on a large literal.
- Writing the conversion in FUSE is possible for `Int` (digit accumulation with an overflow guard
  before each multiply-add) but not for `Float`: a correctly rounded decimal-to-binary conversion
  is a big-number algorithm, and a second implementation of what `str::parse::<f64>` already does
  would be a permanent divergence risk. Having `Float` in the runtime and `Int` in FUSE would also
  make the two inconsistent for no gain.

**Decision: add both builtins.**

- `text.to_int(s: String) -> Int?`: `s` must match `[+-]?[0-9]+` and fit `i64`; otherwise `null`.
  Leading zeros are allowed. Whitespace, underscores, empty strings and a value outside `i64` give
  `null`.
- `text.to_float(s: String) -> Float?`: `s` must match
  `[+-]? ( [0-9]+ ('.' [0-9]*)? | '.' [0-9]+ ) ( [eE] [+-]? [0-9]+ )?`; otherwise `null`. The result
  is the correctly rounded `f64` (it is `str::parse::<f64>` on a validated string). A magnitude
  beyond `f64` gives `±inf`, as IEEE rounding does. `inf`, `infinity` and `nan` in any case are
  rejected (`null`); `env_float` still accepts them today, and that is left alone.
- Both are pure and need no capability. They follow the RFC 0015 naming principle: namespaced, no
  bare global. Failure is `null`, not `Result`: there is one failure cause, `env_int`/`env_float`
  already return `Int?`/`Float?`, and `x ?? default` is the idiom the lexer needs.

The lexer's use matches Rust exactly because both call the same parser: Q4 is
`text.to_int(lexeme) ?? 0`, and Q5's `inf` case falls out of the grammar.

Touch points (from the RFC 0015 commit `3eec02e` that added `text.byte_len`): `sema/check.rs`
(builtin table and signatures), `interp/mod.rs`, `ir/lower.rs`, `native/jit.rs`,
`runtime_tooling.rs` (shared implementation), `crates/fuse/src/aot.rs`, LSP `completion.rs`,
`core.rs` and `tokens.rs`, `spec/runtime.md`, `guides/reference.md`, `CHANGELOG.md`.

### 7. Comparison levels

All levels run the FUSE lexer on AST and native (`--backend`); level 1 also on AOT (`fuse build`,
then run). A level passes only if every dump is byte-identical.

| Level | Input | Purpose |
|---|---|---|
| 1 | The 66 checked-in `.fuse` files (`git ls-files '*.fuse'`, 77,468 bytes), including `bootstrap/lexer/*.fuse` | real programs; self-lexing |
| 2 | `bootstrap/lexer/corpus/*.fuse`: one file per row of section 5, plus the source snippets in `parser_fixtures.rs` and `sema_golden.rs` | every quirk, every diagnostic message |
| 3 | Deterministic mutants of level 1 and 2 inputs: truncation at every 17th byte on a scalar boundary, deletion of each 31st scalar, replacement of each 29th scalar (cycling through `"`, `$`, `{`, `}`, `\`, tab, U+00A0, U+00E9). An input over 400 bytes is first cut to a line-aligned excerpt from its middle | error paths and recovery; fixed seeds, so failures reproduce |
| N | 100,000 generated numeric lexemes (digit strings of 1–40 digits on each side of the dot, plus values at the `i64` boundary) | `text.to_int`/`text.to_float` against `str::parse` |

Levels 2 and 3 are generated into the scratch directory by the test; only the level-2 corpus is
checked in. Level 2 snippets are every raw string literal in `parser_fixtures.rs` and `sema_golden.rs`.
A mutant costs a full lex of its input and the FUSE lexer runs at about 25 KB/s on AST, so whole-file
mutants of the 66 files (tens of MB to lex) were not feasible; the excerpt keeps level 3 at a few MB.
One FUSE process lexes a whole level (`dump.fuse --files=<list>`, each input preceded by a
`=== <path>` line); a built AOT binary takes `LEXER_DUMP_PATH`/`LEXER_DUMP_LIST` instead of arguments. Non-UTF-8 files are out of scope (`fs.read` returns `invalid_utf8`; `lexer::lex`
takes `&str`).

### 8. Performance: measured, and one language finding

Release build of `fuse` on `1.4.0`, same program on `--backend ast` and `--backend native`.

**Skeleton in the style of section 4** (char list, offset list, map lookups, one token record per
token, tokens in a local list): this is the cost floor of the real lexer.

| Input | AST | Native |
|---|---|---|
| 29,263 chars, 14,739 tokens | 0.45 s, 56 MB | 0.39 s, 66 MB |
| all 66 checked-in files, 76,725 chars, 36,756 tokens | 1.22 s, 132 MB | 1.05 s, 156 MB |
| one 20,000-char string literal built by `word = word + ch` | 0.25 s, 22 MB | 0.44 s, 258 MB |

**F10 (finding; fixed in 1.4.0, see the decision log).** The same scan written with the state in a record
(`st = St(i=…, toks=st.toks + [t])`), the natural style for a parser, is quadratic on both
backends:

| Construct, n elements | n = 4,000 | n = 8,000 |
|---|---|---|
| `toks = toks + [e]` on a local | 0.01 s | 0.02 s |
| record rebuilt each step with the list in a field | 6.2–6.5 s | 32–36 s |
| `st.toks = st.toks + [e]` field assignment | 2.9 s AST, 16.8 s native | 15.5 s AST, native > 100 s (stopped) |
| read `st.toks` into a local each step | 0.00 s | 0.01 s |

Lists are shared copy-on-write (`c89134b`, `Arc<Vec<_>>`), so an append is in place only while one
reference exists. Storing the list in a record creates a second reference, and the next append
copies the whole list. The RFC 0015 gate (`list_scaling_gate.sh`) covers only the local-variable
case. This does not block the lexer (section 4's discipline avoids it) but it will block a FUSE
parser, so it is recorded here and needs its own RFC or fix before that step. A reproducer is
added to the test plan as an `#[ignore]`d expected-failure test so the gap is tracked in the
suite.

**Budget** (gate, release build, both backends): the 66 checked-in files (76,725 chars) lex in
at most 5 s and 512 MB peak, and a 20,000-char string literal in at most 512 MB. That is about
4× the measured skeleton time to allow for the real lexer's added logic; if the real lexer exceeds
it, the port is restructured, not the budget raised. This is a gate for the equivalence work only;
the stricter bar for replacing the Rust lexer is in section 9.

Two integer-arithmetic bugs were found while probing and fixed before this work continues (F11,
`CHANGELOG.md` 1.4.0 "Fixed", `spec/runtime.md` "Integer arithmetic",
`parity_int_arithmetic_wraps_and_division_edges`,
`parity_int_division_by_zero_is_a_runtime_error`): `max + 1` panicked on the AST backend in debug
builds only (release builds of both backends already wrapped), and `x / 0`, `x % 0` and
`i64::MIN / -1` crashed the process (AST panic, native CPU trap). Arithmetic now wraps, and a zero
divisor is the runtime error `integer division by zero`. The lexer does not depend on either.

### 9. Path to replacing `lexer.rs`

The direction is sound: a self-hosted lexer removes a second implementation of the language's
surface syntax. Three facts from the repository decide what must happen first.

1. **The compiler cannot call compiled FUSE today.** AOT output is a standalone executable
   (RFC 0001, RFC 0002); there is no library or object output with a callable ABI. `fusec` calls
   `lexer::lex` in-process, including recursively from the parser to lex `${...}` fragments
   (`parser.rs:2049`) and from the LSP (`fuse_lsp/tokens.rs:328`). A subprocess per call is not
   viable for those callers. Replacement needs either an AOT library output with a stable C ABI
   (a contract-facing change, own RFC) or the FUSE lexer running inside `fusec`'s own runtime
   (own RFC).
2. **Speed.** The skeleton alone takes about 1 s for 77 KB, and the LSP lexes on every edit
   (`scripts/check_lsp_latency_slo.sh`). The Rust lexer's own time on these inputs was not
   measured for this RFC. Replacement needs both numbers, measured on the real lexer against that SLO; if it misses, the options
   are runtime optimization or caching tokens per unchanged line, each its own decision.
3. **Bootstrap safety.** A compiler built from its own lexer can be bricked by a lexer bug.
   `lexer.rs` therefore stays in the tree permanently as the stage-0 seed (it builds the
   compiler that builds the FUSE lexer) and as the oracle: level 1–3 comparisons keep running in
   CI after a switch, so any later change to either lexer that makes them disagree fails.

Gates before a replacement RFC may be accepted:

| Gate | Condition |
|---|---|
| G1 | Section 7 levels 1–3 and N green on AST, native and AOT |
| G2 | Section 8 budget green; real-lexer latency on the LSP SLO inputs measured and reported |
| G3 | A callable-from-Rust integration path exists (point 1) |
| G4 | The comparison gate runs in `release_smoke.sh` and stays after the switch |
| G5 | F10 fixed or explicitly scoped out (only needed for the parser step, not the lexer switch) |

This RFC delivers G1 and G2's measurement. G3–G5 are follow-up work, proposed in RFC 0018.

#### 9.1 G2 latency report

Release build, AMD Ryzen 5 5600X, WSL2, median per `lex` call. The inputs are the sources the LSP
lexes inside the budgets of `lsp_perf_reliability.rs`, plus the lexer's own source. AST and native
run in-process through the API a compiler would use, so they include converting the tokens back to
Rust. Ranges cover three runs (AOT: the last two).

| Input | Bytes | Rust | AST | Native | AOT |
|---|---|---|---|---|---|
| One `${x}` fragment | 1 | 0.0001 ms | 0.7–1.1 ms | 1.4–1.9 ms | 2.0–2.1 ms |
| Edit in the 50-file workspace | 161 | 0.001–0.002 ms | 7.5–9.7 ms | 3.8–5.1 ms | 5.1–5.2 ms |
| `lexer.fuse` | 13,363 | 0.11–0.15 ms | 431–579 ms | 178–246 ms | 222–227 ms |
| Edit in the 700-function file | 35,740 | 0.27–0.35 ms | 1,452–2,012 ms | 630–831 ms | 735–757 ms |

A trace of the LSP tests shows one lexer call per edit. Adding the native time to the intervals
measured today gives this **projection** (the FUSE lexer was not run inside the LSP):

| Budgeted interval | Budget | Today | Bytes lexed | Projected |
|---|---|---|---|---|
| Diagnostics after an edit, 50 files | 500 ms | 0.3 ms | 161 | about 5 ms |
| First diagnostics, standalone file | 500 ms | 0.4 ms | 125 | about 50 ms, with the one-time compile |
| Burst of 20 edits | 5,000 ms | 3.4 ms | 2,730 | about 0.1 s |
| Diagnostics after an edit, 700 functions | 3,000 ms | 4.7 ms | 35,800 | 0.6–0.8 s |

Conclusions:

- Every budget would still hold, so G2 is met as written. The budgets are loose, though: an edit in
  a 36 KB file would become more than 100 times slower, which a user would notice.
- **F13 (finding; fixed afterwards, see RFC 0018).** Reading one map entry copied the whole map on
  both backends. It accounted for about two thirds of the native time on the large file. The
  numbers above were measured before the fix.
- Point 1 above is too pessimistic: `NativeVm::call_function` already lets Rust call a FUSE function
  in-process. Load, compile and first call take 28–46 ms.
- The native heap is collected only when control returns to Rust. Memory is flat (140 MB) when Rust
  calls `lex` repeatedly, but a loop inside FUSE grows without limit (830 MB after 10 lexes of the
  large file).

Reproduce with `scripts/cargo_env.sh cargo test --release -p fuse --test bootstrap_lexer_aot --
--ignored --nocapture`.

## Alternatives considered

- **Port from `spec/fls.md` instead of `lexer.rs`.** Rejected: the spec does not define the
  quirks in section 5, and compiler behavior is the contract users see.
- **Compare token kinds only, or the parser's AST.** Rejected: spans feed diagnostics and the LSP,
  and an AST comparison hides lexer differences behind parser recovery.
- **`fusec --dump-tokens` instead of a test-support dumper.** Rejected: a CLI flag is a
  tooling-surface commitment; the dumper costs nothing to remove.
- **`json.decode` for numbers.** Rejected with measurements (section 6): wrong above 2^53.
- **Digit arithmetic in FUSE for `Int`, builtin only for `Float`.** Rejected: two mechanisms for
  one job, and the `Int` one can only be exact if every call site repeats the overflow guard.
- **`text.to_int`/`to_float` returning `Result`.** Rejected: one failure cause; `?? default` is
  the idiom and matches `env_int`.
- **State in records (parser style).** Rejected for the lexer by F10's measurements; recorded as
  a language finding rather than worked around silently.
- **Keep working in `lexer_sketch.fuse`.** Rejected: its token kinds cannot be compared with
  `TokenKind`. It stays as the RFC 0015 acceptance example.

## Compatibility and migration

Compatible. The two builtins are additive. A program that declares its own `text` namespace
member is unaffected: user declarations shadow builtin namespaces (RFC 0015 section 1, verified by
`namespace_collision`). The FUSE lexer is not part of release artifacts and the compiler does not
use it. No migration.

## Test plan

- `tooling_surface.rs` additions: `text.to_int` and `text.to_float` accept/reject tables from
  section 6 (signs, leading zeros, `i64` boundaries, empty, whitespace, underscores, `.5`, `5.`,
  exponents, `inf`/`nan` rejected, overflow to `inf`), on AST, native and AOT
  (`aot_parity_lock.rs`).
- `namespace_collision.rs`: locals, functions, types and parameters named like the new members.
- LSP: completion and signature help for both (`lsp_completion_member.rs`,
  `lsp_signature_help.rs`).
- `bootstrap_lexer_parity.rs`: for each corpus file, the in-process Rust dump equals the FUSE dump
  (spawned `fusec --run --backend ast|native`, as `parity_ast_native.rs` does). Failures print
  the first-divergence report from section 3.
- One test per section 5 row (`q01`…`q15`), also asserting the expected diagnostic list for its
  corpus file, so a regression in both lexers at once is still caught.
- Level N number check (section 7) against `str::parse`.
- `scripts/bootstrap_lexer_check.sh [-q]`: levels 1–3 on AST and native, level 1 on AOT, plus the
  section 8 budget; wired into `release_smoke.sh` once levels 1 and 2 are stable. Level 3 stays out
  of the default `cargo test` run if it exceeds 60 s there.
- `#[ignore]` test `list_in_record_append_scales` reproducing F10, so the gap is visible.
- `scripts/semantic_suite.sh` and `scripts/authority_parity.sh` unchanged and passing.

## Documentation updates

- `spec/runtime.md`: `text.to_int`, `text.to_float` (grammar, `null` cases, `inf` rule).
- `guides/reference.md`: builtin table, and an example replacing hand-written digit loops.
- `CHANGELOG.md`: the two builtins; the comparison gate when it lands.
- `rfcs/README.md`: history entry. `crates/fusec/tests/README.md`: test index entries.
- `README.md` quality-gates table: `scripts/bootstrap_lexer_check.sh` once wired in.
- `guides/migrations/`: no entry (additive).

## Risks

| Risk | Likelihood | Mitigation |
|---|---|---|
| A language bug blocks the port (the sketch already found F4–F9; probing found F10 and the `i64` overflow divergence) | High | each is recorded with a reproducer; parity bugs are fixed with a regression test, as in RFC 0015 section 7; the port does not hide them |
| AST/native divergence makes one backend fail only on the port | Medium | the divergence is the finding; fix with a parity test |
| Real lexer is slower than the skeleton by more than 4× | Medium | restructure the port (per-line slices of `cs`); do not raise the budget |
| Quirk list drifts from `lexer.rs` | Medium | each quirk has a pinned corpus file and a named test; a `lexer.rs` change breaks it |
| Maintaining two lexers until a switch | Medium | the comparison gate is the only coupling; after a switch the Rust lexer is test-only |
| Replacement stalls on points 1–2 of section 9 | High | stated up front; this RFC does not depend on them |

## Rollout plan

1. Builtins: `text.to_int`, `text.to_float` on all backends with spec, guide, LSP and tests.
   Gate: level N and the accept/reject tables green.
2. `token_dump.rs`, `dump.fuse` and a `lexer.fuse` covering identifiers, keywords, ints,
   punctuation, indentation and comments (Q2–Q8, Q15) with the comparison test; first
   measurement against the section 8 budget.
3. Strings, escapes, interpolation, multiline strings and delimiters (Q9–Q14), then floats
   (Q4, Q5).
4. Levels 2 and 3, AOT level 1, `bootstrap_lexer_check.sh`, wiring into `release_smoke.sh`.
5. Report the G2 latency measurement and open the replacement RFC (section 9) if G1–G2 are met.

Completion: all levels pass on AST, native and AOT; every section 5 row has a green test; the
FUSE lexer lexes its own source identically; the section 8 budget holds.

## Open questions

1. Is Q1 (Unicode whitespace between tokens) intended, or an accident of `char::is_whitespace`?
   The port reproduces it regardless; maintainers may restrict it later in both lexers at once.
2. ~~F10~~ Decided: fixed in the runtime, no new language surface (decision log).
3. Which integration path for section 9 point 1? Moved to RFC 0018.

## Decision log

- 2026-12-17: Proposed
- 2026-12-17: Revised after measurement: added `text.to_int`/`text.to_float` (json.decode is
  wrong above 2^53); replaced the guessed performance budget with measured numbers; recorded
  F10; added the replacement path (section 9) and the stage-0 oracle rule
- 2026-12-17: Rollout step 1 implemented on the working tree: `text.to_int`/`text.to_float` on AST,
  native and AOT, with spec, guide, changelog, LSP and tests (level N: 100,000 lexemes)
- 2026-12-17: Rollout steps 2-3 implemented in the working tree: `lexer.fuse` covers every
  section 5 row; levels 1 and 2 pass on AST and native. First measurement (release): about
  0.5 s AST / 0.26 s native per 13 KB of source, linear; reading a `Map` through a record field
  per character cost 40% on AST, so the lexer hoists the maps into locals
- 2026-12-17: Rollout step 4 implemented: level 2 snippets, level 3 mutants (excerpted, `--ignored`),
  `q01`..`q15` pins, AOT level 1 (`bootstrap_lexer_aot.rs`), F10 `#[ignore]` reproducer,
  `scripts/bootstrap_lexer_check.sh` (wired into `release_smoke.sh`). Budget measured on the 88
  `.fuse` files incl. corpus (93,913 chars): AST 2.9 s / 40 MB, native 1.4 s / 272 MB; 20,000-char
  string: AST 17 MB, native 239 MB
- 2026-12-17: Rollout step 5 done: G2 latency report (section 9.1), F13 recorded, RFC 0018 opened.
  Remaining planned tests added (namespace collisions, LSP completion and signature help for
  `text.to_int`/`text.to_float`). Full gate green on AST, native and AOT
- 2026-12-17: Implemented
- 2026-12-19: F10 fixed in the runtime. AST lists are views over a shared append-only buffer (as
  native lists already were), a struct literal skips list elements already validated against the
  field type, and native field assignment no longer converts the whole struct. An explicit builder
  type was rejected: the record style stays the natural one for a parser. `list_in_record_scaling`
  is no longer `#[ignore]`d.
