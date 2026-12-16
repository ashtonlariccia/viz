use std::collections::HashMap;

use crate::ast::{Array, Layout, Pointer, Slice, Type, UnaryOp, Value};

pub struct Program {
    pub funcs: Vec<Func>,
    /// The C name of the `run` function.
    pub run: String,
    /// Indexed by `Type::Enum`.
    pub enums: Vec<Enum>,
    /// Indexed by `Type::Struct`.
    pub structs: Vec<Struct>,
    /// Indexed by `Type::Ptr`.
    pub pointers: Vec<Pointer>,
    /// Indexed by `Type::Array`.
    pub arrays: Vec<Array>,
    /// Indexed by `Type::Slice`.
    pub slices: Vec<Slice>,
    /// Indexed by `Root::Global`, each after the globals its value points into.
    pub globals: Vec<Global>,
    /// The bytes of every string literal, each once.
    pub strings: Vec<Vec<u8>>,
    /// Each error's name, `Set::Variant`, at its code minus 1.
    pub errors: Vec<String>,
    /// Whether `run` returns an error union.
    pub run_fails: bool,
    /// Whether `run` returns void, so the exit code is 0.
    pub run_void: bool,
    /// Each struct, array and slice type's layout, by the rules `@sizeof` uses, which the C
    /// compiler's must match.
    pub layouts: HashMap<Type, Layout>,
}

pub struct Enum {
    /// Its C name.
    pub name: String,
    pub backing: Type,
    /// Each variant's name and value.
    pub variants: Vec<(String, i128)>,
}

pub struct Struct {
    /// The name `@debug` shows.
    pub name: String,
    pub c_name: String,
    /// Each field's name and type, in declared order.
    pub fields: Vec<(String, Type)>,
}

/// Where a place starts, then a path of fields and array elements inside it.
#[derive(Clone)]
pub struct Place {
    pub root: Root,
    pub path: Vec<Step>,
}

#[derive(Clone, Copy)]
pub enum Step {
    /// A field, by index in its struct.
    Field(usize),
    /// An element of an array, at the index in the temporary, which is in bounds.
    Index(Temp),
}

#[derive(Clone, Copy)]
pub enum Root {
    Temp(Temp),
    /// What the pointer in the temporary points to.
    Deref(Temp),
    /// An index into `Program::globals`.
    Global(usize),
    /// An element of the slice in `slice`, at the index in `index`, which is in bounds.
    Elem {
        slice: Temp,
        index: Temp,
    },
}

/// A global const whose address is taken or that is sliced, so it needs storage.
pub struct Global {
    pub name: String,
    pub ty: Type,
    pub value: Value,
}

pub struct Func {
    /// Its C name.
    pub name: String,
    /// The first `params` temporaries hold the parameters.
    pub params: usize,
    pub ret: Type,
    /// Whether it returns an error union of `ret`.
    pub fails: bool,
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
    /// The address of a place.
    Addr {
        dst: Temp,
        src: Place,
    },
    Unary {
        op: UnaryOp,
        dst: Temp,
        src: Temp,
    },
    /// Operands have the same type, except a shift's amount. Arithmetic wraps; division never
    /// sees a zero divisor. Float operations follow IEEE 754.
    Binary {
        op: BinOp,
        dst: Temp,
        lhs: Temp,
        rhs: Temp,
    },
    /// Whether `lhs op rhs` overflows its type: `+`, `-` and `*` in two's complement, and `/` as
    /// `MIN / -1`.
    Overflows {
        op: BinOp,
        dst: Temp,
        lhs: Temp,
        rhs: Temp,
    },
    /// Converts `src` to the type of `dst`. Integer targets wrap; float to integer saturates.
    /// Also `*T` to `*const T` and `[T]` to `[const T]`.
    Cast {
        dst: Temp,
        src: Temp,
    },
    Call {
        dst: Option<Temp>,
        func: String,
        args: Vec<Temp>,
        /// For a function that returns an error union: gets the error code, 0 on success.
        err: Option<Temp>,
    },
    /// `@debug`: prints the value and a newline to stdout.
    Debug {
        src: Temp,
    },
    /// Sets every element of array `dst` to `src`.
    Fill {
        dst: Temp,
        src: Temp,
    },
    /// The slice of elements `lo..hi` of `src`, an array or slice place. The range is in bounds.
    Slice {
        dst: Temp,
        src: Place,
        lo: Temp,
        hi: Temp,
    },
    /// The length of slice `src`.
    Len {
        dst: Temp,
        src: Temp,
    },
    /// A pointer to the first element of `src`, an array or slice place.
    Ptr {
        dst: Temp,
        src: Place,
    },
    /// `@syscall_x86_64`: the syscall numbered `args[0]`, with the rest as its arguments, each an
    /// integer or pointer passed as 64 bits. `dst` gets the raw result.
    Syscall {
        dst: Temp,
        args: Vec<Temp>,
    },
    /// The slice of `len` elements starting where pointer `ptr` points.
    SliceFrom {
        dst: Temp,
        ptr: Temp,
        len: Temp,
    },
    /// The memory slice `src` points to, as `len` elements of `dst`'s element type.
    Reslice {
        dst: Temp,
        src: Temp,
        len: Temp,
    },
    /// The address slice `src` points to, a `usize`.
    Address {
        dst: Temp,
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
    And,
    Or,
    Xor,
    /// The amount is any unsigned type, and below the left side's width.
    Shl,
    /// Arithmetic on a signed left side, logical on an unsigned one. The amount is as for `Shl`.
    Shr,
}

pub enum Term {
    /// Returns, with the value if there is one. From a function that returns an error union, this
    /// is success.
    Ret(Option<Temp>),
    /// Returns the error in the temporary, from a function that returns an error union.
    RetErr(Temp),
    Jmp(BlockId),
    Br {
        cond: Temp,
        then: BlockId,
        els: BlockId,
    },
    Trap(Trap),
}

#[derive(Clone)]
pub enum Trap {
    DivZero,
    /// Postfix `!` on a call that failed with the error in `err`.
    Unwrap {
        err: Temp,
    },
    /// An index that is not below the length. Both are `usize`.
    Index {
        index: Temp,
        len: Temp,
    },
    /// A slice range that is reversed or past the length, as written: `lo..hi`, or `lo..=hi`
    /// if `inclusive`. All three are `usize`.
    Slice {
        lo: Temp,
        hi: Temp,
        len: Temp,
        inclusive: bool,
    },
    /// `@bytes_as` on `len` bytes, not a multiple of the size of the type named `name`.
    BadSize {
        len: Temp,
        size: u64,
        name: String,
    },
    /// `@bytes_as` on bytes at address `addr`, not aligned for the type named `name`.
    Misaligned {
        addr: Temp,
        align: u64,
        name: String,
    },
    /// A shift of a `ty` by `amount`, which is not below its width.
    BadShift {
        amount: Temp,
        ty: Type,
    },
}
