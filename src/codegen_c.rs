use std::fmt::Write;

use crate::ast::{Type, UnaryOp, Value};
use crate::ir::{BinOp, Func, Inst, Program, Term};

const PRELUDE: &str = "\
#include <inttypes.h>
#include <math.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

_Noreturn static void vzrt_trap(const char *msg) {
    fflush(stdout);
    fprintf(stderr, \"vz: trap: %s\\n\", msg);
    abort();
}

/* Prints the shortest decimal that reads back as the same value. %g switches to an exponent
   once the exponent reaches the precision, so a whole number below 1e16 is written out instead:
   its shortest digits, then zeros. */
static void vzrt_debug_float(double v, int is_f32) {
    char buf[40];
    int max = is_f32 ? 9 : 17;
    int p = 1;
    if (v != v) {
        puts(\"nan\");
        return;
    }
    for (; p < max; p++) {
        snprintf(buf, sizeof buf, \"%.*g\", p, v);
        if ((is_f32 ? strtof(buf, NULL) : strtod(buf, NULL)) == v) {
            break;
        }
    }
    snprintf(buf, sizeof buf, \"%.*e\", p - 1, v);
    char *e = strchr(buf, 'e');
    if (e && atoi(e + 1) >= p && atoi(e + 1) < 16) {
        char full[40];
        int n = 0;
        for (char *c = buf; c < e; c++) {
            if (*c != '.') {
                full[n++] = *c;
            }
        }
        for (int zeros = atoi(e + 1) - p + 1; zeros > 0; zeros--) {
            full[n++] = '0';
        }
        strcpy(full + n, \".0\");
        puts(full);
        return;
    }
    snprintf(buf, sizeof buf, \"%.*g\", p, v);
    if (!strpbrk(buf, \".ein\")) {
        strcat(buf, \".0\");
    }
    puts(buf);
}

";

const INTEGERS: [Type; 9] = [
    Type::I8,
    Type::I16,
    Type::I32,
    Type::I64,
    Type::U8,
    Type::U16,
    Type::U32,
    Type::U64,
    Type::Usize,
];

pub fn emit(program: &Program) -> String {
    let mut out = String::from(PRELUDE);
    for from in [Type::F32, Type::F64] {
        for to in INTEGERS {
            saturate(&mut out, from, to);
        }
    }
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

/// Float to integer conversion is UB in C when the value doesn't fit, so each one goes through
/// a helper that saturates. The bounds are powers of two, exact in either float type.
fn saturate(out: &mut String, from: Type, to: Type) {
    let (min, max) = to.range().expect("an integer type");
    let (cf, ct) = (ctype(from), ctype(to));
    let (high, max) = if to == Type::Usize {
        // usize may be 32-bit. SIZE_MAX converts to exactly 2^32 or 2^64, or stays exact, and
        // either is a correct bound.
        (format!("({cf})SIZE_MAX"), "SIZE_MAX".to_string())
    } else {
        let high = format!("0x1p{}", (max + 1).trailing_zeros());
        (high, literal(to, Value::Int(max)))
    };
    let low = if min == 0 {
        "-1.0".to_string()
    } else {
        format!("-0x1p{}", (-min).trailing_zeros())
    };
    let min = literal(to, Value::Int(min));
    writeln!(
        out,
        "static {ct} vzrt_{from}_to_{to}({cf} v) {{
    if (v != v) return 0;
    if (v >= {high}) return {max};
    if (v <= {low}) return {min};
    return ({ct})v;
}}
"
    )
    .unwrap();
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
        } if f.temps[dst.0].is_float() => format!("t{} = -t{};", dst.0, src.0),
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
                _ if f.temps[l].is_float() => format!("t{d} = t{l} {c} t{r};"),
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
        Inst::Cast { dst, src } => {
            let (d, s) = (dst.0, src.0);
            let (from, to) = (f.temps[s], f.temps[d]);
            if to.is_float() {
                format!("t{d} = ({})t{s};", ctype(to))
            } else if from.is_float() {
                format!("t{d} = vzrt_{from}_to_{to}(t{s});")
            } else {
                // Unsigned conversion is modular in C. A signed target goes through the unsigned
                // type of its width.
                format!("t{d} = ({})({})t{s};", ctype(to), unsigned_ctype(to))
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
                Type::F32 => format!("vzrt_debug_float(t{t}, 1);"),
                Type::F64 => format!("vzrt_debug_float(t{t}, 0);"),
                ty if ty.is_signed() => format!("printf(\"%\" PRId64 \"\\n\", (int64_t)t{t});"),
                _ => format!("printf(\"%\" PRIu64 \"\\n\", (uint64_t)t{t});"),
            }
        }
    }
}

fn literal(ty: Type, value: Value) -> String {
    let value = match value {
        Value::Int(v) => v,
        Value::Float(v) if v.is_nan() => return "NAN".to_string(),
        Value::Float(v) if v.is_infinite() => {
            return if v > 0.0 { "INFINITY" } else { "-INFINITY" }.to_string();
        }
        Value::Float(v) => {
            let suffix = if ty == Type::F32 { "f" } else { "" };
            return format!("{}{suffix}", hex_float(v));
        }
    };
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
        Type::F32 => "float",
        Type::F64 => "double",
        Type::Void => "void",
    }
}

/// The unsigned type with the width of integer type `ty`.
fn unsigned_ctype(ty: Type) -> &'static str {
    match ty {
        Type::I8 | Type::U8 => "uint8_t",
        Type::I16 | Type::U16 => "uint16_t",
        Type::I32 | Type::U32 => "uint32_t",
        Type::I64 | Type::U64 => "uint64_t",
        Type::Usize => "size_t",
        _ => unreachable!("not an integer type"),
    }
}

/// A finite `v` as a C hex float literal, so the C compiler can't round it differently.
/// An `f32` value is exact in this form too.
fn hex_float(v: f64) -> String {
    let bits = v.to_bits();
    let sign = if bits >> 63 == 1 { "-" } else { "" };
    let exp = (bits >> 52) & 0x7ff;
    let mantissa = bits & ((1 << 52) - 1);
    if exp == 0 {
        format!("{sign}0x0.{mantissa:013x}p-1022")
    } else {
        format!("{sign}0x1.{mantissa:013x}p{}", exp as i64 - 1023)
    }
}
