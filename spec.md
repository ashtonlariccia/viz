# Viz Language Reference

Version v0.5.2 · @Ashton LaRiccia

This is the single source of truth for the Viz language and for `vzc`, its compiler. It consolidates the
milestone specs v0 through v0.4.8 (plus the later deltas listed in Appendix A), which are kept unchanged in `docs/history/` (see Appendix A). Where a
later milestone changed an earlier one, only the later rule appears here.

## 1. Overview

Viz is a low-level, general-purpose language aiming for a middle ground between C, Rust and Zig. The long-term
priority is runtime speed; for now the priority is a small, precise spec.

The compiler, `vzc`, is written in Rust and lowers `.vz` source through
lexer → parser → sema → IR → C → `cc` → binary. Every program compiles to one static, freestanding Linux x86_64
executable that links no C library (§15). A native backend replaces the C backend later.

### Design rules

1. No implicit numeric conversions. Mixing types is an error; casts are explicit. The only implicit conversions
   take permissions away or widen an error set (§3.6).
2. No operator overloading.
3. No hidden allocations. The language itself never allocates; heap allocators are library code (§14).
4. No constructors, destructors or implicit drop. A closing `}` ends a scope and runs nothing except the
   `defer`s registered in it (§6.6).
5. No exceptions. Control flow goes only where the code says. Errors are values (§12).
6. Function return types are always written.
7. No hidden copies. Values are copied only where the source shows it: assignment, passing an argument,
   returning. Nothing copies behind your back. Large values are passed by pointer (or slice) by convention.
