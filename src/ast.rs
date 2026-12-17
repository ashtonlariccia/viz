use std::fmt;

use crate::diag::Span;

/// Every module of the program. Module 0 is the root file; the others are numbered in load order.
#[derive(Default)]
pub struct Program {
    /// Each module's name, as diagnostics qualify its types: `geo`, or `stdio::fileio`.
    pub modules: Vec<String>,
    pub uses: Vec<Use>,
    /// What each `use` binds. Set by the loader.
    pub imports: Vec<Import>,
    pub funcs: Vec<Func>,
    pub globals: Vec<Global>,
    pub aliases: Vec<Alias>,
    /// Each global const's C name, indexed like `globals` and by `ExprKind::Global`. Set by sema.
    pub global_names: Vec<String>,
    pub enums: Vec<Enum>,
    pub structs: Vec<Struct>,
    pub errors: Vec<ErrorSet>,
    /// Each error variant's name, `Set::Variant`, at its code minus 1. Set by sema.
    pub error_names: Vec<String>,
    /// Each type name the source writes, indexed by `Type::Named`.
    pub type_names: Vec<TypeName>,
    /// Every pointer type the program uses, each once, indexed by `Type::Ptr`.
    pub pointers: Vec<Pointer>,
    /// Every slice type the program uses, each once, indexed by `Type::Slice`.
    pub slices: Vec<Slice>,
    /// The array types the source writes, indexed by `Type::ArrayExpr`.
    pub array_exprs: Vec<ArrayExpr>,
    /// Every array type the program uses, each once, indexed by `Type::Array`. Set by sema.
    pub arrays: Vec<Array>,
}

/// A type name as written, `Point`, `geo::Point` or `List(i32)`, and the module it's written in.
pub struct TypeName {
    pub module: usize,
    pub path: Vec<Ident>,
    /// The type arguments of a generic struct, each with its span.
    pub args: Vec<(Type, Span)>,
}

/// The C name of item `name` of `module`, unique in the program and stable between runs.
pub fn c_name(module: usize, name: &str) -> String {
    format!("m{module}_{name}")
}

/// The C name of a function or struct, or of the instantiation of a generic one numbered
/// `inst`. Viz names never start a C name with `i`, so the two can't collide.
pub fn item_c_name(module: usize, name: &str, inst: Option<usize>) -> String {
    match inst {
        Some(k) => format!("i{k}_{}", c_name(module, name)),
        None => c_name(module, name),
    }
}

/// `const NAME: type = T;`.
pub struct Alias {
    pub module: usize,
    pub is_pub: bool,
    pub name: Ident,
    pub ty: Type,
    pub ty_span: Span,
}

/// What makes an instantiation of a generic struct its own type.
#[derive(Clone)]
pub struct Inst {
    /// Its index in `Program::structs`, which numbers its C name.
    pub index: usize,
    /// The generic struct it's an instantiation of, by `Sema`'s index, and its type arguments.
    pub generic: usize,
    pub args: Vec<Type>,
    /// The name `@debug` shows, `List(i32)`.
    pub name: String,
}

/// A `use` declaration as written.
#[derive(Clone)]
pub struct Use {
    pub module: usize,
    pub path: UsePath,
    pub items: UseItems,
}

#[derive(Clone)]
pub enum UsePath {
    /// `stdio::fileio`.
    Std(Vec<Ident>),
    /// `"./a.vz"` or `"./dir/*"`, and the string literal's span.
    File(String, Span),
}

#[derive(Clone)]
pub enum UseItems {
    /// The module or directory itself, or for a stdlib path, what its last name is. Renamed by
    /// `as`.
    Whole(Option<Ident>),
    /// `::name` or `::{a, b as c}`: each name, and what `as` renames it to.
    Names(Vec<(Ident, Option<Ident>)>),
    /// `::*`, at the `*`.
    All(Span),
}

/// A name that a `use` binds in a module's top-level scope.
pub struct Import {
    pub module: usize,
    /// The name bound and where it's written: the alias, the imported name, or the path.
    pub name: Ident,
    pub target: Target,
    /// For a file brought in by `::*`, its path, which the unused-import warning names.
    pub file: Option<String>,
}

