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
            b'0' if matches!(next, Some(b'x' | b'b' | b'o' | b'X' | b'B' | b'O')) => {
                let prefix = next.expect("matched above");
                // The digits, and any letters a mistyped digit runs into.
                i = alphanumeric(bytes, i + 2);
                if prefix.is_ascii_uppercase() {
                    let span = Span {
                        start,
                        end: start + 2,
                    };
                    let message = format!(
                        "integer prefixes are lowercase: '0{}'",
                        prefix.to_ascii_lowercase() as char
                    );
                    errors.push(Diagnostic::error(span, message));
                    continue;
                }
                let (radix, base) = match prefix {
                    b'x' => (16, "hex"),
                    b'b' => (2, "binary"),
                    _ => (8, "octal"),
                };
                if i == start + 2 {
                    let span = Span { start, end: i };
                    errors.push(Diagnostic::error(
                        span,
                        format!("missing digits in {base} literal"),
                    ));
                    continue;
                }
                if let Some(k) = (start + 2..i).find(|&k| !(bytes[k] as char).is_digit(radix)) {
                    let span = Span {
                        start: k,
                        end: k + 1,
                    };
                    let message = format!("invalid digit '{}' in {base} literal", bytes[k] as char);
                    errors.push(Diagnostic::error(span, message));
                    continue;
                }
                TokenKind::Int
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
            quote @ (b'\'' | b'"') => {
                i = quoted(bytes, i + 1, quote);
                if i == bytes.len() || bytes[i] == b'\n' {
                    let what = if quote == b'"' { "string" } else { "char" };
                    let span = Span { start, end: i };
                    errors.push(Diagnostic::error(
                        span,
                        format!("unterminated {what} literal"),
                    ));
                    continue;
                }
                i += 1;
                let span = Span { start, end: i };
                let content = &src[start + 1..i - 1];
                if quote == b'\'' && !content.is_ascii() {
                    errors.push(Diagnostic::error(
                        span,
                        "non-ASCII character in char literal",
                    ));
                    continue;
                }
                match unescape(content) {
                    Err((at, end, message)) => {
                        let span = Span {
                            start: start + 1 + at,
                            end: start + 1 + end,
                        };
                        errors.push(Diagnostic::error(span, message));
                        continue;
                    }
                    Ok(b) if quote == b'\'' && b.len() != 1 => {
                        let message = "char literal must contain exactly one character";
                        errors.push(Diagnostic::error(span, message));
                        continue;
                    }
                    Ok(_) if quote == b'\'' => TokenKind::Char,
                    Ok(_) => TokenKind::Str,
                }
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
                    (b'<', Some(b'<')) if bytes.get(i + 2) == Some(&b'=') => (TokenKind::ShlEq, 3),
                    (b'>', Some(b'>')) if bytes.get(i + 2) == Some(&b'=') => (TokenKind::ShrEq, 3),
                    (b'<', Some(b'<')) => (TokenKind::Shl, 2),
                    (b'>', Some(b'>')) => (TokenKind::Shr, 2),
                    (b'&', Some(b'=')) => (TokenKind::AmpEq, 2),
                    (b'|', Some(b'=')) => (TokenKind::PipeEq, 2),
                    (b'^', Some(b'=')) => (TokenKind::CaretEq, 2),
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
                    (b'[', _) => (TokenKind::LBracket, 1),
                    (b']', _) => (TokenKind::RBracket, 1),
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
                    (b'^', _) => (TokenKind::Caret, 1),
                    (b'~', _) => (TokenKind::Tilde, 1),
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

/// Returns the index of the `quote` that closes a literal whose content starts at `i`, or of the
/// newline or end of input that cuts it short. An escaped quote doesn't close it.
fn quoted(bytes: &[u8], mut i: usize, quote: u8) -> usize {
    while i < bytes.len() && bytes[i] != quote && bytes[i] != b'\n' {
        if bytes[i] == b'\\' && bytes.get(i + 1).is_some_and(|&b| b != b'\n') {
            i += 1;
        }
        i += 1;
    }
    i
}

/// The bytes that a string or char literal's content stands for. A bad escape gives its start
/// and end offsets in `content`, and a message.
pub fn unescape(content: &str) -> Result<Vec<u8>, (usize, usize, String)> {
    let mut bytes = Vec::new();
    let mut chars = content.char_indices();
    while let Some((at, c)) = chars.next() {
        if c != '\\' {
            let mut buf = [0; 4];
            bytes.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        let Some((_, e)) = chars.next() else {
            unreachable!("a backslash at the end would have escaped the closing quote")
        };
        let byte = match e {
            'n' => b'\n',
            't' => b'\t',
            'r' => b'\r',
            '0' => 0,
            '\\' => b'\\',
            '"' => b'"',
            '\'' => b'\'',
            'x' => {
                let hex = content[at + 2..]
                    .get(..2)
                    .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
                let Some(hex) = hex else {
                    let message = "'\\x' must be followed by two hex digits".to_string();
                    return Err((at, at + 2, message));
                };
                chars.next();
                chars.next();
                u8::from_str_radix(hex, 16).expect("two hex digits")
            }
            _ => {
                let end = at + 1 + e.len_utf8();
                return Err((at, end, format!("unknown escape '\\{e}'")));
            }
        };
        bytes.push(byte);
    }
    Ok(bytes)
}

/// Returns the index just past the run of digits starting at `i`.
fn digits(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    i
}

/// Returns the index just past the run of ASCII letters and digits starting at `i`.
fn alphanumeric(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
        i += 1;
    }
    i
}

pub fn keyword(s: &str) -> TokenKind {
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
        "error" => TokenKind::Error,
        "try" => TokenKind::Try,
        "catch" => TokenKind::Catch,
        "defer" => TokenKind::Defer,
        "errdefer" => TokenKind::Errdefer,
        "use" => TokenKind::Use,
        "pub" => TokenKind::Pub,
        "true" => TokenKind::True,
        "false" => TokenKind::False,
        "undef" => TokenKind::Undef,
        "type" => TokenKind::Type,
        "void" => TokenKind::Void,
        "as" => TokenKind::As,
        "self" => TokenKind::SelfValue,
        "Self" => TokenKind::SelfType,
        "i8" => TokenKind::I8,
        "i16" => TokenKind::I16,
        "i32" => TokenKind::I32,
        "i64" => TokenKind::I64,
        "i128" => TokenKind::I128,
        "u8" => TokenKind::U8,
        "u16" => TokenKind::U16,
        "u32" => TokenKind::U32,
        "u64" => TokenKind::U64,
        "u128" => TokenKind::U128,
        "isize" => TokenKind::Isize,
        "usize" => TokenKind::Usize,
        "f32" => TokenKind::F32,
        "f64" => TokenKind::F64,
        "bool" => TokenKind::Bool,
        _ => TokenKind::Ident,
    }
}
