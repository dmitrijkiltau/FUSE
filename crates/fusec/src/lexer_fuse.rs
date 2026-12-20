//! The FUSE lexer as the compiler's lexer (RFC 0018).
//!
//! `lexer.fuse` (next to this file) is compiled by the normal pipeline the first time a thread lexes
//! something, and the resulting native VM is kept for that thread. `lexer::lex` keeps its
//! signature: it calls the VM's `lex` function and reads the result off the native heap into
//! `Token`s and diagnostics.
//!
//! The FUSE source itself is lexed by `lexer::lex_seed` (this module answers `None` while it is
//! being built), so a broken FUSE lexer cannot stop a fixed one from being built. A failure in the
//! embedded lexer is an internal compiler error, never a silent fallback to `lexer.rs`.

use std::cell::RefCell;
use std::path::Path;

use crate::diag::Diagnostics;
use crate::interp::Value;
use crate::native::value::{HeapValue, NativeFields, NativeHeap, NativeTag, NativeValue};
use crate::native::{NativeProgram, NativeVm, compile_registry};
use crate::span::Span;
use crate::token::{InterpSegment, Keyword, Punct, Token, TokenKind};

const LEXER_SOURCE: &str = include_str!("lexer.fuse");

/// The VM and the program it borrows. `vm` is declared first so it drops first.
struct Engine {
    vm: NativeVm<'static>,
    _program: Box<NativeProgram>,
}

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
}

fn build() -> Result<Engine, String> {
    // A label for diagnostics: the source is embedded, nothing is read from this path.
    let path = Path::new("<fuse-lexer>/lexer.fuse");
    let (registry, diags) = crate::load_program_with_modules(&path, LEXER_SOURCE);
    if let Some(diag) = diags.first() {
        return Err(format!(
            "{} at {}..{}",
            diag.message, diag.span.start, diag.span.end
        ));
    }
    let program = Box::new(compile_registry(&registry).map_err(|errors| errors.join("; "))?);
    // SAFETY: the box is never moved out of `Engine` and outlives `vm` (field order).
    let program_ref: &'static NativeProgram = unsafe { &*(&*program as *const NativeProgram) };
    // The user's `config.toml`, `FUSE_CONFIG` and environment must not reach the lexer's tables.
    Ok(Engine {
        vm: NativeVm::for_compiler(program_ref),
        _program: program,
    })
}

/// Lexes with the FUSE lexer, or `None` when this thread is already inside it (building it, or
/// lexing), in which case the caller uses `lex_seed`.
pub(crate) fn lex(src: &str, diags: &mut Diagnostics) -> Option<Vec<Token>> {
    ENGINE.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        if slot.is_none() {
            let engine =
                build().unwrap_or_else(|err| panic!("internal compiler error: FUSE lexer: {err}"));
            *slot = Some(engine);
        }
        let engine = slot.as_mut()?;
        match run(engine, "lex_scalar", src).and_then(|(tokens, found)| finish(src, tokens, found))
        {
            Ok((tokens, found)) => {
                for (span, message) in found {
                    diags.error(span, message);
                }
                Some(tokens)
            }
            Err(err) => internal_error(&err),
        }
    })
}

