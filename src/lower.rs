use std::collections::HashMap;

use crate::ast::{
    self, Arm, BAD_CAST, BAD_SHIFT, BinOp, CatchBody, CatchKind, ConstSlice, DIV_BY_ZERO, Expr,
    ExprKind, OUT_OF_BOUNDS, OVERFLOW, Stmt, StmtKind, Type, Value, c_name, item_c_name,
};
use crate::ir::{self, Block, BlockId, Func, Inst, Place, Program, Root, Step, Temp, Term, Trap};

pub fn lower(program: &ast::Program) -> Program {
    let run = program
        .funcs
        .iter()
        .find(|f| f.is_run)
        .expect("sema requires a run function");
    let enums = program
        .enums
        .iter()
        .map(|e| ir::Enum {
            name: c_name(e.module, &e.name.name),
            backing: e.backing,
            variants: e
                .variants
                .iter()
                .map(|v| (v.name.name.clone(), v.value))
                .collect(),
        })
        .collect();
    let structs = program
        .structs
        .iter()
        .map(|s| ir::Struct {
            name: s
                .inst
                .as_ref()
                .map_or(&s.name.name, |inst| &inst.name)
                .clone(),
            c_name: item_c_name(
                s.module,
                &s.name.name,
                s.inst.as_ref().map(|inst| inst.index),
            ),
            fields: s
                .fields
                .iter()
                .map(|f| (f.name.name.clone(), f.ty))
                .collect(),
        })
        .collect();
    let mut statics = Statics {
        globals: Vec::new(),
        strings: Vec::new(),
    };
    // Every aggregate type, for the C compiler to check its layout against.
    let aggregates = (0..program.structs.len())
        .map(Type::Struct)
        .chain((0..program.arrays.len()).map(Type::Array))
        .chain((0..program.slices.len()).map(Type::Slice));
    let layouts = aggregates
        .map(|ty| {
            let layout = ast::layout(ty, &program.enums, &program.structs, &program.arrays);
            (ty, layout.expect("sema resolves every aggregate type"))
        })
        .collect();
    Program {
        // A generic function has code only in its instantiations.
        funcs: program
            .funcs
            .iter()
            .filter(|f| f.type_params.is_empty())
            .map(|f| lower_func(program, f, &mut statics))
            .collect(),
        run: c_name(run.module, &run.name.name),
        enums,
        structs,
        pointers: program.pointers.clone(),
        arrays: program.arrays.clone(),
        slices: program.slices.clone(),
        globals: statics.globals,
        strings: statics.strings,
        errors: program.error_names.clone(),
        run_fails: run.fails.is_some(),
        run_void: run.ret == Type::Void,
        layouts,
    }
}

/// What the program keeps in static storage: global consts that need an address, and string
/// literals.
struct Statics {
    globals: Vec<ir::Global>,
    strings: Vec<Vec<u8>>,
}

impl Statics {
    /// Adds what constant `value` points into: string literals and global consts.
    fn add(&mut self, value: &Value) {
        match value {
            Value::Int(_) | Value::Float(_) | Value::Slice(ConstSlice::Empty) => {}
            Value::Struct(values) | Value::Array(values) => {
                for v in values {
                    self.add(v);
                }
            }
            Value::Fill(v, _) => self.add(v),
            Value::Slice(ConstSlice::Str(bytes)) => {
                if !self.strings.contains(bytes) {
                    self.strings.push(bytes.clone());
                }
            }
            Value::Slice(ConstSlice::Global {
                name, ty, value, ..
            }) => {
                self.global(name, *ty, value);
            }
        }
    }

    /// The global const `name`, given storage the first time it needs it.
    fn global(&mut self, name: &str, ty: Type, value: &Value) -> usize {
        if let Some(i) = self.globals.iter().position(|g| g.name == name) {
            return i;
        }
        self.add(value);
        self.globals.push(ir::Global {
            name: name.to_string(),
            ty,
            value: value.clone(),
        });
        self.globals.len() - 1
    }
}

fn lower_func(program: &ast::Program, f: &ast::Func, statics: &mut Statics) -> Func {
    let mut b = Builder {
        program,
        statics,
        ret: f.ret,
        temps: Vec::new(),
        blocks: vec![(Vec::new(), None)],
        current: Some(0),
        locals: HashMap::new(),
        loops: Vec::new(),
        fails: f.fails.is_some(),
        cover: None,
        depth: 0,
        defers: Vec::new(),
    };
    for p in &f.params {
        let t = b.temp(p.ty);
        b.locals.insert(&p.name.name, t);
    }
    b.block(&f.body);
    // Sema guarantees that only a void function can fall off the end.
    if b.current.is_some() {
        b.finish(Term::Ret(None));
    }
    Func {
        name: item_c_name(f.module, &f.name.name, f.inst),
        params: f.params.len(),
        ret: f.ret,
        fails: f.fails.is_some(),
        temps: b.temps,
        blocks: b
            .blocks
            .into_iter()
            .map(|(insts, term)| Block {
                insts,
                term: term.expect("every block ends in a terminator"),
            })
            .collect(),
    }
}

