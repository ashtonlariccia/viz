use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::mem;
use std::ops::{Add, Div, Mul, Sub};

use crate::ast::{
    self, Arm, Array, ArrayExpr, BinOp, ConstSlice, Enum, Expr, ExprKind, FieldInit, Func, Ident,
    Pattern, PatternKind, Pointer, Program, Slice, Stmt, StmtKind, Struct, Target, Type, TypeName,
    UnaryOp, Value, c_name, intern,
};
use crate::diag::{Diagnostic, Span};

pub fn check(program: &mut Program, diags: &mut Vec<Diagnostic>) {
    let count = program.modules.len();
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
        structs: mem::take(&mut program.structs),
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
        unassigned: HashSet::new(),
        untaken: 0,
        const_ctx: None,
    };
    s.declare_items(program);
    s.containment();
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
    for (i, f) in program.funcs.iter_mut().enumerate() {
        s.module = f.module;
        s.func_id = i;
        s.func(f);
    }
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
    program.global_names = s.globals.iter().map(|g| g.c_name.clone()).collect();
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
    /// The `undef` variables that may not be assigned yet at the current point. `undef` arrays
    /// are never in it.
    unassigned: HashSet<String>,
    /// Number of branches around the current expression that a constant condition skips. Nothing
    /// inside one is folded, so it raises no constant-expression errors.
    untaken: usize,
    /// What a constant being evaluated outside a function is, for messages: a global const
    /// initializer, an enum value or a field default.
    const_ctx: Option<&'static str>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Eval {
    Unchecked,
    InProgress,
    Done,
}

