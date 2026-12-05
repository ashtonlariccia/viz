use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::mem;
use std::ops::{Add, Div, Mul, Sub};

use crate::ast::{
    self, Arm, Array, ArrayExpr, BAD_CAST, BinOp, CatchBody, CatchKind, ConstSlice, DIV_BY_ZERO,
    Enum, ErrorDef, Expr, ExprKind, FieldInit, Func, Ident, Inst, Layout, OUT_OF_BOUNDS, OVERFLOW,
    Pattern, PatternKind, Pointer, Program, Slice, Stmt, StmtKind, Struct, Target, Type, TypeName,
    UnaryOp, Value, c_name, intern,
};
use crate::diag::{self, Diagnostic, Severity, Span};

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
        produced: Vec::new(),
        fn_sets: Vec::new(),
        pending: Vec::new(),
        files,
        generic_funcs: HashMap::new(),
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
    /// The errors each function can return, from its `return`s and `try`s.
    produced: Vec<Vec<Source>>,
    /// The codes of the errors each function can return, once inferred.
    fn_sets: Vec<BTreeSet<u16>>,
    /// Checks that need every error set inferred, each with the instantiations it's in and the
    /// function it's in.
    pending: Vec<(Pending, Chain, usize)>,
    files: &'a [diag::Source],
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

    /// Makes `Fault` and each declared error set, and gives every error its code: `Fault`'s
    /// first, then each set's in load order, then declaration order. Combined sets get their
    /// codes once names resolve, in `set_codes`.
    fn declare_sets(&mut self, program: &Program) {
        let fault = ["OutOfBounds", "DivByZero", "Overflow", "BadCast"];
        self.sets.push(Set {
            name: "Fault".to_string(),
            module: None,
            is_pub: true,
            variants: Vec::new(),
            members: Vec::new(),
            codes: BTreeSet::new(),
            from: Vec::new(),
            eval: Eval::Done,
        });
        for v in fault {
            self.add_error(0, v);
        }
        for e in &program.errors {
            self.type_naming("error set", &e.name);
            let t = self.sets.len();
            let (members, eval) = match &e.def {
                ErrorDef::Variants(_) => (Vec::new(), Eval::Done),
                ErrorDef::Union(members) => (members.clone(), Eval::Unchecked),
            };
            self.sets.push(Set {
                name: e.name.name.clone(),
                module: Some(e.module),
                is_pub: e.is_pub,
                variants: Vec::new(),
                members,
                codes: BTreeSet::new(),
                from: Vec::new(),
                eval,
            });
            let ErrorDef::Variants(variants) = &e.def else {
                continue;
            };
            if variants.is_empty() {
                self.error(
                    e.name.span,
                    format!("error set '{}' has no variants", e.name.name),
                );
            }
            for (k, v) in variants.iter().enumerate() {
                self.type_naming("variant", v);
                if variants[..k].iter().any(|w| w.name == v.name) {
                    self.error(v.span, format!("variant '{}' is already defined", v.name));
                    continue;
                }
                self.add_error(t, &v.name);
            }
        }
    }

    /// Gives set `t`'s new variant `name` the next code.
    fn add_error(&mut self, t: usize, name: &str) {
        self.error_names
            .push(format!("{}::{name}", self.sets[t].name));
        let code = self.error_names.len() as u16;
        self.sets[t].variants.push((name.to_string(), code));
        self.sets[t].codes.insert(code);
    }

    /// Computes the codes of combined set `t`, from the sets it combines. `stack` holds the sets
    /// whose codes are being computed, so a set that includes itself is reported.
    fn set_codes(&mut self, t: usize, stack: &mut Vec<usize>) {
        if self.sets[t].eval != Eval::Unchecked {
            return;
        }
        self.sets[t].eval = Eval::InProgress;
        stack.push(t);
        for (mut ty, span) in self.sets[t].members.clone() {
            self.resolve(&mut ty, span);
            let Type::Error(j) = ty else {
                if !unknown(ty) {
                    let message = format!("'{}' is not an error set", self.type_name(ty));
                    self.error(span, message);
                }
                continue;
            };
            if self.sets[j].eval == Eval::InProgress {
                let start = stack
                    .iter()
                    .position(|&s| s == j)
                    .expect("j is on the stack");
                let path: Vec<&str> = stack[start..]
                    .iter()
                    .chain([&j])
                    .map(|&s| self.sets[s].name.as_str())
                    .collect();
                let message = format!(
                    "error set '{}' includes itself: {}",
                    self.sets[j].name,
                    path.join(" -> ")
                );
                self.error(span, message);
                continue;
            }
            self.set_codes(j, stack);
            let codes = self.sets[j].codes.clone();
            self.sets[t].codes.extend(codes);
        }
        stack.pop();
        self.sets[t].eval = Eval::Done;
    }

    fn declare_items(&mut self, program: &mut Program) {
        let mut items = Vec::new();
        for (i, f) in program.funcs.iter().enumerate() {
            if !self.reserved(&f.name) && !f.name.name.starts_with(|c: char| c.is_ascii_lowercase())
            {
                let message = format!(
                    "function '{}' must start with a lowercase letter",
                    f.name.name
                );
                self.error(f.name.span, message);
            }
            if f.is_run {
                if let Some(p) = f.type_params.first().or(f.params.first().map(|p| &p.name)) {
                    self.error(p.span, "'run' takes no parameters");
                }
                if f.module != 0 {
                    self.error(f.name.span, "'run' must be in the root file");
                }
            }
            items.push((f.name.clone(), Name::Func(i), f.module, f.is_pub));
        }
        let runs: Vec<Span> = program
            .funcs
            .iter()
            .filter(|f| f.is_run && f.module == 0)
            .map(|f| f.name.span)
            .collect();
        if runs.is_empty() {
            self.error(Span { start: 0, end: 0 }, "no 'run' function");
        }
        for &span in runs.iter().skip(1) {
            self.error(span, "more than one 'run' function");
        }
        // Sema owns the global initializers from here on; lowering only needs their values.
        for g in mem::take(&mut program.globals) {
            if !self.reserved(&g.name) && !is_all_caps(&g.name.name) {
                let message = format!("global const '{}' must be all caps", g.name.name);
                self.error(g.name.span, message);
            }
            items.push((
                g.name.clone(),
                Name::Const(self.globals.len()),
                g.module,
                g.is_pub,
            ));
            self.globals.push(GlobalSlot {
                module: g.module,
                is_pub: g.is_pub,
                c_name: c_name(g.module, &g.name.name),
                name: g.name.name,
                ty: g.ty,
                ty_span: g.ty_span,
                declared: Eval::Unchecked,
                state: GlobalState::Unchecked(g.init),
            });
        }
        for a in mem::take(&mut program.aliases) {
            if !self.reserved(&a.name) && !is_all_caps(&a.name.name) {
                let message = format!("global const '{}' must be all caps", a.name.name);
                self.error(a.name.span, message);
            }
            let item = Name::Alias(self.aliases.len());
            items.push((a.name.clone(), item, a.module, a.is_pub));
            self.aliases.push(AliasSlot {
                is_pub: a.is_pub,
                name: a.name,
                ty: a.ty,
                ty_span: a.ty_span,
                eval: Eval::Unchecked,
            });
        }
        for (i, e) in self.enums.iter().enumerate() {
            items.push((e.name.clone(), Name::Enum(i), e.module, e.is_pub));
        }
        for (i, s) in self.structs.iter().enumerate() {
            items.push((s.name.clone(), Name::Struct(i), s.module, s.is_pub));
        }
        for (g, s) in self.generic_structs.iter().enumerate() {
            items.push((s.name.clone(), Name::Generic(g), s.module, s.is_pub));
        }
        // `Fault` is set 0, so a declared set's index is one past its position.
        for (i, e) in program.errors.iter().enumerate() {
            items.push((e.name.clone(), Name::Error(i + 1), e.module, e.is_pub));
        }
        items.sort_by_key(|(name, ..)| name.span.start);
        for (name, item, module, is_pub) in items {
            if name.name == "Fault" {
                self.error(name.span, "'Fault' is reserved");
                continue;
            }
            match self.tops[module].entry(name.name.clone()) {
                Entry::Occupied(e) => {
                    let message = format!("'{}' is already defined", e.key());
                    self.error(name.span, message);
                }
                Entry::Vacant(e) => {
                    e.insert(Bound {
                        res: Res::Item(item),
                        import: None,
                    });
                    self.own[module].insert(name.name, (item, is_pub));
                }
            }
        }
        for import in mem::take(&mut program.imports) {
            self.import(import);
        }
        for t in 0..self.sets.len() {
            self.set_codes(t, &mut Vec::new());
        }
        // Type names resolve once every name is known. An array length may use any constant,
        // so everything a constant needs is resolved on first use, in any order from here.
        self.enum_eval = vec![Eval::Unchecked; self.enums.len()];
        self.struct_eval = vec![Eval::Unchecked; self.structs.len()];
        self.enum_declared = vec![Eval::Unchecked; self.enums.len()];
        self.struct_declared = vec![Eval::Unchecked; self.structs.len()];
        self.struct_ctx = vec![Ctx::default(); self.structs.len()];
        for i in 0..self.enums.len() {
            self.declare_enum(i);
        }
        for i in 0..self.structs.len() {
            self.declare_struct(i);
        }
        for i in 0..self.globals.len() {
            self.global_type(i);
        }
        for (i, f) in program.funcs.iter_mut().enumerate() {
            if f.type_params.is_empty() {
                let sig = self.signature(f);
                if f.is_run && !matches!(sig.ret, Type::U8 | Type::Void) {
                    self.error(f.ret_span, "'run' must return u8 or void");
                }
                self.sigs.push(sig);
                continue;
            }
            // A generic function's signature is each instantiation's.
            self.generic_funcs.insert(i, f.clone());
            self.sigs.push(Sig {
                params: Vec::new(),
                context: None,
                ret: Type::Void,
                is_run: f.is_run,
                module: f.module,
                fails: None,
                fail_span: f.ret_span,
            });
        }
        self.public_types(program);
    }

    /// Resolves the types in function `f`'s signature.
    fn signature(&mut self, f: &mut Func) -> Sig {
        for p in &mut f.params {
            self.resolve(&mut p.ty, p.ty_span);
        }
        self.resolve(&mut f.ret, f.ret_span);
        let (fails, fail_span) = match &mut f.fails {
            None => (None, f.ret_span),
            Some(fails) => {
                if let Type::Error(_) = f.ret {
                    let message = "an error union's value cannot be an error set";
                    self.error(f.ret_span, message);
                }
                let fail = if fails.sets.is_empty() {
                    Fail::Inferred
                } else {
                    Fail::Explicit(self.explicit_set(&mut fails.sets))
                };
                (Some(fail), fails.span)
            }
        };
        Sig {
            params: f.params.iter().map(|p| p.ty).collect(),
            context: f.context,
            ret: f.ret,
            is_run: f.is_run,
            module: f.module,
            fails,
            fail_span,
        }
    }

    /// The set an explicit error union return type names: `E`, or `A | B`, made into one set.
    fn explicit_set(&mut self, sets: &mut [(Type, Span)]) -> usize {
        let mut found = Vec::new();
        for (ty, span) in sets.iter_mut() {
            self.resolve(ty, *span);
            match *ty {
                Type::Error(t) => found.push(t),
                ty if unknown(ty) => {}
                ty => {
                    let message = format!("'{}' is not an error set", self.type_name(ty));
                    self.error(*span, message);
                }
            }
        }
        if let [t] = found[..] {
            return t;
        }
        let names: Vec<String> = found
            .iter()
            .map(|&t| self.type_name(Type::Error(t)))
            .collect();
        let codes = found
            .iter()
            .flat_map(|&t| self.sets[t].codes.clone())
            .collect();
        self.sets.push(Set {
            name: names.join(" | "),
            module: None,
            is_pub: true,
            variants: Vec::new(),
            members: Vec::new(),
            codes,
            from: Vec::new(),
            eval: Eval::Done,
        });
        self.sets.len() - 1
    }

    /// Binds the name of an import in its module's scope.
    fn import(&mut self, import: ast::Import) {
        let res = match import.target {
            Target::Module(m) => Res::Module(m),
            Target::Dir(files) => {
                self.dirs.push(files);
                Res::Dir(self.dirs.len() - 1)
            }
            Target::Item(m, item) => {
                let Some(&(name, is_pub)) = self.own[m].get(&item.name) else {
                    let message =
                        format!("module '{}' has no item '{}'", self.modules[m], item.name);
                    self.error(item.span, message);
                    return;
                };
                if !is_pub {
                    self.error(item.span, format!("'{}' is private", item.name));
                }
                if import.name.name != item.name {
                    self.alias_naming(name, &import.name);
                }
                Res::Item(name)
            }
        };
        let k = self.imports.len();
        self.imports.push(ImportUse {
            name: import.name.clone(),
            file: import.file,
            used: false,
        });
        match self.tops[import.module].entry(import.name.name.clone()) {
            Entry::Occupied(e) => {
                let message = if e.get().import.is_some() {
                    format!("'{}' is already imported", e.key())
                } else {
                    format!("'{}' is already defined", e.key())
                };
                self.error(import.name.span, message);
                self.imports[k].used = true;
            }
            Entry::Vacant(e) => {
                e.insert(Bound {
                    res,
                    import: Some(k),
                });
            }
        }
    }

    /// Checks that `alias`, a new name for `item`, follows the naming rule of what it names.
    fn alias_naming(&mut self, item: Name, alias: &Ident) {
        match item {
            Name::Func(_) if !alias.name.starts_with(|c: char| c.is_ascii_lowercase()) => {
                let message = format!(
                    "function '{}' must start with a lowercase letter",
                    alias.name
                );
                self.error(alias.span, message);
            }
            Name::Const(_) | Name::Alias(_) if !is_all_caps(&alias.name) => {
                let message = format!("global const '{}' must be all caps", alias.name);
                self.error(alias.span, message);
            }
            Name::Enum(_) => self.type_naming("enum", alias),
            Name::Struct(_) | Name::Generic(_) => self.type_naming("struct", alias),
            Name::Error(_) => self.type_naming("error set", alias),
            _ => {}
        }
    }

    /// Reports a `pub` function, struct field or global const whose type uses a private type,
    /// which importers couldn't name.
    fn public_types(&mut self, program: &Program) {
        let mut found = Vec::new();
        // A generic's types are checked in each instantiation, except that an instantiation's
        // type arguments come from where it's used, so they may be private there.
        for f in program
            .funcs
            .iter()
            .filter(|f| f.is_pub && f.type_params.is_empty())
        {
            let types = f.params.iter().map(|p| (p.ty, p.ty_span));
            let sets = f.fails.iter().flat_map(|fails| fails.sets.iter().copied());
            for (ty, span) in types.chain([(f.ret, f.ret_span)]).chain(sets) {
                if let Some(t) = self.private_type(ty) {
                    let message =
                        format!("public function '{}' uses private type '{t}'", f.name.name);
                    found.push((span, message));
                }
            }
        }
        for s in self.structs.iter().filter(|s| s.is_pub && s.inst.is_none()) {
            for field in &s.fields {
                if let Some(t) = self.private_type(field.ty) {
                    let message = format!(
                        "field '{}' of public struct '{}' has private type '{t}'",
                        field.name.name, s.name.name
                    );
                    found.push((field.ty_span, message));
                }
            }
        }
        for g in self.globals.iter().filter(|g| g.is_pub) {
            if let Some(t) = self.private_type(g.ty) {
                let message = format!("public const '{}' has private type '{t}'", g.name);
                found.push((g.ty_span, message));
            }
        }
        for a in 0..self.aliases.len() {
            if !self.aliases[a].is_pub {
                continue;
            }
            let span = self.aliases[a].ty_span;
            if let Some(ty) = self.alias_type(a, span)
                && let Some(t) = self.private_type(ty)
            {
                let message = format!(
                    "public const '{}' names private type '{t}'",
                    self.aliases[a].name.name
                );
                found.push((span, message));
            }
        }
        for (span, message) in found {
            self.error(span, message);
        }
    }

    /// The name of a private enum or struct that `ty` is or is built from.
    fn private_type(&self, ty: Type) -> Option<String> {
        match ty {
            Type::Enum(i) => (!self.enums[i].is_pub).then(|| self.enums[i].name.name.clone()),
            Type::Struct(i) if !self.structs[i].is_pub => Some(self.structs[i].name.name.clone()),
            Type::Struct(i) => self.structs[i]
                .inst
                .as_ref()
                .and_then(|inst| inst.args.iter().find_map(|&t| self.private_type(t))),
            Type::Ptr(k) => self.private_type(self.pointers[k].to),
            Type::Array(k) => self.private_type(self.arrays[k].elem),
            Type::Slice(k) => self.private_type(self.slices[k].elem),
            Type::Error(t) => (!self.sets[t].is_pub).then(|| self.sets[t].name.clone()),
            _ => None,
        }
    }

    /// The binding of `name` in module `module`'s top-level scope. Marks the import that binds
    /// it, if one does, as used.
    fn top(&mut self, module: usize, name: &str) -> Option<Res> {
        // `Fault` is predeclared everywhere, and no item may take its name.
        if name == "Fault" {
            return Some(Res::Item(Name::Error(0)));
        }
        let bound = *self.tops[module].get(name)?;
        if let Some(k) = bound.import {
            self.imports[k].used = true;
        }
        Some(bound.res)
    }

    /// Resolves the path `a::b::...`, two or more names, in module `module`, or reports why it
    /// names nothing.
    fn lookup(&mut self, module: usize, path: &[Ident]) -> Option<Res> {
        let first = &path[0];
        let Some(mut res) = self.top(module, &first.name) else {
            self.error(first.span, format!("unknown name '{}'", first.name));
            return None;
        };
        for (k, name) in path.iter().enumerate().skip(1) {
            let prefix = path_text(&path[..k]);
            res = match res {
                Res::Module(m) => match self.own[m].get(&name.name) {
                    Some(&(item, true)) => Res::Item(item),
                    Some(_) => {
                        self.error(name.span, format!("'{}' is private", name.name));
                        return None;
                    }
                    None => {
                        let message = format!("module '{prefix}' has no item '{}'", name.name);
                        self.error(name.span, message);
                        return None;
                    }
                },
                Res::Dir(d) => match self.dirs[d].iter().find(|(n, _)| *n == name.name) {
                    Some(&(_, m)) => Res::Module(m),
                    None => {
                        let message = format!("directory '{prefix}' has no module '{}'", name.name);
                        self.error(name.span, message);
                        return None;
                    }
                },
                Res::Item(Name::Enum(i)) if k == path.len() - 1 => {
                    let e = &self.enums[i];
                    let Some(v) = e.variants.iter().position(|v| v.name.name == name.name) else {
                        let message = format!(
                            "enum '{}' has no variant '{}'",
                            self.type_name(Type::Enum(i)),
                            name.name
                        );
                        self.error(name.span, message);
                        return None;
                    };
                    Res::Variant(i, v)
                }
                Res::Item(Name::Error(t)) if k == path.len() - 1 => {
                    let set = &self.sets[t];
                    if let Some(&(_, code)) = set.variants.iter().find(|(v, _)| *v == name.name) {
                        Res::ErrorVariant(t, code)
                    } else {
                        let message = if set.members.is_empty() {
                            format!("error set '{prefix}' has no variant '{}'", name.name)
                        } else {
                            format!(
                                "error set '{prefix}' combines other sets; write '{}' with the set that declares it",
                                name.name
                            )
                        };
                        self.error(name.span, message);
                        return None;
                    }
                }
                _ => {
                    let message = format!("'{prefix}' is not a module, enum or error set");
                    self.error(path_span(&path[..k]), message);
                    return None;
                }
            };
        }
        Some(res)
    }

    /// Makes `module` the one names resolve in, with no locals if it's another module, to
    /// evaluate something declared there. Returns what `leave` restores.
    fn enter(&mut self, module: usize) -> Outside {
        let locals = (module != self.module)
            .then(|| (mem::take(&mut self.locals), mem::take(&mut self.unassigned)));
        Outside {
            module: mem::replace(&mut self.module, module),
            locals,
        }
    }

    fn leave(&mut self, outside: Outside) {
        self.module = outside.module;
        if let Some((locals, unassigned)) = outside.locals {
            self.locals = locals;
            self.unassigned = unassigned;
        }
    }

    /// Resolves global const `i`'s type and checks it, once.
    fn global_type(&mut self, i: usize) {
        if self.globals[i].declared != Eval::Unchecked {
            return;
        }
        self.globals[i].declared = Eval::InProgress;
        let outer = self.swap_ctx(Ctx::default());
        let (mut ty, span) = (self.globals[i].ty, self.globals[i].ty_span);
        if ty == Type::Infer {
            // The type comes from the initializer, so it's checked now.
            self.check_global(i);
            ty = self.globals[i].ty;
        } else {
            let shape = match &self.globals[i].state {
                GlobalState::Unchecked(init) => literal_len(Some(init)),
                _ => literal_len(None),
            };
            ty = self.counted(ty, shape, span);
            self.resolve(&mut ty, span);
        }
        self.globals[i].ty = ty;
        self.globals[i].declared = Eval::Done;
        if ty == Type::Void {
            self.error(span, "global const cannot have type void");
        }
        if let Type::Ptr(_) = ty {
            self.error(span, "global const cannot have a pointer type");
        }
        self.swap_ctx(outer);
    }

    /// Evaluates an array type's length, a constant `usize` of at least 1.
    fn array_len(&mut self, len: &mut Expr) -> Option<u64> {
        let saved = (
            mem::take(&mut self.untaken),
            self.const_ctx.replace("array length"),
        );
        self.check(len, Type::Usize);
        (self.untaken, self.const_ctx) = saved;
        let n = len.value.as_ref()?.int();
        if n == 0 {
            self.error(len.span, "array length must be at least 1");
            return None;
        }
        Some(n as u64)
    }

    /// Turns the type names in a written type into the enums and structs they name, and array
    /// types into `Type::Array`s, evaluating their lengths. Pointer and slice types are looked
    /// up again with their resolved parts. An unknown name is reported and stays `Named`, and an
    /// array type whose length has an error stays `ArrayExpr`; later checks skip both. A type
    /// parameter becomes the type it's bound to, an alias the type it names, and a generic struct
    /// with its type arguments that instantiation.
    fn resolve(&mut self, ty: &mut Type, span: Span) {
        match *ty {
            Type::Infer => return,
            Type::Meta => {
                let message = "'type' is only allowed for type parameters and type aliases";
                self.error(span, message);
                *ty = self.opaque;
                return;
            }
            Type::Ptr(k) => {
                let Pointer { mut to, is_const } = self.pointers[k];
                self.resolve(&mut to, span);
                *ty = Type::Ptr(intern(&mut self.pointers, Pointer { to, is_const }));
                return;
            }
            Type::Slice(k) => {
                let Slice { mut elem, is_const } = self.slices[k];
                self.resolve(&mut elem, span);
                *ty = Type::Slice(intern(&mut self.slices, Slice { elem, is_const }));
                return;
            }
            Type::ArrayExpr(id) => {
                // In a generic, the element type depends on the type arguments, so it's resolved
                // again for each instantiation.
                let generic = !self.bindings.is_empty();
                if self.array_exprs[id].len.is_none() {
                    let message = "'_' is only allowed as the length of an annotation with an array literal initializer";
                    self.error(span, message);
                    *ty = self.opaque;
                    return;
                }
                if !generic && let Some(resolved) = self.array_exprs[id].resolved {
                    if let Some(t) = resolved {
                        *ty = t;
                    }
                    return;
                }
                // A use of the type while its length is evaluated is a cycle, which the global
                // const it goes through reports.
                if !generic {
                    self.array_exprs[id].resolved = Some(None);
                }
                let mut elem = self.array_exprs[id].elem;
                self.resolve(&mut elem, self.array_exprs[id].elem_span);
                let placeholder = Some(Expr::new(ExprKind::Int(0), span));
                let mut len = mem::replace(&mut self.array_exprs[id].len, placeholder);
                let outside = self.enter(self.array_exprs[id].module);
                let n = self.array_len(len.as_mut().expect("'_' is reported above"));
                self.leave(outside);
                self.array_exprs[id].len = len;
                if let Some(len) = n
                    && !unknown(elem)
                {
                    let t = Type::Array(intern(&mut self.arrays, Array { elem, len }));
                    if !generic {
                        self.array_exprs[id].resolved = Some(Some(t));
                    }
                    *ty = t;
                }
                return;
            }
            _ => {}
        }
        let Type::Named(id) = *ty else {
            return;
        };
        // What stands for an unknown type stays unknown.
        if *ty == self.opaque {
            return;
        }
        let TypeName { module, path, args } = &self.type_names[id];
        let (module, path, args) = (*module, path.clone(), args.clone());
        let name = path_text(&path);
        if path.len() == 1
            && let Some(&t) = self.bindings.get(&name)
        {
            if args.is_empty() {
                *ty = t;
            } else {
                let message = format!("type parameter '{name}' takes no type arguments");
                self.error(span, message);
            }
            return;
        }
        let found = if path.len() == 1 {
            self.top(module, &name)
        } else {
            let Some(res) = self.lookup(module, &path) else {
                return;
            };
            Some(res)
        };
        let message = match found {
            Some(Res::Item(Name::Generic(g))) => {
                let want = self.generic_structs[g].type_params.len();
                if args.len() != want {
                    let plural = if want == 1 { "" } else { "s" };
                    format!(
                        "'{name}' takes {want} type argument{plural}, found {}",
                        args.len()
                    )
                } else {
                    let mut types = Vec::new();
                    for (mut t, at) in args {
                        self.resolve(&mut t, at);
                        if !self.type_arg(t, at) {
                            return;
                        }
                        types.push(t);
                    }
                    if let Some(k) = self.struct_instance(g, types, span) {
                        *ty = Type::Struct(k);
                    }
                    return;
                }
            }
            Some(Res::Item(Name::Enum(_) | Name::Struct(_) | Name::Error(_) | Name::Alias(_)))
                if !args.is_empty() =>
            {
                format!("'{name}' takes no type arguments")
            }
            Some(Res::Item(Name::Enum(i))) => {
                *ty = Type::Enum(i);
                return;
            }
            Some(Res::Item(Name::Struct(i))) => {
                *ty = Type::Struct(i);
                return;
            }
            Some(Res::Item(Name::Error(t))) => {
                *ty = Type::Error(t);
                return;
            }
            Some(Res::Item(Name::Alias(a))) => {
                if let Some(t) = self.alias_type(a, span) {
                    *ty = t;
                }
                return;
            }
            Some(_) => format!("'{name}' is not a type"),
            None => format!("unknown type '{name}'"),
        };
        self.error(span, message);
    }

    /// Whether resolved type `ty`, at `span`, can be a type argument. An unknown type was already
    /// reported.
    fn type_arg(&mut self, ty: Type, span: Span) -> bool {
        if ty == Type::Void {
            self.error(span, "void cannot be a type argument");
        }
        ty != Type::Void && !unknown(ty)
    }

    /// The type alias `a` names, resolved on first use. A use while it's resolved is a cycle,
    /// reported at `span`. `None` if it has an error.
    fn alias_type(&mut self, a: usize, span: Span) -> Option<Type> {
        match self.aliases[a].eval {
            Eval::Done => {
                let ty = self.aliases[a].ty;
                return (!unknown(ty)).then_some(ty);
            }
            Eval::InProgress => {
                let message = format!(
                    "type alias '{}' depends on itself",
                    self.aliases[a].name.name
                );
                self.error(span, message);
                return None;
            }
            Eval::Unchecked => {}
        }
        self.aliases[a].eval = Eval::InProgress;
        let outside = self.swap_ctx(Ctx::default());
        let (mut ty, at) = (self.aliases[a].ty, self.aliases[a].ty_span);
        self.resolve(&mut ty, at);
        if ty == Type::Void {
            self.error(at, "a type alias cannot name void");
            ty = self.opaque;
        }
        self.swap_ctx(outside);
        self.aliases[a].ty = ty;
        self.aliases[a].eval = Eval::Done;
        (!unknown(ty)).then_some(ty)
    }

    /// The instantiation of generic struct `g` with the type arguments `args`, written at
    /// `span`, made and declared the first time. `None` past the depth limit.
    fn struct_instance(&mut self, g: usize, args: Vec<Type>, span: Span) -> Option<usize> {
        let key = (g, args);
        if let Some(&k) = self.struct_insts.get(&key) {
            return Some(k);
        }
        if self.struct_depth == DEPTH {
            self.depth_error(span);
            return None;
        }
        let (_, args) = key.clone();
        let template = &self.generic_structs[g];
        let bindings = template
            .type_params
            .iter()
            .map(|p| p.name.clone())
            .zip(args.iter().copied())
            .collect();
        let shown: Vec<String> = args.iter().map(|&t| self.type_text(t, false)).collect();
        let k = self.structs.len();
        let s = Struct {
            module: template.module,
            is_pub: template.is_pub,
            name: template.name.clone(),
            type_params: Vec::new(),
            fields: template.fields.clone(),
            inst: Some(Inst {
                index: k,
                args,
                name: format!("{}({})", template.name.name, shown.join(", ")),
            }),
        };
        self.structs.push(s);
        self.struct_insts.insert(key, k);
        self.struct_eval.push(Eval::Unchecked);
        self.struct_declared.push(Eval::Unchecked);
        let note = format!(
            "in {} used at {}",
            self.type_name(Type::Struct(k)),
            diag::location(self.files, span)
        );
        let mut chain = self.chain.clone();
        chain.push((span, note));
        self.struct_ctx.push(Ctx {
            bindings,
            chain,
            depth: self.depth,
        });
        self.struct_depth += 1;
        self.declare_struct(k);
        let outside = self.swap_ctx(self.struct_ctx[k].clone());
        let mut state = vec![Eval::Unchecked; self.structs.len()];
        self.visit(k, &mut state, &mut Vec::new());
        self.swap_ctx(outside);
        // Code that uses it reads its fills, which every other struct has from the start.
        self.struct_fills(k, span);
        self.struct_depth -= 1;
        Some(k)
    }

    /// The type that call argument `e`, for a type parameter, names, resolved and checked. `None`
    /// after an error.
    fn type_arg_expr(&mut self, e: &Expr) -> Option<Type> {
        let mut ty = self.written_type(e)?;
        self.resolve(&mut ty, e.span);
        self.type_arg(ty, e.span).then_some(ty)
    }

    /// Reads expression `e`, a type argument, as the type it's written as. A name, path or call
    /// is a type name, `*e` a pointer type, `[e]` a slice type and `[e, n]` an array type.
    fn written_type(&mut self, e: &Expr) -> Option<Type> {
        let span = e.span;
        let ty = match &e.kind {
            ExprKind::Type(ty) => *ty,
            ExprKind::Name(name) if self.locals.contains_key(name) => {
                self.error(span, format!("expected a type, found variable '{name}'"));
                return None;
            }
            ExprKind::Name(name) => {
                let path = vec![Ident {
                    name: name.clone(),
                    span,
                }];
                self.written_name(path, Vec::new())
            }
            ExprKind::Path(path) => self.written_name(path.clone(), Vec::new()),
            ExprKind::Call { path, args, .. } => {
                let mut types = Vec::new();
                for a in args {
                    types.push((self.written_type(a)?, a.span));
                }
                self.written_name(path.clone(), types)
            }
            ExprKind::Deref { operand } => {
                let to = self.written_type(operand)?;
                if to == Type::Void {
                    self.error(operand.span, "cannot point to void");
                    return None;
                }
                let is_const = false;
                Type::Ptr(intern(&mut self.pointers, Pointer { to, is_const }))
            }
            ExprKind::ArrayLit(elems) if elems.len() <= 2 => {
                let elem = self.written_type(&elems[0])?;
                if elem == Type::Void {
                    self.error(elems[0].span, "element type cannot be void");
                    return None;
                }
                match elems.get(1) {
                    None => {
                        let is_const = false;
                        Type::Slice(intern(&mut self.slices, Slice { elem, is_const }))
                    }
                    Some(len) => {
                        self.array_exprs.push(ArrayExpr {
                            module: self.module,
                            elem,
                            elem_span: elems[0].span,
                            len: Some(len.clone()),
                            resolved: None,
                        });
                        Type::ArrayExpr(self.array_exprs.len() - 1)
                    }
                }
            }
            ExprKind::Unary {
                op: UnaryOp::Not, ..
            } => {
                self.error(span, "an error union cannot be a type argument");
                return None;
            }
            _ => {
                self.error(span, "expected a type, found a value");
                return None;
            }
        };
        Some(ty)
    }

    /// The `Type::Named` for type name `path` with type arguments `args`, written in the module
    /// being checked.
    fn written_name(&mut self, path: Vec<Ident>, args: Vec<(Type, Span)>) -> Type {
        let module = self.module;
        self.type_names.push(TypeName { module, path, args });
        Type::Named(self.type_names.len() - 1)
    }

    /// The instantiation of generic function `i` with the type arguments `args`, called at
    /// `span`: its index among the functions. The first time, it's made, its signature is
    /// resolved, and its body is queued to be checked. `None` past the depth limit.
    fn instance(&mut self, i: usize, args: Vec<Type>, span: Span) -> Option<usize> {
        let key = (i, args);
        if let Some(&k) = self.func_insts.get(&key) {
            return Some(k);
        }
        if self.depth == DEPTH {
            self.depth_error(span);
            return None;
        }
        let (_, args) = key.clone();
        let mut f = self.generic_funcs[&i].clone();
        let shown: Vec<String> = args.iter().map(|&t| self.type_name(t)).collect();
        let rest = if f.params.is_empty() { "" } else { ", ..." };
        let note = format!(
            "in {}({}{rest}) called at {}",
            f.name.name,
            shown.join(", "),
            diag::location(self.files, span)
        );
        let mut chain = self.chain.clone();
        chain.push((span, note));
        let ctx = Ctx {
            bindings: f
                .type_params
                .iter()
                .map(|p| p.name.clone())
                .zip(args)
                .collect(),
            chain,
            depth: self.depth + 1,
        };
        let k = self.sigs.len();
        f.type_params.clear();
        f.inst = Some(k);
        self.func_insts.insert(key, k);
        self.inst_of.insert(k, i);
        let outside = self.swap_ctx(ctx.clone());
        let sig = self.signature(&mut f);
        self.swap_ctx(outside);
        self.sigs.push(sig);
        self.produced.push(Vec::new());
        self.func_ctx.push(ctx);
        self.new_funcs.push(Some(f));
        Some(k)
    }

    /// Checks type parameters' names: `T` or `Key`, each declared once, and not a top-level name.
    fn type_params(&mut self, params: &[Ident]) {
        for (k, p) in params.iter().enumerate() {
            if self.reserved(p) {
                continue;
            }
            let b = p.name.as_bytes();
            if !b[0].is_ascii_uppercase() || !b.iter().all(u8::is_ascii_alphanumeric) {
                let message = format!("type parameter '{}' must match [A-Z][A-Za-z0-9]*", p.name);
                self.error(p.span, message);
            }
            if params[..k].iter().any(|q| q.name == p.name)
                || self.top(self.module, &p.name).is_some()
            {
                self.error(p.span, format!("'{}' is already defined", p.name));
            }
        }
    }

    /// Bindings that make each of `params` stand for a type that stays unknown.
    fn opaque_bindings(&self, params: &[Ident]) -> Ctx {
        Ctx {
            bindings: params
                .iter()
                .map(|p| (p.name.clone(), self.opaque))
                .collect(),
            ..Ctx::default()
        }
    }

    /// Checks what generic function `f` is the same for every type argument: its names, the
    /// shadowing ban and naming rules, and for a `pub` one, that its signature names no private
    /// type. The rest is checked in each instantiation.
    fn generic_names(&mut self, f: &Func) {
        self.module = f.module;
        self.type_params(&f.type_params);
        let outside = self.swap_ctx(self.opaque_bindings(&f.type_params));
        let mut scopes = vec![Vec::new()];
        let mut signature = Vec::new();
        for p in &f.params {
            signature.push((self.names_type(p.ty, p.ty_span), p.ty_span));
            self.names_declare(&p.name, "parameter", &mut scopes);
        }
        signature.push((self.names_type(f.ret, f.ret_span), f.ret_span));
        for &(ty, span) in f.fails.iter().flat_map(|fails| &fails.sets) {
            signature.push((self.names_type(ty, span), span));
        }
        for (ty, span) in signature.into_iter().filter(|_| f.is_pub) {
            if let Some(t) = self.private_type(ty) {
                let message = format!("public function '{}' uses private type '{t}'", f.name.name);
                self.error(span, message);
            }
        }
        self.names_stmts(&f.body, &mut scopes);
        self.swap_ctx(outside);
    }

    /// The same for generic struct `g`.
    fn generic_struct_names(&mut self, g: usize) {
        let s = self.generic_structs[g].clone();
        self.module = s.module;
        self.type_naming("struct", &s.name);
        self.type_params(&s.type_params);
        let outside = self.swap_ctx(self.opaque_bindings(&s.type_params));
        for (k, field) in s.fields.iter().enumerate() {
            let name = &field.name;
            if !self.reserved(name) && !name.name.starts_with(|c: char| c.is_ascii_lowercase()) {
                let message = format!("field '{}' must start with a lowercase letter", name.name);
                self.error(name.span, message);
            }
            if s.fields[..k].iter().any(|f| f.name.name == name.name) {
                self.error(
                    name.span,
                    format!("field '{}' is already defined", name.name),
                );
            }
            let ty = self.names_type(field.ty, field.ty_span);
            if s.is_pub
                && let Some(t) = self.private_type(ty)
            {
                let message = format!(
                    "field '{}' of public struct '{}' has private type '{t}'",
                    name.name, s.name.name
                );
                self.error(field.ty_span, message);
            }
            if let Some(default) = &field.default {
                self.names_expr(default, &mut Vec::new());
            }
        }
        self.swap_ctx(outside);
    }

    /// Reports the unknown names in written type `ty`, and returns it resolved, with type
    /// parameters unknown.
    fn names_type(&mut self, mut ty: Type, span: Span) -> Type {
        self.resolve(&mut ty, span);
        ty
    }

    /// Declares local `name` in the innermost of `scopes`, as `declare_local` would.
    fn names_declare(&mut self, name: &Ident, what: &str, scopes: &mut [Vec<String>]) {
        if !self.reserved(name) && !name.name.starts_with(|c: char| c.is_ascii_lowercase()) {
            let message = format!("{what} '{}' must start with a lowercase letter", name.name);
            self.error(name.span, message);
        }
        let known = scopes.iter().flatten().any(|n| *n == name.name);
        if known || self.tops[self.module].contains_key(&name.name) {
            self.error(name.span, format!("'{}' is already defined", name.name));
            return;
        }
        scopes
            .last_mut()
            .expect("a scope is open")
            .push(name.name.clone());
    }

    fn names_stmts(&mut self, stmts: &[Stmt], scopes: &mut Vec<Vec<String>>) {
        scopes.push(Vec::new());
        for stmt in stmts {
            self.names_stmt(stmt, scopes);
        }
        scopes.pop();
    }

    fn names_stmt(&mut self, stmt: &Stmt, scopes: &mut Vec<Vec<String>>) {
        match &stmt.kind {
            StmtKind::Local {
                name,
                ty,
                ty_span,
                init,
                ..
            } => {
                let ty = self.counted(*ty, literal_len(init.as_ref()), *ty_span);
                self.names_type(ty, *ty_span);
                if let Some(init) = init {
                    self.names_expr(init, scopes);
                }
                self.names_declare(name, "variable", scopes);
            }
            StmtKind::Assign { target, value, .. } => {
                self.names_expr(target, scopes);
                self.names_expr(value, scopes);
            }
            StmtKind::Return(value) => {
                if let Some(v) = value {
                    self.names_expr(v, scopes);
                }
            }
            StmtKind::If { branches, els } => {
                for (cond, body) in branches {
                    self.names_expr(cond, scopes);
                    self.names_stmts(body, scopes);
                }
                if let Some(els) = els {
                    self.names_stmts(els, scopes);
                }
            }
            StmtKind::While { cond, step, body } => {
                self.names_expr(cond, scopes);
                for s in step {
                    self.names_stmt(s, scopes);
                }
                self.names_stmts(body, scopes);
            }
            StmtKind::Match { scrutinee, arms } => {
                self.names_expr(scrutinee, scopes);
                for arm in arms {
                    self.names_patterns(&arm.patterns, scopes);
                    self.names_stmts(&arm.body, scopes);
                }
            }
            StmtKind::Break | StmtKind::Continue => {}
            StmtKind::Expr(e) => self.names_expr(e, scopes),
            StmtKind::Defer { body, .. } => self.names_stmts(body, scopes),
        }
    }

    fn names_patterns(&mut self, patterns: &[Pattern], scopes: &mut Vec<Vec<String>>) {
        for p in patterns {
            match &p.kind {
                PatternKind::Value(e) => self.names_expr(e, scopes),
                PatternKind::Range { lo, hi, .. } => {
                    self.names_expr(lo, scopes);
                    self.names_expr(hi, scopes);
                }
            }
        }
    }

    /// Reports the unknown names in `e`, with the messages checking it would give.
    fn names_expr(&mut self, e: &Expr, scopes: &mut Vec<Vec<String>>) {
        let local = |name: &str, scopes: &[Vec<String>]| scopes.iter().flatten().any(|n| n == name);
        match &e.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Char(_)
            | ExprKind::Str(_)
            | ExprKind::Bool(_)
            | ExprKind::Global(_) => {}
            ExprKind::Name(name) => {
                if !local(name, scopes)
                    && !self.bindings.contains_key(name)
                    && self.top(self.module, name).is_none()
                {
                    self.error(e.span, format!("unknown name '{name}'"));
                }
            }
            ExprKind::Path(path) => {
                self.lookup(self.module, path);
            }
            ExprKind::Type(ty) => {
                self.names_type(*ty, e.span);
            }
            ExprKind::Call { path, args, .. } => {
                if path.len() > 1 {
                    self.lookup(self.module, path);
                } else if !local(&path[0].name, scopes)
                    && self.top(self.module, &path[0].name).is_none()
                {
                    let message = format!("unknown function '{}'", path[0].name);
                    self.error(path_span(path), message);
                }
                for a in args {
                    self.names_expr(a, scopes);
                }
            }
            ExprKind::Builtin { args, .. } | ExprKind::ArrayLit(args) => {
                for a in args {
                    self.names_expr(a, scopes);
                }
            }
            ExprKind::Unary { operand, .. }
            | ExprKind::Deref { operand }
            | ExprKind::Addr { operand }
            | ExprKind::ArrayFill(operand)
            | ExprKind::Field { base: operand, .. }
            | ExprKind::Len { base: operand }
            | ExprKind::Ptr { base: operand }
            | ExprKind::Try { operand }
            | ExprKind::Unwrap { operand } => self.names_expr(operand, scopes),
            ExprKind::Cast {
                operand,
                ty,
                ty_span,
                ..
            } => {
                self.names_expr(operand, scopes);
                self.names_type(*ty, *ty_span);
            }
            ExprKind::Binary { lhs, rhs, .. }
            | ExprKind::Index {
                base: lhs,
                index: rhs,
            } => {
                self.names_expr(lhs, scopes);
                self.names_expr(rhs, scopes);
            }
            ExprKind::If { cond, then, els } => {
                self.names_expr(cond, scopes);
                self.names_expr(then, scopes);
                self.names_expr(els, scopes);
            }
            ExprKind::Match { scrutinee, arms } => {
                self.names_expr(scrutinee, scopes);
                for arm in arms {
                    self.names_patterns(&arm.patterns, scopes);
                    self.names_expr(&arm.body, scopes);
                }
            }
            ExprKind::StructLit {
                ty,
                ty_span,
                fields,
            } => {
                self.names_type(*ty, *ty_span);
                for f in fields {
                    self.names_expr(&f.value, scopes);
                }
            }
            ExprKind::Slice { base, lo, hi, .. } => {
                self.names_expr(base, scopes);
                for end in [lo, hi].into_iter().flatten() {
                    self.names_expr(end, scopes);
                }
            }
            ExprKind::Catch {
                operand, handler, ..
            } => {
                self.names_expr(operand, scopes);
                match &**handler {
                    CatchKind::Value(v) => self.names_expr(v, scopes),
                    CatchKind::Leave(stmt) => self.names_stmt(stmt, scopes),
                    CatchKind::Arms(arms) => {
                        for arm in arms {
                            self.names_patterns(&arm.patterns, scopes);
                            match &arm.body {
                                CatchBody::Expr(v) => self.names_expr(v, scopes),
                                CatchBody::Leave(stmt) => self.names_stmt(stmt, scopes),
                                CatchBody::Block(body, _) => self.names_stmts(body, scopes),
                            }
                        }
                    }
                    CatchKind::Named { name, body, .. } => {
                        scopes.push(Vec::new());
                        self.names_declare(name, "variable", scopes);
                        self.names_stmts(body, scopes);
                        scopes.pop();
                    }
                }
            }
        }
    }

    /// A matched value as a diagnostic shows it.
    fn show(&self, v: i128, ty: Type) -> String {
        match ty {
            Type::Bool if v == 0 => "false".to_string(),
            Type::Bool => "true".to_string(),
            Type::Enum(i) => {
                let e = &self.enums[i];
                let variant = e
                    .variants
                    .iter()
                    .find(|w| w.value == v)
                    .expect("patterns are variants");
                format!("{}::{}", self.type_name(ty), variant.name.name)
            }
            _ => v.to_string(),
        }
    }

    /// The name of an item of `module`, qualified with the module name if that isn't the one
    /// being checked and `qualify` is set.
    fn qualified(&self, module: usize, name: &Ident, qualify: bool) -> String {
        if module == self.module || !qualify {
            name.name.clone()
        } else {
            format!("{}::{}", self.modules[module], name.name)
        }
    }

    /// A type as messages show it.
    fn type_name(&self, ty: Type) -> String {
        self.type_text(ty, true)
    }

    /// A type as messages show it, or with `qualify` unset, as `@debug` does, with no module
    /// names.
    fn type_text(&self, ty: Type, qualify: bool) -> String {
        match ty {
            Type::Named(id) => path_text(&self.type_names[id].path),
            Type::Enum(i) => self.qualified(self.enums[i].module, &self.enums[i].name, qualify),
            Type::Struct(i) => {
                let s = &self.structs[i];
                let name = self.qualified(s.module, &s.name, qualify);
                match &s.inst {
                    Some(inst) => {
                        let args: Vec<String> = inst
                            .args
                            .iter()
                            .map(|&t| self.type_text(t, qualify))
                            .collect();
                        format!("{name}({})", args.join(", "))
                    }
                    None => name,
                }
            }
            Type::Ptr(k) => {
                let p = self.pointers[k];
                let star = if p.is_const { "*const " } else { "*" };
                format!("{star}{}", self.type_text(p.to, qualify))
            }
            Type::Array(k) => {
                let a = self.arrays[k];
                format!("[{}, {}]", self.type_text(a.elem, qualify), a.len)
            }
            Type::Slice(k) => {
                let s = self.slices[k];
                let qualifier = if s.is_const { "const " } else { "" };
                format!("[{qualifier}{}]", self.type_text(s.elem, qualify))
            }
            Type::ArrayExpr(id) => {
                format!(
                    "[{}, ?]",
                    self.type_text(self.array_exprs[id].elem, qualify)
                )
            }
            Type::Error(t) => {
                let set = &self.sets[t];
                match set.module {
                    Some(m) if m != self.module && qualify => {
                        format!("{}::{}", self.modules[m], set.name)
                    }
                    _ if !set.name.is_empty() => set.name.clone(),
                    // The set of a `catch`, named by its errors once they are inferred.
                    _ => {
                        let names: Vec<&str> = set
                            .codes
                            .iter()
                            .map(|&c| self.error_names[usize::from(c) - 1].as_str())
                            .collect();
                        format!("error{{{}}}", names.join(", "))
                    }
                }
            }
            _ => ty.to_string(),
        }
    }

    /// Checks an enum's own rules, once. Its values are computed on first use, by `enum_values`.
    fn declare_enum(&mut self, i: usize) {
        if self.enum_declared[i] != Eval::Unchecked {
            return;
        }
        self.enum_declared[i] = Eval::InProgress;
        let outer = self.swap_ctx(Ctx::default());
        let name = self.enums[i].name.clone();
        self.type_naming("enum", &name);
        let mut backing = self.enums[i].backing;
        let span = self.enums[i].backing_span;
        self.resolve(&mut backing, span);
        self.enums[i].backing = backing;
        self.enum_declared[i] = Eval::Done;
        if !is_unsigned(backing) && !unknown(backing) {
            let message = format!(
                "enum backing type must be an unsigned integer, found {}",
                self.type_name(backing)
            );
            self.error(span, message);
        }
        let variants: Vec<Ident> = self.enums[i]
            .variants
            .iter()
            .map(|v| v.name.clone())
            .collect();
        if variants.is_empty() {
            self.error(name.span, format!("enum '{}' has no variants", name.name));
        }
        for (k, v) in variants.iter().enumerate() {
            self.type_naming("variant", v);
            if variants[..k].iter().any(|w| w.name == v.name) {
                self.error(v.span, format!("variant '{}' is already defined", v.name));
            }
        }
        if let Some(d) = self.enums[i].default.clone()
            && !variants.iter().any(|v| v.name == d.name)
        {
            let message = format!("enum '{}' has no variant '{}'", name.name, d.name);
            self.error(d.span, message);
        }
        self.swap_ctx(outer);
    }

    /// Checks a struct's own rules, once. Its field fills are computed on first use, by
    /// `struct_fills`.
    fn declare_struct(&mut self, i: usize) {
        if self.struct_declared[i] != Eval::Unchecked {
            return;
        }
        self.struct_declared[i] = Eval::InProgress;
        let outer = self.swap_ctx(self.struct_ctx[i].clone());
        let name = self.structs[i].name.clone();
        self.type_naming("struct", &name);
        if self.structs[i].fields.is_empty() {
            self.error(name.span, format!("struct '{}' has no fields", name.name));
        }
        for k in 0..self.structs[i].fields.len() {
            let field = &self.structs[i].fields[k];
            let (field_name, mut ty, ty_span) = (field.name.clone(), field.ty, field.ty_span);
            if !self.reserved(&field_name)
                && !field_name
                    .name
                    .starts_with(|c: char| c.is_ascii_lowercase())
            {
                let message = format!(
                    "field '{}' must start with a lowercase letter",
                    field_name.name
                );
                self.error(field_name.span, message);
            }
            if self.structs[i].fields[..k]
                .iter()
                .any(|f| f.name.name == field_name.name)
            {
                let message = format!("field '{}' is already defined", field_name.name);
                self.error(field_name.span, message);
            }
            self.resolve(&mut ty, ty_span);
            if ty == Type::Void {
                self.error(ty_span, "field cannot have type void");
            }
            if let (Type::Ptr(_), Some(default)) = (ty, &self.structs[i].fields[k].default) {
                let span = default.span;
                self.error(span, "pointer field cannot have a default");
            }
            self.structs[i].fields[k].ty = ty;
        }
        self.struct_declared[i] = Eval::Done;
        self.swap_ctx(outer);
    }

    /// Enums, structs and variants are named like `HttpRequest` or `Vec2`.
    fn type_naming(&mut self, what: &str, name: &Ident) {
        let b = name.name.as_bytes();
        let ok = b.len() >= 2
            && b[0].is_ascii_uppercase()
            && b[1].is_ascii_lowercase()
            && b.iter().all(u8::is_ascii_alphanumeric);
        if !self.reserved(name) && !ok {
            let message = format!("{what} '{}' must match [A-Z][a-z][A-Za-z0-9]*", name.name);
            self.error(name.span, message);
        }
    }

    /// Finds the structs that contain themselves by value, directly or in arrays.
    fn containment(&mut self) {
        let mut state = vec![Eval::Unchecked; self.structs.len()];
        for i in 0..self.structs.len() {
            self.visit(i, &mut state, &mut Vec::new());
        }
    }

    /// Depth-first search over by-value struct fields, through arrays. `InProgress` structs are
    /// on `stack`. A field that closes a cycle is reported and turned back into an unresolved
    /// name, so every later walk over fields terminates.
    fn visit(&mut self, i: usize, state: &mut [Eval], stack: &mut Vec<usize>) {
        if state[i] != Eval::Unchecked {
            return;
        }
        state[i] = Eval::InProgress;
        stack.push(i);
        for k in 0..self.structs[i].fields.len() {
            let mut ty = self.structs[i].fields[k].ty;
            while let Type::Array(a) = ty {
                ty = self.arrays[a].elem;
            }
            let Type::Struct(j) = ty else {
                continue;
            };
            if state[j] != Eval::InProgress {
                self.visit(j, state, stack);
                continue;
            }
            let start = stack
                .iter()
                .position(|&s| s == j)
                .expect("j is on the stack");
            let path: Vec<&str> = stack[start..]
                .iter()
                .chain([&j])
                .map(|&s| self.struct_label(s))
                .collect();
            let name = &self.structs[j].name;
            let message = format!(
                "struct '{}' contains itself: {}",
                self.struct_label(j),
                path.join(" -> ")
            );
            let span = name.span;
            let unresolved = TypeName {
                module: self.structs[j].module,
                path: vec![name.clone()],
                args: Vec::new(),
            };
            self.error(span, message);
            self.type_names.push(unresolved);
            self.structs[i].fields[k].ty = Type::Named(self.type_names.len() - 1);
        }
        stack.pop();
        state[i] = Eval::Done;
    }

    /// Struct `i`'s name, `Node`, or for an instantiation of a generic struct, `Node(i32)`.
    fn struct_label(&self, i: usize) -> &str {
        match &self.structs[i].inst {
            Some(inst) => &inst.name,
            None => &self.structs[i].name.name,
        }
    }

    /// Computes enum `i`'s variant values and default on first use. A use while they are being
    /// computed is a cycle, reported at `span`.
    fn enum_values(&mut self, i: usize, span: Span) -> bool {
        match self.enum_eval[i] {
            Eval::Done => return true,
            _ if self.enum_declared[i] == Eval::InProgress => {
                let message = format!("enum '{}' depends on itself", self.enums[i].name.name);
                self.error(span, message);
                return false;
            }
            Eval::InProgress => {
                let message = format!("enum '{}' depends on itself", self.enums[i].name.name);
                self.error(span, message);
                return false;
            }
            Eval::Unchecked => {}
        }
        self.declare_enum(i);
        self.enum_eval[i] = Eval::InProgress;
        let outer = self.swap_ctx(Ctx::default());
        let outside = self.enter(self.enums[i].module);
        let saved = (
            mem::take(&mut self.untaken),
            self.const_ctx.replace("enum value"),
        );
        let backing = self.enums[i].backing;
        if is_unsigned(backing) {
            let (_, mut max) = backing.range().expect("unsigned types are integers");
            if let Some((_, high)) = narrow(backing) {
                max = high;
            }
            // The next automatic value, or `None` after an error.
            let mut next = Some(0);
            for k in 0..self.enums[i].variants.len() {
                let name = self.enums[i].variants[k].name.clone();
                let value = match self.enums[i].variants[k].init.take() {
                    Some(mut init) => {
                        self.check(&mut init, backing);
                        let v = init.value.as_ref().map(Value::int);
                        self.enums[i].variants[k].init = Some(init);
                        v
                    }
                    None if next.is_some_and(|v| v > max) => {
                        let v = next.expect("checked above");
                        let message = format!(
                            "variant '{}' value {v} out of range for {backing}",
                            name.name
                        );
                        self.error(name.span, message);
                        None
                    }
                    None => next,
                };
                if let Some(v) = value {
                    self.enums[i].variants[k].value = v;
                    if let Some(first) = self.enums[i].variants[..k]
                        .iter()
                        .find(|w| w.value == v && w.name.name != name.name)
                    {
                        let message = format!(
                            "variant '{}' has the same value as '{}'",
                            name.name, first.name.name
                        );
                        self.error(name.span, message);
                    }
                }
                next = value.map(|v| v + 1);
            }
            let e = &self.enums[i];
            let fill = e.default.as_ref().and_then(|d| {
                e.variants
                    .iter()
                    .find(|v| v.name.name == d.name)
                    .map(|v| v.value)
            });
            self.enums[i].fill = fill;
        }
        (self.untaken, self.const_ctx) = saved;
        self.leave(outside);
        self.enum_eval[i] = Eval::Done;
        self.swap_ctx(outer);
        true
    }

    /// Computes the fill of each field of struct `i` on first use. A use while they are being
    /// computed is a cycle, reported at `span`.
    fn struct_fills(&mut self, i: usize, span: Span) -> bool {
        match self.struct_eval[i] {
            Eval::Done => return true,
            _ if self.struct_declared[i] == Eval::InProgress => {
                let message = format!("struct '{}' depends on itself", self.structs[i].name.name);
                self.error(span, message);
                return false;
            }
            Eval::InProgress => {
                let message = format!(
                    "defaults of struct '{}' depend on themselves",
                    self.structs[i].name.name
                );
                self.error(span, message);
                return false;
            }
            Eval::Unchecked => {}
        }
        self.declare_struct(i);
        self.struct_eval[i] = Eval::InProgress;
        let outer = self.swap_ctx(self.struct_ctx[i].clone());
        let outside = self.enter(self.structs[i].module);
        let saved = (
            mem::take(&mut self.untaken),
            self.const_ctx.replace("field default"),
        );
        for k in 0..self.structs[i].fields.len() {
            let field = &self.structs[i].fields[k];
            let (ty, ty_span, is_const) = (field.ty, field.ty_span, field.is_const);
            let fill = match self.structs[i].fields[k].default.take() {
                Some(mut default) => {
                    // A pointer default was already reported.
                    if ty != Type::Void && !matches!(ty, Type::Ptr(_)) {
                        self.check(&mut default, ty);
                    }
                    let v = default.value.clone();
                    self.structs[i].fields[k].default = Some(default);
                    v
                }
                None if is_const => None,
                None => self.zero(ty, ty_span),
            };
            self.structs[i].fields[k].fill = fill;
        }
        (self.untaken, self.const_ctx) = saved;
        self.leave(outside);
        self.struct_eval[i] = Eval::Done;
        self.swap_ctx(outer);
        true
    }

    /// The value something of type `ty` starts with when nothing sets it, or `None` if it must be
    /// set. `span` is where a cycle is reported.
    fn zero(&mut self, ty: Type, span: Span) -> Option<Value> {
        let mut inner = ty;
        while let Type::Array(k) = inner {
            inner = self.arrays[k].elem;
        }
        let ready = match inner {
            Type::Enum(j) => self.enum_values(j, span),
            Type::Struct(j) => self.struct_fills(j, span),
            _ => true,
        };
        ready.then(|| self.fill(ty)).flatten()
    }

    fn fill(&self, ty: Type) -> Option<Value> {
        ast::fill(ty, &self.enums, &self.structs, &self.arrays)
    }

    fn reserved(&mut self, name: &Ident) -> bool {
        let reserved = name.name == "_";
        if reserved {
            self.error(name.span, "'_' is reserved and cannot be used as a name");
        }
        reserved
    }

    fn check_global(&mut self, i: usize) {
        if !matches!(self.globals[i].state, GlobalState::Unchecked(_)) {
            return;
        }
        self.global_type(i);
        // Inferring the type checked the initializer.
        if !matches!(self.globals[i].state, GlobalState::Unchecked(_)) {
            return;
        }
        let GlobalState::Unchecked(mut init) =
            mem::replace(&mut self.globals[i].state, GlobalState::InProgress)
        else {
            unreachable!()
        };
        // A global first reached from a skipped branch is still evaluated in full.
        let untaken = mem::take(&mut self.untaken);
        let ty = self.globals[i].ty;
        let ctx = self.const_ctx.replace("global const initializer");
        let outer = self.swap_ctx(Ctx::default());
        let outside = self.enter(self.globals[i].module);
        let value = if ty == Type::Infer {
            self.globals[i].ty = self.infer_type(&mut init).unwrap_or(self.opaque);
            init.value
        } else if ty == Type::Void || matches!(ty, Type::Ptr(_)) {
            None
        } else {
            self.check(&mut init, ty);
            init.value
        };
        self.untaken = untaken;
        self.const_ctx = ctx;
        self.leave(outside);
        self.globals[i].state = GlobalState::Done(value);
        self.swap_ctx(outer);
    }

    /// The type of `e`, the initializer of a declaration with no type written, checked. Literals
    /// with nothing else to type them take `i32` or `f64`. The type must be built in.
    fn infer_type(&mut self, e: &mut Expr) -> Option<Type> {
        let ty = match &e.kind {
            ExprKind::ArrayFill(_) => {
                let message = "cannot infer the length of a fill literal; annotate it";
                self.error(e.span, message);
                return None;
            }
            ExprKind::ArrayLit(_) => self.infer_array(e)?,
            _ if untyped(e) => {
                let ty = if has_float(e) { Type::F64 } else { Type::I32 };
                self.expr(e, Some(ty))?
            }
            _ => self.expr(e, None)?,
        };
        if !self.built_in(ty) {
            let message = format!(
                "cannot infer type {}, which isn't built in; annotate it",
                self.type_name(ty)
            );
            self.error(e.span, message);
            return None;
        }
        Some(ty)
    }

    /// The type of array literal `e`, checked: its elements' type, which they must agree on, taken
    /// from the first that has one, and its length.
    fn infer_array(&mut self, e: &mut Expr) -> Option<Type> {
        let ExprKind::ArrayLit(elems) = &mut e.kind else {
            unreachable!("only array literals")
        };
        let typed = elems.iter().position(|el| !untyped(el));
        let (elem, done) = match typed {
            Some(k) => (self.expr(&mut elems[k], None)?, Some(k)),
            None if matches!(
                elems[0].kind,
                ExprKind::ArrayLit(_) | ExprKind::ArrayFill(_)
            ) =>
            {
                (self.infer_type(&mut elems[0])?, Some(0))
            }
            None if elems.iter().any(has_float) => (Type::F64, None),
            None => (Type::I32, None),
        };
        for (k, el) in elems.iter_mut().enumerate() {
            if Some(k) != done {
                self.check(el, elem);
            }
        }
        let len = elems.len() as u64;
        let value = elems
            .iter()
            .map(|e| e.value.clone())
            .collect::<Option<Vec<Value>>>()
            .map(Value::Array);
        let ty = Type::Array(intern(&mut self.arrays, Array { elem, len }));
        e.ty = Some(ty);
        e.value = value;
        Some(ty)
    }

    /// Whether `ty` is built in: an integer, a float, `bool`, or a pointer, array or slice of a
    /// built-in type. Only these are inferred.
    fn built_in(&self, ty: Type) -> bool {
        match ty {
            Type::Ptr(k) => self.built_in(self.pointers[k].to),
            Type::Array(k) => self.built_in(self.arrays[k].elem),
            Type::Slice(k) => self.built_in(self.slices[k].elem),
            _ => ty.is_integer() || ty.is_float() || ty == Type::Bool,
        }
    }

    /// Written type `ty` with a `_` array length, if it's at the outermost level, replaced by the
    /// length of the array literal that initializes it, `shape`. Otherwise reports why it can't
    /// be counted.
    fn counted(&mut self, ty: Type, shape: Result<usize, &'static str>, span: Span) -> Type {
        let Type::ArrayExpr(id) = ty else {
            return ty;
        };
        if self.array_exprs[id].len.is_some() {
            return ty;
        }
        let n = match shape {
            Ok(n) => n,
            Err(message) => {
                self.error(span, message);
                return self.opaque;
            }
        };
        let a = &self.array_exprs[id];
        let len = Expr::new(ExprKind::Int(n as u64), span);
        let counted = ArrayExpr {
            module: a.module,
            elem: a.elem,
            elem_span: a.elem_span,
            len: Some(len),
            resolved: None,
        };
        self.array_exprs.push(counted);
        Type::ArrayExpr(self.array_exprs.len() - 1)
    }

    fn func(&mut self, f: &mut Func) {
        self.locals.clear();
        self.unassigned.clear();
        self.func = f.name.name.clone();
        self.ret = f.ret;
        self.fail = self.sigs[self.func_id].fails;
        self.live = true;
        self.recursed = false;
        self.escapes = false;
        self.self_call = None;
        self.scopes.push(Vec::new());
        for p in &f.params {
            if p.ty == Type::Void {
                self.error(p.ty_span, "parameter cannot have type void");
            }
            let local = Local {
                ty: p.ty,
                kind: LocalKind::Param,
                value: None,
                used: false,
                span: p.name.span,
                reported: false,
            };
            self.declare_local(&p.name, "parameter", local);
        }
        self.stmts(&mut f.body);
        if self.live {
            if f.ret != Type::Void {
                let message = format!("missing return in function '{}'", f.name.name);
                self.error(f.end, message);
            }
            self.escapes |= !self.recursed;
        }
        if !self.escapes
            && let Some(span) = self.self_call
        {
            let message = format!("function '{}' calls itself unconditionally", f.name.name);
            self.warning(span, message);
        }
        self.exit_scope();
    }

    /// Checks a block's statements in the current scope.
    fn stmts(&mut self, stmts: &mut [Stmt]) {
        // A block entered unreachable belongs to code that was already reported.
        let mut report = self.live;
        for stmt in stmts {
            if report && !self.live {
                self.warning(stmt.span, "unreachable code");
                report = false;
            }
            self.stmt(stmt);
        }
    }

    fn scoped(&mut self, stmts: &mut [Stmt]) {
        self.scopes.push(Vec::new());
        self.stmts(stmts);
        self.exit_scope();
    }

    fn exit_scope(&mut self) {
        // Falling off the end runs the block's `defer`s.
        let depth = self.scopes.len();
        self.run_defers(depth - 1, false);
        self.defers.retain(|d| d.depth < depth);
        let names = self.scopes.pop().expect("a scope is open");
        for name in names {
            let local = self.locals.remove(&name).expect("declared in this scope");
            if !local.used {
                let what = if local.kind == LocalKind::Param {
                    "parameter"
                } else {
                    "variable"
                };
                self.warning(local.span, format!("unused {what} '{name}'"));
            }
        }
    }

    /// Checks the deferred code that runs when control leaves every scope past the first `above`
    /// here, on an error return if `error`: each read of an `undef` variable is a read at this
    /// exit, after the deferred code that runs before it.
    fn run_defers(&mut self, above: usize, error: bool) {
        if !self.live {
            return;
        }
        let saved = self.unassigned.clone();
        for k in (0..self.defers.len()).rev() {
            let d = &self.defers[k];
            if d.depth <= above {
                break;
            }
            if d.err && !error {
                continue;
            }
            let (reads, assigns) = (d.reads.clone(), d.assigns.clone());
            for (name, span) in reads {
                self.read_undef(&name, span);
            }
            for name in assigns {
                self.unassigned.remove(&name);
            }
        }
        self.unassigned = saved;
    }

    fn path(&self) -> Path {
        Path {
            live: self.live,
            recursed: self.recursed,
            unassigned: self.unassigned.clone(),
        }
    }

    fn resume(&mut self, path: Path) {
        self.live = path.live;
        self.recursed = path.recursed;
        self.unassigned = path.unassigned;
    }

    /// Joins the live paths that reach the same point. A variable is assigned after the join
    /// only if it is on every path.
    fn join(&mut self, exits: Vec<Path>) {
        self.live = !exits.is_empty();
        self.recursed = exits.iter().all(|p| p.recursed);
        self.unassigned = exits.into_iter().flat_map(|p| p.unassigned).collect();
        // A path from inside a scope that has ended may name its locals.
        self.unassigned
            .retain(|name| self.locals.contains_key(name));
    }

    fn stmt(&mut self, stmt: &mut Stmt) {
        match &mut stmt.kind {
            StmtKind::Local {
                mutable,
                name,
                ty,
                ty_span,
                init,
                undef,
            } => {
                let inferred = *ty == Type::Infer;
                if inferred {
                    *ty = match init.as_mut() {
                        Some(init) => self.infer_type(init).unwrap_or(self.opaque),
                        None => {
                            self.error(*ty_span, "'undef' needs a type annotation");
                            self.opaque
                        }
                    };
                } else {
                    *ty = self.counted(*ty, literal_len(init.as_ref()), *ty_span);
                    self.resolve(ty, *ty_span);
                }
                let ty = *ty;
                if ty == Type::Void {
                    self.error(*ty_span, "variable cannot have type void");
                }
                let mut value = None;
                if let Some(init) = init
                    && ty != Type::Void
                {
                    if !inferred {
                        self.check(init, ty);
                    }
                    value = init.value.clone();
                } else if *undef {
                    self.undef_array(ty, *ty_span);
                } else if init.is_none() {
                    self.uninitialized(name, ty);
                }
                let kind = if *mutable {
                    value = None;
                    LocalKind::Var
                } else {
                    LocalKind::Const
                };
                let local = Local {
                    ty,
                    kind,
                    value,
                    used: false,
                    span: name.span,
                    reported: false,
                };
                self.declare_local(name, "variable", local);
                // An `undef` array is never checked: tracking what's filled is the program's job.
                if *undef && !matches!(ty, Type::Array(_)) {
                    self.unassigned.insert(name.name.clone());
                }
            }
            StmtKind::Assign {
                target,
                op,
                value,
                try_span: None,
            } => self.assign(target, *op, value),
            StmtKind::Assign {
                target,
                op,
                value,
                try_span: Some(try_span),
            } => {
                let before = self.path();
                let (_, sources) = self.covered(|s| s.assign(target, *op, value));
                self.pass_on(*try_span, &before, sources);
            }
            StmtKind::Return(value) => {
                if self.deferring.is_some() {
                    self.error(stmt.span, "cannot 'return' from deferred code");
                }
                self.return_value(value.as_mut(), stmt.span);
                let error = self.fail.is_some()
                    && matches!(value.as_ref().and_then(|e| e.ty), Some(Type::Error(_)));
                self.run_defers(0, error);
                self.escapes |= self.live && !self.recursed;
                self.live = false;
            }
            StmtKind::Expr(e) => self.call_stmt(e),
            StmtKind::If { branches, els } => {
                let mut exits = Vec::new();
                for (cond, body) in branches {
                    self.check(cond, Type::Bool);
                    let before = self.path();
                    self.scoped(body);
                    if self.live {
                        exits.push(self.path());
                    }
                    // Back to the path where the condition was false.
                    self.resume(before.clone());
                }
                if let Some(els) = els {
                    self.scoped(els);
                }
                if self.live {
                    exits.push(self.path());
                }
                self.join(exits);
            }
            StmtKind::While { cond, step, body } => {
                self.check(cond, Type::Bool);
                let before = self.path();
                let live = self.live;
                self.loops.push(Loop {
                    depth: self.scopes.len(),
                    ..Loop::default()
                });
                self.scoped(body);
                let lp = self.loops.pop().expect("pushed above");
                self.live |= lp.continues.is_some();
                if let Some(c) = lp.continues {
                    self.unassigned.extend(c.unassigned);
                }
                for s in step {
                    let StmtKind::Assign {
                        target, op, value, ..
                    } = &mut s.kind
                    else {
                        unreachable!("the parser only accepts assignments in a step")
                    };
                    self.assign(target, *op, value);
                }
                let mut exits = lp.breaks;
                // The body may run zero times, so leaving through the condition is the path
                // from before the loop.
                if live && !matches!(cond.kind, ExprKind::Bool(true)) {
                    exits.push(before);
                }
                self.join(exits);
            }
            StmtKind::Match { scrutinee, arms } => {
                self.match_patterns(stmt.span, scrutinee, arms);
                let before = self.path();
                let mut exits = Vec::new();
                for arm in arms {
                    self.resume(before.clone());
                    self.scoped(&mut arm.body);
                    if self.live {
                        exits.push(self.path());
                    }
                }
                self.join(exits);
            }
            StmtKind::Break => {
                self.leave_loop("break", stmt.span);
                let path = self.path();
                match self.loops.last_mut() {
                    Some(lp) if path.live => lp.breaks.push(path),
                    Some(_) => {}
                    None => self.error(stmt.span, "'break' outside a loop"),
                }
                self.live = false;
            }
            StmtKind::Continue => {
                self.leave_loop("continue", stmt.span);
                let path = self.path();
                match self.loops.last_mut() {
                    Some(lp) if path.live => match &mut lp.continues {
                        Some(c) => c.unassigned.extend(path.unassigned),
                        None => lp.continues = Some(path),
                    },
                    Some(_) => {}
                    None => self.error(stmt.span, "'continue' outside a loop"),
                }
                self.live = false;
            }
            StmtKind::Defer { body, err } => {
                let what = if *err { "errdefer" } else { "defer" };
                if self.deferring.is_some() {
                    self.error(
                        stmt.span,
                        format!("'{what}' is not allowed in deferred code"),
                    );
                    return;
                }
                if *err && self.fail.is_none() {
                    let message =
                        "'errdefer' is only allowed in a function that returns an error union";
                    self.error(stmt.span, message);
                }
                // Checked here, where it's registered, but it runs at each exit, so the path
                // after it is the path before it.
                let before = self.path();
                let depth = self.scopes.len();
                self.deferring = Some(Deferring {
                    depth,
                    loops: self.loops.len(),
                    reads: Vec::new(),
                });
                self.scoped(body);
                let reads = self.deferring.take().expect("set above").reads;
                let assigns = if self.live {
                    before
                        .unassigned
                        .difference(&self.unassigned)
                        .cloned()
                        .collect()
                } else {
                    Vec::new()
                };
                self.resume(before);
                self.defers.push(Defer {
                    depth,
                    err: *err,
                    reads,
                    assigns,
                });
            }
        }
    }

    /// Checks `break` or `continue`, `what`, at `span`: it must not leave deferred code, and it
    /// runs the `defer`s of the blocks in the loop's body.
    fn leave_loop(&mut self, what: &str, span: Span) {
        let Some(depth) = self.loops.last().map(|lp| lp.depth) else {
            return;
        };
        if self
            .deferring
            .as_ref()
            .is_some_and(|d| d.loops == self.loops.len())
        {
            self.error(span, format!("'{what}' cannot leave deferred code"));
        }
        self.run_defers(depth, false);
    }

    fn declare_local(&mut self, name: &Ident, what: &str, local: Local) {
        if !self.reserved(name) && !name.name.starts_with(|c: char| c.is_ascii_lowercase()) {
            let message = format!("{what} '{}' must start with a lowercase letter", name.name);
            self.error(name.span, message);
        }
        if self.locals.contains_key(&name.name) || self.tops[self.module].contains_key(&name.name) {
            self.error(name.span, format!("'{}' is already defined", name.name));
            return;
        }
        // An earlier local of the same name, in a scope that has ended.
        self.unassigned.remove(&name.name);
        self.locals.insert(name.name.clone(), local);
        self.scopes
            .last_mut()
            .expect("locals are declared in a scope")
            .push(name.name.clone());
    }

    /// Reports reading `undef` variable `name` at `span` before it's assigned on every path.
    /// Only the first such read of each variable is reported.
    fn read_undef(&mut self, name: &str, span: Span) {
        // Deferred code reads what's declared outside it when it runs, at each exit.
        if let Some(d) = &mut self.deferring
            && !self.scopes[d.depth..].iter().flatten().any(|n| n == name)
        {
            d.reads.push((name.to_string(), span));
            return;
        }
        if !self.live || !self.unassigned.contains(name) {
            return;
        }
        let local = self
            .locals
            .get_mut(name)
            .expect("unassigned names are locals");
        if mem::replace(&mut local.reported, true) {
            return;
        }
        let message = format!("variable '{name}' may be read before it is assigned");
        let note = format!("'{name}' is declared here");
        let error = Diagnostic::error(span, message).with_note(local.span, note);
        self.push(error);
    }

    /// Checks the element type of an `undef` array. A garbage number is harmless, but a garbage
    /// `bool`, enum, pointer or slice is not.
    fn undef_array(&mut self, ty: Type, span: Span) {
        let mut elem = ty;
        while let Type::Array(k) = elem {
            elem = self.arrays[k].elem;
        }
        if elem == ty || elem.is_integer() || elem.is_float() || unknown(elem) {
            return;
        }
        let message = format!(
            "'undef' array elements must be numbers, found {}",
            self.type_name(elem)
        );
        self.error(span, message);
    }

    /// Reports a `var` without an initializer whose type has no value to start with.
    fn uninitialized(&mut self, name: &Ident, ty: Type) {
        if self.fill(ty).is_some() {
            return;
        }
        // Void and unknown types were already reported.
        let Some(reason) = self.no_fill(ty) else {
            return;
        };
        let message = format!("variable '{}' must be initialized: {reason}", name.name);
        self.error(name.span, message);
    }

    /// Why a type that has no fill has none.
    fn no_fill(&self, ty: Type) -> Option<String> {
        Some(match ty {
            Type::Enum(_) => format!("enum '{}' has no default", self.type_name(ty)),
            Type::Struct(i) => {
                let field = self.structs[i]
                    .fields
                    .iter()
                    .find(|f| f.fill.is_none())
                    .expect("a struct without a fill has a field without one");
                if unknown(field.ty) {
                    return None;
                }
                format!("field '{}' is required", field.name.name)
            }
            Type::Ptr(_) => "a pointer has no zero value".to_string(),
            Type::Error(_) => "an error has no zero value".to_string(),
            Type::Array(k) => return self.no_fill(self.arrays[k].elem),
            _ => return None,
        })
    }

    /// Checks `target = value`, or `op=`.
    fn assign(&mut self, target: &mut Expr, op: Option<(BinOp, Span)>, value: &mut Expr) {
        let Some(place) = self.place(target, true) else {
            return;
        };
        if let Some((span, message)) = place.readonly {
            self.error(span, message);
            return;
        }
        let ty = place.ty;
        // `x op= v` reads `x` before the value is evaluated.
        if op.is_some() {
            self.read_root(target);
        }
        if op.is_none()
            && let Some(field) = self.const_field(ty)
        {
            let (what, span) = match &target.kind {
                ExprKind::Name(name) => (format!("'{name}'"), target.span),
                ExprKind::Field { name, .. } => (format!("'{}'", name.name), name.span),
                ExprKind::Index { .. } => ("the element".to_string(), target.span),
                _ => ("the pointee".to_string(), target.span),
            };
            let message = format!(
                "cannot assign to {what}: {} has const field '{field}'",
                self.type_name(ty)
            );
            self.error(span, message);
            return;
        }
        self.check(value, ty);
        if let Some((op, op_span)) = op
            && !arithmetic(op, ty)
            && value.ty == Some(ty)
        {
            self.op_error(op, op_span, ty, ty);
        }
        if let Some((op, op_span)) = op
            && ty.is_integer()
            && value.ty == Some(ty)
        {
            self.arithmetic_faults(op, value, ty, op_span);
        }
        // Assigning a field doesn't assign the whole of an `undef` struct.
        if op.is_none()
            && let ExprKind::Name(name) = &target.kind
        {
            self.unassigned.remove(name);
        }
    }

    /// Checks that the `undef` variable place `e` is in, if any, is assigned: `e` is read.
    fn read_root(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Name(name) => self.read_undef(name, e.span),
            ExprKind::Field { base, .. } | ExprKind::Index { base, .. } => self.read_root(base),
            _ => {}
        }
    }

    /// Types `e`, for which `Expr::is_place` holds, as a place: the operand of `&`, or the target
    /// of an assignment if `assign`, which doesn't count as a use. Returns `None` after an error.
    fn place(&mut self, e: &mut Expr, assign: bool) -> Option<Place> {
        let span = e.span;
        let (place, value) = match &mut e.kind {
            ExprKind::Name(_) | ExprKind::Path(_) | ExprKind::Global(_) => {
                self.place_name(e, assign)?
            }
            ExprKind::Field { base, name, index } => {
                let base_place = self.place(base, assign)?;
                if let Type::Ptr(_) = base_place.ty {
                    self.field_of_pointer(base, name);
                    return None;
                }
                let k = self.field_index(base_place.ty, name)?;
                *index = Some(k);
                let Type::Struct(i) = base_place.ty else {
                    unreachable!("only structs have fields")
                };
                let field = &self.structs[i].fields[k];
                if unknown(field.ty) {
                    return None;
                }
                let readonly = base_place.readonly.or_else(|| {
                    field.is_const.then(|| {
                        let message = format!("cannot assign to const field '{}'", name.name);
                        (name.span, message)
                    })
                });
                let place = Place {
                    ty: field.ty,
                    readonly,
                };
                (place, None)
            }
            ExprKind::Deref { operand } => {
                let (ptr, p) = self.pointee(operand)?;
                let readonly = p.is_const.then(|| {
                    (
                        span,
                        format!("cannot assign through {}", self.type_name(ptr)),
                    )
                });
                let place = Place { ty: p.to, readonly };
                (place, None)
            }
            ExprKind::Index { base, index } => {
                let base_place = if base.is_place() {
                    self.place(base, assign)
                } else {
                    match self.expr(base, None) {
                        Some(Type::Array(_)) => {
                            let message = if assign {
                                "cannot assign to an element of a temporary array"
                            } else {
                                "cannot take the address of an element of a temporary array"
                            };
                            self.error(base.span, message);
                            None
                        }
                        ty => ty.map(|ty| Place { ty, readonly: None }),
                    }
                };
                let Some(base_place) = base_place else {
                    self.check(index, Type::Usize);
                    return None;
                };
                let elem = self.element(base, base_place.ty, index)?;
                // An element of a slice is reached through the slice's pointer, so the binding
                // the slice is in doesn't matter, only the slice's own type.
                let readonly = match base_place.ty {
                    Type::Slice(k) => {
                        self.mark_used(base);
                        self.slices[k].is_const.then(|| {
                            let ty = self.type_name(base_place.ty);
                            (span, format!("cannot assign through {ty}"))
                        })
                    }
                    _ => base_place.readonly,
                };
                (Place { ty: elem, readonly }, None)
            }
            _ => unreachable!("not a place"),
        };
        e.ty = Some(place.ty);
        e.value = value;
        Some(place)
    }

    /// A name, path or global const used as a place, and a global const's value. Turns the name
    /// of a global const into `ExprKind::Global`.
    fn place_name(&mut self, e: &mut Expr, assign: bool) -> Option<(Place, Option<Value>)> {
        let span = e.span;
        let (text, found) = match &e.kind {
            ExprKind::Name(name) => {
                if self.local_in_const(name, span) {
                    return None;
                }
                if !assign {
                    self.read_undef(name, span);
                }
                if let Some(local) = self.locals.get_mut(name) {
                    local.used |= !assign;
                    // An unknown type was already reported.
                    if unknown(local.ty) {
                        return None;
                    }
                    let readonly = match local.kind {
                        LocalKind::Var => None,
                        LocalKind::Const => Some(format!("cannot assign to const '{name}'")),
                        LocalKind::Param => Some(format!("cannot assign to parameter '{name}'")),
                    };
                    let place = Place {
                        ty: local.ty,
                        readonly: readonly.map(|m| (span, m)),
                    };
                    return Some((place, None));
                }
                (name.clone(), self.top(self.module, name))
            }
            ExprKind::Path(path) => (path_text(path), Some(self.lookup(self.module, path)?)),
            ExprKind::Global(i) => (
                self.globals[*i].name.clone(),
                Some(Res::Item(Name::Const(*i))),
            ),
            _ => unreachable!("not a name"),
        };
        let problem = match found {
            Some(Res::Item(Name::Const(i))) => {
                e.kind = ExprKind::Global(i);
                let (ty, value) = self.global(i, span)?;
                let readonly = Some((span, format!("cannot assign to const '{text}'")));
                return Some((Place { ty, readonly }, value));
            }
            Some(Res::Variant(..)) if assign => "cannot assign to enum variant",
            Some(Res::Variant(..)) => "cannot take the address of enum variant",
            Some(Res::ErrorVariant(..)) if assign => "cannot assign to error",
            Some(Res::ErrorVariant(..)) => "cannot take the address of error",
            _ if !assign => {
                // Reports why the name has no address.
                self.named(e);
                return None;
            }
            Some(Res::Item(Name::Func(_))) => "cannot assign to function",
            Some(Res::Item(
                Name::Enum(_)
                | Name::Struct(_)
                | Name::Error(_)
                | Name::Alias(_)
                | Name::Generic(_),
            )) => "cannot assign to type",
            Some(Res::Module(_)) => "cannot assign to module",
            Some(Res::Dir(_)) => "cannot assign to directory",
            None => "unknown name",
        };
        self.error(span, format!("{problem} '{text}'"));
        None
    }

    /// Types the operand of `*`, which must be a pointer to a known type. Returns its type and
    /// what it points to.
    fn pointee(&mut self, operand: &mut Expr) -> Option<(Type, Pointer)> {
        let ty = self.expr(operand, None)?;
        let Type::Ptr(k) = ty else {
            let message = format!("cannot dereference {}", self.type_name(ty));
            self.error(operand.span, message);
            return None;
        };
        let p = self.pointers[k];
        // An unknown type was already reported.
        if unknown(p.to) {
            return None;
        }
        Some((ty, p))
    }

    /// Types `&operand`: `*T` if the place can be written, `*const T` if not.
    fn addr(&mut self, operand: &mut Expr) -> Option<Type> {
        if !operand.is_place() {
            // Still checked, for its own errors and the names it uses.
            if !untyped(operand) {
                self.expr(operand, None);
            }
            self.error(operand.span, "cannot take the address of a temporary value");
            return None;
        }
        let place = self.place(operand, false)?;
        let p = Pointer {
            to: place.ty,
            is_const: place.readonly.is_some(),
        };
        Some(Type::Ptr(intern(&mut self.pointers, p)))
    }

    /// Types `base.ptr()`: `*T` if the elements can be written, as through `&base[0]`, and
    /// `*const T` if not. Like `&`, an array base needs a place.
    fn ptr(&mut self, base: &mut Expr) -> Option<Type> {
        let place = if base.is_place() {
            self.place(base, false)?
        } else {
            let ty = self.expr(base, None)?;
            if let Type::Array(_) = ty {
                self.error(base.span, "cannot take the address of a temporary array");
                return None;
            }
            Place { ty, readonly: None }
        };
        let p = match place.ty {
            Type::Array(k) => Pointer {
                to: self.arrays[k].elem,
                is_const: place.readonly.is_some(),
            },
            // The elements are reached through the slice's pointer, so only its type matters.
            Type::Slice(k) => Pointer {
                to: self.slices[k].elem,
                is_const: self.slices[k].is_const,
            },
            ty => {
                if !unknown(ty) {
                    let what = self.type_name(ty);
                    let message = if self.points_to_sequence(ty) {
                        format!("{what} has no '.ptr()'; dereference it with '*' first")
                    } else {
                        format!("{what} has no '.ptr()'")
                    };
                    self.error(base.span, message);
                }
                return None;
            }
        };
        if unknown(p.to) {
            return None;
        }
        Some(Type::Ptr(intern(&mut self.pointers, p)))
    }

    /// Reports `base.name` where `base` is a pointer. There's no auto-dereference.
    fn field_of_pointer(&mut self, base: &Expr, name: &Ident) {
        let ty = self.type_name(base.ty.expect("typed by the caller"));
        let message = match &base.kind {
            ExprKind::Name(p) => format!(
                "{ty} has no fields; to reach the pointee's field, write '*{p}.{}'",
                name.name
            ),
            _ => format!("{ty} has no fields; dereference it with '*' first"),
        };
        self.error(name.span, message);
    }

    /// The local or parameter that place `e` is stored in, if it isn't reached through a
    /// pointer, and what it is.
    fn local_root<'e>(&self, e: &'e Expr) -> Option<(&'static str, &'e str)> {
        match &e.kind {
            ExprKind::Name(name) => {
                let what = match self.locals.get(name)?.kind {
                    LocalKind::Param => "parameter",
                    LocalKind::Var | LocalKind::Const => "local",
                };
                Some((what, name))
            }
            ExprKind::Field { base, .. } => self.local_root(base),
            // An element of a slice lives wherever the slice points.
            ExprKind::Index { base, .. } if matches!(base.ty, Some(Type::Array(_))) => {
                self.local_root(base)
            }
            _ => None,
        }
    }

    /// Marks the local that place `e` is in as used, and checks it's assigned if it's `undef`:
    /// the place is read.
    fn mark_used(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Name(name) => {
                self.read_undef(name, e.span);
                if let Some(local) = self.locals.get_mut(name) {
                    local.used = true;
                }
            }
            ExprKind::Field { base, .. } | ExprKind::Index { base, .. } => self.mark_used(base),
            _ => {}
        }
    }

    /// Reports `name` if it's a local used in a constant expression, which only global consts
    /// may be. A constant is evaluated where it's first used, which may be inside a function.
    fn local_in_const(&mut self, name: &str, span: Span) -> bool {
        let Some(ctx) = self.const_ctx else {
            return false;
        };
        if !self.locals.contains_key(name) {
            return false;
        }
        self.error(span, format!("{ctx} cannot use local '{name}'"));
        true
    }

    /// The index of field `name` in struct type `ty`, or `None` after reporting why there is none.
    fn field_index(&mut self, ty: Type, name: &Ident) -> Option<usize> {
        let message = match ty {
            Type::Struct(i) => {
                let s = &self.structs[i];
                if let Some(k) = s.fields.iter().position(|f| f.name.name == name.name) {
                    return Some(k);
                }
                format!(
                    "struct '{}' has no field '{}'",
                    self.type_name(ty),
                    name.name
                )
            }
            Type::Named(_) | Type::ArrayExpr(_) => return None,
            _ => format!("{} has no fields", self.type_name(ty)),
        };
        self.error(name.span, message);
        None
    }

    /// The name of a `const` field anywhere inside `ty`, including in nested structs.
    fn const_field(&self, ty: Type) -> Option<String> {
        if let Type::Array(k) = ty {
            return self.const_field(self.arrays[k].elem);
        }
        let Type::Struct(i) = ty else {
            return None;
        };
        self.structs[i].fields.iter().find_map(|f| {
            if f.is_const {
                Some(f.name.name.clone())
            } else {
                self.const_field(f.ty)
            }
        })
    }

    fn return_value(&mut self, value: Option<&mut Expr>, span: Span) {
        let ret = self.ret;
        match value {
            // In an error union function, an error value returns that error.
            Some(e) if self.fail.is_some() && (ret != Type::Void || !untyped(e)) => {
                let Some(got) = self.expr(e, (ret != Type::Void).then_some(ret)) else {
                    return;
                };
                if let Type::Error(t) = got {
                    let errors = match &e.value {
                        Some(v) => Errors::Code(v.int() as u16),
                        None => Errors::Set(t),
                    };
                    self.produced[self.func_id].push(Source {
                        errors,
                        span: e.span,
                        call: None,
                    });
                } else if ret == Type::Void {
                    let message = format!(
                        "'{}' can only return an error, found {}",
                        self.func,
                        self.type_name(got)
                    );
                    self.error(e.span, message);
                } else {
                    self.mismatch(e, got, ret);
                    self.dangling(e);
                }
            }
            Some(e) if ret == Type::Void => {
                let message = format!("cannot return a value from void function '{}'", self.func);
                self.error(e.span, message);
            }
            Some(e) => {
                self.check(e, ret);
                self.dangling(e);
            }
            None if ret != Type::Void => {
                let message = format!("missing return value of type {}", self.type_name(ret));
                self.error(span, message);
            }
            None => {}
        }
    }

    /// Reports returning `e` if it points into a local or parameter.
    fn dangling(&mut self, e: &Expr) {
        if let ExprKind::Addr { operand } = &e.kind
            && let Some((what, name)) = self.local_root(operand)
        {
            let message = format!("cannot return the address of {what} '{name}'");
            self.error(e.span, message);
        }
        if let ExprKind::Ptr { base } = &e.kind
            && matches!(base.ty, Some(Type::Array(_)))
            && let Some((what, name)) = self.local_root(base)
        {
            let message = format!("cannot return a pointer into {what} '{name}'");
            self.error(e.span, message);
        }
        if let ExprKind::Slice { base, .. } = &e.kind
            && matches!(base.ty, Some(Type::Array(_)))
            && let Some((what, name)) = self.local_root(base)
        {
            let message = format!("cannot return a slice of {what} '{name}'");
            self.error(e.span, message);
        }
    }

    fn call_stmt(&mut self, e: &mut Expr) {
        let Some(ty) = self.effect(e) else {
            return;
        };
        if ty != Type::Void
            && let Some(name) = called(e)
        {
            let message = format!("ignored return value of '{name}'");
            self.warning(e.span, message);
        }
    }

    /// Types `e`, a call, maybe under `try`, `catch` or postfix `!`, as a statement, whose
    /// result may be void.
    fn effect(&mut self, e: &mut Expr) -> Option<Type> {
        let span = e.span;
        let ty = match &mut e.kind {
            ExprKind::Call {
                path,
                args,
                context,
                func,
            } => self.call(path, args, *context, func),
            ExprKind::Builtin { name, args, shown } => {
                self.builtin(name, args, shown).map(|(ty, _)| ty)
            }
            ExprKind::Try { operand } => self.try_expr(span, operand, None, true),
            ExprKind::Unwrap { operand } => self.unwrap(span, operand, None, true),
            ExprKind::Catch {
                operand,
                handler,
                span,
            } => self.catch(*span, operand, handler, None, true),
            _ => unreachable!("the parser only accepts calls as statements"),
        };
        e.ty = ty;
        ty
    }

    /// Checks `f`, which checks what a `try` or `catch` covers. Returns its result and the
    /// errors in its reach.
    fn covered<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> (R, Vec<Source>) {
        self.covers.push(Vec::new());
        let saved = self.cover.replace(self.covers.len() - 1);
        let r = f(self);
        self.cover = saved;
        let sources = self.covers.pop().expect("pushed above");
        (r, sources)
    }

    /// Checks `f`, which checks statements inside an expression: no `try` or `catch` reaches
    /// into them.
    fn uncovered<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let saved = self.cover.take();
        let r = f(self);
        self.cover = saved;
        r
    }

    /// Notes that a `try` or `catch`, if one reaches the operation at `span`, handles `Fault`
    /// error `code` there.
    fn fault(&mut self, code: u16, span: Span) {
        if let Some(c) = self.cover {
            self.covers[c].push(Source {
                errors: Errors::Code(code),
                span,
                call: None,
            });
        }
    }

    /// The `Fault` errors integer operator `op` can produce, given its right side.
    fn arithmetic_faults(&mut self, op: BinOp, rhs: &Expr, ty: Type, span: Span) {
        let divisor = rhs.value.as_ref().map(Value::int);
        match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul => self.fault(OVERFLOW, span),
            BinOp::Div | BinOp::Rem => {
                if divisor.is_none() {
                    self.fault(DIV_BY_ZERO, span);
                }
                // `MIN % -1` is 0, which isn't an overflow.
                if op == BinOp::Div && ty.is_signed() && divisor.is_none_or(|d| d == -1) {
                    self.fault(OVERFLOW, span);
                }
            }
            _ => {}
        }
    }

    /// Passes the errors in the reach of the `try` at `span` on to the caller. `before` is the
    /// path from before the `try`.
    fn pass_on(&mut self, span: Span, before: &Path, sources: Vec<Source>) {
        if self.deferring.is_some() && self.const_ctx.is_none() {
            self.error(span, "'try' is not allowed in deferred code");
            return;
        }
        if self.fail.is_none() || self.const_ctx.is_some() {
            let message = "'try' is only allowed in a function that returns an error union";
            self.error(span, message);
            return;
        }
        if sources.is_empty() {
            self.warning(span, "'try' has no effect");
            return;
        }
        // The function may return here, without a call to itself, running every `defer` and
        // `errdefer`.
        self.escapes |= before.live && !before.recursed;
        self.produced[self.func_id].extend(sources);
        let now = self.path();
        self.resume(before.clone());
        self.run_defers(0, true);
        self.resume(now);
    }

    /// `try operand`, at `span`. `stmt` if it's a statement, where `operand` may be void.
    fn try_expr(
        &mut self,
        span: Span,
        operand: &mut Expr,
        hint: Option<Type>,
        stmt: bool,
    ) -> Option<Type> {
        let before = self.path();
        let (ty, sources) = self.covered(|s| {
            if stmt {
                s.effect(operand)
            } else {
                s.expr(operand, hint)
            }
        });
        let span = Span {
            start: span.start,
            end: span.start + "try".len(),
        };
        self.pass_on(span, &before, sources);
        ty
    }

    /// `operand!`, at `span`: `operand` must be a call that can fail.
    fn unwrap(
        &mut self,
        span: Span,
        operand: &mut Expr,
        hint: Option<Type>,
        stmt: bool,
    ) -> Option<Type> {
        let is_call = matches!(operand.kind, ExprKind::Call { .. });
        self.unwrapped = is_call;
        let ty = if stmt {
            self.effect(operand)
        } else {
            self.expr(operand, hint)
        };
        self.unwrapped = false;
        let fails = match operand.kind {
            ExprKind::Call { func: Some(i), .. } => Some(self.sigs[i].fails.is_some()),
            // A call that wasn't resolved was already reported.
            ExprKind::Call { func: None, .. } => None,
            _ => Some(false),
        };
        if fails == Some(false) {
            let bang = Span {
                start: span.end - 1,
                end: span.end,
            };
            self.error(bang, "postfix '!' needs a call that can fail");
        }
        ty
    }

    /// `operand catch handler`, with `catch` at `span`. `stmt` if it's a statement, where
    /// `operand` may be void and a handler block may fall through.
    fn catch(
        &mut self,
        span: Span,
        operand: &mut Expr,
        handler: &mut CatchKind,
        hint: Option<Type>,
        stmt: bool,
    ) -> Option<Type> {
        if let Some(ctx) = self.const_ctx {
            self.error(span, format!("{ctx} cannot use 'catch'"));
            return None;
        }
        let before = self.path();
        let (ty, sources) = self.covered(|s| {
            if stmt {
                s.effect(operand)
            } else {
                s.expr(operand, hint)
            }
        });
        if sources.is_empty() {
            self.warning(span, "'catch' has no effect");
        }
        let set = self.sets.len();
        self.sets.push(Set {
            name: String::new(),
            module: None,
            is_pub: false,
            variants: Vec::new(),
            members: Vec::new(),
            codes: BTreeSet::new(),
            from: sources,
            eval: Eval::Done,
        });
        // A failure can happen anywhere in the operand, so each handler starts from the path
        // before it.
        let mut exits = vec![self.path()];
        match handler {
            CatchKind::Value(v) => {
                self.resume(before.clone());
                self.catch_value(v, ty);
                exits.push(self.path());
            }
            CatchKind::Leave(s) => {
                self.resume(before.clone());
                self.uncovered(|s2| s2.stmt(s));
            }
            CatchKind::Arms(arms) => {
                self.else_last(arms);
                self.error_arms(span, arms, set, "catch");
                for arm in arms.iter_mut() {
                    self.resume(before.clone());
                    match &mut arm.body {
                        CatchBody::Expr(v) => self.catch_value(v, ty),
                        CatchBody::Leave(s) => self.uncovered(|s2| s2.stmt(s)),
                        CatchBody::Block(body, open) => {
                            self.uncovered(|s2| s2.scoped(body));
                            self.must_leave(*open, stmt);
                        }
                    }
                    if self.live {
                        exits.push(self.path());
                    }
                }
            }
            CatchKind::Named { name, body, open } => {
                self.resume(before.clone());
                self.scopes.push(Vec::new());
                let local = Local {
                    ty: Type::Error(set),
                    kind: LocalKind::Const,
                    value: None,
                    used: false,
                    span: name.span,
                    reported: false,
                };
                self.declare_local(name, "variable", local);
                self.uncovered(|s| s.stmts(body));
                self.exit_scope();
                self.must_leave(*open, stmt);
                if self.live {
                    exits.push(self.path());
                }
            }
        }
        self.join(exits);
        ty
    }

    /// Checks the fallback value of a `catch` whose operand has type `ty`.
    fn catch_value(&mut self, v: &mut Expr, ty: Option<Type>) {
        match ty {
            Some(Type::Void) if v.is_call() => {
                if let Some(got) = self.effect(v)
                    && got != Type::Void
                {
                    let message = format!("expected void, found {}", self.type_name(got));
                    self.error(v.span, message);
                }
            }
            Some(Type::Void) => self.error(v.span, "expected void, found a value"),
            Some(ty) => self.check(v, ty),
            // The operand had an error; the value is still checked for its own.
            None if untyped(v) => {}
            None => {
                self.expr(v, None);
            }
        }
    }

    /// Reports a handler block, opening at `open`, that falls through where the `catch` needs a
    /// value.
    fn must_leave(&mut self, open: Span, stmt: bool) {
        if self.live && !stmt {
            let message = "this block must leave with 'return', 'break' or 'continue'";
            self.error(open, message);
        }
    }

    /// Reports an `else` arm that isn't last.
    fn else_last<T>(&mut self, arms: &[Arm<T>]) {
        let Some((_, rest)) = arms.split_last() else {
            return;
        };
        for arm in rest {
            if arm.patterns.is_empty() {
                self.error(arm.span, "'else' must be the last arm");
            }
        }
    }

    /// Checks the patterns of arms on errors of set `set`, of a `catch` or `match` at `span`.
    /// Which errors they cover is checked once every set is inferred.
    fn error_arms<T>(&mut self, span: Span, arms: &mut [Arm<T>], set: usize, what: &'static str) {
        let mut checked = Vec::new();
        let mut els = None;
        for arm in arms.iter_mut() {
            if arm.patterns.is_empty() {
                els = Some(arm.span);
                continue;
            }
            let mut patterns = Vec::new();
            for p in &mut arm.patterns {
                if let Some((codes, message)) = self.error_pattern(p) {
                    p.errors = codes.clone();
                    patterns.push((codes, p.span, message));
                }
            }
            checked.push(ErrorArm {
                span: arm.span,
                patterns,
            });
        }
        let pending = Pending::Arms {
            set,
            arms: checked,
            els,
            span,
            what,
            module: self.module,
        };
        self.pending
            .push((pending, self.chain.clone(), self.func_id));
    }

    /// The codes of the errors pattern `p` matches, and what to report if none of them can occur.
    fn error_pattern(&mut self, p: &mut Pattern) -> Option<(Vec<u16>, String)> {
        let e = match &mut p.kind {
            PatternKind::Range { .. } => {
                self.error(p.span, "range pattern on errors");
                return None;
            }
            PatternKind::Value(e) => e,
        };
        let span = e.span;
        let found = match &e.kind {
            ExprKind::Name(name) if !self.locals.contains_key(name) => self.top(self.module, name),
            ExprKind::Path(path) => self.lookup(self.module, path),
            _ => None,
        };
        match found {
            Some(Res::ErrorVariant(_, code)) => {
                let name = &self.error_names[usize::from(code) - 1];
                Some((vec![code], format!("error '{name}' cannot occur here")))
            }
            Some(Res::Item(Name::Error(t))) => {
                let codes = self.sets[t].codes.iter().copied().collect();
                let name = self.type_name(Type::Error(t));
                Some((codes, format!("no error of '{name}' can occur here")))
            }
            Some(Res::Item(Name::Const(i))) => {
                e.kind = ExprKind::Global(i);
                let (ty, value) = self.global(i, span)?;
                let Type::Error(_) = ty else {
                    let message = format!("expected an error, found {}", self.type_name(ty));
                    self.error(span, message);
                    return None;
                };
                let code = value?.int() as u16;
                let name = &self.error_names[usize::from(code) - 1];
                Some((vec![code], format!("error '{name}' cannot occur here")))
            }
            // A path that names nothing was already reported.
            None if matches!(e.kind, ExprKind::Path(_)) => None,
            _ => {
                self.error(span, "expected an error or an error set");
                None
            }
        }
    }

    /// Infers the error set of every function that returns `!T`, over the call graph: callees
    /// first, and the functions of a strongly connected component (mutual recursion) together,
    /// to a fixed point. Then fills in the sets of the `catch`es.
    fn infer(&mut self) {
        let deps: Vec<Vec<usize>> = self
            .produced
            .iter()
            .map(|sources| {
                let mut deps = Vec::new();
                for s in sources {
                    self.funcs_in(s.errors, &mut deps);
                }
                deps
            })
            .collect();
        self.fn_sets = self
            .sigs
            .iter()
            .map(|sig| match sig.fails {
                Some(Fail::Explicit(t)) => self.sets[t].codes.clone(),
                _ => BTreeSet::new(),
            })
            .collect();
        for component in components(&deps) {
            loop {
                let mut changed = false;
                for &f in &component {
                    if self.sigs[f].fails != Some(Fail::Inferred) {
                        continue;
                    }
                    let mut codes = BTreeSet::new();
                    for s in &self.produced[f] {
                        self.collect(s.errors, &mut codes);
                    }
                    if codes != self.fn_sets[f] {
                        self.fn_sets[f] = codes;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        for t in 0..self.sets.len() {
            if self.sets[t].from.is_empty() {
                continue;
            }
            let mut codes = BTreeSet::new();
            for s in &self.sets[t].from {
                self.collect(s.errors, &mut codes);
            }
            self.sets[t].codes = codes;
        }
    }

    /// The functions with an inferred set whose errors `errors` includes.
    fn funcs_in(&self, errors: Errors, out: &mut Vec<usize>) {
        match errors {
            Errors::Code(_) => {}
            Errors::Func(f) => out.push(f),
            Errors::Set(t) => {
                for s in &self.sets[t].from {
                    self.funcs_in(s.errors, out);
                }
            }
        }
    }

    /// Adds the codes of `errors`, as inferred so far, to `out`.
    fn collect(&self, errors: Errors, out: &mut BTreeSet<u16>) {
        match errors {
            Errors::Code(c) => {
                out.insert(c);
            }
            Errors::Func(f) => out.extend(&self.fn_sets[f]),
            Errors::Set(t) if self.sets[t].from.is_empty() => out.extend(&self.sets[t].codes),
            Errors::Set(t) => {
                for s in &self.sets[t].from {
                    self.collect(s.errors, out);
                }
            }
        }
    }

    /// The name of the error with `code`.
    fn error_name(&self, code: u16) -> &str {
        &self.error_names[usize::from(code) - 1]
    }

    /// Runs the checks that need every error set inferred.
    fn settle(&mut self) {
        for (p, chain, f) in mem::take(&mut self.pending) {
            self.func_id = f;
            self.copy = self.inst_of.get(&f).copied();
            self.chain = chain;
            match p {
                Pending::Fits {
                    from,
                    to,
                    span,
                    module,
                } => {
                    self.module = module;
                    let codes = &self.sets[to].codes;
                    if let Some(&c) = self.sets[from].codes.difference(codes).next() {
                        let message = format!(
                            "expected {}, found {}, which includes '{}'",
                            self.type_name(Type::Error(to)),
                            self.type_name(Type::Error(from)),
                            self.error_name(c)
                        );
                        self.error(span, message);
                    }
                }
                Pending::Arms {
                    set,
                    arms,
                    els,
                    span,
                    what,
                    module,
                } => {
                    self.module = module;
                    let possible = self.sets[set].codes.clone();
                    let mut covered = BTreeSet::new();
                    for arm in arms {
                        let mut new = false;
                        let mut impossible = false;
                        let mut hits = Vec::new();
                        for (codes, at, message) in arm.patterns.iter() {
                            let hit: BTreeSet<u16> = codes
                                .iter()
                                .copied()
                                .filter(|c| possible.contains(c))
                                .collect();
                            if hit.is_empty() {
                                self.error(*at, message.clone());
                                impossible = true;
                            }
                            new |= !hit.is_subset(&covered);
                            hits.push(hit);
                        }
                        if !impossible && !new && !arm.patterns.is_empty() {
                            self.warning(arm.span, "unreachable code");
                        }
                        covered.extend(hits.into_iter().flatten());
                    }
                    match (els, possible.difference(&covered).next()) {
                        (Some(at), None) => self.warning(at, "unreachable code"),
                        (None, Some(&c)) => {
                            let message = format!(
                                "{what} is not exhaustive: {} not covered",
                                self.error_name(c)
                            );
                            self.error(span, message);
                        }
                        _ => {}
                    }
                }
            }
        }
        for f in 0..self.sigs.len() {
            self.module = self.sigs[f].module;
            self.chain = self.func_ctx[f].chain.clone();
            self.func_id = f;
            self.copy = self.inst_of.get(&f).copied();
            match self.sigs[f].fails {
                Some(Fail::Explicit(t)) => {
                    for s in mem::take(&mut self.produced[f]) {
                        let mut codes = BTreeSet::new();
                        self.collect(s.errors, &mut codes);
                        let Some(&c) = codes.difference(&self.sets[t].codes).next() else {
                            continue;
                        };
                        let (name, set) = (self.error_name(c), self.type_name(Type::Error(t)));
                        let message = match &s.call {
                            Some(callee) => {
                                format!("error '{name}' from '{callee}' is not in {set}")
                            }
                            None => format!("error '{name}' is not in {set}"),
                        };
                        self.error(s.span, message);
                    }
                }
                Some(Fail::Inferred) if self.fn_sets[f].is_empty() => {
                    let span = self.sigs[f].fail_span;
                    self.warning(span, "function never returns an error");
                }
                _ => {}
            }
        }
        self.chain.clear();
        self.copy = None;
    }

    /// Checks a call of `path`, and sets `func` to the function called.
    fn call(
        &mut self,
        path: &[Ident],
        args: &mut [Expr],
        context: Option<usize>,
        func: &mut Option<usize>,
    ) -> Option<Type> {
        let (name, span) = (path_text(path), path_span(path));
        // Only this call is under the `!`, not those in its arguments.
        let unwrapped = mem::take(&mut self.unwrapped);
        if let Some(ctx) = self.const_ctx {
            self.error(span, format!("{ctx} cannot call functions"));
            return None;
        }
        let found = if path.len() > 1 {
            Some(self.lookup(self.module, path)?)
        } else if self.locals.contains_key(&name) {
            None
        } else {
            let found = self.top(self.module, &name);
            if found.is_none() {
                self.error(span, format!("unknown function '{name}'"));
                return None;
            }
            found
        };
        let Some(Res::Item(Name::Func(mut i))) = found else {
            self.error(span, format!("'{name}' is not a function"));
            return None;
        };
        // A generic function's type arguments come first, and pick the instantiation called.
        let mut skip = 0;
        if let Some(generic) = self.generic_funcs.get(&i) {
            skip = generic.type_params.len();
            let count = skip + generic.params.len();
            if args.len() != count {
                let plural = if count == 1 { "" } else { "s" };
                let message = format!(
                    "'{name}' takes {count} argument{plural}, found {}",
                    args.len()
                );
                self.error(span, message);
                return None;
            }
            let types: Vec<Option<Type>> =
                args[..skip].iter().map(|a| self.type_arg_expr(a)).collect();
            let types = types.into_iter().collect::<Option<Vec<Type>>>()?;
            i = self.instance(i, types, span)?;
        }
        *func = Some(i);
        let sig = self.sigs[i].clone();
        if sig.is_run {
            let message = format!("cannot call 'run' function '{name}'");
            self.error(span, message);
        }
        let args = &mut args[skip..];
        let split = context.map(|c| c.saturating_sub(skip));
        let params = sig.params.clone();
        match (sig.context, split) {
            (Some(at), Some(split)) => {
                let (data, rest) = args.split_at_mut(split);
                self.check_args(&name, span, data, &params[..at], "");
                self.check_args(&name, span, rest, &params[at..], "context ");
            }
            (None, None) => self.check_args(&name, span, args, &params, ""),
            (Some(_), None) => {
                let message = format!("'{name}' takes a context group, after a ';'");
                self.error(span, message);
            }
            (None, Some(_)) => self.error(span, format!("'{name}' takes no context group")),
        }
        if i == self.func_id && self.live {
            self.recursed = true;
            self.self_call.get_or_insert(span);
        }
        if let Some(fail) = sig.fails
            && !unwrapped
        {
            let errors = match fail {
                Fail::Inferred => Errors::Func(i),
                Fail::Explicit(t) => Errors::Set(t),
            };
            match self.cover {
                Some(c) => self.covers[c].push(Source {
                    errors,
                    span,
                    call: Some(name),
                }),
                None => self.error(span, format!("unhandled error: '{name}' can fail")),
            }
        }
        if unknown(sig.ret) {
            return None;
        }
        Some(sig.ret)
    }

    /// Checks the arguments of one group of a call of `name`, at `span`, against its parameters'
    /// types: the data group, or with `what` set to "context ", the context group.
    fn check_args(
        &mut self,
        name: &str,
        span: Span,
        args: &mut [Expr],
        params: &[Type],
        what: &str,
    ) {
        if args.len() != params.len() {
            let plural = if params.len() == 1 { "" } else { "s" };
            let message = format!(
                "'{name}' takes {} {what}argument{plural}, found {}",
                params.len(),
                args.len()
            );
            self.error(span, message);
        }
        for (arg, &ty) in args.iter_mut().zip(params) {
            self.check(arg, ty);
        }
    }

    /// Types a builtin call, `@name(args)`, and folds it if constant. Sets `shown` for
    /// `@bytes_as`.
    fn builtin(&mut self, name: &Ident, args: &mut [Expr], shown: &mut Option<String>) -> Typed {
        let builtin = name.name.as_str();
        let uses_memory = matches!(builtin, "slice_from" | "bytes_as" | "as_bytes");
        if uses_memory && let Some(ctx) = self.const_ctx {
            self.error(name.span, format!("{ctx} cannot use pointers"));
            return None;
        }
        match builtin {
            "debug" => {
                if args.len() != 1 {
                    let message = format!("'@debug' takes 1 argument, found {}", args.len());
                    self.error(name.span, message);
                }
                // Every type but void can be printed, and a void call is rejected as a value.
                for arg in args {
                    self.expr(arg, None);
                }
                Some((Type::Void, None))
            }
            "sizeof" | "alignof" => {
                if !self.arg_count(name, args, 1) {
                    return None;
                }
                let ty = self.type_operand(name, &args[0])?;
                let layout = self.layout(ty, args[0].span)?;
                let v = if builtin == "sizeof" {
                    layout.size
                } else {
                    layout.align
                };
                Some((Type::Usize, Some(Value::Int(v.into()))))
            }
            "slice_from" => {
                if !self.arg_count(name, args, 2) {
                    return None;
                }
                let ptr = self.expr(&mut args[0], None);
                self.check(&mut args[1], Type::Usize);
                let ptr = ptr?;
                let Type::Ptr(k) = ptr else {
                    let found = self.type_name(ptr);
                    let message = format!("'@slice_from' needs a pointer, found {found}");
                    self.error(args[0].span, message);
                    return None;
                };
                let Pointer { to, is_const } = self.pointers[k];
                let slice = Slice { elem: to, is_const };
                Some((Type::Slice(intern(&mut self.slices, slice)), None))
            }
            "bytes_as" => {
                if !self.arg_count(name, args, 2) {
                    return None;
                }
                let elem = self.type_operand(name, &args[0]);
                let bytes = self.expr(&mut args[1], None)?;
                let is_const = match bytes {
                    Type::Slice(k) if self.slices[k].elem == Type::U8 => self.slices[k].is_const,
                    _ => {
                        let found = self.type_name(bytes);
                        let message = format!("'@bytes_as' needs a byte slice, found {found}");
                        self.error(args[1].span, message);
                        return None;
                    }
                };
                let elem = elem?;
                self.layout(elem, args[0].span)?;
                self.fault(BAD_CAST, name.span);
                *shown = Some(self.type_text(elem, false));
                let slice = Slice { elem, is_const };
                Some((Type::Slice(intern(&mut self.slices, slice)), None))
            }
            "as_bytes" => {
                if !self.arg_count(name, args, 1) {
                    return None;
                }
                let ty = self.expr(&mut args[0], None)?;
                let Type::Slice(k) = ty else {
                    let found = self.type_name(ty);
                    let message = format!("'@as_bytes' needs a slice, found {found}");
                    self.error(args[0].span, message);
                    return None;
                };
                let Slice { elem, is_const } = self.slices[k];
                self.layout(elem, args[0].span)?;
                let slice = Slice {
                    elem: Type::U8,
                    is_const,
                };
                Some((Type::Slice(intern(&mut self.slices, slice)), None))
            }
            "syscall_x86_64" => {
                if let Some(ctx) = self.const_ctx {
                    self.error(name.span, format!("{ctx} cannot make syscalls"));
                    return None;
                }
                if std::env::consts::ARCH != "x86_64" {
                    self.error(name.span, "'@syscall_x86_64' requires an x86_64 target");
                }
                if args.is_empty() || args.len() > 7 {
                    let message = format!(
                        "'@syscall_x86_64' takes a number and 0 to 6 arguments, found {} values",
                        args.len()
                    );
                    self.error(name.span, message);
                }
                // Untyped literals take the result type, so negative values like -100 work.
                for (n, arg) in args.iter_mut().enumerate() {
                    let Some(ty) = self.expr(arg, Some(Type::Isize)) else {
                        continue;
                    };
                    if n == 0 && !ty.is_integer() {
                        let message = format!(
                            "syscall number must be an integer, found {}",
                            self.type_name(ty)
                        );
                        self.error(arg.span, message);
                    } else if !ty.is_integer() && !matches!(ty, Type::Ptr(_)) {
                        let message = format!(
                            "syscall argument must be an integer or a pointer, found {}",
                            self.type_name(ty)
                        );
                        self.error(arg.span, message);
                    }
                }
                Some((Type::Isize, None))
            }
            _ => {
                self.error(name.span, format!("unknown builtin '@{}'", name.name));
                None
            }
        }
    }

    /// Whether builtin `name` has the `n` arguments it takes. Reports it if not.
    fn arg_count(&mut self, name: &Ident, args: &[Expr], n: usize) -> bool {
        if args.len() != n {
            let plural = if n == 1 { "" } else { "s" };
            let message = format!(
                "'@{}' takes {n} argument{plural}, found {}",
                name.name,
                args.len()
            );
            self.error(name.span, message);
        }
        args.len() == n
    }

    /// The type that `e`, the type argument of builtin `name`, names, resolved. `None` after an
    /// error, or for `void`, which has no layout.
    fn type_operand(&mut self, name: &Ident, e: &Expr) -> Option<Type> {
        let mut ty = self.written_type(e)?;
        self.resolve(&mut ty, e.span);
        if ty == Type::Void {
            self.error(e.span, format!("'@{}' cannot take void", name.name));
            return None;
        }
        (!unknown(ty)).then_some(ty)
    }

    /// The size and alignment of resolved type `ty`, or `None` after an error. A type whose
    /// layout depends on itself, through an array length, is reported at `span`.
    fn layout(&mut self, ty: Type, span: Span) -> Option<Layout> {
        if !self.sized(ty, span) {
            return None;
        }
        ast::layout(ty, &self.enums, &self.structs, &self.arrays)
    }

    /// Whether `ty`'s layout can be computed: every enum and struct in it is declared, and none
    /// is inside its own layout. Reports one that is at `span`.
    fn sized(&mut self, ty: Type, span: Span) -> bool {
        match ty {
            Type::Array(k) => self.sized(self.arrays[k].elem, span),
            Type::Enum(i) => {
                if self.enum_declared[i] == Eval::InProgress {
                    let message = format!("enum '{}' depends on itself", self.enums[i].name.name);
                    self.error(span, message);
                    return false;
                }
                self.declare_enum(i);
                true
            }
            Type::Struct(i) => {
                if self.struct_declared[i] == Eval::InProgress || self.sizing.contains(&i) {
                    let message = format!("struct '{}' depends on itself", self.struct_label(i));
                    self.error(span, message);
                    return false;
                }
                self.declare_struct(i);
                self.sizing.push(i);
                let mut ok = true;
                for k in 0..self.structs[i].fields.len() {
                    if !self.sized(self.structs[i].fields[k].ty, span) {
                        ok = false;
                        break;
                    }
                }
                self.sizing.pop();
                ok
            }
            _ => true,
        }
    }

    /// Checks `e` against the type it must have.
    fn check(&mut self, e: &mut Expr, want: Type) {
        // An unknown type was already reported.
        if unknown(want) {
            return;
        }
        if let Some(got) = self.expr(e, Some(want)) {
            self.mismatch(e, got, want);
        }
    }

    /// Reports `e`, of type `got`, if it can't be used where `want` is expected.
    fn mismatch(&mut self, e: &Expr, got: Type, want: Type) {
        if !self.converts(got, want, e.span) {
            let message = format!(
                "expected {}, found {}",
                self.type_name(want),
                self.type_name(got)
            );
            self.error(e.span, message);
        }
    }

    /// Whether a value of type `from`, at `span`, can be used where `to` is expected. Whether
    /// one error set fits in another is checked once every set is inferred.
    fn converts(&mut self, from: Type, to: Type, span: Span) -> bool {
        if let (Type::Error(a), Type::Error(b)) = (from, to) {
            if a != b {
                let pending = Pending::Fits {
                    from: a,
                    to: b,
                    span,
                    module: self.module,
                };
                self.pending
                    .push((pending, self.chain.clone(), self.func_id));
            }
            return true;
        }
        from == to || self.adds_const(from, to)
    }

    /// Whether `from` is `*T` and `to` is `*const T`, or `from` is `[T]` and `to` is
    /// `[const T]`, the implicit conversions.
    fn adds_const(&self, from: Type, to: Type) -> bool {
        match (from, to) {
            (Type::Ptr(a), Type::Ptr(b)) => {
                self.pointers[a].to == self.pointers[b].to && self.pointers[b].is_const
            }
            (Type::Slice(a), Type::Slice(b)) => {
                self.slices[a].elem == self.slices[b].elem && self.slices[b].is_const
            }
            _ => false,
        }
    }

    /// Types `e` and folds it if constant. `hint` is the type a literal takes when
    /// nothing else decides it; the caller still checks the result type.
    fn expr(&mut self, e: &mut Expr, hint: Option<Type>) -> Option<Type> {
        if hint.is_none() && untyped(e) {
            self.error(e.span, "cannot infer type of literal");
            return None;
        }
        if matches!(
            e.kind,
            ExprKind::Name(_) | ExprKind::Path(_) | ExprKind::Global(_)
        ) {
            let (ty, value) = self.named(e)?;
            e.ty = Some(ty);
            e.value = value;
            return Some(ty);
        }
        let span = e.span;
        let (ty, value) = match &mut e.kind {
            ExprKind::Int(v) => {
                let ty = hint.expect("untyped literals without a hint are rejected above");
                (ty, Some(self.int_literal(i128::from(*v), ty, span)?))
            }
            ExprKind::Float(text) => {
                let ty = hint.expect("untyped literals without a hint are rejected above");
                let v = match ty {
                    Type::F32 => text.parse::<f32>().map(f64::from),
                    Type::F64 => text.parse::<f64>(),
                    _ => {
                        let message =
                            format!("expected {}, found float literal", self.type_name(ty));
                        self.error(span, message);
                        return None;
                    }
                }
                .expect("the lexer only accepts valid float literals");
                if v.is_infinite() {
                    self.error(span, format!("float literal out of range for {ty}"));
                    return None;
                }
                (ty, Some(Value::Float(v)))
            }
            ExprKind::Type(_) => {
                self.error(span, "a type cannot be used as a value");
                return None;
            }
            ExprKind::Char(c) => (Type::U8, Some(Value::Int(i128::from(*c)))),
            ExprKind::Bool(b) => (Type::Bool, Some(Value::Int(i128::from(*b)))),
            ExprKind::Name(_) | ExprKind::Path(_) | ExprKind::Global(_) => {
                unreachable!("names are typed above")
            }
            ExprKind::Call {
                path,
                args,
                context,
                func,
            } => {
                let ty = self.call(path, args, *context, func)?;
                if ty == Type::Void {
                    let message = format!("void function '{}' used as a value", path_text(path));
                    self.error(span, message);
                    return None;
                }
                (ty, None)
            }
            ExprKind::Builtin { name, args, shown } => {
                let (ty, value) = self.builtin(name, args, shown)?;
                if ty == Type::Void {
                    let message = format!("void builtin '@{}' used as a value", name.name);
                    self.error(span, message);
                    return None;
                }
                (ty, value)
            }
            ExprKind::Unary {
                op: UnaryOp::Neg,
                operand,
            } => self.neg(operand, hint, span)?,
            ExprKind::Unary {
                op: UnaryOp::Not,
                operand,
            } => {
                let ty = self.expr(operand, Some(Type::Bool))?;
                if ty != Type::Bool {
                    self.error(span, format!("cannot apply '!' to {}", self.type_name(ty)));
                    return None;
                }
                let value = operand.value.as_ref().map(|v| Value::Int(1 - v.int()));
                (Type::Bool, value)
            }
            ExprKind::Binary {
                op,
                op_span,
                lhs,
                rhs,
            } => self.binary(*op, *op_span, lhs, rhs, hint)?,
            ExprKind::If { cond, then, els } => self.if_expr(cond, then, els, hint)?,
            ExprKind::Match { scrutinee, arms } => self.match_expr(span, scrutinee, arms, hint)?,
            ExprKind::Cast {
                operand,
                ty,
                ty_span,
                lossy,
                op_span,
            } => {
                self.resolve(ty, *ty_span);
                self.cast(operand, *ty, *lossy, *op_span)?
            }
            ExprKind::StructLit {
                ty,
                ty_span,
                fields,
            } => self.struct_lit(*ty, *ty_span, fields)?,
            ExprKind::Field { base, name, index } => {
                let base_ty = self.expr(base, None)?;
                if let Type::Ptr(_) = base_ty {
                    self.field_of_pointer(base, name);
                    return None;
                }
                let k = self.field_index(base_ty, name)?;
                *index = Some(k);
                let Type::Struct(i) = base_ty else {
                    unreachable!("only structs have fields")
                };
                let ty = self.structs[i].fields[k].ty;
                if unknown(ty) {
                    return None;
                }
                let value = match &base.value {
                    Some(Value::Struct(fields)) => Some(fields[k].clone()),
                    _ => None,
                };
                (ty, value)
            }
            ExprKind::Deref { .. } | ExprKind::Addr { .. } | ExprKind::Ptr { .. }
                if self.const_ctx.is_some() =>
            {
                let ctx = self.const_ctx.expect("checked by the guard");
                self.error(span, format!("{ctx} cannot use pointers"));
                return None;
            }
            ExprKind::Deref { operand } => (self.pointee(operand)?.1.to, None),
            ExprKind::Addr { operand } => (self.addr(operand)?, None),
            ExprKind::Ptr { base } => (self.ptr(base)?, None),
            ExprKind::Str(bytes) => {
                let k = intern(
                    &mut self.slices,
                    Slice {
                        elem: Type::U8,
                        is_const: true,
                    },
                );
                let value = Value::Slice(ConstSlice::Str(bytes.clone()));
                (Type::Slice(k), Some(value))
            }
            ExprKind::ArrayLit(elems) => {
                let (ty, elem, len) = self.array_type(span, hint)?;
                for e in elems.iter_mut() {
                    self.check(e, elem);
                }
                if elems.len() as u64 != len {
                    let found = elems.len();
                    self.error(span, format!("expected {len} elements, found {found}"));
                    return None;
                }
                let value = elems
                    .iter()
                    .map(|e| e.value.clone())
                    .collect::<Option<Vec<Value>>>()
                    .map(Value::Array);
                (ty, value)
            }
            ExprKind::ArrayFill(v) => {
                let (ty, elem, len) = self.array_type(span, hint)?;
                self.check(v, elem);
                let value = v.value.clone().map(|v| Value::Fill(Box::new(v), len));
                (ty, value)
            }
            ExprKind::Index { base, index } => {
                let Some(ty) = self.expr(base, None) else {
                    self.check(index, Type::Usize);
                    return None;
                };
                let elem = self.element(base, ty, index)?;
                let value = match (&base.value, &index.value) {
                    _ if self.untaken > 0 => None,
                    (Some(a @ (Value::Array(_) | Value::Fill(..))), Some(i)) => {
                        Some(a.elem(i.int() as u64).clone())
                    }
                    _ => None,
                };
                (elem, value)
            }
            ExprKind::Slice {
                base,
                lo,
                hi,
                inclusive,
            } => self.slice(base, lo.as_deref_mut(), hi.as_deref_mut(), *inclusive)?,
            ExprKind::Len { base } => {
                // An array's length is in its type, so a global const isn't evaluated for it. A
                // slice's length is read at runtime, which needs its value.
                let ty = match self.global_path(base) {
                    Some(Some(ty @ Type::Array(_))) => ty,
                    Some(None) => return None,
                    _ => self.expr(base, None)?,
                };
                let value = match ty {
                    // The length is part of the type, but a call in the base still runs.
                    Type::Array(k) => {
                        (!has_call(base)).then(|| Value::Int(self.arrays[k].len.into()))
                    }
                    Type::Slice(_) => {
                        if let Some(ctx) = self.const_ctx {
                            self.error(span, format!("{ctx} cannot read a slice's length"));
                            return None;
                        }
                        None
                    }
                    _ => {
                        let what = self.type_name(ty);
                        let message = if self.points_to_sequence(ty) {
                            format!("{what} has no length; dereference it with '*' first")
                        } else {
                            format!("{what} has no length")
                        };
                        self.error(span, message);
                        return None;
                    }
                };
                (Type::Usize, value)
            }
            ExprKind::Try { operand } => (self.try_expr(span, operand, hint, false)?, None),
            ExprKind::Unwrap { operand } => (self.unwrap(span, operand, hint, false)?, None),
            ExprKind::Catch {
                operand,
                handler,
                span,
            } => (self.catch(*span, operand, handler, hint, false)?, None),
        };
        e.ty = Some(ty);
        e.value = value;
        Some(ty)
    }

    /// Types `e` without evaluating any global const, if it's a path from one: a global const,
    /// then fields and elements. Returns `None` if `e` isn't such a path, and `Some(None)` after
    /// an error.
    fn global_path(&mut self, e: &mut Expr) -> Option<Option<Type>> {
        let span = e.span;
        let global = match &e.kind {
            ExprKind::Name(name) => {
                if self.locals.contains_key(name) {
                    return None;
                }
                match self.top(self.module, name) {
                    Some(Res::Item(Name::Const(i))) => Some(i),
                    _ => return None,
                }
            }
            ExprKind::Path(path) => match self.lookup(self.module, path) {
                Some(Res::Item(Name::Const(i))) => Some(i),
                Some(_) => return None,
                None => return Some(None),
            },
            ExprKind::Global(i) => Some(*i),
            _ => None,
        };
        let ty = match &mut e.kind {
            _ if let Some(i) = global => {
                e.kind = ExprKind::Global(i);
                self.global_type(i);
                if self.globals[i].declared == Eval::InProgress {
                    let message =
                        format!("global const '{}' depends on itself", self.globals[i].name);
                    self.error(span, message);
                    return Some(None);
                }
                self.globals[i].ty
            }
            ExprKind::Field { base, name, index } => {
                let Some(base_ty) = self.global_path(base)? else {
                    return Some(None);
                };
                let Some(k) = self.field_index(base_ty, name) else {
                    return Some(None);
                };
                *index = Some(k);
                let Type::Struct(i) = base_ty else {
                    unreachable!("only structs have fields")
                };
                self.structs[i].fields[k].ty
            }
            ExprKind::Index { base, index } => {
                let Some(base_ty) = self.global_path(base)? else {
                    self.check(index, Type::Usize);
                    return Some(None);
                };
                let Some(elem) = self.element(base, base_ty, index) else {
                    return Some(None);
                };
                elem
            }
            _ => return None,
        };
        if unknown(ty) {
            return Some(None);
        }
        e.ty = Some(ty);
        Some(Some(ty))
    }

    /// The array type an array literal at `span` takes from `hint`, with its element type and
    /// length.
    fn array_type(&mut self, span: Span, hint: Option<Type>) -> Option<(Type, Type, u64)> {
        let ty = hint.expect("untyped literals without a hint are rejected above");
        let Type::Array(k) = ty else {
            if !unknown(ty) {
                let message = format!("expected {}, found array literal", self.type_name(ty));
                self.error(span, message);
            }
            return None;
        };
        let Array { elem, len } = self.arrays[k];
        Some((ty, elem, len))
    }

    /// Checks `index` into `base`, of type `ty`, and returns the element type.
    fn element(&mut self, base: &Expr, ty: Type, index: &mut Expr) -> Option<Type> {
        self.check(index, Type::Usize);
        let (elem, len) = match ty {
            Type::Array(k) => (self.arrays[k].elem, Some(self.arrays[k].len)),
            Type::Slice(k) => {
                if let Some(ctx) = self.const_ctx {
                    self.error(base.span, format!("{ctx} cannot read a slice's elements"));
                    return None;
                }
                (self.slices[k].elem, None)
            }
            _ => {
                self.not_sliceable("index", base, ty);
                return None;
            }
        };
        // An index of the wrong type was reported by `check`.
        if index.ty != Some(Type::Usize) {
            return None;
        }
        if let (Some(len), Some(i)) = (len, &index.value)
            && self.untaken == 0
            && i.int() >= i128::from(len)
        {
            let i = i.int();
            let message = format!("index out of bounds: index {i}, length {len}");
            self.error(index.span, message);
            return None;
        }
        // A constant index into an array was checked above.
        if len.is_none() || index.value.is_none() {
            self.fault(OUT_OF_BOUNDS, index.span);
        }
        (!unknown(elem)).then_some(elem)
    }

    /// Whether `ty` is a pointer to an array or slice, which there's no auto-dereference for.
    fn points_to_sequence(&self, ty: Type) -> bool {
        match ty {
            Type::Ptr(k) => matches!(self.pointers[k].to, Type::Array(_) | Type::Slice(_)),
            _ => false,
        }
    }

    /// Reports indexing or slicing `base`, of type `ty`, which is neither an array nor a slice.
    fn not_sliceable(&mut self, what: &str, base: &Expr, ty: Type) {
        if unknown(ty) {
            return;
        }
        let name = self.type_name(ty);
        let message = if self.points_to_sequence(ty) {
            format!("cannot {what} {name}; dereference it with '*' first")
        } else {
            format!("cannot {what} {name}")
        };
        self.error(base.span, message);
    }

    /// `base[lo..hi]` and the other range forms.
    fn slice(
        &mut self,
        base: &mut Expr,
        lo: Option<&mut Expr>,
        hi: Option<&mut Expr>,
        inclusive: bool,
    ) -> Typed {
        // Slicing an array views it where it is, so like `&` it needs a place.
        let base_place = if base.is_place() {
            self.place(base, false)
        } else {
            match self.expr(base, None) {
                Some(Type::Array(_)) => {
                    self.error(base.span, "cannot slice a temporary array");
                    None
                }
                ty => ty.map(|ty| Place { ty, readonly: None }),
            }
        };
        let (lo_span, hi_span) = (lo.as_ref().map(|e| e.span), hi.as_ref().map(|e| e.span));
        let mut ends = [None, None];
        let mut typed = true;
        for (end, e) in ends.iter_mut().zip([lo, hi]) {
            if let Some(e) = e {
                self.check(e, Type::Usize);
                if e.ty == Some(Type::Usize) {
                    *end = Some(e.value.as_ref().map(Value::int));
                } else {
                    typed = false;
                }
            }
        }
        let [lo, hi] = ends;
        let base_place = base_place?;
        // An end of the wrong type was reported by `check`.
        if !typed {
            return None;
        }
        let (elem, is_const, len) = match base_place.ty {
            Type::Array(k) => {
                let a = self.arrays[k];
                (a.elem, base_place.readonly.is_some(), Some(a.len))
            }
            Type::Slice(k) => (self.slices[k].elem, self.slices[k].is_const, None),
            ty => {
                self.not_sliceable("slice", base, ty);
                return None;
            }
        };
        let op = if inclusive { "..=" } else { ".." };
        if self.untaken == 0 {
            let len = len.map(i128::from);
            let (lo_v, hi_v) = (lo.flatten(), hi.flatten());
            if let (Some(l), Some(h), Some(span)) = (lo_v, hi_v, lo_span)
                && l > h
            {
                self.error(span, format!("slice range {l}{op}{h} starts after it ends"));
                return None;
            }
            let past = |end: i128, n: i128| if inclusive { end >= n } else { end > n };
            if let (Some(h), Some(n), Some(span)) = (hi_v, len, hi_span)
                && past(h, n)
            {
                self.error(span, format!("slice end {h} out of bounds for length {n}"));
                return None;
            }
            if let (Some(l), Some(n), Some(span), None) = (lo_v, len, lo_span, hi_span)
                && l > n
            {
                self.error(
                    span,
                    format!("slice start {l} out of bounds for length {n}"),
                );
                return None;
            }
        }
        // Constant ends on an array were checked above.
        if len.is_none() || [lo, hi].iter().any(|end| matches!(end, Some(None))) {
            let span = Span {
                start: base.span.start,
                end: hi_span.or(lo_span).unwrap_or(base.span).end,
            };
            self.fault(OUT_OF_BOUNDS, span);
        }
        let ty = Type::Slice(intern(&mut self.slices, Slice { elem, is_const }));
        let Some(ctx) = self.const_ctx else {
            return Some((ty, None));
        };
        // A constant slice views a global const, which lives for the whole program.
        let global = match base.kind {
            ExprKind::Global(i) => Some(self.globals[i].c_name.clone()),
            _ => None,
        };
        let (Some(name), Some(n), Some(value)) = (global, len, base.value.clone()) else {
            self.error(
                base.span,
                format!("{ctx} can only slice a global const array"),
            );
            return None;
        };
        let n = n as i128;
        let lo = lo.unwrap_or(Some(0));
        let hi = match hi {
            Some(h) if inclusive => h.map(|h| h + 1),
            Some(h) => h,
            None => Some(n),
        };
        let (Some(lo), Some(hi)) = (lo, hi) else {
            // An end that isn't constant was already reported.
            return None;
        };
        let value = Value::Slice(ConstSlice::Global {
            name,
            ty: base_place.ty,
            value: Box::new(value),
            lo: lo as u64,
            len: (hi - lo) as u64,
        });
        Some((ty, Some(value)))
    }

    /// Types a name, a path or a global const, and turns the name of a global const into
    /// `ExprKind::Global`.
    fn named(&mut self, e: &mut Expr) -> Typed {
        let span = e.span;
        let (text, found) = match &e.kind {
            ExprKind::Name(name) => {
                if self.local_in_const(name, span) {
                    return None;
                }
                self.read_undef(name, span);
                if let Some(local) = self.locals.get_mut(name) {
                    local.used = true;
                    // An unknown type was already reported.
                    if unknown(local.ty) {
                        return None;
                    }
                    return Some((local.ty, local.value.clone()));
                }
                if self.bindings.contains_key(name) {
                    self.error(span, format!("type '{name}' used as a value"));
                    return None;
                }
                (name.clone(), self.top(self.module, name))
            }
            ExprKind::Path(path) => (path_text(path), Some(self.lookup(self.module, path)?)),
            ExprKind::Global(i) => (String::new(), Some(Res::Item(Name::Const(*i)))),
            _ => unreachable!("not a name"),
        };
        let message = match found {
            Some(Res::Item(Name::Const(i))) => {
                e.kind = ExprKind::Global(i);
                return self.global(i, span);
            }
            Some(Res::Variant(i, v)) => {
                if !self.enum_values(i, span) {
                    return None;
                }
                let value = self.enums[i].variants[v].value;
                return Some((Type::Enum(i), Some(Value::Int(value))));
            }
            Some(Res::ErrorVariant(t, code)) => {
                return Some((Type::Error(t), Some(Value::Int(code.into()))));
            }
            Some(Res::Item(Name::Func(_))) => format!("function '{text}' used as a value"),
            Some(Res::Item(
                Name::Enum(_)
                | Name::Struct(_)
                | Name::Error(_)
                | Name::Alias(_)
                | Name::Generic(_),
            )) => {
                format!("type '{text}' used as a value")
            }
            Some(Res::Module(_)) => format!("module '{text}' used as a value"),
            Some(Res::Dir(_)) => format!("directory '{text}' used as a value"),
            None => format!("unknown name '{text}'"),
        };
        self.error(span, message);
        None
    }

    /// `Name { field: value, ... }`, where `ty` is the name the parser read. Fields are checked in
    /// the order written; omitted ones take their fills.
    fn struct_lit(&mut self, mut ty: Type, ty_span: Span, inits: &mut [FieldInit]) -> Typed {
        self.resolve(&mut ty, ty_span);
        let i = match ty {
            Type::Struct(i) => i,
            Type::Named(_) => return None,
            _ => {
                let message = format!("'{}' is not a struct", self.type_name(ty));
                self.error(ty_span, message);
                return None;
            }
        };
        if !self.struct_fills(i, ty_span) {
            return None;
        }
        let count = self.structs[i].fields.len();
        let mut values: Vec<Option<Value>> = vec![None; count];
        let mut set = vec![false; count];
        for init in inits {
            let Some(k) = self.field_index(ty, &init.name) else {
                continue;
            };
            if set[k] {
                let message = format!("field '{}' is already set", init.name.name);
                self.error(init.name.span, message);
                continue;
            }
            set[k] = true;
            init.index = Some(k);
            self.check(&mut init.value, self.structs[i].fields[k].ty);
            values[k] = init.value.value.clone();
        }
        for k in 0..count {
            if set[k] {
                continue;
            }
            let field = &self.structs[i].fields[k];
            match &field.fill {
                Some(fill) => values[k] = Some(fill.clone()),
                None => {
                    let message = format!(
                        "missing field '{}' in '{}' literal",
                        field.name.name,
                        self.type_name(ty)
                    );
                    self.error(ty_span, message);
                }
            }
        }
        let value = values
            .into_iter()
            .collect::<Option<Vec<Value>>>()
            .map(Value::Struct);
        Some((ty, value))
    }

    fn global(&mut self, i: usize, span: Span) -> Typed {
        self.check_global(i);
        let slot = &self.globals[i];
        match &slot.state {
            _ if slot.declared == Eval::InProgress => {
                let message = format!("global const '{}' depends on itself", slot.name);
                self.error(span, message);
                None
            }
            GlobalState::Done(value) => value.clone().map(|v| (slot.ty, Some(v))),
            GlobalState::InProgress => {
                let message = format!("global const '{}' depends on itself", slot.name);
                self.error(span, message);
                None
            }
            GlobalState::Unchecked(_) => unreachable!("checked above"),
        }
    }

    fn neg(&mut self, operand: &mut Expr, hint: Option<Type>, span: Span) -> Typed {
        // A literal right after `-` may be one past the maximum, so every MIN is writable.
        if let ExprKind::Int(v) = operand.kind
            && let Some(ty) = hint
            && ty.is_signed()
        {
            let v = i128::from(v);
            let (min, _) = ty.range().expect("signed types are integers");
            if let Some((low, _)) = narrow(ty)
                && -v < low
            {
                let message =
                    format!("integer literal {v} out of range for {ty}, which may be 32-bit");
                self.error(operand.span, message);
                return None;
            }
            if -v < min {
                self.error(
                    operand.span,
                    format!("integer literal {v} out of range for {ty}"),
                );
                return None;
            }
            return Some((ty, Some(Value::Int(-v))));
        }
        let ty = self.expr(operand, hint)?;
        if !ty.is_signed() && !ty.is_float() {
            self.error(span, format!("cannot apply '-' to {}", self.type_name(ty)));
            return None;
        }
        let value = match operand.value {
            Some(_) if self.untaken > 0 => None,
            Some(Value::Int(v)) => Some(Value::Int(self.in_range(
                v.checked_neg(),
                ty,
                is_wide(v, ty),
                span,
            )?)),
            Some(Value::Float(v)) => Some(Value::Float(-v)),
            Some(_) => unreachable!("only numbers are negated"),
            None => None,
        };
        if value.is_none() && ty.is_signed() {
            self.fault(OVERFLOW, span);
        }
        Some((ty, value))
    }

    fn if_expr(
        &mut self,
        cond: &mut Expr,
        then: &mut Expr,
        els: &mut Expr,
        hint: Option<Type>,
    ) -> Typed {
        self.check(cond, Type::Bool);
        let taken = cond.value.as_ref().map(Value::int);
        let recursed = self.recursed;
        let skip_then = taken == Some(0);
        let skip_els = taken == Some(1);
        // Like `operands`: a literal branch takes the other branch's type.
        let ((tt, then_rec), (et, els_rec)) = if untyped(then) && !untyped(els) {
            let e = self.branch(els, hint, skip_els, recursed);
            let t = match e.0 {
                Some(et) => self.branch(then, Some(et), skip_then, recursed),
                None => (None, false),
            };
            (t, e)
        } else {
            let t = self.branch(then, hint, skip_then, recursed);
            let e = match t.0 {
                Some(tt) => self.branch(els, Some(tt), skip_els, recursed),
                // Checking an untyped branch without a type would only repeat the first error.
                None if untyped(els) => (None, false),
                None => self.branch(els, hint, skip_els, recursed),
            };
            (t, e)
        };
        self.recursed = then_rec && els_rec;
        let (tt, et) = (tt?, et?);
        // With an expected type, each branch converts to it on its own.
        let ty = match hint {
            _ if tt == et => tt,
            Some(want)
                if self.converts(tt, want, then.span) && self.converts(et, want, els.span) =>
            {
                want
            }
            _ => {
                let message = format!(
                    "'if' branches have different types: {} and {}",
                    self.type_name(tt),
                    self.type_name(et)
                );
                self.error(els.span, message);
                return None;
            }
        };
        let value = match taken {
            _ if self.untaken > 0 => None,
            Some(1) => then.value.clone(),
            Some(_) => els.value.clone(),
            None => None,
        };
        Some((ty, value))
    }

    fn match_expr(
        &mut self,
        span: Span,
        scrutinee: &mut Expr,
        arms: &mut [Arm<Expr>],
        hint: Option<Type>,
    ) -> Typed {
        let selected = self.match_patterns(span, scrutinee, arms);
        if arms.is_empty() {
            return None;
        }
        let recursed = self.recursed;
        let skipped = |i| selected.is_some_and(|s| s != i);
        // Like `if_expr`: literal arms take the type of the first typed arm.
        let first = arms.iter().position(|a| !untyped(&a.body)).unwrap_or(0);
        let (ty, mut all_recursed) =
            self.branch(&mut arms[first].body, hint, skipped(first), recursed);
        let first_span = arms[first].body.span;
        let mut mismatch = false;
        // With an expected type, each arm converts to it on its own.
        let mut result = ty;
        for (i, arm) in arms.iter_mut().enumerate() {
            if i == first {
                continue;
            }
            let arm_hint = match ty {
                Some(ty) => Some(ty),
                // Checking an untyped arm without a type would only repeat the first error.
                None if untyped(&arm.body) => continue,
                None => hint,
            };
            let (t, arm_recursed) = self.branch(&mut arm.body, arm_hint, skipped(i), recursed);
            all_recursed &= arm_recursed;
            if let (Some(ty), Some(t)) = (ty, t)
                && t != ty
            {
                if let Some(want) = hint
                    && self.converts(ty, want, first_span)
                    && self.converts(t, want, arm.body.span)
                {
                    result = Some(want);
                    continue;
                }
                let message = format!(
                    "'match' arms have different types: {} and {}",
                    self.type_name(ty),
                    self.type_name(t)
                );
                self.error(arm.body.span, message);
                mismatch = true;
            }
        }
        self.recursed = all_recursed;
        let ty = result?;
        if mismatch {
            return None;
        }
        let value = match selected {
            _ if self.untaken > 0 => None,
            Some(i) => arms[i].body.value.clone(),
            None => None,
        };
        Some((ty, value))
    }

    /// Checks a match's scrutinee and patterns, and that the patterns are exhaustive and don't
    /// overlap. Returns the arm a constant scrutinee selects.
    fn match_patterns<T>(
        &mut self,
        span: Span,
        scrutinee: &mut Expr,
        arms: &mut [Arm<T>],
    ) -> Option<usize> {
        let ty = self.expr(scrutinee, None);
        if arms.is_empty() {
            self.error(span, "match has no arms");
            return None;
        }
        let last = arms.len() - 1;
        self.else_last(arms);
        let ty = ty?;
        if let Type::Error(set) = ty {
            self.error_arms(span, arms, set, "match");
            // The first arm that matches runs, as patterns on errors may overlap.
            let v = scrutinee.value.as_ref()?.int() as u16;
            return arms.iter().position(|a| {
                a.patterns.is_empty() || a.patterns.iter().any(|p| p.errors.contains(&v))
            });
        }
        if ty.is_float()
            || matches!(
                ty,
                Type::Struct(_) | Type::Ptr(_) | Type::Array(_) | Type::Slice(_)
            )
        {
            let message = format!("cannot match on {}", self.type_name(ty));
            self.error(scrutinee.span, message);
            return None;
        }
        let mut intervals = Vec::new();
        let mut ok = true;
        for p in arms.iter_mut().flat_map(|a| &mut a.patterns) {
            p.interval = self.pattern(p, ty);
            match p.interval {
                Some((lo, hi)) => intervals.push((lo, hi, p.span)),
                None => ok = false,
            }
        }
        if !ok {
            return None;
        }
        // Sorting by the low end puts any two overlapping intervals next to each other, or one
        // inside an earlier one. A stable sort keeps source order between equal low ends.
        intervals.sort_by_key(|&(lo, _, _)| lo);
        let mut covered: Option<(i128, Span)> = None;
        for &(lo, hi, at) in &intervals {
            if let Some((end, prev)) = covered {
                if lo <= end {
                    let later = if at.start > prev.start { at } else { prev };
                    let message = format!("value {} is already covered", self.show(lo, ty));
                    self.error(later, message);
                }
                if hi <= end {
                    continue;
                }
            }
            covered = Some((hi, at));
        }
        let has_else = arms[last].patterns.is_empty();
        if let Type::Enum(i) = ty {
            // An enum's possible values are its variants, not its backing type's whole range.
            let e = &self.enums[i];
            let missing = e.variants.iter().find(|v| {
                !intervals
                    .iter()
                    .any(|&(lo, hi, _)| (lo..=hi).contains(&v.value))
            });
            match missing {
                Some(v) if !has_else => {
                    let message = format!(
                        "match is not exhaustive: {}::{} not covered",
                        self.type_name(ty),
                        v.name.name
                    );
                    self.error(span, message);
                }
                None if has_else => self.warning(arms[last].span, "unreachable code"),
                _ => {}
            }
        } else if narrow(ty).is_some() {
            if !has_else {
                self.error(span, format!("match on {ty} needs an 'else' arm"));
            }
        } else {
            let (min, max) = ty.range().unwrap_or((0, 1));
            let mut next = min;
            for &(lo, hi, _) in &intervals {
                if lo > next {
                    break;
                }
                next = next.max(hi + 1);
            }
            if next <= max && !has_else {
                let message = format!(
                    "match is not exhaustive: {} not covered",
                    self.show(next, ty)
                );
                self.error(span, message);
            }
            if next > max && has_else {
                self.warning(arms[last].span, "unreachable code");
            }
        }
        let v = scrutinee.value.as_ref()?.int();
        arms.iter().position(|a| {
            a.patterns.is_empty()
                || a.patterns.iter().any(|p| {
                    let (lo, hi) = p.interval.expect("set above");
                    (lo..=hi).contains(&v)
                })
        })
    }

    /// Checks a pattern against the scrutinee's type and returns its interval.
    fn pattern(&mut self, p: &mut Pattern, ty: Type) -> Option<(i128, i128)> {
        match &mut p.kind {
            PatternKind::Value(e) => {
                if ty == Type::Bool && !matches!(e.kind, ExprKind::Bool(_)) {
                    self.error(e.span, "a bool pattern must be 'true' or 'false'");
                    return None;
                }
                let v = self.pattern_end(e, ty)?;
                Some((v, v))
            }
            PatternKind::Range { lo, hi, inclusive } => {
                if ty == Type::Bool || matches!(ty, Type::Enum(_)) {
                    let message = format!("range pattern on {}", self.type_name(ty));
                    self.error(p.span, message);
                    return None;
                }
                let (lo, hi) = (self.pattern_end(lo, ty), self.pattern_end(hi, ty));
                let (lo, hi) = (lo?, hi?);
                let (op, last) = if *inclusive {
                    ("..=", hi)
                } else {
                    ("..", hi - 1)
                };
                if lo > last {
                    self.error(p.span, format!("empty range {lo}{op}{hi}"));
                    return None;
                }
                Some((lo, last))
            }
        }
    }

    /// Checks a literal or global const in a pattern and returns its value.
    fn pattern_end(&mut self, e: &mut Expr, ty: Type) -> Option<i128> {
        if let ExprKind::Name(name) = &e.kind
            && !matches!(
                self.tops[self.module].get(name).map(|b| b.res),
                Some(Res::Item(Name::Const(_)))
            )
        {
            let message =
                if self.locals.contains_key(name) || self.tops[self.module].contains_key(name) {
                    format!("'{name}' is not a global const")
                } else {
                    format!("unknown name '{name}'")
                };
            self.error(e.span, message);
            return None;
        }
        let got = self.expr(e, Some(ty))?;
        if got != ty {
            let message = format!(
                "expected {}, found {}",
                self.type_name(ty),
                self.type_name(got)
            );
            self.error(e.span, message);
            return None;
        }
        Some(e.value.as_ref()?.int())
    }

    /// Checks one branch of an `if` or `match` expression, starting from the path state before it.
    /// Returns its type and whether it recursed.
    fn branch(
        &mut self,
        e: &mut Expr,
        hint: Option<Type>,
        skipped: bool,
        recursed: bool,
    ) -> (Option<Type>, bool) {
        self.recursed = recursed;
        let skipped = usize::from(skipped);
        self.untaken += skipped;
        let ty = self.expr(e, hint);
        self.untaken -= skipped;
        (ty, self.recursed)
    }

    fn binary(
        &mut self,
        op: BinOp,
        op_span: Span,
        lhs: &mut Expr,
        rhs: &mut Expr,
        hint: Option<Type>,
    ) -> Typed {
        // The result type, and the operand type that folding works in.
        let (ty, operand_ty) = if matches!(op, BinOp::And | BinOp::Or) {
            let lt = self.expr(lhs, Some(Type::Bool));
            // `false && x` is false and `true || x` is true, whatever `x` is.
            let decided = lhs
                .value
                .clone()
                .filter(|l| lt == Some(Type::Bool) && (l.int() == 1) == (op == BinOp::Or));
            let skipped = usize::from(decided.is_some());
            // The right side may not run, so a self-call there doesn't count.
            let recursed = self.recursed;
            self.untaken += skipped;
            let rt = self.expr(rhs, Some(Type::Bool));
            self.untaken -= skipped;
            self.recursed = recursed;
            let (lt, rt) = (lt?, rt?);
            if lt != Type::Bool || rt != Type::Bool {
                self.op_error(op, op_span, lt, rt);
                return None;
            }
            if decided.is_some() && self.untaken == 0 {
                return Some((Type::Bool, decided));
            }
            (Type::Bool, Type::Bool)
        } else if op.is_comparison() {
            let (lt, rt) = self.operands(lhs, rhs, None)?;
            let equality = matches!(op, BinOp::Eq | BinOp::Ne);
            let allowed = lt.is_integer() || lt.is_float() || (equality && !is_aggregate(lt));
            // `*T` and `*const T` compare as addresses, and any two errors compare, since each
            // error is unique in the program.
            let same = lt == rt
                || (equality && (self.adds_const(lt, rt) || self.adds_const(rt, lt)))
                || (equality && matches!((lt, rt), (Type::Error(_), Type::Error(_))));
            if !same || !allowed {
                self.op_error(op, op_span, lt, rt);
                return None;
            }
            (Type::Bool, lt)
        } else {
            let (lt, rt) = self.operands(lhs, rhs, hint)?;
            if lt != rt || !arithmetic(op, lt) {
                self.op_error(op, op_span, lt, rt);
                return None;
            }
            (lt, lt)
        };
        let value = match (&lhs.value, &rhs.value) {
            (Some(l), Some(r)) if self.untaken == 0 => {
                Some(self.fold(op, l.clone(), r.clone(), operand_ty, op_span)?)
            }
            _ => None,
        };
        if value.is_none() && op.is_arithmetic() && operand_ty.is_integer() {
            self.arithmetic_faults(op, rhs, operand_ty, op_span);
        }
        Some((ty, value))
    }

    /// Types both operands of a binary operator. A literal operand takes the other side's type.
    fn operands(
        &mut self,
        lhs: &mut Expr,
        rhs: &mut Expr,
        hint: Option<Type>,
    ) -> Option<(Type, Type)> {
        if untyped(lhs) && !untyped(rhs) {
            let rt = self.expr(rhs, hint)?;
            let lt = self.expr(lhs, Some(rt))?;
            return Some((lt, rt));
        }
        let lt = self.expr(lhs, hint);
        let rt = match lt {
            Some(lt) => self.expr(rhs, Some(lt)),
            // Checking an untyped rhs without a type would only repeat the lhs error.
            None if untyped(rhs) => None,
            None => self.expr(rhs, hint),
        };
        Some((lt?, rt?))
    }

    fn op_error(&mut self, op: BinOp, span: Span, lt: Type, rt: Type) {
        let (l, r) = (self.type_name(lt), self.type_name(rt));
        let message = if lt == rt {
            format!("cannot apply '{op}' to {l}")
        } else {
            format!("cannot apply '{op}' to {l} and {r}")
        };
        self.error(span, message);
    }

    fn fold(&mut self, op: BinOp, l: Value, r: Value, ty: Type, span: Span) -> Option<Value> {
        let (l, r) = match (l, r) {
            (Value::Float(l), Value::Float(r)) => return self.fold_float(op, l, r, ty, span),
            (l, r) => (l.int(), r.int()),
        };
        let value = match op {
            BinOp::Add => l.checked_add(r),
            BinOp::Sub => l.checked_sub(r),
            BinOp::Mul => l.checked_mul(r),
            BinOp::Div | BinOp::Rem if r == 0 => {
                self.error(span, "division by zero in constant expression");
                return None;
            }
            BinOp::Div => Some(l / r),
            BinOp::Rem => Some(l % r),
            BinOp::Eq => return Some(Value::Int((l == r).into())),
            BinOp::Ne => return Some(Value::Int((l != r).into())),
            BinOp::Lt => return Some(Value::Int((l < r).into())),
            BinOp::Le => return Some(Value::Int((l <= r).into())),
            BinOp::Gt => return Some(Value::Int((l > r).into())),
            BinOp::Ge => return Some(Value::Int((l >= r).into())),
            BinOp::And => return Some(Value::Int((l != 0 && r != 0).into())),
            BinOp::Or => return Some(Value::Int((l != 0 || r != 0).into())),
        };
        let wide = is_wide(l, ty) || is_wide(r, ty);
        Some(Value::Int(self.in_range(value, ty, wide, span)?))
    }

    /// Folds in `ty`'s own precision, so `f32` math isn't done in `f64` and rounded after.
    fn fold_float(&mut self, op: BinOp, l: f64, r: f64, ty: Type, span: Span) -> Option<Value> {
        let v = match op {
            BinOp::Eq => return Some(Value::Int((l == r).into())),
            BinOp::Ne => return Some(Value::Int((l != r).into())),
            BinOp::Lt => return Some(Value::Int((l < r).into())),
            BinOp::Le => return Some(Value::Int((l <= r).into())),
            BinOp::Gt => return Some(Value::Int((l > r).into())),
            BinOp::Ge => return Some(Value::Int((l >= r).into())),
            BinOp::Div if r == 0.0 => {
                self.error(span, "division by zero in constant expression");
                return None;
            }
            _ if ty == Type::F32 => f64::from(float_arith(op, l as f32, r as f32)),
            _ => float_arith(op, l, r),
        };
        // Warn where inf or NaN first appears, not again for every use of it.
        if v.is_infinite() && l.is_finite() && r.is_finite() {
            self.warning(span, format!("constant overflowed to {v}"));
        }
        if v.is_nan() && !l.is_nan() && !r.is_nan() {
            self.warning(span, "constant is nan");
        }
        Some(Value::Float(v))
    }

    /// `value` is `None` if it overflowed i128. `usize` and `isize` may be 32-bit, so a result
    /// outside their 32-bit range is an overflow unless an operand is `wide`: already outside it,
    /// which only `as!` can make.
    fn in_range(&mut self, value: Option<i128>, ty: Type, wide: bool, span: Span) -> Option<i128> {
        let (min, max) = ty.range().expect("arithmetic is only on integers");
        let (low, high) = match narrow(ty) {
            Some(range) if !wide => range,
            _ => (min, max),
        };
        match value {
            Some(v) if (low..=high).contains(&v) => Some(v),
            Some(v) if (min..=max).contains(&v) => {
                let message = format!("overflow in constant expression: {ty} may be 32-bit");
                self.error(span, message);
                None
            }
            _ => {
                self.error(span, "overflow in constant expression");
                None
            }
        }
    }

    fn int_literal(&mut self, v: i128, ty: Type, span: Span) -> Option<Value> {
        if ty.is_float() {
            let f = if ty == Type::F32 {
                f64::from(v as f32)
            } else {
                v as f64
            };
            if f as i128 != v {
                let message = format!("integer literal {v} cannot be represented exactly in {ty}");
                self.error(span, message);
                return None;
            }
            return Some(Value::Float(f));
        }
        let Some((_, max)) = ty.range() else {
            let message = format!("expected {}, found integer literal", self.type_name(ty));
            self.error(span, message);
            return None;
        };
        if let Some((_, high)) = narrow(ty)
            && v > high
        {
            let message = format!("integer literal {v} out of range for {ty}, which may be 32-bit");
            self.error(span, message);
            return None;
        }
        if v > max {
            self.error(span, format!("integer literal {v} out of range for {ty}"));
            return None;
        }
        Some(Value::Int(v))
    }

    fn cast(&mut self, operand: &mut Expr, to: Type, lossy: bool, op_span: Span) -> Typed {
        let literal = untyped(operand);
        // Under `as` a literal takes the target type. Under `as!` it takes the widest type of
        // its kind, then converts, except that a float literal converts to a float target
        // directly, so it is rounded only once.
        let hint = if !literal {
            None
        } else if let Type::Ptr(_) = to {
            // Only `usize` converts to a pointer.
            Some(Type::Usize)
        } else if !lossy || (to.is_float() && has_float(operand)) {
            Some(to)
        } else if has_float(operand) {
            Some(Type::F64)
        } else if matches!(
            operand.kind,
            ExprKind::Unary {
                op: UnaryOp::Neg,
                ..
            }
        ) {
            Some(Type::I64)
        } else {
            Some(Type::U64)
        };
        let from = self.expr(operand, hint)?;
        // An enum converts to integers as its backing type does. Nothing converts to an enum.
        let source = match from {
            Type::Enum(i) if to.is_integer() => self.enums[i].backing,
            _ => from,
        };
        let pointer = matches!(from, Type::Ptr(_)) || matches!(to, Type::Ptr(_));
        match conversion(source, to) {
            None => {
                let address = pointer && (from.is_integer() || to.is_integer());
                let message = format!(
                    "cannot cast {} to {}{}",
                    self.type_name(from),
                    self.type_name(to),
                    if address {
                        "; only usize converts to and from pointers"
                    } else {
                        ""
                    }
                );
                self.error(op_span, message);
                return None;
            }
            Some(Conversion::Lossy) if !lossy => {
                let message = format!(
                    "cast from {} to {to} can lose information; use 'as!'",
                    self.type_name(from)
                );
                self.error(op_span, message);
                return None;
            }
            Some(Conversion::Unsafe) if !lossy => {
                let message = format!(
                    "cast from {} to {} is unsafe; use 'as!'",
                    self.type_name(from),
                    self.type_name(to)
                );
                self.error(op_span, message);
                return None;
            }
            Some(_) => {}
        }
        if pointer {
            if let Some(ctx) = self.const_ctx {
                self.error(op_span, format!("{ctx} cannot use pointers"));
                return None;
            }
            if let Some(Value::Int(0)) = operand.value {
                let message = "cannot cast 0 to a pointer: there is no null pointer";
                self.error(operand.span, message);
                return None;
            }
            // Addresses aren't known at compile time.
            return Some((to, None));
        }
        if from == to && !literal {
            self.warning(op_span, format!("redundant cast to {}", self.type_name(to)));
        }
        let value = match &operand.value {
            Some(v) if self.untaken == 0 => Some(self.convert(v.clone(), source, to, op_span)),
            _ => None,
        };
        Some((to, value))
    }

    /// Folds a conversion that `conversion` allows, warning where `as!` changes a constant.
    fn convert(&mut self, v: Value, from: Type, to: Type, span: Span) -> Value {
        if from == to {
            return v;
        }
        match (v, to) {
            (Value::Int(v), Type::F32) => Value::Float(f64::from(v as f32)),
            (Value::Int(v), Type::F64) => Value::Float(v as f64),
            (Value::Float(v), Type::F32) => {
                let r = f64::from(v as f32);
                if r.is_infinite() && v.is_finite() {
                    self.warning(span, format!("constant overflowed to {r}"));
                }
                Value::Float(r)
            }
            (Value::Float(v), _) if to.is_float() => Value::Float(v),
            (Value::Int(v), _) => {
                let (min, max) = to.range().expect("only numbers convert to an integer");
                // Keep the low bits.
                let modulus = max - min + 1;
                let mut r = v.rem_euclid(modulus);
                if r > max {
                    r -= modulus;
                }
                if r != v {
                    self.warning(span, format!("constant truncated from {v} to {r}"));
                }
                Value::Int(r)
            }
            (Value::Float(v), _) => {
                let (min, max) = to.range().expect("only numbers convert to an integer");
                // `as` from a float saturates and turns NaN into 0, as the spec requires.
                let r = (v as i128).clamp(min, max);
                if v.is_nan() {
                    self.warning(span, "constant nan converted to 0");
                } else if v as i128 != r {
                    let shown = if from == Type::F32 {
                        format!("{:?}", v as f32)
                    } else {
                        format!("{v:?}")
                    };
                    self.warning(span, format!("constant saturated from {shown} to {r}"));
                }
                Value::Int(r)
            }
            _ => unreachable!("only numbers convert"),
        }
    }
}

/// The range of `usize` or `isize` on a 32-bit target, which their constants stay in unless
/// `as!` made one wider.
fn narrow(ty: Type) -> Option<(i128, i128)> {
    match ty {
        Type::Usize => Some((0, u32::MAX.into())),
        Type::Isize => Some((i32::MIN.into(), i32::MAX.into())),
        _ => None,
    }
}

/// Whether `v`, of type `ty`, is outside the 32-bit range of `usize` or `isize`.
fn is_wide(v: i128, ty: Type) -> bool {
    narrow(ty).is_some_and(|(low, high)| !(low..=high).contains(&v))
}

#[derive(PartialEq)]
enum Conversion {
    Lossless,
    Lossy,
    /// To a pointer: it may not point at anything valid.
    Unsafe,
}

/// Number types by the values they hold: unsigned types by their smallest and largest width
/// (`usize` is 32 or 64 bits), signed types likewise (`isize`), floats by mantissa bits.
enum Class {
    Bool,
    Unsigned(u32, u32),
    Signed(u32, u32),
    Float(u32),
}

fn class(ty: Type) -> Option<Class> {
    Some(match ty {
        Type::U8 => Class::Unsigned(8, 8),
        Type::U16 => Class::Unsigned(16, 16),
        Type::U32 => Class::Unsigned(32, 32),
        Type::U64 => Class::Unsigned(64, 64),
        Type::Usize => Class::Unsigned(32, 64),
        Type::I8 => Class::Signed(8, 8),
        Type::I16 => Class::Signed(16, 16),
        Type::I32 => Class::Signed(32, 32),
        Type::I64 => Class::Signed(64, 64),
        Type::Isize => Class::Signed(32, 64),
        Type::F32 => Class::Float(24),
        Type::F64 => Class::Float(53),
        Type::Bool => Class::Bool,
        Type::Void
        | Type::Meta
        | Type::Infer
        | Type::Named(_)
        | Type::Enum(_)
        | Type::Struct(_)
        | Type::Ptr(_)
        | Type::Array(_)
        | Type::Slice(_)
        | Type::ArrayExpr(_)
        | Type::Error(_) => {
            return None;
        }
    })
}

/// The conversion-legality table. `None` if `from` can't convert to `to` at all, `Lossless` if
/// every value of `from` stays the same in `to` on every target, so `as` may do it, and `Lossy`
/// or `Unsafe` if it needs `as!`.
fn conversion(from: Type, to: Type) -> Option<Conversion> {
    // Pointer types are interned, so two are the same type exactly when their indices are equal.
    match (from, to) {
        (Type::Ptr(_), Type::Usize) => return Some(Conversion::Lossless),
        (Type::Usize, Type::Ptr(_)) => return Some(Conversion::Unsafe),
        (Type::Ptr(a), Type::Ptr(b)) if a != b => return Some(Conversion::Unsafe),
        _ => {}
    }
    // Not even to the same type.
    if is_aggregate(from) || matches!(from, Type::Ptr(_) | Type::Error(_)) {
        return None;
    }
    if from == to {
        return Some(Conversion::Lossless);
    }
    let lossless = match (class(from)?, class(to)?) {
        (Class::Bool, Class::Unsigned(..) | Class::Signed(..)) => true,
        (Class::Bool, _) | (_, Class::Bool) => return None,
        (Class::Unsigned(_, from), Class::Unsigned(to, _)) => from <= to,
        // The sign bit leaves one bit less for the value.
        (Class::Unsigned(_, from), Class::Signed(to, _)) => from < to,
        (Class::Signed(_, from), Class::Signed(to, _)) => from <= to,
        (Class::Signed(..), Class::Unsigned(..)) => false,
        (Class::Unsigned(_, from), Class::Float(mantissa)) => from <= mantissa,
        (Class::Signed(_, from), Class::Float(mantissa)) => from - 1 <= mantissa,
        (Class::Float(_), Class::Unsigned(..) | Class::Signed(..)) => false,
        (Class::Float(from), Class::Float(to)) => from <= to,
    };
    Some(if lossless {
        Conversion::Lossless
    } else {
        Conversion::Lossy
    })
}

fn float_arith<T>(op: BinOp, l: T, r: T) -> T
where
    T: Add<Output = T> + Sub<Output = T> + Mul<Output = T> + Div<Output = T>,
{
    match op {
        BinOp::Add => l + r,
        BinOp::Sub => l - r,
        BinOp::Mul => l * r,
        BinOp::Div => l / r,
        _ => unreachable!("not float arithmetic"),
    }
}

/// Whether arithmetic operator `op` applies to `ty`. Floats have no `%`.
fn arithmetic(op: BinOp, ty: Type) -> bool {
    ty.is_integer() || (ty.is_float() && op != BinOp::Rem)
}

/// Whether `e` is built only from number literals, or is an array literal, so its type must come
/// from context.
fn untyped(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) => true,
        ExprKind::Unary {
            op: UnaryOp::Neg,
            operand,
        } => untyped(operand),
        ExprKind::Binary { op, lhs, rhs, .. } => op.is_arithmetic() && untyped(lhs) && untyped(rhs),
        ExprKind::If { then, els, .. } => untyped(then) && untyped(els),
        ExprKind::Match { arms, .. } => arms.iter().all(|a| untyped(&a.body)),
        ExprKind::ArrayLit(_) | ExprKind::ArrayFill(_) => true,
        _ => false,
    }
}

/// Whether `ty` is a struct, array or slice, which no operator applies to.
fn is_aggregate(ty: Type) -> bool {
    matches!(ty, Type::Struct(_) | Type::Array(_) | Type::Slice(_))
}

fn is_unsigned(ty: Type) -> bool {
    matches!(
        ty,
        Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::Usize
    )
}

fn is_all_caps(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Whether untyped `e` contains a float literal.
fn has_float(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Float(_) => true,
        ExprKind::Unary { operand, .. } => has_float(operand),
        ExprKind::Binary { lhs, rhs, .. } => has_float(lhs) || has_float(rhs),
        ExprKind::If { then, els, .. } => has_float(then) || has_float(els),
        ExprKind::Match { arms, .. } => arms.iter().any(|a| has_float(&a.body)),
        _ => false,
    }
}

/// Whether `ty` is an unknown name or an array type whose length had an error, which was
/// already reported, so later checks skip it.
fn unknown(ty: Type) -> bool {
    matches!(ty, Type::Named(_) | Type::ArrayExpr(_))
}

/// Whether evaluating `e` calls a function.
fn has_call(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Call { .. } | ExprKind::Builtin { .. } => true,
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Char(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::Name(_)
        | ExprKind::Path(_)
        | ExprKind::Global(_)
        | ExprKind::Type(_) => false,
        ExprKind::Unary { operand, .. }
        | ExprKind::Cast { operand, .. }
        | ExprKind::Deref { operand }
        | ExprKind::Addr { operand }
        | ExprKind::ArrayFill(operand)
        | ExprKind::Field { base: operand, .. }
        | ExprKind::Len { base: operand }
        | ExprKind::Ptr { base: operand } => has_call(operand),
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Index {
            base: lhs,
            index: rhs,
        } => has_call(lhs) || has_call(rhs),
        ExprKind::If { cond, then, els } => has_call(cond) || has_call(then) || has_call(els),
        ExprKind::Match { scrutinee, arms } => {
            has_call(scrutinee) || arms.iter().any(|a| has_call(&a.body))
        }
        ExprKind::StructLit { fields, .. } => fields.iter().any(|f| has_call(&f.value)),
        ExprKind::ArrayLit(elems) => elems.iter().any(has_call),
        ExprKind::Slice { base, lo, hi, .. } => {
            has_call(base) || [lo, hi].into_iter().flatten().any(|e| has_call(e))
        }
        ExprKind::Try { operand } => has_call(operand),
        ExprKind::Unwrap { .. } => true,
        // Its handler may hold statements; it's never needed as a constant.
        ExprKind::Catch { .. } => true,
    }
}

/// The name of the function `e`, a statement, calls, if it isn't a builtin.
fn called(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Call { path, .. } => Some(path_text(path)),
        ExprKind::Try { operand }
        | ExprKind::Unwrap { operand }
        | ExprKind::Catch { operand, .. } => called(operand),
        _ => None,
    }
}