pub enum Target {
    Module(usize),
    /// A directory: each file module in it, by name.
    Dir(Vec<(String, usize)>),
    /// The item of the module with the name. Sema checks that it exists and is `pub`.
    Item(usize, Ident),
}

pub struct Enum {
    pub module: usize,
    pub is_pub: bool,
    pub name: Ident,
    pub backing: Type,
    pub backing_span: Span,
    pub variants: Vec<Variant>,
    pub default: Option<Ident>,
    /// The default variant's value. Set by sema.
    pub fill: Option<i128>,
}

pub struct Variant {
    pub name: Ident,
    pub init: Option<Expr>,
    /// Set by sema.
    pub value: i128,
}

#[derive(Clone)]
pub struct Struct {
    pub module: usize,
    pub is_pub: bool,
    pub name: Ident,
    /// The `type` parameters of a generic struct.
    pub type_params: Vec<Ident>,
    pub fields: Vec<Field>,
    /// Set by sema on an instantiation of a generic struct.
    pub inst: Option<Inst>,
}

#[derive(Clone)]
pub struct Field {
    pub name: Ident,
    /// Visible outside the file the struct is declared in.
    pub is_pub: bool,
    pub is_const: bool,
    pub ty: Type,
    pub ty_span: Span,
    pub default: Option<Expr>,
    /// The value the field gets when a literal omits it, or `None` if it must be written.
    /// Set by sema.
    pub fill: Option<Value>,
}

/// The codes of the `Fault` errors, which come before every other error's.
pub const OUT_OF_BOUNDS: u16 = 1;
pub const DIV_BY_ZERO: u16 = 2;
pub const OVERFLOW: u16 = 3;
pub const BAD_CAST: u16 = 4;
pub const BAD_SHIFT: u16 = 5;

/// A type's size and alignment in bytes, by C's rules on x86_64.
#[derive(Clone, Copy)]
pub struct Layout {
    pub size: u64,
    pub align: u64,
}

/// The layout of `ty`, or `None` for `void`, `type` and unresolved types. Struct fields are laid
/// out in declared order with padding, as the generated C structs are. Sema makes sure every
/// struct in `ty` is declared and contains no cycle first.
pub fn layout(ty: Type, enums: &[Enum], structs: &[Struct], arrays: &[Array]) -> Option<Layout> {
    let (size, align) = match ty {
        Type::I8 | Type::U8 | Type::Bool => (1, 1),
        Type::I16 | Type::U16 | Type::Error(_) => (2, 2),
        Type::I32 | Type::U32 | Type::F32 => (4, 4),
        Type::I64 | Type::U64 | Type::Isize | Type::Usize | Type::F64 | Type::Ptr(_) => (8, 8),
        Type::I128 | Type::U128 => (16, 16),
        // A pointer and a length.
        Type::Slice(_) => (16, 8),
        Type::Enum(i) => return layout(enums[i].backing, enums, structs, arrays),
        Type::Array(k) => {
            let elem = layout(arrays[k].elem, enums, structs, arrays)?;
            (elem.size * arrays[k].len, elem.align)
        }
        Type::Struct(i) => {
            let (mut size, mut align) = (0u64, 1);
            for f in &structs[i].fields {
                let field = layout(f.ty, enums, structs, arrays)?;
                size = size.next_multiple_of(field.align) + field.size;
                align = align.max(field.align);
            }
            (size.next_multiple_of(align), align)
        }
        Type::Void | Type::Meta | Type::Infer | Type::Named(_) | Type::ArrayExpr(_) => {
            return None;
        }
    };
    Some(Layout { size, align })
}

/// The value an uninitialized `var` or omitted field of type `ty` starts with, or `None` if it
/// must be initialized. Reads the fills sema sets.
pub fn fill(ty: Type, enums: &[Enum], structs: &[Struct], arrays: &[Array]) -> Option<Value> {
    match ty {
        Type::Enum(i) => enums[i].fill.map(Value::Int),
        Type::Struct(i) => structs[i]
            .fields
            .iter()
            .map(|f| f.fill.clone())
            .collect::<Option<Vec<Value>>>()
            .map(Value::Struct),
        Type::Array(k) => fill(arrays[k].elem, enums, structs, arrays)
            .map(|v| Value::Fill(Box::new(v), arrays[k].len)),
        Type::Slice(_) => Some(Value::Slice(ConstSlice::Empty)),
        Type::F32 | Type::F64 => Some(Value::Float(0.0)),
        Type::Void
        | Type::Meta
        | Type::Infer
        | Type::Named(_)
        | Type::Ptr(_)
        | Type::ArrayExpr(_)
        | Type::Error(_) => None,
        _ => Some(Value::Int(0)),
    }
}

