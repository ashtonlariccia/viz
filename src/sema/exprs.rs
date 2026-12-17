use std::ops::{Add, Div, Mul, Sub};

use super::decls::{path_span, path_text};
use super::types::{fits, is_aggregate, is_wide, narrow, rank, unknown, unsigned, wrap};
use super::*;

impl Sema<'_> {
    /// Types `e`, for which `Expr::is_place` holds, as a place: the operand of `&`, or the target
    /// of an assignment if `assign`, which doesn't count as a use. Returns `None` after an error.
    pub(super) fn place(&mut self, e: &mut Expr, assign: bool) -> Option<Place> {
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
    pub(super) fn place_name(
        &mut self,
        e: &mut Expr,
        assign: bool,
    ) -> Option<(Place, Option<Value>)> {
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
    pub(super) fn pointee(&mut self, operand: &mut Expr) -> Option<(Type, Pointer)> {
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
    pub(super) fn addr(&mut self, operand: &mut Expr) -> Option<Type> {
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
    /// `*const T` if not. Like `&`, an array base needs a place. `Some(None)` if `base` is a
    /// struct, or a pointer to one, that defines its own `ptr`.
    pub(super) fn ptr(&mut self, base: &mut Expr) -> Option<Option<Type>> {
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
            ty if self.struct_has(ty, "ptr") => return Some(None),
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
        Some(Some(Type::Ptr(intern(&mut self.pointers, p))))
    }

    /// Reports `base.name` where `base` is a pointer. There's no auto-dereference.
    pub(super) fn field_of_pointer(&mut self, base: &Expr, name: &Ident) {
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
    pub(super) fn local_root<'e>(&self, e: &'e Expr) -> Option<(&'static str, &'e str)> {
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
    pub(super) fn mark_used(&mut self, e: &Expr) {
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
    pub(super) fn local_in_const(&mut self, name: &str, span: Span) -> bool {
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
    pub(super) fn field_index(&mut self, ty: Type, name: &Ident) -> Option<usize> {
        let message = match ty {
            Type::Struct(i) => {
                let s = &self.structs[i];
                match s.fields.iter().position(|f| f.name.name == name.name) {
                    Some(k) if s.module == self.module || s.fields[k].is_pub => return Some(k),
                    Some(_) => {
                        format!("field '{}' of {} is private", name.name, self.type_name(ty))
                    }
                    None => format!(
                        "struct '{}' has no field '{}'",
                        self.type_name(ty),
                        name.name
                    ),
                }
            }
            Type::Named(_) | Type::ArrayExpr(_) => return None,
            _ => format!("{} has no fields", self.type_name(ty)),
        };
        self.error(name.span, message);
        None
    }

    /// Why struct `i` can't be built here: it's declared in another file and has a private
    /// field.
    pub(super) fn private_build(&self, i: usize) -> Option<String> {
        let s = &self.structs[i];
        if s.module == self.module {
            return None;
        }
        let field = s.fields.iter().find(|f| !f.is_pub)?;
        Some(format!(
            "cannot build {} here: field '{}' is private",
            self.type_name(Type::Struct(i)),
            field.name.name
        ))
    }

    /// Why a value of `ty` can't be built here without naming its fields, as an omitted field or
    /// `var x: T;` does: a struct in it can't be built here. A field with a default is built by
    /// the default, which was checked where it's written.
    pub(super) fn hidden(&self, ty: Type) -> Option<String> {
        match ty {
            Type::Array(k) => self.hidden(self.arrays[k].elem),
            Type::Struct(i) => self.private_build(i).or_else(|| {
                self.structs[i]
                    .fields
                    .iter()
                    .filter(|f| f.default.is_none())
                    .find_map(|f| self.hidden(f.ty))
            }),
            _ => None,
        }
    }

    /// The name of a `const` field anywhere inside `ty`, including in nested structs.
    pub(super) fn const_field(&self, ty: Type) -> Option<String> {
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

    /// Checks a call of `path`, and sets `func` to the function called. `owner` is the struct type
    /// written before `::name` when it isn't a path, and `method` is set for `args[0].name(...)`.
    /// A generic function's type arguments are removed from `args` once the instantiation is
    /// picked.
    pub(super) fn call(
        &mut self,
        path: &[Ident],
        args: &mut Vec<Expr>,
        context: &mut Option<usize>,
        func: &mut Option<usize>,
        owner: &mut Option<Box<Expr>>,
        method: bool,
    ) -> Option<Type> {
        let (name, span) = (path_text(path), path_span(path));
        // Only this call is under the `!`, not those in its arguments.
        let unwrapped = mem::take(&mut self.unwrapped);
        if let Some(ctx) = self.const_ctx {
            self.error(span, format!("{ctx} cannot call functions"));
            return None;
        }
        // The function, and for one in a generic struct, the struct's type arguments.
        let last = &path[path.len() - 1];
        let (mut i, struct_args) = if method {
            // A receiver typed as the `.len()` or `.ptr()` it was written as is typed already.
            let recv_ty = match args[0].ty {
                Some(ty) => ty,
                None => self.expr(&mut args[0], None)?,
            };
            let (m, struct_args) = self.method(last, &args[0], recv_ty)?;
            (m.func, struct_args)
        } else if let Some(owner) = owner {
            let ty = self.type_arg_expr(owner)?;
            let (m, struct_args) = self.member_of(ty, owner.span, last)?;
            (m.func, struct_args)
        } else if path.len() > 1
            && let Some(ty) = self.owner_type(&path[..path.len() - 1])?
        {
            let (m, struct_args) = self.member_of(ty, path_span(&path[..path.len() - 1]), last)?;
            (m.func, struct_args)
        } else {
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
            (i, Vec::new())
        };
        // The receiver of a method call is checked already.
        let first = usize::from(method);
        // A generic function's own type arguments pick the instantiation called, with its
        // struct's. They come first, or right after `self`.
        if let Some(generic) = self.generic_funcs.get(&i) {
            let own = generic.type_params.len() - struct_args.len();
            let at = usize::from(generic.has_self());
            let count = own + generic.params.len();
            if args.len() != count {
                let count = count - first;
                let plural = if count == 1 { "" } else { "s" };
                let message = format!(
                    "'{name}' takes {count} argument{plural}, found {}",
                    args.len() - first
                );
                self.error(span, message);
                return None;
            }
            let types: Vec<Option<Type>> = args[at..at + own]
                .iter()
                .map(|a| self.type_arg_expr(a))
                .collect();
            let types = struct_args
                .into_iter()
                .map(Some)
                .chain(types)
                .collect::<Option<Vec<Type>>>()?;
            i = self.instance(i, types, span)?;
            args.drain(at..at + own);
            *context = context.map(|c| c - own);
        }
        *func = Some(i);
        let sig = self.sigs[i].clone();
        if sig.is_run {
            let message = format!("cannot call 'run' function '{name}'");
            self.error(span, message);
        }
        if method {
            let recv_ty = args[0].ty.expect("typed above");
            if !self.converts(recv_ty, sig.params[0], args[0].span) {
                self.mismatch(&args[0], recv_ty, sig.params[0]);
            }
        }
        let args = &mut args[first..];
        let split = context.map(|c| c - first);
        let params = sig.params[first..].to_vec();
        match (sig.context.map(|c| c - first), split) {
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

    /// The method `name` called on `recv`, of type `recv_ty`, which must be a pointer to a struct
    /// with that method, and a `*T` if the method modifies the struct. Also returns the struct's
    /// type arguments, for a generic one.
    pub(super) fn method(
        &mut self,
        name: &Ident,
        recv: &Expr,
        recv_ty: Type,
    ) -> Option<(Member, Vec<Type>)> {
        let (k, is_const) = match recv_ty {
            Type::Ptr(p) => (self.pointers[p].to, self.pointers[p].is_const),
            ty => (ty, false),
        };
        let Type::Struct(k) = k else {
            if !unknown(k) {
                let message = format!("cannot call '{}' on {}", name.name, self.type_name(recv_ty));
                self.error(name.span, message);
            }
            return None;
        };
        let (m, struct_args) = self.member(k, name)?;
        let shown = diag::text(self.files, recv.span);
        let message = match m.receiver {
            None => format!(
                "'{}' takes no 'self'; call it as {}::{}(...)",
                name.name,
                self.type_name(Type::Struct(k)),
                name.name
            ),
            Some(_) if !matches!(recv_ty, Type::Ptr(_)) => format!(
                "'{0}' takes a pointer; call it as (&{shown}).{0}()",
                name.name
            ),
            Some(false) if is_const => format!(
                "'{}' modifies the struct, but '{shown}' is a {}",
                name.name,
                self.type_name(recv_ty)
            ),
            Some(_) => return Some((m, struct_args)),
        };
        self.error(name.span, message);
        None
    }

    /// Function `name` of `ty`, written at `span`, which must be a struct.
    pub(super) fn member_of(
        &mut self,
        ty: Type,
        span: Span,
        name: &Ident,
    ) -> Option<(Member, Vec<Type>)> {
        let Type::Struct(k) = ty else {
            if !unknown(ty) {
                let message = format!("'{}' is not a struct", self.type_name(ty));
                self.error(span, message);
            }
            return None;
        };
        self.member(k, name)
    }

    /// Function `name` of struct `k`, which must be visible here, and the struct's type
    /// arguments if it's an instantiation of a generic struct.
    pub(super) fn member(&mut self, k: usize, name: &Ident) -> Option<(Member, Vec<Type>)> {
        let (found, struct_args) = match &self.structs[k].inst {
            Some(inst) => (
                self.generic_fns[inst.generic].get(&name.name).copied(),
                inst.args.clone(),
            ),
            None => (self.struct_fns[k].get(&name.name).copied(), Vec::new()),
        };
        let shown = self.type_name(Type::Struct(k));
        let message = match found {
            None => format!("struct '{shown}' has no function '{}'", name.name),
            Some(m) if m.module != self.module && !m.is_pub => {
                format!("function '{}' of {shown} is private", name.name)
            }
            Some(m) => return Some((m, struct_args)),
        };
        self.error(name.span, message);
        None
    }

    /// The struct type that `prefix`, the path before `::name` in a call, names, if it names
    /// one: a struct, an alias of one, or in another module, either. `Some(None)` if it names
    /// something else, which the whole path is resolved as, and `None` after an error.
    pub(super) fn owner_type(&mut self, prefix: &[Ident]) -> Option<Option<Type>> {
        let res = if prefix.len() == 1 {
            if self.locals.contains_key(&prefix[0].name) {
                return Some(None);
            }
            self.top(self.module, &prefix[0].name)
        } else {
            Some(self.lookup(self.module, prefix)?)
        };
        match res {
            Some(Res::Item(Name::Struct(k))) => Some(Some(Type::Struct(k))),
            Some(Res::Item(Name::Alias(a))) => match self.alias_type(a, path_span(prefix))? {
                ty @ Type::Struct(_) => Some(Some(ty)),
                _ => Some(None),
            },
            Some(Res::Item(Name::Generic(g))) => {
                let n = self.generic_structs[g].type_params.len();
                let plural = if n == 1 { "" } else { "s" };
                let message = format!(
                    "'{}' takes {n} type argument{plural}, found 0",
                    path_text(prefix)
                );
                self.error(path_span(prefix), message);
                None
            }
            _ => Some(None),
        }
    }

    /// Checks the arguments of one group of a call of `name`, at `span`, against its parameters'
    /// types: the data group, or with `what` set to "context ", the context group.
    pub(super) fn check_args(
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
    pub(super) fn builtin(
        &mut self,
        name: &Ident,
        args: &mut [Expr],
        shown: &mut Option<String>,
    ) -> Typed {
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
                    } else if ty.bits() == Some(128) {
                        let what = if n == 0 { "number" } else { "argument" };
                        let message =
                            format!("syscall {what} cannot be {ty}; cast it to 64 bits with 'as!'");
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
    pub(super) fn arg_count(&mut self, name: &Ident, args: &[Expr], n: usize) -> bool {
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
    pub(super) fn type_operand(&mut self, name: &Ident, e: &Expr) -> Option<Type> {
        let mut ty = self.written_type(e)?;
        self.resolve(&mut ty, e.span);
        if ty == Type::Void {
            self.error(e.span, format!("'@{}' cannot take void", name.name));
            return None;
        }
        (!unknown(ty)).then_some(ty)
    }

    /// Types `e` and folds it if constant. `hint` is the type a literal takes when
    /// nothing else decides it; the caller still checks the result type.
    pub(super) fn expr(&mut self, e: &mut Expr, hint: Option<Type>) -> Option<Type> {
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
        // Set if `e` is the `.len()` or `.ptr()` a struct defines itself.
        let mut builtin = None;
        let (ty, value) = match &mut e.kind {
            ExprKind::Int(v) => {
                let ty = hint.expect("untyped literals without a hint are rejected above");
                (ty, Some(self.int_literal(*v, ty, span)?))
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
                owner,
                method,
            } => {
                let ty = self.call(path, args, context, func, owner, *method)?;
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
            ExprKind::Unary {
                op: UnaryOp::BitNot,
                operand,
            } => self.bit_not(operand, hint, span)?,
            ExprKind::Binary {
                op,
                op_span,
                lhs,
                rhs,
                ..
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
            ExprKind::Ptr { base } => match self.ptr(base)? {
                Some(ty) => (ty, None),
                None => {
                    builtin = Some("ptr");
                    (Type::Void, None)
                }
            },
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
                    _ if self.struct_has(ty, "len") => {
                        builtin = Some("len");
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
        if let Some(name) = builtin {
            return self.struct_builtin(e, name, hint);
        }
        e.ty = Some(ty);
        e.value = value;
        Some(ty)
    }

    /// Whether `ty` is a struct, or a pointer to one, with a function called `name`.
    pub(super) fn struct_has(&self, ty: Type, name: &str) -> bool {
        let ty = match ty {
            Type::Ptr(k) => self.pointers[k].to,
            ty => ty,
        };
        let Type::Struct(k) = ty else {
            return false;
        };
        match &self.structs[k].inst {
            Some(inst) => self.generic_fns[inst.generic].contains_key(name),
            None => self.struct_fns[k].contains_key(name),
        }
    }

    /// Checks `e`, written as `base.len()` or `base.ptr()`, as the call of its struct's own
    /// function `name` that it is. `base` is typed already.
    pub(super) fn struct_builtin(
        &mut self,
        e: &mut Expr,
        name: &str,
        hint: Option<Type>,
    ) -> Option<Type> {
        let (ExprKind::Len { base } | ExprKind::Ptr { base }) =
            mem::replace(&mut e.kind, ExprKind::Bool(false))
        else {
            unreachable!("only '.len()' and '.ptr()' are rewritten")
        };
        e.kind = ExprKind::Call {
            path: vec![Ident {
                name: name.to_string(),
                span: e.span,
            }],
            args: vec![*base],
            context: None,
            func: None,
            owner: None,
            method: true,
        };
        if self
            .statement
            .is_some_and(|s| s.start == e.span.start && s.end == e.span.end)
        {
            self.statement = None;
            return self.effect(e);
        }
        self.expr(e, hint)
    }

    /// Types `e` without evaluating any global const, if it's a path from one: a global const,
    /// then fields and elements. Returns `None` if `e` isn't such a path, and `Some(None)` after
    /// an error.
    pub(super) fn global_path(&mut self, e: &mut Expr) -> Option<Option<Type>> {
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
    pub(super) fn array_type(
        &mut self,
        span: Span,
        hint: Option<Type>,
    ) -> Option<(Type, Type, u64)> {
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
    pub(super) fn element(&mut self, base: &Expr, ty: Type, index: &mut Expr) -> Option<Type> {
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
    pub(super) fn points_to_sequence(&self, ty: Type) -> bool {
        match ty {
            Type::Ptr(k) => matches!(self.pointers[k].to, Type::Array(_) | Type::Slice(_)),
            _ => false,
        }
    }

    /// Reports indexing or slicing `base`, of type `ty`, which is neither an array nor a slice.
    pub(super) fn not_sliceable(&mut self, what: &str, base: &Expr, ty: Type) {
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
    pub(super) fn slice(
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
    pub(super) fn named(&mut self, e: &mut Expr) -> Typed {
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
    pub(super) fn struct_lit(
        &mut self,
        mut ty: Type,
        ty_span: Span,
        inits: &mut [FieldInit],
    ) -> Typed {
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
        if let Some(message) = self.private_build(i) {
            self.error(ty_span, message);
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
            if field.default.is_none()
                && let Some(message) = self.hidden(field.ty)
            {
                self.error(ty_span, message);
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

    pub(super) fn global(&mut self, i: usize, span: Span) -> Typed {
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

    pub(super) fn neg(&mut self, operand: &mut Expr, hint: Option<Type>, span: Span) -> Typed {
        // A literal right after `-` may be one past the maximum, so every MIN is writable.
        if let ExprKind::Int(v) = operand.kind
            && let Some(ty) = hint
            && ty.is_signed()
        {
            let (min, _) = ty.range().expect("signed types are integers");
            // `i128::MIN` negated is itself, and is the one value past `i128::MAX` that fits.
            let neg = (v <= i128::MIN.unsigned_abs()).then(|| (v as i128).wrapping_neg());
            if let Some((low, _)) = narrow(ty)
                && neg.is_some_and(|n| n < low)
            {
                let message =
                    format!("integer literal {v} out of range for {ty}, which may be 32-bit");
                self.error(operand.span, message);
                return None;
            }
            let Some(neg) = neg.filter(|&n| n >= min) else {
                self.error(
                    operand.span,
                    format!("integer literal {v} out of range for {ty}"),
                );
                return None;
            };
            return Some((ty, Some(Value::Int(neg))));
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

    /// `~operand`. A literal operand takes its type from context.
    pub(super) fn bit_not(&mut self, operand: &mut Expr, hint: Option<Type>, span: Span) -> Typed {
        let ty = self.expr(operand, hint)?;
        if !ty.is_integer() {
            self.error(span, format!("cannot apply '~' to {}", self.type_name(ty)));
            return None;
        }
        let value = match &operand.value {
            Some(_) if self.untaken > 0 => None,
            Some(v) => {
                let v = v.int();
                let r = self.in_range(Some(wrap(!v, ty)), ty, is_wide(v, ty), span)?;
                Some(Value::Int(r))
            }
            None => None,
        };
        Some((ty, value))
    }

    /// `lhs << rhs` or `lhs >> rhs`. Unlike the other binary operators, the sides have their own
    /// types: a literal on the left takes its type from context only.
    pub(super) fn shift(
        &mut self,
        op: BinOp,
        op_span: Span,
        lhs: &mut Expr,
        rhs: &mut Expr,
        hint: Option<Type>,
    ) -> Typed {
        let Some(ty) = self.expr(lhs, hint) else {
            // Checking an untyped amount without a type would only repeat the lhs error.
            if !untyped(rhs) {
                self.expr(rhs, None);
            }
            return None;
        };
        let wide = ty.is_integer() && lhs.value.as_ref().is_some_and(|v| is_wide(v.int(), ty));
        self.shift_amount(op, op_span, ty, rhs, wide)?;
        let value = match (&lhs.value, &rhs.value) {
            (Some(l), Some(r)) if self.untaken == 0 => {
                Some(self.fold(op, l.clone(), r.clone(), ty, op_span)?)
            }
            _ => None,
        };
        Some((ty, value))
    }

    /// Types and checks `rhs`, the amount of a shift of a `ty`: any unsigned integer, and if
    /// constant, less than `ty`'s width. A literal takes the unsigned type of that width. `wide`
    /// is set if the left side is a constant that `as!` made wider than 32 bits.
    pub(super) fn shift_amount(
        &mut self,
        op: BinOp,
        op_span: Span,
        ty: Type,
        rhs: &mut Expr,
        wide: bool,
    ) -> Option<()> {
        if !ty.is_integer() {
            let rt = if untyped(rhs) {
                ty
            } else {
                self.expr(rhs, None)?
            };
            self.op_error(op, op_span, ty, rt);
            return None;
        }
        let rt = self.expr(rhs, Some(unsigned(ty)))?;
        if !rt.is_integer() {
            self.op_error(op, op_span, ty, rt);
            return None;
        }
        if rt.is_signed() {
            let message = format!("shift amount must be unsigned, found {rt}");
            self.error(rhs.span, message);
            return None;
        }
        let bits = ty.bits().expect("checked above");
        match &rhs.value {
            None => self.fault(BAD_SHIFT, op_span),
            Some(_) if self.untaken > 0 => {}
            Some(n) => {
                // Unsigned, so its bit pattern is its value.
                let n = n.int() as u128;
                let message = if n >= u128::from(bits) {
                    format!("shift by {n}, {ty} has {bits} bits")
                } else if narrow(ty).is_some() && !wide && n >= 32 {
                    format!("shift by {n}, {ty} may be 32-bit")
                } else {
                    return Some(());
                };
                self.error(rhs.span, message);
                return None;
            }
        }
        Some(())
    }

    pub(super) fn if_expr(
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

    pub(super) fn match_expr(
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
    pub(super) fn match_patterns<T>(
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
                Some((lo, hi)) => intervals.push((rank(lo, ty), rank(hi, ty), p.span)),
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
                    let shown = self.show(rank(lo, ty), ty);
                    self.error(later, format!("value {shown} is already covered"));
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
            let (min, max) = match ty.range() {
                Some((min, max)) => (rank(min, ty), rank(max as i128, ty)),
                None => (0, 1),
            };
            // The lowest value not covered yet, or `None` once the intervals reach the top.
            let mut next = Some(min);
            for &(lo, hi, _) in &intervals {
                match next {
                    Some(n) if lo <= n && hi >= n => next = hi.checked_add(1),
                    Some(n) if lo <= n => {}
                    _ => break,
                }
            }
            match next.filter(|&n| n <= max) {
                Some(n) if !has_else => {
                    let shown = self.show(rank(n, ty), ty);
                    self.error(
                        span,
                        format!("match is not exhaustive: {shown} not covered"),
                    );
                }
                None if has_else => self.warning(arms[last].span, "unreachable code"),
                _ => {}
            }
        }
        let v = rank(scrutinee.value.as_ref()?.int(), ty);
        arms.iter().position(|a| {
            a.patterns.is_empty()
                || a.patterns.iter().any(|p| {
                    let (lo, hi) = p.interval.expect("set above");
                    (rank(lo, ty)..=rank(hi, ty)).contains(&v)
                })
        })
    }

    /// Checks a pattern against the scrutinee's type and returns its interval.
    pub(super) fn pattern(&mut self, p: &mut Pattern, ty: Type) -> Option<(i128, i128)> {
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
                    ("..=", Some(rank(hi, ty)))
                } else {
                    ("..", rank(hi, ty).checked_sub(1))
                };
                match last.filter(|&last| rank(lo, ty) <= last) {
                    Some(last) => Some((lo, rank(last, ty))),
                    None => {
                        let (lo, hi) = (self.show(lo, ty), self.show(hi, ty));
                        self.error(p.span, format!("empty range {lo}{op}{hi}"));
                        None
                    }
                }
            }
        }
    }

    /// Checks a literal or global const in a pattern and returns its value.
    pub(super) fn pattern_end(&mut self, e: &mut Expr, ty: Type) -> Option<i128> {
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
    pub(super) fn branch(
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

    pub(super) fn binary(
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
        } else if op.is_shift() {
            return self.shift(op, op_span, lhs, rhs, hint);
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
    pub(super) fn operands(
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

    pub(super) fn op_error(&mut self, op: BinOp, span: Span, lt: Type, rt: Type) {
        let (l, r) = (self.type_name(lt), self.type_name(rt));
        let message = if lt == rt {
            format!("cannot apply '{op}' to {l}")
        } else {
            format!("cannot apply '{op}' to {l} and {r}")
        };
        self.error(span, message);
    }

    pub(super) fn fold(
        &mut self,
        op: BinOp,
        l: Value,
        r: Value,
        ty: Type,
        span: Span,
    ) -> Option<Value> {
        let (l, r) = match (l, r) {
            (Value::Float(l), Value::Float(r)) => return self.fold_float(op, l, r, ty, span),
            (l, r) => (l.int(), r.int()),
        };
        // A `u128` is its bit pattern, so it compares and computes as unsigned.
        let unsigned = ty == Type::U128;
        let order = if unsigned {
            (l as u128).cmp(&(r as u128))
        } else {
            l.cmp(&r)
        };
        let value = match op {
            BinOp::Div | BinOp::Rem if r == 0 => {
                self.error(span, "division by zero in constant expression");
                return None;
            }
            BinOp::Add if unsigned => (l as u128).checked_add(r as u128).map(|v| v as i128),
            BinOp::Sub if unsigned => (l as u128).checked_sub(r as u128).map(|v| v as i128),
            BinOp::Mul if unsigned => (l as u128).checked_mul(r as u128).map(|v| v as i128),
            BinOp::Div if unsigned => Some(((l as u128) / (r as u128)) as i128),
            BinOp::Rem if unsigned => Some(((l as u128) % (r as u128)) as i128),
            BinOp::Shr if unsigned => Some(((l as u128) >> r) as i128),
            BinOp::Add => l.checked_add(r),
            BinOp::Sub => l.checked_sub(r),
            BinOp::Mul => l.checked_mul(r),
            // `i128::MIN / -1` overflows i128 itself.
            BinOp::Div => l.checked_div(r),
            BinOp::Rem if r == -1 => Some(0),
            BinOp::Rem => Some(l % r),
            // Every value is sign-extended, or zero-extended if unsigned, so these keep it in
            // range. The caller checked the shift amount.
            BinOp::BitAnd => Some(l & r),
            BinOp::BitOr => Some(l | r),
            BinOp::BitXor => Some(l ^ r),
            BinOp::Shl => Some(wrap(l << r, ty)),
            BinOp::Shr => Some(l >> r),
            BinOp::Eq => return Some(Value::Int(order.is_eq().into())),
            BinOp::Ne => return Some(Value::Int(order.is_ne().into())),
            BinOp::Lt => return Some(Value::Int(order.is_lt().into())),
            BinOp::Le => return Some(Value::Int(order.is_le().into())),
            BinOp::Gt => return Some(Value::Int(order.is_gt().into())),
            BinOp::Ge => return Some(Value::Int(order.is_ge().into())),
            BinOp::And => return Some(Value::Int((l != 0 && r != 0).into())),
            BinOp::Or => return Some(Value::Int((l != 0 || r != 0).into())),
        };
        let wide = is_wide(l, ty) || is_wide(r, ty);
        Some(Value::Int(self.in_range(value, ty, wide, span)?))
    }

    /// Folds in `ty`'s own precision, so `f32` math isn't done in `f64` and rounded after.
    pub(super) fn fold_float(
        &mut self,
        op: BinOp,
        l: f64,
        r: f64,
        ty: Type,
        span: Span,
    ) -> Option<Value> {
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

    /// `value` is `None` if it overflowed i128, or for a `u128`, u128. `usize` and `isize` may be
    /// 32-bit, so a result outside their 32-bit range is an overflow unless an operand is `wide`:
    /// already outside it, which only `as!` can make.
    pub(super) fn in_range(
        &mut self,
        value: Option<i128>,
        ty: Type,
        wide: bool,
        span: Span,
    ) -> Option<i128> {
        let narrow = narrow(ty).filter(|_| !wide);
        match value {
            Some(v)
                if fits(v, ty) && narrow.is_none_or(|(low, high)| (low..=high).contains(&v)) =>
            {
                Some(v)
            }
            Some(v) if fits(v, ty) => {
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

    pub(super) fn int_literal(&mut self, v: u128, ty: Type, span: Span) -> Option<Value> {
        if ty.is_float() {
            let f = if ty == Type::F32 {
                f64::from(v as f32)
            } else {
                v as f64
            };
            // Converting back saturates, so 2^128, rounded up from near u128 max, needs its own
            // test.
            if f >= 2f64.powi(128) || f as u128 != v {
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
            && v > high as u128
        {
            let message = format!("integer literal {v} out of range for {ty}, which may be 32-bit");
            self.error(span, message);
            return None;
        }
        if v > max {
            self.error(span, format!("integer literal {v} out of range for {ty}"));
            return None;
        }
        // Below `i128::MAX` unless it's a `u128`, which keeps its bit pattern.
        Some(Value::Int(v as i128))
    }
}

pub(super) fn float_arith<T>(op: BinOp, l: T, r: T) -> T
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

/// Whether arithmetic or bitwise operator `op` applies to `ty`. Floats have no `%` and no bitwise
/// operators.
pub(super) fn arithmetic(op: BinOp, ty: Type) -> bool {
    ty.is_integer() || (ty.is_float() && op != BinOp::Rem && !op.is_bitwise())
}

/// Whether `e` is built only from number literals, or is an array literal, so its type must come
/// from context.
pub(super) fn untyped(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) => true,
        ExprKind::Unary {
            op: UnaryOp::Neg | UnaryOp::BitNot,
            operand,
        } => untyped(operand),
        // A shift's amount never gives the left side its type.
        ExprKind::Binary { op, lhs, .. } if op.is_shift() => untyped(lhs),
        ExprKind::Binary { op, lhs, rhs, .. } => {
            (op.is_arithmetic() || op.is_bitwise()) && untyped(lhs) && untyped(rhs)
        }
        ExprKind::If { then, els, .. } => untyped(then) && untyped(els),
        ExprKind::Match { arms, .. } => arms.iter().all(|a| untyped(&a.body)),
        ExprKind::ArrayLit(_) | ExprKind::ArrayFill(_) => true,
        _ => false,
    }
}

/// The largest integer literal in untyped `e`, or 0 if it has none.
pub(super) fn max_literal(e: &Expr) -> u128 {
    match &e.kind {
        ExprKind::Int(v) => *v,
        ExprKind::Unary { operand, .. } => max_literal(operand),
        ExprKind::Binary { lhs, rhs, .. } => max_literal(lhs).max(max_literal(rhs)),
        ExprKind::If { then, els, .. } => max_literal(then).max(max_literal(els)),
        ExprKind::Match { arms, .. } => {
            arms.iter().map(|a| max_literal(&a.body)).max().unwrap_or(0)
        }
        _ => 0,
    }
}

/// Whether untyped `e` contains a float literal.
pub(super) fn has_float(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Float(_) => true,
        ExprKind::Unary { operand, .. } => has_float(operand),
        ExprKind::Binary { lhs, rhs, .. } => has_float(lhs) || has_float(rhs),
        ExprKind::If { then, els, .. } => has_float(then) || has_float(els),
        ExprKind::Match { arms, .. } => arms.iter().any(|a| has_float(&a.body)),
        _ => false,
    }
}

/// Whether evaluating `e` calls a function.
pub(super) fn has_call(e: &Expr) -> bool {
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
pub(super) fn called(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Call { path, .. } => Some(path_text(path)),
        ExprKind::Try { operand }
        | ExprKind::Unwrap { operand }
        | ExprKind::Catch { operand, .. } => called(operand),
        _ => None,
    }
}