/// The strongly connected components of the graph whose edges from each node are `deps`, each
/// after every component it has an edge to.
fn components(deps: &[Vec<usize>]) -> Vec<Vec<usize>> {
    struct Tarjan<'d> {
        deps: &'d [Vec<usize>],
        index: Vec<Option<usize>>,
        low: Vec<usize>,
        on_stack: Vec<bool>,
        stack: Vec<usize>,
        next: usize,
        out: Vec<Vec<usize>>,
    }
    impl Tarjan<'_> {
        fn visit(&mut self, v: usize) {
            self.index[v] = Some(self.next);
            self.low[v] = self.next;
            self.next += 1;
            self.stack.push(v);
            self.on_stack[v] = true;
            for &w in &self.deps[v] {
                match self.index[w] {
                    None => {
                        self.visit(w);
                        self.low[v] = self.low[v].min(self.low[w]);
                    }
                    Some(i) if self.on_stack[w] => self.low[v] = self.low[v].min(i),
                    Some(_) => {}
                }
            }
            if Some(self.low[v]) == self.index[v] {
                let mut component = Vec::new();
                loop {
                    let w = self.stack.pop().expect("v is on the stack");
                    self.on_stack[w] = false;
                    component.push(w);
                    if w == v {
                        break;
                    }
                }
                self.out.push(component);
            }
        }
    }
    let n = deps.len();
    let mut t = Tarjan {
        deps,
        index: vec![None; n],
        low: vec![0; n],
        on_stack: vec![false; n],
        stack: Vec::new(),
        next: 0,
        out: Vec::new(),
    };
    for v in 0..n {
        if t.index[v].is_none() {
            t.visit(v);
        }
    }
    t.out
}

/// `a::b::c`.
fn path_text(path: &[Ident]) -> String {
    let names: Vec<&str> = path.iter().map(|i| i.name.as_str()).collect();
    names.join("::")
}

/// The span from the first name of `path` to its last.
fn path_span(path: &[Ident]) -> Span {
    Span {
        start: path[0].span.start,
        end: path[path.len() - 1].span.end,
    }
}

/// The number of elements of `init` if it's an array literal, which a `_` array length counts,
/// or why it can't be counted.
fn literal_len(init: Option<&Expr>) -> Result<usize, &'static str> {
    match init.map(|e| &e.kind) {
        Some(ExprKind::ArrayLit(elems)) => Ok(elems.len()),
        Some(ExprKind::ArrayFill(_)) => Err("'_' cannot count the elements of a fill literal"),
        _ => Err("'_' needs an array literal initializer"),
    }
}