pub struct Global {
    pub module: usize,
    pub is_pub: bool,
    pub name: Ident,
    pub ty: Type,
    pub ty_span: Span,
    pub init: Expr,
}

#[derive(Clone)]
pub struct Func {
    pub module: usize,
    pub is_pub: bool,
    pub is_run: bool,
    pub name: Ident,
    /// The `type` parameters of a generic function. Empty on its instantiations.
    pub type_params: Vec<Ident>,
    /// The data parameters, then the context parameters.
    pub params: Vec<Param>,
    /// Where the context group starts in `params`, if the function has one: `fn f(a: A; c: C)`.
    pub context: Option<usize>,
    pub ret: Type,
    pub ret_span: Span,
    /// Set if the return type is an error union, `!ret` or `E!ret`.
    pub fails: Option<Fails>,
    pub body: Vec<Stmt>,
    /// The closing brace.
    pub end: Span,
    /// Set by sema on an instantiation of a generic function: its index in `Program::funcs`.
    pub inst: Option<usize>,
    /// Set for a function declared in a struct body.
    pub owner: Option<Owner>,
}

impl Func {
    /// Whether it's a method: a function in a struct whose first parameter is `self`.
    pub fn has_self(&self) -> bool {
        self.params.first().is_some_and(|p| p.name.name == "self")
    }

    /// Its C name: the instantiation's, if it is one, and named after its struct, if it's in one.
    pub fn c_name(&self) -> String {
        match &self.owner {
            Some(owner) => {
                let name = format!("{}_{}", owner.name.name, self.name.name);
                item_c_name(self.module, &name, self.inst)
            }
            None => item_c_name(self.module, &self.name.name, self.inst),
        }
    }
}

/// The struct a function is declared in.
#[derive(Clone)]
pub struct Owner {
    pub name: Ident,
    /// How many of the function's type parameters are the struct's, which come first.
    pub params: usize,
}

/// The error part of an error union return type.
#[derive(Clone)]
pub struct Fails {
    /// The `!`.
    pub span: Span,
    /// The sets written before the `!`, each a `Type::Named` and its span. Empty if the set is
    /// inferred.
    pub sets: Vec<(Type, Span)>,
}

/// `error Name { A, B }` or `error Name = A | B;`.
pub struct ErrorSet {
    pub module: usize,
    pub is_pub: bool,
    pub name: Ident,
    pub def: ErrorDef,
}

pub enum ErrorDef {
    Variants(Vec<Ident>),
    /// The sets combined, each a `Type::Named` and its span.
    Union(Vec<(Type, Span)>),
}

#[derive(Clone)]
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

#[derive(Clone)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Clone)]
pub enum StmtKind {
    Local {
        mutable: bool,
        name: Ident,
        ty: Type,
        ty_span: Span,
        init: Option<Expr>,
        /// `var x: T = undef;`, which has no `init`.
        undef: bool,
    },
    /// `op` is set for compound assignment: `target op= value`. The parser only accepts a
    /// target for which `Expr::is_place` holds.
    Assign {
        target: Expr,
        op: Option<(BinOp, Span)>,
        value: Expr,
        /// The `try` of `try target op= value`.
        try_span: Option<Span>,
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
    /// `defer stmt;` or `defer { ... }`, or with `err`, `errdefer`.
    Defer {
        body: Vec<Stmt>,
        err: bool,
    },
}

#[derive(Clone)]
pub struct Arm<T> {
    /// Empty for the `else` arm.
    pub patterns: Vec<Pattern>,
    /// The first pattern, or `else`.
    pub span: Span,
    pub body: T,
}

#[derive(Clone)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
    /// The closed interval of values the pattern matches, set by sema. Bools are 0 and 1.
    pub interval: Option<(i128, i128)>,
    /// The codes of the errors the pattern matches, for a pattern on errors. Set by sema.
    pub errors: Vec<u16>,
}

