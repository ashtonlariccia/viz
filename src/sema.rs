use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::mem;
use std::ops::{Add, Div, Mul, Sub};

use crate::ast::{
    self, Arm, BinOp, Enum, Expr, ExprKind, FieldInit, Func, Ident, Pattern, PatternKind, Pointer,
    Program, Stmt, StmtKind, Struct, Type, UnaryOp, Value,
};
use crate::diag::{Diagnostic, Span};

pub fn check(program: &mut Program, diags: &mut Vec<Diagnostic>) {
    let mut s = Sema {
        diags,
        names: HashMap::new(),
        sigs: Vec::new(),
        globals: Vec::new(),
        enums: mem::take(&mut program.enums),
        structs: mem::take(&mut program.structs),
        enum_eval: Vec::new(),
        struct_eval: Vec::new(),
        type_names: mem::take(&mut program.type_names),
        pointers: mem::take(&mut program.pointers),
        locals: HashMap::new(),
        scopes: Vec::new(),
        func: String::new(),
        ret: Type::Void,
        live: true,
        recursed: false,
        escapes: false,
        self_call: None,
        loops: Vec::new(),
        untaken: 0,
        const_ctx: None,
    };
    s.declare_items(program);
    program.struct_order = s.containment();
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
    for f in &mut program.funcs {
        s.func(f);
    }
    program.enums = s.enums;
    program.structs = s.structs;
    program.type_names = s.type_names;
    program.pointers = s.pointers;
}

struct Sema<'a> {
    diags: &'a mut Vec<Diagnostic>,
    /// Functions, global consts, enums and structs, which share one namespace.
    names: HashMap<String, Name>,
    /// Each function's signature, indexed like `Program::funcs`.
    sigs: Vec<Sig>,
    globals: Vec<GlobalSlot>,
    enums: Vec<Enum>,
    structs: Vec<Struct>,
    enum_eval: Vec<Eval>,
    /// Whether each struct's field fills are computed.
    struct_eval: Vec<Eval>,
    type_names: Vec<String>,
    pointers: Vec<Pointer>,
    locals: HashMap<String, Local>,
    /// Names declared in each open scope, innermost last.
    scopes: Vec<Vec<String>>,
    /// Name and return type of the function being checked.
    func: String,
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
    /// `recursed` at each reachable `break`.
    breaks: Vec<bool>,
    continues: bool,
}

enum Name {
    Func(usize),
    Const(usize),
    Enum(usize),
    Struct(usize),
}

#[derive(Clone)]
struct Sig {
    params: Vec<Type>,
    ret: Type,
    is_run: bool,
}

