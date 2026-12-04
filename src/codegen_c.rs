use std::fmt::Write;

use crate::ast::{Type, UnaryOp};
use crate::ir::{BinOp, Func, Inst, Program, Term};

const PRELUDE: &str = "\
#include <inttypes.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

_Noreturn static void vzrt_trap(const char *msg) {
    fflush(stdout);
    fprintf(stderr, \"vz: trap: %s\\n\", msg);
    abort();
}

";

pub fn emit(program: &Program) -> String {
    let mut out = String::from(PRELUDE);
    for f in &program.funcs {
        writeln!(out, "{};", signature(f)).unwrap();
    }
    for f in &program.funcs {
        func(&mut out, f);
    }
    writeln!(
        out,
        "\nint main(void) {{ return (int)vz_{}(); }}",
        program.run
    )
    .unwrap();
    out
}

fn signature(f: &Func) -> String {
    let params: Vec<String> = f.temps[..f.params]
        .iter()
        .enumerate()
        .map(|(i, &ty)| format!("{} t{i}", ctype(ty)))
        .collect();
    let params = if params.is_empty() {
        "void".to_string()
    } else {
        params.join(", ")
    };
    format!("static {} vz_{}({params})", ctype(f.ret), f.name)
}

fn func(out: &mut String, f: &Func) {
    writeln!(out, "\n{} {{", signature(f)).unwrap();
    for (i, &ty) in f.temps.iter().enumerate().skip(f.params) {
        writeln!(out, "    {} t{i};", ctype(ty)).unwrap();
    }
    for (i, block) in f.blocks.iter().enumerate() {
        writeln!(out, "b{i}:;").unwrap();
        for i in &block.insts {
            writeln!(out, "    {}", inst(f, i)).unwrap();
        }
        let term = match &block.term {
            Term::Ret(Some(t)) => format!("return t{};", t.0),
            Term::Ret(None) => "return;".to_string(),
            Term::Jmp(b) => format!("goto b{};", b.0),
            Term::Br { cond, then, els } => {
                format!("if (t{}) goto b{}; else goto b{};", cond.0, then.0, els.0)
            }
            Term::Trap => "vzrt_trap(\"division by zero\");".to_string(),
        };
        writeln!(out, "    {term}").unwrap();
    }
    out.push_str("}\n");
}

fn inst(f: &Func, inst: &Inst) -> String {
    match inst {
        Inst::Const { dst, value } => {
            format!("t{} = {};", dst.0, literal(f.temps[dst.0], *value))
        }
        Inst::Copy { dst, src } => format!("t{} = t{};", dst.0, src.0),
        // Signed overflow is UB in C, and narrow types promote to int, so `+ - *` and
        // negation are done in uint64_t and converted back to the Viz type.
        Inst::Unary {
            op: UnaryOp::Neg,
            dst,
            src,
        } => {
            let ty = ctype(f.temps[dst.0]);
            format!("t{} = ({ty})(0 - (uint64_t)t{});", dst.0, src.0)
        }
        Inst::Unary {
            op: UnaryOp::Not,
            dst,
            src,
        } => format!("t{} = !t{};", dst.0, src.0),
        Inst::Binary { op, dst, lhs, rhs } => {
            let (d, l, r) = (dst.0, lhs.0, rhs.0);
            let ty = ctype(f.temps[d]);
            let c = c_op(*op);
            let signed = f.temps[l].is_signed();
            match op {
                BinOp::Add | BinOp::Sub | BinOp::Mul => {
                    format!("t{d} = ({ty})((uint64_t)t{l} {c} (uint64_t)t{r});")
                }
                // MIN / -1 and MIN % -1 are UB in C. Dividing by -1 is negation, and the
                // remainder is always 0.
                BinOp::Div if signed => {
                    format!("t{d} = t{r} == -1 ? ({ty})(0 - (uint64_t)t{l}) : ({ty})(t{l} / t{r});")
                }
                BinOp::Rem if signed => format!("t{d} = t{r} == -1 ? 0 : ({ty})(t{l} % t{r});"),
                BinOp::Div | BinOp::Rem => format!("t{d} = ({ty})(t{l} {c} t{r});"),
                _ => format!("t{d} = t{l} {c} t{r};"),
            }
        }
        Inst::Call { dst, func, args } => {
            let args: Vec<String> = args.iter().map(|a| format!("t{}", a.0)).collect();
            let call = format!("vz_{func}({})", args.join(", "));
            match dst {
                Some(d) => format!("t{} = {call};", d.0),
                None => format!("{call};"),
            }
        }
        Inst::Debug { src } => {
            let t = src.0;
            match f.temps[t] {
                Type::Bool => format!("printf(\"%s\\n\", t{t} ? \"true\" : \"false\");"),
                Type::Usize => format!("printf(\"%zu\\n\", t{t});"),
                ty if ty.is_signed() => format!("printf(\"%\" PRId64 \"\\n\", (int64_t)t{t});"),
                _ => format!("printf(\"%\" PRIu64 \"\\n\", (uint64_t)t{t});"),
            }
        }
    }
}

fn literal(ty: Type, value: i128) -> String {
    let ty = ctype(ty);
    if value == i64::MIN.into() {
        // C has no negative literals, and 9223372036854775808 doesn't fit in long long.
        format!("({ty})(-9223372036854775807ll - 1)")
    } else if value < 0 {
        format!("({ty})({value}ll)")
    } else {
        format!("({ty}){value}u")
    }
}

fn c_op(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Rem => "%",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
    }
}

fn ctype(ty: Type) -> &'static str {
    match ty {
        Type::I8 => "int8_t",
        Type::I16 => "int16_t",
        Type::I32 => "int32_t",
        Type::I64 => "int64_t",
        Type::U8 | Type::Bool => "uint8_t",
        Type::U16 => "uint16_t",
        Type::U32 => "uint32_t",
        Type::U64 => "uint64_t",
        Type::Usize => "size_t",
        Type::Void => "void",
    }
}