#[derive(Clone)]
pub enum PatternKind {
    /// A literal or global const.
    Value(Expr),
    Range {
        lo: Expr,
        hi: Expr,
        inclusive: bool,
    },
}

#[derive(Clone)]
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

    /// Whether the expression can be a statement: a call, or a call under `try`, `catch` or
    /// postfix `!`. `.len()` and `.ptr()` count, since a struct may define its own, which sema
    /// tells apart.
    pub fn is_call(&self) -> bool {
        match &self.kind {
            ExprKind::Call { .. }
            | ExprKind::Builtin { .. }
            | ExprKind::Len { .. }
            | ExprKind::Ptr { .. } => true,
            ExprKind::Try { operand }
            | ExprKind::Unwrap { operand }
            | ExprKind::Catch { operand, .. } => operand.is_call(),
            _ => false,
        }
    }

    /// Whether `e` has the shape of a place: a name, a dereference, an element, or a field of a
    /// place. An element of a slice is a place wherever the slice comes from, so whether an
    /// element of a temporary array is one is left to sema, which knows the types.
    pub fn is_place(&self) -> bool {
        match &self.kind {
            ExprKind::Name(_)
            | ExprKind::Path(_)
            | ExprKind::Global(_)
            | ExprKind::Deref { .. }
            | ExprKind::Index { .. } => true,
            ExprKind::Field { base, .. } => base.is_place(),
            _ => false,
        }
    }
}

/// A compile-time value. Bools and enums are `Int`, bools 0 or 1. An `f32` is stored exactly as
/// an `f64`. A struct holds its fields in declared order.
#[derive(Clone)]
pub enum Value {
    /// An integer is its value, except a `u128`, which is its bit pattern: one above `i128` max
    /// is negative here. Every integer's 128-bit two's complement is the same `i128` either way.
    Int(i128),
    Float(f64),
    Struct(Vec<Value>),
    Array(Vec<Value>),
    /// An array of the given length whose elements are all the boxed value, kept whole so a
    /// large array costs no memory.
    Fill(Box<Value>, u64),
    Slice(ConstSlice),
}

impl Value {
    pub fn int(&self) -> i128 {
        match self {
            Value::Int(v) => *v,
            _ => unreachable!("not an integer value"),
        }
    }

    /// Element `k` of an array value.
    pub fn elem(&self, k: u64) -> &Value {
        match self {
            Value::Array(elems) => &elems[k as usize],
            Value::Fill(v, _) => v,
            _ => unreachable!("not an array value"),
        }
    }
}

/// A constant slice.
#[derive(Clone)]
pub enum ConstSlice {
    Empty,
    /// A string literal's bytes, without the hidden `\0`.
    Str(Vec<u8>),
    /// Elements `lo..lo + len` of global const `name`, whose type is the array type `ty` and
    /// whose value is `value`.
    Global {
        name: String,
        ty: Type,
        value: Box<Value>,
        lo: u64,
        len: u64,
    },
}

