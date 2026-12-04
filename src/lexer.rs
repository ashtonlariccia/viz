use crate::diag::{Diagnostic, Span};
use crate::token::{Token, TokenKind};

pub fn lex(src: &str, errors: &mut Vec<Diagnostic>) -> Vec<Token> {
    let bytes = src.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        let next = bytes.get(i + 1).copied();
        let kind = match bytes[i] {
            b' ' | b'\t' | b'\n' | b'\r' => {
                i += 1;
                continue;
            }
            b'/' if next == Some(b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if next == Some(b'*') => {
                i += 2;
                let mut depth = 1;
                while depth > 0 && i < bytes.len() {
                    if bytes[i..].starts_with(b"/*") {
                        depth += 1;
                        i += 2;
                    } else if bytes[i..].starts_with(b"*/") {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                if depth > 0 {
                    let span = Span {
                        start,
                        end: start + 2,
                    };
                    errors.push(Diagnostic::error(span, "unterminated block comment"));
                }
                continue;
            }
            b'A'..=b'Z' | b'a'..=b'z' | b'_' => {
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let kind = keyword(&src[start..i]);
                if kind == TokenKind::As && bytes.get(i) == Some(&b'!') {
                    i += 1;
                    TokenKind::AsBang
                } else {
                    kind
                }
            }
            b'@' if next.is_some_and(|c| c.is_ascii_alphabetic() || c == b'_') => {
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                TokenKind::Builtin
            }
            b'0'..=b'9' => {
                i = digits(bytes, i);
                let mut kind = TokenKind::Int;
                // A `.` counts only with a digit after it, which keeps `0..x` free for ranges.
                if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                    i = digits(bytes, i + 1);
                    kind = TokenKind::Float;
                }
                if matches!(bytes.get(i), Some(b'e' | b'E')) {
                    let mut j = i + 1;
                    if matches!(bytes.get(j), Some(b'+' | b'-')) {
                        j += 1;
                    }
                    if !bytes.get(j).is_some_and(u8::is_ascii_digit) {
                        let span = Span { start, end: j };
                        errors.push(Diagnostic::error(span, "missing digits in float exponent"));
                        i = j;
                        continue;
                    }
                    i = digits(bytes, j);
                    kind = TokenKind::Float;
                }
                kind
            }
            b'\'' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'\'' && bytes[i] != b'\n' {
                    i += 1;
                }
                if i == bytes.len() || bytes[i] == b'\n' {
                    let span = Span { start, end: i };
                    errors.push(Diagnostic::error(span, "unterminated char literal"));
                    continue;
                }
                i += 1;
                let span = Span { start, end: i };
                let content = &src[start + 1..i - 1];
                if !content.is_ascii() {
                    errors.push(Diagnostic::error(
                        span,
                        "non-ASCII character in char literal",
                    ));
                    continue;
                }
                if content.len() != 1 {
                    let message = "char literal must contain exactly one character";
                    errors.push(Diagnostic::error(span, message));
                    continue;
                }
                TokenKind::Char
            }
            0x80.. => {
                let c = src[i..].chars().next().unwrap();
                i += c.len_utf8();
                let span = Span { start, end: i };
                errors.push(Diagnostic::error(
                    span,
                    "non-ASCII character outside a comment",
                ));
                continue;
            }
            b => {
                let (kind, len) = match (b, next) {
                    (b'-', Some(b'>')) => (TokenKind::Arrow, 2),
                    (b'=', Some(b'=')) => (TokenKind::EqEq, 2),
                    (b'=', Some(b'>')) => (TokenKind::FatArrow, 2),
                    (b'.', Some(b'.')) if bytes.get(i + 2) == Some(&b'=') => {
                        (TokenKind::DotDotEq, 3)
                    }
                    (b'.', Some(b'.')) => (TokenKind::DotDot, 2),
                    // A `.` touching a number is a malformed float (`.5`, `5.`), never a field.
                    (b'.', _)
                        if !next.is_some_and(|c| c.is_ascii_digit())
                            && !tokens.last().is_some_and(|t: &Token| {
                                matches!(t.kind, TokenKind::Int | TokenKind::Float)
                                    && t.span.end == i
                            }) =>
                    {
                        (TokenKind::Dot, 1)
                    }
                    (b':', Some(b':')) => (TokenKind::ColonColon, 2),
                    (b'!', Some(b'=')) => (TokenKind::BangEq, 2),
                    (b'<', Some(b'=')) => (TokenKind::Le, 2),
                    (b'>', Some(b'=')) => (TokenKind::Ge, 2),
                    (b'&', Some(b'&')) => (TokenKind::AndAnd, 2),
                    (b'|', Some(b'|')) => (TokenKind::OrOr, 2),
                    (b'+', Some(b'=')) => (TokenKind::PlusEq, 2),
                    (b'-', Some(b'=')) => (TokenKind::MinusEq, 2),
                    (b'*', Some(b'=')) => (TokenKind::StarEq, 2),
                    (b'/', Some(b'=')) => (TokenKind::SlashEq, 2),
                    (b'%', Some(b'=')) => (TokenKind::PercentEq, 2),
                    (b'(', _) => (TokenKind::LParen, 1),
                    (b')', _) => (TokenKind::RParen, 1),
                    (b'{', _) => (TokenKind::LBrace, 1),
                    (b'}', _) => (TokenKind::RBrace, 1),
                    (b',', _) => (TokenKind::Comma, 1),
                    (b':', _) => (TokenKind::Colon, 1),
                    (b';', _) => (TokenKind::Semi, 1),
                    (b'+', _) => (TokenKind::Plus, 1),
                    (b'-', _) => (TokenKind::Minus, 1),
                    (b'*', _) => (TokenKind::Star, 1),
                    (b'/', _) => (TokenKind::Slash, 1),
                    (b'%', _) => (TokenKind::Percent, 1),
                    (b'!', _) => (TokenKind::Bang, 1),
                    (b'=', _) => (TokenKind::Eq, 1),
                    (b'<', _) => (TokenKind::Lt, 1),
                    (b'>', _) => (TokenKind::Gt, 1),
                    (b'|', _) => (TokenKind::Pipe, 1),
                    (b'&', _) => (TokenKind::Amp, 1),
                    _ => {
                        i += 1;
                        let span = Span { start, end: i };
                        let message = format!("unexpected character '{}'", b as char);
                        errors.push(Diagnostic::error(span, message));
                        continue;
                    }
                };
                i += len;
                kind
            }
        };
        tokens.push(Token {
            kind,
            span: Span { start, end: i },
        });
    }
    tokens.push(Token {
        kind: TokenKind::Eof,
        span: Span {
            start: src.len(),
            end: src.len(),
        },
    });
    tokens
}

