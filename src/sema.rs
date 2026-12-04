use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::mem;
use std::ops::{Add, Div, Mul, Sub};

use crate::ast::{
    Arm, BinOp, Expr, ExprKind, Func, Ident, Pattern, PatternKind, Program, Stmt, StmtKind, Type,
    UnaryOp, Value,
};
use crate::diag::{Diagnostic, Span};

pub fn check(program: &mut Program, diags: &mut Vec<Diagnostic>) {
    let mut s = Sema {
        diags,
        names: HashMap::new(),
        globals: Vec::new(),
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
        in_global: false,
    };
    s.declare_items(program);
    s.in_global = true;
    for i in 0..s.globals.len() {
        s.check_global(i);
    }
    s.in_global = false;
    for f in &mut program.funcs {
        s.func(f);
    }
}

struct Sema<'a> {
    diags: &'a mut Vec<Diagnostic>,
    /// Functions and global consts, which share one namespace.
    names: HashMap<String, Name>,
    globals: Vec<GlobalSlot>,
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
    in_global: bool,
}

#[derive(Default)]
struct Loop {
    /// `recursed` at each reachable `break`.
    breaks: Vec<bool>,
    continues: bool,
}

enum Name {
    Func(Sig),
    Const(usize),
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

impl Sema<'_> {
    fn error(&mut self, span: Span, message: impl Into<String>) {
        self.diags.push(Diagnostic::error(span, message));
    }

    fn warning(&mut self, span: Span, message: impl Into<String>) {
        self.diags.push(Diagnostic::warning(span, message));
    }