#[derive(Clone)]
pub enum ExprKind {
    Int(u128),
    /// The literal's text, parsed by sema once the type is known.
    Float(String),
    Char(u8),
    /// A string literal's bytes, escapes decoded.
    Str(Vec<u8>),
    Bool(bool),
    Name(String),
    /// A qualified name, `a::b` or longer: an item of a module, or an enum variant.
    Path(Vec<Ident>),
    /// A global const, by index in `Program::globals`. Sema turns the names of global consts
    /// into this.
    Global(usize),
    Call {
        path: Vec<Ident>,
        /// The type arguments, the data arguments, then the context arguments. A method call's
        /// receiver is the first data argument, and comes before the type arguments. Sema removes
        /// the type arguments once it has picked the instantiation.
        args: Vec<Expr>,
        /// Where the context group starts in `args`, if the call has one: `f(a; c)`.
        context: Option<usize>,
        /// The function called, by index in `Program::funcs`. Set by sema.
        func: Option<usize>,
        /// The struct type written before `::name`, when it isn't a path: `List(i32)::new()` or
        /// `Self::new()`. It's an expression read as a type, like a type argument.
        owner: Option<Box<Expr>>,
        /// Written as a method call, `args[0].name(...)`.
        method: bool,
    },
    /// `@name(args)`; `name` excludes the `@`.
    Builtin {
        name: Ident,
        args: Vec<Expr>,
        /// For `@bytes_as`, its type argument's name as `@debug` shows types, for the trap
        /// message. Set by sema.
        shown: Option<String>,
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
        /// Written in parentheses, which the parser's mixing rule needs to know.
        parens: bool,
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
        ty_span: Span,
        lossy: bool,
        op_span: Span,
    },
    /// `Name { field: value, ... }`. `ty` is the `Type::Named` the parser read.
    StructLit {
        ty: Type,
        ty_span: Span,
        fields: Vec<FieldInit>,
    },
    /// `base.name`.
    Field {
        base: Box<Expr>,
        name: Ident,
        /// The field's index in its struct. Set by sema.
        index: Option<usize>,
    },
    /// `*operand`.
    Deref {
        operand: Box<Expr>,
    },
    /// `&operand`.
    Addr {
        operand: Box<Expr>,
    },
    /// `[a, b, c]`.
    ArrayLit(Vec<Expr>),
    /// `[value, ..]`.
    ArrayFill(Box<Expr>),
    /// `base[index]`.
    Index {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    /// `base[lo..hi]` or `base[lo..=hi]`, either end optional, except that `..=` needs `hi`.
    Slice {
        base: Box<Expr>,
        lo: Option<Box<Expr>>,
        hi: Option<Box<Expr>>,
        inclusive: bool,
    },
    /// A type written where an expression goes, such as a type argument: `i32` or `*const T`.
    /// Sema reads other expressions as types too, where a type argument is expected.
    Type(Type),
    /// `base.len()`.
    Len {
        base: Box<Expr>,
    },
    /// `base.ptr()`.
    Ptr {
        base: Box<Expr>,
    },
    /// `try operand`.
    Try {
        operand: Box<Expr>,
    },
    /// `operand catch ...`. `span` is the `catch`.
    Catch {
        operand: Box<Expr>,
        handler: Box<CatchKind>,
        span: Span,
    },
    /// `operand!`.
    Unwrap {
        operand: Box<Expr>,
    },
}

/// What follows `catch`.
#[derive(Clone)]
pub enum CatchKind {
    /// `catch value`.
    Value(Box<Expr>),
    /// `catch return ...`, `catch break` or `catch continue`.
    Leave(Box<Stmt>),
    /// `catch { arms }`.
    Arms(Vec<Arm<CatchBody>>),
    /// `catch (name) { body }`, and the body's opening brace.
    Named {
        name: Ident,
        body: Vec<Stmt>,
        open: Span,
    },
}

/// The body of a `catch` arm.
#[derive(Clone)]
pub enum CatchBody {
    Expr(Expr),
    /// `return ...`, `break` or `continue`.
    Leave(Box<Stmt>),
    /// A block, and its opening brace.
    Block(Vec<Stmt>, Span),
}

#[derive(Clone)]
pub struct FieldInit {
    pub name: Ident,
    pub value: Expr,
    /// The field's index in its struct. Set by sema.
    pub index: Option<usize>,
}

#[derive(Clone, Copy)]
pub enum UnaryOp {
    Neg,
    Not,
    /// `~`.
    BitNot,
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
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

impl BinOp {
    pub fn is_arithmetic(self) -> bool {
        matches!(
            self,
            BinOp::Mul | BinOp::Div | BinOp::Rem | BinOp::Add | BinOp::Sub
        )
    }

    pub fn is_bitwise(self) -> bool {
        matches!(
            self,
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr
        )
    }