/// Returns the index just past the run of digits starting at `i`.
fn digits(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    i
}

fn keyword(s: &str) -> TokenKind {
    match s {
        "fn" => TokenKind::Fn,
        "run" => TokenKind::Run,
        "return" => TokenKind::Return,
        "if" => TokenKind::If,
        "else" => TokenKind::Else,
        "while" => TokenKind::While,
        "match" => TokenKind::Match,
        "break" => TokenKind::Break,
        "continue" => TokenKind::Continue,
        "const" => TokenKind::Const,
        "var" => TokenKind::Var,
        "enum" => TokenKind::Enum,
        "struct" => TokenKind::Struct,
        "true" => TokenKind::True,
        "false" => TokenKind::False,
        "void" => TokenKind::Void,
        "as" => TokenKind::As,
        "i8" => TokenKind::I8,
        "i16" => TokenKind::I16,
        "i32" => TokenKind::I32,
        "i64" => TokenKind::I64,
        "u8" => TokenKind::U8,
        "u16" => TokenKind::U16,
        "u32" => TokenKind::U32,
        "u64" => TokenKind::U64,
        "usize" => TokenKind::Usize,
        "f32" => TokenKind::F32,
        "f64" => TokenKind::F64,
        "bool" => TokenKind::Bool,
        _ => TokenKind::Ident,
    }
}