#[derive(Default)]
struct Loop {
    /// The path at each reachable `break`.
    breaks: Vec<Path>,
    /// The reachable `continue`s joined, if there are any.
    continues: Option<Path>,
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
    ret: Type,
    is_run: bool,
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
        self.diags.push(Diagnostic::error(span, message));
    }

    fn warning(&mut self, span: Span, message: impl Into<String>) {
        self.diags.push(Diagnostic::warning(span, message));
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
                if let Some(p) = f.params.first() {
                    self.error(p.name.span, "'run' takes no parameters");
                }
                if f.ret != Type::U8 {
                    self.error(f.ret_span, "'run' must return u8");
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
        for (i, e) in self.enums.iter().enumerate() {
            items.push((e.name.clone(), Name::Enum(i), e.module, e.is_pub));
        }
        for (i, s) in self.structs.iter().enumerate() {
            items.push((s.name.clone(), Name::Struct(i), s.module, s.is_pub));
        }
        items.sort_by_key(|(name, ..)| name.span.start);
        for (name, item, module, is_pub) in items {
            match self.tops[module].entry(name.name.clone()) {
                Entry::Occupied(e) => {
                    let message = format!("'{}' is already defined", e.key());
                    self.diags.push(Diagnostic::error(name.span, message));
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
        // Type names resolve once every name is known. An array length may use any constant,
        // so everything a constant needs is resolved on first use, in any order from here.
        self.enum_eval = vec![Eval::Unchecked; self.enums.len()];
        self.struct_eval = vec![Eval::Unchecked; self.structs.len()];
        self.enum_declared = vec![Eval::Unchecked; self.enums.len()];
        self.struct_declared = vec![Eval::Unchecked; self.structs.len()];
        for i in 0..self.enums.len() {
            self.declare_enum(i);
        }
        for i in 0..self.structs.len() {
            self.declare_struct(i);
        }
        for i in 0..self.globals.len() {
            self.global_type(i);
        }
        for f in &mut program.funcs {
            for p in &mut f.params {
                self.resolve(&mut p.ty, p.ty_span);
            }
            self.resolve(&mut f.ret, f.ret_span);
            self.sigs.push(Sig {
                params: f.params.iter().map(|p| p.ty).collect(),
                ret: f.ret,
                is_run: f.is_run,
            });
        }
        self.public_types(program);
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
            Name::Const(_) if !is_all_caps(&alias.name) => {
                let message = format!("global const '{}' must be all caps", alias.name);
                self.error(alias.span, message);
            }
            Name::Enum(_) => self.type_naming("enum", alias),
            Name::Struct(_) => self.type_naming("struct", alias),
            _ => {}
        }
    }

    /// Reports a `pub` function, struct field or global const whose type uses a private type,
    /// which importers couldn't name.
    fn public_types(&mut self, program: &Program) {
        let mut found = Vec::new();
        for f in program.funcs.iter().filter(|f| f.is_pub) {
            let types = f.params.iter().map(|p| (p.ty, p.ty_span));
            for (ty, span) in types.chain([(f.ret, f.ret_span)]) {
                if let Some(t) = self.private_type(ty) {
                    let message =
                        format!("public function '{}' uses private type '{t}'", f.name.name);
                    found.push((span, message));
                }
            }
        }
        for s in self.structs.iter().filter(|s| s.is_pub) {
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
        for (span, message) in found {
            self.error(span, message);
        }
    }

    /// The name of a private enum or struct that `ty` is or is built from.
    fn private_type(&self, ty: Type) -> Option<String> {
        match ty {
            Type::Enum(i) => (!self.enums[i].is_pub).then(|| self.enums[i].name.name.clone()),
            Type::Struct(i) => (!self.structs[i].is_pub).then(|| self.structs[i].name.name.clone()),
            Type::Ptr(k) => self.private_type(self.pointers[k].to),
            Type::Array(k) => self.private_type(self.arrays[k].elem),
            Type::Slice(k) => self.private_type(self.slices[k].elem),
            _ => None,
        }
    }

    /// The binding of `name` in module `module`'s top-level scope. Marks the import that binds
    /// it, if one does, as used.
    fn top(&mut self, module: usize, name: &str) -> Option<Res> {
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
                _ => {
                    let message = format!("'{prefix}' is not a module or enum");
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
        let (mut ty, span) = (self.globals[i].ty, self.globals[i].ty_span);
        self.resolve(&mut ty, span);
        self.globals[i].ty = ty;
        self.globals[i].declared = Eval::Done;
        if ty == Type::Void {
            self.error(span, "global const cannot have type void");
        }
        if let Type::Ptr(_) = ty {
            self.error(span, "global const cannot have a pointer type");
        }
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
    /// array type whose length has an error stays `ArrayExpr`; later checks skip both.
    fn resolve(&mut self, ty: &mut Type, span: Span) {
        match *ty {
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
                if let Some(resolved) = self.array_exprs[id].resolved {
                    if let Some(t) = resolved {
                        *ty = t;
                    }
                    return;
                }
                // A use of the type while its length is evaluated is a cycle, which the global
                // const it goes through reports.
                self.array_exprs[id].resolved = Some(None);
                let mut elem = self.array_exprs[id].elem;
                self.resolve(&mut elem, self.array_exprs[id].elem_span);
                let placeholder = Expr::new(ExprKind::Int(0), span);
                let mut len = mem::replace(&mut self.array_exprs[id].len, placeholder);
                let outside = self.enter(self.array_exprs[id].module);
                let n = self.array_len(&mut len);
                self.leave(outside);
                self.array_exprs[id].len = len;
                if let Some(len) = n {
                    let t = Type::Array(intern(&mut self.arrays, Array { elem, len }));
                    self.array_exprs[id].resolved = Some(Some(t));
                    *ty = t;
                }
                return;
            }
            _ => {}
        }
        let Type::Named(id) = *ty else {
            return;
        };
        let (module, path) = (self.type_names[id].module, self.type_names[id].path.clone());
        let name = path_text(&path);
        let found = if path.len() == 1 {
            self.top(module, &name)
        } else {
            let Some(res) = self.lookup(module, &path) else {
                return;
            };
            Some(res)
        };
        let message = match found {
            Some(Res::Item(Name::Enum(i))) => {
                *ty = Type::Enum(i);
                return;
            }
            Some(Res::Item(Name::Struct(i))) => {
                *ty = Type::Struct(i);
                return;
            }
            Some(_) => format!("'{name}' is not a type"),
            None => format!("unknown type '{name}'"),
        };
        self.error(span, message);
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
    /// being checked.
    fn qualified(&self, module: usize, name: &Ident) -> String {
        if module == self.module {
            name.name.clone()
        } else {
            format!("{}::{}", self.modules[module], name.name)
        }
    }

    /// A type as messages show it.
    fn type_name(&self, ty: Type) -> String {
        match ty {
            Type::Named(id) => path_text(&self.type_names[id].path),
            Type::Enum(i) => self.qualified(self.enums[i].module, &self.enums[i].name),
            Type::Struct(i) => self.qualified(self.structs[i].module, &self.structs[i].name),
            Type::Ptr(k) => {
                let p = self.pointers[k];
                let star = if p.is_const { "*const " } else { "*" };
                format!("{star}{}", self.type_name(p.to))
            }
            Type::Array(k) => {
                let a = self.arrays[k];
                format!("[{}, {}]", self.type_name(a.elem), a.len)
            }
            Type::Slice(k) => {
                let s = self.slices[k];
                let qualifier = if s.is_const { "const " } else { "" };
                format!("[{qualifier}{}]", self.type_name(s.elem))
            }
            Type::ArrayExpr(id) => {
                format!("[{}, ?]", self.type_name(self.array_exprs[id].elem))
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
    }

    /// Checks a struct's own rules, once. Its field fills are computed on first use, by
    /// `struct_fills`.
    fn declare_struct(&mut self, i: usize) {
        if self.struct_declared[i] != Eval::Unchecked {
            return;
        }
        self.struct_declared[i] = Eval::InProgress;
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
                .map(|&s| self.structs[s].name.name.as_str())
                .collect();
            let name = &self.structs[j].name;
            let message = format!(
                "struct '{}' contains itself: {}",
                name.name,
                path.join(" -> ")
            );
            let span = name.span;
            let unresolved = TypeName {
                module: self.structs[j].module,
                path: vec![name.clone()],
            };
            self.error(span, message);
            self.type_names.push(unresolved);
            self.structs[i].fields[k].ty = Type::Named(self.type_names.len() - 1);
        }
        stack.pop();
        state[i] = Eval::Done;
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
        let GlobalState::Unchecked(mut init) =
            mem::replace(&mut self.globals[i].state, GlobalState::InProgress)
        else {
            unreachable!()
        };
        // A global first reached from a skipped branch is still evaluated in full.
        let untaken = mem::take(&mut self.untaken);
        let ty = self.globals[i].ty;
        let ctx = self.const_ctx.replace("global const initializer");
        let outside = self.enter(self.globals[i].module);
        let value = if ty == Type::Void || matches!(ty, Type::Ptr(_)) {
            None
        } else {
            self.check(&mut init, ty);
            init.value
        };
        self.untaken = untaken;
        self.const_ctx = ctx;
        self.leave(outside);
        self.globals[i].state = GlobalState::Done(value);
    }

    fn func(&mut self, f: &mut Func) {
        self.locals.clear();
        self.unassigned.clear();
        self.func = f.name.name.clone();
        self.ret = f.ret;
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
                self.resolve(ty, *ty_span);
                let ty = *ty;
                if ty == Type::Void {
                    self.error(*ty_span, "variable cannot have type void");
                }
                let mut value = None;
                if let Some(init) = init
                    && ty != Type::Void
                {
                    self.check(init, ty);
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
            StmtKind::Assign { target, op, value } => self.assign(target, *op, value),
            StmtKind::Return(value) => {
                self.return_value(value.as_mut(), stmt.span);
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
                self.loops.push(Loop::default());
                self.scoped(body);
                let lp = self.loops.pop().expect("pushed above");
                self.live |= lp.continues.is_some();
                if let Some(c) = lp.continues {
                    self.unassigned.extend(c.unassigned);
                }
                for s in step {
                    let StmtKind::Assign { target, op, value } = &mut s.kind else {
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
                let path = self.path();
                match self.loops.last_mut() {
                    Some(lp) if path.live => lp.breaks.push(path),
                    Some(_) => {}
                    None => self.error(stmt.span, "'break' outside a loop"),
                }
                self.live = false;
            }
            StmtKind::Continue => {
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
        }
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
        self.diags.push(error);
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
            _ if !assign => {
                // Reports why the name has no address.
                self.named(e);
                return None;
            }
            Some(Res::Item(Name::Func(_))) => "cannot assign to function",
            Some(Res::Item(Name::Enum(_) | Name::Struct(_))) => "cannot assign to type",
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
            Some(e) if ret == Type::Void => {
                let message = format!("cannot return a value from void function '{}'", self.func);
                self.error(e.span, message);
            }
            Some(e) => {
                self.check(e, ret);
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
            None if ret != Type::Void => {
                let message = format!("missing return value of type {}", self.type_name(ret));
                self.error(span, message);
            }
            None => {}
        }
    }

    fn call_stmt(&mut self, e: &mut Expr) {
        let (path, args, func) = match &mut e.kind {
            ExprKind::Call { path, args, func } => (path, args, func),
            ExprKind::Builtin { name, args } => {
                e.ty = self.builtin(name, args);
                return;
            }
            _ => unreachable!("the parser only accepts calls as statements"),
        };
        let Some(ty) = self.call(path, args, func) else {
            return;
        };
        if ty != Type::Void {
            let message = format!("ignored return value of '{}'", path_text(path));
            self.warning(e.span, message);
        }
        e.ty = Some(ty);
    }

    /// Checks a call of `path`, and sets `func` to the function called.
    fn call(
        &mut self,
        path: &[Ident],
        args: &mut [Expr],
        func: &mut Option<usize>,
    ) -> Option<Type> {
        let (name, span) = (path_text(path), path_span(path));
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
        let Some(Res::Item(Name::Func(i))) = found else {
            self.error(span, format!("'{name}' is not a function"));
            return None;
        };
        *func = Some(i);
        let sig = self.sigs[i].clone();
        if sig.is_run {
            let message = format!("cannot call 'run' function '{name}'");
            self.error(span, message);
        }
        if args.len() != sig.params.len() {
            let plural = if sig.params.len() == 1 { "" } else { "s" };
            let message = format!(
                "'{name}' takes {} argument{plural}, found {}",
                sig.params.len(),
                args.len()
            );
            self.error(span, message);
        }
        for (arg, &ty) in args.iter_mut().zip(&sig.params) {
            self.check(arg, ty);
        }
        if i == self.func_id && self.live {
            self.recursed = true;
            self.self_call.get_or_insert(span);
        }
        if unknown(sig.ret) {
            return None;
        }
        Some(sig.ret)
    }

    fn builtin(&mut self, name: &Ident, args: &mut [Expr]) -> Option<Type> {
        match name.name.as_str() {
            "debug" => {
                if args.len() != 1 {
                    let message = format!("'@debug' takes 1 argument, found {}", args.len());
                    self.error(name.span, message);
                }
                // Every type but void can be printed, and a void call is rejected as a value.
                for arg in args {
                    self.expr(arg, None);
                }
                Some(Type::Void)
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
                Some(Type::Isize)
            }
            _ => {
                self.error(name.span, format!("unknown builtin '@{}'", name.name));
                None
            }
        }
    }

    /// Checks `e` against the type it must have.
    fn check(&mut self, e: &mut Expr, want: Type) {
        // An unknown type was already reported.
        if unknown(want) {
            return;
        }
        if let Some(got) = self.expr(e, Some(want))
            && !self.converts(got, want)
        {
            let message = format!(
                "expected {}, found {}",
                self.type_name(want),
                self.type_name(got)
            );
            self.error(e.span, message);
        }
    }

    /// Whether a value of type `from` can be used where `to` is expected.
    fn converts(&self, from: Type, to: Type) -> bool {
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
            ExprKind::Char(c) => (Type::U8, Some(Value::Int(i128::from(*c)))),
            ExprKind::Bool(b) => (Type::Bool, Some(Value::Int(i128::from(*b)))),
            ExprKind::Name(_) | ExprKind::Path(_) | ExprKind::Global(_) => {
                unreachable!("names are typed above")
            }
            ExprKind::Call { path, args, func } => {
                let ty = self.call(path, args, func)?;
                if ty == Type::Void {
                    let message = format!("void function '{}' used as a value", path_text(path));
                    self.error(span, message);
                    return None;
                }
                (ty, None)
            }
            ExprKind::Builtin { name, args } => {
                let ty = self.builtin(name, args)?;
                if ty == Type::Void {
                    let message = format!("void builtin '@{}' used as a value", name.name);
                    self.error(span, message);
                    return None;
                }
                (ty, None)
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
            Some(Res::Item(Name::Func(_))) => format!("function '{text}' used as a value"),
            Some(Res::Item(Name::Enum(_) | Name::Struct(_))) => {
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
            Some(want) if self.converts(tt, want) && self.converts(et, want) => want,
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
                    && self.converts(ty, want)
                    && self.converts(t, want)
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
        for arm in &arms[..last] {
            if arm.patterns.is_empty() {
                self.error(arm.span, "'else' must be the last arm");
            }
        }
        let ty = ty?;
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
            // `*T` and `*const T` compare as addresses.
            let same =
                lt == rt || (equality && (self.adds_const(lt, rt) || self.adds_const(rt, lt)));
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
        match conversion(source, to) {
            None => {
                let message = format!(
                    "cannot cast {} to {}",
                    self.type_name(from),
                    self.type_name(to)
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
            Some(_) => {}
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
        | Type::Named(_)
        | Type::Enum(_)
        | Type::Struct(_)
        | Type::Ptr(_)
        | Type::Array(_)
        | Type::Slice(_)
        | Type::ArrayExpr(_) => {
            return None;
        }
    })
}

/// The conversion-legality table. `None` if `from` can't convert to `to` at all, `Lossless` if
/// every value of `from` stays the same in `to` on every target, so `as` may do it, and `Lossy`
/// if it needs `as!`.
fn conversion(from: Type, to: Type) -> Option<Conversion> {
    // Not even to the same type.
    if is_aggregate(from) || matches!(from, Type::Ptr(_)) {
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
        | ExprKind::Global(_) => false,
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
    }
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