    pub fn is_shift(self) -> bool {
        matches!(self, BinOp::Shl | BinOp::Shr)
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
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Type {
    I8,
    I16,
    I32,
    I64,
    I128,
    Isize,
    U8,
    U16,
    U32,
    U64,
    U128,
    Usize,
    F32,
    F64,
    Bool,
    Void,
    /// No type written: `var x = 5;`. Sema replaces it with the initializer's type.
    Infer,
    /// `type`, written as the type of a parameter or global const. Allowed only there.
    Meta,
    /// A type name the parser read, an index into `Program::type_names`. Sema resolves it to
    /// `Enum` or `Struct`, and one that stays `Named` was already reported as unknown.
    Named(usize),
    /// An index into `Program::enums`.
    Enum(usize),
    /// An index into `Program::structs`.
    Struct(usize),
    /// An index into `Program::pointers`.
    Ptr(usize),
    /// An index into `Program::arrays`.
    Array(usize),
    /// An index into `Program::slices`.
    Slice(usize),
    /// An array type as written, an index into `Program::array_exprs`. Sema resolves it to
    /// `Array`, and one that stays `ArrayExpr` was already reported.
    ArrayExpr(usize),
    /// An error set, by sema's index: `Fault`, then each declared set in `Program::errors`
    /// order, then the sets sema makes itself.
    Error(usize),
}

/// `*to`, or `*const to`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Pointer {
    pub to: Type,
    pub is_const: bool,
}

/// `[elem, len]`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Array {
    pub elem: Type,
    pub len: u64,
}

/// `[elem]`, or `[const elem]`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Slice {
    pub elem: Type,
    pub is_const: bool,
}

/// `[elem, len]` as written, before sema evaluates `len`.
pub struct ArrayExpr {
    /// The module it's written in, where its length is evaluated.
    pub module: usize,
    pub elem: Type,
    pub elem_span: Span,
    /// `None` for `_`, a length counted from the initializer.
    pub len: Option<Expr>,
    /// Set by sema the first time the type is resolved: the `Type::Array`, or `None` if the
    /// type has an error.
    pub resolved: Option<Option<Type>>,
}

/// The index of `t` in `table`, added if it's new. Each type is in its table once, so two
/// types of the same kind are the same type exactly when their indices are equal.
pub fn intern<T: PartialEq>(table: &mut Vec<T>, t: T) -> usize {
    match table.iter().position(|u| *u == t) {
        Some(k) => k,
        None => {
            table.push(t);
            table.len() - 1
        }
    }
}

impl Type {
    /// Smallest and largest value of an integer type, or `None` for other types. `usize` gets
    /// its widest (64-bit) range. Every smallest value fits an `i128`, and every largest a `u128`.
    pub fn range(self) -> Option<(i128, u128)> {
        Some(match self {
            Type::I8 => (i8::MIN.into(), i8::MAX as u128),
            Type::I16 => (i16::MIN.into(), i16::MAX as u128),
            Type::I32 => (i32::MIN.into(), i32::MAX as u128),
            Type::I64 | Type::Isize => (i64::MIN.into(), i64::MAX as u128),
            Type::I128 => (i128::MIN, i128::MAX as u128),
            Type::U8 => (0, u8::MAX.into()),
            Type::U16 => (0, u16::MAX.into()),
            Type::U32 => (0, u32::MAX.into()),
            Type::U64 | Type::Usize => (0, u64::MAX.into()),
            Type::U128 => (0, u128::MAX),
            Type::F32
            | Type::F64
            | Type::Bool
            | Type::Void
            | Type::Meta
            | Type::Infer
            | Type::Named(_)
            | Type::Enum(_)
            | Type::Struct(_)
            | Type::Ptr(_)
            | Type::Array(_)
            | Type::Slice(_)
            | Type::ArrayExpr(_)
            | Type::Error(_) => return None,
        })
    }

    /// The width of an integer type in bits, or `None` for other types. `usize` and `isize` are
    /// 64 bits, as on x86_64.
    pub fn bits(self) -> Option<u32> {
        let (_, max) = self.range()?;
        Some(if self.is_signed() {
            max.count_ones() + 1
        } else {
            max.count_ones()
        })
    }

    pub fn is_signed(self) -> bool {
        matches!(
            self,
            Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::I128 | Type::Isize
        )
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
            Type::I128 => "i128",
            Type::Isize => "isize",
            Type::U8 => "u8",
            Type::U16 => "u16",
            Type::U32 => "u32",
            Type::U64 => "u64",
            Type::U128 => "u128",
            Type::Usize => "usize",
            Type::F32 => "f32",
            Type::F64 => "f64",
            Type::Bool => "bool",
            Type::Void => "void",
            Type::Meta => "type",
            Type::Infer => "_",
            Type::Named(_)
            | Type::Enum(_)
            | Type::Struct(_)
            | Type::Ptr(_)
            | Type::Array(_)
            | Type::Slice(_)
            | Type::ArrayExpr(_)
            | Type::Error(_) => {
                unreachable!("sema names user types itself")
            }
        })
    }
}
