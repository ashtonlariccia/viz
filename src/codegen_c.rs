use std::fmt::Write;

use crate::ast::{ConstSlice, Type, UnaryOp, Value};
use crate::ir::{BinOp, Enum, Func, Inst, Place, Program, Root, Step, Term, Trap};

/// Startup, syscalls, traps and `@debug` output, in place of a C library.
const RUNTIME: &str = include_str!("runtime.c");

const INTEGERS: [Type; 12] = [
    Type::I8,
    Type::I16,
    Type::I32,
    Type::I64,
    Type::I128,
    Type::Isize,
    Type::U8,
    Type::U16,
    Type::U32,
    Type::U64,
    Type::U128,
    Type::Usize,
];

pub fn emit(program: &Program) -> String {
    let mut out = format!("{RUNTIME}\n");
    error_names(&mut out, &program.errors);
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
        writeln!(out, "typedef struct vz_{0} vz_{0};", s.c_name).unwrap();
    }
    let mut defs = Defs {
        p: program,
        out: String::new(),
        declared: Vec::new(),
        defined: Vec::new(),
    };
    for i in 0..program.structs.len() {
        defs.define(Type::Struct(i));
    }
    for g in &program.globals {
        defs.define(g.ty);
    }
    for f in &program.funcs {
        for &ty in f.temps.iter().chain([&f.ret]) {
            defs.define(ty);
        }
    }
    out.push_str(&defs.out);
    // A layout vzc computes differently from the C compiler fails the build here, before it can
    // corrupt memory.
    for ty in &defs.defined {
        let layout = program.layouts[ty];
        let name = ctype_of(program, *ty);
        writeln!(
            out,
            "_Static_assert(sizeof({name}) == {} && _Alignof({name}) == {}, \"layout of {name}\");",
            layout.size, layout.align
        )
        .unwrap();
    }
    let mut unions = Vec::new();
    for f in program.funcs.iter().filter(|f| f.fails) {
        let name = union_name(f.ret);
        if unions.contains(&name) {
            continue;
        }
        let val = if f.ret == Type::Void {
            String::new()
        } else {
            format!(" {} val;", ctype_of(program, f.ret))
        };
        writeln!(out, "typedef struct {{ uint16_t err;{val} }} {name};").unwrap();
        unions.push(name);
    }
    // Each type's debug printer may call any other's.
    for &ty in &defs.defined {
        if let Some(name) = debug_name(program, ty) {
            writeln!(out, "static void {name}({} v);", ctype_of(program, ty)).unwrap();
        }
    }
    for &ty in &defs.defined {
        debug_def(&mut out, program, ty);
    }
    for (i, bytes) in program.strings.iter().enumerate() {
        // Numeric escapes, so no byte can be misread. The literal adds the hidden `\0`.
        let escaped: String = bytes.iter().map(|b| format!("\\{b:03o}")).collect();
        writeln!(out, "static const uint8_t vzstr_{i}[] = \"{escaped}\";").unwrap();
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
    // A void `run` exits with 0. An error that escapes `run` goes to the runtime's
    // unhandled-error hook.
    let ret = if program.run_void {
        Type::Void
    } else {
        Type::U8
    };
    let code = if program.run_void { "0" } else { "r.val" };
    let body = match (program.run_fails, program.run_void) {
        (true, _) => format!(
            "{} r = vz_{}(); if (r.err) vzrt_unhandled(r.err); return {code};",
            union_name(ret),
            program.run
        ),
        (false, true) => format!("vz_{}(); return 0;", program.run),
        (false, false) => format!("return vz_{}();", program.run),
    };
    writeln!(out, "\nuint8_t vzrt_run(void) {{ {body} }}").unwrap();
    out
}

/// The function the runtime gets an error's name from, `Set::Variant`, by its code.
fn error_names(out: &mut String, names: &[String]) {
    out.push_str(
        "static const char *vzrt_error_name(uint16_t code, size_t *n) {\n    switch (code) {\n",
    );
    for (i, name) in names.iter().enumerate() {
        writeln!(
            out,
            "    case {}: *n = {}; return \"{name}\";",
            i + 1,
            name.len()
        )
        .unwrap();
    }
    // Every code is a case.
    out.push_str("    }\n    __builtin_unreachable();\n}\n\n");
}

