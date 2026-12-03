use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::mem;

use crate::ast::{BinOp, Expr, ExprKind, Func, Ident, Program, StmtKind, Type, UnaryOp};
use crate::diag::{Diagnostic, Span};

pub fn check(program: &mut Program, diags: &mut Vec<Diagnostic>) {
    let mut s = Sema {
        diags,
        names: HashMap::new(),
        globals: Vec::new(),
        locals: HashMap::new(),
        func: String::new(),
        reachable: true,
        conditional: 0,
        recursion: None,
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
    /// Name of the function being checked.
    func: String,
    reachable: bool,
    /// Number of `&&`/`||` right-hand sides around the current expression.
    conditional: usize,
    /// First call of the current function to itself that runs on every path.
    recursion: Option<Span>,
    in_global: bool,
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
        let ty = self.globals[i].ty;
        let value = if ty == Type::Void {
            None
        } else {
            self.check(&mut init, ty);
            init.value
        };
        self.globals[i].state = GlobalState::Done(value);
    }

    fn func(&mut self, f: &mut Func) {
        self.locals.clear();
        self.func = f.name.name.clone();
        self.reachable = true;
        self.recursion = None;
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
        let ret = f.ret;
        let mut returned = false;
        for stmt in &mut f.body {
            if returned && self.reachable {
                self.warning(stmt.span, "unreachable code");
                self.reachable = false;
            }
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
                StmtKind::Assign { name, value } => self.assign(name, value),
                StmtKind::Return(value) => {
                    self.ret(ret, value.as_mut(), stmt.span);
                    returned = true;
                }
                StmtKind::Expr(e) => self.call_stmt(e),
            }
        }
        if !returned && ret != Type::Void {
            let message = format!("missing return in function '{}'", f.name.name);
            self.error(f.end, message);
        }
        if let Some(span) = self.recursion {
            let message = format!("function '{}' calls itself unconditionally", f.name.name);
            self.warning(span, message);
        }
        let unused: Vec<(String, LocalKind, Span)> = self
            .locals
            .iter()
            .filter(|(_, l)| !l.used)
            .map(|(name, l)| (name.clone(), l.kind, l.span))
            .collect();
        for (name, kind, span) in unused {
            let what = if kind == LocalKind::Param {
                "parameter"
            } else {
                "variable"
            };
            self.warning(span, format!("unused {what} '{name}'"));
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
    }

    fn assign(&mut self, name: &Ident, value: &mut Expr) {
        let local = self.locals.get(&name.name).map(|l| (l.kind, l.ty));
        let problem = match local {
            Some((LocalKind::Var, ty)) => return self.check(value, ty),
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

    fn ret(&mut self, ret: Type, value: Option<&mut Expr>, span: Span) {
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
        let ExprKind::Call { name, args } = &mut e.kind else {
            unreachable!("the parser only accepts calls as statements")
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
        if name.name == self.func
            && self.reachable
            && self.conditional == 0
            && self.recursion.is_none()
        {
            self.recursion = Some(name.span);
        }
        Some(sig.ret)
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
            Some(v) => Some(self.in_range(v.checked_neg(), ty, span)?),
            None => None,
        };
        Some((ty, value))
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
            self.conditional += 1;
            let rt = self.expr(rhs, Some(Type::Bool));
            self.conditional -= 1;
            let (lt, rt) = (lt?, rt?);
            if lt != Type::Bool || rt != Type::Bool {
                self.op_error(op, op_span, lt, rt);
                return None;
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
            (Some(l), Some(r)) => Some(self.fold(op, l, r, ty, op_span)?),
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
        _ => false,
    }
}

fn is_all_caps(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}
