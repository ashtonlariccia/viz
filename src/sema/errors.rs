use super::exprs::untyped;
use super::types::unknown;
use super::*;

impl Sema<'_> {
    /// Makes `Fault` and each declared error set, and gives every error its code: `Fault`'s
    /// first, then each set's in load order, then declaration order. Combined sets get their
    /// codes once names resolve, in `set_codes`.
    pub(super) fn declare_sets(&mut self, program: &Program) {
        let fault = [
            "OutOfBounds",
            "DivByZero",
            "Overflow",
            "BadCast",
            "BadShift",
        ];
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
    pub(super) fn add_error(&mut self, t: usize, name: &str) {
        self.error_names
            .push(format!("{}::{name}", self.sets[t].name));
        let code = self.error_names.len() as u16;
        self.sets[t].variants.push((name.to_string(), code));
        self.sets[t].codes.insert(code);
    }

    /// Computes the codes of combined set `t`, from the sets it combines. `stack` holds the sets
    /// whose codes are being computed, so a set that includes itself is reported.
    pub(super) fn set_codes(&mut self, t: usize, stack: &mut Vec<usize>) {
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

    /// The set an explicit error union return type names: `E`, or `A | B`, made into one set.
    pub(super) fn explicit_set(&mut self, sets: &mut [(Type, Span)]) -> usize {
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

    /// Types `e`, a call, maybe under `try`, `catch` or postfix `!`, as a statement, whose
    /// result may be void.
    pub(super) fn effect(&mut self, e: &mut Expr) -> Option<Type> {
        let span = e.span;
        // Only a struct's own `len` or `ptr` makes `.len()` or `.ptr()` a call, which checking it
        // rewrites it to.
        if let ExprKind::Len { .. } | ExprKind::Ptr { .. } = e.kind {
            self.statement = Some(span);
            let ty = self.expr(e, None);
            self.statement = None;
            if let ExprKind::Call { .. } = e.kind {
                return ty;
            }
            if ty.is_some() {
                self.error(span, "expression statement must be a call");
            }
            return None;
        }
        let ty = match &mut e.kind {
            ExprKind::Call {
                path,
                args,
                context,
                func,
                owner,
                method,
            } => self.call(path, args, context, func, owner, *method),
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
    pub(super) fn covered<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> (R, Vec<Source>) {
        self.covers.push(Vec::new());
        let saved = self.cover.replace(self.covers.len() - 1);
        let r = f(self);
        self.cover = saved;
        let sources = self.covers.pop().expect("pushed above");
        (r, sources)
    }

    /// Checks `f`, which checks statements inside an expression: no `try` or `catch` reaches
    /// into them.
    pub(super) fn uncovered<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let saved = self.cover.take();
        let r = f(self);
        self.cover = saved;
        r
    }

    /// Notes that a `try` or `catch`, if one reaches the operation at `span`, handles `Fault`
    /// error `code` there.
    pub(super) fn fault(&mut self, code: u16, span: Span) {
        if let Some(c) = self.cover {
            self.covers[c].push(Source {
                errors: Errors::Code(code),
                span,
                call: None,
            });
        }
    }

    /// The `Fault` errors integer operator `op` can produce, given its right side.
    pub(super) fn arithmetic_faults(&mut self, op: BinOp, rhs: &Expr, ty: Type, span: Span) {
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
    /// path from before the `try`. `failed` is set if checking its operand reported an error,
    /// which may be why nothing is in its reach.
    pub(super) fn pass_on(
        &mut self,
        span: Span,
        before: &Path,
        sources: Vec<Source>,
        failed: bool,
    ) {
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
            if !failed {
                self.warning(span, "'try' has no effect");
            }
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
    pub(super) fn try_expr(
        &mut self,
        span: Span,
        operand: &mut Expr,
        hint: Option<Type>,
        stmt: bool,
    ) -> Option<Type> {
        let before = self.path();
        let errors = self.error_count;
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
        self.pass_on(span, &before, sources, self.error_count > errors);
        ty
    }

    /// `operand!`, at `span`: `operand` must be a call that can fail.
    pub(super) fn unwrap(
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
    pub(super) fn catch(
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
        let errors = self.error_count;
        let (ty, sources) = self.covered(|s| {
            if stmt {
                s.effect(operand)
            } else {
                s.expr(operand, hint)
            }
        });
        // Checking an operand that had an error may be why nothing in it can fail.
        if sources.is_empty() && self.error_count == errors {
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
    pub(super) fn catch_value(&mut self, v: &mut Expr, ty: Option<Type>) {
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
    pub(super) fn must_leave(&mut self, open: Span, stmt: bool) {
        if self.live && !stmt {
            let message = "this block must leave with 'return', 'break' or 'continue'";
            self.error(open, message);
        }
    }

    /// Reports an `else` arm that isn't last.
    pub(super) fn else_last<T>(&mut self, arms: &[Arm<T>]) {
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
    pub(super) fn error_arms<T>(
        &mut self,
        span: Span,
        arms: &mut [Arm<T>],
        set: usize,
        what: &'static str,
    ) {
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
    pub(super) fn error_pattern(&mut self, p: &mut Pattern) -> Option<(Vec<u16>, String)> {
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
    pub(super) fn infer(&mut self) {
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
    pub(super) fn funcs_in(&self, errors: Errors, out: &mut Vec<usize>) {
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
    pub(super) fn collect(&self, errors: Errors, out: &mut BTreeSet<u16>) {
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
    pub(super) fn error_name(&self, code: u16) -> &str {
        &self.error_names[usize::from(code) - 1]
    }

    /// Runs the checks that need every error set inferred.
    pub(super) fn settle(&mut self) {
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
}

/// The strongly connected components of the graph whose edges from each node are `deps`, each
/// after every component it has an edge to.
pub(super) fn components(deps: &[Vec<usize>]) -> Vec<Vec<usize>> {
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
