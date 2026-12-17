use std::collections::{BTreeSet, HashMap, HashSet};
use std::mem;

use crate::ast::{
    self, Arm, Array, ArrayExpr, BAD_CAST, BAD_SHIFT, BinOp, CatchBody, CatchKind, ConstSlice,
    DIV_BY_ZERO, Enum, ErrorDef, Expr, ExprKind, FieldInit, Func, Ident, Inst, Layout,
    OUT_OF_BOUNDS, OVERFLOW, Pattern, PatternKind, Pointer, Program, Slice, Stmt, StmtKind, Struct,
    Target, Type, TypeName, UnaryOp, Value, c_name, intern,
};
use crate::diag::{self, Diagnostic, Severity, Span};

mod decls;
mod errors;
mod exprs;
mod stmts;
mod types;

/// How many generic instantiations may be made inside each other.
const DEPTH: usize = 64;

/// The instantiations some code is in, outermost first: where each was made, and the note that
/// names it.
type Chain = Vec<(Span, String)>;

pub fn check(program: &mut Program, diags: &mut Vec<Diagnostic>, files: &[diag::Source]) {
    let count = program.modules.len();
    // Only the instantiations of a generic struct are types; the generic struct is set aside.
    let (generic_structs, structs) = mem::take(&mut program.structs)
        .into_iter()
        .partition(|s| !s.type_params.is_empty());
    let mut s = Sema {
        diags,
        error_count: 0,
        modules: program.modules.clone(),
        module: 0,
        tops: vec![HashMap::new(); count],
        own: vec![HashMap::new(); count],
        dirs: Vec::new(),
        imports: Vec::new(),
        sigs: Vec::new(),
        globals: Vec::new(),
        enums: mem::take(&mut program.enums),
        structs,
        generic_structs,
        enum_eval: Vec::new(),
        struct_eval: Vec::new(),
        enum_declared: Vec::new(),
        struct_declared: Vec::new(),
        type_names: mem::take(&mut program.type_names),
        pointers: mem::take(&mut program.pointers),
        slices: mem::take(&mut program.slices),
        array_exprs: mem::take(&mut program.array_exprs),
        arrays: Vec::new(),
        locals: HashMap::new(),
        scopes: Vec::new(),
        func: String::new(),
        func_id: 0,
        ret: Type::Void,
        live: true,
        recursed: false,
        escapes: false,
        self_call: None,
        loops: Vec::new(),
        defers: Vec::new(),
        deferring: None,
        sizing: Vec::new(),
        unassigned: HashSet::new(),
        untaken: 0,
        const_ctx: None,
        sets: Vec::new(),
        error_names: Vec::new(),
        fail: None,
        cover: None,
        covers: Vec::new(),
        unwrapped: false,
        statement: None,
        produced: Vec::new(),
        fn_sets: Vec::new(),
        pending: Vec::new(),
        files,
        generic_funcs: HashMap::new(),
        struct_fns: Vec::new(),
        generic_fns: Vec::new(),
        struct_insts: HashMap::new(),
        func_insts: HashMap::new(),
        new_funcs: Vec::new(),
        inst_of: HashMap::new(),
        copy_warnings: Vec::new(),
        copy: None,
        bindings: HashMap::new(),
        chain: Vec::new(),
        depth: 0,
        func_ctx: Vec::new(),
        struct_ctx: Vec::new(),
        struct_depth: 0,
        aliases: Vec::new(),
        opaque: Type::Void,
    };
    s.type_names.push(TypeName {
        module: 0,
        path: Vec::new(),
        args: Vec::new(),
    });
    s.opaque = Type::Named(s.type_names.len() - 1);
    s.declare_sets(program);
    s.declare_items(program);
    for a in 0..s.aliases.len() {
        s.alias_type(a, s.aliases[a].name.span);
    }
    s.containment();
    // What can be checked of a generic before it's used, the same for every instantiation, is
    // checked once, first, so the instantiations don't repeat it.
    for f in program.funcs.iter().filter(|f| !f.type_params.is_empty()) {
        s.generic_names(f);
    }
    for g in 0..s.generic_structs.len() {
        s.generic_struct_names(g);
    }
    // Enum values, field defaults and global consts may refer to each other in any order, so each
    // is evaluated on first use.
    for i in 0..s.enums.len() {
        s.enum_values(i, s.enums[i].name.span);
    }
    for i in 0..s.structs.len() {
        s.struct_fills(i, s.structs[i].name.span);
    }
    for i in 0..s.globals.len() {
        s.check_global(i);
    }
    s.produced = vec![Vec::new(); program.funcs.len()];
    s.func_ctx = vec![Ctx::default(); program.funcs.len()];
    for (i, f) in program.funcs.iter_mut().enumerate() {
        if !f.type_params.is_empty() {
            continue;
        }
        s.module = f.module;
        s.func_id = i;
        s.func(f);
    }
    // Checking an instantiation can make more.
    let mut k = 0;
    while k < s.new_funcs.len() {
        let i = program.funcs.len() + k;
        let mut f = s.new_funcs[k].take().expect("each is checked once");
        s.module = f.module;
        s.func_id = i;
        let outside = s.swap_ctx(s.func_ctx[i].clone());
        s.copy = s.inst_of.get(&i).copied();
        s.func(&mut f);
        s.swap_ctx(outside);
        s.copy = None;
        s.new_funcs[k] = Some(f);
        k += 1;
    }
    // The field defaults of the generic struct instantiations that no literal or default value
    // needed.
    for i in 0..s.structs.len() {
        s.struct_fills(i, s.structs[i].name.span);
    }
    s.infer();
    s.settle();
    s.copy_warnings();
    for k in 0..s.imports.len() {
        let import = &s.imports[k];
        if import.used {
            continue;
        }
        let message = match &import.file {
            Some(file) => format!("unused import '{file}'"),
            None => format!("unused import '{}'", import.name.name),
        };
        let span = import.name.span;
        s.warning(span, message);
    }
    program.funcs.extend(
        s.new_funcs
            .drain(..)
            .map(|f| f.expect("put back after checking")),
    );
    program.global_names = s.globals.iter().map(|g| g.c_name.clone()).collect();
    program.error_names = s.error_names;
    program.enums = s.enums;
    program.structs = s.structs;
    program.type_names = s.type_names;
    program.pointers = s.pointers;
    program.slices = s.slices;
    program.array_exprs = s.array_exprs;
    program.arrays = s.arrays;
}

