# Viz

Viz is a low-level, general-purpose language aiming for a middle ground between C, Rust and Zig.
Its compiler, `vzc`, is written in Rust and compiles `.vz` source through C to a native binary.

**Current version: v0.4** (`match`). The long-term priority is runtime speed; for now the
priority is a small, precise spec.

## Example

```
const SCALE: f64 = 2.5;

run main() -> u8 {
    var total: i64;
    var i: i32;
    while (i < 4) : (i += 1) {
        total += i as i64 * 10;
    }
    @debug(total);                  // 60
    @debug(total as! f64 * SCALE);  // 150.0
    const size: u8 = match (total) {
        0 => 0,
        1..=99 => 1,
        else => 2,
    };
    @debug(size);                   // 1
    return total as! u8;            // exit code 60
}
```

## The language today

- **Types:** `i8` `i16` `i32` `i64`, `u8` `u16` `u32` `u64`, `usize` (32 or 64 bits), `f32`, `f64`,
  `bool`, and `void` for return types.
- **Declarations:** functions with explicit return types, called in any order; one `run` entry point
  whose `u8` result is the exit code; global `const` evaluated at compile time; local `const` and
  zero-initialized `var`. Every binding is annotated.
- **Operators:** arithmetic, comparison and short-circuit logic. Integer overflow wraps, integer
  division by zero traps at runtime, and floats follow IEEE 754.
- **No implicit conversions.** `x as T` is for lossless casts only; `x as! T` is an explicit lossy
  cast that wraps integers, rounds floats, and saturates float to integer.
- **Control flow:** `if`/`else`, `if` expressions, `while` with an optional step, `break`/`continue`,
  and compound assignment (`+=` and friends).
- **`match`** on integers, chars and `bool`, as a statement or an expression. Patterns are literals,
  global consts, ranges (`1..=9`, `10..20`) and alternatives (`1 | 2`). Every match must be exhaustive,
  and patterns may not overlap.
- **Static checks:** shadowing is banned, naming rules are enforced, and every path of a non-void
  function must return. Warnings cover unused variables, ignored return values, unreachable code,
  unconditional recursion and lossy constants.
- **`@debug(x)`** prints a value. It's temporary, until the standard library has real output.

Not yet: strings, structs, enums, pointers, arrays, and calling C. See the specs for what's planned.

## Specs

The specs are the source of truth, each one layered on the previous:

| File | Adds |
| --- | --- |
| [`v0.md`](v0.md) | The core language |
| [`v0.2.md`](v0.2.md) | Control flow and compound assignment |
| [`v0.2.1.md`](v0.2.1.md) | The temporary `@debug` builtin |
| [`v0.3.md`](v0.3.md) | Casts (`as`, `as!`) and floats |
| [`v0.4.md`](v0.4.md) | `match` |

## Building

Needs a Rust toolchain and a C compiler on `PATH` as `cc`. With Nix and direnv, `direnv allow`
loads the toolchain from `flake.nix`.

```
cargo build --release
./target/release/vzc main.vz   # writes ./main.vz.c and ./main
./main; echo $?
```

The compiler runs `.vz source → lexer → parser → sema → IR → C → cc`. The generated C is kept next
to the binary.

## Tests

`cargo test` compiles every program in `tests/pass` and `tests/fail`. A header comment says what
each one must do: exit with a code, print given output, trap, or fail with an error at a given
line and column.