    fn declare_items(&mut self, program: &mut Program) {
        let mut items = Vec::new();
        for f in &program.funcs {
            self.reserved(&f.name);
            if f.is_run {
                if let Some(p) = f.params.first() {
                    self.error(p.name.span, "'run' takes no parameters");
                }
                if f.ret != Type::U8 {
                    self.error(f.ret_span, "'run' must return u8");
                }
            }
            let sig = Sig {
                params: f.params.iter().map(|p| p.ty).collect(),
                ret: f.ret,
                is_run: f.is_run,
            };
            items.push((f.name.clone(), Name::Func(sig)));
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
            items.push((g.name.clone(), Name::Const(self.globals.len())));
            self.globals.push(GlobalSlot {
                name: g.name.name,
                ty: g.ty,
                state: GlobalState::Unchecked(g.init),
            });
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
        let value = if ty == Type::Void {
            None
        } else {
            self.check(&mut init, ty);
            init.value
        };
        self.untaken = untaken;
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
                let ty = *ty;
                if ty == Type::Void {
                    self.error(*ty_span, "variable cannot have type void");
                }
                let mut value = None;
                if let Some(init) = init
                    && ty != Type::Void
                {
                    self.check(init, ty);
                    value = init.value;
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
            StmtKind::Assign { name, op, value } => self.assign(name, *op, value),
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
                    let StmtKind::Assign { name, op, value } = &mut s.kind else {
                        unreachable!("the parser only accepts assignments in a step")
                    };
                    self.assign(name, *op, value);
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

    fn assign(&mut self, name: &Ident, op: Option<(BinOp, Span)>, value: &mut Expr) {
        let local = self.locals.get(&name.name).map(|l| (l.kind, l.ty));
        let problem = match local {
            Some((LocalKind::Var, ty)) => {
                self.check(value, ty);
                if let Some((op, op_span)) = op
                    && !arithmetic(op, ty)
                    && value.ty == Some(ty)
                {
                    self.op_error(op, op_span, ty, ty);
                }
                return;
            }
            Some((LocalKind::Const, _)) => "cannot assign to const",
            Some((LocalKind::Param, _)) => "cannot assign to parameter",
            None => match self.names.get(&name.name) {
                Some(Name::Const(_)) => "cannot assign to const",
                Some(Name::Func(_)) => "cannot assign to function",
                None => "unknown name",
            },
        };
        self.error(name.span, format!("{problem} '{}'", name.name));
    }

    fn return_value(&mut self, value: Option<&mut Expr>, span: Span) {
        let ret = self.ret;
        match value {
            Some(e) if ret == Type::Void => {
                let message = format!("cannot return a value from void function '{}'", self.func);
                self.error(e.span, message);
            }
            Some(e) => self.check(e, ret),
            None if ret != Type::Void => {
                self.error(span, format!("missing return value of type {ret}"))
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
        if self.in_global {
            self.error(name.span, "global const initializer cannot call functions");
            return None;
        }
        let sig = match self.names.get(&name.name) {
            Some(Name::Func(sig)) => sig.clone(),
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
        Some(sig.ret)
    }

    fn builtin(&mut self, name: &Ident, args: &mut [Expr]) -> Option<Type> {
        match name.name.as_str() {
            "debug" => {
                if args.len() != 1 {
                    let message = format!("'@debug' takes 1 argument, found {}", args.len());
                    self.error(name.span, message);
                }
                // Every number type and bool can be printed; a void call is rejected as a value.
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
        if let Some(got) = self.expr(e, Some(want))
            && got != want
        {
            self.error(e.span, format!("expected {want}, found {got}"));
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
                        self.error(span, format!("expected {ty}, found float literal"));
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
                    self.error(span, format!("cannot apply '!' to {ty}"));
                    return None;
                }
                (Type::Bool, operand.value.map(|v| Value::Int(1 - v.int())))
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
                lossy,
                op_span,
            } => self.cast(operand, *ty, *lossy, *op_span)?,
        };
        e.ty = Some(ty);
        e.value = value;
        Some(ty)
    }

    fn name(&mut self, name: &str, span: Span) -> Typed {
        if let Some(local) = self.locals.get_mut(name) {
            local.used = true;
            return Some((local.ty, local.value));
        }
        match self.names.get(name) {
            Some(&Name::Const(i)) => self.global(i, span),
            Some(Name::Func(_)) => {
                self.error(span, format!("function '{name}' used as a value"));
                None
            }
            None => {
                self.error(span, format!("unknown name '{name}'"));
                None
            }
        }
    }

    fn global(&mut self, i: usize, span: Span) -> Typed {
        self.check_global(i);
        let slot = &self.globals[i];
        match slot.state {
            GlobalState::Done(value) => value.map(|v| (slot.ty, Some(v))),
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
            self.error(span, format!("cannot apply '-' to {ty}"));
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
        let taken = cond.value.map(Value::int);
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
            let message = format!("'if' branches have different types: {tt} and {et}");
            self.error(els.span, message);
            return None;
        }
        let value = match taken {
            _ if self.untaken > 0 => None,
            Some(1) => then.value,
            Some(_) => els.value,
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
                let message = format!("'match' arms have different types: {ty} and {t}");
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
            Some(i) => arms[i].body.value,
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
        if ty.is_float() {
            self.error(scrutinee.span, format!("cannot match on {ty}"));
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
                    let message = format!("value {} is already covered", show(lo, ty));
                    self.error(later, message);
                }
                if hi <= end {
                    continue;
                }
            }
            covered = Some((hi, at));
        }
        let has_else = arms[last].patterns.is_empty();
        if ty == Type::Usize {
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
                let message = format!("match is not exhaustive: {} not covered", show(next, ty));
                self.error(span, message);
            }
            if next > max && has_else {
                self.warning(arms[last].span, "unreachable code");
            }
        }
        let v = scrutinee.value?.int();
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
                if ty == Type::Bool {
                    self.error(p.span, "range pattern on bool");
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
            self.error(e.span, format!("expected {ty}, found {got}"));
            return None;
        }
        Some(e.value?.int())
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
            let decided = lhs.value.filter(|l| (l.int() == 1) == (op == BinOp::Or));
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
            let allowed = lt.is_integer() || lt.is_float() || matches!(op, BinOp::Eq | BinOp::Ne);
            if lt != rt || !allowed {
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
        let value = match (lhs.value, rhs.value) {
            (Some(l), Some(r)) if self.untaken == 0 => {
                Some(self.fold(op, l, r, operand_ty, op_span)?)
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
        let message = if lt == rt {
            format!("cannot apply '{op}' to {lt}")
        } else {
            format!("cannot apply '{op}' to {lt} and {rt}")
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
            self.error(span, format!("expected {ty}, found integer literal"));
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
        match conversion(from, to) {
            None => {
                self.error(op_span, format!("cannot cast {from} to {to}"));
                return None;
            }
            Some(Conversion::Lossy) if !lossy => {
                let message = format!("cast from {from} to {to} can lose information; use 'as!'");
                self.error(op_span, message);
                return None;
            }
            Some(_) => {}
        }
        if from == to && !literal {
            self.warning(op_span, format!("redundant cast to {to}"));
        }
        let value = match operand.value {
            Some(v) if self.untaken == 0 => Some(self.convert(v, from, to, op_span)),
            _ => None,
        };
        Some((to, value))
    }

    /// Folds a conversion that `conversion` allows, warning where `as!` changes a constant.
    fn convert(&mut self, v: Value, from: Type, to: Type, span: Span) -> Value {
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
        Type::Void => return None,
    })
}

/// The conversion-legality table. `None` if `from` can't convert to `to` at all, `Lossless` if
/// every value of `from` stays the same in `to` on every target, so `as` may do it, and `Lossy`
/// if it needs `as!`.
fn conversion(from: Type, to: Type) -> Option<Conversion> {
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

/// A matched value as a diagnostic shows it.
fn show(v: i128, ty: Type) -> String {
    match (ty, v) {
        (Type::Bool, 0) => "false".to_string(),
        (Type::Bool, _) => "true".to_string(),
        _ => v.to_string(),
    }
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
