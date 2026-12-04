use crate::ast::{Type, UnaryOp, Value};

pub struct Program {
    pub funcs: Vec<Func>,
    pub run: String,
    /// Indexed by `Type::Enum`.
    pub enums: Vec<Enum>,
    /// Indexed by `Type::Struct`.
    pub structs: Vec<Struct>,
    /// Every struct index, each after the structs it contains by value.
    pub struct_order: Vec<usize>,
}

pub struct Enum {
    pub name: String,
    pub backing: Type,
    /// Each variant's name and value.
    pub variants: Vec<(String, i128)>,
}

pub struct Struct {
    pub name: String,
    /// Each field's name and type, in declared order.
    pub fields: Vec<(String, Type)>,
}

/// A temporary, or a field inside it through nested structs: `fields` holds the field index at
/// each level. Loads and stores go through places, so a place can later start at a pointer.
pub struct Place {
    pub root: Temp,
    pub fields: Vec<usize>,
}

pub struct Func {
    pub name: String,
    /// The first `params` temporaries hold the parameters.
    pub params: usize,
    pub ret: Type,
    /// Type of each temporary, indexed by `Temp`.
    pub temps: Vec<Type>,
    /// `blocks[0]` is the entry block.
    pub blocks: Vec<Block>,
}

#[derive(Clone, Copy)]
pub struct Temp(pub usize);

#[derive(Clone, Copy)]
pub struct BlockId(pub usize);

pub struct Block {
    pub insts: Vec<Inst>,
    pub term: Term,
}

pub enum Inst {
    Const {
        dst: Temp,
        value: Value,
    },
    /// Copies the whole value, structs included.
    Copy {
        dst: Temp,
        src: Temp,
    },
    /// Sets every byte of a struct temporary to zero, padding included.
    Zero {
        dst: Temp,
    },
    Load {
        dst: Temp,
        src: Place,
    },
    Store {
        dst: Place,
        src: Temp,
    },
    Unary {
        op: UnaryOp,
        dst: Temp,
        src: Temp,
    },
    /// Operands have the same type. Arithmetic wraps; division never sees a zero divisor. Float
    /// operations follow IEEE 754.
    Binary {
        op: BinOp,
        dst: Temp,
        lhs: Temp,
        rhs: Temp,
    },
    /// Converts `src` to the type of `dst`. Integer targets wrap; float to integer saturates.
    Cast {
        dst: Temp,
        src: Temp,
    },
    Call {
        dst: Option<Temp>,
        func: String,
        args: Vec<Temp>,
    },
    /// `@debug`: prints the value and a newline to stdout.
    Debug {
        src: Temp,
    },
}

#[derive(Clone, Copy)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

pub enum Term {
    Ret(Option<Temp>),
    Jmp(BlockId),
    Br {
        cond: Temp,
        then: BlockId,
        els: BlockId,
    },
    /// Division by zero.
    Trap,
}