struct Sema<'a> {
    diags: &'a mut Vec<Diagnostic>,
    /// How many errors were reported, counting ones not repeated in `diags`.
    error_count: usize,
    /// Each module's name, as types declared in another module are qualified in messages.
    modules: Vec<String>,
    /// The module whose names are being resolved.
    module: usize,
    /// Each module's top-level scope: its functions, global consts, enums and structs, and the
    /// names its `use`s bind, which share one namespace.
    tops: Vec<HashMap<String, Bound>>,
    /// Each module's own declarations, and whether each is `pub`: what `module::` reaches.
    own: Vec<HashMap<String, (Name, bool)>>,
    /// Each imported directory's file modules, by name.
    dirs: Vec<Vec<(String, usize)>>,
    imports: Vec<ImportUse>,
    /// Each function's signature, indexed like `Program::funcs`.
    sigs: Vec<Sig>,
    globals: Vec<GlobalSlot>,
    enums: Vec<Enum>,
    structs: Vec<Struct>,
    enum_eval: Vec<Eval>,
    /// Whether each struct's field fills are computed.
    struct_eval: Vec<Eval>,
    /// Whether each enum and struct had its own rules checked and its types resolved, which
    /// happens on first use, since an array length may need one before the others. A use
    /// while its types are resolved is a cycle through an array length.
    enum_declared: Vec<Eval>,
    struct_declared: Vec<Eval>,
    type_names: Vec<TypeName>,
    pointers: Vec<Pointer>,
    slices: Vec<Slice>,
    array_exprs: Vec<ArrayExpr>,
    arrays: Vec<Array>,
    locals: HashMap<String, Local>,
    /// Names declared in each open scope, innermost last.
    scopes: Vec<Vec<String>>,
    /// Name, index and return type of the function being checked.
    func: String,
    func_id: usize,
    ret: Type,
    /// Whether control can reach the current point.
    live: bool,
    /// Whether every path to the current point has called the current function.
    recursed: bool,
    /// Whether some path leaves the function without calling itself.
    escapes: bool,
    /// First reachable call of the current function to itself.
    self_call: Option<Span>,
    loops: Vec<Loop>,
    /// The `defer`s and `errdefer`s registered in the open scopes, in order.
    defers: Vec<Defer>,
    /// The deferred code being checked, if any.
    deferring: Option<Deferring>,
    /// The structs whose layout is being computed, so a struct whose size depends on itself is
    /// found.
    sizing: Vec<usize>,
    /// The `undef` variables that may not be assigned yet at the current point. `undef` arrays
    /// are never in it.
    unassigned: HashSet<String>,
    /// Number of branches around the current expression that a constant condition skips. Nothing
    /// inside one is folded, so it raises no constant-expression errors.
    untaken: usize,
    /// What a constant being evaluated outside a function is, for messages: a global const
    /// initializer, an enum value or a field default.
    const_ctx: Option<&'static str>,
    /// Every error set, indexed by `Type::Error`.
    sets: Vec<Set>,
    /// Each error's name, `Set::Variant`, at its code minus 1.
    error_names: Vec<String>,
    /// The error part of the current function's return type.
    fail: Option<Fail>,
    /// The innermost `try` or `catch` whose reach the current expression is in, an index into
    /// `covers`.
    cover: Option<usize>,
    /// For each `try` and `catch` being checked, innermost last: the errors in its reach.
    covers: Vec<Vec<Source>>,
    /// Whether the call being checked is directly under postfix `!`.
    unwrapped: bool,
    /// The expression statement being checked, if it's written as `.len()` or `.ptr()`, which a
    /// struct's own function of that name makes a call.
    statement: Option<Span>,
    /// The errors each function can return, from its `return`s and `try`s.
    produced: Vec<Vec<Source>>,
    /// The codes of the errors each function can return, once inferred.
    fn_sets: Vec<BTreeSet<u16>>,
    /// Checks that need every error set inferred, each with the instantiations it's in and the
    /// function it's in.
    pending: Vec<(Pending, Chain, usize)>,
    files: &'a [diag::Source],
    /// The functions declared in each struct's body, by name: for each struct in `structs` that
    /// isn't an instantiation, and for each generic struct, whose instantiations share them.
    struct_fns: Vec<HashMap<String, Member>>,
    generic_fns: Vec<HashMap<String, Member>>,
    /// The generic structs, by `Name::Generic`. Only their instantiations are in `structs`.
    generic_structs: Vec<Struct>,
    /// Each generic function as written, by its index in `Program::funcs`.
    generic_funcs: HashMap<usize, Func>,
    /// The instantiation of each generic struct and generic function for each list of type
    /// arguments: an index into `structs`, or into the functions.
    struct_insts: HashMap<(usize, Vec<Type>), usize>,
    func_insts: HashMap<(usize, Vec<Type>), usize>,
    /// The instantiations of generic functions, numbered on from the last function in
    /// `Program::funcs`. Each is taken out while its body is checked.
    new_funcs: Vec<Option<Func>>,
    /// The generic function each instantiation is of.
    inst_of: HashMap<usize, usize>,
    /// The warnings in instantiations of generic functions: the generic function, the
    /// instantiation, and the warning. One is reported only if every instantiation has it.
    copy_warnings: Vec<(usize, usize, Diagnostic)>,
    /// The generic function whose instantiation, `func_id`, is being checked.
    copy: Option<usize>,
    /// The types the type parameters stand for, in the declaration whose types are resolved.
    bindings: HashMap<String, Type>,
    /// The instantiations the code being checked is in, outermost first: where each was made,
    /// and the note that names it.
    chain: Chain,
    /// How many function instantiations the code being checked is in.
    depth: usize,
    /// What each function and each struct is checked in. Empty unless it's an instantiation.
    func_ctx: Vec<Ctx>,
    struct_ctx: Vec<Ctx>,
    /// How many generic struct instantiations are being made inside each other.
    struct_depth: usize,
    aliases: Vec<AliasSlot>,
    /// A type that stays unknown, what type parameters stand for in a generic before it's used,
    /// so nothing that depends on them is checked.
    opaque: Type,
}

