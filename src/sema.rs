use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::mem;

use crate::ast::{BinOp, Expr, ExprKind, Func, Ident, Program, Stmt, StmtKind, Type, UnaryOp};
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
    Done(Option<i128>),
}

struct Local {
    ty: Type,
    kind: LocalKind,
    value: Option<i128>,
    used: bool,
    span: Span,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LocalKind {
    Var,
    Const,
    Param,
}

type Typed = Option<(Type, Option<i128>)>;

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
                    && ty.range().is_none()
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
                // Every integer type and bool can be printed; a void call is rejected as a value.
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

    /// Types `e` and folds it if constant. `hint` is the type an integer literal takes when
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
                let v = i128::from(*v);
                let Some((_, max)) = ty.range() else {
                    self.error(span, format!("expected {ty}, found integer literal"));
                    return None;
                };
                if v > max {
                    self.error(span, format!("integer literal {v} out of range for {ty}"));
                    return None;
                }
                (ty, Some(v))
            }
            ExprKind::Char(c) => (Type::U8, Some(i128::from(*c))),
            ExprKind::Bool(b) => (Type::Bool, Some(i128::from(*b))),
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
                (Type::Bool, operand.value.map(|v| 1 - v))
            }
            ExprKind::Binary {
                op,
                op_span,
                lhs,
                rhs,
            } => self.binary(*op, *op_span, lhs, rhs, hint)?,
            ExprKind::If { cond, then, els } => self.if_expr(cond, then, els, hint)?,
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
            return Some((ty, Some(-v)));
        }
        let ty = self.expr(operand, hint)?;
        if !ty.is_signed() {
            self.error(span, format!("cannot apply '-' to {ty}"));
            return None;
        }
        let value = match operand.value {
            Some(v) if self.untaken == 0 => Some(self.in_range(v.checked_neg(), ty, span)?),
            _ => None,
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
        let taken = cond.value;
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

    /// Checks one branch of an `if` expression, starting from the path state before it.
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
        let ty = if matches!(op, BinOp::And | BinOp::Or) {
            let lt = self.expr(lhs, Some(Type::Bool));
            // `false && x` is false and `true || x` is true, whatever `x` is.
            let decided = lhs.value.filter(|&l| (l == 1) == (op == BinOp::Or));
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
            Type::Bool
        } else if op.is_comparison() {
            let (lt, rt) = self.operands(lhs, rhs, None)?;
            let allowed = lt.range().is_some() || matches!(op, BinOp::Eq | BinOp::Ne);
            if lt != rt || !allowed {
                self.op_error(op, op_span, lt, rt);
                return None;
            }
            Type::Bool
        } else {
            let (lt, rt) = self.operands(lhs, rhs, hint)?;
            if lt != rt || lt.range().is_none() {
                self.op_error(op, op_span, lt, rt);
                return None;
            }
            lt
        };
        let value = match (lhs.value, rhs.value) {
            (Some(l), Some(r)) if self.untaken == 0 => Some(self.fold(op, l, r, ty, op_span)?),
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

    fn fold(&mut self, op: BinOp, l: i128, r: i128, ty: Type, span: Span) -> Option<i128> {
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
            BinOp::Eq => return Some((l == r).into()),
            BinOp::Ne => return Some((l != r).into()),
            BinOp::Lt => return Some((l < r).into()),
            BinOp::Le => return Some((l <= r).into()),
            BinOp::Gt => return Some((l > r).into()),
            BinOp::Ge => return Some((l >= r).into()),
            BinOp::And => return Some((l != 0 && r != 0).into()),
            BinOp::Or => return Some((l != 0 || r != 0).into()),
        };
        self.in_range(value, ty, span)
    }

    /// `value` is `None` if it overflowed i128.
    fn in_range(&mut self, value: Option<i128>, ty: Type, span: Span) -> Option<i128> {
        let (min, max) = ty.range().expect("arithmetic is only on integers");
        match value {
            Some(v) if (min..=max).contains(&v) => Some(v),
            _ => {
                self.error(span, "overflow in constant expression");
                None
            }
        }
    }
}

/// Whether `e` is built only from integer literals, so its type must come from context.
fn untyped(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_) => true,
        ExprKind::Unary {
            op: UnaryOp::Neg,
            operand,
        } => untyped(operand),
        ExprKind::Binary { op, lhs, rhs, .. } => op.is_arithmetic() && untyped(lhs) && untyped(rhs),
        ExprKind::If { then, els, .. } => untyped(then) && untyped(els),
        _ => false,
    }
}

fn is_all_caps(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}