struct Builder<'a> {
    program: &'a ast::Program,
    statics: &'a mut Statics,
    /// The return type of the function being lowered.
    ret: Type,
    temps: Vec<Type>,
    blocks: Vec<(Vec<Inst>, Option<Term>)>,
    /// The block being filled, or `None` after a terminator, where code is unreachable.
    current: Option<usize>,
    /// Each local's temporary. Shadowing is banned, so the visible binding of a name is always
    /// its latest declaration in source order, and a later one may replace an earlier entry.
    locals: HashMap<&'a str, Temp>,
    loops: Vec<Loop>,
    /// Whether the function returns an error union.
    fails: bool,
    /// Where a failure goes in the reach of the innermost `try` or `catch`, if any.
    cover: Option<Cover>,
    /// How many blocks are open.
    depth: usize,
    /// The `defer`s and `errdefer`s registered in the open blocks, in order: the depth of each
    /// one's block, its code, and whether it's an `errdefer`.
    defers: Vec<(usize, &'a [Stmt], bool)>,
}

/// Where a failure goes under a `try` or `catch`: the error's code is stored in `err`, then
/// control jumps to `block`, which returns it or handles it.
#[derive(Clone, Copy)]
struct Cover {
    err: Temp,
    block: BlockId,
}

struct Loop {
    /// How many blocks are open outside the body.
    depth: usize,
    /// Where `continue` jumps: the step block, or the header if there is no step.
    cont: BlockId,
    /// Created at the first `break`, or up front if the condition can be false.
    exit: Option<BlockId>,
}

impl<'a> Builder<'a> {
    fn temp(&mut self, ty: Type) -> Temp {
        self.temps.push(ty);
        Temp(self.temps.len() - 1)
    }

    fn push(&mut self, inst: Inst) {
        let current = self.current.expect("reachable code has a block");
        self.blocks[current].0.push(inst);
    }

    fn finish(&mut self, term: Term) {
        let current = self.current.take().expect("reachable code has a block");
        self.blocks[current].1 = Some(term);
    }

    fn new_block(&mut self) -> BlockId {
        self.blocks.push((Vec::new(), None));
        BlockId(self.blocks.len() - 1)
    }

    fn switch_to(&mut self, block: BlockId) {
        self.current = Some(block.0);
    }

    /// Ends the current block with a jump to `target`, creating `target` if needed.
    fn jump_to(&mut self, target: &mut Option<BlockId>) {
        let block = match *target {
            Some(block) => block,
            None => *target.insert(self.new_block()),
        };
        self.finish(Term::Jmp(block));
    }

    fn stmts(&mut self, stmts: &'a [Stmt]) {
        for stmt in stmts {
            if self.current.is_none() {
                // Sema warned about the rest; it generates no code.
                return;
            }
            self.stmt(stmt);
        }
    }

    /// Lowers a block's statements. Falling off the end runs its `defer`s.
    fn block(&mut self, stmts: &'a [Stmt]) {
        self.depth += 1;
        self.stmts(stmts);
        self.run_defers(self.depth - 1, false);
        self.defers.retain(|d| d.0 < self.depth);
        self.depth -= 1;
    }

    /// Lowers a copy of the deferred code that runs when control leaves every block past the
    /// first `above` here, innermost first: the `defer`s, and if `error`, the `errdefer`s too.
    /// The current block is unreachable after it only if deferred code never finishes.
    fn run_defers(&mut self, above: usize, error: bool) {
        // No `try` or `catch` reaches into deferred code, and a local it declares only lives in
        // this copy.
        let cover = self.cover.take();
        let locals = self.locals.clone();
        for k in (0..self.defers.len()).rev() {
            let (depth, body, err) = self.defers[k];
            if self.current.is_none() || depth <= above {
                break;
            }
            if !err || error {
                self.block(body);
            }
        }
        self.locals = locals;
        self.cover = cover;
    }