/// The instantiation that code is checked in: what its type parameters stand for, the
/// instantiations it's in, as `Sema::chain`, and its depth, as `Sema::depth`.
#[derive(Clone, Default)]
struct Ctx {
    bindings: HashMap<String, Type>,
    chain: Chain,
    depth: usize,
}

struct AliasSlot {
    is_pub: bool,
    name: Ident,
    /// The type it names, once `eval` is `Done`.
    ty: Type,
    ty_span: Span,
    eval: Eval,
}

/// An error set.
struct Set {
    /// Its name, or empty for the set of errors a `catch` handles.
    name: String,
    /// The module that declares it; `None` for `Fault` and the sets sema makes.
    module: Option<usize>,
    is_pub: bool,
    /// The variants it declares with `{ }`, and their codes.
    variants: Vec<(String, u16)>,
    /// The sets it combines with `=`, as written.
    members: Vec<(Type, Span)>,
    /// The codes of all its errors. For the set of a `catch`, filled in once every set is
    /// inferred.
    codes: BTreeSet<u16>,
    /// For the set of a `catch`: where its errors come from.
    from: Vec<Source>,
    /// Whether `codes` is computed, for a combined set.
    eval: Eval,
}

/// The error part of a function's return type.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fail {
    Inferred,
    Explicit(usize),
}