/// Finishes what `lex_scalar` returns: every span is a scalar index and a word is a `Word` token
/// without text (read as an empty `Ident`: the lexer never produces an empty name). For an ASCII
/// source a scalar index is already the byte offset; otherwise each span is converted in one pass
/// (what `lexer.fuse` `to_byte_spans` does, without rebuilding every token inside the interpreter).
/// A word's text is then cut from the source and classified as `word_token` and `lexer.rs` do.
fn finish(
    src: &str,
    mut tokens: Vec<Token>,
    mut found: Vec<(Span, String)>,
) -> Result<(Vec<Token>, Vec<(Span, String)>), String> {
    let offs: Option<Vec<usize>> = (!src.is_ascii()).then(|| {
        let mut offs: Vec<usize> = src.char_indices().map(|(byte, _)| byte).collect();
        offs.push(src.len());
        offs
    });
    let at = |index: usize| -> Result<usize, String> {
        match &offs {
            None => Ok(index),
            Some(offs) => offs
                .get(index)
                .copied()
                .ok_or_else(|| format!("span {index} is outside the source")),
        }
    };
    for token in &mut tokens {
        token.span = Span::new(at(token.span.start)?, at(token.span.end)?);
        match &mut token.kind {
            TokenKind::Ident(text) if text.is_empty() => {
                let word = src
                    .get(token.span.start..token.span.end)
                    .ok_or_else(|| format!("word span {:?} is outside the source", token.span))?;
                token.kind = classify(word);
            }
            TokenKind::InterpString(segments) => {
                for segment in segments {
                    if let InterpSegment::Expr { offset, .. } = segment {
                        *offset = at(*offset)?;
                    }
                }
            }
            _ => {}
        }
    }
    for (span, _) in &mut found {
        *span = Span::new(at(span.start)?, at(span.end)?);
    }
    Ok((tokens, found))
}

/// A keyword, `true`, `false`, `null` or a name (`word_token`).
fn classify(word: &str) -> TokenKind {
    if let Some(keyword) = Keyword::from_str(word) {
        return TokenKind::Keyword(keyword);
    }
    match word {
        "true" => TokenKind::Bool(true),
        "false" => TokenKind::Bool(false),
        "null" => TokenKind::Null,
        _ => TokenKind::Ident(word.to_string()),
    }
}

fn run(
    engine: &mut Engine,
    function: &str,
    src: &str,
) -> Result<(Vec<Token>, Vec<(Span, String)>), String> {
    engine
        .vm
        .call_function_read(
            function,
            vec![Value::String(src.to_string())],
            |heap, out| read_result(heap, out),
        )
        .and_then(|read| read)
}

