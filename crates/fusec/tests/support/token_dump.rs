//! Canonical token dump of `lexer::lex` (RFC 0017 section 3). `bootstrap/lexer/dump.fuse`
//! prints the same text; the two must be byte-identical.
#![allow(dead_code)]

use fuse_rt::json::{JsonValue, encode};
use fusec::diag::Diagnostics;
use fusec::lexer::lex_seed as lex;
use fusec::token::{InterpSegment, Punct, TokenKind};

fn json(text: &str) -> String {
    encode(&JsonValue::String(text.to_string()))
}

fn punct_text(punct: Punct) -> &'static str {
    match punct {
        Punct::LParen => "(",
        Punct::RParen => ")",
        Punct::LBracket => "[",
        Punct::RBracket => "]",
        Punct::LBrace => "{",
        Punct::RBrace => "}",
        Punct::Comma => ",",
        Punct::Colon => ":",
        Punct::Dot => ".",
        Punct::DotDot => "..",
        Punct::Arrow => "->",
        Punct::FatArrow => "=>",
        Punct::Assign => "=",
        Punct::EqEq => "==",
        Punct::NotEq => "!=",
        Punct::Lt => "<",
        Punct::LtEq => "<=",
        Punct::Gt => ">",
        Punct::GtEq => ">=",
        Punct::Plus => "+",
        Punct::Minus => "-",
        Punct::Star => "*",
        Punct::Slash => "/",
        Punct::Percent => "%",
        Punct::Question => "?",
        Punct::Bang => "!",
        Punct::QuestionQuestion => "??",
        Punct::QuestionBang => "?!",
        Punct::At => "@",
    }
}

pub fn dump(src: &str) -> String {
    let mut diags = Diagnostics::default();
    let tokens = lex(src, &mut diags);
    let mut out = String::new();
    for token in &tokens {
        let span = token.span;
        out.push_str(&format!("T {}..{} ", span.start, span.end));
        match &token.kind {
            TokenKind::Indent => out.push_str("Indent"),
            TokenKind::Dedent => out.push_str("Dedent"),
            TokenKind::Newline => out.push_str("Newline"),
            TokenKind::Eof => out.push_str("Eof"),
            TokenKind::Null => out.push_str("Null"),
            TokenKind::Ident(s) => out.push_str(&format!("Ident {}", json(s))),
            TokenKind::String(s) => out.push_str(&format!("String {}", json(s))),
            TokenKind::DocComment(s) => out.push_str(&format!("DocComment {}", json(s))),
            TokenKind::Keyword(k) => out.push_str(&format!("Keyword {}", k.as_str())),
            TokenKind::Punct(p) => out.push_str(&format!("Punct {}", punct_text(*p))),
            TokenKind::Bool(b) => out.push_str(&format!("Bool {b}")),
            TokenKind::Int(i) => out.push_str(&format!("Int {i}")),
            TokenKind::Float(f) => out.push_str(&format!("Float {f}")),
            TokenKind::InterpString(segments) => {
                out.push_str("InterpString");
                for segment in segments {
                    match segment {
                        InterpSegment::Text(s) => out.push_str(&format!(" T{}", json(s))),
                        InterpSegment::Expr { src, offset } => {
                            out.push_str(&format!(" E{}@{offset}", json(src)))
                        }
                    }
                }
            }
        }
        out.push('\n');
    }
    for diag in diags.into_vec() {
        out.push_str(&format!(
            "D {}..{} {}\n",
            diag.span.start,
            diag.span.end,
            json(&diag.message)
        ));
    }
    out
}