/// Errors that a `try` passes on, a `catch` handles, or a `return` returns, and where they
/// come from.
#[derive(Clone)]
struct Source {
    errors: Errors,
    span: Span,
    /// The function called, if the errors come from a call.
    call: Option<String>,
}

#[derive(Clone, Copy)]
enum Errors {
    Code(u16),
    /// Every error of a set.
    Set(usize),
    /// What a function with an inferred set can return.
    Func(usize),
}

enum Pending {
    /// A value of error set `from` used as one of set `to`.
    Fits {
        from: usize,
        to: usize,
        span: Span,
        module: usize,
    },
    /// The arms of a `catch`, or of a `match` on errors of set `set`.
    Arms {
        set: usize,
        arms: Vec<ErrorArm>,
        els: Option<Span>,
        span: Span,
        what: &'static str,
        module: usize,
    },
}

struct ErrorArm {
    span: Span,
    /// Each pattern's codes, where it is, and what it names: an error or a set.
    patterns: Vec<(Vec<u16>, Span, String)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Eval {
    Unchecked,
    InProgress,
    Done,
}

#[derive(Default)]
struct Loop {
    /// How many scopes are open outside the body, whose `defer`s `break` and `continue` don't run.
    depth: usize,
    /// The path at each reachable `break`.
    breaks: Vec<Path>,
    /// The reachable `continue`s joined, if there are any.
    continues: Option<Path>,
}

/// A registered `defer` or `errdefer`.
struct Defer {
    /// How many scopes were open where it's registered, the last of them its block.
    depth: usize,
    err: bool,
    /// The variables declared outside it that it reads, and where.
    reads: Vec<(String, Span)>,
    /// The `undef` variables declared outside it that it assigns on every path.
    assigns: Vec<String>,
}

/// The deferred code being checked.
struct Deferring {
    /// How many scopes and loops were open where it's registered.
    depth: usize,
    loops: usize,
    /// The variables declared outside it that it reads, and where.
    reads: Vec<(String, Span)>,
}

/// What sema tracks along one path through a function.
#[derive(Clone)]
struct Path {
    live: bool,
    recursed: bool,
    unassigned: HashSet<String>,
}

#[derive(Clone, Copy)]
enum Name {
    Func(usize),
    Const(usize),
    Enum(usize),
    Struct(usize),
    /// An error set, by its index in `Sema::sets`.
    Error(usize),
    /// A type alias, by its index in `Sema::aliases`.
    Alias(usize),
    /// A generic struct, by its index in `Sema::generic_structs`.
    Generic(usize),
}

/// A function declared in a struct body.
#[derive(Clone, Copy)]
struct Member {
    /// Its index in `Program::funcs`.
    func: usize,
    is_pub: bool,
    module: usize,
    /// For a method, whether its receiver is `const self`. `None` for an associated function.
    receiver: Option<bool>,
}

/// A name in a module's top-level scope, and the import that binds it, if one does.
#[derive(Clone, Copy)]
struct Bound {
    res: Res,
    import: Option<usize>,
}

/// What a name or path stands for.
#[derive(Clone, Copy)]
enum Res {
    Item(Name),
    Module(usize),
    /// An index into `Sema::dirs`.
    Dir(usize),
    /// Enum `.0`'s variant at index `.1`.
    Variant(usize, usize),
    /// The error with the code, of the set.
    ErrorVariant(usize, u16),
}

/// The module and locals that `Sema::enter` set aside.
struct Outside {
    module: usize,
    locals: Option<(HashMap<String, Local>, HashSet<String>)>,
}

/// A name a `use` binds, for the unused-import warning.
struct ImportUse {
    name: Ident,
    file: Option<String>,
    used: bool,
}

#[derive(Clone)]
struct Sig {
    params: Vec<Type>,
    /// Where the context group starts in `params`, if there is one.
    context: Option<usize>,
    ret: Type,
    is_run: bool,
    module: usize,
    fails: Option<Fail>,
    /// The `!` of an error union return type.
    fail_span: Span,
}

struct GlobalSlot {
    module: usize,
    is_pub: bool,
    name: String,
    c_name: String,
    ty: Type,
    ty_span: Span,
    /// Whether `ty` is resolved and checked, as for `Sema::struct_declared`.
    declared: Eval,
    state: GlobalState,
}

enum GlobalState {
    Unchecked(Expr),
    InProgress,
    /// `None` if the initializer had an error.
    Done(Option<Value>),
}

struct Local {
    ty: Type,
    kind: LocalKind,
    value: Option<Value>,
    used: bool,
    span: Span,
    /// Whether a read before assignment was reported, so later ones aren't.
    reported: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LocalKind {
    Var,
    Const,
    Param,
}

type Typed = Option<(Type, Option<Value>)>;

/// A place's type, and where and why assigning to it is an error, if it is.
struct Place {
    ty: Type,
    readonly: Option<(Span, String)>,
}

impl Sema<'_> {
    fn error(&mut self, span: Span, message: impl Into<String>) {
        self.push(Diagnostic::error(span, message));
    }

