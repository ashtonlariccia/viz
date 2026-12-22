<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
    <img src="assets/logo-light.svg" alt="Viz logo" width="180">
  </picture>
</p>

# Viz

Viz is a small programming language for writing fast programs that run directly on the machine.
It aims for a middle ground between C, Rust and Zig: as close to the hardware as C, with more
of the compiler's help, and with less to learn than Rust.

**Current version: v0.5.2.** The core language is done and ready for a standard library, which
doesn't exist yet. Viz is an early, experimental project: good for learning and exploring, not yet
for real work.

```
run main() -> u8 {
    const message = "Hello, world!\n";
    @syscall_x86_64(1, 1, message.ptr(), message.len());
    return 0;
}
```

**On this page:** [What kind of language is this?](#what-kind-of-language-is-this) ·
[Getting started](#getting-started) · [A tour of Viz](#a-tour-of-viz) ·
[How Viz thinks](#how-viz-thinks) · [What's missing](#whats-missing) ·
[Glossary](#glossary) · [Documentation](#documentation) · [Working on the compiler](#working-on-the-compiler)

## What kind of language is this?

If you've used Python or JavaScript, your programs run inside another program (the interpreter or the
browser) that manages memory for you and checks a lot of things while the program runs. That's
convenient, but it costs speed and hides what the computer is really doing.

Viz is a **systems language**, like C, C++, Rust or Zig. Its programs are **compiled**: the Viz compiler,
`vzc`, translates your source code into a standalone executable file that the processor runs directly.
That means:

- **You decide how memory is used.** Nothing is allocated, copied or cleaned up behind your back.
- **Types are checked before the program runs.** Every value has a fixed type, such as "a whole number
  that fits in 8 bits", and the compiler rejects code that mixes types up.
- **What you write is what runs.** There's no garbage collector pausing your program and no hidden work.

Viz tries to keep that power while being hard to misuse. The compiler catches many mistakes that C
would let through: reading a variable before setting it, forgetting to handle an error, or keeping
the address of something that's about to disappear. The few operations that *can* corrupt memory are
spelled with a `!` or an `@`, so you can always see where they are.

## Getting started

Viz runs on **Linux on x86_64** (most Intel and AMD PCs and servers). To build the compiler you need
[Rust](https://www.rust-lang.org/tools/install) and a C compiler available as `cc` (`gcc` or `clang`).
Viz uses it as a tool, the way it would use an assembler; your programs don't depend on any C library.
With Nix and direnv, `direnv allow` sets everything up from `flake.nix`.

```
git clone https://github.com/ashtonlariccia/viz.git
cd viz
cargo build --release
```

Save the hello-world program above as `hello.vz`, then compile and run it:

```
$ ./target/release/vzc hello.vz
$ ./hello
Hello, world!
```

`vzc hello.vz` produces an executable called `hello` in the current directory. (It also keeps
`hello.vz.c`, the C code it generated along the way, if you're curious.)

**Reading hello world, line by line:**

- `run main() -> u8` declares the program's **entry point**, where it starts. Every program has exactly
  one `run` function. `-> u8` says it returns a small whole number (0 to 255), which becomes the
  program's **exit code**. By convention, `0` means success.
- `const message = "Hello, world!\n";` names a piece of text. `const` means it never changes. `\n` is
  a line break.
- `@syscall_x86_64(1, 1, ...)` asks the operating system to do something, here *write* (request number 1)
  to the screen (output channel 1). It needs to know where the text is in memory (`message.ptr()`) and
  how many bytes it has (`message.len()`). Viz doesn't have a standard library yet, so for now this is
  how a program prints text.
- `return 0;` ends the program successfully.

You can see the exit code of the last program with `echo $?`.

## A tour of Viz

The examples below are complete programs; each one compiles and prints what its comments say.
Many use `@debug(value)`, a temporary built-in that prints any value on its own line. It will be
replaced by real printing functions once the standard library exists.

### Values and types

```
run main() -> u8 {
    const year: u16 = 2026;      // a whole number from 0 to 65535
    const price: f64 = 4.75;     // a number with a fractional part
    const ready: bool = true;    // true or false
    const letter: u8 = 'A';      // a character is just its number: 65
    var count = 10;              // no type written: the compiler picks i32
    const flags: u8 = 0x0F | 0x30;   // hex, with bitwise OR: 63

    var small: u8 = 255;         // the largest u8
    small += 1;                  // wraps around to 0

    const later: i32 = year as i32 + 1;   // convert explicitly with `as`
    const whole: i32 = price as! i32;     // `as!` may lose information: 4

    @debug(letter);   // 65
    @debug(small);    // 0
    @debug(later);    // 2027
    @debug(whole);    // 4
    @debug(ready);    // true
    @debug(count);    // 10
    @debug(flags >> 4);   // 3, shifted right by 4 bits
    return 0;
}
```

- **Whole numbers** come in fixed sizes. `i8` to `i128` can be negative; `u8` to `u128` can't (the `u` is
  for *unsigned*). The number is how many bits they use, which sets their range: a `u8` holds 0 to 255,
  and an `i32` about ±2 billion. `usize` and `isize` match the machine's address size and are used for
  counting and indexing.
- **Fractional numbers** are `f32` and `f64` (standard floating point).
- **Bits:** whole numbers can be written in hex (`0xFF`), binary (`0b1010`) or octal (`0o755`), and
  `& | ^ ~ << >>` work on their bits. Mixing one of these with another operator needs parentheses:
  `(a & b) | c`.
- **Variables** are `const` (can't change) or `var` (can change). A `var` with no starting value starts
  at zero (or `false`). Write the type after a colon, or leave it out for simple values and let the
  compiler work it out.
- **Overflow wraps around**, like a car's odometer: adding 1 to the largest `u8` gives 0.
- **No silent conversions.** You can't add a `u8` to an `i32` without saying which type you want. `as`
  converts only when nothing can be lost; `as!` says "convert anyway, I accept losing information".

### Functions and decisions

```
fn area(width: f64, height: f64) -> f64 {
    return width * height;
}

fn sign(n: i32) -> i32 {
    if (n < 0) {
        return -1;
    } else if (n == 0) {
        return 0;
    }
    return 1;
}

run main() -> u8 {
    @debug(area(3.0, 4.5));                                   // 13.5
    const label: u8 = if (sign(-8) < 0) 'n' else 'p';
    @debug(label);                                            // 110, the code for 'n'
    return 0;
}
```

- `fn` declares a function. Every parameter has a type, and the return type always follows `->`.
  A function that returns nothing returns `void`.
- Functions can be used before they're declared, in any order.
- `if` works as a statement (with braces) and as an expression that picks a value (without braces).
- The compiler checks that every path through a function returns a value.

### Loops and `match`

```
fn print(text: [const u8]) -> void {
    @syscall_x86_64(1, 1, text.ptr(), text.len());
}

run main() -> u8 {
    var i: i32 = 1;
    while (i <= 15) : (i += 1) {
        match (i % 15) {
            0 => print("FizzBuzz\n"),
            3 | 6 | 9 | 12 => print("Fizz\n"),
            5 | 10 => print("Buzz\n"),
            else => @debug(i),
        }
    }
    return 0;
}
```

This prints FizzBuzz from 1 to 15.

- `while (condition) : (step) { body }` repeats the body while the condition holds, running the step
  after each round. The step is optional. `break` leaves the loop and `continue` skips to the next round.
- `match` compares a value against **patterns** and runs the one arm that fits. A pattern can be a value
  (`0`), several values (`3 | 6`), or a range (`1..=9`). `else` catches everything else.
- A `match` must cover every possible value, and no two arms may overlap, so you can't forget a case.

### Structs and enums

```
enum Suit: u8 { Hearts, Spades, Clubs, Diamonds, default Hearts }

struct Card {
    suit: Suit,
    rank: u8 = 1,
}

run main() -> u8 {
    var card: Card = Card { suit: Suit::Spades, rank: 12 };
    card.rank += 1;
    @debug(card);                 // Card { suit: Spades, rank: 13 }

    const ace: Card = Card {};    // every field takes its default
    @debug(ace);                  // Card { suit: Hearts, rank: 1 }

    const red: bool = match (card.suit) {
        Suit::Hearts | Suit::Diamonds => true,
        Suit::Spades | Suit::Clubs => false,
    };
    @debug(red);                  // false
    return 0;
}
```

- An **enum** is a type with a fixed list of named values. Each one is stored as a number of the type
  after the colon (`u8` here). `default` picks the value a new variable starts with.
- A **struct** groups named fields into one value. Fields can have default values (`rank: u8 = 1`),
  and a field marked `const` can't be changed after the struct is created.
- Assigning a struct, passing it to a function or returning it copies the whole thing.

### Pointers

Every value lives somewhere in memory, and that location has a numeric **address**. A **pointer** is a
value that holds an address, so a function can work on a variable that lives somewhere else.

```
fn double_it(n: *i32) -> void {
    *n = *n * 2;
}

run main() -> u8 {
    var score: i32 = 21;
    double_it(&score);
    @debug(score);    // 42
    return 0;
}
```

- `&score` is the address of `score`. Its type is `*i32`, "pointer to an `i32`".
- `*n` follows the pointer to the value it points at, to read it or to change it.
- `*const T` is a read-only pointer: you can look through it but not write.
- **There's no null pointer.** A pointer always points at something, so there's no "null pointer" crash.
  Returning the address of a local variable (which disappears when the function returns) is a compile error.

### Methods and private fields

```
struct Counter {
    count: u32,                    // private: only code in this file can touch it

    pub fn new() -> Self {         // no `self`: called as Counter::new()
        return Self { count: 0 };
    }

    pub fn add(self, n: u32) -> void {      // `self` is a *Counter, so it may change the struct
        *self.count += n;
    }

    pub fn total(const self) -> u32 {       // `const self` is a *const Counter: read only
        return *self.count;
    }
}

run main() -> u8 {
    var c: Counter = Counter::new();
    const p: *Counter = &c;
    p.add(3);
    p.add(4);
    @debug(p.total());    // 7
    return 0;
}
```

- Functions declared inside a struct belong to it. One whose first parameter is `self` is a **method**,
  called through a pointer: `p.add(3)`. Without `self`, it's called through the type: `Counter::new()`.
- `self` is always a pointer (`self` for a `*Self`, `const self` for a `*const Self`), so calling a method
  never copies the struct. On a plain value, take its address first: `(&c).add(3)`.
- `Self` is the struct's own type inside its body.
- Fields and struct functions are **private** to their file unless marked `pub`. Another file can't read
  `count` or build a `Counter` with a literal, so `Counter::new` is the only way to make one there.

### Arrays, slices and strings

```
fn total(prices: [const u32]) -> u32 {
    var sum: u32;
    var i: usize;
    while (i < prices.len()) : (i += 1) {
        sum += prices[i];
    }
    return sum;
}

run main() -> u8 {
    var prices: [u32, 4] = [120, 80, 45, 300];
    @debug(total(prices[..]));     // 545: all of it
    @debug(total(prices[1..3]));   // 125: items 1 and 2
    const name = "Viz";
    @debug(name);                  // Viz
    @debug(name.len());            // 3
    return 0;
}
```

- An **array** `[u32, 4]` holds exactly 4 values of one type, side by side. Positions count from 0.
- A **slice** `[u32]` is a view into part of an array: where it starts and how long it is. It doesn't
  copy anything. `prices[1..3]` views positions 1 and 2. A `[const u32]` slice can only be read.
- A **string** like `"Viz"` is a read-only slice of bytes, `[const u8]`.
- **Every index is checked.** If the compiler can see that an index is out of range, it's a compile error.
  Otherwise the check happens while the program runs, and a bad index stops the program with a clear
  message instead of reading the wrong memory:

  ```
  vz: trap: index out of bounds: index 5, length 3
  ```

  Stopping like this is called a **trap**. It's always deliberate and always explained.

### Errors

In Viz, something that can fail returns an error as a value, and the caller must deal with it. Nothing
fails silently, and you can't forget to check.

```
error ParseError { Empty, NotADigit }

fn parse_digit(text: [const u8]) -> ParseError!u8 {
    if (text.len() == 0) {
        return ParseError::Empty;
    }
    const c = text[0];
    if (c < '0' || c > '9') {
        return ParseError::NotADigit;
    }
    return c - '0';
}

run main() -> !u8 {
    const a = try parse_digit("7");        // 7, or pass the error on to our caller
    const b = parse_digit("x") catch 0;    // fails, so we use 0 instead
    const c = parse_digit("3")!;           // 3; stop the program if this ever fails
    @debug(a + b + c);                     // 10
    return 0;
}
```

- `error ParseError { ... }` declares the errors a function can produce.
- `ParseError!u8` means "a `u8`, or a `ParseError`". Writing just `!u8` lets the compiler work out the
  possible errors for you.
- Every call that can fail must be handled right where it's made, in one of three ways:
  - `try` passes the error on to whoever called this function.
  - `catch` handles it on the spot, with a fallback value or with code for each error.
  - `!` says "this can't fail here"; if it does, the program traps.
- If an error escapes `run`, the program prints it (`error: ParseError::Empty`) and exits with code 1.
- `try` and `catch` also work on built-in operations: `try prices[i]` turns an out-of-range index into
  an error you can handle instead of a trap, and `try a + b` checks for overflow instead of wrapping.

### Modules

Larger programs are split across files. Each file is a **module**, and `use` brings another one in.
Only what's marked `pub` (public) is visible outside its file.

```
// shapes.vz
pub struct Rect {
    width: f64,
    height: f64,
}

pub fn area(r: *const Rect) -> f64 {
    return *r.width * *r.height;
}
```

```
// main.vz
use "./shapes.vz";

run main() -> u8 {
    const room: shapes::Rect = shapes::Rect { width: 3.0, height: 4.5 };
    @debug(shapes::area(&room));    // 13.5
    return 0;
}
```

`vzc main.vz` follows the `use` lines and compiles everything into one program. `use` can also import a
single item, every file in a folder, or (once it exists) a standard library module like `use stdio;`.

### Generics

A **generic** function works for many types. In Viz, the type is just another argument:

```
fn largest(T: type, items: [const T]) -> T {
    var best = items[0];
    var i: usize = 1;
    while (i < items.len()) : (i += 1) {
        if (items[i] > best) {
            best = items[i];
        }
    }
    return best;
}

run main() -> u8 {
    const ages: [i32, 3] = [31, 7, 58];
    const temps: [f64, 3] = [21.5, 19.0, 23.25];
    @debug(largest(i32, ages[..]));     // 58
    @debug(largest(f64, temps[..]));    // 23.25
    return 0;
}
```

The compiler makes a separate, fully checked copy of `largest` for each type it's used with, so generics
cost nothing at run time. Structs can be generic too: `struct List(T: type) { ... }`, used as `List(i32)`.

### Cleaning up with `defer`

Programs often acquire something (memory, a file) and must release it on every way out of a function.
`defer` schedules code to run when the current block ends, however it ends:

```
fn print(text: [const u8]) -> void {
    @syscall_x86_64(1, 1, text.ptr(), text.len());
}

run main() -> u8 {
    print("open the file\n");
    defer print("close the file\n");
    print("read the file\n");
    return 0;
}
```

This prints `open the file`, `read the file`, `close the file`. Several `defer`s run in reverse order, and
`errdefer` runs only when the function returns an error.

### Working with raw memory

Viz has no built-in memory allocator. Instead, it gives library code the tools to write one in Viz:

- `@sizeof(T)` and `@alignof(T)` give a type's size and alignment in bytes.
- `p as usize` turns a pointer into its numeric address, and `as!` turns an address back into a pointer.
- `@slice_from(p, len)` makes a slice from a pointer and a length, `@as_bytes(s)` views any slice as raw
  bytes, and `@bytes_as(T, bytes)` views raw bytes as values of type `T`, checking that they line up.
- `@syscall_x86_64` talks to the operating system directly, for example to ask it for memory.

These are the operations that can corrupt memory if used wrongly, which is why they're all spelled with
`as!` or `@`: you can always search a program for every risky spot.

## How Viz thinks

These rules shape every part of the language:

1. **No implicit conversions.** Types never change unless you write a cast.
2. **No operator overloading.** `+` always means the same thing.
3. **No hidden allocations.** The language never asks for memory on its own.
4. **No hidden cleanup.** The end of a block runs nothing except the `defer`s you wrote there.
5. **No exceptions.** Errors are ordinary values, and control flow goes only where the code says.
6. **Return types are always written.**
7. **No hidden copies.** Values are copied only where the source shows it: assignment, passing an
   argument, returning. Large values are passed by pointer (or slice) by convention.
8. **Overflow wraps,** unless you ask for it to be checked with `try` or `catch`.
9. **Unsafe operations are marked by their spelling** (`as!` and `@`), not hidden in special blocks.

The compiler also enforces some style: a name can't shadow another visible name, and names follow fixed
patterns (functions and variables start lowercase, types are `CamelCase`, global constants are `ALL_CAPS`). It warns
about unused variables, ignored results and unreachable code.

## What's missing

Viz is young. Things you might expect that don't exist yet:

- **A standard library.** No print functions, files, collections or heap allocation yet; that's the next
  phase. Until then, programs print with `@debug` or `@syscall_x86_64`.
- **Other platforms.** Only Linux on x86_64.
- **Calling C code**, optionals ("maybe a value"), traits and `for` loops, among others. The
  [spec's deferred list](spec.md#18-deferred-and-open-items) has the full list and the status of each.

## Glossary

Systems-programming words this page uses:

| Term | Meaning |
| --- | --- |
| **Compiler** | A program that translates source code into an executable before it runs. Viz's is `vzc`. |
| **Compile time / run time** | Compile time is when `vzc` checks and translates your code; run time is when the program actually runs. Errors caught at compile time never reach users. |
| **Executable / binary** | The file the compiler produces, which the computer runs directly. |
| **Exit code** | A number from 0 to 255 a program hands back to whoever started it. 0 means success. |
| **Bit, byte** | A bit is a single 0 or 1; a byte is 8 bits. Type sizes like `u8` or `i32` count bits. |
| **Signed / unsigned** | Whether a whole-number type can hold negative values (`i32`) or not (`u32`). |
| **Overflow** | A result too big (or small) for its type. Viz wraps it around unless you ask for a check. |
| **Memory address** | The numbered location in memory where a value lives. |
| **Pointer** | A value holding a memory address, so code can reach a value that lives elsewhere. |
| **Null pointer** | In many languages, a pointer to nothing that crashes when used. Viz doesn't have one. |
| **Stack** | Memory for a function's local variables, freed automatically when the function returns. Everything in Viz lives here or in the program file itself, unless a library asks the OS for more. |
| **Heap / allocator** | Memory requested while the program runs, kept until it's explicitly given back. An allocator is the code that hands it out. |
| **System call (syscall)** | A request from a program to the operating system kernel: write output, open a file, get memory. |
| **Trap** | Viz deliberately stopping a program that hit an impossible situation, with a message saying why. |
| **Generic** | Code written once that works for many types. |
| **Module** | One source file, as a unit of code other files can import. |

## Documentation

- **[`spec.md`](spec.md)** is the complete language reference: every rule, organized by topic. It's the
  source of truth when this page and the spec disagree.
- **[`docs/history/`](docs/history/)** keeps the design document for each milestone, from `v0.md` to
  `v0.5.2.md`, showing how each feature was designed. The spec's appendix lists what each added.

## Working on the compiler

`vzc` is written in Rust with no dependencies beyond the standard library. It compiles a program in stages:

```
.vz source → lexer → parser → sema (checking) → IR → C → cc → executable
```

Each imported file is loaded before checking starts. The generated C is kept next to the executable.
The code is in `src/`: one file per stage, with the checker split across `src/sema/`, and the small
runtime every program carries (startup, system calls, traps, `@debug`) in `src/runtime.c`.

`cargo test` compiles every program in `tests/pass` and `tests/fail`. A comment at the top of each says
what it must do: exit with a given code, print given output, trap, or be rejected with an error at a
given line and column. A directory is one multi-file program, with `main.vz` as its root file. Standard
library imports in tests use `tests/fixtures/std`.

When a program is rejected, `vzc` says exactly where and why:

```
oops.vz:2:23: error: integer literal 300 out of range for u8
    const limit: u8 = 300;
                      ^
```
