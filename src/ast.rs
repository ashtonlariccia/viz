use std::fmt;

use crate::diag::Span;

pub struct Program {
    pub funcs: Vec<Func>,
    pub globals: Vec<Global>,
}

pub struct Global {
    pub name: Ident,
    pub ty: Type,
    pub ty_span: Span,
    pub init: Expr,
}

pub struct Func {
    pub is_run: bool,
    pub name: Ident,
    pub params: Vec<Param>,
    pub ret: Type,
    pub ret_span: Span,
    pub body: Vec<Stmt>,
    /// The closing brace.
    pub end: Span,
}

pub struct Param {
    pub name: Ident,
    pub ty: Type,
    pub ty_span: Span,
}

#[derive(Clone)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

pub enum StmtKind {
    Local {
        mutable: bool,
        name: Ident,
        ty: Type,
        ty_span: Span,
        init: Option<Expr>,
    },
    /// `op` is set for compound assignment: `x op= value`.
    Assign {
        name: Ident,
        op: Option<(BinOp, Span)>,
        value: Expr,
    },
    Return(Option<Expr>),
    /// `if (c) {} else if (c) {} else {}`: one condition and body per `if`, then the `else` body.
    If {
        branches: Vec<(Expr, Vec<Stmt>)>,
        els: Option<Vec<Stmt>>,
    },
    While {
        cond: Expr,
        /// Always `Assign` statements; the parser rejects anything else.
        step: Vec<Stmt>,
        body: Vec<Stmt>,
    },
    /// An arm's body is a block, or a single simple statement that the parser allows.
    Match {
        scrutinee: Expr,
        arms: Vec<Arm<Vec<Stmt>>>,
    },
    Break,
    Continue,
    /// Always a call or builtin call; the parser rejects anything else.
    Expr(Expr),
}

pub struct Arm<T> {
    /// Empty for the `else` arm.
    pub patterns: Vec<Pattern>,
    /// The first pattern, or `else`.
    pub span: Span,
    pub body: T,
}

pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
    /// The closed interval of values the pattern matches, set by sema. Bools are 0 and 1.
    pub interval: Option<(i128, i128)>,
}

pub enum PatternKind {
    /// A literal or global const.
    Value(Expr),
    Range {
        lo: Expr,
        hi: Expr,
        inclusive: bool,
    },
}

pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
    /// Set by sema.
    pub ty: Option<Type>,
    /// Set by sema when the expression is a compile-time constant.
    pub value: Option<Value>,
}

impl Expr {
    pub fn new(kind: ExprKind, span: Span) -> Self {
        Expr {
            kind,
            span,
            ty: None,
            value: None,
        }
    }
}

/// A compile-time value. Bools are `Int` 0 or 1. An `f32` is stored exactly as an `f64`.
#[derive(Clone, Copy)]
pub enum Value {
    Int(i128),
    Float(f64),
}

impl Value {
    pub fn int(self) -> i128 {
        match self {
            Value::Int(v) => v,
            Value::Float(_) => unreachable!("not an integer value"),
        }
    }
}

pub enum ExprKind {
    Int(u64),
    /// The literal's text, parsed by sema once the type is known.
    Float(String),
    Char(u8),
    Bool(bool),
    Name(String),
    Call {
        name: Ident,
        args: Vec<Expr>,
    },
    /// `@name(args)`; `name` excludes the `@`.
    Builtin {
        name: Ident,
        args: Vec<Expr>,
    },
    Unary {
        op: UnaryOp,
        operand: Box<Expr>,
    },
    Binary {
        op: BinOp,
        op_span: Span,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    If {
        cond: Box<Expr>,
        then: Box<Expr>,
        els: Box<Expr>,
    },
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<Arm<Expr>>,
    },
    /// `operand as ty`, or `operand as! ty` if `lossy`.
    Cast {
        operand: Box<Expr>,
        ty: Type,
        lossy: bool,
        op_span: Span,
    },
}

#[derive(Clone, Copy)]
pub enum UnaryOp {
    Neg,
    Not,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Mul,
    Div,
    Rem,
    Add,
    Sub,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

impl BinOp {
    pub fn is_arithmetic(self) -> bool {
        matches!(
            self,
            BinOp::Mul | BinOp::Div | BinOp::Rem | BinOp::Add | BinOp::Sub
        )
    }

    pub fn is_comparison(self) -> bool {
        matches!(
            self,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
        )
    }
}

impl fmt::Display for BinOp {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "&&",
            BinOp::Or => "||",
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Type {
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
    Void,
}

impl Type {
    /// Smallest and largest value of an integer type, or `None` for other types. `usize` gets
    /// its widest (64-bit) range.
    pub fn range(self) -> Option<(i128, i128)> {
        Some(match self {
            Type::I8 => (i8::MIN.into(), i8::MAX.into()),
            Type::I16 => (i16::MIN.into(), i16::MAX.into()),
            Type::I32 => (i32::MIN.into(), i32::MAX.into()),
            Type::I64 => (i64::MIN.into(), i64::MAX.into()),
            Type::U8 => (0, u8::MAX.into()),
            Type::U16 => (0, u16::MAX.into()),
            Type::U32 => (0, u32::MAX.into()),
            Type::U64 | Type::Usize => (0, u64::MAX.into()),
            Type::F32 | Type::F64 | Type::Bool | Type::Void => return None,
        })
    }

    pub fn is_signed(self) -> bool {
        matches!(self, Type::I8 | Type::I16 | Type::I32 | Type::I64)
    }

    pub fn is_integer(self) -> bool {
        self.range().is_some()
    }

    pub fn is_float(self) -> bool {
        matches!(self, Type::F32 | Type::F64)
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Type::I8 => "i8",
            Type::I16 => "i16",
            Type::I32 => "i32",
            Type::I64 => "i64",
            Type::U8 => "u8",
            Type::U16 => "u16",
            Type::U32 => "u32",
            Type::U64 => "u64",
            Type::Usize => "usize",
            Type::F32 => "f32",
            Type::F64 => "f64",
            Type::Bool => "bool",
            Type::Void => "void",
        })
    }
}