/// Float to integer conversion is UB in C when the value doesn't fit, so each one goes through
/// a helper that saturates. The bounds are powers of two, exact in either float type.
fn saturate(out: &mut String, from: Type, to: Type) {
    let (min, max) = to.range().expect("an integer type");
    let bits = to.bits().expect("an integer type");
    let (cf, ct) = (ctype(from), ctype(to));
    let (high, max) = if to == Type::Usize {
        // usize may be 32-bit. SIZE_MAX converts to exactly 2^32 or 2^64, or stays exact, and
        // either is a correct bound.
        (format!("({cf})SIZE_MAX"), "SIZE_MAX".to_string())
    } else if to == Type::Isize {
        // The same for isize, whose INTPTR_MIN is a power of two in either width.
        (format!("({cf})INTPTR_MAX"), "INTPTR_MAX".to_string())
    } else {
        // One past the largest value.
        let high = format!("0x1p{}", if to.is_signed() { bits - 1 } else { bits });
        // A `u128` max is its bit pattern, -1.
        (high, literal(to, Value::Int(max as i128)))
    };
    let low = if to == Type::Isize {
        format!("({cf})INTPTR_MIN")
    } else if min == 0 {
        "-1.0".to_string()
    } else {
        format!("-0x1p{}", bits - 1)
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
    let ret = if f.fails {
        union_name(f.ret)
    } else {
        ctype_of(p, f.ret)
    };
    format!("static {ret} vz_{}({params})", f.name)
}

/// The C struct for an error union of `ty`: `{ uint16_t err; T val; }`, where `err` is 0 on
/// success. Named from `ty`'s kind and index, which identify it.
fn union_name(ty: Type) -> String {
    let key = match ty {
        Type::Enum(i) => format!("e{i}"),
        Type::Struct(i) => format!("s{i}"),
        Type::Ptr(k) => format!("p{k}"),
        Type::Array(k) => format!("a{k}"),
        Type::Slice(k) => format!("l{k}"),
        Type::Named(_) | Type::ArrayExpr(_) | Type::Error(_) => {
            unreachable!("sema rejects these as a value type")
        }
        _ => ty.to_string(),
    };
    format!("vzr_{key}")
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
        let union = || union_name(f.ret);
        let term = match &block.term {
            Term::Ret(Some(t)) if f.fails => {
                format!("{{ {} r = {{0}}; r.val = t{}; return r; }}", union(), t.0)
            }
            Term::Ret(None) if f.fails => format!("{{ {} r = {{0}}; return r; }}", union()),
            Term::RetErr(t) => {
                format!("{{ {} r = {{0}}; r.err = t{}; return r; }}", union(), t.0)
            }
            Term::Ret(Some(t)) => format!("return t{};", t.0),
            Term::Ret(None) => "return;".to_string(),
            Term::Jmp(b) => format!("goto b{};", b.0),
            Term::Br { cond, then, els } => {
                format!("if (t{}) goto b{}; else goto b{};", cond.0, then.0, els.0)
            }
            Term::Trap(Trap::DivZero) => "vzrt_trap_div();".to_string(),
            Term::Trap(Trap::Unwrap { err }) => format!("vzrt_trap_unwrap(t{});", err.0),
            Term::Trap(Trap::Index { index, len }) => {
                format!("vzrt_trap_index(t{}, t{});", index.0, len.0)
            }
            Term::Trap(Trap::Slice {
                lo,
                hi,
                len,
                inclusive,
            }) => format!(
                "vzrt_trap_slice(t{}, t{}, t{}, {});",
                lo.0,
                hi.0,
                len.0,
                u8::from(*inclusive)
            ),
            Term::Trap(Trap::BadSize { len, size, name }) => format!(
                "vzrt_trap_bad_size(t{}, \"{name}\", {}, {size});",
                len.0,
                name.len()
            ),
            Term::Trap(Trap::Misaligned { addr, align, name }) => format!(
                "vzrt_trap_misaligned(t{}, \"{name}\", {}, {align});",
                addr.0,
                name.len()
            ),
            Term::Trap(Trap::BadShift { amount, ty }) => format!(
                "vzrt_trap_shift(t{}, \"{ty}\", {}, {});",
                amount.0,
                ty.to_string().len(),
                ty.bits().expect("only integers shift")
            ),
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
        Inst::Load { dst, src } => format!("t{} = {};", dst.0, place(p, f, src).0),
        Inst::Store { dst, src } => format!("{} = t{};", place(p, f, dst).0, src.0),
        Inst::Addr { dst, src } => format!("t{} = &{};", dst.0, place(p, f, src).0),
        Inst::Fill { dst, src } => {
            let Type::Array(k) = f.temps[dst.0] else {
                unreachable!("only arrays are filled")
            };
            let (d, s, n) = (dst.0, src.0, p.arrays[k].len);
            format!("for (size_t i = 0; i < {n}; i++) t{d}.e[i] = t{s};")
        }
        Inst::Slice { dst, src, lo, hi } => {
            let (src, ty) = place(p, f, src);
            let member = if let Type::Array(_) = ty { "e" } else { "ptr" };
            let (d, l, h) = (dst.0, lo.0, hi.0);
            format!("t{d}.ptr = {src}.{member} + t{l}; t{d}.len = t{h} - t{l};")
        }
        Inst::Len { dst, src } => format!("t{} = t{}.len;", dst.0, src.0),
        Inst::Ptr { dst, src } => {
            let (src, ty) = place(p, f, src);
            let member = if let Type::Array(_) = ty { "e" } else { "ptr" };
            format!("t{} = {src}.{member};", dst.0)
        }
        Inst::Syscall { dst, args } => {
            // Signed integers are sign-extended to 64 bits, unsigned ones zero-extended, and
            // pointers passed as their address. Missing arguments are 0.
            let mut regs: Vec<String> = args
                .iter()
                .map(|a| match f.temps[a.0] {
                    Type::Ptr(_) => format!("(uint64_t)(uintptr_t)t{}", a.0),
                    ty if ty.is_signed() => format!("(uint64_t)(int64_t)t{}", a.0),
                    _ => format!("(uint64_t)t{}", a.0),
                })
                .collect();
            regs.resize(7, "0".to_string());
            format!("t{} = (intptr_t)vzrt_syscall({});", dst.0, regs.join(", "))
        }
        // Signed overflow is UB in C, and narrow types promote to int, so `+ - *`, negation and
        // the bitwise operators are done in uint64_t, or for 128-bit types unsigned __int128, and
        // converted back to the Viz type.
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
            let (ty, w) = (ctype(f.temps[dst.0]), wide(f.temps[dst.0]));
            format!("t{} = ({ty})(0 - ({w})t{});", dst.0, src.0)
        }
        Inst::Unary {
            op: UnaryOp::BitNot,
            dst,
            src,
        } => {
            let (ty, w) = (ctype(f.temps[dst.0]), wide(f.temps[dst.0]));
            format!("t{} = ({ty})~({w})t{};", dst.0, src.0)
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
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::And | BinOp::Or | BinOp::Xor => {
                    let w = wide(f.temps[l]);
                    format!("t{d} = ({ty})(({w})t{l} {c} ({w})t{r});")
                }
                // A signed left shift is UB in C when bits reach the sign, and a signed right
                // shift of a negative value is implementation-defined. Shifting the complement of
                // a negative value fills with ones once it's complemented back.
                BinOp::Shl => format!("t{d} = ({ty})(({})t{l} << t{r});", wide(f.temps[l])),
                BinOp::Shr if signed => {
                    let w = wide(f.temps[l]);
                    format!("t{d} = ({ty})(t{l} < 0 ? ~(~({w})t{l} >> t{r}) : ({w})t{l} >> t{r});")
                }
                BinOp::Shr => format!("t{d} = ({ty})(t{l} >> t{r});"),
                // MIN / -1 and MIN % -1 are UB in C. Dividing by -1 is negation, and the
                // remainder is always 0.
                BinOp::Div if signed => {
                    let w = wide(f.temps[l]);
                    format!("t{d} = t{r} == -1 ? ({ty})(0 - ({w})t{l}) : ({ty})(t{l} / t{r});")
                }
                BinOp::Rem if signed => format!("t{d} = t{r} == -1 ? 0 : ({ty})(t{l} % t{r});"),
                BinOp::Div | BinOp::Rem => format!("t{d} = ({ty})(t{l} {c} t{r});"),
                _ => format!("t{d} = t{l} {c} t{r};"),
            }
        }
        Inst::Cast { dst, src } => {
            let (d, s) = (dst.0, src.0);
            let (from, to) = (f.temps[s], f.temps[d]);
            if let (Type::Ptr(_), Type::Ptr(_)) = (from, to) {
                format!("t{d} = ({})t{s};", ctype_of(p, to))
            } else if let Type::Ptr(_) = to {
                format!("t{d} = ({})(uintptr_t)t{s};", ctype_of(p, to))
            } else if let Type::Ptr(_) = from {
                format!("t{d} = (size_t)(uintptr_t)t{s};")
            } else if let Type::Error(_) = to {
                // An error going to a wider set keeps its code.
                format!("t{d} = t{s};")
            } else if let Type::Slice(_) = to {
                // Two slice types are two C structs, even when one only adds `const`.
                format!("t{d}.ptr = t{s}.ptr; t{d}.len = t{s}.len;")
            } else if to.is_float() {
                format!("t{d} = ({})t{s};", ctype(to))
            } else if from.is_float() {
                format!("t{d} = vzrt_{from}_to_{to}(t{s});")
            } else {
                // Unsigned conversion is modular in C. A signed target goes through the unsigned
                // type of its width.
                format!("t{d} = ({})({})t{s};", ctype(to), unsigned_ctype(to))
            }
        }
        Inst::Call {
            dst,
            func,
            args,
            err,
        } => {
            let args: Vec<String> = args.iter().map(|a| format!("t{}", a.0)).collect();
            let call = format!("vz_{func}({})", args.join(", "));
            match (dst, err) {
                (Some(d), None) => format!("t{} = {call};", d.0),
                (None, None) => format!("{call};"),
                (Some(d), Some(e)) => {
                    let union = union_name(f.temps[d.0]);
                    format!(
                        "{{ {union} r = {call}; t{} = r.err; t{} = r.val; }}",
                        e.0, d.0
                    )
                }
                (None, Some(e)) => format!("t{} = {call}.err;", e.0),
            }
        }
        Inst::Overflows { op, dst, lhs, rhs } => {
            let (d, l, r) = (dst.0, lhs.0, rhs.0);
            let ty = f.temps[l];
            let builtin = match op {
                BinOp::Add => "add",
                BinOp::Sub => "sub",
                BinOp::Mul => "mul",
                BinOp::Div => {
                    let (min, _) = ty.range().expect("only integers overflow");
                    let (min, minus_one) =
                        (literal(ty, Value::Int(min)), literal(ty, Value::Int(-1)));
                    return format!("t{d} = t{r} == {minus_one} && t{l} == {min};");
                }
                _ => unreachable!("only + - * and / overflow"),
            };
            // Compiler builtins, not libc, so they work freestanding.
            format!(
                "t{d} = __builtin_{builtin}_overflow(t{l}, t{r}, &({}){{0}});",
                ctype(ty)
            )
        }
        Inst::Debug { src } => {
            let t = src.0;
            format!(
                "{} vzrt_out(\"\\n\", 1);",
                print(p, f.temps[t], &format!("t{t}"))
            )
        }
        Inst::SliceFrom { dst, ptr, len } => {
            format!("t{0}.ptr = t{1}; t{0}.len = t{2};", dst.0, ptr.0, len.0)
        }
        Inst::Reslice { dst, src, len } => {
            let Type::Slice(k) = f.temps[dst.0] else {
                unreachable!("only slices are resliced")
            };
            let ptr = slice_ptr(p, k);
            format!(
                "t{0}.ptr = ({ptr})t{1}.ptr; t{0}.len = t{2};",
                dst.0, src.0, len.0
            )
        }
        Inst::Address { dst, src } => format!("t{} = (size_t)(uintptr_t)t{}.ptr;", dst.0, src.0),
    }
}