    fn stmt(&mut self, stmt: &'a Stmt) {
        match &stmt.kind {
            StmtKind::Local {
                name,
                ty,
                undef: true,
                ..
            } => {
                // A C variable with no initializer: what `undef` is for.
                let dst = self.temp(*ty);
                self.locals.insert(&name.name, dst);
            }
            StmtKind::Local { name, ty, init, .. } => {
                let src = match init {
                    Some(e) => {
                        let t = self.expr(e);
                        self.coerce(t, *ty)
                    }
                    None => {
                        let p = self.program;
                        let value = ast::fill(*ty, &p.enums, &p.structs, &p.arrays)
                            .expect("sema requires an initializer when there is no fill");
                        self.constant(*ty, value)
                    }
                };
                let dst = self.temp(*ty);
                self.push(Inst::Copy { dst, src });
                self.locals.insert(&name.name, dst);
            }
            StmtKind::Assign {
                target,
                op,
                value,
                try_span,
            } => {
                let assign = |b: &mut Self| {
                    // Left to right: the target's address, then its old value for `op=`, then
                    // the value.
                    let dst = b.place(target);
                    let src = match op {
                        Some((op, _)) => {
                            let ty = target.ty.expect("sema types every expression");
                            let old = b.temp(ty);
                            b.push(Inst::Load {
                                dst: old,
                                src: dst.clone(),
                            });
                            let src = b.expr(value);
                            if op.is_shift() && value.value.is_none() {
                                b.shift_guard(ty, src);
                            }
                            b.binary(*op, ty, old, src)
                        }
                        None => {
                            let t = b.expr(value);
                            b.coerce(t, target.ty.expect("sema types every expression"))
                        }
                    };
                    b.push(Inst::Store { dst, src });
                };
                if try_span.is_some() {
                    self.tried(assign);
                } else {
                    assign(self);
                }
            }
            // In an error union function, an error value returns that error.
            // The value is computed into a temporary of its own before the `defer`s run, so they
            // can't change it.
            StmtKind::Return(Some(e)) if self.fails && matches!(e.ty, Some(Type::Error(_))) => {
                let t = self.expr(e);
                self.run_defers(0, true);
                if self.current.is_some() {
                    self.finish(Term::RetErr(t));
                }
            }
            StmtKind::Return(value) => {
                let t = value.as_ref().map(|e| {
                    let t = self.expr(e);
                    self.coerce(t, self.ret)
                });
                self.run_defers(0, false);
                if self.current.is_some() {
                    self.finish(Term::Ret(t));
                }
            }
            StmtKind::Defer { body, err } => self.defers.push((self.depth, body, *err)),
            StmtKind::Expr(e) => {
                self.value(e);
            }
            StmtKind::If { branches, els } => {
                let mut end = None;
                for (cond, body) in branches {
                    let c = self.expr(cond);
                    let then = self.new_block();
                    let next = self.new_block();
                    self.finish(Term::Br {
                        cond: c,
                        then,
                        els: next,
                    });
                    self.switch_to(then);
                    self.block(body);
                    if self.current.is_some() {
                        self.jump_to(&mut end);
                    }
                    self.switch_to(next);
                }
                if let Some(els) = els {
                    self.block(els);
                }
                if self.current.is_some() {
                    self.jump_to(&mut end);
                }
                self.current = end.map(|b| b.0);
            }
            StmtKind::While { cond, step, body } => {
                let header = self.new_block();
                self.finish(Term::Jmp(header));
                self.switch_to(header);
                let body_block = self.new_block();
                let mut exit = None;
                // A literal `true` has no exit edge, so code after the loop is unreachable
                // unless a `break` creates one.
                if matches!(cond.kind, ExprKind::Bool(true)) {
                    self.finish(Term::Jmp(body_block));
                } else {
                    let c = self.expr(cond);
                    let block = self.new_block();
                    exit = Some(block);
                    self.finish(Term::Br {
                        cond: c,
                        then: body_block,
                        els: block,
                    });
                }
                let cont = if step.is_empty() {
                    header
                } else {
                    self.new_block()
                };
                self.loops.push(Loop {
                    depth: self.depth,
                    cont,
                    exit,
                });
                self.switch_to(body_block);
                self.block(body);
                if self.current.is_some() {
                    self.finish(Term::Jmp(cont));
                }
                let lp = self.loops.pop().expect("pushed above");
                if !step.is_empty() {
                    self.switch_to(cont);
                    self.stmts(step);
                    self.finish(Term::Jmp(header));
                }
                self.current = lp.exit.map(|b| b.0);
            }
            StmtKind::Match { scrutinee, arms } => {
                let blocks = self.match_chain(scrutinee, arms);
                let mut end = None;
                for (arm, block) in arms.iter().zip(blocks) {
                    self.switch_to(block);
                    self.block(&arm.body);
                    if self.current.is_some() {
                        self.jump_to(&mut end);
                    }
                }
                self.current = end.map(|b| b.0);
            }
            StmtKind::Break => {
                let lp = self.loops.last().expect("sema checks break is in a loop");
                let (depth, mut exit) = (lp.depth, lp.exit);
                self.run_defers(depth, false);
                if self.current.is_some() {
                    self.jump_to(&mut exit);
                    self.loops.last_mut().expect("checked above").exit = exit;
                }
            }
            StmtKind::Continue => {
                let lp = self
                    .loops
                    .last()
                    .expect("sema checks continue is in a loop");
                let (depth, cont) = (lp.depth, lp.cont);
                self.run_defers(depth, false);
                if self.current.is_some() {
                    self.finish(Term::Jmp(cont));
                }
            }
        }
    }

    fn constant(&mut self, ty: Type, value: Value) -> Temp {
        self.statics.add(&value);
        let dst = self.temp(ty);
        self.push(Inst::Const { dst, value });
        dst
    }

    fn usize(&mut self, v: u64) -> Temp {
        self.constant(Type::Usize, Value::Int(v.into()))
    }

    /// `t` as a `want`, which it converts to implicitly: the same type, or `*T` or `[T]` gaining
    /// `const`.
    fn coerce(&mut self, t: Temp, want: Type) -> Temp {
        if self.temps[t.0] == want {
            return t;
        }
        let dst = self.temp(want);
        self.push(Inst::Cast { dst, src: t });
        dst
    }

    /// A call. If the function returns an error union, a failure traps if `unwrap`, and goes to
    /// the innermost `try` or `catch` if not.
    fn call(&mut self, e: &'a Expr, unwrap: bool) -> Option<Temp> {
        let ExprKind::Call { args, func, .. } = &e.kind else {
            unreachable!("not a call")
        };
        let callee = &self.program.funcs[func.expect("sema resolves every call")];
        // The type arguments of a generic function's call come first, and have no value.
        let args = args[args.len() - callee.params.len()..]
            .iter()
            .zip(&callee.params)
            .map(|(a, p)| {
                let t = self.expr(a);
                self.coerce(t, p.ty)
            })
            .collect();
        let ty = e.ty.expect("sema types every call");
        let dst = (ty != Type::Void).then(|| self.temp(ty));
        let err = callee.fails.is_some().then(|| self.temp(Type::Error(0)));
        self.push(Inst::Call {
            dst,
            func: item_c_name(callee.module, &callee.name.name, callee.inst),
            args,
            err,
        });
        if let Some(err) = err {
            let zero = self.constant(Type::Error(0), Value::Int(0));
            let ok = self.compare(ir::BinOp::Eq, err, zero);
            if unwrap {
                self.trap_unless(ok, Trap::Unwrap { err });
            } else {
                self.fail_unless(ok, err);
            }
        }
        dst
    }

