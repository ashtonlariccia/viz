# Viz

Viz is a low-level, general-purpose language aiming for a middle ground between C, Rust and Zig.
Its compiler, `vzc`, is written in Rust and compiles `.vz` source through C to a static Linux x86_64
binary that links no C library.

**Current version: v0.4.8** (allocator primitives: sizes, pointer and memory conversions,
`defer`). The long-term priority is runtime speed; for now the priority is a small, precise spec.

## Example

```
// inventory.vz
pub enum Shape: u8 { Circle, Square, default Circle }

pub struct Item {
    shape: Shape,
    size: f64 = 2.5,
    count: i64,
}

pub struct Audit {
    changes: u32,
}

pub error StockError { Empty }

pub fn grow(item: *Item, by: f64) -> void {
    *item.size *= by;                        // (*item).size
}

pub fn take(item: *Item, n: i64; audit: *Audit) -> StockError!void {
    if (*item.count < n) {
        return StockError::Empty;
    }
    *item.count -= n;
    *audit.changes += 1;
}

// main.vz
use "./inventory.vz" as inv;
use "./inventory.vz"::{Item, Audit, grow, take};

struct Pair(A: type, B: type) {
    first: A,
    second: B,
}

const COUNT: type = i64;

fn largest(T: type, xs: [const T]) -> T {
    var best = xs[0];                        // T, checked in each copy
    var i: usize = 1;
    while (i < xs.len()) : (i += 1) {
        if (xs[i] > best) {
            best = xs[i];
        }
    }
    return best;
}

fn total(counts: [const COUNT]) -> !COUNT {
    var sum: COUNT;
    var i: usize;
    while (i < counts.len()) : (i += 1) {
        try sum += counts[i];                // overflow is an error, not a wrap
    }
    return sum;
}

run main() -> !void {
    var counts: [COUNT, _] = [0, 10, 20, 30];   // [i64, 4]
    defer @debug(counts[0]);                 // when run exits, however it exits: 4
    const sum = try total(counts[..]);       // inferred: i64
    @debug(largest(i64, counts[..]));        // 30
    var item: Item = Item { count: sum };
    item.shape = inv::Shape::Square;
    grow(&item, 2.0);
    @debug(item);                            // Item { shape: Square, size: 5.0, count: 60 }
    var audit: Audit = Audit { changes: 0 };
    take(&item, 100; &audit) catch (e) {
        @debug(e);                           // StockError::Empty
    };
    try take(&item, 10; &audit);             // an error here would end `run` and be reported
    const pair: Pair(u32, f64) = Pair(u32, f64) {
        first: audit.changes,
        second: item.count as! f64 * item.size,
    };
    @debug(pair);                            // Pair(u32, f64) { first: 1, second: 250.0 }
    const label = match (item.shape) {
        inv::Shape::Circle => "circle",
        inv::Shape::Square => "square",
    };
    @syscall_x86_64(1, 1, label.ptr(), label.len());   // write(1, ...): square
    const raw: [u8] = @as_bytes(counts[..]); // the same memory: 32 bytes
    counts[0] = (raw.len() / @sizeof(COUNT)) as! COUNT;
}
```

## The language today

- **Types:** `i8` `i16` `i32` `i64`, `u8` `u16` `u32` `u64`, `isize` and `usize` (32 or 64 bits),
  `f32`, `f64`, `bool`, and `void` for return types.
- **Declarations:** functions with explicit return types, called in any order; one `run` entry point
  whose `u8` result is the exit code (or `void`, which exits with 0); global `const` evaluated at
  compile time; local `const` and zero-initialized `var`. A binding's type may be left out when its
  initializer's is built in (`var n = 5;` is an `i32`, `const s = "hi";` a `[const u8]`), and
  `[T, _]` counts an array literal.
- **Operators:** arithmetic, comparison and short-circuit logic. Integer overflow wraps, integer
  division by zero traps at runtime, and floats follow IEEE 754.
- **No implicit conversions.** `x as T` is for lossless casts only; `x as! T` is an explicit lossy
  cast that wraps integers, rounds floats, and saturates float to integer.
- **Control flow:** `if`/`else`, `if` expressions, `while` with an optional step, `break`/`continue`,
  and compound assignment (`+=` and friends).
- **`match`** on integers, chars, `bool` and enums, as a statement or an expression. Patterns are
  literals, global consts, enum variants, ranges (`1..=9`, `10..20`) and alternatives (`1 | 2`). Every
  match must be exhaustive, and patterns may not overlap.
- **Enums** with an unsigned backing type, explicit or counted values, and an optional `default`.
  Variants are written qualified (`Color::Red`), compare with `==`/`!=`, and cast to integers.
- **Structs** with field defaults and `const` fields. Literals name their fields (`Point { x: 1 }`), and
  omitted fields take their default or zero. Structs copy whole on assignment, as arguments, and as
  return values.
- **Pointers:** `*T` to read and write through, `*const T` to only read. `&x` takes an address and
  `*p` dereferences, with `*p.x` meaning `(*p).x`. There's no null, so every pointer is initialized,
  and no pointer arithmetic. `*T` converts to `*const T` implicitly, and returning the address of a
  local is an error.
- **Arrays** `[T, N]` are values that copy whole, with literals (`[1, 2, 3]`, `[0, ..]`) and defaults
  for every element. **Slices** `[T]` and `[const T]` view part of an array (`a[1..3]`, `a[..]`) without
  copying it. Indexing and slicing are bounds-checked, at compile time when the index is known and with
  a trap otherwise, and `.len()` gives the length.