/// A C statement that prints `value`, of type `ty`, without a newline.
fn print(p: &Program, ty: Type, value: &str) -> String {
    match ty {
        Type::Bool => format!("vzrt_debug_bool({value});"),
        Type::F32 => format!("vzrt_debug_float({value}, 1);"),
        Type::F64 => format!("vzrt_debug_float({value}, 0);"),
        Type::Enum(i) => format!("vzrt_name_{}({value});", p.enums[i].name),
        Type::Struct(_) | Type::Array(_) | Type::Slice(_) => {
            let name = debug_name(p, ty).expect("an aggregate");
            format!("{name}({value});")
        }
        Type::Ptr(_) => format!("vzrt_debug_ptr((uintptr_t){value});"),
        Type::Error(_) => format!("vzrt_debug_error({value});"),
        Type::I128 => format!("vzrt_debug_i128({value});"),
        Type::U128 => format!("vzrt_debug_u128({value});"),
        ty if ty.is_signed() => format!("vzrt_debug_i64((int64_t){value});"),
        _ => format!("vzrt_debug_u64((uint64_t){value});"),
    }
}

/// A C statement that writes `text`, which needs no escaping, to stdout.
fn puts(text: &str) -> String {
    format!("vzrt_out(\"{text}\", {});", text.len())
}

