use crate::diag::Span;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Ident,
    /// `@` immediately followed by an identifier.
    Builtin,
    Int,
    Float,
    Char,
    Str,

    Fn,
    Run,
    Return,
    If,
    Else,
    While,
    Match,
    Break,
    Continue,
    Const,
    Var,
    Enum,
    Struct,
    True,
    False,
    Void,
    As,
    /// `as!`, with no space before the `!`.
    AsBang,
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    Usize,
    F32,
    F64,
    Bool,

    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    /// `::`
    ColonColon,
    Dot,
    Semi,
    Arrow,
    /// `=>`
    FatArrow,
    /// `..`
    DotDot,
    /// `..=`
    DotDotEq,
    Pipe,
    Amp,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    EqEq,
    BangEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,

    Eof,
}

#[derive(Clone, Copy)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}