    fn warning(&mut self, span: Span, message: impl Into<String>) {
        self.push(Diagnostic::warning(span, message));
    }

    /// Reports `d`. Inside an instantiation, an error gets a note naming each instantiation it's
    /// in, innermost first, and a diagnostic already reported at the same place, from another
    /// instantiation or from checking the generic itself, isn't repeated.
    fn push(&mut self, mut d: Diagnostic) {
        if d.severity == Severity::Error {
            self.error_count += 1;
        }
        if d.severity == Severity::Warning
            && let Some(g) = self.copy
        {
            self.copy_warnings.push((g, self.func_id, d));
            return;
        }
        if !self.chain.is_empty() {
            let repeated = self.diags.iter().any(|e| {
                e.severity == d.severity
                    && e.span.start == d.span.start
                    && e.span.end == d.span.end
                    && e.message == d.message
            });
            if repeated {
                return;
            }
            if d.severity == Severity::Error {
                d.notes.extend(self.chain.iter().rev().cloned());
            }
        }
        self.diags.push(d);
    }

    /// Reports each warning in the instantiations of a generic function that every one of them
    /// has, once. One that only some have depends on the type arguments, so it would be wrong
    /// about the others.
    fn copy_warnings(&mut self) {
        let warnings = mem::take(&mut self.copy_warnings);
        let mut seen: Vec<&Diagnostic> = Vec::new();
        for (g, _, d) in &warnings {
            let same = |e: &Diagnostic| {
                e.span.start == d.span.start && e.span.end == d.span.end && e.message == d.message
            };
            if seen.iter().any(|e| same(e)) {
                continue;
            }
            seen.push(d);
            let everywhere = self
                .inst_of
                .iter()
                .filter(|&(_, h)| h == g)
                .all(|(&k, _)| warnings.iter().any(|(_, other, e)| *other == k && same(e)));
            if everywhere {
                self.diags
                    .push(Diagnostic::warning(d.span, d.message.clone()));
            }
        }
    }

    /// Makes `ctx` the instantiation code is checked in. Returns the one it replaces.
    fn swap_ctx(&mut self, ctx: Ctx) -> Ctx {
        Ctx {
            bindings: mem::replace(&mut self.bindings, ctx.bindings),
            chain: mem::replace(&mut self.chain, ctx.chain),
            depth: mem::replace(&mut self.depth, ctx.depth),
        }
    }

    /// Reports the instantiation at `span` that would go past the depth limit, with a note for
    /// only the innermost instantiation it's in.
    fn depth_error(&mut self, span: Span) {
        let mut d = Diagnostic::error(
            span,
            format!("instantiation depth limit of {DEPTH} exceeded"),
        );
        if let Some(note) = self.chain.last() {
            d.notes.push(note.clone());
        }
        self.diags.push(d);
    }
}