/// The C lvalue for a place, and its type: its root, then each field's member or array element.
fn place(p: &Program, f: &Func, place: &Place) -> (String, Type) {
    let (mut c, mut ty) = match place.root {
        Root::Temp(t) => (format!("t{}", t.0), f.temps[t.0]),
        Root::Deref(t) => {
            let Type::Ptr(k) = f.temps[t.0] else {
                unreachable!("only pointers are dereferenced")
            };
            (format!("(*t{})", t.0), p.pointers[k].to)
        }
        Root::Global(i) => (format!("vz_{}", p.globals[i].name), p.globals[i].ty),
        Root::Elem { slice, index } => {
            let Type::Slice(k) = f.temps[slice.0] else {
                unreachable!("only slices have elements")
            };
            (format!("t{}.ptr[t{}]", slice.0, index.0), p.slices[k].elem)
        }
    };
    for step in &place.path {
        match (*step, ty) {
            (Step::Field(k), Type::Struct(i)) => {
                let (name, field_ty) = &p.structs[i].fields[k];
                write!(c, ".vz_{name}").unwrap();
                ty = *field_ty;
            }
            (Step::Index(t), Type::Array(k)) => {
                write!(c, ".e[t{}]", t.0).unwrap();
                ty = p.arrays[k].elem;
            }
            _ => unreachable!("fields are in structs and elements in arrays"),
        }
    }
    (c, ty)
}