/// A failure of the embedded lexer is a bug in the compiler, not in the program being compiled,
/// and must not be hidden behind a fallback to `lexer.rs` (RFC 0018 section 3).
fn internal_error(err: &str) -> ! {
    panic!("internal compiler error: FUSE lexer: {err}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failing_call_is_an_error_not_a_fallback() {
        let mut engine = build().expect("build the FUSE lexer");
        let err = run(&mut engine, "no_such_function", "x").expect_err("unknown function");
        assert!(err.contains("no_such_function"), "{err}");
        // The engine is still usable afterwards.
        let (tokens, found) = run(&mut engine, "lex", "x").expect("lex after a failed call");
        assert_eq!(tokens.len(), 3, "{tokens:?}");
        assert!(found.is_empty());
    }

    #[test]
    fn the_lexers_configs_ignore_the_users_project() {
        // A config file section and an environment override for the lexer's own tables.
        let dir = std::env::temp_dir().join(format!("fuse_lexer_cfg_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let broken = dir.join("broken.toml");
        std::fs::write(&broken, "[FuseLexerTables]\nws = \"not json\"\n").expect("write config");
        // SAFETY: this test is the only one in the process touching these variables.
        unsafe {
            std::env::set_var("FUSE_CONFIG", &broken);
            std::env::set_var("FUSE_LEXER_TABLES_KEYWORDS", "not json");
        }
        let built = build();
        let lexed = built.map(|mut engine| run(&mut engine, "lex", "let a = 1\n"));
        unsafe {
            std::env::remove_var("FUSE_CONFIG");
            std::env::remove_var("FUSE_LEXER_TABLES_KEYWORDS");
        }
        let _ = std::fs::remove_dir_all(&dir);
        let (tokens, _) = lexed
            .expect("build")
            .expect("lex with user overrides present");
        assert!(!tokens.is_empty());
    }

    #[test]
    fn an_internal_error_is_reported_as_one() {
        let caught = std::panic::catch_unwind(|| internal_error("boom")).expect_err("panics");
        let message = caught.downcast_ref::<String>().cloned().unwrap_or_default();
        assert_eq!(message, "internal compiler error: FUSE lexer: boom");
    }

    #[test]
    fn non_ascii_spans_are_byte_offsets() {
        // Multi-byte chars before tokens, inside an interpolation, and before an error.
        for src in [
            "let é = \"ü ${a + 1} 日本\"\nlet b = 2\n",
            "# ✓ comment\nfn f():\n  return \"é${x}é\"\n",
            "let s = \"é\n",
            "let q = \"é${\n",
        ] {
            let (mut got, mut want) = (Diagnostics::default(), Diagnostics::default());
            let tokens = crate::lexer::lex(src, &mut got);
            let expected = crate::lexer::lex_seed(src, &mut want);
            assert_eq!(tokens, expected, "{src:?}");
            let key = |d: Diagnostics| {
                d.into_vec()
                    .into_iter()
                    .map(|d| (d.span.start, d.span.end, d.message))
                    .collect::<Vec<_>>()
            };
            assert_eq!(key(got), key(want), "{src:?}");
        }
    }

    /// The embedded lexer (the compiler's default) against `lex_seed` on every source the repo
    /// has: the lexer corpus, the examples and `lexer.fuse` itself.
    #[test]
    fn the_embedded_lexer_matches_the_seed_on_the_repo_sources() {
        fn collect(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path
                        .file_name()
                        .is_some_and(|name| name != ".fuse" && name != "target")
                    {
                        collect(&path, out);
                    }
                } else if path.extension().is_some_and(|ext| ext == "fuse") {
                    out.push(path);
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = Vec::new();
        collect(&root.join("bootstrap/lexer/corpus"), &mut files);
        collect(&root.join("examples"), &mut files);
        files.push(root.join("crates/fusec/src/lexer.fuse"));
        assert!(files.len() > 30, "found only {} sources", files.len());
        for path in files {
            let Ok(src) = std::fs::read_to_string(&path) else {
                continue;
            };
            let (mut got, mut want) = (Diagnostics::default(), Diagnostics::default());
            let tokens = crate::lexer::lex(&src, &mut got);
            let expected = crate::lexer::lex_seed(&src, &mut want);
            assert_eq!(tokens, expected, "{}", path.display());
            let key = |d: Diagnostics| {
                d.into_vec()
                    .into_iter()
                    .map(|d| (d.span.start, d.span.end, d.message))
                    .collect::<Vec<_>>()
            };
            assert_eq!(key(got), key(want), "{}", path.display());
        }
    }

    #[test]
    fn lexing_works_while_building_and_from_nested_calls() {
        // `build` lexes lexer.fuse itself; that must reach the seed, not recurse.
        let mut diags = Diagnostics::default();
        let tokens = crate::lexer::lex("let a = 1\n", &mut diags);
        assert_eq!(
            tokens,
            crate::lexer::lex_seed("let a = 1\n", &mut Diagnostics::default())
        );
        assert!(diags.into_vec().is_empty());
    }
}

type Fields = NativeFields;

fn unbox(heap: &NativeHeap, mut value: NativeValue) -> NativeValue {
    while value.tag == NativeTag::Heap {
        match heap.get(value.payload) {
            Some(HeapValue::Boxed(inner)) => value = *inner,
            _ => break,
        }
    }
    value
}

fn record<'h>(heap: &'h NativeHeap, value: NativeValue) -> Result<&'h Fields, String> {
    let value = unbox(heap, value);
    match (value.tag == NativeTag::Heap)
        .then(|| heap.get(value.payload))
        .flatten()
    {
        Some(HeapValue::Struct { fields, .. }) => Ok(fields),
        _ => Err("expected a record".to_string()),
    }
}

fn field(fields: &Fields, name: &str) -> Result<NativeValue, String> {
    fields
        .get(name)
        .copied()
        .ok_or_else(|| format!("missing field {name}"))
}

fn text<'h>(heap: &'h NativeHeap, value: NativeValue) -> Result<&'h str, String> {
    let value = unbox(heap, value);
    match (value.tag == NativeTag::Heap)
        .then(|| heap.get(value.payload))
        .flatten()
    {
        Some(HeapValue::String(text)) => Ok(text),
        _ => Err("expected a string".to_string()),
    }
}

