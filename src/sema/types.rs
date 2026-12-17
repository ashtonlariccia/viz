use super::decls::{path_span, path_text};
use super::exprs::{has_float, max_literal, untyped};
use super::*;

impl Sema<'_> {
    /// Evaluates an array type's length, a constant `usize` of at least 1.
    pub(super) fn array_len(&mut self, len: &mut Expr) -> Option<u64> {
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
    pub(super) fn resolve(&mut self, ty: &mut Type, span: Span) {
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
    pub(super) fn type_arg(&mut self, ty: Type, span: Span) -> bool {
        if ty == Type::Void {
            self.error(span, "void cannot be a type argument");
        }
        ty != Type::Void && !unknown(ty)
    }

    /// The type alias `a` names, resolved on first use. A use while it's resolved is a cycle,
    /// reported at `span`. `None` if it has an error.
    pub(super) fn alias_type(&mut self, a: usize, span: Span) -> Option<Type> {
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
    pub(super) fn struct_instance(
        &mut self,
        g: usize,
        args: Vec<Type>,
        span: Span,
    ) -> Option<usize> {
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
                generic: g,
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
    pub(super) fn type_arg_expr(&mut self, e: &Expr) -> Option<Type> {
        let mut ty = self.written_type(e)?;
        self.resolve(&mut ty, e.span);
        self.type_arg(ty, e.span).then_some(ty)
    }

    /// Reads expression `e`, a type argument, as the type it's written as. A name, path or call
    /// is a type name, `*e` a pointer type, `[e]` a slice type and `[e, n]` an array type.
    pub(super) fn written_type(&mut self, e: &Expr) -> Option<Type> {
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
            ExprKind::Call {
                path,
                args,
                owner: None,
                method: false,
                ..
            } => {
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
    pub(super) fn written_name(&mut self, path: Vec<Ident>, args: Vec<(Type, Span)>) -> Type {
        let module = self.module;
        self.type_names.push(TypeName { module, path, args });
        Type::Named(self.type_names.len() - 1)
    }

    /// The instantiation of generic function `i` with the type arguments `args`, called at
    /// `span`: its index among the functions. The first time, it's made, its signature is
    /// resolved, and its body is queued to be checked. `None` past the depth limit.
    pub(super) fn instance(&mut self, i: usize, args: Vec<Type>, span: Span) -> Option<usize> {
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
    /// The first `from` were checked elsewhere.
    pub(super) fn type_params(&mut self, params: &[Ident], from: usize) {
        for (k, p) in params.iter().enumerate().skip(from) {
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
    pub(super) fn opaque_bindings(&self, params: &[Ident]) -> Ctx {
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
    pub(super) fn generic_names(&mut self, f: &Func) {
        self.module = f.module;
        // A struct function's first type parameters are its struct's, checked with the struct.
        self.type_params(&f.type_params, f.owner.as_ref().map_or(0, |o| o.params));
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
        let exported = self.exported(f);
        for (ty, span) in signature.into_iter().filter(|_| exported) {
            if let Some(t) = self.private_type(ty) {
                let message = format!("public function '{}' uses private type '{t}'", f.name.name);
                self.error(span, message);
            }
        }
        self.names_stmts(&f.body, &mut scopes);
        self.swap_ctx(outside);
    }

    /// The same for generic struct `g`.
    pub(super) fn generic_struct_names(&mut self, g: usize) {
        let s = self.generic_structs[g].clone();
        self.module = s.module;
        self.type_naming("struct", &s.name);
        self.type_params(&s.type_params, 0);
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
                && field.is_pub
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
    pub(super) fn names_type(&mut self, mut ty: Type, span: Span) -> Type {
        self.resolve(&mut ty, span);
        ty
    }

    /// Declares local `name` in the innermost of `scopes`, as `declare_local` would.
    pub(super) fn names_declare(&mut self, name: &Ident, what: &str, scopes: &mut [Vec<String>]) {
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

    pub(super) fn names_stmts(&mut self, stmts: &[Stmt], scopes: &mut Vec<Vec<String>>) {
        scopes.push(Vec::new());
        for stmt in stmts {
            self.names_stmt(stmt, scopes);
        }
        scopes.pop();
    }

    pub(super) fn names_stmt(&mut self, stmt: &Stmt, scopes: &mut Vec<Vec<String>>) {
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

    pub(super) fn names_patterns(&mut self, patterns: &[Pattern], scopes: &mut Vec<Vec<String>>) {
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
    pub(super) fn names_expr(&mut self, e: &Expr, scopes: &mut Vec<Vec<String>>) {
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
            ExprKind::Call {
                path,
                args,
                owner,
                method,
                ..
            } => {
                // A method and a function after `List(T)::` are found through types, which are
                // only known per instantiation.
                let through_type = *method || owner.is_some();
                if !through_type && path.len() > 1 {
                    if let Some(None) = self.owner_type(&path[..path.len() - 1]) {
                        self.lookup(self.module, path);
                    }
                } else if !through_type
                    && !local(&path[0].name, scopes)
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
    pub(super) fn show(&self, v: i128, ty: Type) -> String {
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
            _ => int_text(v, ty),
        }
    }

    /// The name of an item of `module`, qualified with the module name if that isn't the one
    /// being checked and `qualify` is set.
    pub(super) fn qualified(&self, module: usize, name: &Ident, qualify: bool) -> String {
        if module == self.module || !qualify {
            name.name.clone()
        } else {
            format!("{}::{}", self.modules[module], name.name)
        }
    }

    /// A type as messages show it.
    pub(super) fn type_name(&self, ty: Type) -> String {
        self.type_text(ty, true)
    }

    /// A type as messages show it, or with `qualify` unset, as `@debug` does, with no module
    /// names.
    pub(super) fn type_text(&self, ty: Type, qualify: bool) -> String {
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

    /// The type of `e`, the initializer of a declaration with no type written, checked. Literals
    /// with nothing else to type them take `i32` or `f64`. The type must be built in.
    pub(super) fn infer_type(&mut self, e: &mut Expr) -> Option<Type> {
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
    pub(super) fn infer_array(&mut self, e: &mut Expr) -> Option<Type> {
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
    pub(super) fn built_in(&self, ty: Type) -> bool {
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
    pub(super) fn counted(
        &mut self,
        ty: Type,
        shape: Result<usize, &'static str>,
        span: Span,
    ) -> Type {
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
        let len = Expr::new(ExprKind::Int(n as u128), span);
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

    /// The size and alignment of resolved type `ty`, or `None` after an error. A type whose
    /// layout depends on itself, through an array length, is reported at `span`.
    pub(super) fn layout(&mut self, ty: Type, span: Span) -> Option<Layout> {
        if !self.sized(ty, span) {
            return None;
        }
        ast::layout(ty, &self.enums, &self.structs, &self.arrays)
    }

    /// Whether `ty`'s layout can be computed: every enum and struct in it is declared, and none
    /// is inside its own layout. Reports one that is at `span`.
    pub(super) fn sized(&mut self, ty: Type, span: Span) -> bool {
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
    pub(super) fn check(&mut self, e: &mut Expr, want: Type) {
        // An unknown type was already reported.
        if unknown(want) {
            return;
        }
        if let Some(got) = self.expr(e, Some(want)) {
            self.mismatch(e, got, want);
        }
    }

    /// Reports `e`, of type `got`, if it can't be used where `want` is expected.
    pub(super) fn mismatch(&mut self, e: &Expr, got: Type, want: Type) {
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
    pub(super) fn converts(&mut self, from: Type, to: Type, span: Span) -> bool {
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
    pub(super) fn adds_const(&self, from: Type, to: Type) -> bool {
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

    pub(super) fn cast(
        &mut self,
        operand: &mut Expr,
        to: Type,
        lossy: bool,
        op_span: Span,
    ) -> Typed {
        let literal = untyped(operand);
        // Under `as` a literal takes the target type. Under `as!` it takes the widest type of
        // its kind, 64-bit unless a literal in it needs 128, then converts, except that a float
        // literal converts to a float target directly, so it is rounded only once.
        let hint = if !literal {
            None
        } else if let Type::Ptr(_) = to {
            // Only `usize` converts to a pointer.
            Some(Type::Usize)
        } else if !lossy || (to.is_float() && has_float(operand)) {
            Some(to)
        } else if has_float(operand) {
            Some(Type::F64)
        } else {
            let negative = matches!(
                operand.kind,
                ExprKind::Unary {
                    op: UnaryOp::Neg,
                    ..
                }
            );
            let largest = max_literal(operand);
            Some(match negative {
                true if largest > u128::from(i64::MIN.unsigned_abs()) => Type::I128,
                true => Type::I64,
                false if largest > u128::from(u64::MAX) => Type::U128,
                false => Type::U64,
            })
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
    pub(super) fn convert(&mut self, v: Value, from: Type, to: Type, span: Span) -> Value {
        if from == to {
            return v;
        }
        match (v, to) {
            (Value::Int(v), Type::F32) => {
                let r = if from == Type::U128 {
                    (v as u128) as f32
                } else {
                    v as f32
                };
                // Only a `u128` can be past f32's largest finite value.
                if r.is_infinite() {
                    self.warning(span, format!("constant overflowed to {r}"));
                }
                Value::Float(f64::from(r))
            }
            (Value::Int(v), Type::F64) if from == Type::U128 => Value::Float((v as u128) as f64),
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
                let r = wrap(v, to);
                // The same negative pattern is a different number as a `u128` than as anything
                // else.
                if r != v || (v < 0 && (from == Type::U128) != (to == Type::U128)) {
                    let message = format!(
                        "constant truncated from {} to {}",
                        int_text(v, from),
                        int_text(r, to)
                    );
                    self.warning(span, message);
                }
                Value::Int(r)
            }
            (Value::Float(v), _) => {
                let (min, max) = to.range().expect("only numbers convert to an integer");
                let bits = to.bits().expect("only numbers convert to an integer");
                // `as` from a float saturates and turns NaN into 0, as the spec requires. Rust's
                // casts do both.
                let r = if to.is_signed() {
                    (v as i128).clamp(min, max as i128)
                } else {
                    (v as u128).min(max) as i128
                };
                // Both bounds are powers of two, exact in f64.
                let (low, high) = if to.is_signed() {
                    (-(2f64.powi(bits as i32 - 1)), 2f64.powi(bits as i32 - 1))
                } else {
                    (0.0, 2f64.powi(bits as i32))
                };
                if v.is_nan() {
                    self.warning(span, "constant nan converted to 0");
                } else if v.trunc() < low || v.trunc() >= high {
                    let shown = if from == Type::F32 {
                        format!("{:?}", v as f32)
                    } else {
                        format!("{v:?}")
                    };
                    let message = format!("constant saturated from {shown} to {}", int_text(r, to));
                    self.warning(span, message);
                }
                Value::Int(r)
            }
            _ => unreachable!("only numbers convert"),
        }
    }
}

/// The low bits of `v` as a value of integer type `ty`: cut to its width, then sign-extended if
/// it's signed.
pub(super) fn wrap(v: i128, ty: Type) -> i128 {
    let bits = ty.bits().expect("only integers wrap");
    if bits == 128 {
        return v;
    }
    let low = v & ((1 << bits) - 1);
    if ty.is_signed() && low >> (bits - 1) == 1 {
        low - (1 << bits)
    } else {
        low
    }
}

/// `v`, of type `ty`, moved so that `i128` order is `ty`'s order: a `u128`'s bit pattern with
/// its top bit flipped, and any other value as it is. Applying it twice gives `v` back.
pub(super) fn rank(v: i128, ty: Type) -> i128 {
    if ty == Type::U128 { v ^ i128::MIN } else { v }
}

/// The unsigned integer type with the width of integer type `ty`.
pub(super) fn unsigned(ty: Type) -> Type {
    match ty {
        Type::I8 => Type::U8,
        Type::I16 => Type::U16,
        Type::I32 => Type::U32,
        Type::I64 => Type::U64,
        Type::I128 => Type::U128,
        Type::Isize => Type::Usize,
        _ => ty,
    }
}

/// Whether `v` is a value of integer type `ty`. Every `i128` is the bit pattern of a `u128`.
pub(super) fn fits(v: i128, ty: Type) -> bool {
    let (min, max) = ty.range().expect("only integers have a range");
    ty == Type::U128 || (v >= min && (v < 0 || v as u128 <= max))
}

/// Integer value `v` of type `ty` as messages show it.
pub(super) fn int_text(v: i128, ty: Type) -> String {
    if ty == Type::U128 {
        (v as u128).to_string()
    } else {
        v.to_string()
    }
}

/// The range of `usize` or `isize` on a 32-bit target, which their constants stay in unless
/// `as!` made one wider.
pub(super) fn narrow(ty: Type) -> Option<(i128, i128)> {
    match ty {
        Type::Usize => Some((0, u32::MAX.into())),
        Type::Isize => Some((i32::MIN.into(), i32::MAX.into())),
        _ => None,
    }
}

/// Whether `v`, of type `ty`, is outside the 32-bit range of `usize` or `isize`.
pub(super) fn is_wide(v: i128, ty: Type) -> bool {
    narrow(ty).is_some_and(|(low, high)| !(low..=high).contains(&v))
}

#[derive(PartialEq)]
pub(super) enum Conversion {
    Lossless,
    Lossy,
    /// To a pointer: it may not point at anything valid.
    Unsafe,
}

/// Number types by the values they hold: unsigned types by their smallest and largest width
/// (`usize` is 32 or 64 bits), signed types likewise (`isize`), floats by mantissa bits.
pub(super) enum Class {
    Bool,
    Unsigned(u32, u32),
    Signed(u32, u32),
    Float(u32),
}

pub(super) fn class(ty: Type) -> Option<Class> {
    Some(match ty {
        Type::U8 => Class::Unsigned(8, 8),
        Type::U16 => Class::Unsigned(16, 16),
        Type::U32 => Class::Unsigned(32, 32),
        Type::U64 => Class::Unsigned(64, 64),
        Type::U128 => Class::Unsigned(128, 128),
        Type::Usize => Class::Unsigned(32, 64),
        Type::I8 => Class::Signed(8, 8),
        Type::I16 => Class::Signed(16, 16),
        Type::I32 => Class::Signed(32, 32),
        Type::I64 => Class::Signed(64, 64),
        Type::I128 => Class::Signed(128, 128),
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
pub(super) fn conversion(from: Type, to: Type) -> Option<Conversion> {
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

/// Whether `ty` is a struct, array or slice, which no operator applies to.
pub(super) fn is_aggregate(ty: Type) -> bool {
    matches!(ty, Type::Struct(_) | Type::Array(_) | Type::Slice(_))
}

pub(super) fn is_unsigned(ty: Type) -> bool {
    matches!(
        ty,
        Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::Usize
    )
}

/// Whether `ty` is an unknown name or an array type whose length had an error, which was
/// already reported, so later checks skip it.
pub(super) fn unknown(ty: Type) -> bool {
    matches!(ty, Type::Named(_) | Type::ArrayExpr(_))
}

/// The number of elements of `init` if it's an array literal, which a `_` array length counts,
/// or why it can't be counted.
pub(super) fn literal_len(init: Option<&Expr>) -> Result<usize, &'static str> {
    match init.map(|e| &e.kind) {
        Some(ExprKind::ArrayLit(elems)) => Ok(elems.len()),
        Some(ExprKind::ArrayFill(_)) => Err("'_' cannot count the elements of a fill literal"),
        _ => Err("'_' needs an array literal initializer"),
    }
}