/// Statements that set `target`, of type `ty`, to the constant `value`. A struct or array is
/// zeroed first, so its padding is zero too, then each field and nonzero element is set.
fn constant(p: &Program, stmts: &mut Vec<String>, target: String, ty: Type, value: &Value) {
    if let Type::Struct(_) | Type::Array(_) = ty {
        stmts.push(format!("memset(&{target}, 0, sizeof {target});"));
    }
    set(p, stmts, target, ty, value, 0);
}

/// `depth` counts the loops around the statements, each of which needs its own counter.
fn set(p: &Program, stmts: &mut Vec<String>, target: String, ty: Type, value: &Value, depth: u32) {
    match (ty, value) {
        (Type::Struct(i), Value::Struct(fields)) => {
            for ((name, field_ty), v) in p.structs[i].fields.iter().zip(fields) {
                set(p, stmts, format!("{target}.vz_{name}"), *field_ty, v, depth);
            }
        }
        (Type::Array(k), Value::Array(elems)) => {
            for (n, v) in elems.iter().enumerate() {
                if !is_zero(v) {
                    let elem = p.arrays[k].elem;
                    set(p, stmts, format!("{target}.e[{n}]"), elem, v, depth);
                }
            }
        }
        (Type::Array(k), Value::Fill(v, len)) => {
            if !is_zero(v) {
                let i = format!("i{depth}");
                stmts.push(format!("for (size_t {i} = 0; {i} < {len}; {i}++) {{"));
                let elem = p.arrays[k].elem;
                set(p, stmts, format!("{target}.e[{i}]"), elem, v, depth + 1);
                stmts.push("}".to_string());
            }
        }
        (Type::Slice(k), Value::Slice(s)) => {
            let (ptr, len) = slice_parts(p, k, s);
            stmts.push(format!("{target}.ptr = {ptr};"));
            stmts.push(format!("{target}.len = {len};"));
        }
        (Type::Enum(i), Value::Int(v)) => {
            stmts.push(format!("{target} = {};", variant(p, i, *v)));
        }
        _ => stmts.push(format!("{target} = {};", literal(ty, value.clone()))),
    }
}