struct GlobalSlot {
    name: String,
    ty: Type,
    ty_span: Span,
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
            }
            items.push((f.name.clone(), Name::Func(i)));
        }
        let runs: Vec<Span> = program
            .funcs
            .iter()
            .filter(|f| f.is_run)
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
            if g.ty == Type::Void {
                self.error(g.ty_span, "global const cannot have type void");
            }
            if let Type::Ptr(_) = g.ty {
                self.error(g.ty_span, "global const cannot have a pointer type");
            }
            items.push((g.name.clone(), Name::Const(self.globals.len())));
            self.globals.push(GlobalSlot {
                name: g.name.name,
                ty: g.ty,
                ty_span: g.ty_span,
                state: GlobalState::Unchecked(g.init),
            });
        }
        for (i, e) in self.enums.iter().enumerate() {
            items.push((e.name.clone(), Name::Enum(i)));
        }
        for (i, s) in self.structs.iter().enumerate() {
            items.push((s.name.clone(), Name::Struct(i)));
        }
        items.sort_by_key(|(name, _)| name.span.start);
        for (name, item) in items {
            match self.names.entry(name.name) {
                Entry::Occupied(e) => {
                    let message = format!("'{}' is already defined", e.key());
                    self.diags.push(Diagnostic::error(name.span, message));
                }
                Entry::Vacant(e) => {
                    e.insert(item);
                }
            }
        }
        // Type names resolve once every name is known. Pointer types are resolved here, in
        // place, before sema adds any, so each stays in `pointers` once. Unknown names are
        // reported where each type is written.
        for k in 0..self.pointers.len() {
            if let Type::Named(id) = self.pointers[k].to {
                match self.names.get(&self.type_names[id]) {
                    Some(&Name::Enum(i)) => self.pointers[k].to = Type::Enum(i),
                    Some(&Name::Struct(i)) => self.pointers[k].to = Type::Struct(i),
                    _ => {}
                }
            }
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
        for i in 0..self.globals.len() {
            let mut ty = self.globals[i].ty;
            self.resolve(&mut ty, self.globals[i].ty_span);
            self.globals[i].ty = ty;
        }
        for i in 0..self.enums.len() {
            self.declare_enum(i);
        }
        for i in 0..self.structs.len() {
            self.declare_struct(i);
        }
        self.enum_eval = vec![Eval::Unchecked; self.enums.len()];
        self.struct_eval = vec![Eval::Unchecked; self.structs.len()];
    }

    /// Turns a `Type::Named` into the enum or struct it names. An unknown name is reported and
    /// stays `Named`, which later checks skip.
    fn resolve(&mut self, ty: &mut Type, span: Span) {
        if let Type::Ptr(k) = *ty {
            let mut to = self.pointers[k].to;
            self.resolve(&mut to, span);
            return;
        }
        let Type::Named(id) = *ty else {
            return;
        };
        let name = &self.type_names[id];
        let message = match self.names.get(name) {
            Some(&Name::Enum(i)) => {
                *ty = Type::Enum(i);
                return;
            }
            Some(&Name::Struct(i)) => {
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
                format!("{}::{}", e.name.name, variant.name.name)
            }
            _ => v.to_string(),
        }
    }

    /// A type as messages show it.
    fn type_name(&self, ty: Type) -> String {
        match ty {
            Type::Named(id) => self.type_names[id].clone(),
            Type::Enum(i) => self.enums[i].name.name.clone(),
            Type::Struct(i) => self.structs[i].name.name.clone(),
            Type::Ptr(k) => {
                let p = self.pointers[k];
                let star = if p.is_const { "*const " } else { "*" };
                format!("{star}{}", self.type_name(p.to))
            }
            _ => ty.to_string(),
        }
    }

    /// Checks an enum's own rules. Its values are computed on first use, by `enum_values`.
    fn declare_enum(&mut self, i: usize) {
        let name = self.enums[i].name.clone();
        self.type_naming("enum", &name);
        let mut backing = self.enums[i].backing;
        let span = self.enums[i].backing_span;
        self.resolve(&mut backing, span);
        self.enums[i].backing = backing;
        if !is_unsigned(backing) && !matches!(backing, Type::Named(_)) {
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

    /// Checks a struct's own rules. Its field fills are computed on first use, by `struct_fills`.
    fn declare_struct(&mut self, i: usize) {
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

    /// Finds the structs that contain themselves by value, and returns every struct after the
    /// structs it contains.
    fn containment(&mut self) -> Vec<usize> {
        let mut state = vec![Eval::Unchecked; self.structs.len()];
        let mut order = Vec::new();
        for i in 0..self.structs.len() {
            self.visit(i, &mut state, &mut Vec::new(), &mut order);
        }
        order
    }

    /// Depth-first search over by-value struct fields. `InProgress` structs are on `stack`. A
    /// field that closes a cycle is reported and turned back into an unresolved name, so every
    /// later walk over fields terminates.
    fn visit(
        &mut self,
        i: usize,
        state: &mut [Eval],
        stack: &mut Vec<usize>,
        order: &mut Vec<usize>,
    ) {
        if state[i] != Eval::Unchecked {
            return;
        }
        state[i] = Eval::InProgress;
        stack.push(i);
        for k in 0..self.structs[i].fields.len() {
            let Type::Struct(j) = self.structs[i].fields[k].ty else {
                continue;
            };
            if state[j] != Eval::InProgress {
                self.visit(j, state, stack, order);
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
            let id = self
                .type_names
                .iter()
                .position(|n| *n == name.name)
                .expect("the field's type was written as this name");
            self.error(span, message);
            self.structs[i].fields[k].ty = Type::Named(id);
        }
        stack.pop();
        state[i] = Eval::Done;
        order.push(i);
    }

    /// Computes enum `i`'s variant values and default on first use. A use while they are being
    /// computed is a cycle, reported at `span`.
    fn enum_values(&mut self, i: usize, span: Span) -> bool {
        match self.enum_eval[i] {
            Eval::Done => return true,
            Eval::InProgress => {
                let message = format!("enum '{}' depends on itself", self.enums[i].name.name);
                self.error(span, message);
                return false;
            }
            Eval::Unchecked => {}
        }
        self.enum_eval[i] = Eval::InProgress;
        let saved = (
            mem::take(&mut self.untaken),
            self.const_ctx.replace("enum value"),
        );
        let backing = self.enums[i].backing;
        if is_unsigned(backing) {
            let (_, mut max) = backing.range().expect("unsigned types are integers");
            if backing == Type::Usize {
                max = USIZE32_MAX;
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
        self.enum_eval[i] = Eval::Done;
        true
    }

    /// Computes the fill of each field of struct `i` on first use. A use while they are being
    /// computed is a cycle, reported at `span`.
    fn struct_fills(&mut self, i: usize, span: Span) -> bool {
        match self.struct_eval[i] {
            Eval::Done => return true,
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
        self.struct_eval[i] = Eval::InProgress;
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
        self.struct_eval[i] = Eval::Done;
        true
    }

    /// The value something of type `ty` starts with when nothing sets it, or `None` if it must be
    /// set. `span` is where a cycle is reported.
    fn zero(&mut self, ty: Type, span: Span) -> Option<Value> {
        let ready = match ty {
            Type::Enum(j) => self.enum_values(j, span),
            Type::Struct(j) => self.struct_fills(j, span),
            _ => true,
        };
        ready
            .then(|| ast::fill(ty, &self.enums, &self.structs))
            .flatten()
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
        let GlobalState::Unchecked(mut init) =
            mem::replace(&mut self.globals[i].state, GlobalState::InProgress)
        else {
            unreachable!()
        };
        // A global first reached from a skipped branch is still evaluated in full.
        let untaken = mem::take(&mut self.untaken);
        let ty = self.globals[i].ty;
        let ctx = self.const_ctx.replace("global const initializer");
        let value = if ty == Type::Void || matches!(ty, Type::Ptr(_)) {
            None
        } else {
            self.check(&mut init, ty);
            init.value
        };
        self.untaken = untaken;
        self.const_ctx = ctx;
        self.globals[i].state = GlobalState::Done(value);
    }

    fn func(&mut self, f: &mut Func) {
        self.locals.clear();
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

    /// Joins the paths that reach the same point. `exits` holds `recursed` for each live path.
    fn join(&mut self, exits: &[bool]) {
        self.live = !exits.is_empty();
        self.recursed = exits.iter().all(|&r| r);
    }

    fn stmt(&mut self, stmt: &mut Stmt) {
        match &mut stmt.kind {
            StmtKind::Local {
                mutable,
                name,
                ty,
                ty_span,
                init,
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
                };
                self.declare_local(name, "variable", local);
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
                    let (live, recursed) = (self.live, self.recursed);
                    self.scoped(body);
                    if self.live {
                        exits.push(self.recursed);
                    }
                    // Back to the path where the condition was false.
                    (self.live, self.recursed) = (live, recursed);
                }
                if let Some(els) = els {
                    self.scoped(els);
                }
                if self.live {
                    exits.push(self.recursed);
                }
                self.join(&exits);
            }
            StmtKind::While { cond, step, body } => {
                self.check(cond, Type::Bool);
                let (live, recursed) = (self.live, self.recursed);
                self.loops.push(Loop::default());
                self.scoped(body);
                let lp = self.loops.pop().expect("pushed above");
                self.live |= lp.continues;
                for s in step {
                    let StmtKind::Assign { target, op, value } = &mut s.kind else {
                        unreachable!("the parser only accepts assignments in a step")
                    };
                    self.assign(target, *op, value);
                }
                let mut exits = lp.breaks;
                if live && !matches!(cond.kind, ExprKind::Bool(true)) {
                    exits.push(recursed);
                }
                self.join(&exits);
            }
            StmtKind::Match { scrutinee, arms } => {
                self.match_patterns(stmt.span, scrutinee, arms);
                let (live, recursed) = (self.live, self.recursed);
                let mut exits = Vec::new();
                for arm in arms {
                    (self.live, self.recursed) = (live, recursed);
                    self.scoped(&mut arm.body);
                    if self.live {
                        exits.push(self.recursed);
                    }
                }
                self.join(&exits);
            }
            StmtKind::Break => {
                let (live, recursed) = (self.live, self.recursed);
                match self.loops.last_mut() {
                    Some(lp) if live => lp.breaks.push(recursed),
                    Some(_) => {}
                    None => self.error(stmt.span, "'break' outside a loop"),
                }
                self.live = false;
            }
            StmtKind::Continue => {
                let live = self.live;
                match self.loops.last_mut() {
                    Some(lp) => lp.continues |= live,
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
        if self.locals.contains_key(&name.name) || self.names.contains_key(&name.name) {
            self.error(name.span, format!("'{}' is already defined", name.name));
            return;
        }
        self.locals.insert(name.name.clone(), local);
        self.scopes
            .last_mut()
            .expect("locals are declared in a scope")
            .push(name.name.clone());
    }

    /// Reports a `var` without an initializer whose type has no value to start with.
    fn uninitialized(&mut self, name: &Ident, ty: Type) {
        if ast::fill(ty, &self.enums, &self.structs).is_some() {
            return;
        }
        let reason = match ty {
            Type::Enum(i) => format!("enum '{}' has no default", self.enums[i].name.name),
            Type::Struct(i) => {
                let field = self.structs[i]
                    .fields
                    .iter()
                    .find(|f| f.fill.is_none())
                    .expect("a struct without a fill has a field without one");
                format!("field '{}' is required", field.name.name)
            }
            Type::Ptr(_) => "a pointer has no zero value".to_string(),
            // Void and unknown types were already reported.
            _ => return,
        };
        let message = format!("variable '{}' must be initialized: {reason}", name.name);
        self.error(name.span, message);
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
        if op.is_none()
            && let Some(field) = self.const_field(ty)
        {
            let (what, span) = match &target.kind {
                ExprKind::Name(name) => (format!("'{name}'"), target.span),
                ExprKind::Field { name, .. } => (format!("'{}'", name.name), name.span),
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
    }

    /// Types `e`, for which `Expr::is_place` holds, as a place: the operand of `&`, or the target
    /// of an assignment if `assign`, which doesn't count as a use. Returns `None` after an error.
    fn place(&mut self, e: &mut Expr, assign: bool) -> Option<Place> {
        let span = e.span;
        let (place, value) = match &mut e.kind {
            ExprKind::Name(name) => self.place_name(name, span, assign)?,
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
                if matches!(field.ty, Type::Named(_)) {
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
            _ => unreachable!("not a place"),
        };
        e.ty = Some(place.ty);
        e.value = value;
        Some(place)
    }

    /// A name used as a place, and a global const's value.
    fn place_name(
        &mut self,
        name: &str,
        span: Span,
        assign: bool,
    ) -> Option<(Place, Option<Value>)> {
        if let Some(local) = self.locals.get_mut(name) {
            local.used |= !assign;
            // An unknown type was already reported.
            if matches!(local.ty, Type::Named(_)) {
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
        let problem = match self.names.get(name) {
            Some(&Name::Const(i)) => {
                let (ty, value) = self.global(i, span)?;
                let readonly = Some((span, format!("cannot assign to const '{name}'")));
                return Some((Place { ty, readonly }, value));
            }
            _ if !assign => {
                // Reports why the name has no address.
                self.name(name, span);
                return None;
            }
            Some(Name::Func(_)) => "cannot assign to function",
            Some(Name::Enum(_) | Name::Struct(_)) => "cannot assign to type",
            None => "unknown name",
        };
        self.error(span, format!("{problem} '{name}'"));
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
        if matches!(p.to, Type::Named(_)) {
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
        Some(ast::pointer(&mut self.pointers, p))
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
            _ => None,
        }
    }

    /// The index of field `name` in struct type `ty`, or `None` after reporting why there is none.
    fn field_index(&mut self, ty: Type, name: &Ident) -> Option<usize> {
        let message = match ty {
            Type::Struct(i) => {
                let s = &self.structs[i];
                if let Some(k) = s.fields.iter().position(|f| f.name.name == name.name) {
                    return Some(k);
                }
                format!("struct '{}' has no field '{}'", s.name.name, name.name)
            }
            Type::Named(_) => return None,
            _ => format!("{} has no fields", self.type_name(ty)),
        };
        self.error(name.span, message);
        None
    }

    /// The name of a `const` field anywhere inside `ty`, including in nested structs.
    fn const_field(&self, ty: Type) -> Option<String> {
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
            }
            None if ret != Type::Void => {
                let message = format!("missing return value of type {}", self.type_name(ret));
                self.error(span, message);
            }
            None => {}
        }
    }

    fn call_stmt(&mut self, e: &mut Expr) {
        let (name, args) = match &mut e.kind {
            ExprKind::Call { name, args } => (name, args),
            ExprKind::Builtin { name, args } => {
                e.ty = self.builtin(name, args);
                return;
            }
            _ => unreachable!("the parser only accepts calls as statements"),
        };
        let Some(ty) = self.call(name, args) else {
            return;
        };
        if ty != Type::Void {
            let message = format!("ignored return value of '{}'", name.name);
            self.warning(e.span, message);
        }
        e.ty = Some(ty);
    }

    fn call(&mut self, name: &Ident, args: &mut [Expr]) -> Option<Type> {
        if let Some(ctx) = self.const_ctx {
            self.error(name.span, format!("{ctx} cannot call functions"));
            return None;
        }
        let sig = match self.names.get(&name.name) {
            Some(&Name::Func(i)) => self.sigs[i].clone(),
            found => {
                let message = if found.is_some() || self.locals.contains_key(&name.name) {
                    format!("'{}' is not a function", name.name)
                } else {
                    format!("unknown function '{}'", name.name)
                };
                self.error(name.span, message);
                return None;
            }
        };
        if sig.is_run {
            let message = format!("cannot call 'run' function '{}'", name.name);
            self.error(name.span, message);
        }
        if args.len() != sig.params.len() {
            let plural = if sig.params.len() == 1 { "" } else { "s" };
            let message = format!(
                "'{}' takes {} argument{plural}, found {}",
                name.name,
                sig.params.len(),
                args.len()
            );
            self.error(name.span, message);
        }
        for (arg, &ty) in args.iter_mut().zip(&sig.params) {
            self.check(arg, ty);
        }
        if name.name == self.func && self.live {
            self.recursed = true;
            self.self_call.get_or_insert(name.span);
        }
        if matches!(sig.ret, Type::Named(_)) {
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
            _ => {
                self.error(name.span, format!("unknown builtin '@{}'", name.name));
                None
            }
        }
    }

    /// Checks `e` against the type it must have.
    fn check(&mut self, e: &mut Expr, want: Type) {
        // An unknown type was already reported.
        if matches!(want, Type::Named(_)) {
            return;
        }
        if let Some(got) = self.expr(e, Some(want))
            && got != want
            && !self.adds_const(got, want)
        {
            let message = format!(
                "expected {}, found {}",
                self.type_name(want),
                self.type_name(got)
            );
            self.error(e.span, message);
        }
    }

    /// Whether `from` is `*T` and `to` is `*const T`, the one implicit conversion.
    fn adds_const(&self, from: Type, to: Type) -> bool {
        match (from, to) {
            (Type::Ptr(a), Type::Ptr(b)) => {
                self.pointers[a].to == self.pointers[b].to && self.pointers[b].is_const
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
            ExprKind::Name(name) => self.name(name, span)?,
            ExprKind::Call { name, args } => {
                let ty = self.call(name, args)?;
                if ty == Type::Void {
                    let message = format!("void function '{}' used as a value", name.name);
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
            ExprKind::Variant { ty, ty_span, name } => self.variant(*ty, *ty_span, name)?,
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
                if matches!(ty, Type::Named(_)) {
                    return None;
                }
                let value = match &base.value {
                    Some(Value::Struct(fields)) => Some(fields[k].clone()),
                    _ => None,
                };
                (ty, value)
            }
            ExprKind::Deref { .. } | ExprKind::Addr { .. } if self.const_ctx.is_some() => {
                let ctx = self.const_ctx.expect("checked by the guard");
                self.error(span, format!("{ctx} cannot use pointers"));
                return None;
            }
            ExprKind::Deref { operand } => (self.pointee(operand)?.1.to, None),
            ExprKind::Addr { operand } => (self.addr(operand)?, None),
        };
        e.ty = Some(ty);
        e.value = value;
        Some(ty)
    }

    fn name(&mut self, name: &str, span: Span) -> Typed {
        if let Some(local) = self.locals.get_mut(name) {
            local.used = true;
            // An unknown type was already reported.
            if matches!(local.ty, Type::Named(_)) {
                return None;
            }
            return Some((local.ty, local.value.clone()));
        }
        match self.names.get(name) {
            Some(&Name::Const(i)) => self.global(i, span),
            Some(Name::Func(_)) => {
                self.error(span, format!("function '{name}' used as a value"));
                None
            }
            Some(Name::Enum(_) | Name::Struct(_)) => {
                self.error(span, format!("type '{name}' used as a value"));
                None
            }
            None => {
                self.error(span, format!("unknown name '{name}'"));
                None
            }
        }
    }

    /// `Enum::Variant`, where `ty` is the name the parser read.
    fn variant(&mut self, mut ty: Type, ty_span: Span, name: &Ident) -> Typed {
        self.resolve(&mut ty, ty_span);
        let i = match ty {
            Type::Enum(i) => i,
            Type::Named(_) => return None,
            _ => {
                let message = format!("'{}' is not an enum", self.type_name(ty));
                self.error(ty_span, message);
                return None;
            }
        };
        if !self.enum_values(i, ty_span) {
            return None;
        }
        let e = &self.enums[i];
        let Some(v) = e.variants.iter().find(|v| v.name.name == name.name) else {
            let message = format!("enum '{}' has no variant '{}'", e.name.name, name.name);
            self.error(name.span, message);
            return None;
        };
        Some((ty, Some(Value::Int(v.value))))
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
                        field.name.name, self.structs[i].name.name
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
                false,
                span,
            )?)),
            Some(Value::Float(v)) => Some(Value::Float(-v)),
            Some(Value::Struct(_)) => unreachable!("structs are not signed"),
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
        if tt != et {
            let message = format!(
                "'if' branches have different types: {} and {}",
                self.type_name(tt),
                self.type_name(et)
            );
            self.error(els.span, message);
            return None;
        }
        let value = match taken {
            _ if self.untaken > 0 => None,
            Some(1) => then.value.clone(),
            Some(_) => els.value.clone(),
            None => None,
        };
        Some((tt, value))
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
        for (i, arm) in arms.iter_mut().enumerate() {
            if i == first {
                continue;
            }
            let hint = match ty {
                Some(ty) => Some(ty),
                // Checking an untyped arm without a type would only repeat the first error.
                None if untyped(&arm.body) => continue,
                None => hint,
            };
            let (t, arm_recursed) = self.branch(&mut arm.body, hint, skipped(i), recursed);
            all_recursed &= arm_recursed;
            if let (Some(ty), Some(t)) = (ty, t)
                && t != ty
            {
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
        let ty = ty?;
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
        if ty.is_float() || matches!(ty, Type::Struct(_) | Type::Ptr(_)) {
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
                        e.name.name, v.name.name
                    );
                    self.error(span, message);
                }
                None if has_else => self.warning(arms[last].span, "unreachable code"),
                _ => {}
            }
        } else if ty == Type::Usize {
            if !has_else {
                self.error(span, "match on usize needs an 'else' arm");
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
            && !matches!(self.names.get(name), Some(Name::Const(_)))
        {
            let message = if self.locals.contains_key(name) || self.names.contains_key(name) {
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
            let allowed =
                lt.is_integer() || lt.is_float() || (equality && !matches!(lt, Type::Struct(_)));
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
        let wide = l > USIZE32_MAX || r > USIZE32_MAX;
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

    /// `value` is `None` if it overflowed i128. `usize` may be 32-bit, so a usize result above
    /// u32::MAX is an overflow unless an operand is `wide`: already above it, which only `as!`
    /// can make.
    fn in_range(&mut self, value: Option<i128>, ty: Type, wide: bool, span: Span) -> Option<i128> {
        let (min, mut max) = ty.range().expect("arithmetic is only on integers");
        if ty == Type::Usize && !wide {
            max = USIZE32_MAX;
        }
        match value {
            Some(v) if (min..=max).contains(&v) => Some(v),
            Some(v) if ty == Type::Usize && v > max && v <= u64::MAX.into() => {
                let message = "overflow in constant expression: usize may be 32-bit";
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
        if ty == Type::Usize && v > USIZE32_MAX {
            let message =
                format!("integer literal {v} out of range for usize, which may be 32-bit");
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
            (Value::Struct(_), _) => unreachable!("structs don't convert"),
        }
    }
}

const USIZE32_MAX: i128 = u32::MAX as i128;

#[derive(PartialEq)]
enum Conversion {
    Lossless,
    Lossy,
}

/// Number types by the values they hold: unsigned types by their smallest and largest width
/// (`usize` is 32 or 64 bits), signed types by width, floats by mantissa bits.
enum Class {
    Bool,
    Unsigned(u32, u32),
    Signed(u32),
    Float(u32),
}

fn class(ty: Type) -> Option<Class> {
    Some(match ty {
        Type::U8 => Class::Unsigned(8, 8),
        Type::U16 => Class::Unsigned(16, 16),
        Type::U32 => Class::Unsigned(32, 32),
        Type::U64 => Class::Unsigned(64, 64),
        Type::Usize => Class::Unsigned(32, 64),
        Type::I8 => Class::Signed(8),
        Type::I16 => Class::Signed(16),
        Type::I32 => Class::Signed(32),
        Type::I64 => Class::Signed(64),
        Type::F32 => Class::Float(24),
        Type::F64 => Class::Float(53),
        Type::Bool => Class::Bool,
        Type::Void | Type::Named(_) | Type::Enum(_) | Type::Struct(_) | Type::Ptr(_) => {
            return None;
        }
    })
}

/// The conversion-legality table. `None` if `from` can't convert to `to` at all, `Lossless` if
/// every value of `from` stays the same in `to` on every target, so `as` may do it, and `Lossy`
/// if it needs `as!`.
fn conversion(from: Type, to: Type) -> Option<Conversion> {
    // Not even to the same type.
    if matches!(from, Type::Struct(_) | Type::Ptr(_)) {
        return None;
    }
    if from == to {
        return Some(Conversion::Lossless);
    }
    let lossless = match (class(from)?, class(to)?) {
        (Class::Bool, Class::Unsigned(..) | Class::Signed(_)) => true,
        (Class::Bool, _) | (_, Class::Bool) => return None,
        (Class::Unsigned(_, from), Class::Unsigned(to, _)) => from <= to,
        // The sign bit leaves one bit less for the value.
        (Class::Unsigned(_, from), Class::Signed(to)) => from < to,
        (Class::Signed(from), Class::Signed(to)) => from <= to,
        (Class::Signed(_), Class::Unsigned(..)) => false,
        (Class::Unsigned(_, from), Class::Float(mantissa)) => from <= mantissa,
        (Class::Signed(from), Class::Float(mantissa)) => from - 1 <= mantissa,
        (Class::Float(_), Class::Unsigned(..) | Class::Signed(_)) => false,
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

/// Whether `e` is built only from number literals, so its type must come from context.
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
        _ => false,
    }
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
