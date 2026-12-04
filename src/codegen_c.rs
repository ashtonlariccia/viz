use std::fmt::Write;

use crate::ast::{Type, UnaryOp, Value};
use crate::ir::{BinOp, Enum, Func, Inst, Place, Program, Root, Struct, Term};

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
        fputs(\"nan\", stdout);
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
        fputs(full, stdout);
        return;
    }
    snprintf(buf, sizeof buf, \"%.*g\", p, v);
    if (!strpbrk(buf, \".ein\")) {
        strcat(buf, \".0\");
    }
    fputs(buf, stdout);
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
    for e in &program.enums {
        enum_defs(&mut out, e);
    }
    // Every struct is declared first, so a struct can point to one defined after it, or to itself.
    for s in &program.structs {
        writeln!(out, "typedef struct vz_{0} vz_{0};", s.name).unwrap();
    }
    for &i in &program.struct_order {
        struct_def(&mut out, program, &program.structs[i]);
    }
    for &i in &program.struct_order {
        struct_debug(&mut out, program, &program.structs[i]);
    }
    for g in &program.globals {
        writeln!(
            out,
            "static const {} vz_{} = {};",
            ctype_of(program, g.ty),
            g.name,
            initializer(program, g.ty, &g.value)
        )
        .unwrap();
    }
    for f in &program.funcs {
        writeln!(out, "{};", signature(program, f)).unwrap();
    }
    for f in &program.funcs {
        func(&mut out, program, f);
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

fn signature(p: &Program, f: &Func) -> String {
    let params: Vec<String> = f.temps[..f.params]
        .iter()
        .enumerate()
        .map(|(i, &ty)| format!("{} t{i}", ctype_of(p, ty)))
        .collect();
    let params = if params.is_empty() {
        "void".to_string()
    } else {
        params.join(", ")
    };
    format!("static {} vz_{}({params})", ctype_of(p, f.ret), f.name)
}

fn func(out: &mut String, p: &Program, f: &Func) {
    writeln!(out, "\n{} {{", signature(p, f)).unwrap();
    for (i, &ty) in f.temps.iter().enumerate().skip(f.params) {
        writeln!(out, "    {} t{i};", ctype_of(p, ty)).unwrap();
    }
    for (i, block) in f.blocks.iter().enumerate() {
        writeln!(out, "b{i}:;").unwrap();
        for i in &block.insts {
            writeln!(out, "    {}", inst(p, f, i)).unwrap();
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

fn inst(p: &Program, f: &Func, inst: &Inst) -> String {
    match inst {
        Inst::Const { dst, value } => {
            let mut stmts = Vec::new();
            constant(p, &mut stmts, format!("t{}", dst.0), f.temps[dst.0], value);
            stmts.join("\n    ")
        }
        Inst::Copy { dst, src } => format!("t{} = t{};", dst.0, src.0),
        Inst::Zero { dst } => format!("memset(&t{0}, 0, sizeof t{0});", dst.0),
        Inst::Load { dst, src } => format!("t{} = {};", dst.0, place(p, f, src)),
        Inst::Store { dst, src } => format!("{} = t{};", place(p, f, dst), src.0),
        Inst::Addr { dst, src } => format!("t{} = &{};", dst.0, place(p, f, src)),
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
            format!("{} putchar('\\n');", print(p, f.temps[t], &format!("t{t}")))
        }
    }
}

/// A C statement that prints `value`, of type `ty`, without a newline.
fn print(p: &Program, ty: Type, value: &str) -> String {
    match ty {
        Type::Bool => format!("fputs({value} ? \"true\" : \"false\", stdout);"),
        Type::Usize => format!("printf(\"%zu\", {value});"),
        Type::F32 => format!("vzrt_debug_float({value}, 1);"),
        Type::F64 => format!("vzrt_debug_float({value}, 0);"),
        Type::Enum(i) => format!("fputs(vzrt_name_{}({value}), stdout);", p.enums[i].name),
        Type::Struct(i) => format!("vzrt_debug_{}({value});", p.structs[i].name),
        // Not `%p`, whose format varies by libc.
        Type::Ptr(_) => format!("printf(\"0x%\" PRIxPTR, (uintptr_t){value});"),
        ty if ty.is_signed() => format!("printf(\"%\" PRId64, (int64_t){value});"),
        _ => format!("printf(\"%\" PRIu64, (uint64_t){value});"),
    }
}

/// The C lvalue for a place: its root, then each field's member.
fn place(p: &Program, f: &Func, place: &Place) -> String {
    let (mut c, mut ty) = match place.root {
        Root::Temp(t) => (format!("t{}", t.0), f.temps[t.0]),
        Root::Deref(t) => {
            let Type::Ptr(k) = f.temps[t.0] else {
                unreachable!("only pointers are dereferenced")
            };
            (format!("(*t{})", t.0), p.pointers[k].to)
        }
        Root::Global(i) => (format!("vz_{}", p.globals[i].name), p.globals[i].ty),
    };
    for &k in &place.fields {
        let Type::Struct(i) = ty else {
            unreachable!("only structs have fields")
        };
        let (name, field_ty) = &p.structs[i].fields[k];
        write!(c, ".vz_{name}").unwrap();
        ty = *field_ty;
    }
    c
}

/// Statements that set `target`, of type `ty`, to the constant `value`. A struct is zeroed
/// first, so its padding is zero too, then each field is set.
fn constant(p: &Program, stmts: &mut Vec<String>, target: String, ty: Type, value: &Value) {
    if let Type::Struct(_) = ty {
        stmts.push(format!("memset(&{target}, 0, sizeof {target});"));
    }
    set(p, stmts, target, ty, value);
}

fn set(p: &Program, stmts: &mut Vec<String>, target: String, ty: Type, value: &Value) {
    match (ty, value) {
        (Type::Struct(i), Value::Struct(fields)) => {
            for ((name, field_ty), v) in p.structs[i].fields.iter().zip(fields) {
                set(p, stmts, format!("{target}.vz_{name}"), *field_ty, v);
            }
        }
        (Type::Enum(i), Value::Int(v)) => {
            stmts.push(format!("{target} = {};", variant(p, i, *v)));
        }
        _ => stmts.push(format!("{target} = {};", literal(ty, value.clone()))),
    }
}

/// A C initializer for `value`, of type `ty`, made of constant expressions only, as a static
/// object needs.
fn initializer(p: &Program, ty: Type, value: &Value) -> String {
    match (ty, value) {
        (Type::Struct(i), Value::Struct(fields)) => {
            let fields: Vec<String> = p.structs[i]
                .fields
                .iter()
                .zip(fields)
                .map(|((_, field_ty), v)| initializer(p, *field_ty, v))
                .collect();
            format!("{{ {} }}", fields.join(", "))
        }
        (Type::Enum(i), _) => literal(p.enums[i].backing, value.clone()),
        _ => literal(ty, value.clone()),
    }
}

/// The C constant for enum `i`'s variant with value `v`.
fn variant(p: &Program, i: usize, v: i128) -> String {
    let e = &p.enums[i];
    let (name, _) = e
        .variants
        .iter()
        .find(|(_, value)| *value == v)
        .expect("enum values are always variants");
    format!("vzv_{}.vz_{name}", e.name)
}

/// The C type for any Viz type, enums and structs included.
fn ctype_of(p: &Program, ty: Type) -> String {
    match ty {
        Type::Enum(i) => format!("vz_{}", p.enums[i].name),
        Type::Struct(i) => format!("vz_{}", p.structs[i].name),
        Type::Ptr(k) => {
            let to = p.pointers[k].to;
            let qualifier = if p.pointers[k].is_const { " const" } else { "" };
            format!("{}{qualifier} *", ctype_of(p, to))
        }
        _ => ctype(ty).to_string(),
    }
}

/// An enum's C type, a constant for each variant, and a function that names a value.
/// C's `enum` is always `int`-sized, so the backing type is a plain typedef instead.
fn enum_defs(out: &mut String, e: &Enum) {
    let name = &e.name;
    writeln!(out, "typedef {} vz_{name};", ctype(e.backing)).unwrap();
    let members: Vec<String> = e
        .variants
        .iter()
        .map(|(v, _)| format!("vz_{name} vz_{v};"))
        .collect();
    let values: Vec<String> = e
        .variants
        .iter()
        .map(|(_, value)| literal(e.backing, Value::Int(*value)))
        .collect();
    writeln!(
        out,
        "static const struct {{ {} }} vzv_{name} = {{ {} }};",
        members.join(" "),
        values.join(", ")
    )
    .unwrap();
    let (last, rest) = e.variants.split_last().expect("enums have variants");
    let mut body = String::new();
    for (v, _) in rest {
        write!(body, "v == vzv_{name}.vz_{v} ? \"{v}\" : ").unwrap();
    }
    write!(body, "\"{}\"", last.0).unwrap();
    writeln!(
        out,
        "static const char *vzrt_name_{name}(vz_{name} v) {{ return {body}; }}\n"
    )
    .unwrap();
}

fn struct_def(out: &mut String, p: &Program, s: &Struct) {
    writeln!(out, "struct vz_{} {{", s.name).unwrap();
    for (name, ty) in &s.fields {
        writeln!(out, "    {} vz_{name};", ctype_of(p, *ty)).unwrap();
    }
    writeln!(out, "}};\n").unwrap();
}

/// Prints a struct as `Point { x: 1, y: 2 }`, without a newline.
fn struct_debug(out: &mut String, p: &Program, s: &Struct) {
    writeln!(out, "static void vzrt_debug_{0}(vz_{0} v) {{", s.name).unwrap();
    for (k, (name, ty)) in s.fields.iter().enumerate() {
        let before = if k == 0 {
            format!("{} {{ ", s.name)
        } else {
            ", ".to_string()
        };
        writeln!(out, "    fputs(\"{before}{name}: \", stdout);").unwrap();
        writeln!(out, "    {}", print(p, *ty, &format!("v.vz_{name}"))).unwrap();
    }
    writeln!(out, "    fputs(\" }}\", stdout);\n}}\n").unwrap();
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
        Value::Struct(_) => unreachable!("structs are set field by field"),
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
        Type::Named(_) | Type::Enum(_) | Type::Struct(_) | Type::Ptr(_) => {
            unreachable!("user types go through ctype_of")
        }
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