/// Whether every byte of `value` is zero.
fn is_zero(value: &Value) -> bool {
    match value {
        Value::Int(v) => *v == 0,
        Value::Float(v) => v.to_bits() == 0,
        Value::Struct(values) | Value::Array(values) => values.iter().all(is_zero),
        Value::Fill(v, _) => is_zero(v),
        Value::Slice(_) => false,
    }
}

/// The pointer and length of constant slice `s`, of slice type `k`, as C constant expressions.
fn slice_parts(p: &Program, k: usize, s: &ConstSlice) -> (String, String) {
    let (ptr, len) = match s {
        ConstSlice::Empty => (format!("({})&vzrt_empty", slice_ptr(p, k)), 0),
        ConstSlice::Str(bytes) => {
            let i = p
                .strings
                .iter()
                .position(|b| b == bytes)
                .expect("lowering collects every string");
            (format!("vzstr_{i}"), bytes.len() as u64)
        }
        ConstSlice::Global { name, lo, len, .. } => (format!("vz_{name}.e + {lo}"), *len),
    };
    (ptr, literal(Type::Usize, Value::Int(len.into())))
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
        (Type::Array(_), _) if is_zero(value) => "{ 0 }".to_string(),
        (Type::Array(k), Value::Array(elems)) => {
            let elem = p.arrays[k].elem;
            let elems: Vec<String> = elems.iter().map(|v| initializer(p, elem, v)).collect();
            format!("{{ {{ {} }} }}", elems.join(", "))
        }
        (Type::Array(k), Value::Fill(v, len)) => {
            let elem = initializer(p, p.arrays[k].elem, v);
            let elems = vec![elem; *len as usize];
            format!("{{ {{ {} }} }}", elems.join(", "))
        }
        (Type::Slice(k), Value::Slice(s)) => {
            let (ptr, len) = slice_parts(p, k, s);
            format!("{{ {ptr}, {len} }}")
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
        Type::Struct(i) => format!("vz_{}", p.structs[i].c_name),
        Type::Ptr(k) => {
            let to = p.pointers[k].to;
            let qualifier = if p.pointers[k].is_const { " const" } else { "" };
            format!("{}{qualifier} *", ctype_of(p, to))
        }
        Type::Array(k) => format!("vza_{k}"),
        Type::Slice(k) => format!("vzs_{k}"),
        _ => ctype(ty).to_string(),
    }
}

/// An enum's C type, a constant for each variant, and a function that prints a value's name.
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
        write!(body, "if (v == vzv_{name}.vz_{v}) {} else ", puts(v)).unwrap();
    }
    body.push_str(&puts(&last.0));
    writeln!(
        out,
        "static void vzrt_name_{name}(vz_{name} v) {{ {body} }}\n"
    )
    .unwrap();
}