8. Integer overflow wraps (two's complement), except under `try` or `catch`, where it is checked (§12.3).
9. Unsafe operations are marked by their spelling, `as!` and the `@` builtins, so every unsafe spot is visible
   and searchable. There is no `unsafe` block.

## 2. Lexical structure

### 2.1 Source

- Source is UTF-8, but non-ASCII bytes are allowed only inside comments and string literals; anywhere else they
  are a lexer error.
- Whitespace and newlines are insignificant.
- **Comments:** `// line` and `/* block */`. Block comments nest.
- **Semicolons** end every statement. No semicolon after the closing `}` of a function or a top-level type
  declaration.

### 2.2 Identifiers and keywords

- **Identifiers:** `[A-Za-z_][A-Za-z0-9_]*`, case-sensitive.
- **Bare `_`** is reserved (future discard) and is not a valid name. Its only use is the array length `[T, _]`
  (§10.1).
- **Keywords:** `fn run return if else while match break continue const var enum struct error try catch defer
  errdefer use pub true false undef type void as as! self Self`, and the type names `i8 i16 i32 i64 i128 u8 u16 u32 u64 u128
  isize usize f32 f64 bool`. Type names are reserved.
- `as!` is one token: no whitespace between `as` and `!`. `as?` is set aside for a future checked cast.
- `default` is a **contextual keyword**: special only as the first word of an entry in an enum body (§8.1).
  Elsewhere it's an ordinary name.
- `Fault` is a reserved name (§12.1).
- Builtins are `@` immediately followed by an identifier: `@debug`, `@syscall_x86_64`, `@sizeof`, `@alignof`,
  `@slice_from`, `@bytes_as`, `@as_bytes`. An unknown builtin (`@foo`) is an error.
- Other future keywords are not reserved yet.

### 2.3 Naming rules

Breaking a naming rule is a compile error.

| Name | Rule |
| --- | --- |
| Enum, struct, enum variant, error set, error variant | `[A-Z][a-z][A-Za-z0-9]*`: `HttpRequest` and `Vec2` are fine; `A`, `V2` and `My_Type` are not |
| Function (including `run` and functions in a struct), module, directory | `[a-z][A-Za-z0-9_]*` |
| Global `const`, including type aliases | All caps: `[A-Z][A-Z0-9_]*`. "All caps" applies to global consts only |
| `var`, local `const`, parameter, field | Starts with a lowercase letter |
| `type` parameter | `[A-Z][A-Za-z0-9]*` (`T`, `K2`, `Key`), its own rule |

A leading underscore never counts as lowercase, so `_temp` is rejected. `Self` is a keyword, not a declared name, so
the type naming rule doesn't apply to it.

### 2.4 Literals

- **Integer literals:** decimal, or hex `0x1F`, binary `0b1010`, octal `0o755`. Prefixes are lowercase only (`0X1F` is
  an error); hex digits may be either case. At least one digit follows a prefix, and every digit must be valid for the
  base (`0b102` is an error at `2`). No digit separators. A prefixed literal is just another way to write a value: it's
  typed like a decimal literal (§3.4), so `0xFF` is 255 and `var x: i8 = 0xFF;` is an error (write `0xFF as! i8` for
  `-1`). Any literal up to `u128` max is accepted; whether it fits is checked by type.
- **Float literals:** `1.5`, `1.5e3`, `2.0e-4`, `3.0E8`. Digits are required on **both** sides of `.`, so `.5` and
  `5.` are errors (this keeps `0..x` free for ranges). The exponent is `e`/`E` with an optional sign. An exponent
  without a `.` is also a float literal: `1e20`, `2E+3`. An `e` must be followed by digits: `1.5e` is an error.
- **Char literals:** `'A'`, exactly one ASCII character or one escape (`'\n'`, `'\xFF'` is 255), type `u8`.
  Non-ASCII is an error.
- **String literals:** `"hello"`, type `[const u8]` (§10.3). UTF-8 is allowed inside. A raw newline inside one is
  an error; use `\n`.
- **`true`, `false`** of type `bool`.

**Escapes**, in string and char literals:

| Escape | Byte |
| --- | --- |
| `\n` | newline (10) |
| `\t` | tab (9) |
| `\r` | carriage return (13) |
| `\0` | zero |
| `\\` | backslash |
| `\"` | double quote |
| `\'` | single quote |
| `\xNN` | the byte with hex value `NN` (exactly two hex digits) |

Any other `\` sequence is an error.

How literals get their types is in §3.4.

### 2.5 Trailing commas

- In parameter and argument lists, and in a `while` step, a trailing comma is accepted **with a warning**.
- After the last enum variant, struct field, struct literal field, array literal element, or `match`/`catch` arm,
  a trailing comma is allowed with no warning.

## 3. Types

### 3.1 Built-in types

| Type | Size | Notes |
| --- | --- | --- |
| `i8` `i16` `i32` `i64` | 1, 2, 4, 8 bytes | Two's complement, wrapping |
| `u8` `u16` `u32` `u64` | 1, 2, 4, 8 bytes | Wrapping |
| `i128` | 16 bytes, 16-byte aligned | Two's complement, wrapping |
| `u128` | 16 bytes, 16-byte aligned | Wrapping |
| `isize` | 4 or 8 bytes | Signed, pointer width on the target |
| `usize` | 4 or 8 bytes | Unsigned, pointer width on the target |
| `f32` | 4 bytes | IEEE 754 single |
| `f64` | 8 bytes | IEEE 754 double |
| `bool` | 1 byte | `true` or `false` only |
| `void` | none | Return type only |

- `isize` and `usize` are **portable**: assume only that they are at least 32 and at most 64 bits. Every integer
  rule applies to them (literals, arithmetic, `MIN / -1`, casts, `@debug`, `match`).
- `void` is allowed only as a return type: `var x: void;`, `*void`, a `void` element type and a `void` type
  argument are errors.
- `bool` has no casts from integers or floats and no arithmetic.

Compound types each have their own section: enums and structs (§8), pointers (§9), arrays and slices (§10), error
sets and error unions (§12), generic struct instances and `type` (§13).

### 3.2 Built-in types for inference

The **built-in types** are the integers, floats, `bool`, and pointers, arrays and slices whose element type is
itself built in. An alias of a built-in type counts (`BYTE` → `u8`). Only these can be inferred (§4.4).

### 3.3 Floats

- A float literal takes `f32` or `f64` from context, and can never become an integer.
- A float literal that rounds to `±inf` in its type is an error (`1e39` as `f32`). One that rounds to a subnormal
  or to zero is accepted.
- **Integer literals into floats:** `var x: f64 = 5;` is allowed if the value is exactly representable. For
  example, `16777217` into `f32` is an error. Literals take the float type before any operator applies, so
  `var x: f64 = 7 / 2;` is `3.5`.
- Float operators and comparisons are in §5.3.

### 3.4 Literal typing

- A literal takes the type it is assigned, passed, returned or compared to, or the type of the other operand.
  Out of range is a compile error (`var x: u8 = 300;`).
- **Negative values:** `-5` is unary minus on `5`. `var x: u8 = -1;` is an error. A literal directly after unary `-`
  may be one past the type's maximum, so every signed `MIN` can be written: `var x: i8 = -128;`. Parentheses
  don't change this: `-(128)` is also accepted.
- **Untyped literals:** a literal with nothing to take its type from (`1 < 2`, `@debug(5)`, or `1 + 2` with no
  typed operand or target) is an error: `cannot infer type of literal`. The only exception is an inferred
  declaration (§4.4).
- **`usize` and `isize` literals:** a `usize` literal above `u32` max, or an `isize` literal outside `i32`'s range,
  is a compile error without `as!`, since it wouldn't fit on 32-bit:
  `integer literal 2147483648 out of range for isize, which may be 32-bit`.
- Literals before a cast are in §3.6.

### 3.5 No implicit widening

`u8 + i32` is an error even though it is lossless, as are `f32` with `f64` and float with integer. Mixed types
need an explicit cast.

### 3.6 Conversions

**Implicit conversions**, the only ones in the language:

- `*T` → `*const T` (§9.1)
- `[T]` → `[const T]` (§10.2)
- an error set value → any set containing it (§12.1)

The pointer and slice conversions apply where a value of the target type is expected: argument, assignment,
initializer, struct literal field, return. With an expected type, each branch of an `if` or `match` expression
converts to it on its own, so `var p: *const i32 = if (c) &x else &k;` is allowed. Without an expected type (an
`@debug` argument, an operand), the branches must have the same type.

**Explicit casts:**

- `x as T`: **lossless only.** It's a compile error if any value of `x`'s type could change in `T`. Integer
  conversions are judged on both 32-bit and 64-bit targets, since `usize` and `isize` may be either.
- `x as! T`: **lossy or unsafe, explicit.** Integer targets wrap (keep the low bits). `as!` also accepts every
  conversion `as` allows, with no warning (`small as! i32`).
- A cast to the same type (`x as i32` where `x: i32`) compiles with a **redundant-cast warning**, with `as` or
  `as!`. This holds for numbers and enums. Structs, arrays, slices, pointers and error sets can't be cast to
  their own type.
- Precedence: §5.1.

**Integer conversions:**

| From | To | Operator |
| --- | --- | --- |
| Unsigned | Wider unsigned | `as` |
| Unsigned | Wider signed (`u8 → i16`) | `as` |
| Signed | Wider signed | `as` |
| Signed | Any unsigned | `as!` |
| Any | Narrower | `as!` |
| Any | Same width, other sign | `as!` |
| `u8`/`u16`/`u32` | `usize` | `as` |
| `usize` | `u64` | `as` |
| `u64`, any signed | `usize` | `as!` |
| `usize` | `u32` or narrower, any signed | `as!` |
| `i8`/`i16`/`i32`, `u8`/`u16` | `isize` | `as` |
| `isize` | `i64` | `as` |
| `i64`, `u32`, `u64`, `usize` | `isize` | `as!` |
| `isize` | `i32` or narrower, any unsigned | `as!` |
| `u8`–`u64`, `usize` | `u128`, `i128` | `as` |
| `i8`–`i64`, `isize` | `i128` | `as` |
| `bool` | any integer | `as`, giving `0` or `1` |

Integer → `bool` is never allowed (write `x != 0`). `bool` → float is not allowed.

**Float conversions:**

| From | To | Operator | Behavior |
| --- | --- | --- | --- |
| `f32` | `f64` | `as` | Exact |
| `f64` | `f32` | `as!` | Round to nearest; too large → `±inf` |
| `i8` `i16` `u8` `u16` | `f32` | `as` | Exact (24-bit mantissa) |
| `i8`–`i32`, `u8`–`u32` | `f64` | `as` | Exact (53-bit mantissa) |
| Wider integers (`i32 → f32`, `i64`/`u64`/`usize`/`isize → f64`, `i128`/`u128` → either, …) | float | `as!` | Round to nearest. `u128 → f32` gives `+inf` from 2^128 − 2^103 up, past `f32`'s largest finite value |
| Any float | Any integer | `as!` | Truncate toward zero. **Saturate:** out of range clamps to the type's min/max, and `NaN → 0` |

**Enums** (§8.1):

- Enum → integer: `as` to the backing type, or to any integer type the backing type converts to losslessly.
  `as!` to any integer type.
- Integer → enum: never allowed (not with `as` or `as!`). Convert with a `match`.
- Enums never convert to floats or `bool`; go through an integer.

**Pointers** (§9):

| Conversion | Form | Safety |
| --- | --- | --- |
| Pointer → integer | `p as usize` | Safe, lossless: reads the address |
| Integer → pointer | `addr as! *T` / `addr as! *const T` | **Unsafe**: the address may not be valid |
| Pointer → other pointer | `p as! *U` / `p as! *const U` | **Unsafe**: reinterprets memory; alignment isn't checked |

- Only `usize` converts to and from pointers. Other integer types go through `usize` first.
- `as!` between pointer types may also remove `const` (`*const T as! *T`).
- **No null:** `0 as! *T` with a constant zero is a compile error. A runtime zero is the programmer's
  responsibility.
- `as` (without `!`) between different pointer types is an error.
- Pointer casts aren't allowed in a constant expression.

**Never castable:** structs, arrays, slices and error sets, to or from anything.

**Literals before a cast:**

- An untyped literal before `as` takes the target type: `5 as i32` is an `i32`, and the literal must fit. This gives
  literals a type where nothing else does (`@debug(5 as i32)`, `1 as i32 == 1`).
- An untyped integer literal before `as!` is typed `u64` (or `i64` if negative), or `u128` (`i128`) if it doesn't fit
  64 bits, then converted. This is the "trust
  me" form: `5000000000 as! usize` works on 64-bit and wraps on 32-bit.
- "Literal" here includes any expression built only from literals (`(1 + 2) as! u8`). Before `as!`, such an integer
  expression is `i64` if it starts with unary `-`, and `u64` otherwise, or `i128`/`u128` if any integer literal in it
  doesn't fit 64 bits.
- An untyped float literal before `as` or `as!` with a float target takes the target type, so `0.1 as! f32` is
  rounded once. Before `as!` with an integer target it is `f64`: `1.5 as! i32` is `1`.

## 4. Declarations

### 4.1 Top level

The top level holds `fn`, `run`, global `const`, `enum`, `struct`, `error` and `use` declarations. A statement there
is an error. All top-level declarations of all modules are collected before anything is checked, so everything can
be used before it's declared. Functions, global consts, enums, structs, error sets and the names a file's imports
bind share one top-level namespace per file; a duplicate is an error.

### 4.2 `const` and `var`

```
const LIMIT: u8 = 200;          // global const, all caps

fn demo() -> u8 {
    const base: u8 = 40;        // immutable, initializer required
    var total: u8;              // mutable, default-initialized
    total = base + 2;
    return total;
}
```

- `const` without an initializer is an error. Assigning to a `const` is an error.
- `var` without an initializer takes its type's **default value**: `0` for numbers, `false` for `bool`, field defaults
  for structs (§8.2), the enum's `default` (§8.1), every element's default for arrays (§10.1), and empty for slices
  (§10.2). A type with no default (pointers, enums without `default`, error sets, and structs or arrays containing
  one) needs an initializer.
- Global `var` is not allowed.
- **Shadowing is banned** in every scope. A local, parameter, type parameter, or function name may not reuse any
  name already visible, including globals and the names imports bind. Sibling scopes that are never visible at the
  same time may reuse a name (§6.1).
- **Unused variables** produce a warning. This covers local `const`/`var`, parameters and context parameters, and
  named `catch` handlers, but not global consts, functions, `type` parameters, or a method's `self` (§8.3), which
  decides how the method is called. A binding is used only if it is read; assigning to a `var` does not count.

### 4.3 Global `const` and constant expressions

- A global const's initializer must be a constant expression.
- Globals may reference each other in any order, across modules too. A cycle (`const A: i32 = B; const B: i32 = A;`),
  including one through enum values and field defaults, is an error that reports the path.
- Global consts are evaluated at compile time.

A **constant expression** is built only from:

- literals, global consts, local consts, enum variants, and fields of constant structs (`ORIGIN.x`)
- operators, `as`/`as!` between numbers and enums, and `if` and `match` expressions whose parts are constant
- struct and array literals of constants (in global const initializers)
- `.len()` of an array, which comes from its type alone (§10.1)
- `@sizeof` and `@alignof` (§14.2)
- string literals, and slices of a global `const` array by its name (§10.2)

It may not contain calls, `@syscall_x86_64`, `&`, `.ptr()`, pointer casts, `try`, `catch`, or reads of a slice's
length or elements. Constant expressions appear as global const initializers, array lengths, enum values, struct
field defaults, and `match` patterns; local `const` initializers are folded with the same rules, for overflow
detection. Evaluation rules are in §5.7.

### 4.4 Type inference

`var x = expr;` and `const X = expr;` (locals and globals) infer their type **only when it's a built-in type** (§3.2).

| Initializer | Inferred type |
| --- | --- |
| Integer literal | `i32` (a literal that doesn't fit `i32` is an error: annotate it) |
| Float literal | `f64` |
| Char literal | `u8` |
| String literal | `[const u8]` |
| `true` / `false` | `bool` |
| Any expression of a built-in type (`a + 1` with `a: u64`, `&x` with `x: i32`) | that type |
| Array literal of built-in elements (`[1, 2, 3]`, `[a, b]` with `a, b: u8`) | `[i32, 3]`, `[u8, 2]` |
| Struct, enum, error set, generic struct instance, anything user-defined or from a library | not inferred: annotation required |

- `var x = try f();` infers from the success type, under the same rule.
- **Literal defaults apply only to inferred declarations**, and only when the initializer as a whole has no type of
  its own: `var x = 1 + 2;`, `var x = -5;` and `var x = if (c) 1 else 2;` give `i32`. `var x = 1 < 2;` is still
  `cannot infer type of literal`: there the literals are operands, not the initializer.
- In an array literal, a literal element adapts to a typed one: `[1, a]` with `a: u8` is `[u8, 2]`. Elements must
  agree on one type. Elements that are all literals give `i32` elements, or `f64` if any is a float literal.
  A fill literal `[5, ..]` can't be inferred (its length comes from the annotation).
- An `if`/`match` expression's branches must agree. Literal-only branches give `i32`/`f64`.
- `undef` always needs an annotation.
- Inside a generic, inference is checked per copy (§13.3).
- A type that isn't built in is reported as `cannot infer type Point, which isn't built in; annotate it`.

### 4.5 `undef`

`undef` skips the default value for a variable. **Plain variables and structs are checked at compile time. Arrays are
not.**

```
var x: i32 = undef;
if (c) { x = 1; } else { x = 2; }
@debug(x);                          // fine: assigned on every path

var y: i32 = undef;
if (c) { y = 1; }
@debug(y);                          // error: 'y' may be read before it is assigned

var buf: [u8, 4096] = undef;        // no zeroing; unwritten elements hold garbage
var used: usize = fill(buf[..]);
@debug(buf[0..used]);               // allowed: you track which part is filled
```

**Where it can appear:**

- Only as the initializer of an annotated `var`: `var x: T = undef;`.
- Not on `const` (a constant that's never assigned is meaningless).
- Not inside expressions, literals (`[undef, ..]`, `Point { x: undef }`), arguments, or returns.
- Not as a struct field default.

**Plain variables and structs (checked):** for an `undef` variable whose type is not an array:

- Every **use** must come after a **whole assignment** (`x = ...;`) on **every** path. A use is reading it, reading any
  field of it, passing it, returning it, copying it, using it in compound assignment (`x += 1` reads `x`), taking
  `&x` or `&x.field`, or reading it in a `defer` (a read at each exit where the defer runs).
- Assigning individual fields of an `undef` struct does **not** count as assigning the whole struct.
- **Branches:** after an `if`/`else` or a `match`, the variable counts as assigned only if it was assigned in every
  branch (branches that `return`, `break`, or `continue` don't need to).
- **Loops:** an assignment inside a `while` body doesn't count after the loop (the body might run zero times), except
  in a literal `while (true)` that exits only through `break`, where it counts if every `break` is preceded by it.
- Error: `variable 'y' may be read before it is assigned`, pointing at the read, with a note at the declaration
  (`'y' is declared here`). Only the first such read of each variable is reported.

**Arrays (unchecked):** for an `undef` variable of array type:

- Element reads and writes, slicing, `&`, and whole-array copies are all allowed immediately.
- Reading an element that was never written gives an **unspecified value**. Tracking what's filled is your job.
- **Allowed element types:** integers and floats, and arrays of those (`[[u8, 16], 4]`). `undef` arrays of `bool`,
  enums, error sets, pointers, slices, or structs are an **error**: a garbage value could be an invalid `bool`, a
  value matching no variant (breaking `match` exhaustiveness), or a wild pointer.

## 5. Expressions and operators

### 5.1 Precedence

Binary and cast operators, highest first; parentheses override:

| Level | Operators | Associativity |
| --- | --- | --- |
| 1 | Prefix `-`, `!`, `~`, `*`, `&` | Right |
| 2 | `as`, `as!` | Left |
| 3 | `*` `/` `%` | Left |
| 4 | `+` `-` | Left |
| 5 | `<<` `>>` | Left |
| 6 | `&` | Left |
| 7 | `^` | Left |
| 8 | `\|` | Left |
| 9 | `==` `!=` `<` `<=` `>` `>=` | None: `a < b < c` is a parse error |
| 10 | `&&` | Left |
| 11 | `\|\|` | Left |

- **Mixing rule for levels 3–8:** when an operator from levels 3–8 has an operand that is an unparenthesized binary
  expression from levels 3–8, and either of them is bitwise (levels 5–8), they must be the **same operator**. Otherwise
  it's a parse error at the second operator: `mixing '&' and '|' needs parentheses`. So `a | b | c` and `a << 1 << 2`
  are fine, but `a & b | c`, `a + b << 2`, `a * b & c` and `a << 1 >> 2` need parentheses. Arithmetic alone keeps its
  normal precedence (`a + b * c`). Prefixes and casts bind tighter, so `~a & b` and `a & b as u8` are fine.
- Bitwise operators bind tighter than comparisons: `a & MASK == 0` is `(a & MASK) == 0`.
- **Postfix forms** bind tightest: calls `f(...)`, method calls `p.m(...)` (§8.3), `.field`, `[i]` and `[lo..hi]`,
  `.len()`, `.ptr()`, and postfix `!` (`open(p)!.size`).
- **Prefix `*`** binds to the nearest operand (a name, a call, or a parenthesized expression) **before** the postfix
  forms apply, so `*p.x` is `(*p).x` (§9.3). **Prefix `&`** takes the whole postfix chain after it, so `&s.x` is the
  address of field `x` (§9.2).
- **Casts:** `a + b as i64` is `a + (b as i64)`; `(a + b) as i64` casts the sum; `-x as i64` is `(-x) as i64`;
  `x as i32 as i64` is `(x as i32) as i64`.
- **`if` expression:** `else` extends as far right as possible: `if (c) 1 else 2 + 3` means `else (2 + 3)`.
- **`try`** is a prefix that extends as far right as possible within the current expression (§12.4).
- **`catch`** binds looser than everything, including `if`/`else` (§12.5).

`**` lexes as two `*` tokens; there is no exponent operator. `!=` is one token.

### 5.2 Integer operators

| Rule | Behavior |
| --- | --- |
| Operand types | Both sides must be the same type |
| Overflow at runtime | Wraps (checked under `try`/`catch`, §12.3) |
| Integer `/` | Truncates toward zero: `-7 / 2 = -3` |
| `%` | Sign of the dividend: `-7 % 2 = -1` |
| Division or `%` by zero | Runtime trap: `division by zero` (§15.3) |
| `MIN / -1` | Wraps to `MIN` |
| `MIN % -1` | `0` |
| Unary `-` on unsigned | Compile error |
| Arithmetic on chars | Allowed (they are `u8`): `'A' + 1` |

### 5.3 Float operators

- `+ - * /` and unary `-`. **`%` on floats is a compile error.**
- All six comparisons, with IEEE semantics (`NaN == NaN` is `false`, `NaN != NaN` is `true`).
- Runtime division by zero follows IEEE: `±inf` or `NaN`. **No trap.**
- No truthiness.

### 5.4 Bitwise operators

| Operator | Meaning |
| --- | --- |
| `a & b`, `a \| b`, `a ^ b` | AND, OR, XOR |
| `~a` | NOT: flips every bit |
| `a << n`, `a >> n` | Shift left, shift right |

- **Integers only**, any width and sign. `bool`, floats, enums, pointers and every other type are errors.
- `&`, `|`, `^`: both sides the same type; literals adapt.
- `~a` has `a`'s type. On a literal it takes the type from context: `var x: u8 = ~0;` is 255, `var y: i32 = ~0;` is
  `-1`.
- **Shifts** are the exception to the same-type rule. The left side is any integer and gives the result type. The
  amount is **any unsigned integer type** (`x << i` with `x: u64`, `i: u8`); a signed amount is an error. A literal on
  the left takes its type from context only, never from the amount. A literal amount takes the left side's type if
  that's unsigned, and otherwise the unsigned type of the same width: in `x << 3` with `x: i32`, `3` is a `u32`.
- `<<` drops the bits shifted out and never faults, even under `try`. On signed values it works on the bit pattern:
  `(1 as i8) << 7` is `-128`.
- `>>` is **logical** on unsigned (fills with zeros) and **arithmetic** on signed (fills with the sign bit):
  `-16 >> 2` is `-4`.
- **Shift amount out of range:** an amount equal to or greater than the left side's width in bits traps when bare
  (`bad shift: shift by 9, i8 has 8 bits`) and gives `Fault::BadShift` under `try`/`catch` (§12.3). A constant amount
  out of range is a compile error.
- `&&` is one token, so `a&&b` is logical AND. Prefix `&` (address) and binary `&` (AND) are told apart by position.
- **`|` in `match` patterns stays alternation**, and `|` in error-set declarations and return types stays set union. A
  pattern is never a bitwise expression; give such a value a name with `const`.

### 5.5 Comparison and logic

- Comparisons return `bool`. `bool` supports only `==` and `!=`.
- `&&`, `||`, `!` take `bool` operands only, no truthiness. `&&` and `||` short-circuit.
- Arithmetic on `bool` is a compile error.
- Which operators apply to enums, structs, pointers, arrays, slices and error sets is listed in their own sections.

### 5.6 Evaluation order

- **Left to right, guaranteed.** Arguments (data, then context) are evaluated left to right before the call. A method
  call `p.m(a; c)` evaluates the receiver `p` first, then `a`, then `c`. Struct
  literal fields are evaluated in the order written in the literal, array literal elements left to right.
- **Assignment** is evaluated in this order:
  1. The target's address: any call or pointer read in it, left to right.
  2. For `op=`, the target's current value.
  3. The right side.
  4. The store.

  So `*pick() = compute();` calls `pick` before `compute`, and `x += f(&x);` adds `f`'s result to the value `x` had
  before the call, exactly like `x = x + f(&x);`.

### 5.7 Constant evaluation

Constant expressions (§4.3) are evaluated at compile time with exactly the runtime rules, including IEEE float
arithmetic, folding `f32` math in `f32`.

| Case in a constant | Result |
| --- | --- |
| Integer overflow from operators (`const X: u8 = 200 + 100;`) | Error |
| Division or `%` by zero | Error |
| Shift amount equal to or greater than the width | Error |
| `MIN / -1` | Overflow error |
| `MIN % -1` | `0` |
| A `usize` result above `u32` max, or an `isize` result outside `i32`'s range | Overflow error |
| `as!` integer truncation that changes the value (`300 as! u8`) | Warning: `constant truncated from 300 to 44` |
| `as!` truncation that doesn't change the value (`200 as! u8`) | Nothing |
| Float division by zero | Error |
| Float result overflows to `±inf`, or becomes `NaN` | Warning |
| Float → int `as!` that saturates or hits `NaN` | Warning |
| Float → int `as!` that only drops the fraction (`1.5 as! i32`) | Nothing |
| `f64 → f32` rounding (not to inf) | Nothing |
| Integer → float `as!` rounding (`16777217 as! f32`) | Nothing |

- The only way to get a `usize` constant above `u32` max, or an `isize` constant outside `i32`'s range, is `as!`.
  Arithmetic on such a constant is checked against the 64-bit range instead: `(5000000000 as! usize) + 1` is
  accepted, but `(4294967295 as! usize) + 1` is an error, since neither operand is above `u32` max.
- The same rule covers bitwise operators and shifts: `~(0 as usize)` and `(1 as usize) << 40` are overflow errors. A
  constant shift amount of 32 or more on a `usize` or `isize` is an error too, since either may be 32-bit.
- A float warning fires where `±inf` or `NaN` first appears: an operation or `f64 → f32` cast with finite (or
  non-`NaN`) operands. Later uses of that value don't warn again.
- Until associated constants exist, `1.0 / 0.0` in a constant is an error.
- **Untaken parts aren't folded:** if the left side of `&&`/`||` is constant and decides the result, if an `if`
  expression's condition is constant, or if a `match` expression's scrutinee is constant, the parts not taken are
  type-checked but not folded, so they raise no constant-expression error. With `const d: i32 = 0;`,
  `d != 0 && 10 / d > 1`, `if (d != 0) 10 / d else 0`, and `match (d) { 0 => 0, else => 10 / d }` are all accepted.

### 5.8 Places and assignment

- A **place** is a variable, a parameter, a global `const`, a field path, an element, or a dereference.
- `x = e;` is a statement, not an expression: `x = y = 3` is an error.
- Assigning to a place requires it to be writable: its root binding is a `var` (or the path goes through a `*T` or a
  `[T]`), and no `const` field lies along the path. The writability rules are in §8.2, §9 and §10.
- Assigning a whole struct requires the same struct type and **no `const` field anywhere inside the struct**,
  including in nested structs. Whole-array assignment requires a `var`.

### 5.9 Compound assignment

`+=  -=  *=  /=  %=  &=  |=  ^=  <<=  >>=`

- `x op= e` means exactly `x = x op e`, including wrapping, the division-by-zero trap, the `MIN / -1` guard, and the
  evaluation order of §5.6.
- The left side must be a writable place. Using it on a `const` or a parameter is an error.
- Same-type rule as the plain operator. Literals adapt (`x += 1` works for any integer type).
- It's a statement, not an expression: `a = b += 1` is an error.
- Like plain assignment, it doesn't count as a use of the variable for the unused-variable warning.
- No `++` / `--`.

### 5.10 Expression statements

An expression statement must be a call (including a builtin call), optionally under `try`, `catch` or postfix `!`
(§12): `f();`, `try f();`, `f() catch ...;`, `f()!;`. `a + b;` and `try a[i];` are errors. Ignoring a non-void return
value is allowed, with a warning (except for `@syscall_x86_64`, §14.1). Using a void call as a value is an error.

## 6. Control flow

### 6.1 `if` statement

```
if (x < 10) {
    y = 1;
} else if (x < 20) {
    y = 2;
} else {
    y = 3;
}
```

- Parentheses around the condition and braces around every branch are required. `if (c) return 1;` is an error.
- `else if` chains are allowed. `else` is optional.
- The condition must be `bool`.
- Each branch is its own scope. Names declared in a branch are gone after its `}`.
- The shadowing ban applies inside branches. Sibling branches may reuse a name, and code after the `if` may declare a
  name that was declared inside a branch.
- A statement starting with `if` is always the statement form.

### 6.2 `if` expression

```
var y: i32 = if (x == 5) 1 else 2;
var z: i32 = if (a) 1 else if (b) 2 else 3;
return if (n < 0) 0 else n;
```

- Parentheses required, **no braces**. Each branch is a single expression.
- `else` is required. Every branch must have the same type (with the conversions of §3.6 when there's an expected
  type).
- Allowed anywhere an expression is. It can't stand alone as a statement.
- It may appear in a constant expression if all its parts are constant (§5.7).

### 6.3 `while`

```
var i: i32;
while (i < 10) : (i += 1) {
    if (i == 2) { continue; }
    if (i == 8) { break; }
}

while (a < b) : (a += 1, b -= 1) { }
while (running) { }
```

- Parentheses around the condition and braces around the body are required.
- The condition must be `bool`. It's checked before every iteration, so the body may run zero times.
- The step `: (...)` is optional. It holds comma-separated assignments (plain or compound) only, with no calls or
  declarations. A bare call isn't a step item, but a right-hand side may contain calls: `: (i += next(i))`. A
  trailing comma gets the usual warning; an empty `: ()` is an error.
- The step runs after each iteration and after `continue`, but **not** after `break`.
- Loop variables must be declared before the loop. Nothing is declared implicitly.
- The body is a scope. Variables declared in it are fresh and default-initialized on every iteration.
- `while` is not an expression.

### 6.4 `break` and `continue`

- Both act on the innermost loop only, including from inside a `match` arm or a `catch` arm. Using either outside a
  loop is a compile error.
- No labels and no values.

### 6.5 `match`

`match` works on integers, chars, `bool`, enums (§8.1) and error values (§12.1), as a statement and as an expression.

```
match (code) {
    0 => ok = true,
    1 | 2 | 3 => { retries += 1; ok = false; },
    10..20 => @debug(code),
    'A'..='Z' => {}
    else => return 1,
}

var y: i32 = match (x) { 0 => 10, 1 | 2 => 20, else => 0 };
return match (c) { true => 1, false => 0 };
```

**Both forms:**

- `match (expr) { arms }`. Parentheses around the scrutinee are required.
- The scrutinee is evaluated **exactly once**, before any pattern is checked.
- Each arm is `patterns => body`. **Exactly one arm runs**, then the `match` ends. There is no fallthrough and no
  `break` to end an arm.
- The comma after the last arm is optional.

**Statement form:**

- A statement that starts with `match` is always the statement form.
- An arm body is a block `{ ... }`, which is its own scope (`{}` means "do nothing", and the comma after a block arm is
  optional), or a **single simple statement** followed by a comma: an assignment, a compound assignment, a call
  (including `@debug`), a call under `try`, `catch` or postfix `!` (`try f()`, `f() catch 0`, `f() catch (e) { }`,
  `f()!`), a `try` assignment (`try x += 1`), `return`, `break`, or `continue`. Anything else (`var`, `if`, `while`, a
  nested `match`, `defer`) needs a block.

**Expression form:**

- Each arm body is a **single expression**: no blocks, no statements.
- The arm's value is the value of the `match`. Every arm must have the same type, and literals take that type.
- Commas separate arms.
- Allowed anywhere an expression is. It can't stand alone as a statement.
- It's a constant expression if the scrutinee and the selected arm are constant (§5.7).

**Patterns:**

| Pattern | Example | Notes |
| --- | --- | --- |
| Literal | `0`, `-5`, `'A'`, `true` | Takes the scrutinee's type and must fit it |
| Global `const` | `MAX_RETRIES` | Its type must equal the scrutinee's type |
| Enum variant | `Color::Red`, `geo::Color::Red` | Qualified (§8.1) |
| Inclusive range | `3..=9`, `'a'..='z'` | Both ends included. Requires low ≤ high |
| Exclusive range | `10..20` | 10 through 19. Requires low < high (so `3..3` is an error) |
| Alternatives | `1 \| 2 \| 5..=9` | Any of the listed patterns. `\|` here always means alternation |
| Catch-all | `else` | Must be the last arm. At most one |

- Range ends are literals or global consts of the scrutinee's type.
- A char literal pattern is a `u8`, so it only matches a `u8` scrutinee: `'A'` on an `i32` is an error.
- A pattern is never an expression: `A | B` is two alternatives, not a computed value.
- `bool` scrutinees accept only `true`, `false`, and `else`. Ranges on `bool` are an error, and so is a `bool` global
  const used as a pattern.
- **Floats can't be matched** (compile error). Cast first: `match (f as! i64) { ... }`.
- Structs, arrays, slices and pointers can't be matched.

**Static rules:**

1. **Exhaustive:** every possible value must be covered, by the arms or by `else`.
   - `bool`: `true` and `false` together are exhaustive.
   - Integers and chars: the union of all patterns must cover the type's full range, or there must be an `else`. For
     example, `0..=255` alone is exhaustive for `u8`.
   - `usize` and `isize` scrutinees always need `else` (no portable pattern reaches the 64-bit limits).
   - The error names an uncovered value: `match is not exhaustive: 7 not covered`.
2. **No overlap:** two patterns (in different arms, or within one arm's alternatives) that share any value are a
   compile error, naming the value. (Error patterns are the exception, §12.1.)
3. **Unreachable `else`:** if the explicit patterns are already exhaustive, an `else` arm gets an unreachable-code
   warning.
4. **Empty `match`** (no arms) is an error.

### 6.6 `defer` and `errdefer`

```
defer heap::deinit(&gpa);
defer {
    heap::free(a_bytes; &gpa);
    heap::free(b_bytes; &gpa);
}
errdefer heap::free(bytes; a);
```

**`defer stmt;` / `defer { ... }`:**

- **Registered when reached.** If execution never gets to the `defer`, it never runs. Cleanup goes *after* the line
  that acquires the resource.
- **Runs when the enclosing block is left**, by any path: falling off the end, `return`, `break`, `continue`, a `try`
  passing an error on, or a `catch` arm leaving.
- **Reverse order:** within a block, the last registered runs first. On a `return`, every active block's defers run,
  innermost block first.
- **Not on traps:** a trap is termination; nothing runs.
- **Evaluated when it runs**, not when registered: `defer @debug(x);` prints `x`'s value at exit.
- **`return expr;`** evaluates `expr` first, then runs the defers, then returns. A defer can't change the returned
  value.
- **In loops:** the body is a block, so a `defer` in it runs at the end of **every iteration** (including on
  `continue` and `break`).

**`errdefer stmt;` / `errdefer { ... }`:**

- Same registration and order rules, but it runs **only when the function returns an error**:
  `return SomeError::X;`, an error-typed `return e;`, or a `try` passing an error on.
- A block left normally (falling through, `break`, `continue`, a successful `return`) drops its `errdefer`s without
  running them.
- Only allowed in functions returning an error union (`!T`, `E!T`), including `run` (§7.4).

**What deferred code can contain:**

- Any statements, **except** ones that leave it: no `return`, `break`, or `continue` reaching outside the deferred
  code, no `try`, and no nested `defer`/`errdefer`.
- Calls returning `!T` must be handled inside (with `catch` or postfix `!`). Deferred code can't fail outward.

### 6.7 Return analysis and unreachable code

A non-void function must return on every path, checked at compile time:

- An `if` without `else` never counts as returning. An `if`/`else if`/`else` counts only if every branch returns.
- A `match` statement counts as returning if every arm returns (it's always exhaustive).
- `return if (c) 1 else 2;` and `return match (x) { ... };` are single returns and count.
- A literal `while (true)` with no `break` never falls through. Code after it is unreachable, and no fallback
  `return` is needed after it.
- Any other `while` may run zero times, so it never counts as returning.

**Unreachable code** after `return`, `break`, or `continue`, or after a `while (true)` with no `break`, gets a
warning. It is still checked for errors, but generates no code. Unreachable-code analysis treats each `match` arm
as its own path.

**Unconditional recursion:** a function gets a warning when **every** path recurses: it calls itself, and no path
from the entry reaches a `return` or the closing `}` without passing a self-call. The warning points at the first
self-call in source order. A self-call in a `while` condition counts, since the condition runs at least once; one in
a loop body or step doesn't. A self-call on the right of `&&` or `||` is conditional: `return b && f(b);` gets no
warning. Each `match` arm is its own path.

## 7. Functions

### 7.1 Declaration

```
fn add(a: i32, b: i32) -> i32 {
    return a + b;
}

fn nothing() -> void {
    return;                     // optional early exit
}
```

- Functions are declared with `fn` and always state a return type.
- Parameters are immutable. Copy into a `var` to modify.
- No nested functions, no overloading. Duplicate function names are an error. A parameter may not share a
  function's name.
- A function may be generic (§13.1) and may have context parameters (§7.3).

### 7.2 Calls and returns

- Functions may be called before they are declared, from any module that can see them.
- Wrong argument count or type is an error; no implicit conversions beyond §3.6.
- `return expr;` in a void function is an error. A void function may use bare `return;` or fall off the end.
- Return analysis is in §6.7, error-union returns in §12.2.
- Recursion is allowed.

### 7.3 Context parameters

A function can split its parameters into **data** and **context** (resources it uses, such as an allocator) with `;`:

```
fn make_points(n: usize; a: *heap::Allocator) -> ![Point] { ... }

const pts: [Point] = try make_points(10; &gpa);
```

- **Declaration:** `fn name(data params; context params)`. The data group may be empty: `fn f(; a: *heap::Allocator)`.
  The context group can't be: `fn f(a: i32;)` and `f(1;)` are errors. One `;` at most. `type` parameters go first in
  the data group.
- **Call:** a function with a context group must be called with `;` and exactly its context arguments (`f(x; &gpa)`).
  Calling it without the group, or passing a group to a function without one, is an error.
- Context parameters otherwise behave like ordinary parameters (immutable, any type, evaluated left to right after the
  data arguments).
- **Convention:** the context group is for allocators (and, later, similar resources). The compiler doesn't enforce
  this.

### 7.4 Entry point: `run`

```
run main() -> u8 {
    return 0;
}
```

- Exactly one `run` per program, in the **root file** (the file given to `vzc`); zero or two is an error, and a `run`
  in any imported module is an error. Another module may import the root file; its `run` is fine.
- Its name follows the function naming rule.
- `run` takes no parameters of either kind, can't be `pub`, can't be generic, and can't be called.

| `run` returns | Exit code |
| --- | --- |
| `-> u8` | the returned value |
| `-> !u8` | the value; an escaping error goes to the unhandled-error hook (exit 1, §15.4) |
| `-> void` | 0 |
| `-> !void` | 0; an escaping error goes to the unhandled-error hook (exit 1) |

An explicit error set is allowed too (`run main() -> E!u8`).

## 8. Enums and structs

### 8.1 Enums

```
enum Color: u8 {
    Red,            // 0
    Green = 5,      // 5
    Blue,           // 6
    default Red,
}

enum Mode: u8 { Read, Write }   // no default

var c: Color;                          // Color::Red (the default)
var m: Mode = Mode::Write;             // required: Mode has no default
var code: u8 = Color::Green as u8;     // 5
```

**Declaration:**

- `enum Name: T { variants }`. **The backing type `T` is required** and must be an unsigned integer (`u8`, `u16`,
  `u32`, `u64`, `usize`).
- Top level only, `pub`-able.
- At least one variant. Duplicate variant names are an error.

**Values:**

- Each variant is stored as an integer of the backing type.
- The first variant is `0` unless given a value, and each later variant is the previous one plus 1.
- `Variant = N` sets the value explicitly. `N` is a constant expression of the backing type, and counting continues
  from it.
- A value that doesn't fit the backing type is an error (including auto-counting past its maximum).
- Two variants with the same value are an error.

**`default`:**

- `default Variant,` marks the value an uninitialized enum variable or field starts with.
- Optional. At most one, it must be the last entry, and it must name a declared variant.
- Without a default, every enum variable and every enum struct field must be explicitly initialized.

**Use:**

- Variants are always written qualified, with the name of the enum that declares them: `Color::Red`,
  `geo::Color::Red`. Not through an alias or a type parameter.
- Operators: only `==` and `!=`, and both sides must be the same enum type. No arithmetic, no ordering.
- Casts: §3.6. An enum cast to its own type gets the redundant-cast warning.
- Allowed in global `const`s, parameters, return types, and struct fields. Enums copy like integers.

**`match` on enums:**

```
match (c) {
    Color::Red => @debug(1),
    Color::Green | Color::Blue => @debug(2),
}
```

- Patterns are qualified variants, with `|` for alternatives. Ranges on enums are an error.
- A global const of the enum's type is also a pattern. It counts as the variant it names, so
  `const M: Mode = Mode::Read;` and `Mode::Read` in the same match are a duplicate.
- Listing every variant is exhaustive, so no `else` is needed. An `else` after every variant is listed gets the
  unreachable-code warning. Missing variants without an `else` is an error, and the message names one missing variant.

### 8.2 Structs

```
struct Point {
    x: i32,
    y: i32 = 7,
}

struct Server {
    port: const u16 = 8080,    // const field with a default
    id: const u32,             // const field, required in every literal
    mode: Mode,                // enum without default: required in every literal
    origin: Point,
}

var p: Point = Point { x: 1 };                         // y = 7
var s: Server = Server { id: 1, mode: Mode::Read };    // port = 8080, origin = Point { x: 0, y: 7 }
p.x = 10;
s.origin.x += 1;
```

**Declaration:**

- `struct Name { field: T, ... }`. Top level only, `pub`-able. A struct may be generic (§13.4). Its body may also
  declare functions (§8.3).
- At least one field (an empty struct is an error, even one with functions). Duplicate field names are an error.
- A field is private to its file unless marked `pub`: `pub line: u32` (§11.5).
- `field: T = expr` gives a default. `expr` is a constant expression of type `T`.
- `field: const T` makes the field immutable after creation. It may also have a default (`: const T = expr`).
- Field types: any type except `void`, `type` and error unions.
- **A struct may not contain itself by value**, directly or through other structs or arrays (infinite size). The
  error reports the cycle. A pointer or slice to its own type (`next: *Node`) is fine.

**Literals:**

- `Name { field: expr, ... }`. The type name is always written, fields are named, in any order.
- Each field at most once. An unknown field is an error.
- An omitted field gets its default. If it has none:
  - integer, float, `bool`: zero
  - enum: the enum's `default`. **Error** if the enum has none.
  - struct: that struct's own omitted-field rules, applied recursively
  - array: each element by the same rules; slice: empty
  - `const` field, pointer field, error-set field with no default: **error**, it must be written
- `var p: Point;` (no initializer) means `Point {}`, so it's allowed only if every field can be filled by those rules.
- Outside its file, a struct with any private field can't be built by a literal, even if the private fields have
  defaults: `cannot build Lexer here: field 'pos' is private`. Building one implicitly counts too: `var s: S;`, an
  omitted field of type `S`, and an array of `S` filled by default are the same error. `undef`, copies and function
  results are fine. Such a struct is made with an associated function (§8.3), like `Lexer::new(...)`.

**Access and mutation:**

- `p.x` reads a field, and chains work (`s.origin.x`). Any struct value can be read from, including a call result or a
  literal (`make().x`). A field of a constant struct is a constant (`ORIGIN.x`).
- Assigning to a field (`p.x = ...`, `p.x += ...`) requires the root binding to be a `var` (or a `*T` deref, §9.3) and
  no `const` field anywhere along the path.
- A `const` binding or a parameter of struct type is fully immutable, fields included.
- Assigning a whole struct follows §5.8.

**Copies:** assignment, passing an argument, and returning a struct all **copy the whole struct**. The convention is
to pass structs by pointer: `*const S` to read, `*S` to modify. The compiler doesn't enforce this.

**Not allowed on structs:** `==`, `!=`, and every other operator (compare fields yourself), casts, `match`.

**Other:**

- Struct values are allowed in global `const`s when the literal is a constant expression.
- **Layout:** fields are stored in declared order with C-style alignment padding. The compiler never reorders fields.

### 8.3 Functions in structs

```
pub struct Lexer {
    src: [const u8],                          // private to this file
    pos: usize,                               // private
    pub line: u32,                            // public

    pub fn new(src: [const u8]) -> Self {     // no self: called as Lexer::new(...)
        return Self { src: src, pos: 0, line: 1 };
    }

    pub fn peek(const self) -> u8 {           // self: *const Self, read only
        return *self.src[*self.pos];
    }

    pub fn advance(self) -> void {            // self: *Self, may modify
        *self.pos += 1;
    }

    fn at_end(const self) -> bool {           // private helper
        return *self.pos == *self.src.len();
    }
}

var lx: Lexer = Lexer::new(text);
const p: *Lexer = &lx;
p.advance();
const c: u8 = p.peek();
```

**Declaration:**

- A struct body holds its **fields first, then its functions**, so the whole layout reads at the top (fields are never
  reordered, §8.2). Mixing is allowed, but a field after a function gets a warning: `field 'used' after a function; put
  fields first so the layout reads in one place`.
- Fields end in `,`. A function needs no separator.
- A function in a struct follows every rule for top-level functions (§7): return type always written, generics,
  context parameters, error unions, and the function naming rule. It may not share a name with a field of the same
  struct, or with another function in it. `run` can't be in a struct: `'run' must be at the top level`.
- In a generic struct, the struct's type parameters are in scope in its functions: `struct List(T: type) { ...
  fn push(self, x: T) -> !void }`.
- Functions on enums, error sets and built-in types don't exist.

**`Self` and `self`** (both keywords):

- **`Self`** is the enclosing struct's type, anywhere inside its body: field types (`next: *Self`), signatures, bodies,
  literals (`Self { ... }`) and paths (`Self::new()`). In a generic struct it's the instance: in `List(T)`, `Self` is
  `List(T)`. Outside a struct body it's an error: `'Self' is only valid inside a struct body`.
- **`self`** may appear only as the **first parameter** of a function in a struct body, written bare. Anywhere else:
  `'self' must be the first parameter of a function in a struct`.

| Written | Means | May modify the struct |
| --- | --- | --- |
| `self` | `self: *Self` | Yes |
| `const self` | `self: *const Self` | No |

- An unused `self` gets no warning (§4.2).
- There's **no by-value `self`**: a copy hidden in the signature would break design rule 7. A function that wants a
  copy takes a normal parameter.
- Inside the body `self` is an ordinary pointer parameter: immutable, and field access goes through it as everywhere
  else, `*self.pos` (§9.3). `self.pos` is an error, since there's no auto-dereference.
- The escape rule (§9.5) applies unchanged. Returning `self` is fine: it points at the caller's memory.

**Calling:**

| Function | Call form |
| --- | --- |
| Has `self` (a **method**) | `p.name(args)`, where `p` is a pointer to the struct |
| No `self` (an **associated function**) | `Type::name(args)`, also `mod::Type::name(args)` |

- `Type` may be a generic instance (`List(i32)::new()`, `geo::List(i32)::new()`), an alias (`INTS::new()` with
  `const INTS: type = List(i32);`), or `Self` inside the struct body. A variant still can't follow an alias (§13.5).
- Inside a struct's functions, another function of the same struct is called qualified, `Self::helper()` or
  `Lexer::helper()`, or as a method. A bare `helper()` is a top-level function, as everywhere else.
- **Method calls need a pointer.** With `p: *S`, `p.name()` works for both `self` and `const self` methods. With
  `p: *const S`, only `const self` methods can be called: `'advance' modifies the struct, but 'p' is a *const Lexer`.
- **No auto-ref:** a method call on a struct **value** is an error: `'advance' takes a pointer; call it as
  (&lx).advance()`.
- A method call is a postfix form, so it chains: `p.next().kind`. Prefix `&` still takes the whole postfix chain, so
  `&lx.advance()` means `&(lx.advance())`, which is why the receiver needs parentheses.
- **A method is just a function:** `Lexer::advance(p)` also works, passing the receiver as the first argument.
- Context parameters work as usual: `list.push(x; &gpa)`. The receiver is evaluated first, then the data arguments,
  then the context arguments (§5.6).
- `try p.parse()` and `p.parse() catch ...` work as for any call.
- A struct function can't be used as a value.
- `.len()` and `.ptr()` stay built in for arrays and slices. A struct may define its own `len`, called as a method.

**Generics:** each instance of a generic struct gets its own copy of every function, checked when used (§13.3), like
a generic function.

**Visibility:** a struct function is private to its file unless declared `pub fn` (§11.5).

### 8.4 Constant cycles

Enum values, field defaults and global consts may refer to each other: an enum value or field default may use global
consts, other enums' variants, and fields of constant structs. A cycle through any of them is an error, as between
global consts.

## 9. Pointers

```
struct Rect { w: f64, h: f64 }

fn grow(r: *Rect, by: f64) -> void {
    *r.w += by;            // (*r).w
    *r.h += by;
}

fn area(r: *const Rect) -> f64 {
    return *r.w * *r.h;    // (*r).w times (*r).h
}

run main() -> u8 {
    var box: Rect = Rect { w: 2.0, h: 3.0 };
    grow(&box, 1.0);
    @debug(area(&box));    // 12.0
    return 0;
}
```

### 9.1 Pointer types

| Type | Meaning |
| --- | --- |
| `*T` | Address of a `T`. You can read and write through it. |
| `*const T` | Address of a `T`. You can only read through it. |

Whether the pointer *variable itself* can be repointed comes from its binding:

| Declaration | Repoint `p`? | Write through `p`? |
| --- | --- | --- |
| `var p: *i32` | yes | yes |
| `var p: *const i32` | yes | no |
| `const p: *i32` | no | yes |
| `const p: *const i32` | no | no |

- `T` can be any type, including another pointer (`**i32`, `*const *i32`) or an array (`*[i32, 3]`), except `void`.
- There's no `const *T` form. Binding const-ness is always `var`/`const`.
- `*T` converts to `*const T` implicitly (§3.6). `*const T` → `*T` is an error, except through `as!`.

### 9.2 Taking an address: `&`

- `&place` gives the address of a place (§5.8): a variable, a parameter, a global `const`, a field path
  (`&s.origin.x`, `&ORIGIN.x`), an element (`&a[i]`), or a dereference (`&*p.x`).
- The result is `*T` if the place is writable: a `var`, or a non-`const` field or element reached through a `var`, a
  `*T` or a `[T]`. Otherwise it's `*const T`: a `const` binding (local or global), a parameter, a `const` field, or
  anything reached through a `*const T` or `[const T]`.
- `&` of a non-place (`&5`, `&f()`, `&(a + b)`, `&Point { x: 1 }`, `&f()[i]`) is an error.
- `&` isn't allowed in a constant expression.

### 9.3 Dereferencing: prefix `*`

`*p` is the pointee: readable always, assignable only if `p` is a `*T`.

| Written | Means |
| --- | --- |
| `*p` | the value `p` points to |
| `*p.x` | `(*p).x`, field `x` of the pointee |
| `*p.x.y` | `(*p).x.y` |
| `*f().x` | `(*f()).x` |
| `*p[i]` | `(*p)[i]` |
| `*p.len()` | `(*p).len()` |
| `*(s.ptr)` | deref the pointer stored in field `ptr` of struct `s` (parens required) |
| `*(*a.next).value` | `a`'s next node's value |
| `**pp` | deref twice |
| `a * *p` | `a` times the pointee (binary `*`, then prefix `*`) |

- Assigning through a pointer (`*p = v;`, `*p.x = v;`, `*p.x += v;`) requires `*T` all the way: the pointer being
  dereferenced must be a `*T`, and no field after it may be `const`.
- Each `*` decides on its own, from the type of the pointer it dereferences. With `pp: *const *i32`, `*pp = q;` is an
  error but `**pp = 5;` is allowed, because `*pp` is a `*i32`.
- Whole-struct assignment through a pointer (`*p = q;`) follows §5.8.
- **No auto-dereference:** `p.x` where `p` is a pointer is an error. The message suggests `*p.x`.

### 9.4 No null

- A pointer always points at something. **There's no null and no default value for pointers.**
- So a pointer variable must be initialized (`var p: *i32;` is an error), and a pointer struct field must be written
  in every literal.
- `var s: S;` is an error if `S` has a pointer field anywhere inside.
- Pointer-typed global `const`s and pointer field defaults are not allowed.
- A struct may contain a pointer to its own type (`next: *Node`). (Without optionals there's no way to end such a
  chain yet.)

### 9.5 Dangling pointers

- Returning the address of a local variable or parameter, or of any field or element of one, is a **compile error**:
  `return &x;`, `return &s.inner;`. This covers `.ptr()` (`cannot return a pointer into local 'a'`) and slices of
  local arrays (§10.2).
- Subtler cases (storing `&x` in a struct and returning the struct, for example) are the programmer's
  responsibility. There's no borrow checker.

### 9.6 Operations

- `==` and `!=` compare addresses. Both sides must be pointers to the same `T` (`*T` vs `*const T` is fine).
- No ordering (`<`), no arithmetic.
- Casts: §3.6.
- Pointers copy like integers (assigning one copies the address, not the pointee).

## 10. Arrays, slices and strings

```
fn sum(xs: [const i32]) -> i32 {
    var total: i32;
    var i: usize;
    while (i < xs.len()) : (i += 1) {
        total += xs[i];
    }
    return total;
}

run main() -> u8 {
    var nums: [i32, 6] = [4, 8, 15, 16, 23, 42];
    var zeros: [i32, 100] = [0, ..];
    const msg: [const u8] = "hello\n";
    @debug(sum(nums[..]));      // 108
    @debug(sum(nums[1..3]));    // 23
    @debug(msg.len());          // 6
    return 0;
}
```

Everything here lives in static data or on the stack; the language has no heap.

### 10.1 Arrays

**Type:** `[T, N]`: `N` elements of type `T`, stored inline.

- `N` is a constant expression of type `usize`. `N` must be at least 1.
- `T` can be any type except `void`: `[[i32, 3], 4]` (4 rows of 3), `[Point, 8]`, `[*i32, 2]`.
- `[const T, N]` is an error: whether the elements can change comes from the binding.
- **`[T, _]`** counts the elements of the initializer: `var a: [i32, _] = [4, 8, 15];` is `[i32, 3]`. Only with an
  array literal initializer (not a fill literal), and only at the outermost level (`[[i32, _], 2]` is an error). `_`
  is an error anywhere else: a parameter, field or return type, and a `var` with no initializer or with `= undef`.

**Literals:**

- `[e1, e2, ..., eN]` must list **exactly** `N` elements.
- `[v, ..]` (fill) sets every element to `v`. `v` is evaluated once. Only this single-value form exists: `[a, b, ..]`
  is an error.
- `[]` is an error.
- An array literal needs its type from context (annotation, parameter, field, return type) unless inferred (§4.4).
  Literal elements take the element type.

**Default value:** every element gets `T`'s default (§4.2). If `T` has none, an initializer is required.

**Indexing:** `a[i]`

- `i` must be `usize`. Integer literals adapt; other integer types need `as usize`.
- `a[i]` is a place: `a[i] = v`, `a[i] += v`, `&a[i]` all work when the array is writable (same writability rules as
  struct fields).
- **Bounds:** an index known at compile time that's out of range is a **compile error**. Otherwise it's checked at
  runtime and **traps** (`index out of bounds: index 7, length 6`). Only an array's length is known at compile time; a
  slice's, a string literal's included, is checked at runtime. Under `try`/`catch` an out-of-bounds index fails with
  `Fault::OutOfBounds` instead (§12.3).
- Chains: `grid[r][c]`, `s.items[2].x`, `*p.items[i]`.
- An element of an array returned by a call can be read (`f()[i]`), but not assigned or have its address taken: it's a
  temporary.

**Length:** `a.len()` is the constant `N` as a `usize`. If the expression before `.len()` contains a call, the call
still runs, and the result is `N` but not a constant. The length comes from the type alone: `X.len()` on a global
`const` array, or on a field or element of one (`G.rows.len()`, `G.rows[1].len()`), never evaluates `X`, so `X`'s value
may depend on that length.

**Values:** arrays copy every element on assignment, passing, and returning. (Convention: pass a pointer or a slice.)
A `const` array is fully immutable.

**Not allowed:** `==`, `!=`, any operator, casts, `match` on an array.

**Other:** global `const` arrays are allowed (`&` of one gives `*const`).

### 10.2 Slices

A slice is a **pointer plus a length** that views a run of elements somewhere else. It never owns or copies the data.

**Types:** `[T]` (elements writable) and `[const T]` (read-only). An array type has a comma (`[T, N]`); a slice type
doesn't.

**Making a slice:** slice an array, a pointer to an array, or another slice:

| Expression | Elements |
| --- | --- |
| `x[lo..hi]` | `lo` through `hi - 1` |
| `x[lo..=hi]` | `lo` through `hi` |
| `x[..]` | all |
| `x[lo..]` | `lo` through the end |
| `x[..hi]` | start through `hi - 1` |
| `x[..=hi]` | start through `hi` |

- `lo` and `hi` are `usize`. Requires `lo <= hi <= len` (for `..=`, `hi < len`). Known at compile time: a compile error
  if violated. Otherwise a runtime trap, or `Fault::OutOfBounds` under `try`/`catch`. `x[3..3]` is a valid empty
  slice. The trap message shows the range as written, with a missing start as 0 and a missing end as the length:
  `slice out of bounds: range 2..9, length 6` (or `range 0..=6` for `..=`).
- Slicing an **array** requires a place (a variable, field, element, or deref), the same as `&`. `f()[..]` on a
  returned array is an error.
- **Writability** follows the source: slicing a `var` array, a `[T]`, or an array through a `*T` gives `[T]`. Slicing a
  `const` array, a by-value array parameter, a `[const T]`, or an array through a `*const T` gives `[const T]`. Slicing
  a `[T]` parameter gives `[T]`: the binding of a slice never matters, only its type.
- An array never becomes a slice implicitly: write `nums[..]`.
- `[T]` converts to `[const T]` implicitly (§3.6). `[const T]` → `[T]` is always an error.
- `@slice_from` and `@bytes_as` also make slices (§14.4).

**Using a slice:**

- `s[i]` indexes (`usize`, runtime trap when out of range). An element of a slice is a place wherever the slice comes
  from. Writing `s[i] = v` requires `[T]`.
- `s.len()` is the stored length (`usize`, runtime).
- Copying a slice copies only the pointer and length. Two slices of the same array see each other's writes.

**Default value:** `var s: [i32];` is an **empty slice** (length 0). Any index traps. Slice fields default to empty too.

**Dangling:** returning a slice of a local array or of a by-value array parameter is a **compile error**
(`return buf[..];`).

**Global consts:** a slice-typed global `const` may be a string literal or a slice of a global `const` array. The same
forms may be a slice field's default (`name: [const u8] = "anon"`). A constant expression can't read a slice's length
or elements, and can slice only a global `const` array, by its name.

**Not allowed:** `==`, `!=`, any operator, casts, `match` on a slice.

### 10.3 `.ptr()`

- `a.ptr()` / `s.ptr()` returns a pointer to the first element: `*T` if the elements are writable (same rule as
  `&a[0]`), otherwise `*const T`.
- On an empty slice it returns the slice's (valid but unused) pointer. Don't read through it.
- On an array it requires a place (like `&`): `f().ptr()` on a returned array is an error.
- Like `.len()`, it's part of the type: no import, no hidden code (it reads the stored pointer).
- It makes a pointer, so it isn't allowed in a constant expression.
- On a pointer to an array or slice there's no auto-dereference: `(*p).ptr()`. `*a.ptr()` parses as `(*a).ptr()`, so
  read the first element with `*(a.ptr())`.

### 10.4 Strings

- `"hello"` has type `[const u8]`. There's no separate string type.
- The bytes are stored in read-only static data, **followed by a hidden `\0`** for C compatibility. `.len()` doesn't
  count it (`"hello".len()` is 5).
- A string literal lives for the whole program, so returning one from a function is fine.
- The bytes of a string literal are copied as written, and `.len()` counts bytes (`"héllo".len()` is 6).
- No string concatenation, comparison, or formatting in the language. That's stdlib work.

## 11. Modules

**One file = one module.** `use` brings in a stdlib module, one of your files, or a whole directory of files. Everything
is private unless marked `pub`. The whole program still compiles into **one binary**.

```
// main.vz
use stdio as io;
use "./geo.vz";
use "./geo.vz"::distance;
use "./shapes/*";

run main() -> u8 {
    const a: geo::Point = geo::Point { x: 0.0, y: 0.0 };
    const b: geo::Point = geo::Point { x: 3.0, y: 4.0 };
    @debug(distance(&a, &b));                 // 5.0
    @debug(shapes::square::area(2.0));        // 4.0
    return 0;
}

// geo.vz
pub struct Point { x: f64, y: f64 }

pub fn distance(a: *const Point, b: *const Point) -> f64 {
    const dx: f64 = *b.x - *a.x;
    const dy: f64 = *b.y - *a.y;
    return sqrt_approx(dx * dx + dy * dy);
}

fn sqrt_approx(v: f64) -> f64 { ... }       // private: not visible outside geo.vz
```

### 11.1 `use` forms

| Form | Binds |
| --- | --- |
| `use stdio;` | `stdio::` |
| `use stdio as io;` | `io::` |
| `use stdio::fileio;` | `fileio::` (nested stdlib module) |
| `use stdio::fileio as fio;` | `fio::` |
| `use stdio::print;` | `print` (a single item) |
| `use stdio::{print, read as rd};` | `print`, `rd` |
| `use "./a.vz";` | `a::` |
| `use "./a.vz" as m;` | `m::` |
| `use "./a.vz"::func;` | `func` |
| `use "./a.vz"::{func, Point as Pt};` | `func`, `Pt` |
| `use "./dir/*";` | `dir::x::`, `dir::y::` (one module per `.vz` file directly in `dir/`) |
| `use "./dir/*" as d;` | `d::x::`, `d::y::` |
| `use "./dir/*"::{x, y as yfile};` | `x::`, `yfile::` |
| `use "./dir/*"::*;` | `x::`, `y::` (every file in `dir/`) |

- **Stdlib** modules are written as bare paths (`stdio`, `stdio::fileio`). **Your files** are quoted paths.
- An item import (`::func`, `::{...}`) binds the item itself, so it's used without a prefix.
- `::*` exists **only** for directory imports. Importing all items of a module with `::*` is not allowed.
- `as` renames whatever the form binds. The new name follows the naming rule of what it names: a module or directory
  takes the function rule, and an item the rule of its kind (so `Point as P` is an error).

### 11.2 Paths

- Quoted paths are **relative to the file containing the `use`**, not to where `vzc` is run. `../` is allowed. Absolute
  paths are an error.
- A quoted path must start with `./` or `../`: `"a.vz"` is an error.
- A file path must end in `.vz` and exist.
- `"./dir/*"` loads the `.vz` files **directly** in `dir/`. Subdirectories are not included; import them with their own
  `use` (`use "./dir/sub/*";`). Other file types are ignored. A directory with no `.vz` files is an error.
- `"./dir/*"::{x, y}` loads only the files it names. The other forms load every `.vz` file in the directory.
- The same file reached through different paths is the same module (resolved by its real path).

### 11.3 Module names

- A file's module name is its file name without `.vz`. A directory's name is its last path segment.
- Module names follow the function naming rule. A file or directory whose name doesn't fit can only be imported with
  `as`. Keywords don't fit. `"./*"` and `"../*"` name the directory `.` or `..`, so they need `as`.
- In `use "./dir/*";` and `use "./dir/*"::*;`, a file in `dir/` whose name doesn't fit is an error at the `use`. Import
  it on its own with `as`, or pick the other files with `::{...}`.

### 11.4 Stdlib location

- `VIZ_STD` (environment variable) if set. Otherwise the `std/` folder of the Viz repo, with its path baked into `vzc`
  at build time.
- `stdio` maps to `<std>/stdio.vz`, and `stdio::fileio` maps to `<std>/stdio/fileio.vz`.
- In `use stdio::fileio;`, `fileio` resolves to a submodule if `<std>/stdio/fileio.vz` exists, otherwise to a `pub` item
  of `stdio`. If **both** exist, it's an error (ambiguous).
- The same rule applies to each name in `use stdio::{a, b};`, and at any depth: in `use a::b::c;`, `c` is
  `<std>/a/b/c.vz` or a `pub` item of `<std>/a/b.vz`.

### 11.5 Visibility: `pub`

- `pub` means **visible outside the file the item is declared in**. It can mark a top-level `fn`, `struct`, `enum`,
  `error` set, or global `const` (including a type alias), and a struct's fields and functions. Everything without
  `pub` is private to its file. `run` can't be `pub`.
- **A struct's fields and functions are private unless marked `pub`** (`pub line: u32`, `pub fn new(...)`). A `pub`
  enum's or error set's variants are all public.
- Inside the declaring file everything is visible: any code in the file can use private fields and functions, not only
  the struct's own functions.
- Outside the file, a private field can't be read, written, or named in a struct literal (`field 'pos' of Lexer is
  private`), and a private struct function can't be called. A struct with a private field can't be built outside its
  file at all (§8.2).
- `pub` on a field or function of a non-`pub` struct is allowed and has no effect, since the struct itself can't be
  reached. It gets no warning.
- **Only `pub` items can be imported or reached through `module::`.** Anything else is an error that names the item as
  private.
- A `pub` function, `pub const`, or `pub` field or `pub fn` of a `pub` struct may not use a **private type** in its
  signature or type. Error.
- `@debug` prints every field, private ones included. Privacy doesn't change `@sizeof`, `@alignof` or layout.

### 11.6 Using imported names

- Qualified paths work everywhere a name does: `io::print(...)`, `geo::Point { x: 1.0, y: 2.0 }`, `var p: geo::Point`,
  `geo::Color::Red`, `dir::x::f()`, in `match` patterns and constant expressions.
- An imported item behaves exactly like a local declaration of that name.

### 11.7 Rules

1. **Placement:** `use` is allowed anywhere at the top level (never inside a function). A `use` that comes after any
   declaration gets a **warning** suggesting the top of the file.
2. **Collisions are errors:** two imports binding the same name, or an import binding a name the file also declares.
   Names brought in by `::*` count. The names a file's imports bind are top-level names of that file (§4.1), so a local
   or parameter with one of those names is a shadowing error too.
3. **Unused imports** get a warning (a module or item that's never referenced). Each file that `::*` brings in and
   that's never referenced gets its own warning, naming the file.
4. **Cycles are allowed:** modules may import each other. Every file is loaded and parsed once. Constant and type cycles
   across modules are still reported.
5. **No re-exports:** a module exports only what it declares itself.

## 12. Errors

Every failure in Viz is recoverable. There are two channels:

| Channel | For | Mechanism |
| --- | --- | --- |
| **Return** | Failures you handle | Error unions `!T`, `try`, `catch` |
| **Termination** | Failures you've asserted can't happen | Traps: bare faulting operations, postfix `!` |

**You choose the channel at each operation.** A bare `a[i]` traps if out of bounds, `try a[i]` returns the error to
your caller, and `a[i] catch 0` handles it on the spot. Nothing fails invisibly, and no error leaves a function
unmarked.

```
error FileError { NotFound, Denied }

fn open(path: [const u8]) -> !i32 {
    const fd: isize = @syscall_x86_64(2, path.ptr(), 0, 0);
    if (fd == -2) { return FileError::NotFound; }
    if (fd == -13) { return FileError::Denied; }
    return fd as! i32;
}

fn first_byte(buf: [const u8]) -> !u8 {
    return try buf[0];                       // Fault::OutOfBounds goes to the caller
}

run main() -> !u8 {
    const a: i32 = open("./config.txt") catch -1;        // fallback value
    const b: i32 = open("./data.bin") catch {            // match on the error
        FileError::NotFound => 0,
        FileError::Denied => { return 2; },
    };
    const c: i32 = try open("./must_exist.txt");         // failure ends run → reported
    const d: i32 = open("./certain.txt")!;               // trap if it fails
    return 0;
}
```

### 12.1 Error sets

**Declaring:** `error Name { Variant, ... }`

- Top level only, `pub`-able.
- At least one variant. Duplicates are an error.
- Error values are written qualified: `FileError::NotFound`.

**Combining:** `error Name = A | B | ...;`

- Defines a set containing every variant of the listed sets. It adds no new variants.
- Members must be error sets. Listing a set twice is harmless. A cycle (`error A = B; error B = A;`) is an error.
- Variants keep their identity: a `FileError::NotFound` reached through `IoError` is still `FileError::NotFound`.
- A variant is written only with the set that declares it: `IoError::NotFound` is an error.

**`Fault`** is predeclared: `Fault::OutOfBounds`, `Fault::DivByZero`, `Fault::Overflow`, `Fault::BadCast`,
`Fault::BadShift`. These are
the errors produced by faulting operations (§12.3).

**Error values:**

- An error set is a type: `var e: FileError = FileError::Denied;` works. So do error-typed struct fields, parameters,
  and global consts.
- A value of a set converts automatically to any set **containing** it (`FileError` → `IoError`), never to a narrower
  one.
- `==` and `!=` compare error values (any two error values: each variant is unique program-wide). No other operators.
- No casts (§3.6). An error is not a number.
- There's no default error, so error sets work like an enum without `default` (§4.2).
- `match` on an error value works like on an enum, with the patterns and coverage rules of `catch` arms (§12.5). Unlike
  `match` on integers and enums, error patterns may overlap.

### 12.2 Error union return types

| Return type | Meaning |
| --- | --- |
| `-> !T` | A `T`, or an error. **The compiler infers the exact set** from the body. |
| `-> E!T` | A `T`, or an error from set `E`. **Checked**: the body may only produce errors in `E`. |
| `-> A \| B !T` | Same, with the set written inline |

- `T` can be any type except an error set, including `void` (`-> !void`).
- **Error unions appear only as function return types.** A `!T` can't be a variable, parameter, field, or array
  element type, or a type argument.
- **Inferred sets** collect every error the function can produce: its own `return SomeError::X;`, errors passed on by
  its `try`s (from calls and from faulting operations), recursively through other inferred functions. Mutually
  recursive functions are inferred together.
- **Explicit sets** are checked: producing an error outside `E` is a compile error naming the error and where it comes
  from.
- A function declared `!T` whose inferred set is **empty** gets a warning (`function never returns an error`).

**Returning:**

- `return value;` returns success. `return;` in a `!void` function returns success, and falling off the end of a
  `!void` function does too.
- `return SomeSet::Variant;` or `return e;` (an error-typed value) returns that error.

### 12.3 Faulting operations

| Operation | Bare (no `try`/`catch`) | Under `try` / `catch` |
| --- | --- | --- |
| `a[i]`, `a[lo..hi]` (and other range forms) | Trap when out of bounds | `Fault::OutOfBounds` |
| `a / b`, `a % b` (integers) | Trap on zero | `Fault::DivByZero` |
| `MIN / -1` (signed) | Wraps to `MIN` | `Fault::Overflow` |
| `MIN % -1` (signed) | `0` | `0`: nothing overflows |
| `a + b`, `a - b`, `a * b`, unary `-` (integers) | **Wrap**, never fault | **Overflow is checked**: `Fault::Overflow` |
| `x += e` etc. | Same as the operator | Same as the operator (`try x += 1;`) |
| `@bytes_as(T, bytes)` | Trap on a bad length or alignment | `Fault::BadCast` |
| `a << n`, `a >> n` | Trap when `n` ≥ the width of `a` | `Fault::BadShift` |
| `& \| ^ ~` | Never fault | Never fault |
| Float operations, `as`, `as!`, comparisons | Never fault | Never fault |

`try` on `+ - *` doesn't catch something that would trap. It **turns on** overflow checking that bare arithmetic never
does. A **constant** out-of-bounds index or constant division by zero is still a compile error, `try` or not.

**Which `Fault` errors an operation can produce** is decided by its kind and operand types, except where a constant
rules one out:

- a constant nonzero divisor can't give `DivByZero`
- a constant divisor other than `-1`, or any unsigned division, can't give `Overflow`
- a constant index or constant slice ends on an array can't give `OutOfBounds` (they're checked at compile time)
- a constant shift amount can't give `BadShift` (it's checked at compile time)
- a fully constant expression produces nothing (it's folded, and an overflow is a compile error)

Everything else counts, so `try x + 0` can still overflow, as far as sets and exhaustiveness go.

### 12.4 `try`

`try expr` handles every failure inside `expr` by **returning it from the enclosing function**:

- every call in `expr` that returns `!T` (the error is returned, otherwise its value is used)
- every faulting operation in `expr`

**Reach:** `try` extends **as far right as possible** within the current expression. `try a[i] + b[j]` covers both
indexes and the addition. Parentheses limit it: `(try a[i]) + b[j]`. It never reaches inside called functions; those
report through their own `!T`. It covers the value arms of a `catch` inside it, but not the statements of a handler
block: no `try` or `catch` reaches into a `{ }`.

**Rules:**

- `try` is only allowed in a function whose return type is an error union, including `run`. Elsewhere: error.
- The propagated errors join the function's inferred set, or must fit its explicit set.
- `try` on an expression with nothing that can fail gets a warning (`'try' has no effect`), unless checking the expression
  already reported an error, which may be why nothing can fail.
- `try x += e;` is the statement form for checked compound assignment, and `try x = e;` for plain assignment. The
  statement form also covers the indexes in the target: `try a[i] += 1;` checks the index and the addition.
- `try` and `catch` aren't allowed in a constant expression.

### 12.5 `catch`

`expr catch ...` **handles** every failure in `expr` (the same calls and faulting operations `try` would cover) right
there. `catch` takes the whole expression to its left within the current expression: `a[i] + b catch 0` covers
`a[i] + b`.

**Precedence:** `catch` binds looser than everything, including `if`/`else`: `if (c) f() else g() catch 0` means
`(if (c) f() else g()) catch 0`. It chains to the left, and a fallback value is parsed one level tighter, so
`f() catch g() catch 0` means `(f() catch g()) catch 0`, where the second `catch` handles `g`. A `try` that reaches a
`catch` without parentheses is an error: write `(try a) catch b` or `try (a catch b)`.

A `catch` on an expression with nothing that can fail gets a warning (`'catch' has no effect`), unless checking the
expression already reported an error.

**1. Fallback value:** `expr catch value`

- If anything fails, the result is `value` (type `T`, literals adapt).
- `value` may also be `return ...`, `break`, or `continue` (leaves instead of producing a value).

**2. Arms:** `expr catch { arms }`

```
const n: usize = read(fd, buf) catch {
    FileError::NotFound => 0,                 // a value
    FileError::Denied | NetError::Refused => { return 1; },   // a block that leaves
    NetError => 2,                            // a whole set: any NetError
    else => 3,
};
```

- Patterns: error variants (`FileError::NotFound`), whole sets (`NetError`), alternatives with `|`, and `else`.
- **Exhaustive** over the possible errors of `expr` (known from inferred or explicit sets). Without full coverage,
  `else` is required. Covering everything and adding `else` gets the unreachable-code warning, as does an arm already
  fully covered by earlier ones.
- Arm bodies: an expression of type `T`, or `return`/`break`/`continue`, or a block `{ ... }` that must leave (blocks
  aren't expressions). In statement position, a block may fall through. If `T` is `void`, a value is a `void` call.
- The comma after a block arm and after the last arm is optional.
- Patterns may overlap: the first arm that matches runs.
- A pattern naming an error that can't occur is an error (`error 'FileError::Denied' cannot occur here`), and so is a
  whole set none of whose errors can. For a call to a function with an explicit set, what can occur is the declared
  set, not what its body produces now.

**3. Named handler:** `expr catch (e) { statements }`

- `e` holds the error, typed as the possible error set. It's an immutable local, with the usual naming, shadowing and
  unused rules.
- In a **value** position (the result is used), the block must leave (`return`/`break`/`continue`/trap).
- In **statement** position (e.g. a `!void` call), the block may fall through.

### 12.6 Postfix `!` (unwrap)

- `expr!` on a call returning `!T`: the value if it succeeded, otherwise a **trap**: `unwrapped error FileError::NotFound`.
- Same meaning as `as!`: in Viz, `!` means "force it, I accept the risk."
- Only allowed on calls returning `!T` (bare faulting operations already trap). Postfix `!` binds like `.field`:
  `open(p)!.size`.

### 12.7 Handling is mandatory

A call returning `!T` must be **directly** under `try`, `catch`, or postfix `!`. Any other use is a **compile error**
(`unhandled error: 'open' can fail`): ignoring it as a statement, assigning it, passing it, or returning it unhandled.

An error that escapes `run` goes to the runtime's unhandled-error hook (§15.4).

## 13. Generics

```
fn max(T: type, a: T, b: T) -> T {
    return if (a > b) a else b;
}

struct Pair(A: type, B: type) {
    first: A,
    second: B,
}

const BYTE: type = u8;

run main() -> void {
    const m = max(i32, 3, 7);                 // inferred: i32
    const f = max(f64, 1.5, 0.5);             // inferred: f64
    var p: Pair(i32, BYTE) = Pair(i32, BYTE) { first: m, second: 'A' };
    var xs: [i32, _] = [4, 8, 15];            // compiler counts: [i32, 3]
    @debug(p);                                // Pair(i32, u8) { first: 7, second: 65 }
}
```

### 13.1 `type` parameters

- A parameter of type **`type`** takes a type as its argument: `fn max(T: type, a: T, b: T) -> T`.
- `type` parameters come **first**, before every ordinary parameter. A `type` parameter after an ordinary one is an
  error.
- Inside the function, a `type` parameter can be used anywhere a type can: parameter types, the return type, local
  annotations, `[T]`, `[T, N]`, `*T`, `*const T`, `!T`, struct fields of generic structs, and other type arguments
  (`List(T)`).
- Each is declared once, and the shadowing ban applies: `fn f(T: type)` is an error if a global `const T` exists.
- A type parameter can head a struct literal (`T { ... }`, checked per copy: an error if `T` isn't a struct there). It
  can't come before a variant (`T::Red`).
- An unused `type` parameter gets no warning, in a function or a struct.
- Generic functions can be `pub` and imported like any function.

### 13.2 Calling

- Type arguments are **always written**, positionally: `max(i32, 3, 7)`. The compiler never works out `T` from the
  other arguments.
- A type argument must be a type: built-in, struct, enum, error set, pointer, array, slice, generic instantiation
  (`List(i32)`), or alias. `void` and error unions are not allowed as type arguments.
- Ordinary arguments then follow the substituted signature: in `max(i32, 3, 7)`, the literals take the type `i32`.

### 13.3 Instantiation ("checked when used")

- The compiler builds **one copy per distinct list of type arguments** (`max(i32, ...)` and `max(f64, ...)` are two
  functions). There's no runtime cost and no runtime type information.
- **Each copy is fully type-checked when it's created.** A generic function's body is only checked for syntax and names
  until it's used: unknown names, the shadowing ban, and the naming rules, checked once for the generic itself so its
  copies don't repeat them. No type checking, no return analysis, no warnings.
- An error inside a copy is reported at the offending code, with a note naming the instantiation:
  `note: in max(Point, ...) called at main.vz:7:5`. The note points at the call that made the copy, with exactly that
  text. `, ...` appears only if the function has ordinary parameters (`in make(i32) called at ...`). A copy made
  inside another copy gets one note per level, innermost first. For a generic struct, the note is
  `in List(Point) used at main.vz:4:12`, at the place the type is written.
- **Warnings** in a generic's body are reported once per location, not once per copy, and only if **every** copy has
  the warning.
- A generic function never used with any type produces no code (and doesn't get unused warnings for its body).
- Error sets of a generic `!T` function are inferred **per copy**.
- Inference (§4.4) is checked per copy: `var y = a;` with `a: T` works in `max(i32, ...)` and is an error, with the
  instantiation note, in `max(Point, ...)`.
- **Instantiation depth limit:** a generic that keeps creating new types (`f(T)` calling `f(List(T))`) stops after 64
  nested instantiations with an error, instead of looping forever: `error: instantiation depth limit of 64 exceeded`
  at the call (or type) that would make the 65th, with a note for the innermost instantiation only.

### 13.4 Generic structs

```
struct List(T: type) {
    items: [T],
    len: usize,
}

var names: List([const u8]);
var nums: List(i32) = List(i32) { items: buf[..], len: 0 };
```

- `struct Name(P1: type, P2: type, ...) { fields }`: only `type` parameters, at least one.
- `Name(args)` is a type, usable everywhere a type is, including literals: `List(i32) { ... }`. **Each distinct
  argument list is a distinct type**: `List(i32)` and `List(u8)` are unrelated.
- Inside the struct, its own type is written in full, `next: *Node(T)`, or as `Self` (§8.3).
- Field defaults are checked per instantiation.
- By-value containment cycles are checked per instantiation (`struct Node(T: type) { next: Node(T) }` is an error;
  `*Node(T)` is fine).

### 13.5 Type aliases

- `const NAME: type = SomeType;` gives a type a second name. **Global `const` only**, following the global-const naming
  rule.
- An alias is the **same type**, not a new one: `BYTE` and `u8` are interchangeable everywhere a type is written,
  including as the head of a struct literal (`POINT { x: 1 }`). An alias can't come before a variant (`C::Red` with
  `const C: type = Color;` is an error).
- An alias can't name `void`, and an alias that names itself, directly or through others, is an error.
- It can name any type that can be a type argument, including generic instantiations: `const POINTS: type = List(Point);`.
- `pub` works.

### 13.6 Where `type` values can appear

Only as `type` parameters and their arguments, and as global type aliases. A `var` or local `const` of type `type`, a
field of type `type`, passing a type to a non-`type` parameter, and comparing types (`T == i32`) are all errors.

## 14. Memory and syscalls

These primitives give a heap allocator, written as library code in Viz, what it needs. Several can corrupt memory if
misused; they're marked by their spelling (design rule 9).

```
fn make_points(n: usize; a: *heap::Allocator) -> ![Point] {
    const bytes: [u8] = try heap::alloc(@sizeof(Point) * n; a);
    errdefer heap::free(bytes; a);                 // only if this function fails after here
    const pts: [Point] = try @bytes_as(Point, bytes);
    return pts;
}

run main() -> !void {
    var gpa: heap::Allocator = try heap::init();
    defer heap::deinit(&gpa);                      // always, however main exits

    const pts: [Point] = try make_points(10; &gpa);
    defer heap::free(@as_bytes(pts); &gpa);
}
```

(`heap::init`, `alloc`, `free`, `deinit` are illustrative stdlib functions, not part of the language.)

### 14.1 `@syscall_x86_64`

```
run main() -> u8 {
    const msg: [const u8] = "hello from the kernel\n";
    const n: isize = @syscall_x86_64(1, 1, msg.ptr(), msg.len());   // write(1, ptr, len)
    if (n < 0) { return 1; }                                        // -errno on failure
    return 0;
}
```

- `@syscall_x86_64(number, a1, ..., a6)`: the syscall `number` with **0 to 6** arguments, following the Linux x86_64
  convention. This is the only way Viz reaches the OS.
- **Returns `isize`:** the raw kernel result. On failure, Linux returns `-errno` (a value from -4095 to -1). Viz
  doesn't interpret it.
- Ignoring the result is allowed **without** the ignored-return warning.
- **Architecture check:** using it when the compile target isn't x86_64 is a compile error. vzc compiles for the
  machine it runs on, so the check is on that machine's architecture: `'@syscall_x86_64' requires an x86_64 target`.
- `number` and the arguments can be any expression (not just constants).
- `number` must be an integer of any width up to 64 bits, extended to 64 bits like an argument. A pointer as the number is an error.
- **Untyped integer literals** as the number or an argument take the result type, `isize`, so `@syscall_x86_64(1, 1,
  ...)` needs no casts and negative values like `AT_FDCWD` (`-100`) work. A literal outside `i32`'s range needs `as!`
  (§3.4). A float literal is an error.
- Zero values, or more than seven, is an error: `'@syscall_x86_64' takes a number and 0 to 6 arguments, found 8
  values`.
- Not allowed in a constant expression.
- **Argument types:** each argument must be an **integer** or a **pointer** (`*T` or `*const T`), passed as a raw 64-bit
  value. Unsigned integers are zero-extended, signed integers are sign-extended, and pointers are passed as their
  address. `bool`, floats, enums, structs, arrays, slices, error sets and 128-bit integers are errors. Cast enums and bools with
  `as`, and 128-bit integers with `as!`.
  Pass a slice as `s.ptr()` and `s.len()`.
- **No safety:** the kernel does whatever the syscall says. A bad pointer or length can corrupt memory or crash the
  program.

### 14.2 `@sizeof(T)` and `@alignof(T)`

- The size and alignment of type `T` in bytes, as `usize` **constant expressions** (usable in global consts, array
  lengths, and generics, where each copy gets its own value).
- Sizes follow the C layout: struct fields in declared order with padding, and arrays `N × size`. On x86_64, pointers
  are 8 bytes, and slices are 16 (pointer + length).
- `T` can be any type except `void`, `type`, and error unions.

### 14.3 Pointer conversions

`p as usize`, `addr as! *T`, and `p as! *U` are in §3.6.

### 14.4 Slices from memory

**`@slice_from(p, len)`:**

- Builds a slice from a pointer and a length: `*T` gives `[T]`, and `*const T` gives `[const T]`. `len` is a `usize`.
- **Unsafe:** nothing is checked. The caller promises `len` elements of `T` really live at `p`.
- Typical use: turning memory from `mmap` (`@syscall_x86_64` → `as! *u8`) into a `[u8]`.

**`@bytes_as(T, bytes)`:**

- Views a byte slice as a typed slice of the **same memory**: `[u8]` gives `[T]`, and `[const u8]` gives `[const T]`.
- **Checked:** `bytes.len()` must be a multiple of `@sizeof(T)`, and `bytes.ptr()` must be aligned to `@alignof(T)`. The
  result has `bytes.len() / @sizeof(T)` elements. The length is checked first.
- **An empty slice is never misaligned:** with `bytes.len() == 0`, only the length is checked, so `buf[3..3]` gives an
  empty `[T]` wherever it points.
- On failure it **traps** when bare (`bad cast: 10 bytes is not a multiple of Point's size 16`, or
  `bad cast: address 0x7ffd5e8c3a41 is not aligned to Point's alignment 8`), and gives `Fault::BadCast` under `try` /
  `catch`.
- **The contents aren't checked:** the elements are whatever bytes were there. For `bool`, enums, and pointers they may
  be invalid, so initialize the elements before reading them.

**`@as_bytes(s)`:**

- Views any slice as bytes: `[T]` gives `[u8]`, and `[const T]` gives `[const u8]`. Length is `s.len() × @sizeof(T)`.
  Always succeeds.
- **Unsafe when written through:** writing arbitrary bytes into `bool`, enum, or pointer elements can break them.
  Reading is safe (padding bytes may hold anything).

## 15. Runtime

### 15.1 Freestanding binaries

A Viz binary is a static ELF executable for Linux x86_64 with no interpreter (no dynamic loader), no shared-library
dependencies, and no C library. The runtime provides its own startup code, syscalls, the memory functions the C
compiler may call (`memcpy`, `memset`, `memmove`, `memcmp`), traps, the unhandled-error hook, and `@debug` output.
`cc` is still used to **compile** the generated C (a tool, not a library), until the native backend replaces it.

32-bit targets return later, with `@syscall_i386` and a way for the stdlib to choose code per architecture.

### 15.2 Startup

1. `_start` captures the command-line arguments and environment the kernel passes (for the future env library; not
   reachable from Viz yet).
2. It calls the `run` function.
3. It exits with the `exit_group` syscall, using the exit code from §7.4.

### 15.3 Traps

A trap is termination. It happens on integer division or `%` by zero, an out-of-bounds index or slice, a bad
`@bytes_as`, a shift amount out of range, and postfix `!` on an error, when not under `try`/`catch`. A trap:

1. Writes `vz: trap: <message>` and a newline to stderr (fd 2).
2. Sends `SIGABRT` to the process itself (`kill(getpid(), SIGABRT)`). The shell shows exit code 134, and debuggers stop
   at the trap.
3. If that somehow returns, calls `exit_group(134)`.

The messages:

| Cause | Message |
| --- | --- |
| Division or `%` by zero | `division by zero` |
| Index | `index out of bounds: index 7, length 6` |
| Slice | `slice out of bounds: range 2..9, length 6` (§10.2) |
| `@bytes_as` length | `bad cast: 10 bytes is not a multiple of Point's size 16` |
| `@bytes_as` alignment | `bad cast: address 0x7ffd5e8c3a41 is not aligned to Point's alignment 8` |
| Shift amount out of range | `bad shift: shift by 9, i8 has 8 bits` |
| Postfix `!` | `unwrapped error FileError::NotFound` |

Nothing else runs on a trap, `defer`s included.

### 15.4 The unhandled-error hook

If an error escapes `run`, the runtime's **unhandled-error hook** reports it. The Linux hook writes `error: ` and the
qualified error name (`error: FileError::NotFound`) and a newline to stderr, then calls `exit_group(1)`.

The reporting belongs to the platform's runtime, not the language: a future bare-metal or kernel target may have no
stderr or exit. Overriding the hook from Viz is designed when a second platform exists.

### 15.5 `@debug` (temporary)

`@debug` lets tests print values. **It's temporary:** it will be removed once the stdlib has real output. It is not FFI.

```
run main() -> u8 {
    var i: i32;
    while (i < 3) : (i += 1) {
        @debug(i);
    }
    @debug(i == 3);
    @debug('A');
    return 0;
}
```

prints `0`, `1`, `2`, `true`, `65`, one per line.

- `@debug(expr);` prints the value of `expr` followed by a newline to stdout, with the `write` syscall. Output is
  **unbuffered**, so nothing is lost before a trap.
- **Exactly one argument.** Zero or more than one is an error. `void` is an error, and so is an untyped literal
  (`@debug(5)`).
- **Returns `void`.** It's a call, so it can stand alone as a statement, and it can't be used as a value.

| Value | Prints |
| --- | --- |
| Integer | Decimal, signed values with a leading `-`. Chars are `u8`, so they print as numbers |
| `bool` | `true` or `false` |
| Float | See below |
| Enum | The variant name **without** the enum prefix: `Red` |
| Error value | The **qualified** name: `FileError::NotFound` |
| Struct | `Point { x: 10, y: 7 }`. Nested structs print nested; a generic struct prints its instantiated name: `List(i32) { items: [1, 2], len: 2 }`. Names are unqualified, even from another module |
| Array | `[1, 2, 3]`, nested arrays nested. Byte arrays `[u8, N]` print as numbers |
| Slice | `[1, 2, 3]`. A `[u8]` or `[const u8]` slice prints as **text**, its bytes written as-is (`hello`) |
| Pointer | The address in lowercase hex with a `0x` prefix (`0x7ffd5e8c3a4c`) |

**Floats** print the **shortest decimal that reads back as the same value**: `0.1` prints `0.1`, not
`0.1000000000000000055`.

- A whole number always shows a decimal point: `1.0` prints `1.0`, and `1e20` prints `1e+20`.
- Special values print `inf`, `-inf`, and `nan`.
- A whole number below `1e16` prints in full, as its shortest digits followed by zeros: `100.0` prints `100.0`, not
  `1e+02`, and the `f32` value `100000008.0` prints `100000010.0`. At or above `1e16` it uses an exponent: `1e16`
  prints `1e+16`. This holds for both `f32` and `f64`.
- Other values are laid out as C's `%g` would with that many digits (`7.120236347223045e-307`).

## 16. Programs, diagnostics and the CLI

- **Target:** Linux x86_64 only, for now.
- **CLI:** `vzc file.vz` builds the program whose root file is `file.vz` and writes `./file`. Output always goes to the
  current directory: `vzc src/main.vz` also produces `./main`. `vzc` takes no flags. The generated C is written to
  `./file.vz.c`, compiled with `cc` from PATH, and kept.
- **Diagnostics** are GCC-style: `main.vz:3:14: error: message`, then the source line with a `^` under the column.
  Warnings use `warning:`. A note (`note:`, same shape) points at a related place and is printed right after the error
  it belongs to. Lines and columns are 1-based; columns count bytes.
- **Paths in diagnostics** are relative to the current directory: the importing file's directory joined with the quoted
  path, with `.` and `..` folded. So `vzc main.vz` shows `geo.vz:3:5`, and `vzc src/main.vz` shows `src/geo.vz:3:5`.
  The root file is shown as given, so an absolute root path gives absolute paths. A stdlib file is shown under the
  stdlib folder (`<std>/stdio.vz`). A file reached through two paths is shown by the first one that loaded it.
- Messages qualify a type declared in another module with that module's name (`expected Point, found geo::Point`).
- **Error reporting** collects every error in a phase, then stops before the next phase.
- **Warnings** never fail the build. The warnings are: unused variable (§4.2), unused import (§11.7), `use` after a
  declaration (§11.7), ignored non-void return value (§5.10), trailing comma (§2.5), unreachable code and unreachable
  `match`/`catch` arms (§6.5, §6.7, §12.5), unconditional recursion (§6.7), redundant cast (§3.6), lossy or non-finite
  constants (§5.7), `function never returns an error` (§12.2), `'try'`/`'catch' has no effect` (§12.4, §12.5), and
  a field after a function in a struct (§8.3).
  A directive to silence them comes later.

## 17. Implementation (vzc)

These are rules for the compiler, not the language. `CLAUDE.md` has the C backend rules (types, promotion, wrapping,
division guards, name prefixes, entry point, `cc` flags, layout asserts) and the testing rules; they're not repeated here.

### 17.1 Front end

- **Lexer:** builtin tokens are `@` + identifier. `as!` is one token. Float literal text is parsed with Rust's
  `str::parse::<f64>` / `::<f32>`, which are correctly rounded. `1..=5` and `1..5` lex as integer, range, integer.
  `**` lexes as two `*`. The lexer validates integer literals: `0X`/`0B`/`0O` get the error
  `integer prefixes are lowercase: '0x'`, and a digit the base doesn't allow is an error at that digit. The parser
  converts the text to a `u128` by base, and a value above `u128` max is an error at the literal. Longest match: `<<=`
  before `<<` before `<=` before `<`. Non-ASCII bytes are allowed inside string literals; escapes are handled in string
  and char literals.
- **Parser:** statement form vs expression form of `if` and `match` follows the first token. In `match` statement arms,
  a non-block body must be one of the allowed simple statements. Prefix `*` takes the nearest operand (name, call, or
  parenthesized expression) *before* postfix `.field` and `[...]`; `&` takes the whole postfix chain after it. `[` in
  type position: a type then `,` is an array, a type then `]` a slice. `[v, ..]` is a literal form, not a range.
  Qualified names (`a::b::c`) are accepted wherever names are, including type positions and struct literal heads. `use`
  paths are bare segments or a string, then optional `::item`, `::{...}`, `::*`, and `as`. `try` is a prefix extending
  right like `else`; `catch` is a low-precedence postfix form; after `catch`, `{` means arms, `(` a named handler,
  otherwise a value. In type position, `[set-expr] ! T`. `Name(args)` in type position is a generic instantiation. In
  parameter lists, `;` splits data from context. The §5.1 mixing rule is checked here, at the operator, so the error
  points at the second operator; the AST marks parenthesized operands so `(a & b) | c` passes. A struct body parses
  fields and functions in any order, warning on a field after a function. `self` and `const self` are accepted only as
  the first parameter of a function in a struct body. `Type::name`, `List(i32)::name` and `Self::name` parse as paths.
- **Module loader:** start from the root file, follow `use` declarations, and load each file once, keyed by its
  canonical path. Build the module graph first, then run the declarations pass over **all** modules, then check
  everything. Each module has its own top-level scope; item imports are entries in it that point at the original
  declaration.
- **Stdlib root:** `env!("CARGO_MANIFEST_DIR")` at build time for the repo `std/` folder, overridden by `VIZ_STD` at
  run time.

### 17.2 Sema

- **Declarations pass:** collect every enum, struct, error set and global first. Detect by-value containment cycles
  with a DFS over struct fields, and report the cycle path; the same pass gives the dependency order for codegen.
  A struct's functions are registered with it in this pass, so they can be called before they're declared.
  A method call `p.m(a)` is checked as `S::m(p, a)` once `p` is known to be a pointer of the right mutability.
- **Conversions:** one function holds the conversion-legality table (§3.6).
- **Constant folding** uses Rust's native `f32`/`f64` arithmetic, folding `f32` math in `f32`. Global `const` structs
  and enum values fold at compile time, including nested defaults.
- **Places:** compute "place" and "writable" for every expression. Writability flows through field paths, indexes and
  derefs. The implicit conversions apply at the listed positions only.
- **Exhaustiveness and overlap:** normalize every pattern to a closed integer interval `[lo, hi]` (literals → `[v, v]`,
  exclusive ranges → `[lo, hi - 1]`, `bool` → `[0, 1]`, enum variants → their values), in `i128` so every type's range
  fits, and with a wider representation (a sign flag plus a `u128` magnitude, or per-type offsets) for `u128`, whose range
  doesn't. Check overlap by sorting the intervals, and exhaustiveness by testing whether the sorted union covers the type's
  range, or for enums the *set of declared values*. Report the first gap as the uncovered value.
- **Return analysis, unreachable code, the recursion warning, and definite assignment** run over the AST with the same
  structural rules (branches, `return`, `break`, `continue`, literal `while (true)`). This matches walking the CFG as
  long as lowering doesn't fold constant `if` conditions. Definite assignment tracks only variables declared with
  `undef`.
- **Return check:** in `return`, an `&place`, `.ptr()` or array slice whose root is a local or parameter is an error at
  the `&` (or slice).
- **Error sets:** every error variant gets a unique nonzero `u16`, assigned by module load order, then declaration
  order. Sets are inferred over the call graph, processing strongly connected components to a fixed point. Faulting
  operations under `try` contribute exactly the `Fault` variants they can produce.
- **Generics:** the instantiation cache is keyed by (declaration, list of type arguments), resolved through aliases.
  Substitute the type arguments and run the normal checker on the copy, keeping an instantiation stack for the notes
  and the depth limit. Generic structs use the same cache.
- **Inference** happens at declarations only. "Built-in type" is a recursive predicate over the type.
- **Layout:** sizes and alignments are computed in sema with C's rules.

### 17.3 IR and lowering

- Lower `if`, `while`, `match`, `break`, `continue`, short-circuit operators and trap checks to basic blocks with
  `br`/`jmp`.
- `while` lowers to: header block (condition) → body → step block → back to header. `continue` jumps to the step block
  (or the header if there's no step); `break` jumps to the exit block. A loop body's locals are re-initialized at the
  top of the body block on every iteration.
- `match` evaluates the scrutinee into a temporary once, then emits a compare chain in source order (`==` for single
  values, `lo <= t && t <= hi` for ranges), each branching to its arm's block, with `else` as the final fallback. The
  expression form writes each arm's value into one result temporary.
- Aggregate values: struct-typed temporaries, field read and write, whole-value copy. Place paths have field, index and
  deref steps. A place's root can be a pointer value: `&place` produces an address, and loads and stores go through it.
  Any local whose address is taken is a real memory location (a named C variable). Slices have construction (`ptr`,
  `len`) and a `len` read.
- `try`/`catch` turn each faulting operation in their reach into an explicit check plus a branch to the propagate or
  handle block. There's no unwinding; everything is local to the function. Bare operations keep their trap paths.
- `defer`: each exit edge of a block (fall-through, `return`, `break`, `continue`, error propagation) gets a copy of the
  active deferred code, in reverse order; `errdefer` code goes only on error edges. A `return` value is evaluated into a
  temporary, then the defers run, then the temporary is returned.

### 17.4 C codegen

- One C file for the whole program, with the runtime (`src/runtime.c`) at the top and types in dependency order across
  modules. C names are prefixed with a per-module id (`vz_m3_helper`), assigned in load order, and generic
  instantiations get a deterministic index, so the output is stable between runs. A struct's functions are ordinary
  functions named after the struct and the function, `vz_m3_Lexer_advance`, with the instance index for a generic
  struct.
- Control flow is emitted as labels and `goto` straight from the blocks.
- **Enums** don't use C `enum` (it's always `int`-sized): `typedef uint8_t vz_Color;` (the backing type), with each
  variant a constant of that type.
- **Structs:** `typedef struct vz_Point { ... } vz_Point;` in dependency order, fields in declared order. A literal
  zero-initializes the whole struct (`= {0}`), then assigns defaults and written fields in the required order, so
  padding bytes are zeroed too.
- **Arrays** are wrapped in a struct, since C arrays decay to pointers and can't be assigned or returned:
  `typedef struct { int32_t e[6]; } vza_0;`. **Slices** are `typedef struct { int32_t *ptr; size_t len; } vzs_0;`, with
  a `const` variant. Array and slice types are named by index (`vza_0`, `vzs_1`), so they can't collide with Viz names.
- **Empty slices** point at a static dummy object, never `NULL` (`NULL + 0` is undefined in C).
- **String literals** are `static const uint8_t` arrays with the trailing `0`, written as numeric escapes so UTF-8 and
  special characters can't be misread, plus a slice `{ptr, len}`.
- **Pointers:** `*T` and `*const T` → `T *` and `const T *`. A field through a pointer is `(*p).x`. A global `const`
  whose address is taken is emitted once as a `static const` object. Pointer casts are `(uintptr_t)p`,
  `(T *)(uintptr_t)addr`, `(U *)p`.
- **Casts:** int → int uses plain C casts; signed narrowing goes through the unsigned type of the target width. Float →
  int emits a saturating helper per target type (`NaN → 0`, `>= max → max`, `<= min → min`, else truncate), comparing
  against bounds exactly representable in the float type (for `i64`, `>= 9223372036854775808.0`, which is 2^63).
- **Float literals** are emitted as hex floats (`%a`), with an `f` suffix for `f32`.
- **Error unions** are `struct { uint16_t err; T val; }` (`err == 0` means success, no `val` for `void`). Error-set
  values are plain `uint16_t`. A code → name table serves `@debug`, postfix `!`, and the `run` hook.
- **128-bit integers:** `i128` → `__int128`, `u128` → `unsigned __int128`. C has no 128-bit literals, so a value above
  64 bits is emitted as `((((unsigned __int128)HI) << 64) | (unsigned __int128)LO)`, cast for `i128`.
- **Bitwise:** `& | ^ ~` are computed in the unsigned type of the same width, then cast back to the Viz type (integer
  promotion: `~` on a `u8` is an `int` in C). `<<` checks the amount, shifts in the unsigned type, and casts back
  (signed left shift is UB in C). Signed `>>` is implementation-defined in C, so it's emitted as
  `x < 0 ? ~(~ux >> n) : ux >> n` on the unsigned value `ux`, then cast back. The amount check is `n >= WIDTH`,
  compared in the amount's own type.
- **Checked overflow** uses `__builtin_add_overflow` / `__builtin_sub_overflow` / `__builtin_mul_overflow` (compiler
  builtins, not libc, and unaffected by `-fno-builtin`).
- **`undef`** variables are C declarations with no initializer and no `memset`.
- **No libc headers:** the generated C includes only `<stdint.h>` and `<stddef.h>`.

### 17.5 Runtime (`src/runtime.c`)

- Kept isolated: it's what later gets rewritten in Viz. `@debug` is one isolated builtin case, so removing it is easy.
- `_start` is inline asm (no C prologue): it reads `argc`/`argv`/`envp` from the initial stack, stores them in runtime
  globals, aligns the stack to 16 bytes, calls the `run` function, then `exit_group` with its result.
- Syscalls: number in `rax`, arguments in `rdi, rsi, rdx, r10, r8, r9`, `syscall`, result in `rax`, with `rcx`, `r11`
  and `memory` clobbered.
- `memcpy`/`memset`/`memmove`/`memcmp` are provided, since the C compiler may emit calls to them even with
  `-ffreestanding`.
- Traps use `getpid` + `kill(pid, SIGABRT)` (syscalls 39 and 62), then `exit_group` (231).
- Float printing uses the Schubfach algorithm for shortest round-trip output, for `f32` and `f64`. Check NaN first and
  print `nan`.
- Pointers print through `uintptr_t` in hex with a `0x` prefix.
- **128-bit helpers:** with `-nostdlib`, GCC and Clang call libgcc for 128-bit division, modulo and float conversions,
  so the runtime defines all 14: `__divti3 __modti3 __udivti3 __umodti3`, `__divmodti4 __udivmodti4` (quotient and
  remainder in one call, which GCC 16 uses from `-O2`), `__floattidf __floattisf __floatuntidf __floatuntisf`, and
  `__fixdfti __fixsfti __fixunsdfti __fixunssfti`. Shifts and checked `+ - *` are inlined. A harness unit test compiles
  a program using every 128-bit operation and checks that it links with GCC and Clang at `-O0` and `-O2`.

### 17.6 Known limitations

- A global `const` array filled with a nonzero value (`[7, ..]`) that needs storage (its address is taken, or it's
  sliced) is written into the C file as one initializer per element. A large one makes a very large C file and a slow C
  compile. A zero fill is written as `{ 0 }`.

### 17.7 Test harness

Header lines beyond those in `CLAUDE.md`:

- `// stdout: <line>` in a pass test: each header is **one exact line** of stdout, in header order. The test passes only
  if stdout matches exactly. Tests without it don't check stdout. It can be combined with `// expect:` and `// trap`.
- `// stderr: <line>` in a pass test: the same, for stderr. It can't be combined with `// trap`, which checks stderr
  itself.

```
// expect: 1
// stdout: Point { x: 10, y: 7 }
// stderr: error: FileError::NotFound
```

- Multi-file tests are a directory with a root `main.vz`. Stdlib-import tests point `VIZ_STD` at `tests/fixtures/std/`.
- Addresses change between runs, so pass tests don't print pointers; they compare them with `==`. The `@debug` pointer
  format is checked by shape in a harness unit test.
- A harness unit test checks that compiled binaries are static and freestanding: no `PT_INTERP` segment and no
  `DT_NEEDED` entries.
- **Operator matrix** (including `& | ^ ~ << >>` and their compound forms): every type kind (integers including `isize`/`usize`, floats, `bool`, enums, structs, generic
  struct instances, pointers, arrays, slices, error sets) runs against every operator, cast, `try`/`catch`/postfix `!`,
  `@syscall_x86_64` argument, `@sizeof`, and `@bytes_as`/`@as_bytes` element type, once with types from another module
  and once inside a generic function with `T` bound to each kind.

## 18. Deferred and open items

| Item | Status |
| --- | --- |
| Digit separators | Deferred |
| Rotate, popcount, leading/trailing zero count, byte swap | Later, as builtins or stdlib |
| UTF-8 char type | Deferred |
| Multi-line / raw string literals | Later |
| `_ =` discard | Deferred (`_` reserved) |
| Reserving future keywords | Deferred |
| Naming rules beyond §2.3 | Deferred |
| Associated constants (`u32::MAX`, `f64::INF`, `Config::VERSION`) | Next natural step on top of generics |
| `as?` checked cast | With optionals |
| Optionals `?T`, `?*T` (and so terminating linked structures) | When needed |
| Sum types, enums with payloads, error payloads | Later, together |
| Multiple return types | To discuss |
| Signed enum backing types | If FFI needs them |
| Catch-all enum variant (`else Unknown`) | Later. `else` stays free for it |
| Empty structs | Maybe later |
| Packed / custom layout | Later |
| Auto-ref (calling a pointer method on a value) | Revisit if `(&x).m()` gets common |
| Functions on enums and error sets | Later |
| Traits / interfaces, function values | Later, with constraints |
| Field-level privacy finer than the file | Not planned |
| `==` on structs, arrays, slices | Not planned. Compare fields; stdlib |
| Zero-length arrays `[T, 0]` | Later |
| Enum-indexed arrays | Later |
| `undef` as a struct field default | Deferred |
| Global `var` | Deferred |
| Error unions as variable or field types | Not planned for now |
| Inner blocks `{ }`, block and expression-oriented statements | Planned |
| Labeled `break`/`continue`, `break` with a value | With block expressions |
| `unterm` | Later, with a required exit check |
| Ranged `for` over arrays and slices (and loop-scoped declarations) | Later |
| Braceless `if` shorthand | Maybe later |
| Loop warnings (constant `false`, condition never changes) | Dropped for now |
| Optional unwrapping `if (x) \|v\| { }` | With optionals |
| Binding the matched value (`n @ 1..=5`), guards (`x if x > 3 =>`) | Later |
| Matching floats | Not planned. Cast to an integer |
| `try` blocks | Maybe later |
| `%` on floats | stdlib (`fmod`) |
| Lambdas, string interpolation | Deferred |
| `unsafe` blocks | Not planned; unsafe spots are marked by spelling |
| Pointer arithmetic, many-item pointers | Deferred |
| Pointer-typed constants and field defaults | Later |
| Auto-dereference, `->` | Not planned (`->` is kept free) |
| Large by-value struct/array warning | With compiler directives |
| Strings: concatenation, comparison, formatting, heap strings | stdlib |
| Raw / full-precision float printing | stdlib formatting |
| Re-exports (`pub use`) | Not planned for now |
| Item globs (`use stdio::*;`) | Later, if ever |
| `use Color::*` for unqualified enum variants | Later |
| Separate compilation, prebuilt libraries | Later |
| Packaging and installing the stdlib | Later |
| Declared constraints on type parameters, and enforcing what context parameters are for | Later |
| Working out `T` from arguments | Not planned while type arguments are explicit |
| Compile-time value parameters (`N: usize`) | Later |
| Generic enums, generic error sets, generic aliases | Later |
| Inferring user-defined types | Not planned (by design) |
| Overriding the unhandled-error / trap hook | With a second platform |
| Interpreting `-errno` | stdlib |
| Reading command-line args and env from Viz | With the stdlib env library |
| `@syscall_i386`, `@syscall_aarch64`, per-architecture code, 32-bit targets | Later |
| `extern fn` / C interop | Not planned until after self-hosting |
| `@copy(dst, src)` / `@fill` | Later; the stdlib can loop for now |
| Allocator interfaces (several allocator kinds behind one type) | With constraints / function types |
| Compiler-enforced freeing (leaks, double free) | Not planned for now; `defer` covers the practical need |
| Warning for calling a root-allocator constructor outside `run` | Maybe, once the stdlib exists |
| Directive to silence warnings | With compiler directives |
| CLI flags (`-o`, `--emit-c`, `-Werror`) | Deferred |
| Colored diagnostics | Deferred |
| Native (QBE or custom) backend, optimization passes | Planned |
| Jump-table lowering for `match`, bounds-check elimination | Optimizations, later |

## Appendix A: Milestone history

The milestone specs are kept unchanged in `docs/history/`. Each was written as a change on top of the ones before it,
and also holds the implementation notes and test lists for its milestone.

| Version | Date | Spec | Added |
| --- | --- | --- | --- |
| v0 | 2026-12-03 | [`v0.md`](docs/history/v0.md) | Functions, `run`, integers, `bool`, chars, `const`/`var`, operators, global consts |
| v0.2 | 2026-12-03 | [`v0.2.md`](docs/history/v0.2.md) | `if`/`else`, `if` expressions, `while`, `break`/`continue`, compound assignment |
| v0.2.1 | 2026-12-03 | [`v0.2.1.md`](docs/history/v0.2.1.md) | The temporary `@debug` builtin |
| v0.3 | 2026-12-04 | [`v0.3.md`](docs/history/v0.3.md) | Casts (`as`, `as!`), `f32`, `f64` |
| v0.3.1 | 2026-12-04 | (edits `v0.3.md`) | Whole floats print in full only below `1e16` |
| v0.4 | 2026-12-04 | [`v0.4.md`](docs/history/v0.4.md) | `match` |
| v0.4.1 | 2026-12-04 | [`v0.4.1.md`](docs/history/v0.4.1.md) | Enums and structs; naming rules for types and functions |
| v0.4.2 | 2026-12-04 | [`v0.4.2.md`](docs/history/v0.4.2.md) | Pointers |
| v0.4.3 | 2026-12-04 | [`v0.4.3.md`](docs/history/v0.4.3.md) | Arrays, slices, strings, escapes (`undef` landed after the tag, in v0.4.4) |
| v0.4.4 | 2026-12-04 | [`v0.4.4.md`](docs/history/v0.4.4.md) | Modules and imports |
| v0.4.5 | 2026-12-05 | [`v0.4.5.md`](docs/history/v0.4.5.md) | `@syscall_x86_64`, `.ptr()`, `isize`, freestanding binaries |
| v0.4.6 | 2026-12-05 | [`v0.4.6.md`](docs/history/v0.4.6.md) | Error sets, error unions, `try`, `catch`, postfix `!` |
| v0.4.7 | 2026-12-05 | [`v0.4.7.md`](docs/history/v0.4.7.md) | Generics, type aliases, type inference, `[T, _]`, context parameters, `run -> void` |
| v0.4.8 | 2026-12-05 | [`v0.4.8.md`](docs/history/v0.4.8.md) | `@sizeof`, `@alignof`, pointer casts, `@slice_from`, `@bytes_as`, `@as_bytes`, `defer`, `errdefer` |
| v0.5 | 2026-12-05 | `spec.md` | This consolidated reference. Viz is ready for a standard library |
| v0.5.1 | 2026-12-16 | [`v0.5.1.md`](docs/history/v0.5.1.md) | Hex, binary and octal literals, `i128`/`u128`, bitwise operators, `Fault::BadShift` |
| v0.5.2 | not yet tagged | [`v0.5.2.md`](docs/history/v0.5.2.md) | Functions in structs, methods, `self`/`Self`, private fields |
