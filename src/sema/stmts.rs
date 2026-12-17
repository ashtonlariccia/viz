use super::exprs::{arithmetic, called, untyped};
use super::types::{literal_len, unknown};
use super::*;

impl Sema<'_> {
    pub(super) fn func(&mut self, f: &mut Func) {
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
    pub(super) fn stmts(&mut self, stmts: &mut [Stmt]) {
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

    pub(super) fn scoped(&mut self, stmts: &mut [Stmt]) {
        self.scopes.push(Vec::new());
        self.stmts(stmts);
        self.exit_scope();
    }

    pub(super) fn exit_scope(&mut self) {
        // Falling off the end runs the block's `defer`s.
        let depth = self.scopes.len();
        self.run_defers(depth - 1, false);
        self.defers.retain(|d| d.depth < depth);
        let names = self.scopes.pop().expect("a scope is open");
        for name in names {
            let local = self.locals.remove(&name).expect("declared in this scope");
            // `self` decides how a method is called, whether or not the body reads it.
            if !local.used && name != "self" {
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
    pub(super) fn run_defers(&mut self, above: usize, error: bool) {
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

    pub(super) fn path(&self) -> Path {
        Path {
            live: self.live,
            recursed: self.recursed,
            unassigned: self.unassigned.clone(),
        }
    }

    pub(super) fn resume(&mut self, path: Path) {
        self.live = path.live;
        self.recursed = path.recursed;
        self.unassigned = path.unassigned;
    }

    /// Joins the live paths that reach the same point. A variable is assigned after the join
    /// only if it is on every path.
    pub(super) fn join(&mut self, exits: Vec<Path>) {
        self.live = !exits.is_empty();
        self.recursed = exits.iter().all(|p| p.recursed);
        self.unassigned = exits.into_iter().flat_map(|p| p.unassigned).collect();
        // A path from inside a scope that has ended may name its locals.
        self.unassigned
            .retain(|name| self.locals.contains_key(name));
    }

    pub(super) fn stmt(&mut self, stmt: &mut Stmt) {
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
                let errors = self.error_count;
                let (_, sources) = self.covered(|s| s.assign(target, *op, value));
                self.pass_on(*try_span, &before, sources, self.error_count > errors);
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
    pub(super) fn leave_loop(&mut self, what: &str, span: Span) {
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

    pub(super) fn declare_local(&mut self, name: &Ident, what: &str, local: Local) {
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
    pub(super) fn read_undef(&mut self, name: &str, span: Span) {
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
    pub(super) fn undef_array(&mut self, ty: Type, span: Span) {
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
    pub(super) fn uninitialized(&mut self, name: &Ident, ty: Type) {
        if let Some(message) = self.hidden(ty) {
            self.error(name.span, message);
            return;
        }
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
    pub(super) fn no_fill(&self, ty: Type) -> Option<String> {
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
    pub(super) fn assign(
        &mut self,
        target: &mut Expr,
        op: Option<(BinOp, Span)>,
        value: &mut Expr,
    ) {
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
        if let Some((op, op_span)) = op
            && op.is_shift()
        {
            self.shift_amount(op, op_span, ty, value, false);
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
    pub(super) fn read_root(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Name(name) => self.read_undef(name, e.span),
            ExprKind::Field { base, .. } | ExprKind::Index { base, .. } => self.read_root(base),
            _ => {}
        }
    }

    pub(super) fn return_value(&mut self, value: Option<&mut Expr>, span: Span) {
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
    pub(super) fn dangling(&mut self, e: &Expr) {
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

    pub(super) fn call_stmt(&mut self, e: &mut Expr) {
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
}