fn int(heap: &NativeHeap, value: NativeValue) -> Result<i64, String> {
    let value = unbox(heap, value);
    (value.tag == NativeTag::Int)
        .then_some(value.payload as i64)
        .ok_or_else(|| "expected an Int".to_string())
}

fn offset(heap: &NativeHeap, value: NativeValue) -> Result<usize, String> {
    usize::try_from(int(heap, value)?).map_err(|_| "negative offset".to_string())
}

fn items(heap: &NativeHeap, value: NativeValue) -> Result<Vec<NativeValue>, String> {
    let value = unbox(heap, value);
    match (value.tag == NativeTag::Heap)
        .then(|| heap.get(value.payload))
        .flatten()
    {
        Some(HeapValue::List(list)) => Ok(list.to_vec()),
        _ => Err("expected a list".to_string()),
    }
}

fn read_result(
    heap: &NativeHeap,
    out: NativeValue,
) -> Result<(Vec<Token>, Vec<(Span, String)>), String> {
    let result = record(heap, out)?;
    let tokens = items(heap, field(result, "tokens")?)?;
    let mut read = Vec::with_capacity(tokens.len());
    for token in tokens {
        read.push(read_token(heap, record(heap, token)?)?);
    }
    let mut found = Vec::new();
    for diag in items(heap, field(result, "diags")?)? {
        let diag = record(heap, diag)?;
        found.push((
            Span::new(
                offset(heap, field(diag, "start")?)?,
                offset(heap, field(diag, "end")?)?,
            ),
            text(heap, field(diag, "message")?)?.to_string(),
        ));
    }
    Ok((read, found))
}

fn read_token(heap: &NativeHeap, token: &Fields) -> Result<Token, String> {
    let span = Span::new(
        offset(heap, field(token, "start")?)?,
        offset(heap, field(token, "end")?)?,
    );
    let kind = text(heap, field(token, "kind")?)?;
    let payload =
        || -> Result<String, String> { Ok(text(heap, field(token, "text")?)?.to_string()) };
    let kind = match kind {
        "Indent" => TokenKind::Indent,
        "Dedent" => TokenKind::Dedent,
        "Newline" => TokenKind::Newline,
        "Eof" => TokenKind::Eof,
        "Null" => TokenKind::Null,
        "Ident" => TokenKind::Ident(payload()?),
        // A word `lex_scalar` left for the host to read and classify; see `finish`.
        "Word" => TokenKind::Ident(String::new()),
        "String" => TokenKind::String(payload()?),
        "DocComment" => TokenKind::DocComment(payload()?),
        "Keyword" => {
            let word = payload()?;
            TokenKind::Keyword(Keyword::from_str(&word).ok_or(format!("unknown keyword {word}"))?)
        }
        "Punct" => {
            let word = payload()?;
            TokenKind::Punct(Punct::from_text(&word).ok_or(format!("unknown punctuation {word}"))?)
        }
        "Bool" => TokenKind::Bool(payload()? == "true"),
        "Int" => TokenKind::Int(
            payload()?
                .parse()
                .map_err(|_| "bad Int token".to_string())?,
        ),
        "Float" => TokenKind::Float(
            payload()?
                .parse()
                .map_err(|_| "bad Float token".to_string())?,
        ),
        "InterpString" => {
            let mut segments = Vec::new();
            for segment in items(heap, field(token, "segments")?)? {
                let segment = record(heap, segment)?;
                let body = text(heap, field(segment, "text")?)?.to_string();
                let is_expr = unbox(heap, field(segment, "is_expr")?).payload != 0;
                segments.push(if is_expr {
                    InterpSegment::Expr {
                        src: body,
                        offset: offset(heap, field(segment, "offset")?)?,
                    }
                } else {
                    InterpSegment::Text(body)
                });
            }
            TokenKind::InterpString(segments)
        }
        other => return Err(format!("unknown token kind {other}")),
    };
    Ok(Token { kind, span })
}
