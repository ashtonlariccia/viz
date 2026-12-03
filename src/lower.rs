use std::collections::HashMap;

use crate::ast::{self, BinOp, Expr, ExprKind, StmtKind, Type};
use crate::ir::{self, Block, BlockId, Func, Inst, Program, Temp, Term};

pub fn lower(program: &ast::Program) -> Program {
    let run = program
        .funcs
        .iter()
        .find(|f| f.is_run)
        .expect("sema requires a run function");
    Program {
        funcs: program.funcs.iter().map(lower_func).collect(),
        run: run.name.name.clone(),
    }
}

fn lower_func(f: &ast::Func) -> Func {
    let mut b = Builder {
        temps: Vec::new(),
        blocks: vec![(Vec::new(), None)],
        current: 0,
        locals: HashMap::new(),
    };
    for p in &f.params {
        let t = b.temp(p.ty);
        b.locals.insert(&p.name.name, t);
    }
    let mut returned = false;
    for stmt in &f.body {
        match &stmt.kind {
            StmtKind::Local { name, ty, init, .. } => {
                let src = match init {
                    Some(e) => b.expr(e),
                    None => b.constant(*ty, 0),
                };
                let dst = b.temp(*ty);
                b.push(Inst::Copy { dst, src });
                b.locals.insert(&name.name, dst);
            }
            StmtKind::Assign { name, value } => {
                let src = b.expr(value);
                let dst = b.locals[name.name.as_str()];
                b.push(Inst::Copy { dst, src });
            }
            StmtKind::Return(value) => {
                let t = value.as_ref().map(|e| b.expr(e));
                b.finish(Term::Ret(t));
                returned = true;
                // The rest of the body is unreachable.
                break;
            }
            StmtKind::Expr(e) => {
                b.call(e);
            }
        }
    }
    if !returned {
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
    temps: Vec<Type>,
    blocks: Vec<(Vec<Inst>, Option<Term>)>,
    current: usize,
    /// Each local's temporary. Names are unique per function because shadowing is banned.
    locals: HashMap<&'a str, Temp>,
}

impl Builder<'_> {
    fn temp(&mut self, ty: Type) -> Temp {
        self.temps.push(ty);
        Temp(self.temps.len() - 1)
    }

    fn push(&mut self, inst: Inst) {
        self.blocks[self.current].0.push(inst);
    }

    fn finish(&mut self, term: Term) {
        self.blocks[self.current].1 = Some(term);
    }

    fn new_block(&mut self) -> BlockId {
        self.blocks.push((Vec::new(), None));
        BlockId(self.blocks.len() - 1)
    }

    fn switch_to(&mut self, block: BlockId) {
        self.current = block.0;
    }

    fn constant(&mut self, ty: Type, value: i128) -> Temp {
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

    fn expr(&mut self, e: &Expr) -> Temp {
        let ty = e.ty.expect("sema types every expression");
        if let Some(value) = e.value {
            return self.constant(ty, value);
        }
        match &e.kind {
            ExprKind::Int(_) | ExprKind::Char(_) | ExprKind::Bool(_) => {
                unreachable!("literals are constant")
            }
            ExprKind::Name(name) => self.locals[name.as_str()],
            ExprKind::Call { .. } => self.call(e).expect("sema rejects void calls as values"),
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
            ExprKind::Binary { op, lhs, rhs, .. } => {
                let l = self.expr(lhs);
                let r = self.expr(rhs);
                if matches!(op, BinOp::Div | BinOp::Rem) {
                    let zero = self.constant(ty, 0);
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
                    op: ir_op(*op),
                    dst,
                    lhs: l,
                    rhs: r,
                });
                dst
            }
        }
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
