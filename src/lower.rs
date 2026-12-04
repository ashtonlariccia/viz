use std::collections::HashMap;

use crate::ast::{self, Arm, BinOp, Expr, ExprKind, Ident, Stmt, StmtKind, Type, Value};
use crate::ir::{self, Block, BlockId, Func, Inst, Place, Program, Root, Temp, Term};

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
            name: e.name.name.clone(),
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
            name: s.name.name.clone(),
            fields: s
                .fields
                .iter()
                .map(|f| (f.name.name.clone(), f.ty))
                .collect(),
        })
        .collect();
    let mut globals = Vec::new();
    Program {
        funcs: program
            .funcs
            .iter()
            .map(|f| lower_func(program, f, &mut globals))
            .collect(),
        run: run.name.name.clone(),
        enums,
        structs,
        struct_order: program.struct_order.clone(),
        pointers: program.pointers.clone(),
        globals,
    }
}

fn lower_func(program: &ast::Program, f: &ast::Func, globals: &mut Vec<ir::Global>) -> Func {
    let mut b = Builder {
        program,
        globals,
        temps: Vec::new(),
        blocks: vec![(Vec::new(), None)],
        current: Some(0),
        locals: HashMap::new(),
        loops: Vec::new(),
    };
    for p in &f.params {
        let t = b.temp(p.ty);
        b.locals.insert(&p.name.name, t);
    }
    b.stmts(&f.body);
    // Sema guarantees that only a void function can fall off the end.
    if b.current.is_some() {
        b.finish(Term::Ret(None));
    }
    Func {
        name: f.name.name.clone(),
        params: f.params.len(),
        ret: f.ret,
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
    globals: &'a mut Vec<ir::Global>,
    temps: Vec<Type>,
    blocks: Vec<(Vec<Inst>, Option<Term>)>,
    /// The block being filled, or `None` after a terminator, where code is unreachable.
    current: Option<usize>,
    /// Each local's temporary. Shadowing is banned, so the visible binding of a name is always
    /// its latest declaration in source order, and a later one may replace an earlier entry.
    locals: HashMap<&'a str, Temp>,
    loops: Vec<Loop>,
}

struct Loop {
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

    fn stmt(&mut self, stmt: &'a Stmt) {
        match &stmt.kind {
            StmtKind::Local { name, ty, init, .. } => {
                let src = match init {
                    Some(e) => self.expr(e),
                    None => {
                        let p = self.program;
                        let value = ast::fill(*ty, &p.enums, &p.structs)
                            .expect("sema requires an initializer when there is no fill");
                        self.constant(*ty, value)
                    }
                };
                let dst = self.temp(*ty);
                self.push(Inst::Copy { dst, src });
                self.locals.insert(&name.name, dst);
            }
            StmtKind::Assign { target, op, value } => {
                // Left to right: the target's address, then its old value for `op=`, then the
                // value.
                let dst = self.place(target);
                let src = match op {
                    Some((op, _)) => {
                        let ty = target.ty.expect("sema types every expression");
                        let old = self.temp(ty);
                        self.push(Inst::Load {
                            dst: old,
                            src: dst.clone(),
                        });
                        let src = self.expr(value);
                        self.binary(*op, ty, old, src)
                    }
                    None => self.expr(value),
                };
                self.push(Inst::Store { dst, src });
            }
            StmtKind::Return(value) => {
                let t = value.as_ref().map(|e| self.expr(e));
                self.finish(Term::Ret(t));
            }
            StmtKind::Expr(e) => match &e.kind {
                ExprKind::Builtin { name, args } => self.builtin(name, args),
                _ => {
                    self.call(e);
                }
            },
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
                    self.stmts(body);
                    if self.current.is_some() {
                        self.jump_to(&mut end);
                    }
                    self.switch_to(next);
                }
                if let Some(els) = els {
                    self.stmts(els);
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
                self.loops.push(Loop { cont, exit });
                self.switch_to(body_block);
                self.stmts(body);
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
                    self.stmts(&arm.body);
                    if self.current.is_some() {
                        self.jump_to(&mut end);
                    }
                }
                self.current = end.map(|b| b.0);
            }
            StmtKind::Break => {
                let mut exit = self
                    .loops
                    .last()
                    .expect("sema checks break is in a loop")
                    .exit;
                self.jump_to(&mut exit);
                self.loops.last_mut().expect("checked above").exit = exit;
            }
            StmtKind::Continue => {
                let cont = self
                    .loops
                    .last()
                    .expect("sema checks continue is in a loop")
                    .cont;
                self.finish(Term::Jmp(cont));
            }
        }
    }

    fn constant(&mut self, ty: Type, value: Value) -> Temp {
        let dst = self.temp(ty);
        self.push(Inst::Const { dst, value });
        dst
    }

    fn call(&mut self, e: &Expr) -> Option<Temp> {
        let ExprKind::Call { name, args } = &e.kind else {
            unreachable!("not a call")
        };
        let args = args.iter().map(|a| self.expr(a)).collect();
        let ty = e.ty.expect("sema types every call");
        let dst = (ty != Type::Void).then(|| self.temp(ty));
        self.push(Inst::Call {
            dst,
            func: name.name.clone(),
            args,
        });
        dst
    }

    fn builtin(&mut self, name: &Ident, args: &[Expr]) {
        match name.name.as_str() {
            "debug" => {
                let src = self.expr(&args[0]);
                self.push(Inst::Debug { src });
            }
            _ => unreachable!("sema rejects unknown builtins"),
        }
    }

    fn expr(&mut self, e: &Expr) -> Temp {
        let ty = e.ty.expect("sema types every expression");
        if let Some(value) = &e.value {
            return self.constant(ty, value.clone());
        }
        match &e.kind {
            ExprKind::Variant { .. } => unreachable!("variants are constant"),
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
                            fields: vec![k],
                        },
                        src,
                    });
                }
                // In the order written, which is the evaluation order.
                for f in fields {
                    let src = self.expr(&f.value);
                    self.push(Inst::Store {
                        dst: Place {
                            root: Root::Temp(dst),
                            fields: vec![f.index.expect("sema sets every field index")],
                        },
                        src,
                    });
                }
                dst
            }
            // `a.b.c` and `*p.x` load once, through the whole path.
            ExprKind::Field { .. } | ExprKind::Deref { .. } => {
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
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Char(_) | ExprKind::Bool(_) => {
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
            ExprKind::Call { .. } => self.call(e).expect("sema rejects void calls as values"),
            ExprKind::Builtin { .. } => unreachable!("sema rejects void builtins as values"),
            ExprKind::Unary { op, operand } => {
                let src = self.expr(operand);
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
                    self.push(Inst::Copy { dst: result, src });
                    self.finish(Term::Jmp(end));
                }
                self.switch_to(end);
                result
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
                self.binary(*op, ty, l, r)
            }
        }
    }

    /// Evaluates what place `e` needs: the pointer for a dereference, or the value for a field of
    /// something that isn't a place, like a call result. Every local is a C variable, so it has
    /// an address.
    fn place(&mut self, e: &Expr) -> Place {
        let root = match &e.kind {
            ExprKind::Name(name) => match self.locals.get(name.as_str()) {
                Some(&t) => Root::Temp(t),
                None => Root::Global(self.global(name, e)),
            },
            ExprKind::Field { base, index, .. } => {
                let mut place = self.place(base);
                place
                    .fields
                    .push(index.expect("sema sets every field index"));
                return place;
            }
            ExprKind::Deref { operand } => Root::Deref(self.expr(operand)),
            _ => Root::Temp(self.expr(e)),
        };
        Place {
            root,
            fields: Vec::new(),
        }
    }

    /// The global const `name`, given storage the first time its address is taken.
    fn global(&mut self, name: &str, e: &Expr) -> usize {
        if let Some(i) = self.globals.iter().position(|g| g.name == name) {
            return i;
        }
        self.globals.push(ir::Global {
            name: name.to_string(),
            ty: e.ty.expect("sema types every expression"),
            value: e.value.clone().expect("sema folds every global const"),
        });
        self.globals.len() - 1
    }

    /// Evaluates the scrutinee once, then tests the patterns in source order. Ends the current
    /// block and returns a new block for each arm, which the caller fills.
    fn match_chain<T>(&mut self, scrutinee: &Expr, arms: &[Arm<T>]) -> Vec<BlockId> {
        let t = self.expr(scrutinee);
        let ty = self.temps[t.0];
        let blocks: Vec<BlockId> = arms.iter().map(|_| self.new_block()).collect();
        let (last, tested) = blocks
            .split_last()
            .expect("sema rejects a match with no arms");
        // The patterns are exhaustive and don't overlap, so the last arm, `else` or not, runs
        // exactly when no earlier one matched. It needs no test.
        for (arm, &block) in arms.iter().zip(tested) {
            for p in &arm.patterns {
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

    /// `ty` is the result type. Integer division and `%` trap on a zero divisor.
    fn binary(&mut self, op: BinOp, ty: Type, l: Temp, r: Temp) -> Temp {
        if matches!(op, BinOp::Div | BinOp::Rem) && ty.is_integer() {
            let zero = self.constant(ty, Value::Int(0));
            let is_zero = self.temp(Type::Bool);
            self.push(Inst::Binary {
                op: ir::BinOp::Eq,
                dst: is_zero,
                lhs: r,
                rhs: zero,
            });
            let trap = self.new_block();
            let ok = self.new_block();
            self.finish(Term::Br {
                cond: is_zero,
                then: trap,
                els: ok,
            });
            self.switch_to(trap);
            self.finish(Term::Trap);
            self.switch_to(ok);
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
        BinOp::And | BinOp::Or => unreachable!("lowered as branches"),
    }
}