    /// Lowers `f` under a `try`: a failure in its reach returns the error from the function.
    fn tried<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let err = self.temp(Type::Error(0));
        let block = self.new_block();
        let saved = self.cover.replace(Cover { err, block });
        let r = f(self);
        self.cover = saved;
        let current = self.current;
        self.switch_to(block);
        self.run_defers(0, true);
        if self.current.is_some() {
            self.finish(Term::RetErr(err));
        }
        self.current = current;
        r
    }

    /// Lowers `f`, statements inside an expression, which no `try` or `catch` reaches into.
    fn uncovered(&mut self, f: impl FnOnce(&mut Self)) {
        let saved = self.cover.take();
        f(self);
        self.cover = saved;
    }

    /// Ends the current block with a branch to the innermost `try` or `catch` unless `ok`, with
    /// the error code in `err`, and continues after it.
    fn fail_unless(&mut self, ok: Temp, err: Temp) {
        let cover = self.cover.expect("sema checks that a failure is covered");
        let checked = self.new_block();
        let failed = self.new_block();
        self.finish(Term::Br {
            cond: ok,
            then: checked,
            els: failed,
        });
        self.switch_to(failed);
        self.push(Inst::Copy {
            dst: cover.err,
            src: err,
        });
        self.finish(Term::Jmp(cover.block));
        self.switch_to(checked);
    }

    /// Continues only if `ok`. Otherwise traps with `trap`, or under a `try` or `catch`, fails
    /// with `Fault` error `fault`.
    fn guard(&mut self, ok: Temp, trap: Trap, fault: u16) {
        if self.cover.is_none() {
            self.trap_unless(ok, trap);
            return;
        }
        let err = self.constant(Type::Error(0), Value::Int(fault.into()));
        self.fail_unless(ok, err);
    }

    /// Continues only if `amount` is below the width of `ty`, the type it shifts. Otherwise
    /// traps, or under a `try` or `catch`, fails with `Fault::BadShift`.
    fn shift_guard(&mut self, ty: Type, amount: Temp) {
        let bits = ty.bits().expect("only integers shift");
        let width = self.constant(self.temps[amount.0], Value::Int(bits.into()));
        let ok = self.compare(ir::BinOp::Lt, amount, width);
        self.guard(ok, Trap::BadShift { amount, ty }, BAD_SHIFT);
    }

    /// Under a `try` or `catch`, fails with `Fault::Overflow` if `lhs op rhs` overflows.
    fn overflow_check(&mut self, op: ir::BinOp, lhs: Temp, rhs: Temp) {
        if self.cover.is_none() {
            return;
        }
        let overflows = self.temp(Type::Bool);
        self.push(Inst::Overflows {
            op,
            dst: overflows,
            lhs,
            rhs,
        });
        let ok = self.temp(Type::Bool);
        self.push(Inst::Unary {
            op: ast::UnaryOp::Not,
            dst: ok,
            src: overflows,
        });
        let err = self.constant(Type::Error(0), Value::Int(OVERFLOW.into()));
        self.fail_unless(ok, err);
    }

    /// Lowers `e`, which may be a statement whose result is void.
    fn value(&mut self, e: &'a Expr) -> Option<Temp> {
        match &e.kind {
            ExprKind::Call { .. } => self.call(e, false),
            ExprKind::Builtin { .. } => self.builtin(e),
            ExprKind::Unwrap { operand } => self.call(operand, true),
            ExprKind::Try { operand } => self.tried(|b| b.value(operand)),
            ExprKind::Catch {
                operand, handler, ..
            } => self.catch(e, operand, handler),
            _ => Some(self.expr(e)),
        }
    }

    /// `operand catch handler`, which is `e`. Each failure in the operand's reach goes to the
    /// handler, which makes the result, or leaves.
    fn catch(&mut self, e: &'a Expr, operand: &'a Expr, handler: &'a CatchKind) -> Option<Temp> {
        let ty = e.ty.expect("sema types every expression");
        let result = (ty != Type::Void).then(|| self.temp(ty));
        let err = self.temp(Type::Error(0));
        let block = self.new_block();
        let saved = self.cover.replace(Cover { err, block });
        let t = self.value(operand);
        self.cover = saved;
        let mut end = None;
        self.set_result(result, t, &mut end);
        self.switch_to(block);
        match handler {
            CatchKind::Value(v) => {
                let t = self.value(v);
                self.set_result(result, t, &mut end);
            }
            CatchKind::Leave(s) => self.uncovered(|b| b.stmt(s)),
            CatchKind::Arms(arms) => {
                let blocks = self.chain(err, arms);
                for (arm, block) in arms.iter().zip(blocks) {
                    self.switch_to(block);
                    match &arm.body {
                        CatchBody::Expr(v) => {
                            let t = self.value(v);
                            self.set_result(result, t, &mut end);
                        }
                        CatchBody::Leave(s) => self.uncovered(|b| b.stmt(s)),
                        CatchBody::Block(body, _) => {
                            self.uncovered(|b| b.block(body));
                            if self.current.is_some() {
                                self.jump_to(&mut end);
                            }
                        }
                    }
                }
            }
            CatchKind::Named { name, body, .. } => {
                self.locals.insert(&name.name, err);
                self.uncovered(|b| b.block(body));
                if self.current.is_some() {
                    self.jump_to(&mut end);
                }
            }
        }
        self.current = end.map(|b| b.0);
        result
    }

    /// Stores `t`, if there is a result, in `result`, and jumps to `end`.
    fn set_result(&mut self, result: Option<Temp>, t: Option<Temp>, end: &mut Option<BlockId>) {
        if let (Some(result), Some(t)) = (result, t) {
            let t = self.coerce(t, self.temps[result.0]);
            self.push(Inst::Copy {
                dst: result,
                src: t,
            });
        }
        self.jump_to(end);
    }

    /// Returns the result of builtin call `e`, if it has one and isn't a constant.
    fn builtin(&mut self, e: &'a Expr) -> Option<Temp> {
        let ExprKind::Builtin { name, args, shown } = &e.kind else {
            unreachable!("not a builtin")
        };
        let ty = e.ty.expect("sema types every builtin call");
        match name.name.as_str() {
            "debug" => {
                let src = self.expr(&args[0]);
                self.push(Inst::Debug { src });
                None
            }
            "syscall_x86_64" => {
                let args = args.iter().map(|a| self.expr(a)).collect();
                let dst = self.temp(Type::Isize);
                self.push(Inst::Syscall { dst, args });
                Some(dst)
            }
            // Constants, which a statement doesn't need to evaluate.
            "sizeof" | "alignof" => None,
            "slice_from" => {
                let ptr = self.expr(&args[0]);
                let len = self.expr(&args[1]);
                let dst = self.temp(ty);
                self.push(Inst::SliceFrom { dst, ptr, len });
                Some(dst)
            }
            "as_bytes" => {
                let src = self.expr(&args[0]);
                let Type::Slice(k) = self.temps[src.0] else {
                    unreachable!("sema requires a slice")
                };
                let size = self.layout(self.program.slices[k].elem).size;
                let count = self.temp(Type::Usize);
                self.push(Inst::Len { dst: count, src });
                let size = self.usize(size);
                // The bytes are in memory, so their number fits in a `usize`.
                let len = self.temp(Type::Usize);
                self.push(Inst::Binary {
                    op: ir::BinOp::Mul,
                    dst: len,
                    lhs: count,
                    rhs: size,
                });
                let dst = self.temp(ty);
                self.push(Inst::Reslice { dst, src, len });
                Some(dst)
            }
            "bytes_as" => {
                let src = self.expr(&args[1]);
                let Type::Slice(k) = ty else {
                    unreachable!("sema types it as a slice")
                };
                let layout = self.layout(self.program.slices[k].elem);
                let name = shown.clone().expect("sema names the type");
                let len = self.temp(Type::Usize);
                self.push(Inst::Len { dst: len, src });
                let size = self.usize(layout.size);
                let zero = self.usize(0);
                // Divisors are nonzero constants, so no check is needed.
                let rem = self.temp(Type::Usize);
                self.push(Inst::Binary {
                    op: ir::BinOp::Rem,
                    dst: rem,
                    lhs: len,
                    rhs: size,
                });
                let ok = self.compare(ir::BinOp::Eq, rem, zero);
                let trap = Trap::BadSize {
                    len,
                    size: layout.size,
                    name: name.clone(),
                };
                self.guard(ok, trap, BAD_CAST);
                // An empty slice is never misaligned.
                let empty = self.compare(ir::BinOp::Eq, len, zero);
                let check = self.new_block();
                let done = self.new_block();
                self.finish(Term::Br {
                    cond: empty,
                    then: done,
                    els: check,
                });
                self.switch_to(check);
                let addr = self.temp(Type::Usize);
                self.push(Inst::Address { dst: addr, src });
                let align = self.usize(layout.align);
                let off = self.temp(Type::Usize);
                self.push(Inst::Binary {
                    op: ir::BinOp::Rem,
                    dst: off,
                    lhs: addr,
                    rhs: align,
                });
                let ok = self.compare(ir::BinOp::Eq, off, zero);
                let trap = Trap::Misaligned {
                    addr,
                    align: layout.align,
                    name,
                };
                self.guard(ok, trap, BAD_CAST);
                self.finish(Term::Jmp(done));
                self.switch_to(done);
                let count = self.temp(Type::Usize);
                self.push(Inst::Binary {
                    op: ir::BinOp::Div,
                    dst: count,
                    lhs: len,
                    rhs: size,
                });
                let dst = self.temp(ty);
                self.push(Inst::Reslice {
                    dst,
                    src,
                    len: count,
                });
                Some(dst)
            }
            _ => unreachable!("sema rejects unknown builtins"),
        }
    }

    /// The layout of `ty`, which sema has checked.
    fn layout(&self, ty: Type) -> ast::Layout {
        let p = self.program;
        ast::layout(ty, &p.enums, &p.structs, &p.arrays).expect("sema checks every layout")
    }

    fn expr(&mut self, e: &'a Expr) -> Temp {
        let ty = e.ty.expect("sema types every expression");
        if let Some(value) = &e.value {
            return self.constant(ty, value.clone());
        }
        match &e.kind {
            ExprKind::Path(_) | ExprKind::Global(_) => {
                unreachable!("paths and global consts are constant")
            }
            ExprKind::Type(_) => unreachable!("sema rejects a type as a value"),
            ExprKind::StructLit { fields, .. } => {
                let Type::Struct(i) = ty else {
                    unreachable!("sema types a literal as its struct")
                };
                let dst = self.temp(ty);
                self.push(Inst::Zero { dst });
                let decl = &self.program.structs[i];
                for (k, field) in decl.fields.iter().enumerate() {
                    if fields.iter().any(|f| f.index == Some(k)) {
                        continue;
                    }
                    let fill = field
                        .fill
                        .clone()
                        .expect("sema requires fields without a fill");
                    let src = self.constant(field.ty, fill);
                    self.push(Inst::Store {
                        dst: Place {
                            root: Root::Temp(dst),
                            path: vec![Step::Field(k)],
                        },
                        src,
                    });
                }
                // In the order written, which is the evaluation order.
                for f in fields {
                    let k = f.index.expect("sema sets every field index");
                    let src = self.expr(&f.value);
                    let src = self.coerce(src, decl.fields[k].ty);
                    self.push(Inst::Store {
                        dst: Place {
                            root: Root::Temp(dst),
                            path: vec![Step::Field(k)],
                        },
                        src,
                    });
                }
                dst
            }
            // `a.b.c`, `*p.x` and `a[i].x` load once, through the whole path.
            ExprKind::Field { .. } | ExprKind::Deref { .. } | ExprKind::Index { .. } => {
                let src = self.place(e);
                let dst = self.temp(ty);
                self.push(Inst::Load { dst, src });
                dst
            }
            ExprKind::Addr { operand } => {
                let src = self.place(operand);
                let dst = self.temp(ty);
                self.push(Inst::Addr { dst, src });
                dst
            }
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Char(_)
            | ExprKind::Str(_)
            | ExprKind::Bool(_) => {
                unreachable!("literals are constant")
            }
            // A copy, so a write through a pointer later in the expression doesn't change what
            // was read.
            ExprKind::Name(name) => {
                let src = self.locals[name.as_str()];
                let dst = self.temp(ty);
                self.push(Inst::Copy { dst, src });
                dst
            }
            ExprKind::Call { .. }
            | ExprKind::Builtin { .. }
            | ExprKind::Try { .. }
            | ExprKind::Catch { .. }
            | ExprKind::Unwrap { .. } => self.value(e).expect("sema rejects void values"),
            ExprKind::Unary { op, operand } => {
                let src = self.expr(operand);
                if matches!(op, ast::UnaryOp::Neg) && ty.is_signed() {
                    let zero = self.constant(ty, Value::Int(0));
                    self.overflow_check(ir::BinOp::Sub, zero, src);
                }
                let dst = self.temp(ty);
                self.push(Inst::Unary { op: *op, dst, src });
                dst
            }
            ExprKind::Binary {
                op: op @ (BinOp::And | BinOp::Or),
                lhs,
                rhs,
                ..
            } => {
                let result = self.temp(Type::Bool);
                let l = self.expr(lhs);
                self.push(Inst::Copy {
                    dst: result,
                    src: l,
                });
                let rhs_block = self.new_block();
                let end = self.new_block();
                let (then, els) = if *op == BinOp::And {
                    (rhs_block, end)
                } else {
                    (end, rhs_block)
                };
                self.finish(Term::Br { cond: l, then, els });
                self.switch_to(rhs_block);
                let r = self.expr(rhs);
                self.push(Inst::Copy {
                    dst: result,
                    src: r,
                });
                self.finish(Term::Jmp(end));
                self.switch_to(end);
                result
            }
            ExprKind::If { cond, then, els } => {
                let result = self.temp(ty);
                let c = self.expr(cond);
                let then_block = self.new_block();
                let els_block = self.new_block();
                let end = self.new_block();
                self.finish(Term::Br {
                    cond: c,
                    then: then_block,
                    els: els_block,
                });
                for (block, e) in [(then_block, then), (els_block, els)] {
                    self.switch_to(block);
                    let src = self.expr(e);
                    let src = self.coerce(src, ty);
                    self.push(Inst::Copy { dst: result, src });
                    self.finish(Term::Jmp(end));
                }
                self.switch_to(end);
                result
            }
            ExprKind::Match { scrutinee, arms } => {
                let result = self.temp(ty);
                let blocks = self.match_chain(scrutinee, arms);
                let end = self.new_block();
                for (arm, block) in arms.iter().zip(blocks) {
                    self.switch_to(block);
                    let src = self.expr(&arm.body);
                    let src = self.coerce(src, ty);
                    self.push(Inst::Copy { dst: result, src });
                    self.finish(Term::Jmp(end));
                }
                self.switch_to(end);
                result
            }
            ExprKind::ArrayLit(elems) => {
                let Type::Array(k) = ty else {
                    unreachable!("sema types an array literal as an array")
                };
                let elem = self.program.arrays[k].elem;
                let dst = self.temp(ty);
                for (i, e) in elems.iter().enumerate() {
                    let src = self.expr(e);
                    let src = self.coerce(src, elem);
                    let index = self.usize(i as u64);
                    self.push(Inst::Store {
                        dst: Place {
                            root: Root::Temp(dst),
                            path: vec![Step::Index(index)],
                        },
                        src,
                    });
                }
                dst
            }
            ExprKind::ArrayFill(value) => {
                let Type::Array(k) = ty else {
                    unreachable!("sema types an array literal as an array")
                };
                let src = self.expr(value);
                let src = self.coerce(src, self.program.arrays[k].elem);
                let dst = self.temp(ty);
                self.push(Inst::Fill { dst, src });
                dst
            }
            ExprKind::Slice {
                base,
                lo,
                hi,
                inclusive,
            } => {
                // Left to right: the base, then `lo`, then `hi`.
                let (src, len) = self.sliced(base);
                let lo = match lo {
                    Some(lo) => self.expr(lo),
                    None => self.usize(0),
                };
                let hi = match hi {
                    Some(hi) => self.expr(hi),
                    None => len,
                };
                let trap = Trap::Slice {
                    lo,
                    hi,
                    len,
                    inclusive: *inclusive,
                };
                let ok = self.compare(ir::BinOp::Le, lo, hi);
                self.guard(ok, trap.clone(), OUT_OF_BOUNDS);
                let fits = if *inclusive {
                    ir::BinOp::Lt
                } else {
                    ir::BinOp::Le
                };
                let ok = self.compare(fits, hi, len);
                self.guard(ok, trap, OUT_OF_BOUNDS);
                let hi = if *inclusive {
                    // `hi` is below the length, so this can't overflow.
                    let one = self.usize(1);
                    self.binary(BinOp::Add, Type::Usize, hi, one)
                } else {
                    hi
                };
                let dst = self.temp(ty);
                self.push(Inst::Slice { dst, src, lo, hi });
                dst
            }
            ExprKind::Len { base } => {
                let src = self.expr(base);
                if let Type::Array(k) = self.temps[src.0] {
                    // A base with a call, run only for what the call does.
                    return self.usize(self.program.arrays[k].len);
                }
                let dst = self.temp(ty);
                self.push(Inst::Len { dst, src });
                dst
            }
            ExprKind::Ptr { base } => {
                let src = match base.ty {
                    Some(Type::Array(_)) => self.place(base),
                    _ => Place {
                        root: Root::Temp(self.expr(base)),
                        path: Vec::new(),
                    },
                };
                let dst = self.temp(ty);
                self.push(Inst::Ptr { dst, src });
                dst
            }
            ExprKind::Cast { operand, .. } => {
                let src = self.expr(operand);
                if operand.ty == Some(ty) {
                    return src;
                }
                let dst = self.temp(ty);
                self.push(Inst::Cast { dst, src });
                dst
            }
            ExprKind::Binary { op, lhs, rhs, .. } => {
                let l = self.expr(lhs);
                let r = self.expr(rhs);
                // A constant amount was checked at compile time.
                if op.is_shift() && rhs.value.is_none() {
                    self.shift_guard(ty, r);
                }
                self.binary(*op, ty, l, r)
            }
        }
    }

    /// Evaluates what place `e` needs: the pointer for a dereference, or the value for a field of
    /// something that isn't a place, like a call result. Every local is a C variable, so it has
    /// an address.
    fn place(&mut self, e: &'a Expr) -> Place {
        let root = match &e.kind {
            ExprKind::Name(name) => Root::Temp(self.locals[name.as_str()]),
            ExprKind::Global(i) => {
                let ty = e.ty.expect("sema types every expression");
                let value = e.value.as_ref().expect("sema folds every global const");
                let name = &self.program.global_names[*i];
                Root::Global(self.statics.global(name, ty, value))
            }
            ExprKind::Field { base, index, .. } => {
                let mut place = self.place(base);
                let k = index.expect("sema sets every field index");
                place.path.push(Step::Field(k));
                return place;
            }
            ExprKind::Index { base, index } => {
                let (mut place, len) = self.sliced(base);
                let i = self.expr(index);
                let ok = self.compare(ir::BinOp::Lt, i, len);
                self.guard(ok, Trap::Index { index: i, len }, OUT_OF_BOUNDS);
                return match place.root {
                    Root::Temp(slice) if base.ty.is_some_and(|t| matches!(t, Type::Slice(_))) => {
                        Place {
                            root: Root::Elem { slice, index: i },
                            path: Vec::new(),
                        }
                    }
                    _ => {
                        place.path.push(Step::Index(i));
                        place
                    }
                };
            }
            ExprKind::Deref { operand } => Root::Deref(self.expr(operand)),
            _ => Root::Temp(self.expr(e)),
        };
        Place {
            root,
            path: Vec::new(),
        }
    }

    /// Evaluates what indexing or slicing `base` needs: the place of an array, or a slice's
    /// value in a temporary as a place. Returns it with the length.
    fn sliced(&mut self, base: &'a Expr) -> (Place, Temp) {
        match base.ty.expect("sema types every expression") {
            Type::Array(k) => {
                let place = self.place(base);
                (place, self.usize(self.program.arrays[k].len))
            }
            // A slice.
            _ => {
                let src = self.expr(base);
                let len = self.temp(Type::Usize);
                self.push(Inst::Len { dst: len, src });
                let place = Place {
                    root: Root::Temp(src),
                    path: Vec::new(),
                };
                (place, len)
            }
        }
    }

    /// Ends the current block with a branch to a trap unless `ok`, and continues after it.
    fn trap_unless(&mut self, ok: Temp, trap: Trap) {
        let checked = self.new_block();
        let trap_block = self.new_block();
        self.finish(Term::Br {
            cond: ok,
            then: checked,
            els: trap_block,
        });
        self.switch_to(trap_block);
        self.finish(Term::Trap(trap));
        self.switch_to(checked);
    }

    /// Evaluates the scrutinee once, then tests the patterns in source order. Ends the current
    /// block and returns a new block for each arm, which the caller fills.
    fn match_chain<T>(&mut self, scrutinee: &'a Expr, arms: &[Arm<T>]) -> Vec<BlockId> {
        let t = self.expr(scrutinee);
        self.chain(t, arms)
    }

    /// Tests the value in `t` against the arms' patterns in source order. Ends the current block
    /// and returns a new block for each arm, which the caller fills.
    fn chain<T>(&mut self, t: Temp, arms: &[Arm<T>]) -> Vec<BlockId> {
        let ty = self.temps[t.0];
        let blocks: Vec<BlockId> = arms.iter().map(|_| self.new_block()).collect();
        let (last, tested) = blocks
            .split_last()
            .expect("sema rejects a match with no arms");
        // The patterns are exhaustive and tested in order, so the last arm, `else` or not, runs
        // exactly when no earlier one matched. It needs no test.
        for (arm, &block) in arms.iter().zip(tested) {
            for p in &arm.patterns {
                // A pattern on errors may name several.
                for &code in &p.errors {
                    let next = self.new_block();
                    let value = self.constant(ty, Value::Int(code.into()));
                    let eq = self.compare(ir::BinOp::Eq, t, value);
                    self.finish(Term::Br {
                        cond: eq,
                        then: block,
                        els: next,
                    });
                    self.switch_to(next);
                }
                if !p.errors.is_empty() {
                    continue;
                }
                let (lo, hi) = p.interval.expect("sema sets every pattern's interval");
                let next = self.new_block();
                if lo == hi {
                    let value = self.constant(ty, Value::Int(lo));
                    let eq = self.compare(ir::BinOp::Eq, t, value);
                    self.finish(Term::Br {
                        cond: eq,
                        then: block,
                        els: next,
                    });
                } else {
                    let low = self.constant(ty, Value::Int(lo));
                    let above = self.compare(ir::BinOp::Le, low, t);
                    let check_high = self.new_block();
                    self.finish(Term::Br {
                        cond: above,
                        then: check_high,
                        els: next,
                    });
                    self.switch_to(check_high);
                    let high = self.constant(ty, Value::Int(hi));
                    let below = self.compare(ir::BinOp::Le, t, high);
                    self.finish(Term::Br {
                        cond: below,
                        then: block,
                        els: next,
                    });
                }
                self.switch_to(next);
            }
        }
        self.finish(Term::Jmp(*last));
        blocks
    }

    fn compare(&mut self, op: ir::BinOp, lhs: Temp, rhs: Temp) -> Temp {
        let dst = self.temp(Type::Bool);
        self.push(Inst::Binary { op, dst, lhs, rhs });
        dst
    }

    /// `ty` is the result type. Integer division and `%` trap on a zero divisor. Under a `try`
    /// or `catch`, those fail instead, and so do integer overflow in `+ - *` and `MIN / -1`.
    fn binary(&mut self, op: BinOp, ty: Type, l: Temp, r: Temp) -> Temp {
        if matches!(op, BinOp::Div | BinOp::Rem) && ty.is_integer() {
            let zero = self.constant(ty, Value::Int(0));
            let ok = self.compare(ir::BinOp::Ne, r, zero);
            self.guard(ok, Trap::DivZero, DIV_BY_ZERO);
        }
        if ty.is_integer() && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul)
            || ty.is_signed() && op == BinOp::Div
        {
            self.overflow_check(ir_op(op), l, r);
        }
        let dst = self.temp(ty);
        self.push(Inst::Binary {
            op: ir_op(op),
            dst,
            lhs: l,
            rhs: r,
        });
        dst
    }
}

fn ir_op(op: BinOp) -> ir::BinOp {
    match op {
        BinOp::Add => ir::BinOp::Add,
        BinOp::Sub => ir::BinOp::Sub,
        BinOp::Mul => ir::BinOp::Mul,
        BinOp::Div => ir::BinOp::Div,
        BinOp::Rem => ir::BinOp::Rem,
        BinOp::Eq => ir::BinOp::Eq,
        BinOp::Ne => ir::BinOp::Ne,
        BinOp::Lt => ir::BinOp::Lt,
        BinOp::Le => ir::BinOp::Le,
        BinOp::Gt => ir::BinOp::Gt,
        BinOp::Ge => ir::BinOp::Ge,
        BinOp::BitAnd => ir::BinOp::And,
        BinOp::BitOr => ir::BinOp::Or,
        BinOp::BitXor => ir::BinOp::Xor,
        BinOp::Shl => ir::BinOp::Shl,
        BinOp::Shr => ir::BinOp::Shr,
        BinOp::And | BinOp::Or => unreachable!("lowered as branches"),
    }
}