- **Strings** are string literals of type `[const u8]`, with escapes (`\n`, `\x41`) and UTF-8 inside.
- **`undef`** (`var x: T = undef;`) skips the default value. A variable must then be assigned on every
  path before it's read, which the compiler checks, except for arrays of numbers, which may hold garbage
  until written.
- **Static checks:** shadowing is banned, naming rules are enforced, and every path of a non-void
  function must return. Warnings cover unused variables, ignored return values, unreachable code,
  unconditional recursion and lossy constants.
- **Modules:** one file is one module. `use` imports a file (`use "./geo.vz";`, then `geo::Point`), a
  single item (`use "./geo.vz"::distance;`), every file in a directory (`use "./shapes/*";`), or a
  standard library module (`use stdio;`), renamed with `as`. Everything is private unless marked `pub`.
  Modules may import each other, and the whole program still compiles into one binary.
- **OS access:** `@syscall_x86_64(number, args...)` makes a raw Linux syscall with up to six integer
  or pointer arguments and returns the kernel's `isize` result (`-errno` on failure). `a.ptr()` gives a
  pointer to an array's or slice's first element, to pass with `a.len()`. Programs are static
  executables with no C library: their own startup code, syscalls and output.
- **Errors** are values of error sets (`error FileError { NotFound, Denied }`, combined with
  `error IoError = FileError | NetError;`). A function returns one through an error union, `-> !T` with
  the set inferred or `-> E!T` with it checked. A failing call must be handled where it's made: `try`
  returns the error to the caller, `catch` handles it with a value, arms or a named handler, and postfix
  `!` traps. Under `try` or `catch`, faulting operations fail with `Fault` errors instead of trapping, and
  integer overflow is checked. An error that escapes `run` is reported, and the program exits with 1.
- **Generics:** functions take types as parameters, written first in every call
  (`fn max(T: type, a: T, b: T) -> T`, called as `max(i32, 3, 7)`), and structs take them too
  (`struct List(T: type) { ... }`, used as `List(i32)`). Each list of type arguments makes its own
  fully checked copy, with no runtime cost. `const BYTE: type = u8;` gives a type a second name.
- **Context parameters** follow a `;`, for resources such as allocators: `fn make(n: usize; a: *Arena)`,
  called as `make(10; &arena)`.
- **Memory primitives** for allocators written in Viz: `@sizeof(T)` and `@alignof(T)` are constants laid
  out as C does. `p as usize` reads an address, and `as!` turns a `usize` into a pointer or one pointer
  type into another. `@slice_from(p, len)` makes a slice from a pointer, `@as_bytes(s)` views a slice
  as bytes, and `@bytes_as(T, bytes)` views bytes as `T`s, checking length and alignment
  (`Fault::BadCast`). Unsafe operations are marked by their spelling: `as!` and `@`.
- **`defer`** runs a statement or block when its block is left by any path, last registered first,
  and **`errdefer`** only when the function returns an error. Neither runs on a trap.
- **`@debug(x)`** prints a value. It's temporary, until the standard library has real output.

Not yet: a standard library (where heap allocators will live, built on the primitives above), and
calling C. See the specs for what's planned.

## Specs

The specs are the source of truth, each one layered on the previous:

| File | Adds |
| --- | --- |
| [`v0.md`](v0.md) | The core language |
| [`v0.2.md`](v0.2.md) | Control flow and compound assignment |
| [`v0.2.1.md`](v0.2.1.md) | The temporary `@debug` builtin |
| [`v0.3.md`](v0.3.md) | Casts (`as`, `as!`) and floats |
| [`v0.4.md`](v0.4.md) | `match` |
| [`v0.4.1.md`](v0.4.1.md) | Enums and structs |
| [`v0.4.2.md`](v0.4.2.md) | Pointers |
| [`v0.4.3.md`](v0.4.3.md) | Arrays, slices and strings |
| [`v0.4.4.md`](v0.4.4.md) | Modules and imports |
| [`v0.4.5.md`](v0.4.5.md) | Raw syscalls, `.ptr()`, `isize`, freestanding binaries |
| [`v0.4.6.md`](v0.4.6.md) | The error model: error sets, error unions, `try`, `catch`, postfix `!` |
| [`v0.4.7.md`](v0.4.7.md) | Generics, generic structs, type aliases, type inference, context parameters |
| [`v0.4.8.md`](v0.4.8.md) | Allocator primitives: `@sizeof`, `@alignof`, pointer casts, `@slice_from`, `@bytes_as`, `@as_bytes`, `defer`, `errdefer` |

## Building

Needs Linux on x86_64, a Rust toolchain, and a C compiler on `PATH` as `cc` (used only to compile;
programs link no C library). With Nix and direnv, `direnv allow` loads the toolchain from `flake.nix`.

```
cargo build --release
./target/release/vzc main.vz   # writes ./main.vz.c and ./main
./main; echo $?
```

The compiler runs `.vz source → lexer → parser → sema → IR → C → cc`, loading each imported file
before sema. The generated C is kept next to the binary.

## Tests

`cargo test` compiles every program in `tests/pass` and `tests/fail`. A header comment says what
each one must do: exit with a code, print given output, trap, or fail with an error at a given
line and column. A directory is one multi-file program, with `main.vz` as its root file.
Standard library imports in tests use `tests/fixtures/std`.