/// C type definitions, written in dependency order: a type is defined after every type it holds
/// by value, and declared before any pointer to it.
struct Defs<'a> {
    p: &'a Program,
    out: String,
    /// Array and slice types with a typedef.
    declared: Vec<Type>,
    /// Struct, array and slice types with a definition.
    defined: Vec<Type>,
}

impl Defs<'_> {
    /// Writes the typedef for an array or slice type, or for what a pointer points to.
    fn declare(&mut self, ty: Type) {
        match ty {
            Type::Ptr(k) => self.declare(self.p.pointers[k].to),
            Type::Array(_) | Type::Slice(_) if !self.declared.contains(&ty) => {
                self.declared.push(ty);
                let name = ctype_of(self.p, ty);
                writeln!(self.out, "typedef struct {name} {name};").unwrap();
            }
            _ => {}
        }
    }

    /// Writes the definition of a struct, array or slice type, after what it needs.
    fn define(&mut self, ty: Type) {
        if self.defined.contains(&ty) {
            return;
        }
        let p = self.p;
        match ty {
            Type::Struct(i) => {
                self.defined.push(ty);
                let s = &p.structs[i];
                for (_, field_ty) in &s.fields {
                    self.define(*field_ty);
                }
                writeln!(self.out, "struct vz_{} {{", s.c_name).unwrap();
                for (name, field_ty) in &s.fields {
                    writeln!(self.out, "    {} vz_{name};", ctype_of(p, *field_ty)).unwrap();
                }
                writeln!(self.out, "}};\n").unwrap();
            }
            // Wrapped in a struct, since C arrays can't be assigned, passed or returned.
            Type::Array(k) => {
                self.defined.push(ty);
                let a = p.arrays[k];
                self.define(a.elem);
                self.declare(ty);
                let name = ctype_of(p, ty);
                let elem = ctype_of(p, a.elem);
                writeln!(self.out, "struct {name} {{ {elem} e[{}]; }};\n", a.len).unwrap();
            }
            Type::Slice(k) => {
                self.defined.push(ty);
                self.declare(p.slices[k].elem);
                self.declare(ty);
                let name = ctype_of(p, ty);
                let ptr = slice_ptr(p, k);
                writeln!(self.out, "struct {name} {{ {ptr}ptr; size_t len; }};\n").unwrap();
                // The elements are printed by value.
                self.define(p.slices[k].elem);
            }
            Type::Ptr(_) => self.declare(ty),
            _ => {}
        }
    }
}

/// The C type of a pointer to slice `k`'s elements, ending in `*`.
fn slice_ptr(p: &Program, k: usize) -> String {
    let s = p.slices[k];
    let qualifier = if s.is_const { " const" } else { "" };
    format!("{}{qualifier} *", ctype_of(p, s.elem))
}

/// The function that prints a value of a struct, array or slice type.
fn debug_name(p: &Program, ty: Type) -> Option<String> {
    match ty {
        Type::Struct(i) => Some(format!("vzrt_debug_{}", p.structs[i].c_name)),
        Type::Array(k) => Some(format!("vzrt_debug_a{k}")),
        Type::Slice(k) => Some(format!("vzrt_debug_s{k}")),
        _ => None,
    }
}

/// Defines the printer for a struct, array or slice type: `Point { x: 1, y: 2 }`, `[1, 2]`, or
/// the bytes of a `u8` slice as text. Prints no newline.
fn debug_def(out: &mut String, p: &Program, ty: Type) {
    let name = debug_name(p, ty).expect("only aggregates are defined");
    writeln!(out, "static void {name}({} v) {{", ctype_of(p, ty)).unwrap();
    let (elem, len, at) = match ty {
        Type::Struct(i) => {
            let s = &p.structs[i];
            for (k, (name, ty)) in s.fields.iter().enumerate() {
                let before = if k == 0 {
                    format!("{} {{ ", s.name)
                } else {
                    ", ".to_string()
                };
                writeln!(out, "    {}", puts(&format!("{before}{name}: "))).unwrap();
                writeln!(out, "    {}", print(p, *ty, &format!("v.vz_{name}"))).unwrap();
            }
            writeln!(out, "    {}\n}}\n", puts(" }")).unwrap();
            return;
        }
        Type::Array(k) => (p.arrays[k].elem, p.arrays[k].len.to_string(), "v.e[i]"),
        Type::Slice(k) if p.slices[k].elem == Type::U8 => {
            writeln!(out, "    vzrt_out(v.ptr, v.len);\n}}\n").unwrap();
            return;
        }
        Type::Slice(k) => (p.slices[k].elem, "v.len".to_string(), "v.ptr[i]"),
        _ => unreachable!("only aggregates are defined"),
    };
    writeln!(
        out,
        "    vzrt_out(\"[\", 1);
    for (size_t i = 0; i < {len}; i++) {{
        if (i > 0) vzrt_out(\", \", 2);
        {}
    }}
    vzrt_out(\"]\", 1);
}}
",
        print(p, elem, at)
    )
    .unwrap();
}

