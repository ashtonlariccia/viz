use std::collections::hash_map::Entry;

use super::types::{is_unsigned, literal_len, narrow, unknown};
use super::*;

impl Sema<'_> {
    pub(super) fn declare_items(&mut self, program: &mut Program) {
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
            // A struct's functions are reached through the struct, not the module.
            if f.owner.is_none() {
                items.push((f.name.clone(), Name::Func(i), f.module, f.is_pub));
            }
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
        self.declare_members(program);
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

    /// Adds each function declared in a struct body to its struct's table. A function may not
    /// share its name with a field or another function of the struct.
    pub(super) fn declare_members(&mut self, program: &Program) {
        self.struct_fns = vec![HashMap::new(); self.structs.len()];
        self.generic_fns = vec![HashMap::new(); self.generic_structs.len()];
        for (i, f) in program.funcs.iter().enumerate() {
            let Some(owner) = &f.owner else {
                continue;
            };
            let receiver = f.has_self().then(|| match f.params[0].ty {
                Type::Ptr(k) => self.pointers[k].is_const,
                _ => unreachable!("'self' is a pointer"),
            });
            // The struct is declared in the same file, so its name is bound there.
            let (fields, table) = match self.tops[f.module].get(&owner.name.name).map(|b| b.res) {
                Some(Res::Item(Name::Struct(k))) => {
                    (&self.structs[k].fields, &mut self.struct_fns[k])
                }
                Some(Res::Item(Name::Generic(g))) => {
                    (&self.generic_structs[g].fields, &mut self.generic_fns[g])
                }
                // Another item took the struct's name, which was reported.
                _ => continue,
            };
            let name = &f.name.name;
            let message = if fields.iter().any(|field| field.name.name == *name) {
                format!(
                    "'{name}' is both a field and a function of '{}'",
                    owner.name.name
                )
            } else if table.contains_key(name) {
                format!(
                    "function '{name}' is already defined in '{}'",
                    owner.name.name
                )
            } else {
                let member = Member {
                    func: i,
                    is_pub: f.is_pub,
                    module: f.module,
                    receiver,
                };
                table.insert(name.clone(), member);
                continue;
            };
            self.error(f.name.span, message);
        }
    }

    /// Whether `f` can be reached from another file: it's `pub`, and if it's in a struct, so is
    /// the struct.
    pub(super) fn exported(&self, f: &Func) -> bool {
        let Some(owner) = &f.owner else {
            return f.is_pub;
        };
        f.is_pub
            && match self.tops[f.module].get(&owner.name.name).map(|b| b.res) {
                Some(Res::Item(Name::Struct(k))) => self.structs[k].is_pub,
                Some(Res::Item(Name::Generic(g))) => self.generic_structs[g].is_pub,
                _ => false,
            }
    }

    /// Resolves the types in function `f`'s signature.
    pub(super) fn signature(&mut self, f: &mut Func) -> Sig {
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

    /// Binds the name of an import in its module's scope.
    pub(super) fn import(&mut self, import: ast::Import) {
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
    pub(super) fn alias_naming(&mut self, item: Name, alias: &Ident) {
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
    pub(super) fn public_types(&mut self, program: &Program) {
        let mut found = Vec::new();
        // A generic's types are checked in each instantiation, except that an instantiation's
        // type arguments come from where it's used, so they may be private there.
        for f in program
            .funcs
            .iter()
            .filter(|f| self.exported(f) && f.type_params.is_empty())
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
            for field in s.fields.iter().filter(|f| f.is_pub) {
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
    pub(super) fn private_type(&self, ty: Type) -> Option<String> {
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
    pub(super) fn top(&mut self, module: usize, name: &str) -> Option<Res> {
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
    pub(super) fn lookup(&mut self, module: usize, path: &[Ident]) -> Option<Res> {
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
    pub(super) fn enter(&mut self, module: usize) -> Outside {
        let locals = (module != self.module)
            .then(|| (mem::take(&mut self.locals), mem::take(&mut self.unassigned)));
        Outside {
            module: mem::replace(&mut self.module, module),
            locals,
        }
    }

    pub(super) fn leave(&mut self, outside: Outside) {
        self.module = outside.module;
        if let Some((locals, unassigned)) = outside.locals {
            self.locals = locals;
            self.unassigned = unassigned;
        }
    }

    /// Resolves global const `i`'s type and checks it, once.
    pub(super) fn global_type(&mut self, i: usize) {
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

    /// Checks an enum's own rules, once. Its values are computed on first use, by `enum_values`.
    pub(super) fn declare_enum(&mut self, i: usize) {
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
                "enum backing type must be an unsigned integer up to 64 bits, found {}",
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
    pub(super) fn declare_struct(&mut self, i: usize) {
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
    pub(super) fn type_naming(&mut self, what: &str, name: &Ident) {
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
    pub(super) fn containment(&mut self) {
        let mut state = vec![Eval::Unchecked; self.structs.len()];
        for i in 0..self.structs.len() {
            self.visit(i, &mut state, &mut Vec::new());
        }
    }

    /// Depth-first search over by-value struct fields, through arrays. `InProgress` structs are
    /// on `stack`. A field that closes a cycle is reported and turned back into an unresolved
    /// name, so every later walk over fields terminates.
    pub(super) fn visit(&mut self, i: usize, state: &mut [Eval], stack: &mut Vec<usize>) {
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
    pub(super) fn struct_label(&self, i: usize) -> &str {
        match &self.structs[i].inst {
            Some(inst) => &inst.name,
            None => &self.structs[i].name.name,
        }
    }

    /// Computes enum `i`'s variant values and default on first use. A use while they are being
    /// computed is a cycle, reported at `span`.
    pub(super) fn enum_values(&mut self, i: usize, span: Span) -> bool {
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
            let (_, max) = backing.range().expect("unsigned types are integers");
            // A backing type is at most 64 bits.
            let mut max = max as i128;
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
    pub(super) fn struct_fills(&mut self, i: usize, span: Span) -> bool {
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
    pub(super) fn zero(&mut self, ty: Type, span: Span) -> Option<Value> {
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

    pub(super) fn fill(&self, ty: Type) -> Option<Value> {
        ast::fill(ty, &self.enums, &self.structs, &self.arrays)
    }

    pub(super) fn reserved(&mut self, name: &Ident) -> bool {
        let reserved = name.name == "_";
        if reserved {
            self.error(name.span, "'_' is reserved and cannot be used as a name");
        }
        reserved
    }

    pub(super) fn check_global(&mut self, i: usize) {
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
}

pub(super) fn is_all_caps(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// `a::b::c`.
pub(super) fn path_text(path: &[Ident]) -> String {
    let names: Vec<&str> = path.iter().map(|i| i.name.as_str()).collect();
    names.join("::")
}

/// The span from the first name of `path` to its last.
pub(super) fn path_span(path: &[Ident]) -> Span {
    Span {
        start: path[0].span.start,
        end: path[path.len() - 1].span.end,
    }
}