fn literal(ty: Type, value: Value) -> String {
    let value = match value {
        Value::Int(v) => v,
        Value::Float(v) if v.is_nan() => return "__builtin_nanf(\"\")".to_string(),
        Value::Float(v) if v.is_infinite() => {
            return if v > 0.0 {
                "__builtin_inff()"
            } else {
                "-__builtin_inff()"
            }
            .to_string();
        }
        Value::Float(v) => {
            let suffix = if ty == Type::F32 { "f" } else { "" };
            return format!("{}{suffix}", hex_float(v));
        }
        Value::Struct(_) | Value::Array(_) | Value::Fill(..) | Value::Slice(_) => {
            unreachable!("aggregates are set part by part")
        }
    };
    let ty = ctype(ty);
    if value == i64::MIN.into() {
        // C has no negative literals, and 9223372036854775808 doesn't fit in long long.
        format!("({ty})(-9223372036854775807ll - 1)")
    } else if value < i64::MIN.into() || value > u64::MAX.into() {
        // C has no 128-bit literals. A `u128` is its bit pattern already.
        let bits = value as u128;
        let (hi, lo) = (bits >> 64, bits as u64);
        format!("({ty})((((unsigned __int128){hi}u) << 64) | (unsigned __int128){lo}u)")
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
        BinOp::And => "&",
        BinOp::Or => "|",
        BinOp::Xor => "^",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
    }
}

fn ctype(ty: Type) -> &'static str {
    match ty {
        Type::I8 => "int8_t",
        Type::I16 => "int16_t",
        Type::I32 => "int32_t",
        Type::I64 => "int64_t",
        Type::I128 => "__int128",
        Type::Isize => "intptr_t",
        Type::U8 | Type::Bool => "uint8_t",
        Type::U16 => "uint16_t",
        Type::U32 => "uint32_t",
        Type::U64 => "uint64_t",
        Type::U128 => "unsigned __int128",
        Type::Usize => "size_t",
        Type::F32 => "float",
        Type::F64 => "double",
        Type::Void => "void",
        // An error is its code.
        Type::Error(_) => "uint16_t",
        Type::Meta | Type::Infer => unreachable!("sema rejects or replaces these"),
        Type::Named(_)
        | Type::Enum(_)
        | Type::Struct(_)
        | Type::Ptr(_)
        | Type::Array(_)
        | Type::Slice(_)
        | Type::ArrayExpr(_) => {
            unreachable!("user types go through ctype_of")
        }
    }
}

/// The unsigned type that integer type `ty`'s wrapping arithmetic is done in: wide enough that
/// it doesn't promote to `int`.
fn wide(ty: Type) -> &'static str {
    if ty.bits() == Some(128) {
        "unsigned __int128"
    } else {
        "uint64_t"
    }
}

/// The unsigned type with the width of integer type `ty`.
fn unsigned_ctype(ty: Type) -> &'static str {
    match ty {
        Type::I8 | Type::U8 => "uint8_t",
        Type::I16 | Type::U16 => "uint16_t",
        Type::I32 | Type::U32 => "uint32_t",
        Type::I64 | Type::U64 => "uint64_t",
        Type::I128 | Type::U128 => "unsigned __int128",
        Type::Isize => "uintptr_t",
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
